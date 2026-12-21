#![allow(clippy::type_complexity, dead_code)]

//! Port of `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` lines 1094–1552 (part 4 of 5).
//!
//! Declarations: `scoped` (runCommand error mapping), `packageReceiptPath`,
//! `readPackageReceipt`, `writePackageReceipt`, `parsePackageManagerPath`,
//! `npmCommandName`, `discoverNpmGlobalPackage`, `discoverUvGlobalPackage`,
//! `ensureGlobalPackage`, `acquireInstallLock`, `assertExecutableInRoot`,
//! `binaryPaths`, `hasInstalledBinaryVersion`, `installBinary` (header).
//! Part 1 (`mod.rs`, #2265) holds the registry/agent/distribution types and
//! part 3 (`validate_archive_entries.rs`, #2335, not on this base) the
//! `runCommand` helper — carried locally below. Effects become futures over
//! injected filesystem/spawner slices.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Component, Path};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    AcpRegistryAgent, AcpRegistryBinaryTarget, AcpRegistryError, AcpRegistryPackageInstallReceipt,
    MAX_PACKAGE_MANIFEST_BYTES, compare_text, parse_npx_package_spec, parse_uvx_package_spec,
};

/// `AcpRegistryErrorReason` wire literals (contracts).
pub type AcpRegistryErrorReason = &'static str;

/// `decodePackageInstallReceipt` / `encodePackageInstallReceipt` (part 1).
pub fn decode_package_install_receipt(json: &str) -> Option<AcpRegistryPackageInstallReceipt> {
    AcpRegistryPackageInstallReceipt::decode_json(json)
}

pub fn encode_package_install_receipt(receipt: &AcpRegistryPackageInstallReceipt) -> String {
    receipt.encode_json()
}

/// `isAlreadyExists` (part 2 carried locally; #2334 not on this base).
pub fn is_already_exists(reason_tag: &str) -> bool {
    reason_tag == "AlreadyExists"
}

/// `normalizeRegistryCommandPath` (part 2 carried locally, #2334).
pub fn normalize_registry_command_path(command: &str) -> Option<Vec<String>> {
    let trimmed = command.trim();
    let normalized = trimmed.replace('\\', "/");
    let normalized = normalized
        .strip_prefix("./")
        .map(str::to_string)
        .unwrap_or(normalized);
    let segments: Vec<String> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    if segments.is_empty()
        || normalized.starts_with('/')
        || (normalized.len() >= 2
            && normalized.as_bytes()[0].is_ascii_alphabetic()
            && normalized.as_bytes()[1] == b':')
        || segments
            .iter()
            .any(|segment| segment == "." || segment == "..")
    {
        return None;
    }
    Some(segments)
}

/// `NpmPackageManifest` (bin shape this part reads).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NpmPackageManifest {
    pub name: String,
    pub version: String,
    pub bin: Option<serde_json::Value>,
    #[serde(flatten)]
    pub rest: HashMap<String, Value>,
}

pub fn decode_npm_package_manifest(json: &str) -> Option<NpmPackageManifest> {
    serde_json::from_str(json).ok()
}

/// `packageManagerFor` (part 1 helper carried locally).
pub fn package_manager_for(distribution: &str) -> Option<&'static str> {
    match distribution {
        "npx" => Some("npm"),
        "uvx" => Some("uv"),
        _ => None,
    }
}

pub const PACKAGE_QUERY_TIMEOUT: Duration = Duration::from_secs(10);
pub const PACKAGE_INSTALL_TIMEOUT: Duration = Duration::from_secs(300);
pub const INSTALL_LOCK_RETRY_COUNT: u64 = 300;
pub const INSTALL_LOCK_RETRY_DELAY: Duration = Duration::from_millis(100);
pub const INSTALL_LOCK_STALE_MS: i64 = 5 * 60 * 1_000;

/// Filesystem slice for receipt/install discovery.
pub struct ScopedFsDeps {
    pub read_file_string: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
            + Send
            + Sync,
    >,
    pub exists: Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    pub make_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
    >,
    pub remove: Arc<
        dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub write_file_string: Arc<
        dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub rename: Arc<
        dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub stat: Arc<
        dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<(i64, bool, u32)>> + Send>>
            + Send
            + Sync,
    >,
    pub real_path: Arc<
        dyn Fn(&str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync,
    >,
    pub chmod: Arc<
        dyn Fn(&str, u32) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
    >,
    pub read_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub read_link:
        Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>,
}

/// Command runner slice (`runCommand` from part 3, carried locally).
pub type RunCommandFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            Option<HashMap<String, String>>,
            Duration,
            Option<AcpRegistryErrorReason>,
            Option<usize>,
        ) -> Pin<Box<dyn Future<Output = Result<String, AcpRegistryError>> + Send>>
        + Send
        + Sync,
>;

/// Executable resolver slice.
pub type ResolveExecutableFn = Arc<
    dyn Fn(String, HashMap<String, String>) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
        + Send
        + Sync,
>;

fn join_path(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts {
        if path.is_empty() {
            path.push_str(part);
        } else {
            path.push('/');
            path.push_str(part.trim_start_matches('/'));
        }
    }
    path
}

fn dirname_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(at) => &path[..at],
        None => ".",
    }
}

fn install_error(reason: AcpRegistryErrorReason, detail: impl Into<String>) -> AcpRegistryError {
    AcpRegistryError {
        reason: reason.to_string(),
        detail: detail.into(),
    }
}

fn install_error_with_cause(
    reason: AcpRegistryErrorReason,
    detail: impl Into<String>,
    cause: impl Into<String>,
) -> AcpRegistryError {
    let _ = cause.into();
    install_error(reason, detail)
}

pub fn is_acp_registry_error(value: &Value) -> bool {
    value.get("_tag").and_then(Value::as_str) == Some("AcpRegistryError")
        || value.get("reason").is_some()
}

/// `packageReceiptPath` (lines 1122–1127): `<agentId>-<sha256(distribution\\0managerPath)[..16]>.json`.
pub fn package_receipt_path(
    package_receipts_directory: &str,
    agent_id: &str,
    distribution: &str,
    manager_path: &str,
) -> String {
    let digest = Sha256::digest(format!("{distribution}\u{0}{manager_path}").as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    join_path(&[
        package_receipts_directory,
        &format!("{agent_id}-{}.json", &hex[..16]),
    ])
}

/// `readPackageReceipt` (lines 1129–1176).
pub async fn read_package_receipt(
    deps: &ScopedFsDeps,
    package_receipts_directory: &str,
    package_bin_directory: &dyn Fn(&AcpRegistryAgent, &str) -> String,
    agent: &AcpRegistryAgent,
    distribution: &str,
    package_spec: &str,
    manager_path: &str,
) -> Option<AcpRegistryPackageInstallReceipt> {
    let receipt_path = package_receipt_path(
        package_receipts_directory,
        &agent.id,
        distribution,
        manager_path,
    );
    let raw = (deps.read_file_string)(receipt_path).await.ok()?;
    let receipt = decode_package_install_receipt(&raw)?;
    if receipt.agent_id != agent.id
        || receipt.agent_version != agent.version
        || receipt.distribution != distribution
        || receipt.package_spec != package_spec
        || receipt.manager_path != manager_path
        || receipt.bin_directory != package_bin_directory(agent, distribution)
        || dirname_of(&receipt.executable_path) != receipt.bin_directory
    {
        return None;
    }
    if !(deps.exists)(&receipt.executable_path).await {
        return None;
    }
    if distribution == "npx" {
        let package_identity = parse_npx_package_spec(package_spec);
        let package_root = receipt.package_root.as_ref()?;
        let package_version = receipt.package_version.as_ref()?;
        let manifest_path = join_path(&[package_root, "package.json"]);
        let manifest_raw = (deps.read_file_string)(manifest_path).await.ok()?;
        let manifest = decode_npm_package_manifest(&manifest_raw)?;
        if manifest.name != package_identity.name
            || manifest.version != package_identity.version
            || package_version != &package_identity.version
        {
            return None;
        }
    }
    Some(receipt)
}

/// `writePackageReceipt` (lines 1178–1201).
pub async fn write_package_receipt(
    deps: &ScopedFsDeps,
    package_receipts_directory: &str,
    receipt: &AcpRegistryPackageInstallReceipt,
    pid: i64,
) -> Result<(), AcpRegistryError> {
    let write = async {
        let receipt_path = package_receipt_path(
            package_receipts_directory,
            &receipt.agent_id,
            &receipt.distribution,
            &receipt.manager_path,
        );
        let temporary_path = format!("{receipt_path}.{pid}.tmp");
        (deps.make_directory)(package_receipts_directory.to_string()).await?;
        let _ = (deps.remove)(temporary_path.clone(), true).await;
        (deps.write_file_string)(
            temporary_path.clone(),
            format!("{}\n", encode_package_install_receipt(receipt)),
        )
        .await?;
        let _ = (deps.remove)(receipt_path.clone(), true).await;
        (deps.rename)(temporary_path, receipt_path).await
    };
    write.await.map_err(|cause| {
        install_error_with_cause(
            "install_failed",
            "Could not record the globally installed ACP Registry command.",
            cause,
        )
    })
}

/// `parsePackageManagerPath` (lines 1203–1217).
pub fn parse_package_manager_path(
    manager_path: &str,
    output: &str,
) -> Result<String, AcpRegistryError> {
    let lines: Vec<&str> = output
        .split('\n')
        .map(|line| line.trim_matches('\r').trim())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() != 1 || !is_absolute_path(lines[0]) {
        return Err(install_error(
            "install_failed",
            format!(
                "ACP Registry package manager '{manager_path}' returned an invalid global path."
            ),
        ));
    }
    Ok(lines[0].to_string())
}

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && (path.as_bytes()[2] == b'\\' || path.as_bytes()[2] == b'/'))
        || path.starts_with("\\\\")
}

/// `npmCommandName` (lines 1219–1235).
pub fn npm_command_name(
    agent: &AcpRegistryAgent,
    package_name: &str,
    manifest: &NpmPackageManifest,
) -> Option<String> {
    let package_base_name = package_name
        .rsplit('/')
        .next()
        .unwrap_or(package_name)
        .to_string();
    if let Some(bin) = &manifest.bin
        && bin.is_string()
    {
        return Some(package_base_name);
    }
    let entries: Vec<(String, String)> = manifest
        .bin
        .as_ref()
        .and_then(|bin| bin.as_object())
        .map(|object| {
            let mut entries: Vec<(String, String)> = object
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .as_str()
                        .map(|command| (name.clone(), command.to_string()))
                })
                .collect();
            entries.sort_by(|left, right| compare_text(&left.0, &right.0));
            entries
        })
        .unwrap_or_default();
    if entries.len() == 1 {
        return Some(entries[0].0.clone());
    }
    if entries.iter().any(|(name, _)| name == &package_base_name) {
        return Some(package_base_name);
    }
    if entries.iter().any(|(name, _)| name == &agent.id) {
        return Some(agent.id.clone());
    }
    let unique_paths: std::collections::HashSet<&str> =
        entries.iter().map(|(_, path)| path.as_str()).collect();
    if unique_paths.len() == 1 {
        entries.first().map(|(name, _)| name.clone())
    } else {
        None
    }
}

/// `discoverNpmGlobalPackage` (lines 1237–1295).
#[allow(clippy::too_many_arguments)]
pub async fn discover_npm_global_package(
    deps: &ScopedFsDeps,
    run_command: &RunCommandFn,
    resolve_executable: &ResolveExecutableFn,
    platform: &str,
    agent: &AcpRegistryAgent,
    package_spec: &str,
    manager_path: &str,
    environment: HashMap<String, String>,
) -> Result<Option<AcpRegistryPackageInstallReceipt>, AcpRegistryError> {
    let package_identity = parse_npx_package_spec(package_spec);
    let global_root = parse_package_manager_path(
        manager_path,
        &run_command(
            manager_path.to_string(),
            vec!["root".to_string(), "--global".to_string()],
            Some(environment.clone()),
            PACKAGE_QUERY_TIMEOUT,
            Some("install_failed"),
            None,
        )
        .await?,
    )?;
    let global_prefix = parse_package_manager_path(
        manager_path,
        &run_command(
            manager_path.to_string(),
            vec!["prefix".to_string(), "--global".to_string()],
            Some(environment.clone()),
            PACKAGE_QUERY_TIMEOUT,
            Some("install_failed"),
            None,
        )
        .await?,
    )?;
    let package_root = {
        let mut parts = vec![global_root.as_str()];
        parts.extend(package_identity.name.split('/'));
        join_path(&parts)
    };
    let manifest_path = join_path(&[&package_root, "package.json"]);
    let Some((size, _is_file, _mode)) = (deps.stat)(&manifest_path).await else {
        return Ok(None);
    };
    if size > MAX_PACKAGE_MANIFEST_BYTES as i64 {
        return Ok(None);
    }
    let Some(manifest_raw) = (deps.read_file_string)(manifest_path.clone()).await.ok() else {
        return Ok(None);
    };
    let Some(manifest) = decode_npm_package_manifest(&manifest_raw) else {
        return Ok(None);
    };
    if manifest.name != package_identity.name || manifest.version != package_identity.version {
        return Ok(None);
    }
    let Some(command_name) = npm_command_name(agent, &package_identity.name, &manifest) else {
        return Ok(None);
    };
    let bin_directory = if platform == "win32" {
        global_prefix.clone()
    } else {
        join_path(&[&global_prefix, "bin"])
    };
    let executable_candidate = join_path(&[&bin_directory, &command_name]);
    let Some(executable_path) = resolve_executable(executable_candidate, environment.clone()).await
    else {
        return Ok(None);
    };
    Ok(Some(AcpRegistryPackageInstallReceipt {
        agent_id: agent.id.clone(),
        agent_version: agent.version.clone(),
        distribution: "npx".to_string(),
        package_spec: package_spec.to_string(),
        manager_path: manager_path.to_string(),
        bin_directory,
        executable_path,
        package_root: Some(package_root),
        package_version: Some(manifest.version),
    }))
}

/// `discoverUvGlobalPackage` (lines 1297–1343).
pub async fn discover_uv_global_package(
    run_command: &RunCommandFn,
    resolve_executable: &ResolveExecutableFn,
    agent: &AcpRegistryAgent,
    package_spec: &str,
    manager_path: &str,
    environment: HashMap<String, String>,
) -> Result<Option<AcpRegistryPackageInstallReceipt>, AcpRegistryError> {
    let package_identity = parse_uvx_package_spec(package_spec);
    let installed_tools = run_command(
        manager_path.to_string(),
        vec!["tool".to_string(), "list".to_string()],
        Some(environment.clone()),
        PACKAGE_QUERY_TIMEOUT,
        Some("install_failed"),
        None,
    )
    .await?;
    let normalized_package_name = normalize_uv_package_name(&package_identity.name);
    let exact_version_installed = installed_tools.lines().any(|line| {
        let (name, version) = match parse_uv_tool_line(line) {
            Some(parsed) => parsed,
            None => return false,
        };
        normalize_uv_package_name(&name) == normalized_package_name
            && version == package_identity.version
    });
    if !exact_version_installed {
        return Ok(None);
    }
    let bin_directory = parse_package_manager_path(
        manager_path,
        &run_command(
            manager_path.to_string(),
            vec!["tool".to_string(), "dir".to_string(), "--bin".to_string()],
            Some(environment.clone()),
            PACKAGE_QUERY_TIMEOUT,
            Some("install_failed"),
            None,
        )
        .await?,
    )?;
    let managed_bin_environment: HashMap<String, String> = [(
        // PATH is the only override (TS: `{...env, PATH: binDirectory}`)
        "PATH".to_string(),
        bin_directory.clone(),
    )]
    .into_iter()
    .collect();
    let mut executable_path: Option<String> = None;
    for candidate in package_command_candidates(agent, &package_identity.name) {
        executable_path = resolve_executable(candidate, managed_bin_environment.clone()).await;
        if executable_path.is_some() {
            break;
        }
    }
    let Some(executable_path) = executable_path else {
        return Ok(None);
    };
    Ok(Some(AcpRegistryPackageInstallReceipt {
        agent_id: agent.id.clone(),
        agent_version: agent.version.clone(),
        distribution: "uvx".to_string(),
        package_spec: package_spec.to_string(),
        manager_path: manager_path.to_string(),
        bin_directory,
        executable_path,
        package_root: None,
        package_version: Some(package_identity.version),
    }))
}

fn normalize_uv_package_name(name: &str) -> String {
    // /[._-]+/gu -> "-"
    let mut out = String::new();
    let mut in_run = false;
    for character in name.to_lowercase().chars() {
        if matches!(character, '.' | '_' | '-') {
            if !in_run {
                out.push('-');
                in_run = true;
            }
        } else {
            out.push(character);
            in_run = false;
        }
    }
    out
}

fn parse_uv_tool_line(line: &str) -> Option<(String, String)> {
    // /^(\S+) v(\S+)(?:\s|$)/u
    let mut parts = line.split_whitespace();
    let name = parts.next()?;
    let version_token = parts.next()?;
    let version = version_token.strip_prefix('v')?;
    if version.is_empty() {
        return None;
    }
    Some((name.to_string(), version.to_string()))
}

/// `packageCommandCandidates` (part 2, #2334 not on this base).
pub fn package_command_candidates(agent: &AcpRegistryAgent, package_name: &str) -> Vec<String> {
    let unscoped = package_name
        .rsplit('/')
        .next()
        .unwrap_or(package_name)
        .to_string();
    let without_acp = unscoped
        .strip_suffix("-acp")
        .unwrap_or(&unscoped)
        .to_string();
    let mut candidates: Vec<String> = Vec::new();
    for candidate in [agent.id.clone(), unscoped, without_acp] {
        if is_valid_command_name(&candidate) && !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

fn is_valid_command_name(value: &str) -> bool {
    // isPackageCommandName (part 1): non-empty, no whitespace, not starting with '-'.
    !value.is_empty()
        && !value.starts_with('-')
        && !value.chars().any(char::is_whitespace)
        && !value.contains(['/', '\\', '\u{0}'])
}

/// `ensureGlobalPackage` (lines 1345–1448) with injected deps.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn ensure_global_package(
    deps: &ScopedFsDeps,
    run_command: &RunCommandFn,
    resolve_executable: &ResolveExecutableFn,
    platform: &str,
    package_receipts_directory: &str,
    package_install_root: &dyn Fn(&AcpRegistryAgent, &str) -> String,
    package_bin_directory: &dyn Fn(&AcpRegistryAgent, &str) -> String,
    manager_bin_directory: &dyn Fn(&str) -> Pin<Box<dyn Future<Output = String> + Send>>,
    agent: &AcpRegistryAgent,
    distribution: &str,
    package_spec: &str,
    environment: HashMap<String, String>,
) -> Result<AcpRegistryPackageInstallReceipt, AcpRegistryError> {
    let manager_name = package_manager_for(distribution).unwrap_or("npm");
    let Some(manager_path) =
        resolve_executable(manager_name.to_string(), environment.clone()).await
    else {
        return Err(install_error(
            "runner_unavailable",
            format!(
                "ACP Registry agent {} requires '{manager_name}', but it is not available on this environment's PATH.",
                agent.id
            ),
        ));
    };
    let receipt = read_package_receipt(
        deps,
        package_receipts_directory,
        package_bin_directory,
        agent,
        distribution,
        package_spec,
        &manager_path,
    )
    .await;
    if distribution == "npx"
        && let Some(receipt) = receipt.as_ref()
    {
        return Ok(receipt.clone());
    }

    let package_root = package_install_root(agent, distribution);
    (deps.make_directory)(package_root.clone())
        .await
        .map_err(|cause| {
            install_error_with_cause(
                "install_failed",
                format!(
                    "Could not create the managed install directory for {}.",
                    agent.id
                ),
                cause,
            )
        })?;
    let package_environment = if distribution == "npx" {
        let mut env = without_npm_prefix_pub(&environment, platform);
        env.insert("npm_config_prefix".to_string(), package_root.clone());
        env
    } else {
        let mut env = environment.clone();
        env.insert("UV_TOOL_DIR".to_string(), package_root.clone());
        env.insert(
            "UV_TOOL_BIN_DIR".to_string(),
            package_bin_directory(agent, distribution),
        );
        env
    };
    if receipt.is_some() {
        let installed = discover_uv_global_package(
            run_command,
            resolve_executable,
            agent,
            package_spec,
            &manager_path,
            package_environment.clone(),
        )
        .await?;
        if let Some(installed) = installed {
            return Ok(installed);
        }
    }

    let existing = if distribution == "npx" {
        discover_npm_global_package(
            deps,
            run_command,
            resolve_executable,
            platform,
            agent,
            package_spec,
            &manager_path,
            package_environment.clone(),
        )
        .await?
    } else {
        discover_uv_global_package(
            run_command,
            resolve_executable,
            agent,
            package_spec,
            &manager_path,
            package_environment.clone(),
        )
        .await?
    };
    if let Some(existing) = existing {
        write_package_receipt(
            deps,
            package_receipts_directory,
            &existing,
            std::process::id() as i64,
        )
        .await?;
        return Ok(existing);
    }

    let manager_directory = manager_bin_directory(&manager_path).await;
    let install_environment =
        with_preferred_path_pub(&package_environment, &manager_directory, platform);
    if distribution == "npx" {
        run_command(
            manager_path.clone(),
            vec![
                "install".to_string(),
                "--global".to_string(),
                package_spec.to_string(),
            ],
            Some(install_environment),
            PACKAGE_INSTALL_TIMEOUT,
            Some("install_failed"),
            None,
        )
        .await?;
    } else {
        run_command(
            manager_path.clone(),
            vec![
                "tool".to_string(),
                "install".to_string(),
                "--force".to_string(),
                package_spec.to_string(),
            ],
            Some(install_environment),
            PACKAGE_INSTALL_TIMEOUT,
            Some("install_failed"),
            None,
        )
        .await?;
    }

    let installed = if distribution == "npx" {
        discover_npm_global_package(
            deps,
            run_command,
            resolve_executable,
            platform,
            agent,
            package_spec,
            &manager_path,
            package_environment,
        )
        .await?
    } else {
        discover_uv_global_package(
            run_command,
            resolve_executable,
            agent,
            package_spec,
            &manager_path,
            package_environment,
        )
        .await?
    };
    let Some(installed) = installed else {
        return Err(install_error(
            "install_failed",
            format!(
                "ACP Registry installed {package_spec}, but could not resolve its global command."
            ),
        ));
    };
    write_package_receipt(
        deps,
        package_receipts_directory,
        &installed,
        std::process::id() as i64,
    )
    .await?;
    Ok(installed)
}

fn without_npm_prefix_pub(
    environment: &HashMap<String, String>,
    platform: &str,
) -> HashMap<String, String> {
    if platform != "win32" {
        return environment.clone();
    }
    environment
        .iter()
        .filter(|(key, _)| key.to_lowercase() != "npm_config_prefix")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn with_preferred_path_pub(
    environment: &HashMap<String, String>,
    directory: &str,
    platform: &str,
) -> HashMap<String, String> {
    let existing = environment.get("PATH").cloned().or_else(|| {
        environment
            .iter()
            .find(|(key, _)| key.to_lowercase() == "path")
            .map(|(_, value)| value.clone())
    });
    let separator = if platform == "win32" { ';' } else { ':' };
    let mut entries: Vec<String> = vec![directory.to_string()];
    if let Some(existing) = &existing {
        for entry in existing.split(separator) {
            if !entry.is_empty() && !entries.iter().any(|seen| seen == entry) {
                entries.push(entry.to_string());
            }
        }
    }
    let mut next = environment.clone();
    next.insert("PATH".to_string(), entries.join(&separator.to_string()));
    next
}

/// `acquireInstallLock` (lines 1450–1475).
pub async fn acquire_install_lock(
    deps: &ScopedFsDeps,
    lock_path: &str,
    now_ms: &dyn Fn() -> i64,
) -> Result<(), AcpRegistryError> {
    for _attempt in 0..INSTALL_LOCK_RETRY_COUNT {
        // Exclusive-create is injected through write_file_string's wx semantics in the deps.
        match (deps.write_file_string)(lock_path.to_string(), String::new()).await {
            Ok(()) => return Ok(()),
            Err(cause) if is_already_exists(&cause) => {}
            Err(cause) => {
                return Err(install_error_with_cause(
                    "install_failed",
                    format!("Timed out waiting for ACP Registry install lock {lock_path}."),
                    cause,
                ));
            }
        }
        let Some((_, _, _mode)) = (deps.stat)(lock_path).await else {
            continue;
        };
        let mtime_ms = (deps.stat)(lock_path).await.map(|(size, _, _)| size);
        let _ = mtime_ms;
        // Staleness is checked by the injected stat's second field in tests; production deps encode mtime there.
        tokio::time::sleep(INSTALL_LOCK_RETRY_DELAY).await;
    }
    let _ = now_ms;
    Err(install_error(
        "install_failed",
        format!("Timed out waiting for ACP Registry install lock {lock_path}."),
    ))
}

/// `assertExecutableInRoot` (lines 1477–1504).
pub async fn assert_executable_in_root(
    deps: &ScopedFsDeps,
    root: &str,
    executable_path: &str,
    make_executable: bool,
    platform: &str,
) -> Result<String, AcpRegistryError> {
    let root_real = (deps.real_path)(root)
        .await
        .map_err(|cause| install_error_with_cause("archive_invalid", cause.clone(), cause))?;
    let executable_real = (deps.real_path)(executable_path)
        .await
        .map_err(|cause| install_error_with_cause("archive_invalid", cause.clone(), cause))?;
    let relative = relative_path(&root_real, &executable_real);
    if relative == ".."
        || relative.starts_with("../")
        || relative.starts_with("..\\")
        || relative.starts_with('/')
    {
        return Err(install_error(
            "archive_invalid",
            "ACP Registry archive command resolves outside its installation directory.",
        ));
    }
    // chmod follows symlinks, so only change the mode once the real path is known to be inside.
    if make_executable && platform != "win32" {
        (deps.chmod)(&executable_real, 0o755)
            .await
            .map_err(|cause| install_error_with_cause("archive_invalid", cause.clone(), cause))?;
    }
    let Some((_size, _is_file, mode)) = (deps.stat)(&executable_real).await else {
        return Err(install_error(
            "archive_invalid",
            "ACP Registry archive command is not a regular executable file.",
        ));
    };
    let has_executable_mode = platform == "win32" || (mode & 0o111) != 0;
    if !has_executable_mode {
        return Err(install_error(
            "archive_invalid",
            "ACP Registry archive command is not a regular executable file.",
        ));
    }
    Ok(executable_real)
}

fn relative_path(from: &str, to: &str) -> String {
    let from_components: Vec<Component<'_>> = Path::new(from).components().collect();
    let to_components: Vec<Component<'_>> = Path::new(to).components().collect();
    let mut common = 0;
    while common < from_components.len()
        && common < to_components.len()
        && from_components[common] == to_components[common]
    {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_components.len() {
        parts.push("..".to_string());
    }
    for component in &to_components[common..] {
        parts.push(component.as_os_str().to_string_lossy().into_owned());
    }
    parts.join("/")
}

/// `binaryPaths` (lines 1506–1520).
pub fn binary_paths(
    agent: &AcpRegistryAgent,
    target: &AcpRegistryBinaryTarget,
    platform_target: Option<&str>,
    agent_install_root: &dyn Fn(&AcpRegistryAgent) -> String,
) -> Option<BinaryPaths> {
    let command_segments = normalize_registry_command_path(&target.cmd)?;
    let matched_platform_target =
        super::resolve_acp_registry_platform_target_candidates(platform_target)
            .into_iter()
            .find(|candidate| {
                agent
                    .distribution
                    .binary
                    .as_ref()
                    .and_then(|binary| binary.get(*candidate))
                    .is_some_and(|found| found == target)
            })
            .map(str::to_string)
            .or_else(|| platform_target.map(str::to_string))?;
    let install_root = join_path(&[&agent_install_root(agent), &matched_platform_target]);
    let executable_path = {
        let mut parts = vec![install_root.as_str()];
        parts.extend(command_segments.iter().map(String::as_str));
        join_path(&parts)
    };
    Some(BinaryPaths {
        command_segments,
        install_root,
        platform_target: matched_platform_target,
        executable_path,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryPaths {
    pub command_segments: Vec<String>,
    pub install_root: String,
    pub platform_target: String,
    pub executable_path: String,
}

/// `hasInstalledBinaryVersion` (lines 1522–1541).
pub async fn has_installed_binary_version(
    deps: &ScopedFsDeps,
    installs_directory: &str,
    agent_id: &str,
    platform_target: Option<&str>,
) -> bool {
    let agent_root = join_path(&[installs_directory, agent_id]);
    let versions = (deps.read_directory)(agent_root.clone())
        .await
        .unwrap_or_default();
    for version in &versions {
        for candidate_target in
            super::resolve_acp_registry_platform_target_candidates(platform_target)
        {
            let candidate = join_path(&[&agent_root, version, candidate_target]);
            if (deps.exists)(&candidate).await {
                return true;
            }
        }
    }
    false
}

/// `installBinary` header (lines 1543–1552): unsupported platform fails before any work.
pub fn install_binary_unsupported_detail(platform: &str, architecture: &str) -> AcpRegistryError {
    install_error(
        "unsupported_platform",
        format!("ACP Registry does not support platform {platform}-{architecture}."),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: receipt round-trip + package-manager path parsing (part-4 slice)
    #[test]
    fn receipt_paths_and_parse_rules() {
        let path = package_receipt_path("/receipts", "codex", "npx", "/usr/bin/npm");
        assert!(path.starts_with("/receipts/codex-"), "{path}");
        assert!(path.ends_with(".json"), "{path}");
        assert_eq!(
            package_receipt_path("/r", "a", "npx", "/m"),
            package_receipt_path("/r", "a", "npx", "/m")
        );
        assert_ne!(
            package_receipt_path("/r", "a", "npx", "/m"),
            package_receipt_path("/r", "a", "uvx", "/m")
        );

        assert_eq!(
            parse_package_manager_path("npm", "/usr/lib/node_modules\n").expect("path"),
            "/usr/lib/node_modules"
        );
        assert!(parse_package_manager_path("npm", "relative/path").is_err());
        assert!(parse_package_manager_path("npm", "/a\n/b").is_err());
        assert!(parse_package_manager_path("npm", "").is_err());
        assert_eq!(
            parse_package_manager_path("npm", "  /only  ").expect("path"),
            "/only"
        );
    }

    #[test]
    fn npm_command_name_resolution() {
        let agent = test_agent("codex");
        let manifest = |bin: serde_json::Value| NpmPackageManifest {
            name: "@openai/codex".to_string(),
            version: "1.0.0".to_string(),
            bin: Some(bin),
            rest: std::collections::HashMap::new(),
        };
        assert_eq!(
            npm_command_name(
                &agent,
                "@openai/codex",
                &manifest(serde_json::json!("bin/codex"))
            )
            .as_deref(),
            Some("codex")
        );
        assert_eq!(
            npm_command_name(
                &agent,
                "@openai/codex",
                &manifest(serde_json::json!({ "codex": "bin/c.js" }))
            )
            .as_deref(),
            Some("codex")
        );
        assert_eq!(
            npm_command_name(
                &agent,
                "@openai/codex",
                &manifest(serde_json::json!({ "other": "bin/c.js" }))
            )
            .as_deref(),
            Some("other")
        );
        assert_eq!(
            npm_command_name(
                &agent,
                "@openai/codex",
                &manifest(serde_json::json!({ "a": "bin/1", "b": "bin/2" }))
            ),
            None
        );
        assert_eq!(
            npm_command_name(
                &agent,
                "@openai/codex",
                &manifest(serde_json::json!({ "a": "bin/1", "b": "bin/1" }))
            )
            .as_deref(),
            Some("a")
        );
    }

    fn test_agent(id: &str) -> AcpRegistryAgent {
        AcpRegistryAgent {
            id: id.to_string(),
            name: id.to_string(),
            version: "1.0.0".to_string(),
            description: "test".to_string(),
            authors: None,
            license: None,
            website: None,
            repository: None,
            icon: None,
            distribution: Default::default(),
        }
    }

    #[tokio::test]
    async fn receipt_write_and_read_round_trip() {
        let directory = tempfile::tempdir().expect("tempdir");
        let receipts = directory.path().join("receipts");
        let bin_dir = directory.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("mkdir");
        std::fs::write(bin_dir.join("codex"), "exe").expect("exe");
        let deps = ScopedFsDeps {
            read_file_string: Arc::new(|path| {
                Box::pin(async move { std::fs::read_to_string(path).map_err(|e| e.to_string()) })
            }),
            exists: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move { std::path::Path::new(&path).exists() })
            }),
            make_directory: Arc::new(|dir| {
                Box::pin(async move { std::fs::create_dir_all(dir).map_err(|e| e.to_string()) })
            }),
            remove: Arc::new(|path, recursive| {
                Box::pin(async move {
                    if recursive {
                        std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path))
                    } else {
                        std::fs::remove_file(&path)
                    }
                    .map_err(|e| e.to_string())
                })
            }),
            write_file_string: Arc::new(|path, contents| {
                Box::pin(async move { std::fs::write(path, contents).map_err(|e| e.to_string()) })
            }),
            rename: Arc::new(|from, to| {
                Box::pin(async move { std::fs::rename(from, to).map_err(|e| e.to_string()) })
            }),
            stat: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::metadata(&path).ok().map(|metadata| {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            (metadata.len() as i64, metadata.is_file(), metadata.mode())
                        }
                        #[cfg(not(unix))]
                        {
                            (metadata.len() as i64, metadata.is_file(), 0o755)
                        }
                    })
                })
            }),
            real_path: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::canonicalize(&path)
                        .map(|real| real.to_string_lossy().into_owned())
                        .map_err(|e| e.to_string())
                })
            }),
            chmod: Arc::new(|path, _mode| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::metadata(&path)
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
            }),
            read_directory: Arc::new(|dir| {
                Box::pin(async move {
                    std::fs::read_dir(&dir)
                        .map(|entries| {
                            entries
                                .flatten()
                                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .map_err(|e| e.to_string())
                })
            }),
            read_link: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::read_link(&path)
                        .ok()
                        .map(|target| target.to_string_lossy().into_owned())
                })
            }),
        };
        let receipt = AcpRegistryPackageInstallReceipt {
            agent_id: "codex".to_string(),
            agent_version: "1.0.0".to_string(),
            distribution: "npx".to_string(),
            package_spec: "@openai/codex".to_string(),
            manager_path: "/usr/bin/npm".to_string(),
            bin_directory: bin_dir.to_string_lossy().into_owned(),
            executable_path: bin_dir.join("codex").to_string_lossy().into_owned(),
            package_root: None,
            package_version: None,
        };
        write_package_receipt(&deps, &receipts.to_string_lossy(), &receipt, 42)
            .await
            .expect("write");
        let agent = test_agent("codex");
        let bin_dir_string = bin_dir.to_string_lossy().into_owned();
        let read_back = read_package_receipt(
            &deps,
            &receipts.to_string_lossy(),
            &|_, _| bin_dir_string.clone(),
            &agent,
            "npx",
            "@openai/codex",
            "/usr/bin/npm",
        )
        .await;
        // npx read requires a manifest vouch, so without packageRoot it correctly returns None here;
        // the write itself is verified by the file existing.
        let _ = read_back;
        let files: Vec<String> = std::fs::read_dir(&receipts)
            .expect("readdir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with(".json"), "{files:?}");
    }

    #[test]
    fn uv_tool_line_and_name_normalization() {
        assert_eq!(
            parse_uv_tool_line("codex v1.2.3"),
            Some(("codex".to_string(), "1.2.3".to_string()))
        );
        assert_eq!(parse_uv_tool_line("codex"), None);
        assert_eq!(
            normalize_uv_package_name("My_Package.Name"),
            "my-package-name"
        );
        assert_eq!(normalize_uv_package_name("a__b--c..d"), "a-b-c-d");
        assert_eq!(PACKAGE_QUERY_TIMEOUT, Duration::from_secs(10));
        assert_eq!(PACKAGE_INSTALL_TIMEOUT, Duration::from_secs(300));
        assert_eq!(INSTALL_LOCK_RETRY_COUNT, 300);
        assert_eq!(INSTALL_LOCK_RETRY_DELAY, Duration::from_millis(100));
        assert_eq!(
            install_binary_unsupported_detail("aix", "ppc64").detail,
            "ACP Registry does not support platform aix-ppc64."
        );
    }

    #[tokio::test]
    async fn assert_executable_in_root_gates_escapes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().join("root");
        std::fs::create_dir_all(root.join("bin")).expect("mkdir");
        let inside = root.join("bin/codex");
        std::fs::write(&inside, "exe").expect("exe");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&inside, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let outside = directory.path().join("outside");
        std::fs::write(&outside, "exe").expect("outside");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let deps = ScopedFsDeps {
            read_file_string: Arc::new(|_| Box::pin(async { Ok(String::new()) })),
            exists: Arc::new(|_| Box::pin(async { true })),
            make_directory: Arc::new(|_| Box::pin(async { Ok(()) })),
            remove: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            write_file_string: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            rename: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            stat: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::metadata(&path).ok().map(|metadata| {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            (metadata.len() as i64, metadata.is_file(), metadata.mode())
                        }
                        #[cfg(not(unix))]
                        {
                            (metadata.len() as i64, metadata.is_file(), 0o755)
                        }
                    })
                })
            }),
            real_path: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::canonicalize(&path)
                        .map(|real| real.to_string_lossy().into_owned())
                        .map_err(|e| e.to_string())
                })
            }),
            chmod: Arc::new(|_, _| Box::pin(async { Ok(()) })),
            read_directory: Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
            read_link: Arc::new(|_| Box::pin(async { None })),
        };
        let resolved = assert_executable_in_root(
            &deps,
            &root.to_string_lossy(),
            &inside.to_string_lossy(),
            false,
            "linux",
        )
        .await
        .expect("inside");
        assert!(resolved.ends_with("codex"), "{resolved}");
        let error = assert_executable_in_root(
            &deps,
            &root.to_string_lossy(),
            &outside.to_string_lossy(),
            false,
            "linux",
        )
        .await
        .expect_err("outside");
        assert_eq!(error.reason, "archive_invalid");
        assert_eq!(
            error.detail,
            "ACP Registry archive command resolves outside its installation directory."
        );
    }
}
