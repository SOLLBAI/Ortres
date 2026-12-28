#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `packages/provider-acp-registry/src/server/probe.ts` lines 327–748 (part 2): the probe
//! itself. `AcpSessionRuntime` and the catalog's `resolve` are passed in as traits; ACP values stay
//! decoded JSON.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::{
    AcpRegistryAuthSpawnContext, AcpRegistryAvailableCommands, AcpRegistryLiveConfiguration,
    AcpRegistryProbeAuthMethod, AcpRegistryProbeModel, AcpRegistrySkill, AcpRegistrySlashCommand,
    COMMAND_ADVERTISEMENT_GRACE, MAX_DESCRIPTION_LENGTH, MAX_ID_LENGTH, MODEL_ADVERTISEMENT_GRACE,
    MODEL_DISCOVERY_BATCH_SIZE, MODEL_DISCOVERY_BATCH_TIMEOUT, PROBE_SESSION_DELETE_TIMEOUT,
    PROBE_TIMEOUT_MS, acp_registry_advertises_model_catalog, bounded_opaque_value, bounded_text,
    encode_json, flatten_select_choices, normalize_acp_registry_auth_methods,
    normalize_acp_registry_commands, normalize_acp_registry_live_configuration,
    normalize_acp_registry_web_url, text,
};
use crate::acp_session_config::{
    AcpSessionModeState, find_model_config_option, parse_session_mode_state,
};
use crate::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use crate::provider_acp_registry::server_acp_registry_support::{
    AcpRegistryError, to_acp_registry_operation_error,
};
use crate::provider_opencode::server_version_probe::resolve_provider_probe_timeout_ms;
use crate::provider_options::ProviderOptionDescriptor;
use crate::settings::{AcpRegistrySettings, is_local_acp_source};

/// `EffectAcpErrors.AcpError`, with the fields failures are classified by. `tag` is the TypeScript
/// `_tag`, such as `AcpRequestError` or `AcpTransportError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AcpError {
    #[serde(rename = "_tag")]
    pub tag: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The JSON-RPC error the agent answered an `AcpRequestError` with.
    #[serde(skip)]
    pub reply: Option<Value>,
}

impl AcpError {
    /// The error as `Schema.Defect` encodes it, which is how a client gets it.
    pub(crate) fn cause(&self) -> Option<Value> {
        let mut cause = json!({ "name": self.tag, "message": self.message });
        if let Some(reply) = &self.reply {
            cause["cause"] = reply.clone();
        }
        Some(cause)
    }

    pub(super) fn is_request_error(&self, code: i64) -> bool {
        self.tag == "AcpRequestError" && self.code == Some(code)
    }
}

/// `AcpRegistryUrlAuthAction`; the coordinator adds `createdAt` and `expiresAt`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryUrlAuthAction {
    pub elicitation_id: String,
    pub url: String,
    pub message: String,
}

/// `AcpRegistryOperationError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag", rename_all = "camelCase")]
pub struct AcpRegistryOperationError {
    pub reason: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_methods: Option<Vec<AcpRegistryProbeAuthMethod>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_action: Option<AcpRegistryUrlAuthAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl AcpRegistryOperationError {
    pub(super) fn new(reason: &str, message: impl Into<String>, cause: Option<Value>) -> Self {
        Self {
            reason: reason.to_owned(),
            message: message.into(),
            auth_methods: None,
            auth_action: None,
            cause,
        }
    }
}

impl std::fmt::Display for AcpRegistryOperationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AcpRegistryOperationError {}

impl From<AcpRegistryError> for AcpRegistryOperationError {
    fn from(error: AcpRegistryError) -> Self {
        let cause = to_acp_registry_operation_error(&error)
            .get("cause")
            .cloned();
        Self::new(&error.reason, error.detail, cause)
    }
}

/// `EffectAcpErrors.AcpError | AcpRegistryOperationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpRegistryRuntimeFailure {
    Acp(AcpError),
    Operation(AcpRegistryOperationError),
}

impl From<AcpError> for AcpRegistryRuntimeFailure {
    fn from(error: AcpError) -> Self {
        Self::Acp(error)
    }
}

impl From<AcpRegistryOperationError> for AcpRegistryRuntimeFailure {
    fn from(error: AcpRegistryOperationError) -> Self {
        Self::Operation(error)
    }
}

/// `AcpSessionRuntimeStartResult`; the ACP responses stay decoded JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpSessionRuntimeStartResult {
    pub session_id: String,
    pub initialize_result: Value,
    pub session_setup_result: Value,
}

/// Answers a `session/elicitation` request with an `ElicitationResponse`.
pub type ElicitationHandler = Arc<dyn Fn(Value) -> BoxFuture<'static, Value> + Send + Sync>;
/// Takes a `SessionNotification`.
pub type SessionUpdateHandler = Arc<dyn Fn(Value) + Send + Sync>;
/// `AcpSessionRuntimeOptions["onInitialized"]`; takes the `InitializeResponse`.
pub type OnInitialized = Arc<dyn Fn(&Value) + Send + Sync>;

/// `EffectAcpSchema.SetProviderRequest`. No `Debug`: the headers hold secrets.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetProviderRequest {
    pub provider_id: String,
    pub api_type: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<Value>,
}

/// The options of `AcpSessionRuntime.setConfigOption`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SetConfigOptionOptions {
    pub resend_current_value: bool,
    pub allow_unlisted_value: bool,
}

/// Answers a `session/request_permission` request with a `RequestPermissionResponse`.
pub type RequestPermissionHandler = Arc<dyn Fn(Value) -> BoxFuture<'static, Value> + Send + Sync>;

/// The `AcpSessionRuntime` methods the registry uses.
pub trait AcpSessionRuntime: Send + Sync {
    fn handle_elicitation(&self, handler: ElicitationHandler);
    fn handle_session_update(&self, handler: SessionUpdateHandler);
    fn handle_request_permission(&self, handler: RequestPermissionHandler);
    fn initialize(&self) -> BoxFuture<'_, Result<Value, AcpError>>;
    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AcpError>>;
    fn get_mode_state(&self) -> BoxFuture<'_, Option<AcpSessionModeState>>;
    /// The `SessionConfigOption` array.
    fn get_config_options(&self) -> BoxFuture<'_, Value>;
    fn set_config_option<'a>(
        &'a self,
        config_id: &'a str,
        value: &'a str,
        options: SetConfigOptionOptions,
    ) -> BoxFuture<'a, Result<(), AcpError>>;
    fn set_session_model<'a>(&'a self, model_id: &'a str) -> BoxFuture<'a, Result<(), AcpError>>;
    /// Takes a `PromptRequest` without its session ID and answers the `PromptResponse`.
    fn prompt(&self, request: Value) -> BoxFuture<'_, Result<Value, AcpError>>;
    fn list_sessions<'a>(
        &'a self,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Value, AcpError>>;
    /// Only sent when the agent advertises `session/delete`.
    fn delete_session<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AcpError>>;
    fn list_providers(&self) -> BoxFuture<'_, Result<Value, AcpError>>;
    fn set_provider(&self, provider: SetProviderRequest) -> BoxFuture<'_, Result<(), AcpError>>;
    fn disable_provider<'a>(&'a self, provider_id: &'a str) -> BoxFuture<'a, Result<(), AcpError>>;
    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>>;
    /// Closes the scope the runtime was built in, which ends the agent process.
    fn close(&self) -> BoxFuture<'_, ()>;
}

/// The `AcpSessionRuntimeOptions` the registry sets. `authenticateOnAuthRequired` is always false.
#[derive(Clone)]
pub struct AcpSessionRuntimeOptions {
    pub spawn: AcpSpawnInput,
    pub cwd: String,
    pub client_capabilities: Value,
    pub client_name: &'static str,
    pub client_version: &'static str,
    pub authenticate_on_auth_required: bool,
    pub auth_method_id: Option<String>,
    pub on_initialized: Option<OnInitialized>,
}

/// `AcpSessionRuntime.layer`.
pub trait AcpSessionRuntimeFactory: Send + Sync {
    fn build(
        &self,
        options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn AcpSessionRuntime>, AcpError>>;
}

/// `AcpRegistryCatalog["resolve"]`. Resolution may install packages.
pub trait AcpRegistryCatalog: Send + Sync {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        cwd: &'a str,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>>;
}

/// The services a probe reads from its Effect context.
#[derive(Clone)]
pub struct AcpRegistryProbeServices {
    pub catalog: Arc<dyn AcpRegistryCatalog>,
    pub runtimes: Arc<dyn AcpSessionRuntimeFactory>,
    pub runtime_coordinator: Option<AcpRegistryRuntimeCoordinator>,
    /// Whether this server has a `PtyAdapter`.
    pub has_pty: bool,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `AcpRegistryProbeResult["sessionManagement"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistrySessionManagement {
    pub can_list: bool,
    pub can_load: bool,
    pub can_resume: bool,
    pub can_logout: bool,
    pub can_delete: bool,
    pub can_configure_providers: bool,
}

/// `AcpRegistryProbeResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryProbeResult {
    pub instance_id: String,
    pub ready: bool,
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    pub auth_methods: Vec<AcpRegistryProbeAuthMethod>,
    pub session_management: AcpRegistrySessionManagement,
    pub models: Vec<AcpRegistryProbeModel>,
    pub current_model_id: Option<String>,
    pub config_options: Vec<ProviderOptionDescriptor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_option_ids: Option<Vec<String>>,
}

/// Whether the JSON pointer names a value that is neither missing nor null.
pub(super) fn has_capability(initialize_result: &Value, pointer: &str) -> bool {
    initialize_result
        .pointer(pointer)
        .is_some_and(|value| !value.is_null())
}

pub(super) fn can_load_session(initialize_result: &Value) -> bool {
    initialize_result.pointer("/agentCapabilities/loadSession") == Some(&Value::Bool(true))
}

fn auth_methods_of(initialize_result: &Value) -> &[Value] {
    initialize_result
        .get("authMethods")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `acpRegistryProbeResult`.
pub fn acp_registry_probe_result(
    instance_id: &str,
    started: &AcpSessionRuntimeStartResult,
    icon: Option<&str>,
    spawn: Option<&AcpRegistryAuthSpawnContext>,
    live_configuration: Option<&AcpRegistryLiveConfiguration>,
) -> AcpRegistryProbeResult {
    let initialized = &started.initialize_result;
    let setup = &started.session_setup_result;
    let configuration = live_configuration.cloned().unwrap_or_else(|| {
        normalize_acp_registry_live_configuration(
            setup.get("configOptions").unwrap_or(&Value::Null),
            parse_session_mode_state(setup).as_ref(),
            setup.get("models"),
        )
    });
    AcpRegistryProbeResult {
        instance_id: instance_id.to_owned(),
        ready: true,
        icon: icon.map(str::to_owned),
        agent_version: initialized
            .pointer("/agentInfo/version")
            .and_then(Value::as_str)
            .map(|version| bounded_text(version, MAX_ID_LENGTH))
            .filter(|version| !version.is_empty()),
        auth_methods: normalize_acp_registry_auth_methods(auth_methods_of(initialized), spawn),
        session_management: AcpRegistrySessionManagement {
            can_list: has_capability(initialized, "/agentCapabilities/sessionCapabilities/list"),
            can_load: can_load_session(initialized),
            can_resume: has_capability(
                initialized,
                "/agentCapabilities/sessionCapabilities/resume",
            ),
            can_logout: has_capability(initialized, "/agentCapabilities/auth/logout"),
            can_delete: has_capability(
                initialized,
                "/agentCapabilities/sessionCapabilities/delete",
            ),
            can_configure_providers: has_capability(initialized, "/agentCapabilities/providers"),
        },
        models: configuration.models,
        current_model_id: configuration.current_model_id,
        config_options: configuration.config_options,
        model_option_ids: configuration.model_option_ids,
    }
}

/// `/\b(?:authenticat(?:e|ed|es|ing|ion)|credentials?|log(?:[\s-]+)?in)\b/iu`.
fn mentions_authentication(detail: &str) -> bool {
    let is_word = |character: char| character.is_ascii_alphanumeric() || character == '_';
    let detail = detail.to_ascii_lowercase();
    let mut after_log = false;
    let mut rest = detail.as_str();
    while let Some(start) = rest.find(is_word) {
        let (gap, tail) = rest.split_at(start);
        let end = tail.find(|c| !is_word(c)).unwrap_or(tail.len());
        let (word, tail) = tail.split_at(end);
        if matches!(
            word,
            "authenticate"
                | "authenticated"
                | "authenticates"
                | "authenticating"
                | "authentication"
                | "credential"
                | "credentials"
                | "login"
        ) || (after_log
            && word == "in"
            && gap
                .chars()
                .all(|c| c == '-' || c.is_whitespace() || c == '\u{feff}'))
        {
            return true;
        }
        after_log = word == "log";
        rest = tail;
    }
    false
}

/// `acpRegistryProbeFailure`.
pub fn acp_registry_probe_failure(
    error: &AcpError,
    auth_methods: Vec<AcpRegistryProbeAuthMethod>,
    auth_action: Option<AcpRegistryUrlAuthAction>,
) -> AcpRegistryOperationError {
    let detail = error
        .detail
        .as_deref()
        .filter(|detail| error.tag == "AcpTransportError" && !detail.is_empty())
        .unwrap_or(&error.message);
    let (reason, message) = if error.is_request_error(-32000) || mentions_authentication(detail) {
        (
            "authentication_failed",
            "The ACP agent could not complete authentication.",
        )
    } else {
        (
            "probe_failed",
            "The ACP agent could not create a test session.",
        )
    };
    AcpRegistryOperationError {
        auth_methods: (!auth_methods.is_empty()).then_some(auth_methods),
        auth_action,
        ..AcpRegistryOperationError::new(reason, message, error.cause())
    }
}

/// `AcpRegistryModelDiscovery`. Agents report model-specific options only for the session's current
/// model, so the probe opens each requested model once in its session to read them.
pub trait AcpRegistryModelDiscovery: Send + Sync {
    /// Publishes the probe result with what discovery has learned so far and answers the models
    /// still to open, in priority order; asked again after each batch until none are left.
    fn on_probed<'a>(
        &'a self,
        result: &'a AcpRegistryConfigurationProbeResult,
    ) -> BoxFuture<'a, Vec<String>>;
    fn on_discovered(&self, configuration: AcpRegistryLiveConfiguration) -> BoxFuture<'_, ()>;
}

/// `AcpRegistryConfigurationProbeInput`.
#[derive(Clone)]
pub struct AcpRegistryConfigurationProbeInput {
    pub instance_id: String,
    pub settings: AcpRegistrySettings,
    pub cwd: String,
    pub environment: HashMap<String, String>,
    pub model_discovery: Option<Arc<dyn AcpRegistryModelDiscovery>>,
}

/// `AcpRegistryManagementInput`.
pub type AcpRegistryManagementInput = AcpRegistryConfigurationProbeInput;

/// `AcpRegistryConfigurationProbeResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryConfigurationProbeResult {
    pub probe: AcpRegistryProbeResult,
    pub slash_commands: Vec<AcpRegistrySlashCommand>,
    pub skills: Vec<AcpRegistrySkill>,
}

/// `AcpRegistryConfigurationProbe`.
pub type AcpRegistryConfigurationProbe = Arc<
    dyn Fn(
            AcpRegistryConfigurationProbeInput,
        ) -> BoxFuture<
            'static,
            Result<AcpRegistryConfigurationProbeResult, AcpRegistryOperationError>,
        > + Send
        + Sync,
>;

/// `FileSystem.makeTempDirectoryScoped`: removed on drop.
struct ScopedTempDirectory(PathBuf);

impl ScopedTempDirectory {
    fn make(prefix: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}{}", uuid::Uuid::new_v4().simple()));
        #[cfg(unix)]
        {
            let mut builder = std::fs::DirBuilder::new();
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(&path)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for ScopedTempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct ScopeState {
    selected_model: Option<(String, String)>,
    session_id: Option<String>,
    runtime: Option<Arc<dyn AcpSessionRuntime>>,
    directories: Vec<ScopedTempDirectory>,
}

impl ScopeState {
    async fn restore_model(&mut self) {
        if let Some((config_id, model_id)) = self.selected_model.take()
            && let Some(runtime) = &self.runtime
        {
            let _ = tokio::time::timeout(
                PROBE_SESSION_DELETE_TIMEOUT,
                runtime.set_config_option(
                    &config_id,
                    &model_id,
                    SetConfigOptionOptions {
                        resend_current_value: true,
                        ..SetConfigOptionOptions::default()
                    },
                ),
            )
            .await;
        }
    }

    async fn close(mut self) {
        self.restore_model().await;
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        if let Some(session_id) = self.session_id.take() {
            let _ = tokio::time::timeout(
                PROBE_SESSION_DELETE_TIMEOUT,
                runtime.delete_session(&session_id),
            )
            .await;
        }
        runtime.close().await;
    }
}

/// The `Scope` a runtime lives in. Dropping it unclosed, as cancelling the caller does, runs the
/// same finalizers in the background.
#[derive(Default)]
pub struct AcpRuntimeScope(ScopeState);

impl AcpRuntimeScope {
    pub(super) fn own_runtime(&mut self, runtime: &Arc<dyn AcpSessionRuntime>) {
        self.0.runtime = Some(Arc::clone(runtime));
    }

    /// `AcpSessionRuntime.deleteSession` as a finalizer.
    pub(crate) fn own_session(&mut self, session_id: &str) {
        self.0.session_id = Some(session_id.to_owned());
    }

    /// `FileSystem.makeTempDirectoryScoped`.
    pub(crate) fn make_temp_directory(&mut self, prefix: &str) -> std::io::Result<String> {
        let directory = ScopedTempDirectory::make(prefix)?;
        let path = path_text(&directory.0);
        self.0.directories.push(directory);
        Ok(path)
    }

    pub async fn close(mut self) {
        std::mem::take(&mut self.0).close().await;
    }
}

impl Drop for AcpRuntimeScope {
    fn drop(&mut self) {
        let state = std::mem::take(&mut self.0);
        if state.runtime.is_some()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(state.close());
        }
    }
}

/// `discoverAcpRegistryModelOptions`.
async fn discover_acp_registry_model_options(
    runtime: &dyn AcpSessionRuntime,
    original_model_id: Option<&str>,
    result: &AcpRegistryConfigurationProbeResult,
    discovery: &dyn AcpRegistryModelDiscovery,
    scope: &mut AcpRuntimeScope,
) {
    let config_options = runtime.get_config_options().await;
    let Some(model_option) = find_model_config_option(Some(&config_options)) else {
        return;
    };
    let (Some(original_model_id), Some(config_id)) = (original_model_id, text(model_option, "id"))
    else {
        return;
    };
    let offered: HashSet<&str> = flatten_select_choices(model_option)
        .into_iter()
        .filter_map(|choice| text(choice, "value"))
        .collect();
    let mut attempted = HashSet::from([original_model_id.to_owned()]);
    // Each answer is a bounded batch; asking again after it publishes progress and continues, and
    // every model is tried at most once per probe.
    loop {
        let mut model_ids = discovery.on_probed(result).await;
        model_ids.retain(|model_id| {
            !attempted.contains(model_id) && offered.contains(model_id.as_str())
        });
        model_ids.truncate(MODEL_DISCOVERY_BATCH_SIZE);
        if model_ids.is_empty() {
            break;
        }
        attempted.extend(model_ids.iter().cloned());
        // Some agents save the selected model as the user's default. A switch that timed out may
        // still have landed while the runtime reports the original, so always resend.
        scope.0.selected_model = Some((config_id.to_owned(), original_model_id.to_owned()));
        let finished = tokio::time::timeout(MODEL_DISCOVERY_BATCH_TIMEOUT, async {
            for model_id in &model_ids {
                // A model the agent refuses keeps no options; the rest still count.
                if runtime
                    .set_config_option(config_id, model_id, SetConfigOptionOptions::default())
                    .await
                    .is_err()
                {
                    continue;
                }
                let config_options = runtime.get_config_options().await;
                let mode_state = runtime.get_mode_state().await;
                let configuration = normalize_acp_registry_live_configuration(
                    &config_options,
                    mode_state.as_ref(),
                    None,
                );
                if configuration.current_model_id.as_ref() == Some(model_id) {
                    discovery.on_discovered(configuration).await;
                }
            }
        })
        .await;
        // An agent too slow for one batch is left for a later probe.
        if finished.is_err() {
            break;
        }
    }
    scope.0.restore_model().await;
}

fn file_name_of(command: &str) -> String {
    command
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// `isKiloAcpAgent` from `settings.ts`, which the port in `settings` leaves out.
pub(crate) fn is_kilo_acp_agent(settings: &AcpRegistrySettings) -> bool {
    if is_local_acp_source(&settings.source) {
        matches!(
            file_name_of(&settings.command_path).as_str(),
            "kilo" | "kilo.exe" | "kilo.cmd" | "kilocode" | "kilocode.exe" | "kilocode.cmd"
        )
    } else {
        settings.agent_id == "kilo" || settings.agent_id == "kilo-code"
    }
}

/// `KILO_COMPACT_COMMAND` from `kiloCompaction.ts`: Kilo's ACP server runs `/compact` but leaves it
/// out of the commands it advertises.
pub(crate) fn kilo_compact_command() -> Value {
    json!({
        "name": "compact",
        "description": "Summarize the conversation to free up context",
    })
}

/// `isolateDeepSeekProbeHistory`. The directory must outlive the agent process.
fn isolate_deep_seek_probe_history(
    command_path: &str,
    spawn: &AcpSpawnInput,
) -> std::io::Result<(AcpSpawnInput, Option<ScopedTempDirectory>)> {
    let executable = file_name_of(if command_path.is_empty() {
        &spawn.command
    } else {
        command_path
    });
    let launcher_length = spawn
        .args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(spawn.args.len());
    let (launcher_args, agent_args) = spawn.args.split_at(launcher_length);
    let uses_acp_profile = launcher_args.first().is_some_and(|arg| arg == "acp")
        || launcher_args.iter().any(|arg| arg == "--profile=acp")
        || launcher_args
            .windows(2)
            .any(|pair| pair[0] == "--profile" && pair[1] == "acp");
    if !matches!(executable.as_str(), "dsh" | "dsh.cmd" | "dsh.exe") || !uses_acp_profile {
        return Ok((spawn.clone(), None));
    }

    // DeepSeek persists session/new before any prompt and does not advertise session/delete.
    let directory = ScopedTempDirectory::make("t3-dsh-acp-probe-")?;
    let patch_path = directory.0.join("probe.json");
    let patch = encode_json(&json!([
        {
            "id": "session-persistence-jsonl",
            "config": { "root": path_text(&directory.0.join("sessions")) },
        },
        { "id": "session-projection-cache", "disabled": true },
    ]));
    std::fs::write(&patch_path, patch)?;
    let mut args = launcher_args.to_vec();
    args.extend(["--patch".to_owned(), path_text(&patch_path)]);
    args.extend_from_slice(agent_args);
    let spawn = AcpSpawnInput {
        args,
        ..spawn.clone()
    };
    Ok((spawn, Some(directory)))
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Accepts a URL elicitation only once the user agreed to it; every other request is declined.
pub(super) fn elicitation_handler(
    instance_id: &str,
    runtime_coordinator: Option<&AcpRegistryRuntimeCoordinator>,
    on_action: impl Fn(&AcpRegistryUrlAuthAction) + Send + Sync + 'static,
) -> ElicitationHandler {
    let instance_id = instance_id.to_owned();
    let runtime_coordinator = runtime_coordinator.cloned();
    Arc::new(move |request| {
        let action = url_auth_action(&request);
        if let Some(action) = &action {
            on_action(action);
        }
        let instance_id = instance_id.clone();
        let runtime_coordinator = runtime_coordinator.clone();
        Box::pin(async move {
            let accepted = match (action, runtime_coordinator) {
                (Some(action), Some(coordinator)) => {
                    coordinator
                        .request_url_authentication(&instance_id, json!(action))
                        .await
                }
                _ => false,
            };
            json!({ "action": if accepted { "accept" } else { "decline" } })
        })
    })
}

fn url_auth_action(request: &Value) -> Option<AcpRegistryUrlAuthAction> {
    if text(request, "mode") != Some("url") {
        return None;
    }
    Some(AcpRegistryUrlAuthAction {
        url: normalize_acp_registry_web_url(text(request, "url")?)?,
        elicitation_id: bounded_opaque_value(text(request, "elicitationId")?, MAX_ID_LENGTH)?
            .to_owned(),
        message: bounded_text(
            text(request, "message").unwrap_or_default(),
            MAX_DESCRIPTION_LENGTH,
        ),
    })
}

struct OpenedSession {
    resolved: ResolvedAcpRegistryAgent,
    started: AcpSessionRuntimeStartResult,
    commands: AcpRegistryAvailableCommands,
    live_configuration: AcpRegistryLiveConfiguration,
    runtime: Arc<dyn AcpSessionRuntime>,
}

async fn advertised(receiver: &mut watch::Receiver<bool>, grace: Duration) {
    let _ = tokio::time::timeout(grace, receiver.wait_for(|advertised| *advertised)).await;
}

async fn open_session(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryConfigurationProbeInput,
    scope: &mut AcpRuntimeScope,
) -> Result<OpenedSession, AcpRegistryRuntimeFailure> {
    // Probe sessions are temporary; keep them out of the user's real project directory.
    let probe_cwd = scope
        .make_temp_directory("t3-acp-probe-")
        .map_err(|cause| {
            AcpRegistryOperationError::new(
                "probe_failed",
                "Could not prepare a temporary directory for the ACP probe.",
                Some(json!(cause.to_string())),
            )
        })?;
    // Resolution may install packages; the probe deadline bounds it.
    let resolved = services
        .catalog
        .resolve(&input.settings, &input.cwd, &input.environment)
        .await
        .map_err(AcpRegistryOperationError::from)?;
    let (spawn, history_directory) =
        isolate_deep_seek_probe_history(&input.settings.command_path, &resolved.spawn).map_err(
            |cause| {
                AcpRegistryOperationError::new(
                    "probe_failed",
                    "Could not prepare temporary history for the DeepSeek Harness probe.",
                    Some(json!(cause.to_string())),
                )
            },
        )?;
    scope.0.directories.extend(history_directory);

    let auth_methods = Arc::new(Mutex::new(Vec::new()));
    let auth_action = Arc::new(Mutex::new(None));
    let auth_spawn = auth_spawn_context(&resolved);
    let runtime = services
        .runtimes
        .build(AcpSessionRuntimeOptions {
            spawn,
            cwd: probe_cwd,
            client_capabilities: client_capabilities(services.has_pty),
            client_name: "t3-code-provider-test",
            client_version: "0.0.0",
            authenticate_on_auth_required: false,
            auth_method_id: auth_method_id(&input.settings),
            on_initialized: Some({
                let auth_methods = Arc::clone(&auth_methods);
                Arc::new(move |initialize_result| {
                    *lock(&auth_methods) = normalize_acp_registry_auth_methods(
                        auth_methods_of(initialize_result),
                        Some(&auth_spawn),
                    );
                })
            }),
        })
        .await?;
    scope.own_runtime(&runtime);

    let commands = Arc::new(Mutex::new(AcpRegistryAvailableCommands::default()));
    let config_options = Arc::new(Mutex::new(None::<Value>));
    let (commands_advertised, mut on_commands) = watch::channel(false);
    let (models_advertised, mut on_models) = watch::channel(false);
    runtime.handle_elicitation(elicitation_handler(
        &input.instance_id,
        services.runtime_coordinator.as_ref(),
        {
            let auth_action = Arc::clone(&auth_action);
            move |action| *lock(&auth_action) = Some(action.clone())
        },
    ));
    runtime.handle_session_update({
        let commands = Arc::clone(&commands);
        let config_options = Arc::clone(&config_options);
        let is_kilo = is_kilo_acp_agent(&input.settings);
        Arc::new(move |notification| {
            let Some(update) = notification.get("update") else {
                return;
            };
            match text(update, "sessionUpdate") {
                Some("available_commands_update") => {
                    let mut available = update
                        .get("availableCommands")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if is_kilo {
                        available.push(kilo_compact_command());
                    }
                    *lock(&commands) = normalize_acp_registry_commands(&available);
                    commands_advertised.send_replace(true);
                }
                Some("config_option_update") => {
                    let options = update.get("configOptions").cloned().unwrap_or(json!([]));
                    let has_models = acp_registry_advertises_model_catalog(Some(&options), None);
                    *lock(&config_options) = Some(options);
                    if has_models {
                        models_advertised.send_replace(true);
                    }
                }
                _ => {}
            }
        })
    });

    let started = match runtime.start().await {
        Ok(started) => started,
        Err(error) => {
            let auth_methods = lock(&auth_methods).clone();
            let auth_action = lock(&auth_action).clone();
            return Err(acp_registry_probe_failure(&error, auth_methods, auth_action).into());
        }
    };
    // Agents that persist sessions (OpenCode) would otherwise keep one empty session per probe.
    scope.own_session(&started.session_id);

    let setup = &started.session_setup_result;
    let model_state = setup.get("models");
    let has_initial_models =
        acp_registry_advertises_model_catalog(setup.get("configOptions"), model_state);
    tokio::join!(
        async {
            if !has_initial_models {
                advertised(&mut on_models, MODEL_ADVERTISEMENT_GRACE).await;
            }
        },
        advertised(&mut on_commands, COMMAND_ADVERTISEMENT_GRACE),
    );

    // config_option_update replaces the full option set, so an empty notice is authoritative.
    let updated_options = lock(&config_options).clone();
    let options = match updated_options {
        Some(options) => options,
        None => runtime.get_config_options().await,
    };
    let mode_state = runtime
        .get_mode_state()
        .await
        .or_else(|| parse_session_mode_state(setup));
    let live_configuration =
        normalize_acp_registry_live_configuration(&options, mode_state.as_ref(), model_state);
    let commands = lock(&commands).clone();
    Ok(OpenedSession {
        resolved,
        started,
        commands,
        live_configuration,
        runtime,
    })
}

fn auth_spawn_context(resolved: &ResolvedAcpRegistryAgent) -> AcpRegistryAuthSpawnContext {
    AcpRegistryAuthSpawnContext {
        command: resolved.spawn.command.clone(),
        args: resolved.spawn.args.clone(),
    }
}

pub(super) fn auth_method_id(settings: &AcpRegistrySettings) -> Option<String> {
    (!settings.auth_method_id.is_empty()).then(|| settings.auth_method_id.clone())
}

pub(super) fn client_capabilities(terminal_auth: bool) -> Value {
    json!({
        "auth": { "terminal": terminal_auth },
        "elicitation": { "url": {} },
        "fs": { "readTextFile": false, "writeTextFile": false },
        "terminal": false,
    })
}

/// Runs `effect` and answers `on_timeout()` when it takes longer than `duration`.
pub(super) async fn timeout_or_else<A, E>(
    duration: Duration,
    effect: impl Future<Output = Result<A, E>>,
    on_timeout: impl FnOnce() -> E,
) -> Result<A, E> {
    match tokio::time::timeout(duration, effect).await {
        Ok(result) => result,
        Err(_) => Err(on_timeout()),
    }
}

async fn probe_in_scope(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryConfigurationProbeInput,
    probe_timeout_ms: u64,
    scope: &mut AcpRuntimeScope,
) -> Result<AcpRegistryConfigurationProbeResult, AcpRegistryRuntimeFailure> {
    let session = timeout_or_else(
        Duration::from_millis(probe_timeout_ms),
        open_session(services, input, scope),
        || {
            AcpRegistryOperationError::new(
                "probe_failed",
                format!(
                    "The ACP agent did not resolve and create a test session within {} seconds. Package installation or agent startup may be slow; this check retries on the next provider refresh.",
                    probe_timeout_ms as f64 / 1_000.0
                ),
                None,
            )
            .into()
        },
    )
    .await?;
    let result = AcpRegistryConfigurationProbeResult {
        probe: acp_registry_probe_result(
            &input.instance_id,
            &session.started,
            session
                .resolved
                .agent
                .as_ref()
                .and_then(|agent| agent.icon.as_deref()),
            Some(&auth_spawn_context(&session.resolved)),
            Some(&session.live_configuration),
        ),
        slash_commands: session.commands.slash_commands,
        skills: session.commands.skills,
    };
    // Runs in the probe session before it is deleted, outside the setup deadline.
    if let Some(discovery) = &input.model_discovery {
        discover_acp_registry_model_options(
            session.runtime.as_ref(),
            session.live_configuration.current_model_id.as_deref(),
            &result,
            discovery.as_ref(),
            scope,
        )
        .await;
    }
    Ok(result)
}

async fn probe_within(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryConfigurationProbeInput,
    probe_timeout_ms: u64,
) -> Result<AcpRegistryConfigurationProbeResult, AcpRegistryOperationError> {
    let mut scope = AcpRuntimeScope::default();
    let result = probe_in_scope(services, input, probe_timeout_ms, &mut scope).await;
    scope.close().await;
    result.map_err(|failure| match failure {
        AcpRegistryRuntimeFailure::Operation(error) => error,
        AcpRegistryRuntimeFailure::Acp(error) => {
            acp_registry_probe_failure(&error, Vec::new(), None)
        }
    })
}

/// `probeAcpRegistryConfiguration`.
pub async fn probe_acp_registry_configuration(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryConfigurationProbeInput,
) -> Result<AcpRegistryConfigurationProbeResult, AcpRegistryOperationError> {
    let probe_timeout_ms =
        resolve_provider_probe_timeout_ms("acp_registry", PROBE_TIMEOUT_MS, &input.environment);
    probe_within(services, input, probe_timeout_ms).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod test_support {
    use super::*;

    pub fn acp_error(tag: &str, message: &str, code: Option<i64>) -> AcpError {
        AcpError {
            tag: tag.to_owned(),
            message: message.to_owned(),
            code,
            detail: None,
            reply: None,
        }
    }

    /// Records each call; answers come from the fields.
    #[derive(Default)]
    pub struct FakeRuntime {
        pub calls: Mutex<Vec<String>>,
        pub options: Mutex<Option<AcpSessionRuntimeOptions>>,
        pub elicitation: Mutex<Option<ElicitationHandler>>,
        pub session_update: Mutex<Option<SessionUpdateHandler>>,
        pub permission: Mutex<Option<RequestPermissionHandler>>,
        /// Sent while a prompt runs.
        pub prompt_updates: Vec<Value>,
        /// `None` never answers.
        pub started: Option<Result<AcpSessionRuntimeStartResult, AcpError>>,
        pub initialize_result: Value,
        /// Sent while the session starts.
        pub updates: Vec<Value>,
        pub elicit_on_start: Option<Value>,
        pub config_options: Mutex<Value>,
        pub refused_model: Option<String>,
        pub listed: Value,
        pub failure: Option<AcpError>,
        pub build_failure: Option<AcpError>,
        pub hang: bool,
    }

    impl FakeRuntime {
        pub fn log(&self, call: impl Into<String>) {
            lock(&self.calls).push(call.into());
        }

        pub fn calls(&self) -> Vec<String> {
            lock(&self.calls).clone()
        }

        async fn answer<T>(&self, value: T) -> Result<T, AcpError> {
            if self.hang {
                std::future::pending::<()>().await;
            }
            self.failure.clone().map_or(Ok(value), Err)
        }
    }

    impl AcpSessionRuntime for FakeRuntime {
        fn handle_elicitation(&self, handler: ElicitationHandler) {
            *lock(&self.elicitation) = Some(handler);
        }
        fn handle_session_update(&self, handler: SessionUpdateHandler) {
            *lock(&self.session_update) = Some(handler);
        }
        fn initialize(&self) -> BoxFuture<'_, Result<Value, AcpError>> {
            self.log("initialize");
            Box::pin(self.answer(self.initialize_result.clone()))
        }
        fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AcpError>> {
            Box::pin(async {
                self.log("start");
                let options = lock(&self.options).clone().unwrap();
                if let Some(on_initialized) = options.on_initialized {
                    on_initialized(&self.initialize_result);
                }
                let handler = lock(&self.session_update).clone().unwrap();
                for update in &self.updates {
                    handler(json!({ "sessionId": "s1", "update": update }));
                }
                if let Some(request) = self.elicit_on_start.clone() {
                    let handler = lock(&self.elicitation).clone().unwrap();
                    self.log(handler(request).await.to_string());
                }
                match self.started.clone() {
                    Some(started) => started,
                    None => std::future::pending().await,
                }
            })
        }
        fn get_mode_state(&self) -> BoxFuture<'_, Option<AcpSessionModeState>> {
            Box::pin(async { None })
        }
        fn get_config_options(&self) -> BoxFuture<'_, Value> {
            Box::pin(async { lock(&self.config_options).clone() })
        }
        fn set_config_option<'a>(
            &'a self,
            config_id: &'a str,
            value: &'a str,
            options: SetConfigOptionOptions,
        ) -> BoxFuture<'a, Result<(), AcpError>> {
            Box::pin(async move {
                let unlisted = if options.allow_unlisted_value {
                    " unlisted"
                } else {
                    ""
                };
                self.log(format!(
                    "set {config_id}={value} {}{unlisted}",
                    options.resend_current_value
                ));
                if self.refused_model.as_deref() == Some(value) {
                    return Err(acp_error("AcpRequestError", "refused", Some(-32602)));
                }
                lock(&self.config_options)[0]["currentValue"] = json!(value);
                Ok(())
            })
        }
        fn handle_request_permission(&self, handler: RequestPermissionHandler) {
            *lock(&self.permission) = Some(handler);
        }
        fn set_session_model<'a>(
            &'a self,
            model_id: &'a str,
        ) -> BoxFuture<'a, Result<(), AcpError>> {
            self.log(format!("session model {model_id}"));
            Box::pin(self.answer(()))
        }
        fn prompt(&self, request: Value) -> BoxFuture<'_, Result<Value, AcpError>> {
            self.log(format!("prompt {request}"));
            let handler = lock(&self.session_update).clone().unwrap();
            for update in &self.prompt_updates {
                handler(json!({ "sessionId": "s1", "update": update }));
            }
            Box::pin(self.answer(json!({ "stopReason": "end_turn" })))
        }
        fn list_sessions<'a>(
            &'a self,
            cursor: Option<&'a str>,
        ) -> BoxFuture<'a, Result<Value, AcpError>> {
            self.log(format!("list {cursor:?}"));
            Box::pin(self.answer(self.listed.clone()))
        }
        fn delete_session<'a>(
            &'a self,
            session_id: &'a str,
        ) -> BoxFuture<'a, Result<(), AcpError>> {
            self.log(format!("delete {session_id}"));
            Box::pin(self.answer(()))
        }
        fn list_providers(&self) -> BoxFuture<'_, Result<Value, AcpError>> {
            self.log("providers");
            Box::pin(self.answer(self.listed.clone()))
        }
        fn set_provider(
            &self,
            provider: SetProviderRequest,
        ) -> BoxFuture<'_, Result<(), AcpError>> {
            self.log(format!("set provider {}", json!(provider)));
            Box::pin(self.answer(()))
        }
        fn disable_provider<'a>(
            &'a self,
            provider_id: &'a str,
        ) -> BoxFuture<'a, Result<(), AcpError>> {
            self.log(format!("disable {provider_id}"));
            Box::pin(self.answer(()))
        }
        fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>> {
            self.log("logout");
            Box::pin(self.answer(()))
        }
        fn close(&self) -> BoxFuture<'_, ()> {
            Box::pin(async { self.log("close") })
        }
    }

    struct Factory(Arc<FakeRuntime>);

    impl AcpSessionRuntimeFactory for Factory {
        fn build(
            &self,
            options: AcpSessionRuntimeOptions,
        ) -> BoxFuture<'_, Result<Arc<dyn AcpSessionRuntime>, AcpError>> {
            Box::pin(async {
                assert!(!options.authenticate_on_auth_required);
                *lock(&self.0.options) = Some(options);
                match self.0.build_failure.clone() {
                    Some(error) => Err(error),
                    None => Ok(Arc::clone(&self.0) as Arc<dyn AcpSessionRuntime>),
                }
            })
        }
    }

    struct Catalog(Result<AcpSpawnInput, AcpRegistryError>);

    impl AcpRegistryCatalog for Catalog {
        fn resolve<'a>(
            &'a self,
            _settings: &'a AcpRegistrySettings,
            _cwd: &'a str,
            _environment: &'a HashMap<String, String>,
        ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
            Box::pin(async {
                Ok(ResolvedAcpRegistryAgent {
                    agent: None,
                    distribution: "local".to_owned(),
                    spawn: self.0.clone()?,
                })
            })
        }
    }

    pub fn spawn_input(command: &str, args: &[&str]) -> AcpSpawnInput {
        AcpSpawnInput {
            command: command.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            cwd: "/project".to_owned(),
            env: Some(HashMap::new()),
            extend_env: None,
            shell: None,
        }
    }

    pub fn services(
        runtime: &Arc<FakeRuntime>,
        spawn: Result<AcpSpawnInput, AcpRegistryError>,
    ) -> AcpRegistryProbeServices {
        AcpRegistryProbeServices {
            catalog: Arc::new(Catalog(spawn)),
            runtimes: Arc::new(Factory(Arc::clone(runtime))),
            runtime_coordinator: None,
            has_pty: true,
        }
    }

    pub fn probe_input() -> AcpRegistryConfigurationProbeInput {
        AcpRegistryConfigurationProbeInput {
            instance_id: "acp-1".to_owned(),
            settings: AcpRegistrySettings::default(),
            cwd: "/project".to_owned(),
            environment: HashMap::new(),
            model_discovery: None,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::test_support::{FakeRuntime, acp_error, probe_input, services, spawn_input};
    use super::*;

    fn model_options(models: &[&str], current: &str) -> Value {
        let options: Vec<Value> = models
            .iter()
            .map(|model| json!({ "value": model, "name": model }))
            .collect();
        json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": current,
            "options": options,
        }])
    }

    fn commands_update() -> Value {
        json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{ "name": "review", "description": "Review" }],
        })
    }

    fn started(config_options: &Value) -> AcpSessionRuntimeStartResult {
        AcpSessionRuntimeStartResult {
            session_id: "s1".to_owned(),
            initialize_result: json!({
                "agentInfo": { "name": "agent", "version": " 1.2.3 " },
                "authMethods": [{ "id": "login", "name": "Login", "type": "terminal" }],
                "agentCapabilities": {
                    "loadSession": true,
                    "sessionCapabilities": { "list": {}, "resume": null, "delete": {} },
                    "auth": { "logout": {} },
                },
            }),
            session_setup_result: json!({ "sessionId": "s1", "configOptions": config_options }),
        }
    }

    fn ready_runtime(models: &[&str]) -> FakeRuntime {
        let options = model_options(models, models[0]);
        FakeRuntime {
            started: Some(Ok(started(&options))),
            updates: vec![commands_update()],
            config_options: Mutex::new(options),
            ..FakeRuntime::default()
        }
    }

    #[tokio::test]
    async fn probes_a_session_in_a_temporary_directory_and_deletes_it() {
        let runtime = Arc::new(ready_runtime(&["a", "b"]));
        let mut input = probe_input();
        input.settings.auth_method_id = "login".to_owned();
        let services = services(&runtime, Ok(spawn_input("agent", &["--acp"])));
        let result = probe_acp_registry_configuration(&services, &input)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({
                "probe": {
                    "instanceId": "acp-1",
                    "ready": true,
                    "icon": null,
                    "agentVersion": "1.2.3",
                    "authMethods": [{
                        "id": "login",
                        "name": "Login",
                        "description": null,
                        "type": "terminal",
                        "command": "agent --acp",
                    }],
                    "sessionManagement": {
                        "canList": true,
                        "canLoad": true,
                        "canResume": false,
                        "canLogout": true,
                        "canDelete": true,
                        "canConfigureProviders": false,
                    },
                    "models": [
                        { "id": "a", "name": "a", "description": null },
                        { "id": "b", "name": "b", "description": null },
                    ],
                    "currentModelId": "a",
                    "configOptions": [],
                    "modelOptionIds": [],
                },
                "slashCommands": [{ "name": "review", "description": "Review" }],
                "skills": [],
            })
        );
        assert_eq!(runtime.calls(), ["start", "delete s1", "close"]);
        let options = lock(&runtime.options).clone().unwrap();
        assert_eq!(options.client_name, "t3-code-provider-test");
        assert_eq!(options.auth_method_id.as_deref(), Some("login"));
        assert_eq!(options.client_capabilities, client_capabilities(true));
        assert!(options.cwd.contains("t3-acp-probe-"));
        assert!(!Path::new(&options.cwd).exists());
    }

    #[tokio::test]
    async fn waits_for_models_and_adds_kilos_compact_command() {
        let runtime = Arc::new(FakeRuntime {
            started: Some(Ok(started(&json!([])))),
            updates: vec![
                commands_update(),
                json!({
                    "sessionUpdate": "config_option_update",
                    "configOptions": model_options(&["a", "b"], "b"),
                }),
            ],
            ..FakeRuntime::default()
        });
        let mut input = probe_input();
        input.settings.agent_id = "kilo".to_owned();
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        let result = probe_acp_registry_configuration(&services, &input)
            .await
            .unwrap();
        assert_eq!(result.probe.current_model_id.as_deref(), Some("b"));
        let names: Vec<_> = result
            .slash_commands
            .iter()
            .map(|command| &command.name)
            .collect();
        assert_eq!(names, ["review", "compact"]);
    }

    #[tokio::test]
    async fn reports_auth_methods_and_the_url_action_when_the_start_fails() {
        let runtime = Arc::new(FakeRuntime {
            started: Some(Err(acp_error("AcpRequestError", "nope", Some(-32000)))),
            initialize_result: json!({
                "authMethods": [{ "id": "web", "name": "Web" }],
            }),
            elicit_on_start: Some(json!({
                "mode": "url",
                "url": "https://example.com/login",
                "elicitationId": "e1",
                "message": " Sign in ",
            })),
            ..FakeRuntime::default()
        });
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        let error = probe_acp_registry_configuration(&services, &probe_input())
            .await
            .unwrap_err();
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "_tag": "AcpRegistryOperationError",
                "reason": "authentication_failed",
                "message": "The ACP agent could not complete authentication.",
                "authMethods": [
                    { "id": "web", "name": "Web", "description": null, "type": "agent" },
                ],
                "authAction": {
                    "elicitationId": "e1",
                    "url": "https://example.com/login",
                    "message": "Sign in",
                },
                "cause": { "name": "AcpRequestError", "message": "nope" },
            })
        );
        assert_eq!(
            runtime.calls(),
            ["start", r#"{"action":"decline"}"#, "close"]
        );
    }

    #[tokio::test]
    async fn maps_catalog_and_runtime_build_failures() {
        let runtime = Arc::new(FakeRuntime {
            build_failure: Some(acp_error("AcpSpawnError", "Failed to spawn", None)),
            ..FakeRuntime::default()
        });
        let unresolved = AcpRegistryError {
            reason: "agent_not_found".to_owned(),
            detail: "Missing".to_owned(),
        };
        let error =
            probe_acp_registry_configuration(&services(&runtime, Err(unresolved)), &probe_input())
                .await
                .unwrap_err();
        assert_eq!(
            (error.reason.as_str(), error.message.as_str()),
            ("agent_not_found", "Missing")
        );
        let error = probe_acp_registry_configuration(
            &services(&runtime, Ok(spawn_input("agent", &[]))),
            &probe_input(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.reason, "probe_failed");
        assert_eq!(
            error.message,
            "The ACP agent could not create a test session."
        );
    }

    #[tokio::test]
    async fn closes_the_runtime_when_the_session_does_not_open_in_time() {
        let runtime = Arc::new(FakeRuntime::default());
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        let error = probe_within(&services, &probe_input(), 50)
            .await
            .unwrap_err();
        assert_eq!(error.reason, "probe_failed");
        assert_eq!(
            error.message,
            "The ACP agent did not resolve and create a test session within 0.05 seconds. Package installation or agent startup may be slow; this check retries on the next provider refresh."
        );
        assert_eq!(runtime.calls().last().unwrap(), "close");
    }

    struct Discovery {
        batches: Mutex<Vec<Vec<&'static str>>>,
        discovered: Mutex<Vec<Option<String>>>,
    }

    impl AcpRegistryModelDiscovery for Discovery {
        fn on_probed<'a>(
            &'a self,
            _result: &'a AcpRegistryConfigurationProbeResult,
        ) -> BoxFuture<'a, Vec<String>> {
            Box::pin(async {
                let mut batches = lock(&self.batches);
                if batches.is_empty() {
                    return Vec::new();
                }
                batches.remove(0).into_iter().map(str::to_owned).collect()
            })
        }
        fn on_discovered(&self, configuration: AcpRegistryLiveConfiguration) -> BoxFuture<'_, ()> {
            Box::pin(async { lock(&self.discovered).push(configuration.current_model_id) })
        }
    }

    #[tokio::test]
    async fn opens_each_requested_model_once_and_restores_the_original() {
        let runtime = Arc::new(FakeRuntime {
            refused_model: Some("c".to_owned()),
            ..ready_runtime(&["a", "b", "c", "d"])
        });
        let discovery = Arc::new(Discovery {
            batches: Mutex::new(vec![
                vec!["a", "b", "c", "unknown"],
                vec!["b", "d"],
                vec!["d"],
            ]),
            discovered: Mutex::default(),
        });
        let mut input = probe_input();
        input.model_discovery = Some(discovery.clone());
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        probe_acp_registry_configuration(&services, &input)
            .await
            .unwrap();
        assert_eq!(
            runtime.calls(),
            [
                "start",
                "set model=b false",
                "set model=c false",
                "set model=d false",
                "set model=a true",
                "delete s1",
                "close",
            ]
        );
        assert_eq!(
            *lock(&discovery.discovered),
            [Some("b".to_owned()), Some("d".to_owned())]
        );
    }

    #[tokio::test]
    async fn does_not_resend_the_model_when_nothing_was_tried() {
        let runtime = Arc::new(ready_runtime(&["a", "b"]));
        let mut input = probe_input();
        input.model_discovery = Some(Arc::new(Discovery {
            batches: Mutex::default(),
            discovered: Mutex::default(),
        }));
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        probe_acp_registry_configuration(&services, &input)
            .await
            .unwrap();
        assert_eq!(runtime.calls(), ["start", "delete s1", "close"]);
    }

    #[test]
    fn classifies_failures_by_code_and_text() {
        let reason = |error: &AcpError| acp_registry_probe_failure(error, Vec::new(), None).reason;
        for message in [
            "Please log in",
            "LOG - IN first",
            "login required",
            "Not authenticated.",
            "missing credentials",
        ] {
            let error = acp_error("AcpSpawnError", message, None);
            assert_eq!(reason(&error), "authentication_failed", "{message}");
        }
        for message in [
            "log, in",
            "logging in",
            "unauthenticated",
            "log into",
            "blog in",
        ] {
            let error = acp_error("AcpSpawnError", message, None);
            assert_eq!(reason(&error), "probe_failed", "{message}");
        }
        let transport = AcpError {
            detail: Some("login".to_owned()),
            ..acp_error("AcpTransportError", "failed", None)
        };
        assert_eq!(reason(&transport), "authentication_failed");
        assert_eq!(
            reason(&acp_error("AcpRequestError", "failed", Some(-32603))),
            "probe_failed"
        );
    }

    #[test]
    fn isolates_deepseek_history_only_for_its_acp_profile() {
        let untouched = [
            ("agent", vec!["acp"]),
            ("dsh", vec!["--", "acp"]),
            ("dsh", vec!["--profile", "other"]),
        ];
        for (command, args) in untouched {
            let spawn = spawn_input(command, &args);
            let (isolated, directory) = isolate_deep_seek_probe_history("", &spawn).unwrap();
            assert_eq!(isolated, spawn);
            assert!(directory.is_none());
        }
        let spawn = spawn_input("node", &["--profile", "acp", "--", "extra"]);
        let (isolated, directory) =
            isolate_deep_seek_probe_history(r"C:\tools\DSH.cmd", &spawn).unwrap();
        let directory = directory.unwrap();
        let patch_path = directory.0.join("probe.json");
        assert_eq!(
            isolated.args,
            [
                "--profile",
                "acp",
                "--patch",
                &path_text(&patch_path),
                "--",
                "extra"
            ]
        );
        let patch: Value =
            serde_json::from_str(&std::fs::read_to_string(&patch_path).unwrap()).unwrap();
        assert_eq!(
            patch,
            json!([
                {
                    "id": "session-persistence-jsonl",
                    "config": { "root": path_text(&directory.0.join("sessions")) },
                },
                { "id": "session-projection-cache", "disabled": true },
            ])
        );
        drop(directory);
        assert!(!patch_path.exists());
    }

    #[tokio::test]
    async fn accepts_a_url_elicitation_once_the_user_agrees() {
        let coordinator =
            crate::provider_acp_registry::server_acp_registry_runtime_coordinator::make();
        let handler = elicitation_handler("acp-1", Some(&coordinator), |_| {});
        let request = json!({
            "mode": "url",
            "url": "https://example.com",
            "elicitationId": "e1",
            "message": "Sign in",
        });
        let answer = tokio::spawn(handler(request.clone()));
        while coordinator.get_url_auth_action("acp-1").await.is_none() {
            tokio::task::yield_now().await;
        }
        let accept = json!({ "instanceId": "acp-1", "elicitationId": "e1" });
        assert!(coordinator.accept_url_authentication(&accept).await);
        assert_eq!(answer.await.unwrap(), json!({ "action": "accept" }));

        for (key, value) in [
            ("mode", json!("form")),
            ("url", json!("ftp://example.com")),
            ("elicitationId", json!(" e1")),
            ("url", json!(3)),
        ] {
            let mut declined = request.clone();
            declined[key] = value;
            assert_eq!(handler(declined).await, json!({ "action": "decline" }));
        }
    }

    #[test]
    fn recognizes_kilo_agents() {
        let mut settings = AcpRegistrySettings {
            agent_id: "kilo-code".to_owned(),
            ..AcpRegistrySettings::default()
        };
        assert!(is_kilo_acp_agent(&settings));
        settings.source = "local".to_owned();
        assert!(!is_kilo_acp_agent(&settings));
        settings.command_path = r"C:\bin\KiloCode.exe".to_owned();
        assert!(is_kilo_acp_agent(&settings));
    }
}
