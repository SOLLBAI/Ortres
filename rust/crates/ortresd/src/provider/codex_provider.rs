#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/provider/CodexProvider.ts`. Its model catalog functions are in
//! `ortres_provider::codex_models`. Models, skills and accounts stay the JSON of their contracts.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_paths::expand_home_path;
use ortres_provider::codex_app_server::client::{CodexAppServerClientOptions, layer_child_process};
use ortres_provider::codex_app_server::errors::{
    CodexAppServerError, CodexAppServerProtocolParseError,
};
use ortres_provider::codex_launch_args::{
    ORTRES_CODEX_LAUNCH_ARGS_ENV, codex_app_server_args, resolve_codex_launch_args,
};
use ortres_provider::codex_models::{
    CodexModelListResponse, ProviderModel, apply_preferred_codex_default_model, codex_plan_label,
    parse_codex_model_list_response,
};
use ortres_provider::node_child_process::{ChildCommand, spawn_child};
use ortres_provider::provider_core::custom_model_setting::deserialize_custom_models;
use ortres_provider::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProbeCommands, ProviderProbeResult, ServerProviderPresentation,
    build_server_provider, compact_slash_command, provider_models_from_settings, timeout_option,
};
use ortres_provider::provider_core::server_usage_limits::{
    MakeUnavailableUsageLimitsInput, make_unavailable_usage_limits,
};
use ortres_provider::server_status::{
    provider_probe_environment, resolve_provider_probe_timeout_ms,
};
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::OnceCell;

use super::codex_app_server_client_factory::{CodexAppServerSession, codex_app_server_environment};
use super::codex_usage_limits::{
    CodexRateLimitsInput, codex_rate_limits_failure_message, codex_rate_limits_to_limits,
};
use super::model_manifest::optional;
use super::provider_compatibility::package_version;
use crate::provider::provider_workspace_id::provider_workspace_id_digest;

const CODEX_APP_SERVER_PROBE_FORCE_KILL_AFTER: Duration = Duration::from_secs(2);
const CODEX_CATALOG_REFRESH_TIMEOUT_MS: i64 = 3_000;
const CODEX_CONFIG_PROBE_TIMEOUT_MS: i64 = 3_000;
const CODEX_CATALOG_REFRESH_POLL: Duration = Duration::from_millis(100);
const CODEX_CLIENT_NAME: &str = "Ortres";
/// Handshake plus account/models/skills requests can exceed the shared 10s probe budget.
const CODEX_AUTH_PROBE_TIMEOUT_MS: u64 = 20_000;
/// `DEFAULT_TIMEOUT_MS` of `snapshotProbe.ts`.
const DEFAULT_TIMEOUT_MS: u64 = 4_000;
const CODEX_DISCOVERY_MARGIN_MS: i64 = 250;
/// Codex runs git (ssh for ssh URLs) for plugin marketplaces at launch and exits without waiting
/// for it, so stopping a short probe mid-fetch strands ssh in an SSH-agent request.
const CODEX_STARTUP_WORK_GRACE_MS: u64 = 60_000;
const CODEX_STARTUP_WORK_POLL: Duration = Duration::from_millis(500);
/// Long enough for a burst of workspace switches; short because the helper holds the user's
/// binary open, and Windows refuses to overwrite or delete a running executable.
const CODEX_SKILLS_HELPER_IDLE_TTL: Duration = Duration::from_secs(30);

/// `codex-cli 0.159.0`, `codex-cli 0.160.0-alpha.1` or the npm CLI's bare `0.1.4161006`.
/// Keep a prerelease suffix so compatibility stays unknown for it, as it does for `initialize`.
static CODEX_CLI_VERSION_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\s|$)").ok());

fn codex_presentation(
    supported_runtime_modes: Option<Vec<&'static str>>,
) -> ServerProviderPresentation {
    ServerProviderPresentation {
        display_name: "Codex",
        show_interaction_mode_toggle: Some(true),
        reports_context_window: Some(true),
        supported_runtime_modes,
        ..ServerProviderPresentation::default()
    }
}

/// `codexSupportedRuntimeModes`: the runtime modes the managed sandbox requirements allow.
pub fn codex_supported_runtime_modes(response: Option<&Value>) -> Option<Vec<&'static str>> {
    let allowed = response?
        .get("requirements")?
        .get("allowedSandboxModes")?
        .as_array()?;
    let allows = |sandbox: &str| allowed.iter().any(|value| value.as_str() == Some(sandbox));
    let modes: Vec<&'static str> = [
        ("approval-required", "read-only"),
        ("auto-accept-edits", "workspace-write"),
        ("auto", "workspace-write"),
        ("full-access", "danger-full-access"),
    ]
    .into_iter()
    .filter(|(_, sandbox)| allows(sandbox))
    .map(|(mode, _)| mode)
    .collect();
    (!modes.is_empty()).then_some(modes)
}

fn default_binary_path() -> String {
    "codex".to_owned()
}

fn trimmed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(js_trim(&String::deserialize(deserializer)?).to_owned())
}

/// `makeBinaryPathSetting("codex")`: trimmed, and the default when blank.
fn deserialize_binary_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let path = trimmed(deserializer)?;
    Ok(if path.is_empty() {
        default_binary_path()
    } else {
        path
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CodexSetupMode {
    Managed,
    Existing,
}

/// `CodexSettings` of `packages/contracts/src/settings.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexSettings {
    #[serde(
        default,
        deserialize_with = "optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub setup_mode: Option<CodexSetupMode>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(
        default = "default_binary_path",
        deserialize_with = "deserialize_binary_path"
    )]
    pub binary_path: String,
    #[serde(default, deserialize_with = "trimmed")]
    pub home_path: String,
    #[serde(default, deserialize_with = "trimmed")]
    pub shadow_home_path: String,
    #[serde(default, deserialize_with = "trimmed")]
    pub launch_args: String,
    /// `CustomModelSetting` values.
    #[serde(default, deserialize_with = "deserialize_custom_models")]
    pub custom_models: Vec<Value>,
}

impl Default for CodexSettings {
    fn default() -> Self {
        Self {
            setup_mode: None,
            enabled: false,
            binary_path: default_binary_path(),
            home_path: String::new(),
            shadow_home_path: String::new(),
            launch_args: String::new(),
            custom_models: Vec::new(),
        }
    }
}

/// Starts an app-server process and connects a client to its pipes.
pub type OpenCodexAppServer =
    Arc<dyn Fn(ChildCommand) -> io::Result<CodexAppServerSession> + Send + Sync>;

/// The services that the functions of this file read.
#[derive(Clone)]
pub struct CodexProviderServices {
    pub open_app_server: OpenCodexAppServer,
    /// `spawnAndCollect` and `Effect.sleep`.
    pub commands: ProbeCommands,
    /// `HostProcess.HomeDirectory`.
    pub home: String,
    /// `DateTime.now` in epoch milliseconds.
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
}

/// `ChildProcessSpawner.spawn` with `CodexClient.layerChildProcess`.
pub fn open_codex_app_server() -> OpenCodexAppServer {
    Arc::new(|command| {
        let mut child = spawn_child(&command)?;
        let options = CodexAppServerClientOptions::new(Arc::new(|message, annotations| {
            tracing::error!(%annotations, "{message}");
        }));
        let client = layer_child_process(&mut child, options);
        Ok(CodexAppServerSession::with_process(client, child.scope))
    })
}

/// `CodexRateLimitsProbe`.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum CodexRateLimitsProbe {
    Read {
        snapshot: Value,
        rate_limits_by_limit_id: Value,
        reset_credits: Value,
        account_id: Option<String>,
    },
    Failure(String),
}

/// `CodexAppServerProviderSnapshot`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CodexAppServerProviderSnapshot {
    /// `V2GetAccountResponse`.
    pub account: Value,
    pub endpoint: Option<String>,
    pub native_usage: bool,
    pub rate_limits: Option<CodexRateLimitsProbe>,
    pub version: Option<String>,
    pub models: Option<Vec<ProviderModel>>,
    pub service_tier: Option<String>,
    /// `None` when `config/read` failed, so T3 cannot know Codex's default program.
    pub daybreak_enabled: Option<bool>,
    pub cyber_access_programs_unavailable: bool,
    /// `supportedRuntimeModes` from `configRequirements/read`.
    pub supported_runtime_modes: Option<Vec<&'static str>>,
    /// `ServerProviderSkill` values.
    pub skills: Vec<Value>,
}

/// An `optionalKey(NullOr(...))` field: the outer `None` is a value of another type.
fn optional_field<'a, T>(
    fields: &'a Map<String, Value>,
    name: &str,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Option<Option<T>> {
    match fields.get(name) {
        None | Some(Value::Null) => Some(None),
        Some(value) => read(value).map(Some),
    }
}

/// `codexRouteBaseUrl`. `Some(None)` is Codex's auth-dependent OpenAI default; `None` is a route
/// that cannot be read.
fn codex_route_base_url(config: &Value) -> Option<Option<&str>> {
    let routing = config.as_object()?;
    let model_provider = optional_field(routing, "model_provider", Value::as_str)?;
    let openai_base_url = optional_field(routing, "openai_base_url", Value::as_str)?;
    let mut provider_urls = HashMap::new();
    if let Some(providers) = routing.get("model_providers") {
        for (id, provider) in providers.as_object()? {
            let base_url = optional_field(provider.as_object()?, "base_url", Value::as_str)?;
            provider_urls.insert(id.as_str(), base_url);
        }
    }
    match model_provider.unwrap_or("openai") {
        "openai" => Some(openai_base_url.filter(|url| !url.is_empty())),
        provider_id => provider_urls.get(provider_id).copied(),
    }
}

/// `routesToNativeOpenai`.
fn routes_to_native_openai(config: &Value) -> bool {
    match codex_route_base_url(config) {
        None => false,
        Some(None) => true,
        Some(Some(base_url)) => reqwest::Url::parse(base_url).is_ok_and(|url| {
            url.scheme() == "https"
                && matches!(url.host_str(), Some("api.openai.com" | "chatgpt.com"))
        }),
    }
}

/// `codexCustomEndpoint`: the origin of the custom endpoint Codex sends model requests to, if it
/// uses one.
pub fn codex_custom_endpoint(config: &Value) -> Option<String> {
    let url = reqwest::Url::parse(codex_route_base_url(config)??).ok()?;
    (matches!(url.scheme(), "http" | "https") && !routes_to_native_openai(config))
        .then(|| url.origin().ascii_serialization())
}

/// `codexRoutesSpendNativeQuota`. A stored login does not mean this provider's traffic spends
/// that login's quota.
pub fn codex_routes_spend_native_quota(account: &Value, config: &Value) -> bool {
    account["requiresOpenaiAuth"] == true
        && account["account"]["type"] != "apiKey"
        && routes_to_native_openai(config)
}

#[derive(Default)]
struct CodexCyberAccessConfig {
    daybreak: Option<bool>,
    api_key_cyber_access_programs: Option<bool>,
}

/// `decodeCodexCyberAccessConfig`.
fn decode_codex_cyber_access_config(config: &Value) -> Option<CodexCyberAccessConfig> {
    let config = config.as_object()?;
    let daybreak = optional_field(config, "daybreak", Value::as_bool)?;
    let api_key_cyber_access_programs = match optional_field(config, "features", Value::as_object)?
    {
        Some(features) => {
            optional_field(features, "api_key_cyber_access_programs", Value::as_bool)?
        }
        None => None,
    };
    Some(CodexCyberAccessConfig {
        daybreak,
        api_key_cyber_access_programs,
    })
}

fn non_empty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.is_empty())
}

/// `codexAccountAuthLabel`.
fn codex_account_auth_label(
    account: &Value,
    usage_plan_type: Option<&str>,
) -> Option<&'static str> {
    match account["type"].as_str()? {
        "apiKey" => Some("OpenAI API Key"),
        "amazonBedrock" => Some("Amazon Bedrock"),
        // account/read takes the plan from the cached login token; the usage read asks the backend.
        "chatgpt" => codex_plan_label(usage_plan_type.filter(|plan| *plan != "unknown"))
            .or_else(|| codex_plan_label(account["planType"].as_str())),
        _ => None,
    }
}

/// `codexAccountEmail`.
fn codex_account_email(account: &Value) -> Option<&str> {
    (account["type"] == "chatgpt")
        .then(|| non_empty(&account["email"]))
        .flatten()
}

/// `mapCodexOptionDescriptors`.
fn map_codex_option_descriptors(
    mut models: Vec<Value>,
    update: impl Fn(Vec<Value>, bool) -> Vec<Value>,
) -> Vec<Value> {
    for model in &mut models {
        let is_custom = model["isCustom"] == true;
        if let Some(descriptors) = model.pointer_mut("/capabilities/optionDescriptors")
            && let Some(current) = descriptors.as_array_mut()
        {
            let updated = update(std::mem::take(current), is_custom);
            *descriptors = Value::from(updated);
        }
    }
    models
}

fn is_select(descriptor: &Value, id: &str) -> bool {
    descriptor["id"] == id && descriptor["type"] == "select"
}

/// Leaves only the option `default` marked as the default.
fn mark_default_option(descriptor: &mut Value, default: Option<&str>) {
    for option in descriptor["options"].as_array_mut().into_iter().flatten() {
        let is_default = default.is_some_and(|default| option["id"] == default);
        if let Some(option) = option.as_object_mut() {
            option.shift_remove("isDefault");
            if is_default {
                option.insert("isDefault".to_owned(), json!(true));
            }
        }
    }
}

/// `withConfiguredSelectDefault`.
fn with_configured_select_default(
    models: Vec<Value>,
    descriptor_id: &str,
    pick: impl Fn(&[&str]) -> Option<String>,
) -> Vec<Value> {
    map_codex_option_descriptors(models, |mut descriptors, _| {
        for descriptor in &mut descriptors {
            if !is_select(descriptor, descriptor_id) {
                continue;
            }
            let ids: Vec<&str> = descriptor["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| option["id"].as_str())
                .collect();
            if let Some(value) = pick(&ids) {
                descriptor["currentValue"] = json!(value);
                mark_default_option(descriptor, Some(&value));
            }
        }
        descriptors
    })
}

/// `applyConfiguredCodexServiceTier`.
fn apply_configured_codex_service_tier(
    models: Vec<Value>,
    service_tier: Option<&str>,
) -> Vec<Value> {
    let Some(service_tier) = service_tier.filter(|tier| !tier.is_empty()) else {
        return models;
    };
    with_configured_select_default(models, "serviceTier", |ids| {
        if matches!(service_tier, "fast" | "priority" | "ultrafast") {
            return ids.contains(&"default").then(|| "default".to_owned());
        }
        ids.iter()
            .find(|id| **id == service_tier || (service_tier == "fast" && **id == "priority"))
            .map(|id| (*id).to_owned())
    })
}

/// `applyConfiguredCodexCyberAccess`. Mirrors Codex: `daybreak = true` prefers a Daybreak program,
/// Blue before Red.
fn apply_configured_codex_cyber_access(
    models: Vec<Value>,
    snapshot: &CodexAppServerProviderSnapshot,
) -> Vec<Value> {
    // Without a descriptor no turn sends a program; without a default only an explicit choice goes.
    let offered = map_codex_option_descriptors(models, |mut descriptors, is_custom| {
        if is_custom || snapshot.cyber_access_programs_unavailable {
            descriptors.retain(|descriptor| !is_select(descriptor, "cyberAccessProgram"));
        } else if snapshot.daybreak_enabled.is_none() {
            for descriptor in &mut descriptors {
                if is_select(descriptor, "cyberAccessProgram") {
                    if let Some(fields) = descriptor.as_object_mut() {
                        fields.shift_remove("currentValue");
                    }
                    mark_default_option(descriptor, None);
                }
            }
        }
        descriptors
    });
    if snapshot.daybreak_enabled != Some(true) {
        return offered;
    }
    with_configured_select_default(offered, "cyberAccessProgram", |ids| {
        ["daybreakBlue", "daybreakRed"]
            .into_iter()
            .find(|program| ids.contains(program))
            .map(str::to_owned)
    })
}

/// `appendCustomCodexModels`. Codex has no static default capability set, so a bare custom slug
/// borrows the first built-in's descriptors; an entry with its own capabilities keeps them.
fn append_custom_codex_models(models: Vec<Value>, custom_models: &[Value]) -> Vec<Value> {
    let fallback_capabilities = models
        .iter()
        .map(|model| &model["capabilities"])
        .find(|capabilities| !capabilities.is_null())
        .cloned()
        .unwrap_or_default();
    provider_models_from_settings(models, custom_models, &fallback_capabilities)
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// `parseCodexSkillsListResponse`.
fn parse_codex_skills_list_response(response: &Value, cwd: &str) -> Vec<Value> {
    let entries = array(&response["data"]);
    let skills: Vec<&Value> = match entries.iter().find(|entry| entry["cwd"] == cwd) {
        Some(entry) => array(&entry["skills"]).iter().collect(),
        None => entries
            .iter()
            .flat_map(|entry| array(&entry["skills"]))
            .collect(),
    };
    skills
        .into_iter()
        .map(|skill| {
            let interface = &skill["interface"];
            let short_description = match &skill["shortDescription"] {
                Value::Null => &interface["shortDescription"],
                short_description => short_description,
            };
            let mut parsed = json!({
                "name": skill["name"],
                "path": skill["path"],
                "enabled": skill["enabled"],
            });
            for (name, value) in [
                ("description", &skill["description"]),
                ("scope", &skill["scope"]),
                ("displayName", &interface["displayName"]),
                ("shortDescription", short_description),
            ] {
                if let Some(text) = non_empty(value) {
                    parsed[name] = json!(text);
                }
            }
            parsed
        })
        .collect()
}

async fn request(
    session: &CodexAppServerSession,
    method: &str,
    payload: &Value,
) -> Result<Value, CodexAppServerError> {
    let answer = session.client.request(method, Some(payload)).await?;
    Ok(answer.unwrap_or_default())
}

/// `requestAllCodexModels`.
async fn request_all_codex_models(
    session: &CodexAppServerSession,
) -> Result<Vec<ProviderModel>, CodexAppServerError> {
    let mut models = Vec::new();
    let mut payload = json!({});
    loop {
        let response = request(session, "model/list", &payload).await?;
        let page = CodexModelListResponse::deserialize(&response)
            .map_err(|error| CodexAppServerProtocolParseError::from_json_error(&error))?;
        models.extend(parse_codex_model_list_response(&page));
        match non_empty(&response["nextCursor"]) {
            Some(cursor) => payload = json!({ "cursor": cursor }),
            None => return Ok(models),
        }
    }
}

/// `readCodexModelsCacheFetchedAt`.
async fn read_codex_models_cache_fetched_at(codex_home: &str) -> Option<i64> {
    let path = Path::new(codex_home).join("models_cache.json");
    let stamp: Value = serde_json::from_slice(&tokio::fs::read(path).await.ok()?).ok()?;
    date_parse(stamp["fetched_at"].as_str()?)
}

/// `withCodexDiscoveryDeadline`.
async fn with_codex_discovery_deadline<T>(
    services: &CodexProviderServices,
    run: impl Future<Output = T>,
    deadline_ms: i64,
    timeout_ms: Option<i64>,
) -> Option<T> {
    let remaining_ms = deadline_ms - (services.now_ms)();
    let remaining_ms = timeout_ms.map_or(remaining_ms, |timeout| timeout.min(remaining_ms));
    let remaining_ms = u64::try_from(remaining_ms)
        .ok()
        .filter(|remaining| *remaining > 0)?;
    timeout_option(&services.commands.sleep, remaining_ms, run).await
}

/// `requestCodexChatGptModels`. Every Codex client on the machine shares that file, and the
/// backend tailors the catalog to each client's originator: the plain CLI does not get Sol
/// Ultrafast. App-server refreshes the catalog online at startup, so wait until a write newer than
/// this process's spawn lands, then list again.
async fn request_codex_chat_gpt_models(
    services: &CodexProviderServices,
    session: &CodexAppServerSession,
    codex_home: &str,
    spawned_at_ms: i64,
    deadline_ms: i64,
) -> Result<Option<Vec<ProviderModel>>, CodexAppServerError> {
    let list = || {
        with_codex_discovery_deadline(
            services,
            request_all_codex_models(session),
            deadline_ms,
            None,
        )
    };
    let Some(models) = list().await.transpose()? else {
        return Ok(None);
    };
    let refresh = async {
        while read_codex_models_cache_fetched_at(codex_home)
            .await
            .is_none_or(|fetched_at| fetched_at < spawned_at_ms)
        {
            (services.commands.sleep)(CODEX_CATALOG_REFRESH_POLL).await;
        }
    };
    let refreshed = with_codex_discovery_deadline(
        services,
        refresh,
        deadline_ms,
        Some(CODEX_CATALOG_REFRESH_TIMEOUT_MS),
    )
    .await;
    if refreshed.is_none() {
        tracing::warn!(
            "Codex did not refresh its model catalog in time; using the cached catalog."
        );
        return Ok(Some(models));
    }
    Ok(Some(list().await.transpose()?.unwrap_or(models)))
}

/// `buildCodexInitializeParams`.
pub fn build_codex_initialize_params() -> Value {
    json!({
        "clientInfo": {
            "name": CODEX_CLIENT_NAME,
            "title": CODEX_CLIENT_NAME,
            "version": package_version(),
        },
        "capabilities": { "experimentalApi": true },
    })
}

/// `codexProcessEnvironment`.
fn codex_process_environment(
    services: &CodexProviderServices,
    home_path: &str,
    environment: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut environment = codex_app_server_environment(environment);
    // Expand CODEX_HOME explicitly: spawn passes a literal ~ that Codex rejects.
    if !home_path.is_empty() {
        environment.insert(
            "CODEX_HOME".to_owned(),
            expand_home_path(home_path, &services.home),
        );
    }
    environment
}

/// The input of `withCodexAppServerClient`; an empty text is an unset one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexAppServerLaunch {
    pub binary_path: String,
    pub home_path: String,
    pub launch_args: String,
    pub environment: HashMap<String, String>,
}

/// `withCodexAppServerClient`: the open session, and the answer to `initialize`.
pub async fn with_codex_app_server_client(
    services: &CodexProviderServices,
    launch: &CodexAppServerLaunch,
    cwd: &str,
) -> Result<(CodexAppServerSession, Value), CodexAppServerError> {
    let environment = codex_process_environment(services, &launch.home_path, &launch.environment);
    let resolved = resolve_spawn_command(
        &launch.binary_path,
        &codex_app_server_args(Some(&launch.launch_args)),
        &SpawnCommandOptions {
            env: Some(environment.clone()),
            extend_env: Some(true),
            bypass_npm_shim: None,
        },
    );
    let session = (services.open_app_server)(ChildCommand {
        command: resolved.command,
        args: resolved.args,
        shell: resolved.shell,
        cwd: Some(cwd.to_owned()),
        env: Some(environment.into_iter().collect()),
        extend_env: true,
        force_kill_after: Some(CODEX_APP_SERVER_PROBE_FORCE_KILL_AFTER),
    })
    .map_err(|error| CodexAppServerError::Spawn {
        command: Some(format!("{} app-server", launch.binary_path)),
        cause: error.to_string(),
    })?;
    let initialize = request(&session, "initialize", &build_codex_initialize_params()).await?;
    session.client.notify("initialized", None).await?;
    Ok((session, initialize))
}

/// `codexProcessGroupIsBusy`.
async fn codex_process_group_is_busy(
    services: &CodexProviderServices,
    environment: &HashMap<String, String>,
    pid: u32,
) -> bool {
    let listed = (services.commands.spawn_and_collect)(
        "pgrep".to_owned(),
        vec!["-g".to_owned(), pid.to_string()],
        environment.clone(),
        None,
    )
    .await;
    listed.is_ok_and(|listed| {
        listed
            .stdout
            .split('\n')
            .map(js_trim)
            .any(|line| !line.is_empty() && line.parse() != Ok(pid))
    })
}

/// The finalizer of `probeCodexAppServerProvider`: returning the snapshot must not wait for
/// Codex's own startup work, so this ends the process in the background.
struct ProbedAppServer {
    services: CodexProviderServices,
    environment: HashMap<String, String>,
    session: Option<CodexAppServerSession>,
}

impl Drop for ProbedAppServer {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if let (Some(pid), Ok(runtime)) = (session.pid(), tokio::runtime::Handle::try_current()) {
            let services = self.services.clone();
            let environment = std::mem::take(&mut self.environment);
            runtime.spawn(stop_codex_after_startup_work(
                services,
                environment,
                pid,
                session,
            ));
        }
    }
}

/// `stopCodexAfterStartupWork`.
async fn stop_codex_after_startup_work(
    services: CodexProviderServices,
    environment: HashMap<String, String>,
    pid: u32,
    session: CodexAppServerSession,
) {
    let idle = async {
        while codex_process_group_is_busy(&services, &environment, pid).await {
            (services.commands.sleep)(CODEX_STARTUP_WORK_POLL).await;
        }
    };
    timeout_option(&services.commands.sleep, CODEX_STARTUP_WORK_GRACE_MS, idle).await;
    session.close().await;
}

/// `readCodexRateLimits`. Usage is an enrichment: a failure or a slow answer degrades to "no usage
/// this probe" rather than costing the account and models.
async fn read_codex_rate_limits(
    services: &CodexProviderServices,
    session: &CodexAppServerSession,
    deadline_ms: i64,
) -> CodexRateLimitsProbe {
    let read = request(session, "account/rateLimits/read", &Value::Null);
    match with_codex_discovery_deadline(services, read, deadline_ms, None).await {
        Some(Ok(mut response)) => CodexRateLimitsProbe::Read {
            snapshot: response["rateLimits"].take(),
            rate_limits_by_limit_id: response["rateLimitsByLimitId"].take(),
            reset_credits: response["rateLimitResetCredits"].take(),
            account_id: response["accountId"].as_str().map(str::to_owned),
        },
        None => CodexRateLimitsProbe::Failure("Codex did not answer the usage request.".to_owned()),
        Some(Err(error)) => {
            tracing::debug!(%error, "Codex rate-limit read failed.");
            CodexRateLimitsProbe::Failure(codex_rate_limits_failure_message(&error))
        }
    }
}

/// The input of `checkCodexProviderStatus`'s `probe`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexProbeInput {
    pub probe_timeout_ms: u64,
    pub launch: CodexAppServerLaunch,
    pub cwd: String,
    pub skip_native_usage: bool,
}

/// The version of a `codex_cli_rs/0.167.0 (…)` user agent: `/\/([^\s]+)/`.
pub(crate) fn user_agent_version(user_agent: &str) -> Option<String> {
    user_agent.match_indices('/').find_map(|(index, _)| {
        let version = user_agent[index + 1..].split(is_js_space).next()?;
        (!version.is_empty()).then(|| version.to_owned())
    })
}

/// `probeCodexAppServerProvider`.
async fn probe_codex_app_server_provider(
    services: &CodexProviderServices,
    input: &CodexProbeInput,
) -> Result<CodexAppServerProviderSnapshot, CodexAppServerError> {
    let spawned_at_ms = (services.now_ms)();
    let (session, initialize) =
        with_codex_app_server_client(services, &input.launch, &input.cwd).await?;
    let probed = ProbedAppServer {
        services: services.clone(),
        environment: input.launch.environment.clone(),
        session: Some(session),
    };
    let Some(session) = &probed.session else {
        return Err(CodexAppServerError::InputStreamEnded);
    };

    let version = initialize["userAgent"]
        .as_str()
        .and_then(user_agent_version);
    let account = request(session, "account/read", &json!({})).await?;
    if account["account"].is_null() && account["requiresOpenaiAuth"] == true {
        return Ok(CodexAppServerProviderSnapshot {
            account,
            version,
            models: Some(Vec::new()),
            ..CodexAppServerProviderSnapshot::default()
        });
    }

    // Optional discovery must finish before the outer timeout can discard the account result.
    let probe_timeout_ms = i64::try_from(input.probe_timeout_ms).unwrap_or(i64::MAX);
    let deadline_ms = spawned_at_ms
        .saturating_add(probe_timeout_ms)
        .saturating_sub(CODEX_DISCOVERY_MARGIN_MS);
    let skills_payload = json!({ "cwds": [input.cwd] });
    let skills = async {
        let read = request(session, "skills/list", &skills_payload);
        with_codex_discovery_deadline(services, read, deadline_ms, None)
            .await
            .transpose()
    };
    let models = async {
        if account["account"]["type"] == "chatgpt" {
            let codex_home = initialize["codexHome"].as_str().unwrap_or_default();
            request_codex_chat_gpt_models(services, session, codex_home, spawned_at_ms, deadline_ms)
                .await
        } else {
            let list = request_all_codex_models(session);
            with_codex_discovery_deadline(services, list, deadline_ms, None)
                .await
                .transpose()
        }
    };
    let config_and_usage = async {
        // The shared catalog must exclude config from the server's launch project.
        let config_payload = json!({ "includeLayers": false });
        let read = request(session, "config/read", &config_payload);
        let config = match with_codex_discovery_deadline(
            services,
            read,
            deadline_ms,
            Some(CODEX_CONFIG_PROBE_TIMEOUT_MS),
        )
        .await
        {
            Some(Ok(mut response)) => Some(response["config"].take()),
            Some(Err(_)) => {
                tracing::debug!("Codex config read failed.");
                None
            }
            None => None,
        };
        // Only a confirmed native route may probe or publish the login's quota.
        let native_usage = !input.skip_native_usage
            && config
                .as_ref()
                .is_some_and(|config| codex_routes_spend_native_quota(&account, config));
        let rate_limits = if native_usage {
            Some(read_codex_rate_limits(services, session, deadline_ms).await)
        } else {
            None
        };
        Ok((config, native_usage, rate_limits))
    };
    let requirements = async {
        let read = session.client.request("configRequirements/read", None);
        match with_codex_discovery_deadline(
            services,
            read,
            deadline_ms,
            Some(CODEX_CONFIG_PROBE_TIMEOUT_MS),
        )
        .await
        {
            Some(Ok(response)) => Ok::<_, CodexAppServerError>(response),
            Some(Err(_)) => {
                tracing::debug!("Codex config requirements read failed.");
                Ok(None)
            }
            None => Ok(None),
        }
    };
    let (skills, models, (config, native_usage, rate_limits), requirements) =
        futures::try_join!(skills, models, config_and_usage, requirements)?;

    let cyber_access = config
        .as_ref()
        .map(|config| decode_codex_cyber_access_config(config).unwrap_or_default());
    let is_api_key = account["account"]["type"] == "apiKey";
    Ok(CodexAppServerProviderSnapshot {
        endpoint: config.as_ref().and_then(codex_custom_endpoint),
        native_usage,
        rate_limits,
        version,
        models,
        service_tier: config
            .as_ref()
            .and_then(|config| config["service_tier"].as_str())
            .map(str::to_owned),
        daybreak_enabled: cyber_access
            .as_ref()
            .map(|access| access.daybreak == Some(true)),
        supported_runtime_modes: codex_supported_runtime_modes(requirements.as_ref()),
        // An unread config cannot rule out an API key with the programs turned off.
        cyber_access_programs_unavailable: is_api_key
            && cyber_access
                .as_ref()
                .is_none_or(|access| access.api_key_cyber_access_programs == Some(false)),
        skills: skills
            .map(|skills| parse_codex_skills_list_response(&skills, &input.cwd))
            .unwrap_or_default(),
        account,
    })
}

/// `CODEX_CLI_VERSION_PATTERN.exec(stdout)?.[1]`.
fn codex_cli_version(stdout: &str) -> Option<String> {
    let captures = CODEX_CLI_VERSION_PATTERN.as_ref()?.captures(stdout)?;
    Some(captures.get(1)?.as_str().to_owned())
}

/// `probeCodexCliVersion`. Old CLIs can exit before initialize reports the version needed for
/// compatibility advice.
async fn probe_codex_cli_version(
    services: &CodexProviderServices,
    launch: &CodexAppServerLaunch,
    cwd: &str,
) -> Option<String> {
    let environment = codex_process_environment(services, &launch.home_path, &launch.environment);
    let result = services
        .commands
        .run(
            &launch.binary_path,
            &["--version"],
            &environment,
            Some(cwd),
            resolve_provider_probe_timeout_ms("codex", DEFAULT_TIMEOUT_MS, &launch.environment),
        )
        .await?;
    match result {
        Ok(result) if result.code == 0 => codex_cli_version(&result.stdout),
        Ok(_) => None,
        Err(cause) => {
            tracing::debug!(cause, "Codex --version fallback failed.");
            None
        }
    }
}

/// `probeCodexSkillsForCwd`.
pub async fn probe_codex_skills_for_cwd(
    services: &CodexProviderServices,
    launch: &CodexAppServerLaunch,
    cwd: &str,
) -> Result<Vec<Value>, CodexAppServerError> {
    let launch = CodexAppServerLaunch {
        environment: provider_probe_environment(&launch.environment),
        ..launch.clone()
    };
    let (session, _) = with_codex_app_server_client(services, &launch, cwd).await?;
    let skills = request(&session, "skills/list", &json!({ "cwds": [cwd] })).await;
    session.close().await;
    Ok(parse_codex_skills_list_response(&skills?, cwd))
}

struct SkillsHelper {
    launch: CodexAppServerLaunch,
    session: OnceCell<Result<CodexAppServerSession, CodexAppServerError>>,
}

struct SkillsHelperEntry {
    helper: Arc<SkillsHelper>,
    readers: usize,
    /// Counts the times the entry became idle, so an older timer cannot close a reused helper.
    idle_count: u64,
}

type SkillsHelpers = Mutex<Vec<SkillsHelperEntry>>;

fn lock(helpers: &SkillsHelpers) -> MutexGuard<'_, Vec<SkillsHelperEntry>> {
    helpers.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes entries out under the lock and drops them after it: a dropped session ends a process.
fn take_helpers(helpers: &SkillsHelpers, matches: impl Fn(&SkillsHelperEntry) -> bool) {
    let taken: Vec<_> = lock(helpers)
        .extract_if(.., |entry| matches(entry))
        .collect();
    drop(taken);
}

/// One reader's hold on a helper: `RcMap.get` with the `onError` of the read around it.
struct SkillsHelperLease {
    helpers: Arc<SkillsHelpers>,
    helper: Arc<SkillsHelper>,
    services: CodexProviderServices,
    succeeded: bool,
}

impl SkillsHelperLease {
    fn acquire(probe: &CodexSkillsProbe, launch: &CodexAppServerLaunch) -> Self {
        let mut entries = lock(&probe.helpers);
        let position = entries
            .iter()
            .position(|entry| entry.helper.launch == *launch)
            .unwrap_or_else(|| {
                entries.push(SkillsHelperEntry {
                    helper: Arc::new(SkillsHelper {
                        launch: launch.clone(),
                        session: OnceCell::new(),
                    }),
                    readers: 0,
                    idle_count: 0,
                });
                entries.len() - 1
            });
        let entry = &mut entries[position];
        entry.readers += 1;
        Self {
            helpers: Arc::clone(&probe.helpers),
            helper: Arc::clone(&entry.helper),
            services: probe.services.clone(),
            succeeded: false,
        }
    }

    async fn read(&mut self, cwd: &str) -> Result<Value, CodexAppServerError> {
        let session = self
            .helper
            .session
            .get_or_init(|| async {
                let own_cwd = current_dir();
                with_codex_app_server_client(&self.services, &self.helper.launch, &own_cwd)
                    .await
                    .map(|(session, _)| session)
            })
            .await
            .as_ref()
            .map_err(Clone::clone)?;
        let payload = json!({ "cwds": [cwd], "forceReload": true });
        let skills = request(session, "skills/list", &payload).await?;
        self.succeeded = true;
        Ok(skills)
    }
}

impl Drop for SkillsHelperLease {
    fn drop(&mut self) {
        let is_own = |entry: &SkillsHelperEntry, helper: &Arc<SkillsHelper>| {
            Arc::ptr_eq(&entry.helper, helper)
        };
        // A failed spawn stays failed, and a dead helper keeps failing; drop it so the retry
        // respawns.
        if !self.succeeded {
            take_helpers(&self.helpers, |entry| is_own(entry, &self.helper));
            return;
        }
        let idle_count = {
            let mut entries = lock(&self.helpers);
            let Some(entry) = entries.iter_mut().find(|entry| is_own(entry, &self.helper)) else {
                return;
            };
            entry.readers -= 1;
            if entry.readers > 0 {
                return;
            }
            entry.idle_count += 1;
            entry.idle_count
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let idle = (self.services.commands.sleep)(CODEX_SKILLS_HELPER_IDLE_TTL);
        let helpers = Arc::downgrade(&self.helpers);
        let helper = Arc::downgrade(&self.helper);
        runtime.spawn(async move {
            idle.await;
            if let (Some(helpers), Some(helper)) = (helpers.upgrade(), helper.upgrade()) {
                take_helpers(&helpers, |entry| {
                    is_own(entry, &helper) && entry.readers == 0 && entry.idle_count == idle_count
                });
            }
        });
    }
}

/// `makeCodexSkillsProbe`: reuses one app-server per launch identity; each read passes its cwd and
/// rescans from disk. Dropping it ends the helpers.
pub struct CodexSkillsProbe {
    services: CodexProviderServices,
    helpers: Arc<SkillsHelpers>,
}

pub fn make_codex_skills_probe(services: CodexProviderServices) -> CodexSkillsProbe {
    CodexSkillsProbe {
        services,
        helpers: Arc::default(),
    }
}

impl CodexSkillsProbe {
    /// `CodexSkillsProbe.probe`.
    pub async fn probe(
        &self,
        launch: &CodexAppServerLaunch,
        cwd: &str,
    ) -> Result<Vec<Value>, CodexAppServerError> {
        let launch = CodexAppServerLaunch {
            environment: provider_probe_environment(&launch.environment),
            ..launch.clone()
        };
        // Retire helpers for a previous binary, home, credentials, or launch options.
        take_helpers(&self.helpers, |entry| entry.helper.launch != launch);
        let read = || async { SkillsHelperLease::acquire(self, &launch).read(cwd).await };
        let skills = match read().await {
            Ok(skills) => skills,
            Err(_) => read().await?,
        };
        Ok(parse_codex_skills_list_response(&skills, cwd))
    }
}

/// `process.cwd()`.
pub(super) fn current_dir() -> String {
    std::env::current_dir()
        .map(|directory| directory.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The parts of a `buildServerProvider` call that differ between Codex snapshots.
struct CodexDraft<'a> {
    settings: &'a CodexSettings,
    checked_at: &'a str,
    models: Option<Vec<Value>>,
    skills: Vec<Value>,
    slash_commands: Vec<Value>,
    probe: ProviderProbeResult,
    supported_runtime_modes: Option<Vec<&'static str>>,
}

fn build_codex_provider(draft: CodexDraft<'_>) -> Map<String, Value> {
    let settings = draft.settings;
    let mut provider = build_server_provider(BuildServerProviderInput {
        driver: None,
        presentation: codex_presentation(draft.supported_runtime_modes),
        enabled: settings.enabled,
        checked_at: draft.checked_at,
        models: draft
            .models
            .unwrap_or_else(|| append_custom_codex_models(Vec::new(), &settings.custom_models)),
        slash_commands: draft.slash_commands,
        probe: draft.probe,
    });
    provider.insert("skills".to_owned(), Value::from(draft.skills));
    provider
}

fn build_unchecked_codex_provider(
    settings: &CodexSettings,
    checked_at: &str,
    installed: bool,
    version: Option<String>,
    status: &'static str,
    message: String,
) -> Map<String, Value> {
    build_codex_provider(CodexDraft {
        settings,
        checked_at,
        models: None,
        skills: Vec::new(),
        slash_commands: Vec::new(),
        supported_runtime_modes: None,
        probe: ProviderProbeResult {
            installed,
            version,
            status,
            auth: json!({ "status": "unknown" }),
            message: Some(message),
            usage_limits: None,
        },
    })
}

/// `makePendingCodexProvider`.
pub fn make_pending_codex_provider(
    settings: &CodexSettings,
    checked_at: &str,
) -> Map<String, Value> {
    let message = if settings.enabled {
        "Codex provider status has not been checked in this session yet."
    } else {
        "Codex is disabled in Ortres settings."
    };
    build_unchecked_codex_provider(
        settings,
        checked_at,
        false,
        None,
        "warning",
        message.to_owned(),
    )
}

struct AccountStatus {
    status: &'static str,
    auth: Value,
    message: Option<String>,
}

/// `accountProbeStatus`.
fn account_probe_status(
    snapshot: &CodexAppServerProviderSnapshot,
    codex_home: Option<&str>,
) -> AccountStatus {
    let account = &snapshot.account["account"];
    if account.is_null() && snapshot.account["requiresOpenaiAuth"] == true {
        let message = match codex_home {
            Some(codex_home) => format!(
                "Codex CLI is not authenticated. Run `codex login` with CODEX_HOME set to {} and try again.",
                json!(codex_home)
            ),
            None => "Codex CLI is not authenticated. Run `codex login` and try again.".to_owned(),
        };
        return AccountStatus {
            status: "error",
            auth: json!({ "status": "unauthenticated" }),
            message: Some(message),
        };
    }
    let (plan_type, account_id) = match &snapshot.rate_limits {
        Some(CodexRateLimitsProbe::Read {
            snapshot,
            account_id,
            ..
        }) => (snapshot["planType"].as_str(), account_id.as_deref()),
        _ => (None, None),
    };
    let status = if account.is_null() {
        "unknown"
    } else {
        "authenticated"
    };
    let mut auth = json!({ "status": status });
    for (name, value) in [
        ("type", non_empty(&account["type"]).map(str::to_owned)),
        (
            "label",
            codex_account_auth_label(account, plan_type).map(str::to_owned),
        ),
        ("email", codex_account_email(account).map(str::to_owned)),
        (
            "workspaceId",
            account_id
                .map(js_trim)
                .filter(|id| !id.is_empty())
                .map(provider_workspace_id_digest),
        ),
    ] {
        if let Some(value) = value {
            auth[name] = json!(value);
        }
    }
    AccountStatus {
        status: "ready",
        auth,
        message: None,
    }
}

/// `checkCodexProviderStatus`'s `probe`.
pub type CodexProbe = Arc<
    dyn Fn(
            CodexProbeInput,
        )
            -> BoxFuture<'static, Result<CodexAppServerProviderSnapshot, CodexAppServerError>>
        + Send
        + Sync,
>;

fn default_codex_probe(services: &CodexProviderServices) -> CodexProbe {
    let services = services.clone();
    Arc::new(move |input| {
        let services = services.clone();
        async move { probe_codex_app_server_provider(&services, &input).await }.boxed()
    })
}

fn failed_probe_message(settings: &CodexSettings, error: &CodexAppServerError) -> String {
    if !matches!(error, CodexAppServerError::Spawn { .. }) {
        return format!("Codex app-server provider probe failed: {error}.");
    }
    let hint = if settings.binary_path == "codex" {
        " Installing ChatGPT or Codex desktop may not add codex to PATH."
    } else {
        " Make sure the configured executable exists and can be run."
    };
    format!(
        "Could not start Codex CLI (`{}`). Check Settings → Providers → Codex → Binary path on the server.{hint}",
        settings.binary_path
    )
}

/// The usage limits of a finished probe. Sign-in guidance still applies when Codex itself says it
/// needs an OpenAI login.
fn probed_usage_limits(
    snapshot: &CodexAppServerProviderSnapshot,
    account_message: Option<&str>,
    checked_at: &str,
) -> Value {
    let unavailable = |reason: &str, message: Option<&str>| {
        json!(make_unavailable_usage_limits(
            MakeUnavailableUsageLimitsInput {
                checked_at: checked_at.to_owned(),
                reason: reason.to_owned(),
                message: message.map(str::to_owned),
            }
        ))
    };
    if !snapshot.native_usage && account_message.is_none() {
        return unavailable("unsupported", None);
    }
    match &snapshot.rate_limits {
        None => unavailable("probeFailed", account_message),
        Some(CodexRateLimitsProbe::Failure(failure)) => unavailable("probeFailed", Some(failure)),
        Some(CodexRateLimitsProbe::Read {
            snapshot,
            rate_limits_by_limit_id,
            reset_credits,
            ..
        }) => json!(codex_rate_limits_to_limits(&CodexRateLimitsInput {
            snapshot,
            rate_limits_by_limit_id,
            reset_credits,
            checked_at,
        })),
    }
}

/// `checkCodexProviderStatus`. Without a `probe` it asks the app-server; `managed_auth` is the
/// `ServerProviderAuth` of a login that Ortres manages.
pub async fn check_codex_provider_status(
    services: &CodexProviderServices,
    settings: &CodexSettings,
    probe: Option<&CodexProbe>,
    environment: &HashMap<String, String>,
    managed_auth: Option<Value>,
) -> Map<String, Value> {
    let environment = provider_probe_environment(environment);
    let checked_at = (services.now_iso)();
    if !settings.enabled {
        return make_pending_codex_provider(settings, &checked_at);
    }

    let probe_timeout_ms =
        resolve_provider_probe_timeout_ms("codex", CODEX_AUTH_PROBE_TIMEOUT_MS, &environment);
    let cwd = current_dir();
    let launch = CodexAppServerLaunch {
        binary_path: settings.binary_path.clone(),
        home_path: settings.home_path.clone(),
        launch_args: resolve_codex_launch_args(
            Some(&settings.launch_args),
            environment
                .get(ORTRES_CODEX_LAUNCH_ARGS_ENV)
                .map(String::as_str),
        ),
        environment,
    };
    let run = match probe {
        Some(probe) => Arc::clone(probe),
        None => default_codex_probe(services),
    }(CodexProbeInput {
        probe_timeout_ms,
        launch: launch.clone(),
        cwd: cwd.clone(),
        skip_native_usage: managed_auth.is_some(),
    });
    let snapshot = match timeout_option(&services.commands.sleep, probe_timeout_ms, run).await {
        Some(Ok(snapshot)) => snapshot,
        Some(Err(error)) => {
            let installed = !matches!(error, CodexAppServerError::Spawn { .. });
            let version = if installed {
                probe_codex_cli_version(services, &launch, &cwd).await
            } else {
                None
            };
            let message = failed_probe_message(settings, &error);
            return build_unchecked_codex_provider(
                settings,
                &checked_at,
                installed,
                version,
                "error",
                message,
            );
        }
        None => {
            let message = "Timed out while checking Codex app-server provider status.".to_owned();
            return build_unchecked_codex_provider(
                settings,
                &checked_at,
                true,
                None,
                "error",
                message,
            );
        }
    };

    let is_managed = managed_auth.is_some();
    let account = match managed_auth {
        Some(auth) => AccountStatus {
            status: "ready",
            auth,
            message: None,
        },
        None => {
            let codex_home = (!settings.home_path.is_empty())
                .then(|| expand_home_path(&settings.home_path, &services.home));
            account_probe_status(&snapshot, codex_home.as_deref())
        }
    };
    let usage_limits = (!is_managed)
        .then(|| probed_usage_limits(&snapshot, account.message.as_deref(), &checked_at));

    // The preferred default is one of the built-in models, so it can be chosen before the custom
    // ones are added.
    let built_in: Vec<Value> =
        apply_preferred_codex_default_model(snapshot.models.clone().unwrap_or_default())
            .iter()
            .map(|model| json!(model))
            .collect();
    let models = append_custom_codex_models(built_in, &settings.custom_models);
    let models = apply_configured_codex_service_tier(models, snapshot.service_tier.as_deref());
    let models = apply_configured_codex_cyber_access(models, &snapshot);

    let mut auth = account.auth;
    if let Some(endpoint) = &snapshot.endpoint {
        auth["endpoint"] = json!(endpoint);
    }
    let has_models = snapshot.models.is_some();
    build_codex_provider(CodexDraft {
        settings,
        checked_at: &checked_at,
        models: Some(models),
        slash_commands: vec![
            compact_slash_command(),
            json!({
                "name": "goal",
                "description": "Set a goal Codex keeps working toward until it is done",
                "input": { "hint": "Objective, or pause, resume, clear" },
            }),
            json!({
                "name": "feedback",
                "description": "Send this thread and Codex logs to OpenAI",
                "input": { "hint": "Describe the issue (optional)" },
            }),
        ],
        probe: ProviderProbeResult {
            installed: true,
            version: snapshot.version,
            status: if has_models {
                account.status
            } else {
                "warning"
            },
            auth,
            message: account.message.or_else(|| {
                (!has_models).then(|| "Codex did not return its model catalog in time.".to_owned())
            }),
            usage_limits,
        },
        skills: snapshot.skills,
        supported_runtime_modes: snapshot.supported_runtime_modes,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_provider_tests.rs"]
pub(super) mod tests;
