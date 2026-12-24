#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts` lines 2021–2286 (part 6 of 5).
//!
//! Declarations: `withClineThinking`, `resolveWithRegistry`, `resolve`,
//! `uninstallManagedBinary` (plus `validateLocalExecutable`,
//! `resolveM3AgentHost` helpers from this slice's scope list and locals
//! `level`/`agentId`/`agent`/`distribution`/`command`/`args`/
//! `commandBinDirectory`/`effectiveEnvironment`/`commandOverride`/
//! `resolvedOverride`/`installed`/`target`/`baseSpawnEnvironment`/
//! `pathEnvironment`/`spawnEnvironment`/`env`/`executable`/`root`/
//! `absoluteCommand`/`registry`). Parts 1–5 helpers
//! (`findAgent`, `compatibleDistribution`, `installBinary`,
//! `ensureGlobalPackage`, `resolveAcpRegistryDistribution`,
//! `isClineAcpRegistryAgent`, `followUpdatedExtension`,
//! `resolveExecutable`, `acquireRuntimeTempEnvironment`,
//! `withPreferredPath`, `withInstallPermit`, prepared-binary reservations,
//! `loadRegistry`, `refreshRegistry`, `hasPreparedBinaryVersion`) are carried
//! locally below since #2334–#2337 are not on this base. Effects become
//! futures over injected slices.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AcpRegistryAgent, AcpRegistryBinaryTarget, AcpRegistryError, AcpRegistryIndex,
    decode_bounded_agent_id as part1_decode_bounded_agent_id, is_bounded_agent_id,
};

/// `ResolvedAcpRegistryDistribution` (part 2 shape carried locally, #2334).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpRegistryDistribution {
    pub kind: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub binary_target: Option<AcpRegistryBinaryTarget>,
    pub package_name: Option<String>,
}

/// `resolveAcpRegistryDistribution` (part 2 carried locally, #2334).
pub fn resolve_acp_registry_distribution(
    agent: &AcpRegistryAgent,
    preference: &str,
    platform_target: Option<&str>,
) -> Option<ResolvedAcpRegistryDistribution> {
    let candidates = match platform_target {
        None => Vec::new(),
        Some("windows-aarch64") => vec!["windows-aarch64", "windows-x86_64"],
        Some(target) => vec![target],
    };
    let binary = candidates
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
                kind: "binary".to_string(),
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
                kind: "npx".to_string(),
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
                kind: "uvx".to_string(),
                args: uvx.fields.args.clone().unwrap_or_default(),
                env: uvx.fields.env.clone().unwrap_or_default(),
                binary_target: None,
                package_name: Some(uvx.package.clone()),
            });
        }
    }
    None
}

/// `findAgent` (part 5 carried locally, #2337).
pub fn find_agent(
    agents: &[AcpRegistryAgent],
    agent_id: &str,
) -> Result<AcpRegistryAgent, AcpRegistryError> {
    let trimmed = agent_id.trim();
    agents
        .iter()
        .find(|candidate| candidate.id == trimmed)
        .cloned()
        .ok_or_else(|| AcpRegistryError {
            reason: "agent_not_found".to_string(),
            detail: format!("ACP Registry does not contain agent '{trimmed}'."),
        })
}

/// `compatibleDistribution` (part 5 carried locally, #2337).
pub fn compatible_distribution(
    agent: &AcpRegistryAgent,
    preference: &str,
    platform_target: Option<&str>,
    platform: &str,
    architecture: &str,
) -> Result<ResolvedAcpRegistryDistribution, AcpRegistryError> {
    resolve_acp_registry_distribution(agent, preference, platform_target).ok_or_else(|| {
        AcpRegistryError {
            reason: if platform_target.is_none() {
                "unsupported_platform".to_string()
            } else {
                "unsupported_distribution".to_string()
            },
            detail: format!(
                "ACP Registry agent {} has no {} distribution for {platform}-{architecture}.",
                agent.id,
                if preference == "auto" {
                    "compatible"
                } else {
                    preference
                }
            ),
        }
    })
}

/// `CLINE_THINKING_LEVELS` of `packages/contracts/src/acpRegistry.ts`: the levels Cline accepts as
/// `--thinking`.
pub const CLINE_THINKING_LEVELS: [&str; 5] = ["none", "low", "medium", "high", "xhigh"];

/// `isClineAcpRegistryAgent` of `packages/contracts/src/acpRegistry.ts`.
pub fn is_cline_acp_registry_agent(input: &ClineAgentInput) -> bool {
    let names_cline = |text: &str| text.to_ascii_lowercase().contains("cline");
    let is_cline_executable = |path: &str| {
        let executable = js_trim(path).rsplit(['/', '\\']).next().unwrap_or_default();
        matches!(
            executable.to_ascii_lowercase().as_str(),
            "cline" | "cline.cmd" | "cline.bat" | "cline.ps1" | "cline.exe"
        )
    };
    if names_cline(input.agent_id) || is_cline_executable(input.command) {
        return true;
    }
    // When the command is a runtime such as node, its first non-flag argument is the script.
    let script = input.args.iter().find(|arg| !arg.starts_with('-'));
    if script.is_some_and(|script| {
        let path = script.replace('\\', "/").to_ascii_lowercase();
        is_cline_executable(script) || path.contains("/node_modules/cline/")
    }) {
        return true;
    }
    names_cline(input.display_name)
}

#[derive(Default)]
pub struct ClineAgentInput<'a> {
    pub agent_id: &'a str,
    pub command: &'a str,
    pub args: &'a [String],
    pub display_name: &'a str,
}

/// `withClineThinking` (lines 2021–2032).
pub fn with_cline_thinking(
    args: &[String],
    agent_id: &str,
    command: &str,
    thinking: &str,
) -> Vec<String> {
    let level = thinking.trim().to_lowercase();
    if CLINE_THINKING_LEVELS.contains(&level.as_str())
        && is_cline_acp_registry_agent(&ClineAgentInput {
            agent_id,
            command,
            args,
            display_name: "",
        })
    {
        let mut next = args.to_vec();
        next.push("--thinking".to_string());
        next.push(level);
        next
    } else {
        args.to_vec()
    }
}

/// `ResolvedAcpRegistryAgent` (part 2 carried locally, #2334).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedAcpRegistryAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<AcpRegistryAgent>,
    pub distribution: String,
    pub spawn: AcpSpawnInput,
}

/// `AcpSessionRuntime.AcpSpawnInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpSpawnInput {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    #[serde(rename = "extendEnv", default, skip_serializing_if = "Option::is_none")]
    pub extend_env: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<bool>,
}

impl AcpSpawnInput {
    /// `spawnExtendsEnv`. A given `env` is the complete child environment; extending it would put
    /// back variables the AppImage scrub deleted, such as a mount-only `LD_LIBRARY_PATH`.
    pub fn extends_env(&self) -> bool {
        self.extend_env.unwrap_or(self.env.is_none())
    }
}

/// `AcpRegistrySettings` (fields `resolve`/`inspect` read).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AcpRegistrySettings {
    pub source: String,
    #[serde(rename = "agentId", default)]
    pub agent_id: String,
    #[serde(rename = "commandPath", default)]
    pub command_path: String,
    #[serde(rename = "commandArgs", default)]
    pub command_args: Vec<String>,
    #[serde(default)]
    pub distribution: String,
    #[serde(default)]
    pub thinking: String,
    #[serde(rename = "isLocal", default, skip_serializing_if = "Option::is_none")]
    pub is_local: Option<bool>,
}

/// `PackageInstallReceipt` shape returned by `ensureGlobalPackage` (part 4 carried locally, #2336).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInstallReceipt {
    pub bin_directory: String,
    pub executable_path: String,
}

/// Injected slices for `resolveWithRegistry`/`resolve`.
pub struct ResolveDeps {
    pub resolve_executable: Arc<
        dyn Fn(
                String,
                HashMap<String, String>,
            ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
            + Send
            + Sync,
    >,
    pub ensure_global_package: Arc<
        dyn Fn(
                AcpRegistryAgent,
                String,
                String,
                HashMap<String, String>,
            ) -> Pin<
                Box<dyn Future<Output = Result<PackageInstallReceipt, AcpRegistryError>> + Send>,
            > + Send
            + Sync,
    >,
    pub install_binary: Arc<
        dyn Fn(
                AcpRegistryAgent,
                AcpRegistryBinaryTarget,
            )
                -> Pin<Box<dyn Future<Output = Result<String, AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
    pub with_install_permit: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
    pub consume_prepared_binary_reservation: Arc<dyn Fn(&str) + Send + Sync>,
    pub acquire_runtime_temp_environment: Arc<
        dyn Fn(
                String,
                HashMap<String, String>,
            ) -> Pin<
                Box<dyn Future<Output = Result<HashMap<String, String>, AcpRegistryError>> + Send>,
            > + Send
            + Sync,
    >,
    pub follow_updated_extension:
        Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = String> + Send>> + Send + Sync>,
    pub resolve_m3_agent_host: Arc<
        dyn Fn(
                AcpRegistrySettings,
                HashMap<String, String>,
            ) -> Pin<Box<dyn Future<Output = Option<String>> + Send>>
            + Send
            + Sync,
    >,
    pub load_registry: Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = Result<AcpRegistryIndex, AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
    pub refresh_registry: Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = Result<AcpRegistryIndex, AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
    pub m3_agent_host_executable_name: Arc<dyn Fn() -> String + Send + Sync>,
    pub m3_agent_host_path_env: String,
}

pub fn with_preferred_path(
    environment: &HashMap<String, String>,
    directory: &str,
    platform: &str,
) -> HashMap<String, String> {
    // part 2 helper carried locally (#2334).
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

pub const UNPACKING_AGENT_IDS: [&str; 1] = ["antigravity-acp"];

/// `resolveWithRegistry` (lines 2034–2111).
#[allow(clippy::too_many_arguments)]
pub async fn resolve_with_registry(
    deps: &ResolveDeps,
    settings: &AcpRegistrySettings,
    cwd: &str,
    environment: Option<HashMap<String, String>>,
    registry: &AcpRegistryIndex,
    host_environment: &HashMap<String, String>,
    platform: &str,
    architecture: &str,
    platform_target: Option<&str>,
    runtime_temp_dir: Option<&str>,
) -> Result<ResolvedAcpRegistryAgent, AcpRegistryError> {
    let agent_id = settings.agent_id.trim();
    if agent_id.is_empty() {
        return Err(AcpRegistryError {
            reason: "agent_not_configured".to_string(),
            detail: "ACP Registry provider requires a registry agent ID.".to_string(),
        });
    }
    let agent = find_agent(&registry.agents, agent_id)?;
    let distribution = compatible_distribution(
        &agent,
        &settings.distribution,
        platform_target,
        platform,
        architecture,
    )?;

    let command: String;
    let mut args: Vec<String>;
    let mut command_bin_directory: Option<String> = None;
    let effective_environment = environment.unwrap_or_else(|| host_environment.clone());
    let command_override = settings.command_path.trim();
    if !command_override.is_empty() {
        let Some(resolved_override) =
            (deps.resolve_executable)(command_override.to_string(), effective_environment.clone())
                .await
        else {
            return Err(AcpRegistryError {
                reason: "runner_unavailable".to_string(),
                detail: format!(
                    "ACP Registry agent {} requires '{command_override}', but it is not available on this provider instance's PATH.",
                    agent.id
                ),
            });
        };
        command = resolved_override;
        args = distribution.args.clone();
    } else if distribution.kind == "npx" || distribution.kind == "uvx" {
        (deps.with_install_permit)(agent.id.clone()).await?;
        let installed = (deps.ensure_global_package)(
            agent.clone(),
            distribution.kind.clone(),
            distribution.package_name.clone().unwrap_or_default(),
            effective_environment.clone(),
        )
        .await?;
        command = installed.executable_path;
        args = distribution.args.clone();
        command_bin_directory = Some(installed.bin_directory);
    } else {
        let Some(target) = distribution.binary_target.clone() else {
            return Err(AcpRegistryError {
                reason: "unsupported_distribution".to_string(),
                detail: format!(
                    "ACP Registry agent {} has no binary distribution for {platform}-{architecture}.",
                    agent.id
                ),
            });
        };
        (deps.with_install_permit)(agent.id.clone()).await?;
        command = (deps.install_binary)(agent.clone(), target).await?;
        (deps.consume_prepared_binary_reservation)(&agent.id);
        args = distribution.args.clone();
    }
    args = with_cline_thinking(&args, &agent.id, &command, &settings.thinking);

    let mut base_spawn_environment = effective_environment;
    base_spawn_environment.extend(distribution.env.clone());
    let path_environment = match &command_bin_directory {
        None => base_spawn_environment,
        Some(directory) => with_preferred_path(&base_spawn_environment, directory, platform),
    };
    let spawn_environment = if let Some(runtime_temp_dir) = runtime_temp_dir
        && UNPACKING_AGENT_IDS.contains(&agent.id.as_str())
    {
        (deps.acquire_runtime_temp_environment)(runtime_temp_dir.to_string(), path_environment)
            .await?
    } else {
        path_environment
    };

    Ok(ResolvedAcpRegistryAgent {
        agent: Some(agent),
        distribution: distribution.kind.clone(),
        spawn: AcpSpawnInput {
            command,
            args,
            cwd: cwd.to_string(),
            env: Some(spawn_environment),
            extend_env: None,
            shell: None,
        },
    })
}

/// `validateLocalExecutable` (part 5 carried locally, #2337).
pub fn validate_local_executable(command: &str, platform: &str) -> Result<(), AcpRegistryError> {
    let lowered = command.to_lowercase();
    if platform == "win32" && (lowered.ends_with(".cmd") || lowered.ends_with(".bat")) {
        return Err(AcpRegistryError {
            reason: "runner_unavailable".to_string(),
            detail: "Local ACP commands launch without a shell. For a Windows batch wrapper, configure the underlying executable (for example node.exe) and pass the script path as an argument.".to_string(),
        });
    }
    Ok(())
}

fn resolve_absolute_command(command: &str, platform: &str) -> String {
    if is_absolute_path(command) {
        return command.to_string();
    }
    let root = path_root(command);
    format!(
        "{}{}{}",
        resolve_path(&root),
        path_separator(platform),
        &command[root.len()..]
    )
}

fn path_root(path: &str) -> String {
    if path.starts_with('/') {
        "/".to_string()
    } else if path.len() >= 2 && path.as_bytes()[1] == b':' {
        if path.len() >= 3 && (path.as_bytes()[2] == b'\\' || path.as_bytes()[2] == b'/') {
            path[..3].to_string()
        } else {
            path[..2].to_string()
        }
    } else {
        String::new()
    }
}

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && (path.as_bytes()[2] == b'\\' || path.as_bytes()[2] == b'/'))
        || path.starts_with("\\\\")
}

fn resolve_path(path: &str) -> String {
    use std::path::{Path, PathBuf};
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        normalize_components(candidate)
            .to_string_lossy()
            .into_owned()
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(candidate))
            .to_string_lossy()
            .into_owned()
    }
}

fn normalize_components(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut normalized = std::path::PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn path_separator(platform: &str) -> char {
    if platform == "win32" { '\\' } else { '/' }
}

/// `resolve` (lines 2113–2184): source dispatch with download-failure retry on a newer index.
#[allow(clippy::too_many_arguments)]
pub async fn resolve(
    deps: &ResolveDeps,
    settings: &AcpRegistrySettings,
    cwd: &str,
    environment: Option<HashMap<String, String>>,
    host_environment: &HashMap<String, String>,
    platform: &str,
    architecture: &str,
    platform_target: Option<&str>,
    runtime_temp_dir: Option<&str>,
) -> Result<ResolvedAcpRegistryAgent, AcpRegistryError> {
    if settings.source == "m3-native" {
        let env = environment
            .clone()
            .unwrap_or_else(|| host_environment.clone());
        let Some(command) = (deps.resolve_m3_agent_host)(settings.clone(), env.clone()).await
        else {
            return Err(AcpRegistryError {
                reason: "runner_unavailable".to_string(),
                detail: format!(
                    "The bundled M3 native agent host ({}) was not found. Build native/agent-host with Cargo or set {}.",
                    (deps.m3_agent_host_executable_name)(),
                    deps.m3_agent_host_path_env
                ),
            });
        };
        return Ok(ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "local".to_string(),
            spawn: AcpSpawnInput {
                command,
                args: settings.command_args.clone(),
                cwd: cwd.to_string(),
                env: Some(env),
                extend_env: None,
                shell: Some(false),
            },
        });
    }
    if settings.source == "local" {
        let executable =
            (deps.follow_updated_extension)(settings.command_path.trim().to_string()).await;
        if executable.is_empty() {
            return Err(AcpRegistryError {
                reason: "agent_not_configured".to_string(),
                detail: "Local ACP provider requires an executable.".to_string(),
            });
        }
        let env = environment
            .clone()
            .unwrap_or_else(|| host_environment.clone());
        let Some(command) = (deps.resolve_executable)(executable.clone(), env.clone()).await else {
            return Err(AcpRegistryError {
                reason: "runner_unavailable".to_string(),
                detail: "Local ACP executable is not available on this environment's PATH."
                    .to_string(),
            });
        };
        validate_local_executable(&command, platform)?;
        // Resolve only the base so symlink/.. segments keep filesystem semantics.
        let absolute_command = resolve_absolute_command(&command, platform);
        return Ok(ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "local".to_string(),
            spawn: AcpSpawnInput {
                args: with_cline_thinking(
                    &settings.command_args,
                    &settings.agent_id,
                    &absolute_command,
                    &settings.thinking,
                ),
                command: absolute_command,
                cwd: cwd.to_string(),
                env: Some(env),
                extend_env: None,
                shell: Some(false),
            },
        });
    }
    let registry = (deps.load_registry)().await?;
    match resolve_with_registry(
        deps,
        settings,
        cwd,
        environment.clone(),
        &registry,
        host_environment,
        platform,
        architecture,
        platform_target,
        runtime_temp_dir,
    )
    .await
    {
        Err(error) if error.reason == "download_failed" => {
            // A cached index can pin a version whose archive was since removed upstream.
            let latest = (deps.refresh_registry)().await.map_err(|_| error.clone())?;
            let agent_id = settings.agent_id.trim();
            let version_in = |index: &AcpRegistryIndex| {
                index
                    .agents
                    .iter()
                    .find(|agent| agent.id == agent_id)
                    .map(|agent| agent.version.clone())
            };
            if version_in(&latest) == version_in(&registry) {
                return Err(error);
            }
            resolve_with_registry(
                deps,
                settings,
                cwd,
                environment,
                &latest,
                host_environment,
                platform,
                architecture,
                platform_target,
                runtime_temp_dir,
            )
            .await
        }
        other => other,
    }
}

/// Provider settings view for `uninstallManagedBinary` (`withSnapshot` input).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderSettingsSnapshot {
    pub provider_instances: Vec<ProviderInstanceRecord>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProviderInstanceRecord {
    pub driver: String,
    pub config: Option<Value>,
}

/// Filesystem slice for managed-binary uninstall.
pub struct UninstallDeps {
    pub read_directory: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
            + Send
            + Sync,
    >,
    pub remove: Arc<
        dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>
            + Send
            + Sync,
    >,
    pub exists: Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    pub consume_prepared_binary_reservation: Arc<dyn Fn(&str) + Send + Sync>,
    pub has_prepared_binary_reservation:
        Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>,
    pub with_install_permit: Arc<
        dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), AcpRegistryError>> + Send>>
            + Send
            + Sync,
    >,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpRegistryManagedBinaryUninstallResult {
    #[serde(rename = "agentId")]
    pub agent_id: String,
    pub removed: bool,
}

/// `uninstallManagedBinary` (lines 2186–2277) with injected deps.
pub async fn uninstall_managed_binary(
    deps: &UninstallDeps,
    installs_directory: &str,
    settings: &ProviderSettingsSnapshot,
    agent_id_input: &str,
) -> Result<AcpRegistryManagedBinaryUninstallResult, AcpRegistryError> {
    let safe_agent_id = decode_bounded_agent_id(agent_id_input).map_err(|_| AcpRegistryError {
        reason: "install_failed".to_string(),
        detail: "ACP Registry managed binary uninstall received an invalid agent ID.".to_string(),
    })?;
    // Referenced/cached agents keep their binaries; only untouched leftovers are removed.
    let is_referenced = settings.provider_instances.iter().any(|instance| {
        if instance.driver != "acpRegistry" {
            return false;
        }
        let Some(config) = instance.config.as_ref().and_then(Value::as_object) else {
            return false;
        };
        config.get("source").and_then(Value::as_str) != Some("local")
            && config.get("source").and_then(Value::as_str) != Some("m3-native")
            && config
                .get("agentId")
                .and_then(Value::as_str)
                .is_some_and(|id| id.trim() == safe_agent_id)
    });
    if is_referenced {
        (deps.consume_prepared_binary_reservation)(&safe_agent_id);
        return Ok(AcpRegistryManagedBinaryUninstallResult {
            agent_id: safe_agent_id,
            removed: false,
        });
    }
    if (deps.has_prepared_binary_reservation)(&safe_agent_id).await {
        return Ok(AcpRegistryManagedBinaryUninstallResult {
            agent_id: safe_agent_id,
            removed: false,
        });
    }
    let agent_root = join_path(&[installs_directory, &safe_agent_id]);
    let existed = (deps.exists)(&agent_root).await;
    if !existed {
        return Ok(AcpRegistryManagedBinaryUninstallResult {
            agent_id: safe_agent_id,
            removed: false,
        });
    }

    let remove = async {
        let mut removed = false;
        for version in (deps.read_directory)(agent_root.clone()).await? {
            let version_root = join_path(&[&agent_root, &version]);
            for entry in (deps.read_directory)(version_root.clone()).await? {
                if !is_platform_target_name(&entry) {
                    continue;
                }
                (deps.remove)(join_path(&[&version_root, &entry]), true).await?;
                removed = true;
            }
            if (deps.read_directory)(version_root.clone())
                .await?
                .is_empty()
            {
                (deps.remove)(version_root, true).await?;
            }
        }
        if (deps.read_directory)(agent_root.clone()).await?.is_empty() {
            (deps.remove)(agent_root.clone(), true).await?;
        }
        Ok::<bool, String>(removed)
    };
    let removed = remove.await.map_err(|_| AcpRegistryError {
        reason: "install_failed".to_string(),
        detail: format!(
            "Could not remove managed binaries for ACP Registry agent {safe_agent_id}."
        ),
    })?;
    Ok(AcpRegistryManagedBinaryUninstallResult {
        agent_id: safe_agent_id,
        removed,
    })
}

/// `decodeBoundedAgentId` (part 1 decode, Result-shaped for the service).
pub fn decode_bounded_agent_id(value: &str) -> Result<String, String> {
    part1_decode_bounded_agent_id(value).ok_or_else(|| "invalid bounded agent id".to_string())
}

fn _unused_bounded_check(value: &str) -> bool {
    is_bounded_agent_id(value)
}

fn is_platform_target_name(entry: &str) -> bool {
    // /^(?:darwin|linux|windows)-(?:aarch64|x86_64)$/u
    let Some((os, arch)) = entry.split_once('-') else {
        return false;
    };
    matches!(os, "darwin" | "linux" | "windows") && matches!(arch, "aarch64" | "x86_64")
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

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

    // TS: withClineThinking branches (part-6 slice)
    #[test]
    fn cline_thinking_only_appends_for_cline_agents() {
        assert_eq!(
            with_cline_thinking(&["acp".to_string()], "cline", "/usr/bin/cline", " High "),
            ["acp", "--thinking", "high"]
        );
        assert_eq!(
            with_cline_thinking(&["acp".to_string()], "cline", "/usr/bin/cline", "off"),
            ["acp"]
        );
        assert_eq!(
            with_cline_thinking(&["acp".to_string()], "codex", "/usr/bin/codex", "high"),
            ["acp"]
        );
        assert_eq!(
            with_cline_thinking(&["acp".to_string()], "cline", "other-tool", "none"),
            ["acp", "--thinking", "none"]
        );
    }

    // packages/contracts/src/acpRegistry.test.ts:49 "recognizes Cline by registry id, executable,
    // then display name" and :68 "recognizes a local Cline launched through node"
    #[test]
    fn recognizes_cline_by_id_executable_script_then_display_name() {
        let is_cline = |agent_id, command, args: &[&str], display_name| {
            let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
            is_cline_acp_registry_agent(&ClineAgentInput {
                agent_id,
                command,
                args: &args,
                display_name,
            })
        };
        assert!(is_cline("cline", "", &[], ""));
        assert!(is_cline("custom-agent", "/opt/cline", &[], ""));
        assert!(is_cline("custom-agent", r"C:\tools\cline.cmd", &[], ""));
        assert!(!is_cline(
            "custom-agent",
            r"C:\tools\cline-helper.exe",
            &[],
            ""
        ));
        assert!(is_cline("", "", &[], "My Cline"));
        assert!(!is_cline("devin", "", &[], "Devin"));
        assert!(is_cline(
            "",
            r"C:\Program Files\nodejs\node.EXE",
            &[
                r"C:\Users\me\AppData\Roaming\npm\node_modules\cline\bin\cline",
                "--acp"
            ],
            "",
        ));
        assert!(!is_cline(
            "",
            "/usr/bin/node",
            &[
                "--no-warnings",
                "/opt/tools/other-agent/bin/agent.js",
                "--acp"
            ],
            "",
        ));
    }

    #[tokio::test]
    async fn resolve_requires_agent_id_and_reports_missing_runner() {
        let deps = ResolveDeps {
            resolve_executable: Arc::new(|_, _| Box::pin(async { None })),
            ensure_global_package: Arc::new(|_, _, _, _| {
                Box::pin(async {
                    Ok(PackageInstallReceipt {
                        bin_directory: "/bin".to_string(),
                        executable_path: "/bin/tool".to_string(),
                    })
                })
            }),
            install_binary: Arc::new(|_, _| Box::pin(async { Ok("/bin/tool".to_string()) })),
            with_install_permit: Arc::new(|_| Box::pin(async { Ok(()) })),
            consume_prepared_binary_reservation: Arc::new(|_| {}),
            acquire_runtime_temp_environment: Arc::new(|_, env| Box::pin(async move { Ok(env) })),
            follow_updated_extension: Arc::new(|command| Box::pin(async move { command })),
            resolve_m3_agent_host: Arc::new(|_, _| Box::pin(async { None })),
            load_registry: Arc::new(|| {
                Box::pin(async {
                    Ok(AcpRegistryIndex {
                        version: "1".to_string(),
                        agents: vec![test_agent("codex")],
                    })
                })
            }),
            refresh_registry: Arc::new(|| {
                Box::pin(async {
                    Ok(AcpRegistryIndex {
                        version: "2".to_string(),
                        agents: vec![test_agent("codex")],
                    })
                })
            }),
            m3_agent_host_executable_name: Arc::new(|| "agent-host".to_string()),
            m3_agent_host_path_env: "M3_AGENT_HOST_PATH".to_string(),
        };
        let host_env: HashMap<String, String> = HashMap::new();
        let settings = AcpRegistrySettings {
            source: "remote".to_string(),
            agent_id: "  ".to_string(),
            ..Default::default()
        };
        let error = resolve(
            &deps, &settings, "/ws", None, &host_env, "linux", "x64", None, None,
        )
        .await
        .expect_err("blank agent id");
        assert_eq!(error.reason, "agent_not_configured");
        assert_eq!(
            error.detail,
            "ACP Registry provider requires a registry agent ID."
        );

        let settings = AcpRegistrySettings {
            source: "m3-native".to_string(),
            ..Default::default()
        };
        let error = resolve(
            &deps, &settings, "/ws", None, &host_env, "linux", "x64", None, None,
        )
        .await
        .expect_err("missing m3 host");
        assert_eq!(error.reason, "runner_unavailable");
        assert_eq!(
            error.detail,
            "The bundled M3 native agent host (agent-host) was not found. Build native/agent-host with Cargo or set M3_AGENT_HOST_PATH."
        );

        let local = AcpRegistrySettings {
            source: "local".to_string(),
            command_path: "  ".to_string(),
            ..Default::default()
        };
        let error = resolve(
            &deps, &local, "/ws", None, &host_env, "linux", "x64", None, None,
        )
        .await
        .expect_err("blank local command");
        assert_eq!(error.reason, "agent_not_configured");
        assert_eq!(error.detail, "Local ACP provider requires an executable.");
    }

    #[test]
    fn local_executable_validation_and_bounded_ids() {
        let error = validate_local_executable("tool.bat", "win32").expect_err("batch");
        assert_eq!(error.reason, "runner_unavailable");
        assert!(validate_local_executable("tool.exe", "win32").is_ok());
        assert!(validate_local_executable("tool.cmd", "linux").is_ok());
        assert_eq!(decode_bounded_agent_id("codex").expect("id"), "codex");
        assert!(decode_bounded_agent_id("-bad").is_err());
        assert!(decode_bounded_agent_id("").is_err());
        assert!(is_platform_target_name("linux-x86_64"));
        assert!(is_platform_target_name("windows-aarch64"));
        assert!(!is_platform_target_name("darwin-arm64"));
        assert_eq!(UNPACKING_AGENT_IDS, ["antigravity-acp"]);
    }

    #[tokio::test]
    async fn uninstall_refuses_referenced_and_removes_leftovers() {
        let directory = tempfile::tempdir().expect("tempdir");
        let installs = directory.path().join("installs");
        let agent_root = installs.join("codex");
        std::fs::create_dir_all(agent_root.join("1.0.0/linux-x86_64")).expect("mkdir");
        std::fs::write(agent_root.join("1.0.0/linux-x86_64/codex"), "exe").expect("exe");

        let deps = UninstallDeps {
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
            exists: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move { std::path::Path::new(&path).exists() })
            }),
            consume_prepared_binary_reservation: Arc::new(|_| {}),
            has_prepared_binary_reservation: Arc::new(|_| Box::pin(async { false })),
            with_install_permit: Arc::new(|_| Box::pin(async { Ok(()) })),
        };
        let installs_str = installs.to_string_lossy().into_owned();

        // Referenced by a non-local acpRegistry instance: kept.
        let referenced = ProviderSettingsSnapshot {
            provider_instances: vec![ProviderInstanceRecord {
                driver: "acpRegistry".to_string(),
                config: Some(serde_json::json!({
                    "source": "remote",
                    "agentId": "codex",
                })),
            }],
        };
        let kept = uninstall_managed_binary(&deps, &installs_str, &referenced, "codex")
            .await
            .expect("uninstall");
        assert!(!kept.removed);
        assert!(agent_root.join("1.0.0/linux-x86_64/codex").exists());

        // Unreferenced: platform dirs removed.
        let empty = ProviderSettingsSnapshot::default();
        let removed = uninstall_managed_binary(&deps, &installs_str, &empty, "codex")
            .await
            .expect("uninstall");
        assert!(removed.removed);
        assert!(!agent_root.exists());

        // Invalid agent id is refused.
        let error = uninstall_managed_binary(&deps, &installs_str, &empty, "-bad")
            .await
            .expect_err("invalid id");
        assert_eq!(
            error.detail,
            "ACP Registry managed binary uninstall received an invalid agent ID."
        );
    }
}
