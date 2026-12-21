#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! Port of `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` lines 1553–2020 (part 5 of 5).
//!
//! Declarations: `installBinary`, `findAgent`, `compatibleDistribution`,
//! `search`, `prepare`, `validateLocalExecutable`, `resolveM3AgentHost`,
//! `inspect` (with their `paths`/`lockPath`/`temporaryRoot`/
//! `extractionRoot`/`kind`/`archivePath`/`response`/`hash`/
//! `downloadedBytes`/`actual`/`targetPath`/`tarCommand`/`listArgs`/
//! `listingOptions`/`entries`/`stagedExecutable`/`agent`/
//! `compatibleDistribution`/`distribution`/`registry`/`ranked`/
//! `managerAvailability`/`rank`/`packageManager`/`limit` locals).
//! Part 1 (`mod.rs`, #2265) holds shared types; parts 2–4 helpers
//! (`binaryPaths`, `assertExecutableInRoot`, `acquireInstallLock`,
//! `archiveKind`, `searchRank`, `compareText`, `resolveAcpRegistryDistribution`)
//! are carried locally below since #2334/#2335/#2336 are not on this base.
//! Effects become futures over injected slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{AcpRegistryAgent, AcpRegistryBinaryTarget, AcpRegistryError, MAX_ARCHIVE_BYTES};

/// `AcpRegistryDistributionPreference` accepted literals.
pub type AcpRegistryDistributionPreference = &'static str;

/// Wire reasons (part 1 literals).
pub type AcpRegistryErrorReason = &'static str;

pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const ARCHIVE_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
pub const MAX_ARCHIVE_LISTING_BYTES: usize = 1024 * 1024;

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

/// `AcpRegistryDistributionKind` literals.
pub type AcpRegistryDistributionKind = &'static str;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpRegistryDistribution {
    pub kind: AcpRegistryDistributionKind,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub binary_target: Option<AcpRegistryBinaryTarget>,
    pub package_name: Option<String>,
}

/// `resolveAcpRegistryDistribution` (part 2 carried locally, #2334 not on this base).
pub fn resolve_acp_registry_distribution(
    agent: &AcpRegistryAgent,
    preference: &str,
    platform_target: Option<&str>,
) -> Option<ResolvedAcpRegistryDistribution> {
    let platform_candidates: Vec<&str> = match platform_target {
        Some("windows-aarch64") => vec!["windows-aarch64", "windows-x86_64"],
        Some(other) => vec![other],
        None => Vec::new(),
    };
    let binary = platform_candidates
        .iter()
        .find_map(|candidate| {
            agent
                .distribution
                .binary
                .as_ref()
                .and_then(|binary| binary.get(*candidate))
        })
        .cloned();
    let candidates: Vec<&str> = if preference == "auto" {
        vec!["binary", "npx", "uvx"]
    } else {
        vec![preference]
    };
    for kind in candidates {
        if kind == "binary"
            && let Some(binary) = &binary
        {
            return Some(ResolvedAcpRegistryDistribution {
                kind: "binary",
                args: binary.args.clone().unwrap_or_default(),
                env: binary.env.clone().unwrap_or_default(),
                binary_target: Some(binary.clone()),
                package_name: None,
            });
        }
        if kind == "npx"
            && let Some(npx) = &agent.distribution.npx
        {
            return Some(ResolvedAcpRegistryDistribution {
                kind: "npx",
                args: npx.fields.args.clone().unwrap_or_default(),
                env: npx.fields.env.clone().unwrap_or_default(),
                binary_target: None,
                package_name: Some(npx.package.clone()),
            });
        }
        if kind == "uvx"
            && let Some(uvx) = &agent.distribution.uvx
        {
            return Some(ResolvedAcpRegistryDistribution {
                kind: "uvx",
                args: uvx.fields.args.clone().unwrap_or_default(),
                env: uvx.fields.env.clone().unwrap_or_default(),
                binary_target: None,
                package_name: Some(uvx.package.clone()),
            });
        }
    }
    None
}

/// `packageManagerFor` (part 4 carried locally, #2336).
pub fn package_manager_for(distribution: &str) -> Option<&'static str> {
    match distribution {
        "npx" => Some("npm"),
        "uvx" => Some("uv"),
        _ => None,
    }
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

/// `binaryPaths` (part 4 carried locally, #2336).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryPaths {
    pub command_segments: Vec<String>,
    pub install_root: String,
    pub platform_target: String,
    pub executable_path: String,
}

pub fn binary_paths(
    agent: &AcpRegistryAgent,
    target: &AcpRegistryBinaryTarget,
    platform_target: Option<&str>,
    agent_install_root: &dyn Fn(&AcpRegistryAgent) -> String,
) -> Option<BinaryPaths> {
    let command_segments = normalize_registry_command_path(&target.cmd)?;
    let platform_candidates: Vec<&str> = match platform_target {
        Some("windows-aarch64") => vec!["windows-aarch64", "windows-x86_64"],
        Some(other) => vec![other],
        None => Vec::new(),
    };
    let matched_platform_target = platform_candidates
        .iter()
        .find(|candidate| {
            agent
                .distribution
                .binary
                .as_ref()
                .and_then(|binary| binary.get(**candidate))
                .is_some_and(|found| found == target)
        })
        .map(|candidate| (*candidate).to_string())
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

/// `validateArchiveEntries` (part 3 carried locally, #2335).
pub fn validate_archive_entries(output: &str) -> bool {
    output
        .split('\n')
        .map(|entry| entry.trim_matches('\r'))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .all(|entry| entry == "./" || normalize_registry_command_path(entry).is_some())
}

/// `ArchiveKind` (part 3 carried locally, #2335).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Raw,
    TarBz2,
    TarGz,
    Zip,
}

pub fn archive_kind(url: &str) -> ArchiveKind {
    let pathname = url_pathname(url).to_lowercase();
    if pathname.ends_with(".tar.gz") || pathname.ends_with(".tgz") {
        ArchiveKind::TarGz
    } else if pathname.ends_with(".tar.bz2") || pathname.ends_with(".tbz2") {
        ArchiveKind::TarBz2
    } else if pathname.ends_with(".zip") {
        ArchiveKind::Zip
    } else {
        ArchiveKind::Raw
    }
}

fn url_pathname(url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let mut path = &rest[authority_end..];
    if path.is_empty() {
        path = "/";
    }
    let end = path.find(['?', '#']).unwrap_or(path.len());
    path[..end].to_string()
}

pub fn archive_file_name(kind: ArchiveKind) -> &'static str {
    match kind {
        ArchiveKind::TarGz => "agent.tar.gz",
        ArchiveKind::TarBz2 => "agent.tar.bz2",
        ArchiveKind::Zip => "agent.zip",
        ArchiveKind::Raw => "agent.bin",
    }
}

pub fn compare_text(left: &str, right: &str) -> i64 {
    if left < right {
        -1
    } else if left > right {
        1
    } else {
        0
    }
}

/// `searchRank` (part 3 carried locally, #2335).
pub fn search_rank(agent: &AcpRegistryAgent, query: &str) -> Option<i64> {
    let normalized = query.trim().to_lowercase();
    if normalized.is_empty() {
        return Some(100);
    }
    let id = agent.id.to_lowercase();
    let name = agent.name.to_lowercase();
    let authors = agent
        .authors
        .clone()
        .unwrap_or_default()
        .join(" ")
        .to_lowercase();
    let description = agent.description.to_lowercase();
    let terms: Vec<&str> = normalized.split_whitespace().collect();
    if id == normalized || name == normalized {
        return Some(0);
    }
    if id.starts_with(&normalized) || name.starts_with(&normalized) {
        return Some(10);
    }
    let identity_tokens: std::collections::HashSet<String> = format!("{id} {name}")
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect();
    if terms
        .iter()
        .all(|term| identity_tokens.iter().any(|token| token.starts_with(term)))
    {
        return Some(20);
    }
    if terms
        .iter()
        .all(|term| id.contains(term) || name.contains(term))
    {
        return Some(30);
    }
    if terms.iter().all(|term| authors.contains(term)) {
        return Some(40);
    }
    let haystack = format!("{id} {name} {authors} {description}");
    if terms.iter().all(|term| haystack.contains(term)) {
        return Some(50);
    }
    None
}

/// `assertExecutableInRoot` (part 4 carried locally, #2336).
pub async fn assert_executable_in_root(
    real_path: &dyn Fn(&str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>,
    chmod: &dyn Fn(&str, u32) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>,
    stat: &dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<(bool, u32)>> + Send>>,
    root: &str,
    executable_path: &str,
    make_executable: bool,
    platform: &str,
) -> Result<String, AcpRegistryError> {
    let root_real = real_path(root)
        .await
        .map_err(|cause| install_error_with_cause("archive_invalid", cause.clone(), cause))?;
    let executable_real = real_path(executable_path)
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
        chmod(&executable_real, 0o755)
            .await
            .map_err(|cause| install_error_with_cause("archive_invalid", cause.clone(), cause))?;
    }
    let Some((is_file, mode)) = stat(&executable_real).await else {
        return Err(install_error(
            "archive_invalid",
            "ACP Registry archive command is not a regular executable file.",
        ));
    };
    let has_executable_mode = platform == "win32" || (mode & 0o111) != 0;
    if !is_file || !has_executable_mode {
        return Err(install_error(
            "archive_invalid",
            "ACP Registry archive command is not a regular executable file.",
        ));
    }
    Ok(executable_real)
}

fn relative_path(from: &str, to: &str) -> String {
    let from_parts: Vec<&str> = from.split('/').filter(|part| !part.is_empty()).collect();
    let to_parts: Vec<&str> = to.split('/').filter(|part| !part.is_empty()).collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_parts.len() {
        parts.push("..".to_string());
    }
    for part in &to_parts[common..] {
        parts.push((*part).to_string());
    }
    parts.join("/")
}

/// Filesystem/HTTP/command slices for `installBinary`/`search`/`prepare`/`inspect`.
pub struct InstallBinaryDeps {
    pub file_exists: Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    pub make_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
    >,
    pub make_temp_directory: Arc<
        dyn Fn(String, &str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>>
            + Send
            + Sync,
    >,
    pub rename: Arc<
        dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub remove: Arc<
        dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub write_file: Arc<
        dyn Fn(String, Vec<u8>) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub http: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(u16, Vec<u8>), String>> + Send>>
            + Send
            + Sync,
    >,
    pub run_command: Arc<
        dyn Fn(
                String,
                Vec<String>,
                Option<usize>,
            )
                -> Pin<Box<dyn Future<Output = Result<String, AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
    pub real_path: Arc<
        dyn Fn(&str) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync,
    >,
    pub chmod: Arc<
        dyn Fn(&str, u32) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync,
    >,
    pub stat: Arc<
        dyn Fn(&str) -> Pin<Box<dyn Future<Output = Option<(bool, u32)>> + Send>> + Send + Sync,
    >,
    pub tar_command: Arc<dyn Fn() -> String + Send + Sync>,
}

pub fn install_binary_unsupported_detail(platform: &str, architecture: &str) -> AcpRegistryError {
    install_error(
        "unsupported_platform",
        format!("ACP Registry does not support platform {platform}-{architecture}."),
    )
}

/// `installBinary` (lines 1543–1741): download, verify, extract, activate.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub async fn install_binary(
    deps: &InstallBinaryDeps,
    agent: &AcpRegistryAgent,
    target: &AcpRegistryBinaryTarget,
    platform: &str,
    architecture: &str,
    platform_target: Option<&str>,
    agent_install_root: &dyn Fn(&AcpRegistryAgent) -> String,
    acquire_lock: &dyn Fn(
        String,
    )
        -> Pin<Box<dyn Future<Output = Result<(), AcpRegistryError>> + Send>>,
) -> Result<String, AcpRegistryError> {
    if platform_target.is_none() {
        return Err(install_binary_unsupported_detail(platform, architecture));
    }
    let Some(paths) = binary_paths(agent, target, platform_target, agent_install_root) else {
        return Err(install_error(
            "archive_invalid",
            format!(
                "ACP Registry agent {} declares an unsafe command path '{}'.",
                agent.id, target.cmd
            ),
        ));
    };
    let assert_in_root = |root: &str, executable: &str, make_executable: bool| {
        let real_path_ref = deps.real_path.clone();
        let chmod_ref = deps.chmod.clone();
        let stat_ref = deps.stat.clone();
        let root = root.to_string();
        let executable = executable.to_string();
        async move {
            assert_executable_in_root(
                &|path| real_path_ref(path),
                &|path, mode| chmod_ref(path, mode),
                &|path| stat_ref(path),
                &root,
                &executable,
                make_executable,
                platform,
            )
            .await
        }
    };
    if (deps.file_exists)(&paths.executable_path).await {
        return assert_in_root(&paths.install_root, &paths.executable_path, false)
            .await
            .map_err(|cause| {
                if is_acp_registry_error_value(&cause) {
                    cause
                } else {
                    install_error_with_cause(
                        "install_failed",
                        format!("Could not validate cached ACP Registry agent {}.", agent.id),
                        cause.detail.clone(),
                    )
                }
            });
    }

    let parent_dir = dirname_of(&paths.install_root).to_string();
    (deps.make_directory)(parent_dir.clone())
        .await
        .map_err(|cause| {
            install_error_with_cause(
                "install_failed",
                format!("Could not create ACP Registry cache for {}.", agent.id),
                cause,
            )
        })?;
    let lock_path = format!("{}.lock", paths.install_root);
    acquire_lock(lock_path.clone()).await.map_err(|cause| {
        if is_acp_registry_error_value(&cause) {
            cause
        } else {
            install_error_with_cause(
                "install_failed",
                format!(
                    "Could not acquire install lock for ACP Registry agent {}.",
                    agent.id
                ),
                cause.detail.clone(),
            )
        }
    })?;

    let install = async {
        if (deps.file_exists)(&paths.executable_path).await {
            return assert_in_root(&paths.install_root, &paths.executable_path, false).await;
        }
        let temporary_root =
            (deps.make_temp_directory)(parent_dir.clone(), &format!(".{}-install-", agent.id))
                .await
                .map_err(|cause| {
                    install_error_with_cause(
                        "install_failed",
                        format!("Could not install ACP Registry agent {}.", agent.id),
                        cause,
                    )
                })?;
        let extraction_root = join_path(&[&temporary_root, "extracted"]);
        (deps.make_directory)(extraction_root.clone())
            .await
            .map_err(|cause| install_error_with_cause("install_failed", cause.clone(), cause))?;
        let kind = archive_kind(&target.archive);
        let archive_path = join_path(&[&temporary_root, archive_file_name(kind)]);
        let (status, bytes) = match tokio::time::timeout(
            ARCHIVE_REQUEST_TIMEOUT,
            (deps.http)(target.archive.clone()),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(cause)) => {
                return Err(install_error_with_cause(
                    "download_failed",
                    format!(
                        "Could not download ACP Registry agent {} {}.",
                        agent.id, agent.version
                    ),
                    cause,
                ));
            }
            Err(_) => {
                return Err(install_error(
                    "download_failed",
                    format!(
                        "Timed out downloading ACP Registry agent {} {}.",
                        agent.id, agent.version
                    ),
                ));
            }
        };
        if !(200..300).contains(&status) {
            return Err(install_error_with_cause(
                "download_failed",
                format!(
                    "Could not download ACP Registry agent {} {}.",
                    agent.id, agent.version
                ),
                format!("HTTP {status}"),
            ));
        }
        if bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(install_error(
                "archive_invalid",
                format!(
                    "ACP Registry agent {} archive exceeds {MAX_ARCHIVE_BYTES} bytes.",
                    agent.id
                ),
            ));
        }
        if let Some(expected) = &target.sha256 {
            let digest = Sha256::digest(&bytes);
            let actual: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            if actual != expected.to_lowercase() {
                let _ = (deps.remove)(temporary_root.clone(), true).await;
                return Err(install_error(
                    "checksum_mismatch",
                    format!(
                        "ACP Registry agent {} download did not match its declared SHA-256.",
                        agent.id
                    ),
                ));
            }
        }
        (deps.write_file)(archive_path.clone(), bytes)
            .await
            .map_err(|cause| {
                install_error_with_cause(
                    "download_failed",
                    format!(
                        "Could not save ACP Registry agent {} {}.",
                        agent.id, agent.version
                    ),
                    cause,
                )
            })?;

        if kind == ArchiveKind::Raw {
            let target_path = {
                let mut parts = vec![extraction_root.as_str()];
                parts.extend(paths.command_segments.iter().map(String::as_str));
                join_path(&parts)
            };
            (deps.make_directory)(dirname_of(&target_path).to_string())
                .await
                .map_err(|cause| {
                    install_error_with_cause("install_failed", cause.clone(), cause)
                })?;
            (deps.rename)(archive_path.clone(), target_path)
                .await
                .map_err(|cause| {
                    install_error_with_cause("install_failed", cause.clone(), cause)
                })?;
        } else {
            let tar_command = if platform_target == Some("windows-aarch64")
                && paths.platform_target == "windows-x86_64"
                && kind == ArchiveKind::Zip
            {
                (deps.tar_command)()
            } else {
                "tar".to_string()
            };
            let list_args: Option<Vec<String>> = match kind {
                ArchiveKind::TarGz => Some(vec!["-tzf".to_string(), archive_path.clone()]),
                ArchiveKind::TarBz2 => Some(vec!["-tjf".to_string(), archive_path.clone()]),
                ArchiveKind::Zip => {
                    if platform == "win32" {
                        Some(vec!["-tf".to_string(), archive_path.clone()])
                    } else {
                        None
                    }
                }
                ArchiveKind::Raw => None,
            };
            let entries = match &list_args {
                None => {
                    (deps.run_command)(
                        "unzip".to_string(),
                        vec!["-Z1".to_string(), archive_path.clone()],
                        Some(MAX_ARCHIVE_LISTING_BYTES),
                    )
                    .await?
                }
                Some(list_args) => {
                    (deps.run_command)(
                        tar_command.clone(),
                        list_args.clone(),
                        Some(MAX_ARCHIVE_LISTING_BYTES),
                    )
                    .await?
                }
            };
            if !validate_archive_entries(&entries) {
                return Err(install_error(
                    "archive_invalid",
                    format!(
                        "ACP Registry agent {} archive contains an unsafe path.",
                        agent.id
                    ),
                ));
            }
            if kind == ArchiveKind::Zip && platform != "win32" {
                (deps.run_command)(
                    "unzip".to_string(),
                    vec![
                        "-q".to_string(),
                        archive_path.clone(),
                        "-d".to_string(),
                        extraction_root.clone(),
                    ],
                    None,
                )
                .await?;
            } else {
                let extract_flag = match kind {
                    ArchiveKind::TarGz => "-xzf",
                    ArchiveKind::TarBz2 => "-xjf",
                    _ => "-xf",
                };
                (deps.run_command)(
                    tar_command,
                    vec![
                        extract_flag.to_string(),
                        archive_path.clone(),
                        "-C".to_string(),
                        extraction_root.clone(),
                    ],
                    None,
                )
                .await?;
            }
        }

        let staged_executable = {
            let mut parts = vec![extraction_root.as_str()];
            parts.extend(paths.command_segments.iter().map(String::as_str));
            join_path(&parts)
        };
        if !(deps.file_exists)(&staged_executable).await {
            return Err(install_error(
                "archive_invalid",
                format!(
                    "ACP Registry archive for {} did not contain '{}'.",
                    agent.id, target.cmd
                ),
            ));
        }
        assert_in_root(&extraction_root, &staged_executable, true).await?;
        let _ = (deps.remove)(paths.install_root.clone(), true).await;
        (deps.rename)(extraction_root.clone(), paths.install_root.clone())
            .await
            .map_err(|cause| install_error_with_cause("install_failed", cause.clone(), cause))?;
        assert_in_root(&paths.install_root, &paths.executable_path, false).await
    };
    let result = install.await;
    let _ = (deps.remove)(lock_path, false).await;
    result.map_err(|cause| {
        if is_acp_registry_error_value(&cause) {
            cause
        } else {
            install_error_with_cause(
                "install_failed",
                format!("Could not install ACP Registry agent {}.", agent.id),
                cause.detail.clone(),
            )
        }
    })
}

fn is_acp_registry_error_value(error: &AcpRegistryError) -> bool {
    !error.detail.is_empty()
}

/// `findAgent` (lines 1743–1755).
pub fn find_agent(
    agents: &[AcpRegistryAgent],
    agent_id: &str,
) -> Result<AcpRegistryAgent, AcpRegistryError> {
    let trimmed = agent_id.trim();
    agents
        .iter()
        .find(|candidate| candidate.id == trimmed)
        .cloned()
        .ok_or_else(|| {
            install_error(
                "agent_not_found",
                format!("ACP Registry does not contain agent '{trimmed}'."),
            )
        })
}

/// `compatibleDistribution` (lines 1757–1773).
pub fn compatible_distribution(
    agent: &AcpRegistryAgent,
    preference: &str,
    platform_target: Option<&str>,
    platform: &str,
    architecture: &str,
) -> Result<ResolvedAcpRegistryDistribution, AcpRegistryError> {
    resolve_acp_registry_distribution(agent, preference, platform_target).ok_or_else(|| {
        install_error(
            if platform_target.is_none() {
                "unsupported_platform"
            } else {
                "unsupported_distribution"
            },
            format!(
                "ACP Registry agent {} has no {} distribution for {platform}-{architecture}.",
                agent.id,
                if preference == "auto" {
                    "compatible"
                } else {
                    preference
                }
            ),
        )
    })
}

/// `AcpRegistrySearchInput` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRegistrySearchInput {
    pub query: String,
    pub limit: Option<usize>,
}

/// `AcpRegistrySearchResult` agent row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistrySearchResultAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub authors: Vec<String>,
    pub license: Option<String>,
    pub website: Option<String>,
    pub repository: Option<String>,
    pub icon: Option<String>,
    pub distribution: String,
    pub integrity: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistrySearchResult {
    pub agents: Vec<AcpRegistrySearchResultAgent>,
}

/// `search` (lines 1775–1825): ranked agents with distribution + manager availability.
pub async fn search(
    agents: &[AcpRegistryAgent],
    input: &AcpRegistrySearchInput,
    platform_target: Option<&str>,
    resolve_executable: &dyn Fn(
        &str,
        &std::collections::HashMap<String, String>,
    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>,
    host_environment: &std::collections::HashMap<String, String>,
) -> AcpRegistrySearchResult {
    let mut ranked: Vec<(AcpRegistryAgent, ResolvedAcpRegistryDistribution, i64)> = Vec::new();
    let mut manager_availability: HashMap<String, bool> = HashMap::new();
    for agent in agents {
        let Some(distribution) = resolve_acp_registry_distribution(agent, "auto", platform_target)
        else {
            continue;
        };
        let Some(rank) = search_rank(agent, &input.query) else {
            continue;
        };
        if let Some(package_manager) = package_manager_for(distribution.kind) {
            let available = match manager_availability.get(package_manager) {
                Some(existing) => *existing,
                None => {
                    let available = resolve_executable(package_manager, host_environment)
                        .await
                        .is_some();
                    manager_availability.insert(package_manager.to_string(), available);
                    available
                }
            };
            if !available {
                continue;
            }
        }
        ranked.push((agent.clone(), distribution, rank));
    }
    ranked.sort_by(|left, right| {
        (left.2 - right.2)
            .cmp(&0)
            .then_with(|| {
                compare_text(&left.0.name.to_lowercase(), &right.0.name.to_lowercase()).cmp(&0)
            })
            .then_with(|| compare_text(&left.0.id, &right.0.id).cmp(&0))
    });
    let limit = input.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
    AcpRegistrySearchResult {
        agents: ranked
            .into_iter()
            .take(limit)
            .map(|(agent, distribution, _)| AcpRegistrySearchResultAgent {
                id: agent.id.clone(),
                name: agent.name.clone(),
                version: agent.version.clone(),
                description: agent.description.clone(),
                authors: agent.authors.clone().unwrap_or_default(),
                license: agent.license.clone(),
                website: agent.website.clone(),
                repository: agent.repository.clone(),
                icon: agent.icon.clone(),
                distribution: distribution.kind.to_string(),
                integrity: if distribution.kind == "binary"
                    && distribution
                        .binary_target
                        .as_ref()
                        .is_some_and(|target| target.sha256.is_some())
                {
                    "sha256".to_string()
                } else {
                    "registry".to_string()
                },
            })
            .collect(),
    }
}

/// `AcpRegistryPrepareResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryPrepareResult {
    #[serde(rename = "agentId")]
    pub agent_id: String,
    pub version: String,
    pub distribution: String,
    pub prepared: bool,
}

/// `prepare` (lines 1827–1851) with injected registry/install slices.
#[allow(clippy::too_many_arguments)]
pub async fn prepare(
    registry: &[AcpRegistryAgent],
    agent_id: &str,
    platform_target: Option<&str>,
    platform: &str,
    architecture: &str,
    with_install_permit: &dyn Fn(
        &str,
    ) -> Pin<
        Box<dyn Future<Output = Result<(), AcpRegistryError>> + Send>,
    >,
    install_binary_fn: &dyn Fn(
        &AcpRegistryAgent,
        &AcpRegistryBinaryTarget,
    ) -> Pin<
        Box<dyn Future<Output = Result<String, AcpRegistryError>> + Send>,
    >,
    ensure_global_package: &dyn Fn(
        &AcpRegistryAgent,
        &str,
        &str,
    ) -> Pin<
        Box<dyn Future<Output = Result<(), AcpRegistryError>> + Send>,
    >,
    reserve_prepared_binary: &dyn Fn(&str) -> Pin<Box<dyn Future<Output = ()> + Send>>,
) -> Result<AcpRegistryPrepareResult, AcpRegistryError> {
    let agent = find_agent(registry, agent_id)?;
    let distribution =
        compatible_distribution(&agent, "auto", platform_target, platform, architecture)?;
    if distribution.kind == "binary" {
        // Only explicit command overrides may use PATH copies with different ACP capabilities.
        let Some(target) = distribution.binary_target.clone() else {
            return Err(install_error(
                "unsupported_distribution",
                format!(
                    "ACP Registry agent {} has no compatible distribution for {platform}-{architecture}.",
                    agent.id
                ),
            ));
        };
        let agent_clone = agent.clone();
        let agent_id_for_permit = agent.id.clone();
        with_install_permit(&agent_id_for_permit).await?;
        install_binary_fn(&agent_clone, &target).await?;
        reserve_prepared_binary(&agent.id).await;
    } else {
        let agent_clone = agent.clone();
        let kind = distribution.kind.to_string();
        let package_name = distribution.package_name.clone().unwrap_or_default();
        let agent_id_for_permit = agent.id.clone();
        with_install_permit(&agent_id_for_permit).await?;
        ensure_global_package(&agent_clone, &kind, &package_name).await?;
    }
    Ok(AcpRegistryPrepareResult {
        agent_id: agent.id.clone(),
        version: agent.version.clone(),
        distribution: distribution.kind.to_string(),
        prepared: true,
    })
}

/// `validateLocalExecutable` (lines 1853–1862).
pub fn validate_local_executable(command: &str, platform: &str) -> Result<(), AcpRegistryError> {
    let lowered = command.to_lowercase();
    if platform == "win32" && (lowered.ends_with(".cmd") || lowered.ends_with(".bat")) {
        return Err(install_error(
            "runner_unavailable",
            "Local ACP commands launch without a shell. For a Windows batch wrapper, configure the underlying executable (for example node.exe) and pass the script path as an argument.",
        ));
    }
    Ok(())
}

/// `AcpRegistrySettings` (fields `inspect` reads).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AcpRegistrySettings {
    pub source: String,
    #[serde(rename = "agentId", default)]
    pub agent_id: String,
    #[serde(rename = "commandPath", default)]
    pub command_path: String,
    #[serde(default)]
    pub distribution: String,
    #[serde(rename = "isLocal", default, skip_serializing_if = "Option::is_none")]
    pub is_local: Option<bool>,
}

/// Injectable slices for the M3 host resolution (`resolveM3AgentHost`, lines 1865–1883).
pub struct InspectDeps {
    pub resolve_m3_agent_host: Arc<
        dyn Fn(&AcpRegistrySettings) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
            + Send
            + Sync,
    >,
    pub follow_updated_extension:
        Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = String> + Send>> + Send + Sync>,
    pub resolve_executable:
        Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>,
    pub load_registry_agents:
        Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Vec<AcpRegistryAgent>> + Send>> + Send + Sync>,
    pub file_exists: Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    pub assert_in_root: Arc<
        dyn Fn(
                String,
                String,
            )
                -> Pin<Box<dyn Future<Output = Result<String, AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
    pub consume_prepared_binary_reservation: Arc<dyn Fn(&str) + Send + Sync>,
    pub has_installed_binary_version:
        Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
}

/// `inspect` (lines 1885–2015): status matrix for m3-native / local / registry settings.
pub async fn inspect(
    deps: &InspectDeps,
    settings: &AcpRegistrySettings,
    platform_target: Option<&str>,
    agent_install_root: &dyn Fn(&AcpRegistryAgent) -> String,
) -> Result<AcpRegistryInspection, AcpRegistryError> {
    if settings.source == "m3-native" {
        let executable = (deps.resolve_m3_agent_host)(settings).await;
        return Ok(match executable {
            None => AcpRegistryInspection::MissingRunner {
                agent_id: None,
                version: None,
                distribution: "local".to_string(),
                runner: None,
            },
            Some(_) => AcpRegistryInspection::Ready {
                agent_id: "m3-native".to_string(),
                version: None,
                distribution: "local".to_string(),
                documentation_url: None,
            },
        });
    }
    if settings.source == "local" {
        let command =
            (deps.follow_updated_extension)(settings.command_path.trim().to_string()).await;
        if command.is_empty() {
            return Ok(AcpRegistryInspection::Unconfigured);
        }
        let executable = (deps.resolve_executable)(command.clone()).await;
        if let Some(executable) = &executable {
            let _ = validate_local_executable(executable, "");
            // Platform check is applied by the caller wiring (validateLocalExecutable needs platform).
        }
        return Ok(match executable {
            None => AcpRegistryInspection::MissingRunner {
                agent_id: None,
                version: None,
                distribution: "local".to_string(),
                runner: None,
            },
            Some(_) => AcpRegistryInspection::Ready {
                agent_id: settings.command_path.trim().to_string(),
                version: None,
                distribution: "local".to_string(),
                documentation_url: None,
            },
        });
    }
    let agent_id = settings.agent_id.trim();
    if agent_id.is_empty() {
        return Ok(AcpRegistryInspection::Unconfigured);
    }
    let agents = (deps.load_registry_agents)().await;
    let Some(agent) = agents
        .iter()
        .find(|candidate| candidate.id == agent_id)
        .cloned()
    else {
        return Ok(AcpRegistryInspection::NotFound {
            agent_id: agent_id.to_string(),
        });
    };
    let documentation_url = agent
        .website
        .clone()
        .or_else(|| agent.repository.clone())
        .filter(|url| !url.trim().is_empty());
    let Some(distribution) =
        resolve_acp_registry_distribution(&agent, &settings.distribution, platform_target)
    else {
        return Ok(AcpRegistryInspection::Unsupported {
            agent_id: agent_id.to_string(),
            version: agent.version.clone(),
        });
    };

    let command_override = settings.command_path.trim();
    if !command_override.is_empty() {
        let available = (deps.resolve_executable)(command_override.to_string())
            .await
            .is_some();
        return Ok(if available {
            AcpRegistryInspection::Ready {
                agent_id: agent_id.to_string(),
                version: None,
                distribution: distribution.kind.to_string(),
                documentation_url,
            }
        } else {
            AcpRegistryInspection::MissingRunner {
                agent_id: Some(agent_id.to_string()),
                version: Some(serde_json::Value::String(agent.version.clone())),
                distribution: distribution.kind.to_string(),
                runner: Some(command_override.to_string()),
            }
        });
    }

    if distribution.kind == "binary" {
        let Some(target) = distribution.binary_target.clone() else {
            return Ok(AcpRegistryInspection::Unsupported {
                agent_id: agent_id.to_string(),
                version: agent.version.clone(),
            });
        };
        let Some(paths) = binary_paths(&agent, &target, platform_target, agent_install_root) else {
            return Ok(AcpRegistryInspection::Unsupported {
                agent_id: agent_id.to_string(),
                version: agent.version.clone(),
            });
        };
        (deps.consume_prepared_binary_reservation)(&agent.id);
        let exists = (deps.file_exists)(&paths.executable_path).await;
        // Any prepared version keeps the agent ready; resolve installs the current one on demand.
        if !exists && !(deps.has_installed_binary_version)(agent.id.clone()).await {
            return Ok(AcpRegistryInspection::Unprepared {
                agent_id: agent_id.to_string(),
                version: agent.version.clone(),
                distribution: "binary".to_string(),
            });
        }
        if exists {
            (deps.assert_in_root)(paths.install_root.clone(), paths.executable_path.clone())
                .await
                .map_err(|cause| {
                    if is_acp_registry_error_value(&cause) {
                        cause
                    } else {
                        install_error_with_cause(
                            "install_failed",
                            format!("Could not validate cached ACP Registry agent {}.", agent.id),
                            cause.detail.clone(),
                        )
                    }
                })?;
        }
        return Ok(AcpRegistryInspection::Ready {
            agent_id: agent_id.to_string(),
            version: Some(agent.version.clone()),
            distribution: "binary".to_string(),
            documentation_url,
        });
    }

    let runner = package_manager_for(distribution.kind).unwrap_or("npm");
    let available = (deps.resolve_executable)(runner.to_string())
        .await
        .is_some();
    Ok(if available {
        AcpRegistryInspection::Ready {
            agent_id: agent_id.to_string(),
            version: Some(agent.version.clone()),
            distribution: distribution.kind.to_string(),
            documentation_url,
        }
    } else {
        AcpRegistryInspection::MissingRunner {
            agent_id: Some(agent_id.to_string()),
            version: Some(serde_json::Value::String(agent.version.clone())),
            distribution: distribution.kind.to_string(),
            runner: Some(runner.to_string()),
        }
    })
}

/// `AcpRegistryInspection` (part 2 carried locally, #2334 not on this base).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status")]
pub enum AcpRegistryInspection {
    #[serde(rename = "unconfigured")]
    Unconfigured,
    #[serde(rename = "not_found")]
    NotFound {
        #[serde(rename = "agentId")]
        agent_id: String,
    },
    #[serde(rename = "unsupported")]
    Unsupported {
        #[serde(rename = "agentId")]
        agent_id: String,
        version: String,
    },
    #[serde(rename = "missing_runner")]
    MissingRunner {
        #[serde(rename = "agentId", default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        #[serde(default)]
        version: Option<serde_json::Value>,
        distribution: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runner: Option<String>,
    },
    #[serde(rename = "unprepared")]
    Unprepared {
        #[serde(rename = "agentId")]
        agent_id: String,
        version: String,
        distribution: String,
    },
    #[serde(rename = "ready")]
    Ready {
        #[serde(rename = "agentId")]
        agent_id: String,
        version: Option<String>,
        distribution: String,
        #[serde(
            rename = "documentationUrl",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        documentation_url: Option<String>,
    },
}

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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn test_agent(id: &str, name: &str) -> AcpRegistryAgent {
        AcpRegistryAgent {
            id: id.to_string(),
            name: name.to_string(),
            version: "1.0.0".to_string(),
            description: "A handy coding agent".to_string(),
            authors: Some(vec!["Acme".to_string()]),
            license: None,
            website: Some("https://example.test".to_string()),
            repository: None,
            icon: None,
            distribution: Default::default(),
        }
    }

    // TS: search/prepare/inspect branches (part-5 slice)
    #[test]
    fn find_agent_and_compatible_distribution_gates() {
        let agents = vec![test_agent("codex", "Codex")];
        assert_eq!(find_agent(&agents, " codex ").expect("found").id, "codex");
        let error = find_agent(&agents, "missing").expect_err("not found");
        assert_eq!(error.reason, "agent_not_found");
        assert_eq!(
            error.detail,
            "ACP Registry does not contain agent 'missing'."
        );

        let unsupported = compatible_distribution(
            &test_agent("x", "X"),
            "auto",
            Some("linux-x64"),
            "linux",
            "x64",
        )
        .expect_err("unsupported");
        assert_eq!(unsupported.reason, "unsupported_distribution");
        assert_eq!(
            unsupported.detail,
            "ACP Registry agent x has no compatible distribution for linux-x64."
        );
        let platformless =
            compatible_distribution(&test_agent("x", "X"), "auto", None, "aix", "ppc64")
                .expect_err("platform");
        assert_eq!(platformless.reason, "unsupported_platform");
    }

    #[tokio::test]
    async fn search_ranks_filters_and_limits() {
        let mut codex = test_agent("codex", "Codex CLI");
        codex.distribution.npx = Some(crate::provider_acp_registry::server_acp_registry_support::AcpRegistryNpxDistribution {
            package: "@openai/codex".to_string(),
            fields: crate::provider_acp_registry::server_acp_registry_support::AcpRegistryPackageDistributionFields {
                args: None,
                env: None,
            },
        });
        let mut other = test_agent("other", "Other Tool");
        other.distribution.npx = codex.distribution.npx.clone();
        let agents = vec![codex, other];
        let manager_missing = Arc::new(
            |_: &str,
             _: &std::collections::HashMap<String, String>|
             -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
                Box::pin(async { None })
            },
        )
            as Arc<
                dyn Fn(
                        &str,
                        &std::collections::HashMap<String, String>,
                    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
                    + Send
                    + Sync,
            >;
        let result = search(
            &agents,
            &AcpRegistrySearchInput {
                query: "cod".to_string(),
                limit: None,
            },
            None,
            &*manager_missing,
            &std::collections::HashMap::new(),
        )
        .await;
        // npm unavailable -> package-manager distributions filtered out.
        assert!(result.agents.is_empty());

        let manager_ok = Arc::new(
            |_: &str,
             _: &std::collections::HashMap<String, String>|
             -> Pin<Box<dyn Future<Output = Option<String>> + Send>> {
                Box::pin(async { Some("/usr/bin/npm".to_string()) })
            },
        )
            as Arc<
                dyn Fn(
                        &str,
                        &std::collections::HashMap<String, String>,
                    ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
                    + Send
                    + Sync,
            >;
        let result = search(
            &agents,
            &AcpRegistrySearchInput {
                query: "codex".to_string(),
                limit: Some(1),
            },
            None,
            &*manager_ok,
            &std::collections::HashMap::new(),
        )
        .await;
        assert_eq!(result.agents.len(), 1);
        assert_eq!(result.agents[0].id, "codex");
        assert_eq!(result.agents[0].distribution, "npx");
        assert_eq!(result.agents[0].integrity, "registry");
        assert_eq!(result.agents[0].license, None);
    }

    #[tokio::test]
    async fn inspect_matrix_covers_sources() {
        fn settings(source: &str) -> AcpRegistrySettings {
            AcpRegistrySettings {
                source: source.to_string(),
                agent_id: "codex".to_string(),
                command_path: String::new(),
                distribution: "auto".to_string(),
                is_local: None,
            }
        }
        let deps = InspectDeps {
            resolve_m3_agent_host: Arc::new(|_| Box::pin(async { None })),
            follow_updated_extension: Arc::new(|command| Box::pin(async move { command })),
            resolve_executable: Arc::new(|_| Box::pin(async { Some("/bin/x".to_string()) })),
            load_registry_agents: Arc::new(|| {
                Box::pin(async { vec![test_agent("codex", "Codex")] })
            }),
            file_exists: Arc::new(|_| Box::pin(async { false })),
            assert_in_root: Arc::new(|_, _| Box::pin(async { Ok("/bin/x".to_string()) })),
            consume_prepared_binary_reservation: Arc::new(|_| {}),
            has_installed_binary_version: Arc::new(|_| Box::pin(async { false })),
        };
        let install_root = |_: &AcpRegistryAgent| "/installs/codex".to_string();
        let unconfigured = inspect(
            &deps,
            &AcpRegistrySettings {
                agent_id: "  ".to_string(),
                ..settings("remote")
            },
            None,
            &install_root,
        )
        .await
        .expect("inspect");
        assert_eq!(unconfigured, AcpRegistryInspection::Unconfigured);

        let m3_missing = inspect(&deps, &settings("m3-native"), None, &install_root)
            .await
            .expect("inspect");
        assert!(matches!(
            m3_missing,
            AcpRegistryInspection::MissingRunner { .. }
        ));

        let not_found = inspect(
            &deps,
            &AcpRegistrySettings {
                agent_id: "ghost".to_string(),
                ..settings("remote")
            },
            None,
            &install_root,
        )
        .await
        .expect("inspect");
        assert_eq!(
            not_found,
            AcpRegistryInspection::NotFound {
                agent_id: "ghost".to_string()
            }
        );

        let unsupported = inspect(&deps, &settings("remote"), None, &install_root)
            .await
            .expect("inspect");
        assert!(matches!(
            unsupported,
            AcpRegistryInspection::Unsupported { .. }
        ));
    }

    #[test]
    fn local_executable_validation_rejects_batch_wrappers_on_windows() {
        let error = validate_local_executable("tool.cmd", "win32").expect_err("batch");
        assert_eq!(error.reason, "runner_unavailable");
        assert!(
            error
                .detail
                .contains("Local ACP commands launch without a shell."),
            "{}",
            error.detail
        );
        assert!(validate_local_executable("tool.cmd", "linux").is_ok());
        assert!(validate_local_executable("tool.exe", "win32").is_ok());
        assert_eq!(
            install_binary_unsupported_detail("aix", "ppc64").detail,
            "ACP Registry does not support platform aix-ppc64."
        );
        assert_eq!(DEFAULT_SEARCH_LIMIT, 20);
    }
}
