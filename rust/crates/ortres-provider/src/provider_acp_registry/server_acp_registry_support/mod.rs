#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts`
//! lines 1-301 (part 1 of the split; registry fetch/install logic at line
//! 302+ is later parts).
//!
//! The declared shell dependencies are not used in lines 1-301
//! (`mergePathEntries`/`resolveSpawnCommand` are called from line 302+),
//! so this part needs no shell port. `ortres-provider` has no `regex`
//! dependency, so the bounded validators are small hand-written scanners
//! with the TS pattern semantics. Contract error
//! types are not generated into `ortres-types`, so `AcpRegistryError`
//! carries the reason as the exact wire literal string.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub mod package_command_candidates;
pub mod paths;
pub mod scoped;
pub mod validate_archive_entries;
pub mod with_cline_thinking;

/// `ACP_REGISTRY_URL` (line 63).
pub const ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// `MAX_REGISTRY_BYTES` (line 65).
pub const MAX_REGISTRY_BYTES: usize = 1024 * 1024;
/// `MAX_ARCHIVE_BYTES` (line 66).
pub const MAX_ARCHIVE_BYTES: usize = 1024 * 1024 * 1024;
/// `MAX_COMMAND_OUTPUT_BYTES` (line 67).
pub const MAX_COMMAND_OUTPUT_BYTES: usize = 1024 * 1024;
/// Install errors become the provider status message; npm and uv print the actionable error last.
pub const MAX_COMMAND_ERROR_TAIL_CHARS: usize = 1_000;
/// Archive listings can exceed the output of package-manager commands.
pub const MAX_ARCHIVE_LISTING_BYTES: usize = 64 * 1024 * 1024;
/// `MAX_PACKAGE_MANIFEST_BYTES` (line 72).
pub const MAX_PACKAGE_MANIFEST_BYTES: usize = 1024 * 1024;
/// Older clients omit the limit and validate responses against a 20-agent cap.
pub const DEFAULT_SEARCH_LIMIT: usize = 20;
/// `REGISTRY_REQUEST_TIMEOUT` (line 75): Effect Duration string.
pub const REGISTRY_REQUEST_TIMEOUT: &str = "30 seconds";
/// Searches reuse an index fetched this recently; prepare always fetches the latest.
pub const REGISTRY_SEARCH_MAX_AGE_MS: u64 = 5 * 60 * 1_000;
/// `ARCHIVE_REQUEST_TIMEOUT` (line 78).
pub const ARCHIVE_REQUEST_TIMEOUT: &str = "20 minutes";
/// `PACKAGE_INSTALL_TIMEOUT` (line 79).
pub const PACKAGE_INSTALL_TIMEOUT: &str = "20 minutes";
/// `PACKAGE_QUERY_TIMEOUT` (line 80).
pub const PACKAGE_QUERY_TIMEOUT: &str = "30 seconds";

/// JavaScript's `length`, which `Schema.isMaxLength` counts.
fn char_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn is_ascii_alnum_lower_or_digit(ch: char) -> bool {
    ch.is_ascii_lowercase() || ch.is_ascii_digit()
}

/// `BoundedAgentId`: max 128, `/^[a-z0-9][a-z0-9._-]*$/u`.
pub fn is_bounded_agent_id(value: &str) -> bool {
    char_len(value) <= 128
        && !value.is_empty()
        && value
            .chars()
            .next()
            .is_some_and(is_ascii_alnum_lower_or_digit)
        && value.chars().all(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-')
        })
}

/// `TrimmedNonEmptyString` (contracts): trimmed, non-empty. Returns the trimmed value.
pub fn trimmed_non_empty(value: &str) -> Option<String> {
    let trimmed = ortres_shared::js_text::js_trim(value);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `BoundedName`: `TrimmedNonEmptyString` + max 160.
pub fn bounded_name(value: &str) -> Option<String> {
    let trimmed = trimmed_non_empty(value)?;
    (char_len(&trimmed) <= 160).then_some(trimmed)
}

/// Versions become install directory names, so "." and ".." must not decode.
/// `BoundedVersion`: trimmed non-empty, max 128, `/^[A-Za-z0-9][A-Za-z0-9._+-]*$/u`.
pub fn bounded_version(value: &str) -> Option<String> {
    let trimmed = trimmed_non_empty(value)?;
    if char_len(&trimmed) > 128 {
        return None;
    }
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '+' | '-')) {
        return None;
    }
    Some(trimmed)
}

/// `BoundedDescription`: string, max 1024 chars.
pub fn is_bounded_description(value: &str) -> bool {
    char_len(value) <= 1_024
}

/// `BoundedMetadata`: string, max 256 chars.
pub fn is_bounded_metadata(value: &str) -> bool {
    char_len(value) <= 256
}

/// `BoundedArgument`: string, max 1024 chars.
pub fn is_bounded_argument(value: &str) -> bool {
    char_len(value) <= 1_024
}

/// `PackageCommandName`: max 128, `/^[a-z0-9][a-z0-9._-]*$/iu`.
pub fn is_package_command_name(value: &str) -> bool {
    char_len(value) <= 128
        && !value.is_empty()
        && value
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// `EXACT_RUNNER_VERSION` (line 100): `v?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?`.
pub const EXACT_RUNNER_VERSION: &str =
    r"v?[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?";

fn is_exact_runner_version(value: &str) -> bool {
    let rest = value.strip_prefix(['v', 'V']).unwrap_or(value);
    let (core, pre_build) = match rest.split_once('+') {
        Some((core, build)) => {
            if build.is_empty()
                || !build
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            {
                return false;
            }
            (core, true)
        }
        None => (rest, false),
    };
    let _ = pre_build;
    let (nums, pre) = match core.split_once('-') {
        Some((nums, pre)) => {
            if pre.is_empty()
                || !pre
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
            {
                return false;
            }
            (nums, true)
        }
        None => (core, false),
    };
    let _ = pre;
    let parts: Vec<&str> = nums.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// `EXACT_NPX_PACKAGE.test(value)`: `^(?:@[^/@\s]+/[^@\s]+|[a-z0-9][a-z0-9._-]*)@EXACT_RUNNER_VERSION$` (iu).
pub fn is_exact_npx_package(value: &str) -> bool {
    let Some(at) = value.rfind('@') else {
        return false;
    };
    let (name, version) = (&value[..at], &value[at + 1..]);
    if !is_exact_runner_version(version) {
        return false;
    }
    if let Some(scope) = name.strip_prefix('@') {
        let Some((org, pkg)) = scope.split_once('/') else {
            return false;
        };
        return !org.is_empty()
            && !pkg.is_empty()
            && !org.contains(['/', '@'])
            && !org.chars().any(char::is_whitespace)
            && !pkg.contains('@')
            && !pkg.chars().any(char::is_whitespace);
    }
    !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `EXACT_UVX_PACKAGE.test(value)`: `^[a-z0-9][a-z0-9._-]*(?:@|==)EXACT_RUNNER_VERSION$` (iu).
pub fn is_exact_uvx_package(value: &str) -> bool {
    let (name, version) = if let Some(pos) = value.rfind("==") {
        (&value[..pos], &value[pos + 2..])
    } else if let Some(pos) = value.rfind('@') {
        (&value[..pos], &value[pos + 1..])
    } else {
        return false;
    };
    is_exact_runner_version(version)
        && !name.is_empty()
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `NpxPackage` filter message (line 110).
pub const NPX_PACKAGE_MESSAGE: &str = "ACP Registry npx packages must include an exact version.";
/// `UvxPackage` filter message (line 117).
pub const UVX_PACKAGE_MESSAGE: &str = "ACP Registry uvx packages must include an exact version.";

/// `NpxPackage`: max 256 + exact-version filter.
pub fn npx_package(value: &str) -> Result<String, &'static str> {
    if char_len(value) > 256 || !is_exact_npx_package(value) {
        return Err(NPX_PACKAGE_MESSAGE);
    }
    Ok(value.to_owned())
}

/// `UvxPackage`: max 256 + exact-version filter.
pub fn uvx_package(value: &str) -> Result<String, &'static str> {
    if char_len(value) > 256 || !is_exact_uvx_package(value) {
        return Err(UVX_PACKAGE_MESSAGE);
    }
    Ok(value.to_owned())
}

/// `HttpsUrl` failure kinds with the exact TS messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpsUrlError {
    Invalid,
    NotHttps,
}

impl HttpsUrlError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Invalid => "ACP Registry URLs must be valid absolute URLs.",
            Self::NotHttps => "ACP Registry URLs must use HTTPS without embedded credentials.",
        }
    }
}

/// `HttpsUrl`: max 2048, `new URL` parse, https protocol, no credentials.
pub fn https_url(value: &str) -> Result<String, HttpsUrlError> {
    if char_len(value) > 2_048 {
        return Err(HttpsUrlError::Invalid);
    }
    let url = reqwest::Url::parse(value).map_err(|_| HttpsUrlError::Invalid)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some_and(|password| !password.is_empty())
    {
        return Err(HttpsUrlError::NotHttps);
    }
    Ok(value.to_owned())
}

/// `Schema.optionalKey`: the key may be missing, but a null is refused.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// `AcpRegistryPackageDistributionFields` (lines 135-138).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryPackageDistributionFields {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub args: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub env: Option<HashMap<String, String>>,
}

fn validate_distribution_fields(fields: &AcpRegistryPackageDistributionFields) -> bool {
    fields
        .args
        .as_ref()
        .is_none_or(|args| args.len() <= 64 && args.iter().all(|a| is_bounded_argument(a)))
        && fields.env.as_ref().is_none_or(|env| {
            env.iter()
                .all(|(k, v)| is_bounded_metadata(k) && is_bounded_argument(v))
        })
}

/// `AcpRegistryNpxDistribution` (lines 139-142).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryNpxDistribution {
    pub package: String,
    #[serde(flatten)]
    pub fields: AcpRegistryPackageDistributionFields,
}

impl AcpRegistryNpxDistribution {
    pub fn decode(value: &serde_json::Value) -> Option<Self> {
        let dist: Self = serde_json::from_value(value.clone()).ok()?;
        npx_package(&dist.package).ok()?;
        validate_distribution_fields(&dist.fields).then_some(dist)
    }
}

/// `AcpRegistryUvxDistribution` (lines 143-146).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryUvxDistribution {
    pub package: String,
    #[serde(flatten)]
    pub fields: AcpRegistryPackageDistributionFields,
}

impl AcpRegistryUvxDistribution {
    pub fn decode(value: &serde_json::Value) -> Option<Self> {
        let dist: Self = serde_json::from_value(value.clone()).ok()?;
        uvx_package(&dist.package).ok()?;
        validate_distribution_fields(&dist.fields).then_some(dist)
    }
}

/// `AcpRegistryBinaryTarget` (lines 148-154).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryBinaryTarget {
    pub archive: String,
    pub cmd: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub sha256: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub args: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub env: Option<HashMap<String, String>>,
}

impl AcpRegistryBinaryTarget {
    pub fn decode(value: &serde_json::Value) -> Option<Self> {
        let target: Self = serde_json::from_value(value.clone()).ok()?;
        https_url(&target.archive).ok()?;
        if !is_bounded_argument(&target.cmd) {
            return None;
        }
        if let Some(sha) = &target.sha256 {
            let ok = sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit());
            if !ok {
                return None;
            }
        }
        let fields = AcpRegistryPackageDistributionFields {
            args: target.args.clone(),
            env: target.env.clone(),
        };
        validate_distribution_fields(&fields).then_some(target)
    }
}

/// `AcpRegistryAgent.distribution` (lines 166-170).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryDistribution {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub binary: Option<HashMap<String, AcpRegistryBinaryTarget>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub npx: Option<AcpRegistryNpxDistribution>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub uvx: Option<AcpRegistryUvxDistribution>,
}

/// `AcpRegistryAgent` (lines 156-172).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub authors: Option<Vec<String>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub license: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub website: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub repository: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub icon: Option<String>,
    pub distribution: AcpRegistryDistribution,
}

impl AcpRegistryAgent {
    pub fn decode(value: &serde_json::Value) -> Option<Self> {
        let mut agent: Self = serde_json::from_value(value.clone()).ok()?;
        if !is_bounded_agent_id(&agent.id) || !is_bounded_description(&agent.description) {
            return None;
        }
        agent.name = bounded_name(&agent.name)?;
        agent.version = bounded_version(&agent.version)?;
        if agent
            .authors
            .as_ref()
            .is_some_and(|a| a.len() > 16 || !a.iter().all(|x| is_bounded_metadata(x)))
        {
            return None;
        }
        if agent
            .license
            .as_ref()
            .is_some_and(|lic| char_len(lic) > 128)
        {
            return None;
        }
        for url in [&agent.website, &agent.repository, &agent.icon]
            .into_iter()
            .flatten()
        {
            https_url(url).ok()?;
        }
        if let Some(binary) = &agent.distribution.binary {
            for target in binary.values() {
                let encoded = serde_json::to_value(target).ok()?;
                AcpRegistryBinaryTarget::decode(&encoded)?;
            }
        }
        if let Some(npx) = &agent.distribution.npx {
            AcpRegistryNpxDistribution::decode(&serde_json::to_value(npx).ok()?)?;
        }
        if let Some(uvx) = &agent.distribution.uvx {
            AcpRegistryUvxDistribution::decode(&serde_json::to_value(uvx).ok()?)?;
        }
        Some(agent)
    }
}

/// `NpmPackageManifest` (lines 174-178). `bin` is a union of a bounded
/// string or a record of package-command-name to bounded argument.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NpmPackageManifest {
    pub name: String,
    pub version: String,
    #[serde(deserialize_with = "decode_bin")]
    pub bin: NpmBin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NpmBin {
    Single(String),
    Map(HashMap<String, String>),
}

fn decode_bin<'de, D>(deserializer: D) -> Result<NpmBin, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    match &value {
        serde_json::Value::String(s) if is_bounded_argument(s) => Ok(NpmBin::Single(s.clone())),
        serde_json::Value::Object(map) => {
            let mut out = HashMap::new();
            for (key, item) in map {
                let Some(text) = item.as_str() else {
                    return Err(serde::de::Error::custom(
                        "bin value must be a bounded argument",
                    ));
                };
                if !is_package_command_name(key) || !is_bounded_argument(text) {
                    return Err(serde::de::Error::custom("bin entries must be bounded"));
                }
                out.insert(key.clone(), text.to_owned());
            }
            Ok(NpmBin::Map(out))
        }
        _ => Err(serde::de::Error::custom("bin must be a string or a record")),
    }
}

impl NpmPackageManifest {
    pub fn decode_json(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }
}

/// Which manager installed a registry package (`Schema.Literals(["npx", "uvx"])`).
pub type AcpRegistryPackageDistributionKind = &'static str;

/// `AcpRegistryPackageInstallReceipt` (lines 180-191).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryPackageInstallReceipt {
    #[serde(rename = "agentId")]
    pub agent_id: String,
    #[serde(rename = "agentVersion")]
    pub agent_version: String,
    pub distribution: String,
    #[serde(rename = "packageSpec")]
    pub package_spec: String,
    #[serde(rename = "managerPath")]
    pub manager_path: String,
    #[serde(rename = "binDirectory")]
    pub bin_directory: String,
    #[serde(rename = "executablePath")]
    pub executable_path: String,
    #[serde(
        rename = "packageRoot",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub package_root: Option<String>,
    #[serde(
        rename = "packageVersion",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub package_version: Option<String>,
}

impl AcpRegistryPackageInstallReceipt {
    pub fn decode_json(raw: &str) -> Option<Self> {
        let receipt: Self = serde_json::from_str(raw).ok()?;
        is_bounded_agent_id(&receipt.agent_id)
            .then_some(())
            .filter(|()| bounded_version(&receipt.agent_version).is_some())?;
        matches!(receipt.distribution.as_str(), "npx" | "uvx").then_some(receipt)
    }

    pub fn encode_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// `ACP_REGISTRY_MAX_AGENTS` envelope cap is a contracts constant; the
/// envelope accepts unknown agents here and counts-checked by callers.
pub const ACP_REGISTRY_MAX_AGENTS: usize = 512;

/// `AcpRegistryIndexEnvelope` (lines 193-196): version + raw agents (capped).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AcpRegistryIndexEnvelope {
    pub version: String,
    pub agents: Vec<serde_json::Value>,
}

/// `AcpRegistryIndex` (lines 197-200).
#[derive(Debug, Clone, PartialEq)]
pub struct AcpRegistryIndex {
    pub version: String,
    pub agents: Vec<AcpRegistryAgent>,
}

/// `decodeRegistryIndexEnvelope`: envelope decode, `None` on failure or over the agent cap.
pub fn decode_registry_index_envelope(
    value: &serde_json::Value,
) -> Option<AcpRegistryIndexEnvelope> {
    let envelope: AcpRegistryIndexEnvelope = serde_json::from_value(value.clone()).ok()?;
    bounded_version(&envelope.version)?;
    (envelope.agents.len() <= ACP_REGISTRY_MAX_AGENTS).then_some(envelope)
}

/// `decodeRegistryAgent`: `Schema.decodeUnknownOption`.
pub fn decode_registry_agent(value: &serde_json::Value) -> Option<AcpRegistryAgent> {
    AcpRegistryAgent::decode(value)
}

/// `decodeJson`: any JSON string.
pub fn decode_json(raw: &str) -> Option<serde_json::Value> {
    serde_json::from_str(raw).ok()
}

/// `decodeHttpsUrl` / `decodeBoundedAgentId` (lines 214-215).
pub fn decode_https_url(value: &str) -> Result<String, HttpsUrlError> {
    https_url(value)
}

pub fn decode_bounded_agent_id(value: &str) -> Option<String> {
    is_bounded_agent_id(value).then(|| value.to_owned())
}

/// `AcpRegistryErrorReason` literals (contracts `AcpRegistryOperationErrorReason`).
pub const ACP_REGISTRY_ERROR_REASONS: &[&str] = &[
    "agent_not_configured",
    "agent_not_found",
    "archive_invalid",
    "authentication_failed",
    "checksum_mismatch",
    "download_failed",
    "install_failed",
    "instance_not_found",
    "logout_unsupported",
    "logout_failed",
    "probe_failed",
    "project_not_found",
    "registry_unavailable",
    "runner_unavailable",
    "session_import_failed",
    "session_delete_unsupported",
    "session_delete_failed",
    "session_list_unsupported",
    "session_resume_unsupported",
    "providers_unsupported",
    "providers_list_failed",
    "provider_configuration_failed",
    "unsupported_distribution",
    "unsupported_platform",
];

/// `AcpRegistryError` tagged error (lines 220-228). `reason` keeps the
/// wire literal because the contract enum is not generated yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRegistryError {
    pub reason: String,
    pub detail: String,
}

impl AcpRegistryError {
    pub fn message(&self) -> &str {
        &self.detail
    }
}

impl std::fmt::Display for AcpRegistryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for AcpRegistryError {}

/// `toAcpRegistryOperationError` (lines 230-236): contract error shape
/// `{ reason, message, cause }` as a value record until the generated type lands.
pub fn to_acp_registry_operation_error(error: &AcpRegistryError) -> serde_json::Value {
    serde_json::json!({
        "_tag": "AcpRegistryOperationError",
        "reason": error.reason,
        "message": error.detail,
        "cause": { "_tag": "AcpRegistryError", "reason": error.reason, "detail": error.detail },
    })
}

/// `isAcpRegistryError` (line 238): tag check on the source object.
pub fn is_acp_registry_error_value(value: &serde_json::Value) -> bool {
    value.get("_tag").and_then(serde_json::Value::as_str) == Some("AcpRegistryError")
}

/// `AcpRegistryPlatformTarget` (lines 240-246).
pub type AcpRegistryPlatformTarget = &'static str;

/// `resolveAcpRegistryPlatformTarget` (lines 248-262).
pub fn resolve_acp_registry_platform_target(
    platform: &str,
    architecture: &str,
) -> Option<AcpRegistryPlatformTarget> {
    let os = match platform {
        "darwin" => "darwin",
        "linux" => "linux",
        "win32" => "windows",
        _ => return None,
    };
    let arch = match architecture {
        "arm64" => "aarch64",
        "x64" => "x86_64",
        _ => return None,
    };
    Some(match (os, arch) {
        ("darwin", "aarch64") => "darwin-aarch64",
        ("darwin", "x86_64") => "darwin-x86_64",
        ("linux", "aarch64") => "linux-aarch64",
        ("linux", "x86_64") => "linux-x86_64",
        ("windows", "aarch64") => "windows-aarch64",
        _ => "windows-x86_64",
    })
}

/// `compareText` (line 637): lexical comparison in UTF-16 code unit order.
pub fn compare_text(left: &str, right: &str) -> std::cmp::Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// `resolveAcpRegistryPlatformTargetCandidates` (lines 264-273).
/// Windows 11 ARM can emulate x86_64 binaries when no native build exists.
pub fn resolve_acp_registry_platform_target_candidates(platform_target: Option<&str>) -> Vec<&str> {
    match platform_target {
        None => Vec::new(),
        Some("windows-aarch64") => vec!["windows-aarch64", "windows-x86_64"],
        Some(target) => vec![target],
    }
}

/// `ExactPackageSpec` (lines 275-278).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExactPackageSpec {
    pub name: String,
    pub version: String,
}

/// `parseNpxPackageSpec` (lines 280-286): split at the last `@`, strip a leading `v`.
pub fn parse_npx_package_spec(package_spec: &str) -> ExactPackageSpec {
    let separator = package_spec.rfind('@').unwrap_or(0);
    let version = &package_spec[separator + 1..];
    ExactPackageSpec {
        name: package_spec[..separator].to_owned(),
        version: version
            .strip_prefix(['v', 'V'])
            .unwrap_or(version)
            .to_owned(),
    }
}

/// `parseUvxPackageSpec` (lines 288-296): split at the last `==` if present, else the last `@`.
pub fn parse_uvx_package_spec(package_spec: &str) -> ExactPackageSpec {
    let (name, version, len) = if let Some(pos) = package_spec.rfind("==") {
        (&package_spec[..pos], &package_spec[pos + 2..], 2)
    } else {
        let pos = package_spec.rfind('@').unwrap_or(0);
        (&package_spec[..pos], &package_spec[pos + 1..], 1)
    };
    let _ = len;
    ExactPackageSpec {
        name: name.to_owned(),
        version: version
            .strip_prefix(['v', 'V'])
            .unwrap_or(version)
            .to_owned(),
    }
}

/// `packageManagerFor` (lines 298-300): `npx` -> npm, `uvx` -> uv, else none.
pub fn package_manager_for(distribution: &str) -> Option<&'static str> {
    match distribution {
        "npx" => Some("npm"),
        "uvx" => Some("uv"),
        _ => None,
    }
}

/// `normalizeRegistryCommandPath`: the segments of a relative path that stays inside its root.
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
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn constants_match_ts_values() {
        assert_eq!(
            ACP_REGISTRY_URL,
            "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json"
        );
        assert_eq!(MAX_REGISTRY_BYTES, 1024 * 1024);
        assert_eq!(MAX_ARCHIVE_BYTES, 1024 * 1024 * 1024);
        assert_eq!(DEFAULT_SEARCH_LIMIT, 20);
        assert_eq!(REGISTRY_SEARCH_MAX_AGE_MS, 300_000);
        assert_eq!(REGISTRY_REQUEST_TIMEOUT, "30 seconds");
    }

    #[test]
    fn bounded_validators_follow_ts_patterns() {
        assert!(is_bounded_agent_id("claude-code"));
        assert!(!is_bounded_agent_id("Claude"));
        assert!(!is_bounded_agent_id("-bad"));
        assert!(!is_bounded_agent_id(&"a".repeat(129)));
        assert_eq!(bounded_name("  Codex  ").as_deref(), Some("Codex"));
        assert!(bounded_name("   ").is_none());
        assert!(bounded_name(&"a".repeat(161)).is_none());
        assert_eq!(bounded_version("v1.2.3").as_deref(), Some("v1.2.3"));
        assert!(bounded_version(".5").is_none());
        assert!(bounded_version("..").is_none());
        assert!(bounded_version("1.0 beta").is_none());
        assert!(is_bounded_metadata(&"a".repeat(256)));
        assert!(!is_bounded_metadata(&"a".repeat(257)));
        assert!(is_package_command_name("Kilo-Code"));
        assert!(!is_package_command_name("_kilo"));
    }

    #[test]
    fn exact_package_filters() {
        assert_eq!(
            npx_package("@scope/pkg@1.2.3").expect("npx"),
            "@scope/pkg@1.2.3"
        );
        assert_eq!(npx_package("pkg@v1.2.3").expect("npx v"), "pkg@v1.2.3");
        assert_eq!(npx_package("pkg@latest"), Err(NPX_PACKAGE_MESSAGE));
        assert_eq!(npx_package("@scope/pkg@1.2"), Err(NPX_PACKAGE_MESSAGE));
        assert_eq!(uvx_package("pkg==1.2.3").expect("uvx eq"), "pkg==1.2.3");
        assert_eq!(uvx_package("pkg@1.2.3").expect("uvx at"), "pkg@1.2.3");
        assert_eq!(uvx_package("pkg"), Err(UVX_PACKAGE_MESSAGE));
        assert_eq!(
            uvx_package("pkg==1.2.3-rc.1+build").expect("uvx pre"),
            "pkg==1.2.3-rc.1+build"
        );
    }

    #[test]
    fn https_url_rules_and_messages() {
        assert!(https_url("https://example.com/a?b=1").is_ok());
        assert_eq!(
            https_url("http://example.com").unwrap_err(),
            HttpsUrlError::NotHttps
        );
        assert_eq!(
            https_url("https://user:pass@example.com").unwrap_err(),
            HttpsUrlError::NotHttps
        );
        assert_eq!(https_url("not a url").unwrap_err(), HttpsUrlError::Invalid);
        assert_eq!(https_url("").unwrap_err(), HttpsUrlError::Invalid);
        assert_eq!(https_url("https://").unwrap_err(), HttpsUrlError::Invalid);
        assert!(https_url("HtTpS://example.com").is_ok());
        assert_eq!(
            HttpsUrlError::Invalid.message(),
            "ACP Registry URLs must be valid absolute URLs."
        );
        assert_eq!(
            HttpsUrlError::NotHttps.message(),
            "ACP Registry URLs must use HTTPS without embedded credentials."
        );
    }

    #[test]
    fn agent_decode_and_receipt_roundtrip() {
        let agent = decode_registry_agent(&serde_json::json!({
            "id": "kilo-code", "name": "Kilo Code", "version": "1.0.0", "description": "d",
            "distribution": {"npx": {"package": "kilo@1.0.0", "args": ["acp"]}}
        }))
        .expect("agent");
        assert_eq!(agent.id, "kilo-code");
        let bad = decode_registry_agent(&serde_json::json!({
            "id": "BAD ID", "name": "x", "version": "1.0.0", "description": "d", "distribution": {}
        }));
        assert!(bad.is_none());
        let receipt = AcpRegistryPackageInstallReceipt {
            agent_id: "kilo-code".into(),
            agent_version: "1.0.0".into(),
            distribution: "npx".into(),
            package_spec: "kilo@1.0.0".into(),
            manager_path: "/bin/npm".into(),
            bin_directory: "/bin".into(),
            executable_path: "/bin/kilo".into(),
            package_root: None,
            package_version: None,
        };
        let decoded =
            AcpRegistryPackageInstallReceipt::decode_json(&receipt.encode_json()).expect("receipt");
        assert_eq!(decoded, receipt);
        assert!(AcpRegistryPackageInstallReceipt::decode_json(r#"{"agentId":"x"}"#).is_none());
    }

    #[test]
    fn agent_decode_trims_text_and_refuses_null_keys() {
        let agent = serde_json::json!({
            "id": "a", "name": " A ", "version": " 1.0.0 ", "description": " d ", "distribution": {}
        });
        let decoded = decode_registry_agent(&agent).expect("agent");
        assert_eq!(
            (&*decoded.name, &*decoded.version, &*decoded.description),
            ("A", "1.0.0", " d ")
        );
        for key in ["authors", "license", "website", "repository", "icon"] {
            let mut with_null = agent.clone();
            with_null[key] = serde_json::Value::Null;
            assert!(decode_registry_agent(&with_null).is_none(), "{key}");
        }
        for key in ["binary", "npx", "uvx"] {
            let mut with_null = agent.clone();
            with_null["distribution"][key] = serde_json::Value::Null;
            assert!(decode_registry_agent(&with_null).is_none(), "{key}");
        }
    }

    #[test]
    fn an_index_may_hold_as_many_agents_as_the_contract_allows() {
        let index =
            |count: usize| serde_json::json!({ "version": "1.0.0", "agents": vec![0; count] });
        assert!(decode_registry_index_envelope(&index(512)).is_some());
        assert!(decode_registry_index_envelope(&index(513)).is_none());
    }

    #[test]
    fn platform_targets_and_package_specs() {
        assert_eq!(
            resolve_acp_registry_platform_target("win32", "arm64"),
            Some("windows-aarch64")
        );
        assert_eq!(
            resolve_acp_registry_platform_target("darwin", "x64"),
            Some("darwin-x86_64")
        );
        assert_eq!(resolve_acp_registry_platform_target("freebsd", "x64"), None);
        assert_eq!(
            resolve_acp_registry_platform_target_candidates(Some("windows-aarch64")),
            ["windows-aarch64", "windows-x86_64"]
        );
        assert_eq!(
            parse_npx_package_spec("@scope/pkg@v1.2.3"),
            ExactPackageSpec {
                name: "@scope/pkg".into(),
                version: "1.2.3".into()
            }
        );
        assert_eq!(
            parse_uvx_package_spec("pkg==v2.0.0"),
            ExactPackageSpec {
                name: "pkg".into(),
                version: "2.0.0".into()
            }
        );
        assert_eq!(
            parse_uvx_package_spec("pkg@2.0.0"),
            ExactPackageSpec {
                name: "pkg".into(),
                version: "2.0.0".into()
            }
        );
        assert_eq!(package_manager_for("npx"), Some("npm"));
        assert_eq!(package_manager_for("uvx"), Some("uv"));
        assert_eq!(package_manager_for("binary"), None);
        let error = AcpRegistryError {
            reason: "install_failed".into(),
            detail: "boom".into(),
        };
        assert_eq!(error.message(), "boom");
        let op = to_acp_registry_operation_error(&error);
        assert_eq!(op["reason"], serde_json::json!("install_failed"));
        assert_eq!(op["message"], serde_json::json!("boom"));
        assert!(ACP_REGISTRY_ERROR_REASONS.contains(&"install_failed"));
    }
}
