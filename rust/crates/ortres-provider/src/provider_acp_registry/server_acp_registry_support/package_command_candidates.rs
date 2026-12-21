#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` lines 302–605 (part 2 of 5).
//!
//! Declarations: `packageCommandCandidates`, `readEnvironmentPath`,
//! `withoutNpmPrefix`, `withPreferredPath`,
//! `acpRegistryManagedBinaryDirectories`, `ResolvedAcpRegistryDistribution`,
//! `resolveAcpRegistryDistribution`, `ResolvedAcpRegistryAgent`,
//! `AcpRegistryInspection`, `AcpRegistryCatalog`, `layer`, `layerFromHost`,
//! `AcpRegistryCatalogOptions`, `UNPACKING_AGENT_IDS`, plus
//! `INSTALL_LOCK_RETRY_COUNT`/`INSTALL_LOCK_RETRY_DELAY`/`INSTALL_LOCK_STALE_MS`/
//! `PREPARED_BINARY_RESERVATION_MS`, `isAlreadyExists`, and
//! `normalizeRegistryCommandPath`. Part 1 (`mod.rs`, #2265) holds the shared
//! registry/agent/distribution types. Effects become futures over injected
//! filesystem slices.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::de::Error as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AcpRegistryAgent, AcpRegistryBinaryTarget, AcpRegistryPackageInstallReceipt,
    AcpRegistryPlatformTarget, is_package_command_name, resolve_acp_registry_platform_target,
    resolve_acp_registry_platform_target_candidates,
};

/// `packageCommandCandidates` (lines 302–314).
pub fn package_command_candidates(agent: &AcpRegistryAgent, package_name: &str) -> Vec<String> {
    let unscoped_package_name = package_name
        .rsplit('/')
        .next()
        .unwrap_or(package_name)
        .to_string();
    let without_acp_suffix = unscoped_package_name
        .strip_suffix("-acp")
        .unwrap_or(&unscoped_package_name)
        .to_string();
    let mut candidates: Vec<String> = Vec::new();
    for candidate in [agent.id.clone(), unscoped_package_name, without_acp_suffix] {
        if is_package_command_name(&candidate) && !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// `readEnvironmentPath` (lines 316–325).
pub fn read_environment_path(
    environment: &HashMap<String, String>,
    platform: &str,
) -> Option<String> {
    if platform != "win32" {
        return environment.get("PATH").cloned();
    }
    environment.get("PATH").cloned().or_else(|| {
        environment
            .iter()
            .find(|(key, _)| key.to_lowercase() == "path")
            .map(|(_, value)| value.clone())
    })
}

/// `withoutNpmPrefix` (lines 328–336): Windows env keys are case-insensitive, and an inherited NPM_CONFIG_PREFIX would win over ours.
pub fn without_npm_prefix(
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

/// `mergePathEntries` (shared/shell): deduped PATH join with the platform separator.
pub fn merge_path_entries(directory: &str, existing: Option<&str>, platform: &str) -> String {
    let separator = if platform == "win32" { ";" } else { ":" };
    let mut entries: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let push = |entries: &mut Vec<String>, seen: &mut HashSet<String>, entry: &str| {
        let trimmed = if platform == "win32" {
            entry.trim()
        } else {
            entry
        };
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            entries.push(trimmed.to_string());
        }
    };
    for path_value in [directory, existing.unwrap_or("")] {
        if path_value.is_empty() {
            continue;
        }
        for entry in path_value.split(separator) {
            push(&mut entries, &mut seen, entry);
        }
    }
    entries.join(separator)
}

/// `withPreferredPath` (lines 338–347).
pub fn with_preferred_path(
    environment: &HashMap<String, String>,
    directory: &str,
    platform: &str,
) -> HashMap<String, String> {
    let mut next = environment.clone();
    next.insert(
        "PATH".to_string(),
        merge_path_entries(
            directory,
            read_environment_path(environment, platform).as_deref(),
            platform,
        ),
    );
    next
}

/// `AcpRegistryPackageInstallReceipt`.
pub type PackageInstallReceipt = AcpRegistryPackageInstallReceipt;

/// `decodePackageInstallReceipt`.
pub fn decode_package_install_receipt(json: &str) -> Option<PackageInstallReceipt> {
    AcpRegistryPackageInstallReceipt::decode_json(json)
}

fn encode_uri_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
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

fn locale_numeric_compare(left: &str, right: &str) -> std::cmp::Ordering {
    // JS `toSorted` with `{ numeric: true }`: digit runs compare numerically.
    let mut left_chars = left.chars().peekable();
    let mut right_chars = right.chars().peekable();
    loop {
        match (left_chars.peek(), right_chars.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(a), Some(b)) => {
                if a.is_ascii_digit() && b.is_ascii_digit() {
                    let mut a_num = String::new();
                    let mut b_num = String::new();
                    while let Some(&digit) = left_chars.peek() {
                        if !digit.is_ascii_digit() {
                            break;
                        }
                        a_num.push(digit);
                        left_chars.next();
                    }
                    while let Some(&digit) = right_chars.peek() {
                        if !digit.is_ascii_digit() {
                            break;
                        }
                        b_num.push(digit);
                        right_chars.next();
                    }
                    let a_value: u64 = a_num.trim_start_matches('0').parse().unwrap_or(0);
                    let b_value: u64 = b_num.trim_start_matches('0').parse().unwrap_or(0);
                    match a_value.cmp(&b_value) {
                        std::cmp::Ordering::Equal => continue,
                        ordering => return ordering,
                    }
                }
                if a != b {
                    return a.cmp(b);
                }
                left_chars.next();
                right_chars.next();
            }
        }
    }
}

pub type ManagedBinaryReadDirectoryFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
        + Send
        + Sync,
>;
pub type ManagedBinaryReadFileFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync,
>;
pub type ManagedBinaryFileExistsFn =
    Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;
pub type ManagedBinaryDecodeCachedAgentsFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Vec<AcpRegistryAgent>> + Send>> + Send + Sync,
>;

/// Filesystem slices for `acpRegistryManagedBinaryDirectories`.
pub struct ManagedBinaryDirsDeps {
    pub read_directory: ManagedBinaryReadDirectoryFn,
    pub read_file: ManagedBinaryReadFileFn,
    pub file_exists: ManagedBinaryFileExistsFn,
    pub decode_cached_agents: ManagedBinaryDecodeCachedAgentsFn,
}

/// `acpRegistryManagedBinaryDirectories` (lines 349–438).
pub async fn acp_registry_managed_binary_directories(
    deps: &ManagedBinaryDirsDeps,
    cache_dir: &str,
    tools_dir: &str,
    platform: &str,
    architecture: &str,
) -> Vec<String> {
    let target = resolve_acp_registry_platform_target(platform, architecture);
    let registry_directory = join_path(&[cache_dir, "acp-registry"]);
    let installs_directory = tools_dir.to_string();
    let package_receipts_directory = join_path(&[&registry_directory, "package-installs"]);

    let mut directories: Vec<String> = Vec::new();
    let mut receipt_files = (deps.read_directory)(package_receipts_directory.clone())
        .await
        .unwrap_or_default();
    receipt_files.sort();
    for receipt_file in &receipt_files {
        let receipt_path = join_path(&[&package_receipts_directory, receipt_file]);
        let Ok(raw) = (deps.read_file)(receipt_path).await else {
            continue;
        };
        let Some(receipt) = decode_package_install_receipt(&raw) else {
            continue;
        };
        let expected_bin = {
            let encoded_version = encode_uri_component(&receipt.agent_version);
            let mut parts = vec![
                installs_directory.as_str(),
                receipt.agent_id.as_str(),
                encoded_version.as_str(),
                if receipt.distribution == "npx" {
                    "npm"
                } else {
                    "python"
                },
            ];
            if !(receipt.distribution == "npx" && platform == "win32") {
                parts.push("bin");
            }
            join_path(&parts)
        };
        if receipt.bin_directory == expected_bin
            && dirname_of(&receipt.executable_path) == receipt.bin_directory
            && (deps.file_exists)(&receipt.executable_path).await
        {
            directories.push(receipt.bin_directory);
        }
    }

    let Some(target) = target else {
        return dedupe(directories);
    };
    let registry_json_path = join_path(&[&registry_directory, "registry.json"]);
    let cached_agents = (deps.decode_cached_agents)(registry_json_path).await;
    let cached_by_install: HashMap<String, AcpRegistryAgent> = cached_agents
        .into_iter()
        .map(|agent| {
            (
                format!("{}\u{0}{}", agent.id, encode_uri_component(&agent.version)),
                agent,
            )
        })
        .collect();

    let mut agent_names = (deps.read_directory)(installs_directory.clone())
        .await
        .unwrap_or_default();
    agent_names.sort();
    for agent in &agent_names {
        let versions_dir = join_path(&[&installs_directory, agent]);
        let mut versions = (deps.read_directory)(versions_dir.clone())
            .await
            .unwrap_or_default();
        versions.sort_by(|left, right| locale_numeric_compare(right, left));
        for version in &versions {
            for candidate_target in resolve_acp_registry_platform_target_candidates(Some(target)) {
                let install_root =
                    join_path(&[&installs_directory, agent, version, candidate_target]);
                if !(deps.file_exists)(&install_root).await {
                    continue;
                }
                let binary_target = cached_by_install
                    .get(&format!("{agent}\u{0}{version}"))
                    .and_then(|cached| {
                        cached
                            .distribution
                            .binary
                            .as_ref()
                            .and_then(|binary| binary.get(candidate_target))
                    });
                let command_segments = binary_target
                    .and_then(|binary_target| normalize_registry_command_path(&binary_target.cmd));
                let directory = match &command_segments {
                    None => install_root.clone(),
                    Some(segments) => {
                        let parent_segments = &segments[..segments.len().saturating_sub(1)];
                        let mut parts = vec![install_root.as_str()];
                        parts.extend(parent_segments.iter().map(String::as_str));
                        join_path(&parts)
                    }
                };
                if (deps.file_exists)(&directory).await {
                    directories.push(directory);
                }
            }
        }
    }
    dedupe(directories)
}

fn dedupe(values: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for value in values {
        if seen.insert(value.clone()) {
            out.push(value);
        }
    }
    out
}

/// `AcpRegistryDistributionKind`.
pub type AcpRegistryDistributionKind = String;

/// `AcpRegistryDistributionPreference`.
pub type AcpRegistryDistributionPreference = String;

/// `ResolvedAcpRegistryDistribution` (lines 440–446).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpRegistryDistribution {
    pub kind: AcpRegistryDistributionKind,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub binary_target: Option<AcpRegistryBinaryTarget>,
    pub package_name: Option<String>,
}

/// `resolveAcpRegistryDistribution` (lines 448–487).
pub fn resolve_acp_registry_distribution(
    agent: &AcpRegistryAgent,
    preference: &str,
    platform_target: Option<AcpRegistryPlatformTarget>,
) -> Option<ResolvedAcpRegistryDistribution> {
    let binary = resolve_acp_registry_platform_target_candidates(platform_target)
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
                kind: kind.to_string(),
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
                kind: kind.to_string(),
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
                kind: kind.to_string(),
                args: uvx.fields.args.clone().unwrap_or_default(),
                env: uvx.fields.env.clone().unwrap_or_default(),
                binary_target: None,
                package_name: Some(uvx.package.clone()),
            });
        }
    }
    None
}

/// `ResolvedAcpRegistryAgent` (lines 489–493): spawn input modelled as a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpRegistryAgent {
    pub agent: Option<AcpRegistryAgent>,
    pub distribution: String,
    pub spawn: Value,
}

/// `AcpRegistryInspection` (lines 495–527).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
        #[serde(rename = "agentId")]
        agent_id: String,
        version: String,
        distribution: String,
        runner: String,
    },
    #[serde(rename = "missing_runner")]
    MissingLocalRunner {
        version: Option<Value>,
        distribution: String,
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

impl<'de> Deserialize<'de> for AcpRegistryInspection {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawInspection {
            status: String,
            #[serde(rename = "agentId")]
            agent_id: Option<String>,
            version: Option<Value>,
            distribution: Option<String>,
            runner: Option<String>,
            #[serde(rename = "documentationUrl")]
            documentation_url: Option<String>,
        }

        fn required_value<E: serde::de::Error>(
            value: Option<String>,
            field: &'static str,
        ) -> Result<String, E> {
            value.ok_or_else(|| E::missing_field(field))
        }

        fn required_version<E: serde::de::Error>(value: Option<Value>) -> Result<String, E> {
            match value {
                Some(Value::String(version)) => Ok(version),
                Some(_) => Err(E::invalid_type(
                    serde::de::Unexpected::Other("non-string version"),
                    &"a string",
                )),
                None => Err(E::missing_field("version")),
            }
        }

        fn optional_version<E: serde::de::Error>(
            value: Option<Value>,
        ) -> Result<Option<String>, E> {
            match value {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(version)) => Ok(Some(version)),
                Some(_) => Err(E::invalid_type(
                    serde::de::Unexpected::Other("non-string version"),
                    &"a string or null",
                )),
            }
        }

        let RawInspection {
            status,
            agent_id,
            version,
            distribution,
            runner,
            documentation_url,
        } = RawInspection::deserialize(deserializer)?;
        match status.as_str() {
            "unconfigured" => Ok(Self::Unconfigured),
            "not_found" => Ok(Self::NotFound {
                agent_id: required_value(agent_id, "agentId")?,
            }),
            "unsupported" => Ok(Self::Unsupported {
                agent_id: required_value(agent_id, "agentId")?,
                version: required_version(version)?,
            }),
            "missing_runner" => {
                let distribution = required_value(distribution, "distribution")?;
                if distribution == "local" && agent_id.is_none() && runner.is_none() {
                    return Ok(Self::MissingLocalRunner {
                        version: version.filter(|value| !value.is_null()),
                        distribution,
                    });
                }
                Ok(Self::MissingRunner {
                    agent_id: required_value(agent_id, "agentId")?,
                    version: required_version(version)?,
                    distribution,
                    runner: required_value(runner, "runner")?,
                })
            }
            "unprepared" => Ok(Self::Unprepared {
                agent_id: required_value(agent_id, "agentId")?,
                version: required_version(version)?,
                distribution: required_value(distribution, "distribution")?,
            }),
            "ready" => Ok(Self::Ready {
                agent_id: required_value(agent_id, "agentId")?,
                version: optional_version(version)?,
                distribution: required_value(distribution, "distribution")?,
                documentation_url,
            }),
            other => Err(D::Error::unknown_variant(
                other,
                &[
                    "unconfigured",
                    "not_found",
                    "unsupported",
                    "missing_runner",
                    "unprepared",
                    "ready",
                ],
            )),
        }
    }
}

/// `AcpRegistryCatalog` service surface (lines 529–551).
pub trait AcpRegistryCatalogService: Send + Sync {
    fn search(&self, input: &serde_json::Value) -> Result<serde_json::Value, String>;
    fn prepare(&self, input: &serde_json::Value) -> Result<serde_json::Value, String>;
    fn inspect(
        &self,
        settings: &AcpRegistryCatalogOptions,
        environment: Option<&HashMap<String, String>>,
    ) -> Result<AcpRegistryInspection, String>;
}

pub fn layer_from_host<S>(service: S) -> S {
    service
}

pub fn layer<S>(service: S) -> S {
    service
}

/// `AcpRegistryCatalogOptions` (lines 572–578).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AcpRegistryCatalogOptions {
    #[serde(rename = "cacheDir")]
    pub cache_dir: String,
    #[serde(rename = "toolsDir")]
    pub tools_dir: String,
    /// Owns the temp files of agents whose unpacker cannot clean up after a kill.
    #[serde(
        rename = "runtimeTempDir",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub runtime_temp_dir: Option<String>,
    #[serde(
        rename = "registryUrl",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub registry_url: Option<String>,
}

// Unpacks about 140 MB into TEMP on every launch and cannot remove it when the process is killed.
pub const UNPACKING_AGENT_IDS: [&str; 1] = ["antigravity-acp"];

pub fn is_unpacking_agent(agent_id: &str) -> bool {
    UNPACKING_AGENT_IDS.contains(&agent_id)
}

pub const INSTALL_LOCK_RETRY_COUNT: u64 = 300;
pub const INSTALL_LOCK_RETRY_DELAY: &str = "100 millis";
pub const INSTALL_LOCK_STALE_MS: i64 = 5 * 60 * 1_000;
pub const PREPARED_BINARY_RESERVATION_MS: i64 = 30 * 1_000;

/// `isAlreadyExists` (lines 588–590).
pub fn is_already_exists(reason_tag: &str) -> bool {
    reason_tag == "AlreadyExists"
}

/// `normalizeRegistryCommandPath` (lines 592–604).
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_acp_registry::server_acp_registry_support::{
        AcpRegistryBinaryTarget as BinaryTarget, AcpRegistryDistribution as Distribution,
        AcpRegistryNpxDistribution, AcpRegistryPackageDistributionFields,
    };

    fn make_agent(id: &str) -> AcpRegistryAgent {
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
            distribution: Distribution::default(),
        }
    }

    // TS: packageCommandCandidates / env helpers (part-2 slice)
    #[test]
    fn package_command_candidates_dedupe_and_strip_acp_suffix() {
        let mut agent = make_agent("my-agent");
        assert_eq!(
            package_command_candidates(&agent, "@scope/my-agent-acp"),
            ["my-agent", "my-agent-acp"]
        );
        agent.id = "other-agent".to_string();
        assert_eq!(
            package_command_candidates(&agent, "@openai/codex-acp"),
            ["other-agent", "codex-acp", "codex"]
        );
        let scoped = make_agent("x");
        assert_eq!(package_command_candidates(&scoped, "plain"), ["x", "plain"]);
        assert_eq!(package_command_candidates(&scoped, "@scope/"), ["x"]);
    }

    #[test]
    fn environment_path_helpers_follow_platform_rules() {
        let env: HashMap<String, String> = HashMap::from([
            ("PATH".to_string(), "/usr/bin".to_string()),
            ("NPM_CONFIG_PREFIX".to_string(), "/bad".to_string()),
            ("npm_config_prefix".to_string(), "/also-bad".to_string()),
        ]);
        assert_eq!(
            read_environment_path(&env, "linux").as_deref(),
            Some("/usr/bin")
        );
        let path_only: HashMap<String, String> =
            HashMap::from([("path".to_string(), r"C:\bin".to_string())]);
        assert_eq!(
            read_environment_path(&path_only, "win32").as_deref(),
            Some(r"C:\bin")
        );
        assert_eq!(read_environment_path(&path_only, "linux"), None);
        let without = without_npm_prefix(&env, "win32");
        assert!(!without.contains_key("NPM_CONFIG_PREFIX"));
        assert!(!without.contains_key("npm_config_prefix"));
        assert!(without.contains_key("PATH"));
        assert_eq!(without_npm_prefix(&env, "linux").len(), 3);

        let preferred = with_preferred_path(&env, "/opt/bin", "linux");
        assert!(
            preferred["PATH"].starts_with("/opt/bin:"),
            "{}",
            preferred["PATH"]
        );
        let win_preferred = with_preferred_path(&path_only, r"C:\new", "win32");
        assert!(
            win_preferred["PATH"].starts_with(r"C:\new;"),
            "{}",
            win_preferred["PATH"]
        );
    }

    #[test]
    fn distribution_resolution_prefers_binary_then_fallbacks() {
        let mut agent = make_agent("codex");
        agent.distribution.binary = Some(HashMap::from([(
            "linux-x64".to_string(),
            BinaryTarget {
                archive: "https://example.test/a.tgz".to_string(),
                cmd: "bin/codex".to_string(),
                sha256: None,
                args: Some(vec!["acp".to_string()]),
                env: Some(HashMap::from([("K".to_string(), "V".to_string())])),
            },
        )]));
        agent.distribution.npx = Some(AcpRegistryNpxDistribution {
            package: "@openai/codex".to_string(),
            fields: AcpRegistryPackageDistributionFields {
                args: Some(vec!["--flag".to_string()]),
                env: None,
            },
        });
        let resolved =
            resolve_acp_registry_distribution(&agent, "auto", Some("linux-x64")).expect("resolved");
        assert_eq!(resolved.kind, "binary");
        assert_eq!(resolved.args, ["acp"]);
        assert_eq!(resolved.env.get("K").map(String::as_str), Some("V"));
        assert!(resolved.binary_target.is_some());

        let npx = resolve_acp_registry_distribution(&agent, "npx", Some("linux-x64")).expect("npx");
        assert_eq!(npx.kind, "npx");
        assert_eq!(npx.package_name.as_deref(), Some("@openai/codex"));

        let none = resolve_acp_registry_distribution(&agent, "uvx", Some("linux-x64"));
        assert_eq!(none, None);
    }

    #[test]
    fn registry_command_path_normalization_rejects_escapes() {
        assert_eq!(
            normalize_registry_command_path("bin/codex"),
            Some(vec!["bin".to_string(), "codex".to_string()])
        );
        assert_eq!(
            normalize_registry_command_path("./bin/codex"),
            Some(vec!["bin".to_string(), "codex".to_string()])
        );
        assert_eq!(
            normalize_registry_command_path(r"bin\codex.exe"),
            Some(vec!["bin".to_string(), "codex.exe".to_string()])
        );
        assert_eq!(normalize_registry_command_path("/abs/bin"), None);
        assert_eq!(normalize_registry_command_path("C:\\bin\\codex"), None);
        assert_eq!(normalize_registry_command_path("../escape"), None);
        assert_eq!(normalize_registry_command_path("a/../b"), None);
        assert_eq!(normalize_registry_command_path("  "), None);
        assert!(is_already_exists("AlreadyExists"));
        assert!(!is_already_exists("NotFound"));
        assert!(is_unpacking_agent("antigravity-acp"));
        assert_eq!(INSTALL_LOCK_RETRY_COUNT, 300);
        assert_eq!(INSTALL_LOCK_RETRY_DELAY, "100 millis");
        assert_eq!(INSTALL_LOCK_STALE_MS, 300_000);
        assert_eq!(PREPARED_BINARY_RESERVATION_MS, 30_000);
    }
}
