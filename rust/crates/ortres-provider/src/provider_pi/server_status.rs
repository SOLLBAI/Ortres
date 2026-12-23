#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/status.ts` (766 lines).
//! Slice 5 of #1432 (C8). Model/command discovery over the slice-3 RPC
//! transport, version/status probing, unavailable-model guidance, initial
//! snapshot, and version-advisory enrichment. Snapshot-builder helpers from
//! `provider-core/snapshotProbe` are not merged yet, so they are carried
//! locally as JSON builders (same pattern as slice 4); RPC and binary
//! probing run over injected slices.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::provider_core::server_compatibility::{
    BrokenVersionDetailInput, ProviderCompatibilityLookup, broken_version_detail,
};
use crate::provider_pi::server_flavor::PiFlavor;
use crate::provider_pi::settings::{CustomModelSetting, PiSettings};
use crate::server_commands::{
    PiDiscoveredCommands, parse_pi_discovered_commands, with_pi_builtin_slash_commands,
};
use crate::server_gateway::PiBackgroundGateway;
use crate::server_mcp_injection::{
    BuildPiRpcLaunchInput, PiLaunchArgsResolution, build_pi_rpc_launch, resolve_pi_launch_args,
};
use crate::server_model_capabilities::{empty_pi_model_capabilities, pi_model_capabilities};
use crate::server_rpc::{PiRpcConnection, PiRpcError, pi_record_field, pi_record_string};

const VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;
const PI_RPC_DISCOVERY_TIMEOUT_MS: u64 = 30_000;
const PI_TEXT_GENERATION_DISCOVERY_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// A failed response echoes Pi's own `command` field as the operation, so log only names we sent.
pub const PI_LOGGED_RPC_OPERATIONS: &[&str] = &[
    "spawn",
    "read",
    "write",
    "exit",
    "terminate",
    "get_state",
    "get_available_models",
    "get_commands",
];

const PI_PROJECT_TRUST_ARGUMENTS: &[&str] = &["--approve", "-a", "--no-approve", "-na"];

/// `piPresentation` (lines 54–61).
pub fn pi_presentation(flavor: &PiFlavor) -> Value {
    json!({
        "displayName": flavor.display_name,
        "showInteractionModeToggle": false,
        "supportedRuntimeModes": ["approval-required", "auto-accept-edits", "full-access"],
        "reportsContextWindow": true,
    })
}

/// `providerProbeEnvironment` (`snapshotProbe` lines 136–138).
pub fn provider_probe_environment(
    environment: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut next = environment.clone();
    next.insert("MISE_OFFLINE".to_string(), "1".to_string());
    next
}

/// `parseGenericCliVersion` (`snapshotProbe` lines 191–195): first
/// `\bv?(\d+\.\d+\.\d+)\b` match. Carried locally until the
/// `provider-core/snapshotProbe` port merges (slice 1 carries the same helper).
pub fn parse_generic_cli_version(output: &str) -> Option<String> {
    let bytes = output.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let at_boundary =
            index == 0 || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_');
        if at_boundary {
            let mut start = index;
            if matches!(bytes.get(start), Some(b'v' | b'V')) {
                start += 1;
            }
            if let Some(end) = match_semver_at(bytes, start) {
                return Some(output[start..end].to_string());
            }
        }
        index += 1;
    }
    None
}

fn match_semver_at(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    for segment in 0..3 {
        let digits_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == digits_start {
            return None;
        }
        if segment < 2 {
            if bytes.get(index) != Some(&b'.') {
                return None;
            }
            index += 1;
        }
    }
    let next_is_word =
        index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_');
    if next_is_word {
        return None;
    }
    Some(index)
}

/// `resolveProviderProbeTimeoutMs` (`snapshotProbe` lines 48–59): overrides
/// only extend, capped at signed 32-bit. Carried locally (see above).
pub fn resolve_provider_probe_timeout_ms(
    provider: &str,
    default_timeout_ms: u64,
    environment: &HashMap<String, String>,
) -> u64 {
    let key = format!("ORTRES_{}_PROBE_TIMEOUT_MS", provider.to_uppercase());
    let parsed = environment
        .get(&key)
        .and_then(|value| value.parse::<i64>().ok());
    match parsed {
        Some(timeout_ms)
            if timeout_ms > default_timeout_ms as i64 && timeout_ms <= 2_147_483_647 =>
        {
            timeout_ms as u64
        }
        _ => default_timeout_ms,
    }
}

/// `CommandResult` (`snapshotProbe` lines 66–70).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub stdout: String,
    pub stderr: String,
    pub code: i64,
}

/// `parseCliVersionResult` (`snapshotProbe` lines 198–203).
pub fn parse_cli_version_result(result: &CommandResult) -> Option<String> {
    if result.code != 0 {
        return None;
    }
    parse_generic_cli_version(&format!("{}\n{}", result.stdout, result.stderr))
}

/// `piDefaultModel` (lines 90–95).
pub fn pi_default_model(flavor: &PiFlavor) -> Value {
    json!({
        "slug": "default",
        "name": format!("{} default", flavor.display_name),
        "isCustom": false,
        "capabilities": serde_json::to_value(empty_pi_model_capabilities()).unwrap_or(Value::Null),
    })
}

/// `providerModelsFromSettings` (`snapshotProbe` lines 205–267), JSON form:
/// name overrides for built-ins, custom entries appended, aliases skipped.
pub fn provider_models_from_settings(
    built_in_models: &[Value],
    custom_models: &[CustomModelSetting],
) -> Vec<Value> {
    // readCustomModelEntries normalization: bare strings are slugs with slug-as-name.
    let entries: Vec<(String, String, Option<Value>)> = custom_models
        .iter()
        .map(|entry| match entry {
            CustomModelSetting::Slug(slug) => (slug.clone(), slug.clone(), None),
            CustomModelSetting::Entry(model) => (
                model.slug.clone(),
                model.name.clone().unwrap_or_else(|| model.slug.clone()),
                model.capabilities.clone(),
            ),
        })
        .collect();
    if entries.is_empty() {
        return built_in_models.to_vec();
    }
    let built_in_slugs: HashSet<&str> = built_in_models
        .iter()
        .filter_map(|model| model.get("slug").and_then(Value::as_str))
        .collect();
    let mut alias_to_slug: HashMap<String, String> = HashMap::new();
    for model in built_in_models {
        let Some(slug) = model.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if let Some(Value::Array(aliases)) = model.get("aliases") {
            for alias in aliases.iter().filter_map(Value::as_str) {
                if !built_in_slugs.contains(alias) && !alias_to_slug.contains_key(alias) {
                    alias_to_slug.insert(alias.to_string(), slug.to_string());
                }
            }
        }
    }
    let mut name_overrides: HashMap<String, String> = HashMap::new();
    for (slug, name, _capabilities) in &entries {
        if slug == name {
            continue;
        }
        if built_in_slugs.contains(slug.as_str()) {
            name_overrides.insert(slug.clone(), name.clone());
            continue;
        }
        if let Some(successor) = alias_to_slug.get(slug)
            && !name_overrides.contains_key(successor)
        {
            name_overrides.insert(successor.clone(), name.clone());
        }
    }
    let mut resolved: Vec<Value> = built_in_models
        .iter()
        .map(|model| {
            let slug = model.get("slug").and_then(Value::as_str).unwrap_or("");
            match name_overrides.get(slug) {
                Some(name) => {
                    let mut next = model.clone();
                    if let Value::Object(map) = &mut next {
                        map.remove("shortName");
                        map.insert("name".to_string(), json!(name));
                    }
                    next
                }
                None => model.clone(),
            }
        })
        .collect();
    let mut seen: HashSet<String> = resolved
        .iter()
        .filter_map(|model| {
            model
                .get("slug")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    for (slug, name, _capabilities) in &entries {
        if seen.contains(slug) || alias_to_slug.contains_key(slug) {
            continue;
        }
        seen.insert(slug.clone());
        let mut model = json!({
            "slug": slug,
            "name": name,
            "isCustom": true,
        });
        if let Some(object) = model.as_object_mut() {
            object.insert(
                "capabilities".to_string(),
                serde_json::to_value(empty_pi_model_capabilities()).unwrap_or(Value::Null),
            );
        }
        resolved.push(model);
    }
    resolved
}

/// `piModelsFromSettings` (lines 97–108).
pub fn pi_models_from_settings(
    custom_models: &[CustomModelSetting],
    discovered: &[Value],
    flavor: &PiFlavor,
) -> Vec<Value> {
    let mut built_ins = vec![pi_default_model(flavor)];
    built_ins.extend(discovered.iter().cloned());
    provider_models_from_settings(&built_ins, custom_models)
}

/// `buildServerProvider` (`snapshotProbe` lines 318–369), JSON form without
/// the driver version advisory (no `driver` is passed by Pi status).
pub fn build_server_provider(
    presentation: &Value,
    enabled: bool,
    checked_at: &str,
    models: &[Value],
    slash_commands: &[Value],
    skills: &[Value],
    probe: &Value,
) -> Value {
    let mut draft = Map::new();
    draft.insert(
        "displayName".to_string(),
        presentation
            .get("displayName")
            .cloned()
            .unwrap_or(Value::Null),
    );
    if let Some(value) = presentation.get("supportsConversationRollback") {
        draft.insert("supportsConversationRollback".to_string(), value.clone());
    }
    if let Some(value) = presentation
        .get("badgeLabel")
        .filter(|value| !value.is_null())
    {
        draft.insert("badgeLabel".to_string(), value.clone());
    }
    if let Some(value) = presentation.get("showInteractionModeToggle") {
        draft.insert("showInteractionModeToggle".to_string(), value.clone());
    }
    if let Some(value) = presentation.get("reportsContextWindow") {
        draft.insert("reportsContextWindow".to_string(), value.clone());
    }
    if let Some(Value::Array(modes)) = presentation.get("supportedRuntimeModes") {
        draft.insert(
            "supportedRuntimeModes".to_string(),
            Value::Array(modes.clone()),
        );
    }
    draft.insert("enabled".to_string(), Value::Bool(enabled));
    draft.insert(
        "installed".to_string(),
        probe
            .get("installed")
            .cloned()
            .unwrap_or(Value::Bool(false)),
    );
    draft.insert(
        "version".to_string(),
        probe.get("version").cloned().unwrap_or(Value::Null),
    );
    let status = if enabled {
        probe.get("status").cloned().unwrap_or(Value::Null)
    } else {
        json!("disabled")
    };
    draft.insert("status".to_string(), status);
    draft.insert(
        "auth".to_string(),
        probe
            .get("auth")
            .cloned()
            .unwrap_or(json!({"status": "unknown"})),
    );
    draft.insert(
        "setup".to_string(),
        json!({"canAuthenticate": false, "canInstall": false}),
    );
    draft.insert("checkedAt".to_string(), json!(checked_at));
    if let Some(message) = probe.get("message").filter(|value| !value.is_null()) {
        draft.insert("message".to_string(), message.clone());
    }
    draft.insert("models".to_string(), Value::Array(models.to_vec()));
    draft.insert(
        "slashCommands".to_string(),
        Value::Array(slash_commands.to_vec()),
    );
    draft.insert("skills".to_string(), Value::Array(skills.to_vec()));
    if let Some(limits) = probe.get("usageLimits").filter(|value| !value.is_null()) {
        draft.insert("usageLimits".to_string(), limits.clone());
    }
    Value::Object(draft)
}

/// `PiDiscovery` (lines 83–89).
#[derive(Debug, Clone, PartialEq)]
pub struct PiDiscovery {
    pub models: Vec<Value>,
    pub slash_commands: Vec<Value>,
    pub skills: Vec<Value>,
    pub authenticated: bool,
    pub unavailable_active_model: Option<(String, String)>,
    pub text_generation_unavailable: bool,
}

/// `parseDiscoveredModels` (lines 110–149).
pub fn parse_discovered_models(data: &Value, state: &Value) -> Result<Vec<Value>, PiRpcError> {
    let Some(Value::Array(models)) = pi_record_field(data, "models") else {
        return Err(PiRpcError::with_detail(
            "get_available_models",
            "Invalid model inventory".to_string(),
        ));
    };
    let active_model = pi_record_field(state, "model");
    let active_provider = active_model.and_then(|model| pi_record_string(model, "provider"));
    let active_model_id = active_model.and_then(|model| pi_record_string(model, "id"));
    let mut seen: HashSet<String> = HashSet::new();
    let mut parsed: Vec<Value> = Vec::new();
    for model in models {
        let Some(provider) = pi_record_string(model, "provider") else {
            return Err(PiRpcError::with_detail(
                "get_available_models",
                "Invalid model identity".to_string(),
            ));
        };
        let Some(id) = pi_record_string(model, "id") else {
            return Err(PiRpcError::with_detail(
                "get_available_models",
                "Invalid model identity".to_string(),
            ));
        };
        if provider.trim().is_empty() || id.trim().is_empty() {
            return Err(PiRpcError::with_detail(
                "get_available_models",
                "Invalid model identity".to_string(),
            ));
        }
        let slug = format!("{provider}/{id}");
        if !seen.insert(slug.clone()) {
            continue;
        }
        let thinking_level =
            if provider == active_provider.unwrap_or("") && id == active_model_id.unwrap_or("") {
                pi_record_string(state, "thinkingLevel")
            } else {
                None
            };
        let capabilities = pi_model_capabilities(
            model,
            &thinking_level.map_or(Value::Null, |level| json!(level)),
        );
        parsed.push(json!({
            "slug": slug,
            "name": pi_record_string(model, "name").unwrap_or(&slug),
            "subProvider": provider,
            "isCustom": false,
            "capabilities": serde_json::to_value(capabilities).unwrap_or(Value::Null),
        }));
    }
    Ok(parsed)
}

/// Binary-runner slice (`spawnAndCollect`): (command, args, env, cwd) -> result.
pub type SpawnAndCollectFn = Arc<
    dyn Fn(
            String,
            Vec<String>,
            HashMap<String, String>,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = Result<CommandResult, String>> + Send>>
        + Send
        + Sync,
>;

/// `isCommandMissingCause` (`snapshotProbe` lines 126-129): the not-found
/// error shapes become the slice's `command-not-found` marker string here.
pub fn is_command_missing_error(error_text: &str) -> bool {
    (error_text.contains("Provider command") && error_text.contains("was not found"))
        || error_text.contains("NotFound")
}

/// `runPiVersionCommand` (lines 398-416).
pub async fn run_pi_version_command(
    spawn_and_collect: &SpawnAndCollectFn,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    flavor: &PiFlavor,
) -> Result<CommandResult, String> {
    let command = if settings.binary_path.is_empty() {
        flavor.binary_name.to_string()
    } else {
        settings.binary_path.clone()
    };
    spawn_and_collect(
        command,
        vec!["--version".to_string()],
        environment.clone(),
        cwd.map(str::to_string),
    )
    .await
}

fn decode_auth_check_reason(output: &CommandResult) -> Option<String> {
    let value: Value = serde_json::from_str(&output.stdout).ok()?;
    value
        .get("reason")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `describeUnavailablePiModel` (lines 424-462). Asks `pi auth check` whether
/// credentials are missing, without refreshing or printing them.
pub async fn describe_unavailable_pi_model(
    spawn_and_collect: &SpawnAndCollectFn,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    launch_args: &[String],
    model: &(String, String),
) -> String {
    let (provider, id) = model;
    let label = format!("Pi default ({provider}/{id})");
    let unavailable = format!(
        "{label} uses {provider}, which has no available models in Pi. Choose another model, or check that provider's setup and the Pi launch arguments."
    );
    if launch_args.iter().any(|arg| arg == "--api-key") {
        return unavailable;
    }
    let command = if settings.binary_path.is_empty() {
        "pi".to_string()
    } else {
        settings.binary_path.clone()
    };
    let timeout_ms = resolve_provider_probe_timeout_ms("pi", DEFAULT_TIMEOUT_MS, environment);
    let future = spawn_and_collect(
        command,
        vec![
            "auth".to_string(),
            "check".to_string(),
            "--provider".to_string(),
            provider.clone(),
            "--json".to_string(),
            "--no-refresh".to_string(),
        ],
        environment.clone(),
        None,
    );
    let output = match tokio::time::timeout(Duration::from_millis(timeout_ms), future).await {
        Ok(Ok(result)) => Some(result),
        _ => None,
    };
    let missing_credentials = output
        .as_ref()
        .and_then(decode_auth_check_reason)
        .map(|reason| reason == "credentials_not_configured")
        .unwrap_or(false);
    if missing_credentials {
        format!(
            "{label} has no credentials configured for {provider}. Choose another model, or run `pi` in a terminal and use /login or configure its API key."
        )
    } else {
        unavailable
    }
}

/// Clock slice (`DateTime.now` formatted ISO): injected for determinism.
pub type NowIsoFn = Arc<dyn Fn() -> String + Send + Sync>;

fn iso_now() -> String {
    // Wall-clock seconds-precision ISO-8601 (the TS value is DateTime.formatIso).
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let secs_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (if month <= 2 { y + 1 } else { y }, month as u32, day as u32)
}

/// `buildInitialPiProviderSnapshot` (lines 464-501).
pub fn build_initial_pi_provider_snapshot(
    settings: &PiSettings,
    flavor: &PiFlavor,
    checked_at: &str,
) -> Value {
    let models = pi_models_from_settings(&settings.custom_models, &[], flavor);
    let presentation = pi_presentation(flavor);
    if !settings.enabled {
        return build_server_provider(
            &presentation,
            false,
            checked_at,
            &models,
            &[],
            &[],
            &json!({
                "installed": false,
                "version": null,
                "status": "warning",
                "auth": {"status": "unknown"},
                "message": format!("{} is disabled in Ortres settings.", flavor.display_name),
            }),
        );
    }
    build_server_provider(
        &presentation,
        true,
        checked_at,
        &models,
        &[],
        &[],
        &json!({
            "installed": true,
            "version": null,
            "status": "warning",
            "auth": {"status": "unknown"},
            "message": format!("Checking {} CLI availability...", flavor.display_name),
        }),
    )
}

/// Default clock for `build_initial_pi_provider_snapshot_now`.
pub fn default_now_iso() -> String {
    iso_now()
}

/// `buildInitialPiProviderSnapshot` with the wall clock (lines 464-501).
pub fn build_initial_pi_provider_snapshot_now(settings: &PiSettings, flavor: &PiFlavor) -> Value {
    let checked_at = iso_now();
    build_initial_pi_provider_snapshot(settings, flavor, &checked_at)
}

/// RPC connection factory slice (`makePiDiscoveryConnection`, lines 151-184):
/// builds the launch and returns a live connection.
pub type MakeDiscoveryConnectionFn = Arc<
    dyn Fn(
            PiSettings,
            HashMap<String, String>,
            Vec<String>,
            Option<String>,
            bool,
            Option<PiBackgroundGateway>,
            PiFlavor,
        ) -> Pin<Box<dyn Future<Output = Result<PiRpcConnection, PiRpcError>> + Send>>
        + Send
        + Sync,
>;

fn discovery_launch_input(
    launch_args: &[String],
    environment: &HashMap<String, String>,
    text_generation_launch: bool,
    gateway: Option<&PiBackgroundGateway>,
) -> BuildPiRpcLaunchInput {
    BuildPiRpcLaunchInput {
        launch_args: launch_args.to_vec(),
        environment: environment.clone(),
        mcp_session: None,
        extension_path: None,
        session_path: None,
        ephemeral: true,
        short_lived: true,
        disable_extensions: text_generation_launch,
        disable_tools: text_generation_launch,
        gateway: gateway.map(|found| found.launch.clone()),
        gateway_extension_path: gateway.map(|found| found.extension_path.clone()),
        runtime_mode: None,
        tool_profile: None,
    }
}

/// `makePiDiscoveryConnection` launch computation (lines 160-171).
pub fn discovery_launch(
    launch_args: &[String],
    environment: &HashMap<String, String>,
    text_generation_launch: bool,
    gateway: Option<&PiBackgroundGateway>,
) -> crate::server_mcp_injection::PiRpcLaunch {
    build_pi_rpc_launch(&discovery_launch_input(
        launch_args,
        environment,
        text_generation_launch,
        gateway,
    ))
}

/// `readPiInventory` (lines 200-224) over a made connection.
#[allow(clippy::too_many_arguments)]
pub async fn read_pi_inventory(
    make_connection: &MakeDiscoveryConnectionFn,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    launch_args: &[String],
    timeout_ms: u64,
    cwd: Option<&str>,
    gateway: Option<PiBackgroundGateway>,
    flavor: &PiFlavor,
) -> Result<(Value, Value, Option<Value>), PiRpcError> {
    let connection = make_connection(
        settings.clone(),
        environment.clone(),
        launch_args.to_vec(),
        cwd.map(str::to_string),
        false,
        gateway,
        flavor.clone(),
    )
    .await?;
    let state_data = connection
        .request(&json!({"type": "get_state"}), Some(timeout_ms))
        .await
        .map_err(rpc_request_error)?;
    let models_data = connection
        .request(&json!({"type": "get_available_models"}), Some(timeout_ms))
        .await
        .map_err(rpc_request_error)?;
    let commands_data = connection
        .request(&json!({"type": "get_commands"}), Some(timeout_ms))
        .await
        .ok();
    Ok((state_data, models_data, commands_data))
}

fn rpc_request_error(error: crate::server_rpc::PiRpcRequestError) -> PiRpcError {
    match error {
        crate::server_rpc::PiRpcRequestError::Rpc(error) => error,
        crate::server_rpc::PiRpcRequestError::Timeout(timeout) => PiRpcError {
            operation: timeout.operation,
            detail: Some(format!("timed out after {}ms", timeout.timeout_ms)),
            cause: None,
        },
    }
}

/// `discoverPiTextGenerationModelSlugs` (lines 228-250).
pub async fn discover_text_generation_model_slugs(
    make_connection: &MakeDiscoveryConnectionFn,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    launch_args: &[String],
    cwd: Option<&str>,
    gateway: Option<PiBackgroundGateway>,
    flavor: &PiFlavor,
) -> Result<HashSet<String>, PiRpcError> {
    let connection = make_connection(
        settings.clone(),
        environment.clone(),
        launch_args.to_vec(),
        cwd.map(str::to_string),
        true,
        gateway,
        flavor.clone(),
    )
    .await?;
    let models_data = connection
        .request(&json!({"type": "get_available_models"}), None)
        .await
        .map_err(rpc_request_error)?;
    let models = parse_discovered_models(&models_data, &Value::Null)?;
    Ok(models
        .iter()
        .filter_map(|model| {
            model
                .get("slug")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect())
}

fn is_read_or_exit_error(error: &PiRpcError) -> bool {
    error.operation == "read" || error.operation == "exit"
}

/// `discoverPiViaRpc` (lines 252-347).
pub async fn discover_pi_via_rpc(
    make_connection: &MakeDiscoveryConnectionFn,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    launch_args: &[String],
    cwd: Option<&str>,
    gateway_source: &Arc<dyn crate::server_gateway::PiGatewaySourceTrait>,
    flavor: &PiFlavor,
) -> Result<PiDiscovery, PiRpcError> {
    let timeout_ms = resolve_provider_probe_timeout_ms(
        flavor.driver_kind,
        PI_RPC_DISCOVERY_TIMEOUT_MS,
        environment,
    );
    // Models of a managed server are listed only while Pi holds a credential for its provider.
    let (gateway, _lease) = gateway_source.for_background().await.unzip();

    // This optional probe must finish before the normal discovery deadline so
    // it cannot discard an otherwise usable catalog and authentication state.
    let text_generation_slugs_future = {
        let make_connection = Arc::clone(make_connection);
        let settings = settings.clone();
        let environment = environment.clone();
        let launch_args = launch_args.to_vec();
        let cwd = cwd.map(str::to_string);
        let gateway = gateway.clone();
        let flavor = flavor.clone();
        async move {
            let result = discover_text_generation_model_slugs(
                &make_connection,
                &settings,
                &environment,
                &launch_args,
                cwd.as_deref(),
                gateway,
                &flavor,
            )
            .await;
            match result {
                Ok(slugs) => {
                    if slugs.is_empty() {
                        Some(HashSet::new())
                    } else {
                        Some(slugs)
                    }
                }
                Err(error) if is_read_or_exit_error(&error) => Some(HashSet::new()),
                Err(_) => None,
            }
        }
    };
    let text_generation_slugs = tokio::time::timeout(
        Duration::from_millis(PI_TEXT_GENERATION_DISCOVERY_TIMEOUT_MS),
        text_generation_slugs_future,
    )
    .await
    .ok()
    .flatten();

    let (state_data, models_data, commands_data) = match read_pi_inventory(
        make_connection,
        settings,
        environment,
        launch_args,
        timeout_ms,
        cwd,
        gateway.clone(),
        flavor,
    )
    .await
    {
        Ok(inventory) => inventory,
        Err(error)
            if is_read_or_exit_error(&error)
                && !launch_args
                    .iter()
                    .any(|arg| PI_PROJECT_TRUST_ARGUMENTS.contains(&arg.as_str())) =>
        {
            // Pi's RPC mode reads stdin only after session_start, so a startup dialog
            // can never be answered and Pi exits. Retry declining project trust
            // unless the user chose a trust mode.
            let mut retry_args = launch_args.to_vec();
            retry_args.push("--no-approve".to_string());
            read_pi_inventory(
                make_connection,
                settings,
                environment,
                &retry_args,
                timeout_ms,
                cwd,
                gateway.clone(),
                flavor,
            )
            .await?
        }
        Err(error) => return Err(error),
    };

    let discovered_models = parse_discovered_models(&models_data, &state_data)?;
    let discovered_commands =
        parse_pi_discovered_commands(commands_data.as_ref().unwrap_or(&Value::Null));
    let PiDiscoveredCommands {
        slash_commands,
        skills,
    } = discovered_commands;
    // Pi lists only models of providers it holds credentials for, including
    // extension, virtual and --api-key ones.
    let models: Vec<Value> = match &text_generation_slugs {
        None => discovered_models.clone(),
        Some(allowed) => discovered_models
            .iter()
            .map(|model| {
                let slug = model.get("slug").and_then(Value::as_str).unwrap_or("");
                if allowed.contains(slug) {
                    model.clone()
                } else {
                    let mut next = model.clone();
                    if let Value::Object(map) = &mut next {
                        map.insert("supportsTextGeneration".to_string(), Value::Bool(false));
                    }
                    next
                }
            })
            .collect(),
    };
    let active_model = pi_record_field(&state_data, "model");
    let active_provider = active_model.and_then(|model| pi_record_string(model, "provider"));
    let active_model_id = active_model.and_then(|model| pi_record_string(model, "id"));
    let unavailable_active_model = match (active_provider, active_model_id) {
        (Some(provider), Some(id))
            if !discovered_models.iter().any(|model| {
                model.get("subProvider").and_then(Value::as_str) == Some(provider)
            }) =>
        {
            Some((provider.to_string(), id.to_string()))
        }
        _ => None,
    };
    Ok(PiDiscovery {
        models,
        slash_commands: with_pi_builtin_slash_commands(slash_commands)
            .into_iter()
            .map(|command| serde_json::to_value(command).unwrap_or(Value::Null))
            .collect(),
        skills: skills
            .into_iter()
            .map(|skill| serde_json::to_value(skill).unwrap_or(Value::Null))
            .collect(),
        authenticated: !discovered_models.is_empty(),
        unavailable_active_model,
        text_generation_unavailable: text_generation_slugs
            .as_ref()
            .map(|slugs| slugs.is_empty())
            .unwrap_or(false),
    })
}

/// `discoverPiCommandsForCwd` (lines 349-396).
pub async fn discover_pi_commands_for_cwd(
    make_connection: &MakeDiscoveryConnectionFn,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    cwd: &str,
    flavor: &PiFlavor,
) -> Result<Value, PiRpcError> {
    let resolved = match resolve_pi_launch_args(&settings.launch_args) {
        PiLaunchArgsResolution::Ok { args } => args,
        PiLaunchArgsResolution::Err { message } => {
            return Err(PiRpcError::with_detail("launch", message));
        }
    };
    let probe_env = provider_probe_environment(environment);
    let timeout_ms = resolve_provider_probe_timeout_ms(
        flavor.driver_kind,
        PI_RPC_DISCOVERY_TIMEOUT_MS,
        environment,
    );
    let connection = make_connection(
        settings.clone(),
        probe_env,
        resolved,
        Some(cwd.to_string()),
        false,
        None,
        flavor.clone(),
    )
    .await?;
    let request_record = json!({"type": "get_commands"});
    let request = connection.request(&request_record, Some(timeout_ms));
    let commands_data = if flavor.driver_kind == "pi" {
        let timed = tokio::time::timeout(Duration::from_millis(timeout_ms), request).await;
        match timed {
            Ok(Ok(value)) => Some(value),
            Ok(Err(error)) => return Err(rpc_request_error(error)),
            Err(_) => {
                return Err(PiRpcError {
                    operation: "discovery".to_string(),
                    detail: Some(format!("timed out after {timeout_ms}ms")),
                    cause: None,
                });
            }
        }
    } else {
        match tokio::time::timeout(Duration::from_millis(timeout_ms), request).await {
            Ok(Ok(value)) => Some(value),
            _ => None,
        }
    };
    let discovered = parse_pi_discovered_commands(commands_data.as_ref().unwrap_or(&Value::Null));
    Ok(json!({
        "slashCommands": with_pi_builtin_slash_commands(discovered.slash_commands)
            .into_iter()
            .map(|command| serde_json::to_value(command).unwrap_or(Value::Null))
            .collect::<Vec<Value>>(),
        "skills": discovered.skills
            .into_iter()
            .map(|skill| serde_json::to_value(skill).unwrap_or(Value::Null))
            .collect::<Vec<Value>>(),
    }))
}

/// `checkPiProviderStatus` inputs (lines 503-510).
pub struct CheckPiProviderStatusInput {
    pub spawn_and_collect: SpawnAndCollectFn,
    pub make_connection: MakeDiscoveryConnectionFn,
    pub gateway_source: Arc<dyn crate::server_gateway::PiGatewaySourceTrait>,
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    pub now_iso: NowIsoFn,
}

/// `checkPiProviderStatus` (lines 503-742).
pub async fn check_pi_provider_status(
    input: &CheckPiProviderStatusInput,
    settings: &PiSettings,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    flavor: &PiFlavor,
) -> Value {
    let checked_at = (input.now_iso)();
    let fallback_models = pi_models_from_settings(&settings.custom_models, &[], flavor);
    let presentation = pi_presentation(flavor);

    if !settings.enabled {
        return build_server_provider(
            &presentation,
            false,
            &checked_at,
            &fallback_models,
            &[],
            &[],
            &json!({
                "installed": false,
                "version": null,
                "status": "warning",
                "auth": {"status": "unknown"},
                "message": format!("{} is disabled in Ortres settings.", flavor.display_name),
            }),
        );
    }

    let probe_environment = provider_probe_environment(environment);
    let version_timeout = resolve_provider_probe_timeout_ms(
        flavor.driver_kind,
        VERSION_PROBE_TIMEOUT_MS,
        environment,
    );
    let version_future = run_pi_version_command(
        &input.spawn_and_collect,
        settings,
        &probe_environment,
        None,
        flavor,
    );
    let version_result =
        tokio::time::timeout(Duration::from_millis(version_timeout), version_future).await;

    let version_output = match version_result {
        Err(_elapsed) => {
            return build_server_provider(
                &presentation,
                settings.enabled,
                &checked_at,
                &fallback_models,
                &[],
                &[],
                &json!({
                    "installed": true,
                    "version": null,
                    "status": "error",
                    "auth": {"status": "unknown"},
                    "message": format!("{} CLI is installed but timed out while running `{} --version`.", flavor.display_name, flavor.binary_name),
                }),
            );
        }
        Ok(Err(error_text)) => {
            let missing = is_command_missing_error(&error_text);
            return build_server_provider(
                &presentation,
                settings.enabled,
                &checked_at,
                &fallback_models,
                &[],
                &[],
                &json!({
                    "installed": !missing,
                    "version": null,
                    "status": "error",
                    "auth": {"status": "unknown"},
                    "message": if missing {
                        format!("{} CLI (`{}`) is not installed or not on PATH. Install with `npm install -g --ignore-scripts {}`.", flavor.display_name, flavor.binary_name, flavor.npm_package_name)
                    } else {
                        format!("Failed to execute {} CLI health check.", flavor.display_name)
                    },
                }),
            );
        }
        Ok(Ok(output)) => output,
    };

    let version = parse_cli_version_result(&version_output);
    if version_output.code != 0 {
        return build_server_provider(
            &presentation,
            settings.enabled,
            &checked_at,
            &fallback_models,
            &[],
            &[],
            &json!({
                "installed": true,
                "version": version,
                "status": "error",
                "auth": {"status": "unknown"},
                "message": format!("{} CLI is installed but failed to run.", flavor.display_name),
            }),
        );
    }
    let Some(version) = version else {
        return build_server_provider(
            &presentation,
            settings.enabled,
            &checked_at,
            &fallback_models,
            &[],
            &[],
            &json!({
                "installed": true,
                "version": null,
                "status": "error",
                "auth": {"status": "unknown"},
                "message": format!("Ortres could not determine the {} version. Update {}, then refresh its status.", flavor.display_name, flavor.display_name),
            }),
        );
    };

    // Stop before discovery: broken releases persist background set_thinking_level
    // requests as the user's global default.
    let advisory = (input.compatibility)(flavor.driver_kind, &version);
    if let Some(broken) = broken_version_detail(BrokenVersionDetailInput {
        name: flavor.display_name.to_string(),
        version: version.clone(),
        advisory,
        action: None,
    }) {
        return build_server_provider(
            &presentation,
            settings.enabled,
            &checked_at,
            &fallback_models,
            &[],
            &[],
            &json!({
                "installed": true,
                "version": version,
                "status": "error",
                "auth": {"status": "unknown"},
                "message": broken,
            }),
        );
    }

    let resolved_launch_args = match resolve_pi_launch_args(&settings.launch_args) {
        PiLaunchArgsResolution::Ok { args } => args,
        PiLaunchArgsResolution::Err { message } => {
            return build_server_provider(
                &presentation,
                settings.enabled,
                &checked_at,
                &fallback_models,
                &[],
                &[],
                &json!({
                    "installed": true,
                    "version": version,
                    "status": "error",
                    "auth": {"status": "unknown"},
                    "message": message,
                }),
            );
        }
    };

    let discovery_timeout = resolve_provider_probe_timeout_ms(
        flavor.driver_kind,
        PI_RPC_DISCOVERY_TIMEOUT_MS,
        environment,
    );
    let discovery_future = discover_pi_via_rpc(
        &input.make_connection,
        settings,
        &probe_environment,
        &resolved_launch_args,
        cwd,
        &input.gateway_source,
        flavor,
    );
    let discovery_outcome =
        tokio::time::timeout(Duration::from_millis(discovery_timeout), discovery_future).await;
    let discovery = match discovery_outcome {
        Ok(Ok(discovered)) => discovered,
        Ok(Err(_error)) => {
            return build_server_provider(
                &presentation,
                settings.enabled,
                &checked_at,
                &fallback_models,
                &[],
                &[],
                &json!({
                    "installed": true,
                    "version": version,
                    "status": "ready",
                    "auth": {"status": "unknown"},
                    "message": format!("{} is available, but Ortres could not refresh its models and commands. The live session will retry startup.", flavor.display_name),
                }),
            );
        }
        Err(_elapsed) => {
            return build_server_provider(
                &presentation,
                settings.enabled,
                &checked_at,
                &fallback_models,
                &[],
                &[],
                &json!({
                    "installed": true,
                    "version": version,
                    "status": "ready",
                    "auth": {"status": "unknown"},
                    "message": format!("{} is available, but model and command discovery needs interactive input. The live session will handle it.", flavor.display_name),
                }),
            );
        }
    };

    let models = pi_models_from_settings(&settings.custom_models, &discovery.models, flavor);
    let agent_dir_display = format!("~/{}", flavor.default_agent_dir_segments.join("/"));
    let message: Option<String> = if !discovery.authenticated {
        Some(format!(
            "{} has no usable models. Run `{}` in a terminal and use /login, or configure an API key in {}.",
            flavor.display_name, flavor.binary_name, agent_dir_display
        ))
    } else {
        match &discovery.unavailable_active_model {
            None => None,
            Some(unavailable) => Some(
                describe_unavailable_pi_model(
                    &input.spawn_and_collect,
                    settings,
                    &probe_environment,
                    &resolved_launch_args,
                    unavailable,
                )
                .await,
            ),
        }
    };
    let mut probe = json!({
        "installed": true,
        "version": version,
        "status": if discovery.authenticated { "ready" } else { "warning" },
        "auth": {
            "status": if discovery.authenticated { "authenticated" } else { "unauthenticated" },
            "type": flavor.driver_kind,
        },
    });
    if let Some(message) = &message
        && let Value::Object(map) = &mut probe
    {
        map.insert("message".to_string(), json!(message));
    }
    let mut snapshot = build_server_provider(
        &presentation,
        settings.enabled,
        &checked_at,
        &models,
        &discovery.slash_commands,
        &discovery.skills,
        &probe,
    );
    if discovery.text_generation_unavailable
        && let Value::Object(map) = &mut snapshot
    {
        map.insert("supportsTextGeneration".to_string(), Value::Bool(false));
    }
    snapshot
}

/// Version-advisory enrichment result slice (`enrichProviderSnapshotWithVersionAdvisory`):
/// returns the enriched snapshot or `None` on failure (logged upstream).
pub type EnrichWithAdvisoryFn = Arc<
    dyn Fn(
            Value,
            Value,
            Option<bool>,
        ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

/// `enrichPiSnapshot` (lines 744-766).
pub async fn enrich_pi_snapshot(
    enrich_with_advisory: &EnrichWithAdvisoryFn,
    snapshot: Value,
    maintenance_capabilities: Value,
    enable_provider_update_checks: Option<bool>,
    publish_snapshot: &(dyn Fn(Value) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync),
) {
    match enrich_with_advisory(
        snapshot,
        maintenance_capabilities,
        enable_provider_update_checks,
    )
    .await
    {
        Ok(enriched) => publish_snapshot(enriched).await,
        Err(_cause) => {
            // Advisory enrichment failure is logged upstream and swallowed.
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_pi::server_flavor::PI_FLAVOR;
    use crate::server_gateway::unmanaged_pi_gateway_source;
    use serde_json::json;

    fn settings(enabled: bool) -> PiSettings {
        PiSettings {
            enabled,
            ..PiSettings::default()
        }
    }

    // TS: piPresentation (status.ts lines 54-61).
    #[test]
    fn presentation_shape() {
        let presentation = pi_presentation(&PI_FLAVOR);
        assert_eq!(presentation["displayName"], json!("Pi"));
        assert_eq!(presentation["showInteractionModeToggle"], json!(false));
        assert_eq!(
            presentation["supportedRuntimeModes"],
            json!(["approval-required", "auto-accept-edits", "full-access"])
        );
        assert_eq!(presentation["reportsContextWindow"], json!(true));
    }

    // TS: providerProbeEnvironment adds MISE_OFFLINE=1.
    #[test]
    fn probe_environment_sets_mise_offline() {
        let env = HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
        let probed = provider_probe_environment(&env);
        assert_eq!(probed.get("MISE_OFFLINE").map(String::as_str), Some("1"));
        assert_eq!(probed.get("PATH").map(String::as_str), Some("/usr/bin"));
    }

    // TS: parseCliVersionResult ignores failed runs.
    #[test]
    fn parse_version_result_requires_success() {
        let failed = CommandResult {
            stdout: "3.2.1\n".to_string(),
            stderr: String::new(),
            code: 1,
        };
        assert_eq!(parse_cli_version_result(&failed), None);
        let ok = CommandResult {
            stdout: "pi v1.2.3\n".to_string(),
            stderr: String::new(),
            code: 0,
        };
        assert_eq!(parse_cli_version_result(&ok).as_deref(), Some("1.2.3"));
    }

    // TS: parseDiscoveredModels dedupes slugs and marks the active thinking level.
    // (driver.test.ts thinking-defaults case: only the active model gets "high".)
    #[test]
    fn parse_discovered_models_limits_thinking_default_to_active_model() {
        let data = json!({"models": [
            {"provider": "test", "id": "model", "reasoning": true},
            {"provider": "test", "id": "model", "reasoning": true},
            {"provider": "other", "id": "model", "reasoning": true},
            {"provider": "test", "id": "other", "reasoning": true},
        ]});
        let state = json!({"thinkingLevel": "high", "model": {"provider": "test", "id": "model"}});
        let models = parse_discovered_models(&data, &state).expect("models");
        assert_eq!(models.len(), 3, "duplicate slug deduped");
        let slugs: Vec<&str> = models
            .iter()
            .filter_map(|model| model.get("slug").and_then(Value::as_str))
            .collect();
        assert_eq!(slugs, ["test/model", "other/model", "test/other"]);
        // Only test/model carries the high default (encoded as isDefault on its descriptor).
        let has_default = |model: &Value| {
            model["capabilities"]["optionDescriptors"][0]["options"]
                .as_array()
                .map(|options| {
                    options.iter().any(|option| {
                        option.get("id").and_then(Value::as_str) == Some("high")
                            && option.get("isDefault") == Some(&Value::Bool(true))
                    })
                })
                .unwrap_or(false)
        };
        assert!(has_default(&models[0]), "active model defaults to high");
        assert!(
            !has_default(&models[1]),
            "inactive model has no high default"
        );
        assert!(
            !has_default(&models[2]),
            "inactive model has no high default"
        );
    }

    // TS: parseDiscoveredModels rejects malformed inventories.
    #[test]
    fn parse_discovered_models_rejects_malformed() {
        let missing = parse_discovered_models(&json!({}), &Value::Null);
        assert_eq!(
            missing.expect_err("inventory").detail.as_deref(),
            Some("Invalid model inventory")
        );
        let bad_identity = parse_discovered_models(
            &json!({"models": [{"provider": "", "id": "m"}]}),
            &Value::Null,
        );
        assert_eq!(
            bad_identity.expect_err("identity").detail.as_deref(),
            Some("Invalid model identity")
        );
    }

    // TS: buildInitialPiProviderSnapshot disabled/checking messages.
    #[test]
    fn initial_snapshot_messages() {
        let disabled = build_initial_pi_provider_snapshot(
            &settings(false),
            &PI_FLAVOR,
            "2026-01-01T00:00:00Z",
        );
        assert_eq!(disabled["status"], json!("disabled"));
        assert_eq!(disabled["installed"], json!(false));
        assert_eq!(
            disabled["message"],
            json!("Pi is disabled in Ortres settings.")
        );
        assert_eq!(disabled["models"][0]["slug"], json!("default"));

        let checking =
            build_initial_pi_provider_snapshot(&settings(true), &PI_FLAVOR, "2026-01-01T00:00:00Z");
        assert_eq!(checking["status"], json!("warning"));
        assert_eq!(checking["installed"], json!(true));
        assert_eq!(
            checking["message"],
            json!("Checking Pi CLI availability...")
        );
    }

    // TS: buildServerProvider disabled override + message omission shapes.
    #[test]
    fn build_server_provider_shapes() {
        let presentation = pi_presentation(&PI_FLAVOR);
        let disabled = build_server_provider(
            &presentation,
            false,
            "2026-01-01T00:00:00Z",
            &[],
            &[],
            &[],
            &json!({"installed": true, "version": "1.0.0", "status": "ready", "auth": {"status": "authenticated"}}),
        );
        assert_eq!(disabled["status"], json!("disabled"));
        assert!(disabled.get("message").is_none());
        assert_eq!(disabled["setup"]["canAuthenticate"], json!(false));
        assert_eq!(disabled["checkedAt"], json!("2026-01-01T00:00:00Z"));
    }

    fn fake_spawn(
        version_code: i64,
        version_stdout: &'static str,
        auth_reason: Option<&'static str>,
    ) -> SpawnAndCollectFn {
        Arc::new(move |_command, args, _env, _cwd| {
            let is_auth_check = args.first().map(String::as_str) == Some("auth");
            Box::pin(async move {
                if is_auth_check {
                    let body = match auth_reason {
                        Some(reason) => format!("{{\"reason\":\"{reason}\"}}"),
                        None => "{}".to_string(),
                    };
                    Ok(CommandResult {
                        stdout: body,
                        stderr: String::new(),
                        code: 0,
                    })
                } else {
                    Ok(CommandResult {
                        stdout: version_stdout.to_string(),
                        stderr: String::new(),
                        code: version_code,
                    })
                }
            })
        })
    }

    fn never_connection() -> MakeDiscoveryConnectionFn {
        Arc::new(|_s, _e, _a, _c, _t, _g, _f| Box::pin(async { Err(PiRpcError::new("spawn")) }))
    }

    fn check_input(
        spawn: SpawnAndCollectFn,
        make_connection: MakeDiscoveryConnectionFn,
    ) -> CheckPiProviderStatusInput {
        CheckPiProviderStatusInput {
            spawn_and_collect: spawn,
            make_connection,
            gateway_source: unmanaged_pi_gateway_source(),
            compatibility: Arc::new(|_driver, _version| None),
            now_iso: Arc::new(|| "2026-01-01T00:00:00Z".to_string()),
        }
    }

    // TS: checkPiProviderStatus disabled short-circuit.
    #[tokio::test]
    async fn check_status_disabled_short_circuits() {
        let input = check_input(fake_spawn(0, "pi 1.0.0\n", None), never_connection());
        let snapshot =
            check_pi_provider_status(&input, &settings(false), &HashMap::new(), None, &PI_FLAVOR)
                .await;
        assert_eq!(snapshot["status"], json!("disabled"));
        assert_eq!(snapshot["installed"], json!(false));
        assert_eq!(
            snapshot["message"],
            json!("Pi is disabled in Ortres settings.")
        );
    }

    // TS: version probe failure messages (missing vs failed vs bad version).
    #[tokio::test]
    async fn check_status_version_failures() {
        let missing_spawn: SpawnAndCollectFn = Arc::new(|_c, _a, _e, _cwd| {
            Box::pin(async {
                Err("Provider command pi was not found (exit code 127).".to_string())
            })
        });
        let snapshot = check_pi_provider_status(
            &check_input(missing_spawn, never_connection()),
            &settings(true),
            &HashMap::new(),
            None,
            &PI_FLAVOR,
        )
        .await;
        assert_eq!(snapshot["status"], json!("error"));
        assert_eq!(snapshot["installed"], json!(false));
        assert!(
            snapshot["message"]
                .as_str()
                .expect("message")
                .contains("is not installed or not on PATH")
        );

        let failed_run = check_pi_provider_status(
            &check_input(fake_spawn(1, "boom\n", None), never_connection()),
            &settings(true),
            &HashMap::new(),
            None,
            &PI_FLAVOR,
        )
        .await;
        assert_eq!(
            failed_run["message"],
            json!("Pi CLI is installed but failed to run.")
        );

        let unknown_version = check_pi_provider_status(
            &check_input(fake_spawn(0, "no version here\n", None), never_connection()),
            &settings(true),
            &HashMap::new(),
            None,
            &PI_FLAVOR,
        )
        .await;
        assert_eq!(
            unknown_version["message"],
            json!("Ortres could not determine the Pi version. Update Pi, then refresh its status.")
        );
    }

    // TS: launch-arg rejection surfaces verbatim before discovery.
    #[tokio::test]
    async fn check_status_launch_rejection() {
        let mut rejected = settings(true);
        rejected.launch_args = "--mode text".to_string();
        let snapshot = check_pi_provider_status(
            &check_input(fake_spawn(0, "pi 1.0.2\n", None), never_connection()),
            &rejected,
            &HashMap::new(),
            None,
            &PI_FLAVOR,
        )
        .await;
        assert_eq!(snapshot["status"], json!("error"));
        assert_eq!(
            snapshot["message"],
            json!("Pi launch argument '--mode' is controlled by Ortres and cannot be overridden.")
        );
    }
}
