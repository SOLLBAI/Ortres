#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/provider/Drivers/AntigravityDriver.ts`. Lines 1–451 are here: the
//! driver's settings and environment, and how a runtime of the instance is launched. `code` holds
//! the sign-in, the catalog refresh and the instance itself.

pub mod code;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::acp_session_config::AcpSessionModeState;
use ortres_provider::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use ortres_provider::provider_acp::server_adapter::acp_runtime::{
    AcpNotificationHandler, AcpPromptOptions, AcpRequestHandler, AcpRuntime, AcpRuntimeRef,
    AcpSessionActivationOptions, AcpSessionRuntimeEvent, AcpSetConfigOptionOptions,
};
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use ortres_provider::provider_acp::server_adapter::acp_session_scope::AcpScope;
use ortres_provider::provider_acp::server_adapter::{AcpCallback, AcpClientInfo};
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use ortres_provider::provider_core::server_driver_snapshot::DriverSnapshotServices;
use ortres_provider::provider_core::server_model_catalog::ProviderCatalog;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use ortres_provider::provider_core::server_text_generation_operations::BranchNames;
use ortres_provider::provider_options::OptionValue;
use ortres_provider::server_acp_session_router::AcpError;
use ortres_provider::server_acp_session_runtime::AcpProcessGroupTerminationError;
use ortres_shared::node_runtime::{
    HostProcess, NodeRuntimeFeature, node_runtime_unavailable_message,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::antigravity_auth_support::rule_copies_json::{
    AntigravityAcpSpawnOptions, AntigravityProfileServices, OnAuthorizationUrlFn,
    PrepareAntigravityProfileInput, build_antigravity_acp_spawn_input, prepare_antigravity_profile,
};
use crate::antigravity_auth_support::{
    AcpErrorSurface, AcpRequestError, AcpTransportError, AntigravityAuthConfig,
    AntigravityAuthMethod, AntigravityInstanceDirectories, is_antigravity_sign_in_required_error,
};
use crate::antigravity_callback::ProviderSetupError;
use crate::provider::acp::antigravity_acp_support::{
    AntigravityAcpRuntimeInput, antigravity_session_mode, make_antigravity_acp_runtime,
};
use crate::provider::antigravity_adapter_v2::{
    AntigravityAdapterV2RuntimeInput, AntigravityRuntimeError,
};
use crate::provider::antigravity_installation::{
    AntigravityExecutable, AntigravityInstallationService, AntigravitySource,
};
use crate::provider::antigravity_usage_limits::{
    AntigravityUsageCommand, AntigravityUsageCommandOutput, AntigravityUsageProbeError,
};
use crate::provider::provider_compatibility::broken_runtime_error;
use crate::provider::provider_instance_registry::Scope;

pub const DRIVER_KIND: &str = "antigravity";

pub(crate) const REFRESH_FAILED: &str =
    "Could not refresh Antigravity models. The previous model list is unchanged.";
pub(crate) const PYTHON_SOCKS_REQUIRED: &str = "python-socks is required to use a SOCKS proxy";

/// `refreshFailureDetail`. Keep upstream diagnostics in cause; only recognized, fixed text reaches
/// clients.
pub(crate) fn refresh_failure_detail(cause: &AcpError) -> String {
    let recognized = cause.error_tag == "AcpRequestError"
        && cause.operation.as_deref() == Some("receive-response")
        && cause
            .data
            .as_ref()
            .and_then(|data| data.get("details"))
            .and_then(Value::as_str)
            .is_some_and(|details| details.contains(PYTHON_SOCKS_REQUIRED));
    if recognized {
        format!("{REFRESH_FAILED} Antigravity reported: {PYTHON_SOCKS_REQUIRED}")
    } else {
        REFRESH_FAILED.to_owned()
    }
}

/// `AntigravitySettings` as the contract decodes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AntigravityDriverSettings {
    pub enabled: bool,
    pub auth_method: AntigravityAuthMethod,
    /// `SettingsSecretValue`. The instance registry has already read a referenced key from its
    /// secret provider.
    pub api_key: Value,
    pub gcp_project: String,
    pub gcp_location: String,
    pub binary_path: String,
    pub custom_models: Value,
}

impl Default for AntigravityDriverSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auth_method: AntigravityAuthMethod::OauthPersonal,
            api_key: json!(""),
            gcp_project: String::new(),
            gcp_location: String::new(),
            binary_path: String::new(),
            custom_models: json!([]),
        }
    }
}

impl AntigravityDriverSettings {
    fn auth(&self) -> AntigravityAuthConfig {
        AntigravityAuthConfig {
            auth_method: self.auth_method,
            api_key: self.api_key.as_str().unwrap_or_default().to_owned(),
            gcp_project: self.gcp_project.clone(),
            gcp_location: self.gcp_location.clone(),
        }
    }
}

/// The spawn of `makeAntigravityUsageProbe`.
pub type RunAntigravityUsageCommand = Arc<
    dyn Fn(
            AntigravityUsageCommand,
        )
            -> BoxFuture<'static, Result<AntigravityUsageCommandOutput, AntigravityUsageProbeError>>
        + Send
        + Sync,
>;

/// `AntigravityDriverEnv`.
#[derive(Clone)]
pub struct AntigravityDriverEnv {
    pub installation: InstallationSource,
    /// `ProviderHost`, `IdAllocator`, `McpProviderSessions`, the loggers and the process spawner.
    pub acp: AcpDriverServices,
    pub snapshot: DriverSnapshotServices,
    pub profile: AntigravityProfileServices,
    pub run_usage_command: RunAntigravityUsageCommand,
    /// `modelCatalog.current("antigravity")`.
    pub current_model_catalog: Arc<dyn Fn() -> Option<ProviderCatalog> + Send + Sync>,
    /// `modelCatalog.refreshInBackground`.
    pub refresh_model_catalog: Arc<dyn Fn() + Send + Sync>,
    pub continuation_requests: Option<AcpCallback<ProviderContinuationRequest>>,
    pub branch_names: Arc<dyn BranchNames>,
    /// Closes the instances that `ProviderDriver.create`, which gets no scope, has made.
    pub scope: Scope,
}

/// Finds the installations, which ortresd may still be taking over; `None` when it cannot.
pub(crate) type InstallationSource = Arc<
    dyn Fn() -> BoxFuture<'static, Option<Arc<dyn AntigravityInstallationService>>> + Send + Sync,
>;

#[cfg(test)]
pub(crate) fn installed(
    installation: Arc<dyn AntigravityInstallationService>,
) -> InstallationSource {
    Arc::new(move || futures::future::ready(Some(Arc::clone(&installation))).boxed())
}

/// What a launch reads, of the instance or of a sign-in alone.
pub(crate) struct AntigravityLaunchServices {
    pub(crate) installation: InstallationSource,
    pub(crate) profile: AntigravityProfileServices,
    pub(crate) session_runtime: AcpSessionRuntimeLayer,
}

/// The profile services of this process. `ortresd` is no Node, so Node comes from PATH, as it does
/// for the packaged server.
pub fn host_profile_services() -> AntigravityProfileServices {
    AntigravityProfileServices {
        host: HostProcess {
            is_executable: true,
            ..HostProcess::current()
        },
        ..AntigravityProfileServices::current()
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn error_surface(error: &AcpError) -> AcpErrorSurface {
    match error.error_tag {
        "AcpRequestError" => AcpErrorSurface::Request(AcpRequestError {
            code: error.code,
            error_message: error.error_message.clone(),
        }),
        "AcpTransportError" => AcpErrorSurface::Transport(AcpTransportError {
            detail: error.details.detail.clone().unwrap_or_default(),
        }),
        _ => AcpErrorSurface::Other(json!(error.error_message)),
    }
}

pub(crate) fn requires_sign_in(error: &AntigravityRuntimeError) -> bool {
    match error {
        AntigravityRuntimeError::Acp(error) => {
            is_antigravity_sign_in_required_error(&error_surface(error))
        }
        AntigravityRuntimeError::Setup(_) => false,
    }
}

const SETUP_ERROR_TAG: &str = "ProviderSetupError";

/// `new AcpTransportError({ detail, cause })` with a `ProviderSetupError` as its cause.
pub(crate) fn refused_by_setup(operation: &str, detail: &str) -> AcpError {
    let mut error = AcpError::transport(detail, detail.to_owned());
    error.details.source = Some(AcpError {
        error_tag: SETUP_ERROR_TAG,
        code: 0,
        error_message: detail.to_owned(),
        data: None,
        method: None,
        operation: Some(operation.to_owned()),
        cause: None,
        details: Box::default(),
    });
    error
}

/// The detail of the incompatible release that stopped a start.
pub(crate) fn refused_runtime_detail(error: &AcpError) -> Option<&str> {
    let cause = error.details.source.as_ref()?;
    (error.error_tag == "AcpTransportError"
        && cause.error_tag == SETUP_ERROR_TAG
        && cause.operation.as_deref() == Some("runtime"))
    .then_some(cause.error_message.as_str())
}

/// A scope that closes in the background when its owner goes away without closing it.
pub(crate) struct OwnedScope(Option<AcpScope>);

impl OwnedScope {
    pub(crate) fn make() -> Self {
        Self(Some(AcpScope::make()))
    }

    pub(crate) fn scope(&self) -> AcpScope {
        self.0.clone().unwrap_or_default()
    }

    /// Hands the closing over to who holds the scope.
    pub(crate) fn release(mut self) {
        self.0 = None;
    }

    pub(crate) async fn close(mut self) {
        if let Some(scope) = self.0.take() {
            close_scope(scope).await;
        }
    }
}

impl Drop for OwnedScope {
    fn drop(&mut self) {
        if let Some(scope) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { scope.close().await });
        }
    }
}

/// `Scope.close`, which finishes even when its caller goes away.
pub(crate) async fn close_scope(scope: AcpScope) {
    let closing = tokio::spawn(async move { scope.close().await });
    if let Err(error) = closing.await {
        tracing::warn!(%error, "Could not close an Antigravity runtime.");
    }
}

/// `acquireRelease(makeTempDirectory, remove)`.
async fn temp_directory(
    scope: &AcpScope,
    prefix: &str,
    parent: &Path,
    warning: &'static str,
) -> std::io::Result<String> {
    let directory = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
    let path = directory.path().to_string_lossy().into_owned();
    scope
        .add_finalizer(async move {
            // The agent unpacks about 1 GB here.
            let removed = tokio::task::spawn_blocking(move || directory.close()).await;
            if !matches!(removed, Ok(Ok(()))) {
                tracing::warn!("{warning}");
            }
        })
        .await;
    Ok(path)
}

pub(crate) struct PreparedSpawn {
    pub(crate) executable: AntigravityExecutable,
    pub(crate) spawn: AcpSpawnInput,
}

/// What launching a runtime of the instance reads.
pub(crate) struct AntigravityLaunch {
    pub(crate) services: AntigravityLaunchServices,
    pub(crate) instance_id: String,
    pub(crate) settings: AntigravityDriverSettings,
    pub(crate) auth: AntigravityAuthConfig,
    pub(crate) auth_config_issue: Option<&'static str>,
    pub(crate) process_environment: HashMap<String, String>,
    pub(crate) user_home: String,
    pub(crate) directories: AntigravityInstanceDirectories,
}

impl AntigravityLaunch {
    pub(crate) fn setup_error(
        &self,
        operation: &str,
        detail: impl Into<String>,
    ) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: self.instance_id.clone(),
            operation: operation.to_owned(),
            detail: detail.into(),
        }
    }

    /// The workspace of a sign-in or a model refresh.
    pub(crate) async fn setup_directory(
        &self,
        scope: &AcpScope,
        prefix: &str,
    ) -> Result<String, ProviderSetupError> {
        let warning = "Could not remove an Antigravity setup workspace.";
        temp_directory(scope, prefix, &std::env::temp_dir(), warning)
            .await
            .map_err(|_| {
                self.setup_error("start", "Could not create an Antigravity setup workspace.")
            })
    }

    /// `prepareSpawn`. The executable stays in use until `scope` closes.
    pub(crate) async fn prepare_spawn(
        &self,
        scope: &AcpScope,
        cwd: &str,
        base_env: &HashMap<String, String>,
    ) -> Result<PreparedSpawn, AntigravityRuntimeError> {
        let setup = |operation: &str, detail: String| {
            AntigravityRuntimeError::Setup(self.setup_error(operation, detail))
        };
        if let Some(issue) = self.auth_config_issue {
            return Err(setup("configure", issue.to_owned()));
        }
        let installation = (self.services.installation)().await.ok_or_else(|| {
            let detail = "Could not read provider installation settings.";
            setup("resolve", detail.to_owned())
        })?;
        let lease = installation
            .acquire(
                Some(&self.settings.binary_path),
                Some(&self.process_environment),
            )
            .await
            .map_err(|cause| setup("resolve", cause.detail))?;
        let executable = lease.executable.clone();
        scope.add_finalizer(async move { drop(lease) }).await;
        let profile = prepare_antigravity_profile(
            PrepareAntigravityProfileInput {
                profile_directory: self.directories.profile.clone(),
                base_env: Some(self.process_environment.clone()),
                auth: Some(self.auth.clone()),
                user_home: Some(self.user_home.clone()),
                temp_directory: Some(self.directories.runtime_temp.clone()),
                ..PrepareAntigravityProfileInput::default()
            },
            &self.services.profile,
        )
        .await
        .map_err(|error| {
            if error.detail
                == node_runtime_unavailable_message(NodeRuntimeFeature::AntigravitySignIn)
            {
                setup("start", error.detail)
            } else {
                let cause = error.cause.unwrap_or_else(|| error.detail.clone());
                AntigravityRuntimeError::Acp(AcpError::transport(&error.detail, cause))
            }
        })?;
        // Use one directory per process; shared cleanup could delete files another session still
        // reads. Remove after the child dies, best-effort on Windows where handles may outlive the
        // kill; the next driver start sweeps leftovers.
        let runtime_temp_directory = temp_directory(
            scope,
            "run-",
            Path::new(&profile.temp_directory),
            "Could not remove an Antigravity runtime temp directory.",
        )
        .await
        .map_err(|_| {
            setup(
                "start",
                "Could not create an Antigravity runtime temp directory.".to_owned(),
            )
        })?;
        let spawn = build_antigravity_acp_spawn_input(&AntigravityAcpSpawnOptions {
            executable_path: &executable.executable_path,
            profile: &profile,
            cwd,
            base_env: Some(base_env),
            auth: Some(&self.auth),
            runtime_temp_directory: Some(&runtime_temp_directory),
        });
        Ok(PreparedSpawn {
            executable,
            spawn: AcpSpawnInput {
                command: spawn.command,
                args: spawn.args,
                cwd: spawn.cwd,
                env: Some(spawn.env),
                extend_env: Some(spawn.extend_env),
                shell: None,
            },
        })
    }
}

/// What a runtime is made for.
pub(crate) enum RuntimeRequest {
    /// A session of a thread.
    Session(Box<AntigravityAdapterV2RuntimeInput>),
    /// `{ cwd, mcpServers: [] }` of a sign-in, a model refresh or a text helper.
    Helper {
        cwd: String,
        on_authorization_url: Option<OnAuthorizationUrlFn>,
    },
}

/// `makeRuntime`.
#[derive(Clone)]
pub(crate) struct RuntimeFactory {
    pub(crate) launch: Arc<AntigravityLaunch>,
    /// `provider.onAuthRequired`.
    pub(crate) on_auth_required: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

impl RuntimeFactory {
    /// The runtime lives until `scope` closes, which its `dispose` does as well.
    pub(crate) async fn make_runtime(
        &self,
        scope: &AcpScope,
        request: RuntimeRequest,
    ) -> Result<Arc<DriverRuntime>, AntigravityRuntimeError> {
        let launch = &self.launch;
        // `buildAntigravityAcpSpawnInput` sets `extendEnv: false`, so thread variables only reach
        // the agent's shell through `baseEnv`.
        let mut base_env = launch.process_environment.clone();
        let (cwd, session, on_authorization_url) = match request {
            RuntimeRequest::Session(mut session) => {
                base_env.extend(session.input.process_environment.take().unwrap_or_default());
                (session.input.cwd.clone(), Some(session), None)
            }
            RuntimeRequest::Helper {
                cwd,
                on_authorization_url,
            } => (cwd, None, on_authorization_url),
        };
        let signs_in = on_authorization_url.is_some();
        let PreparedSpawn { executable, spawn } =
            launch.prepare_spawn(scope, &cwd, &base_env).await?;
        let runtime_version = executable.version.clone();
        let auth_method = Some(launch.auth.auth_method);
        let input = match session {
            Some(session) => AntigravityAcpRuntimeInput {
                options: AcpSessionRuntimeOptions::from_adapter_input(session.input, spawn),
                on_authorization_url,
                client_file_reads: session.client_file_reads,
                runtime_version,
                session_system_prompt_append: Some(session.session_system_prompt_append.to_owned()),
                auth_method,
            },
            None => {
                // `make_antigravity_acp_runtime` names the client itself.
                let client_info = AcpClientInfo {
                    name: String::new(),
                    title: None,
                    version: String::new(),
                };
                AntigravityAcpRuntimeInput {
                    options: AcpSessionRuntimeOptions {
                        mcp_servers: Some(Vec::new()),
                        ..AcpSessionRuntimeOptions::new(spawn, client_info)
                    },
                    on_authorization_url,
                    client_file_reads: false,
                    runtime_version,
                    session_system_prompt_append: None,
                    auth_method,
                }
            }
        };
        let inner = make_antigravity_acp_runtime(&launch.services.session_runtime, input)
            .await
            .map_err(AntigravityRuntimeError::Acp)?;
        let disposed = Arc::clone(&inner);
        scope
            .add_finalizer(async move { disposed.dispose().await })
            .await;
        Ok(Arc::new(DriverRuntime {
            inner,
            scope: scope.clone(),
            start: Some(StartCheck {
                factory: self.clone(),
                executable,
                signs_in,
            }),
        }))
    }
}

/// What the driver adds to `setMode` and `start`.
#[derive(Clone)]
struct StartCheck {
    factory: RuntimeFactory,
    executable: AntigravityExecutable,
    signs_in: bool,
}

impl StartCheck {
    /// `startCompatible`. A custom or PATH executable has no version until it answers initialize.
    async fn start_compatible(
        &self,
        runtime: &AcpRuntimeRef,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let launch = &self.factory.launch;
        let initialized = runtime.initialize().await?;
        let version = initialized
            .pointer("/agentInfo/version")
            .and_then(Value::as_str)
            .filter(|version| !version.is_empty());
        let installation = match version {
            Some(_) => (launch.services.installation)().await,
            None => None,
        };
        let refused = version
            .zip(installation)
            .and_then(|(version, installation)| {
                let action = if self.executable.source == AntigravitySource::Managed {
                    "Update it in Antigravity setup".to_owned()
                } else {
                    format!(
                        "Update the Antigravity executable at {}",
                        self.executable.executable_path
                    )
                };
                broken_runtime_error(
                    &launch.instance_id,
                    "Antigravity",
                    version,
                    installation.compatibility(version).as_ref(),
                    Some(&action),
                )
            });
        if let Some(refused) = refused {
            return Err(refused_by_setup(&refused.operation, &refused.detail));
        }
        runtime.start().await
    }

    async fn start(self, runtime: AcpRuntimeRef) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let started = self.start_compatible(&runtime).await;
        if let Err(cause) = &started
            && !self.signs_in
            && is_antigravity_sign_in_required_error(&error_surface(cause))
        {
            (self.factory.on_auth_required)().await;
        }
        started
    }
}

/// `{ ...runtime, setMode, start }`. Without a check it only ties `inner` to another scope.
pub(crate) struct DriverRuntime {
    inner: AcpRuntimeRef,
    scope: AcpScope,
    start: Option<StartCheck>,
}

impl DriverRuntime {
    /// `inner`, disposed when `scope` closes.
    pub(crate) async fn in_scope(inner: AcpRuntimeRef, scope: AcpScope) -> Self {
        let disposed = Arc::clone(&inner);
        scope
            .add_finalizer(async move { disposed.dispose().await })
            .await;
        Self {
            inner,
            scope,
            start: None,
        }
    }
}

fn mode_state_json(state: &AcpSessionModeState) -> Value {
    let modes: Vec<Value> = state
        .available_modes
        .iter()
        .map(|mode| json!({ "id": mode.id }))
        .collect();
    json!({ "currentModeId": state.current_mode_id, "availableModes": modes })
}

macro_rules! forward_handlers {
    ($($handler:ident $method:ident,)+) => {
        $(
            fn $method(&self, handler: $handler) -> BoxFuture<'static, ()> {
                self.inner.$method(handler)
            }
        )+
    };
}

impl AcpRuntime for DriverRuntime {
    forward_handlers!(
        AcpRequestHandler handle_request_permission,
        AcpRequestHandler handle_elicitation,
        AcpRequestHandler handle_mcp_connect,
        AcpRequestHandler handle_mcp_message,
        AcpRequestHandler handle_mcp_disconnect,
        AcpNotificationHandler handle_mcp_notification,
        AcpRequestHandler handle_read_text_file,
        AcpRequestHandler handle_write_text_file,
        AcpRequestHandler handle_create_terminal,
        AcpRequestHandler handle_terminal_output,
        AcpRequestHandler handle_terminal_wait_for_exit,
        AcpRequestHandler handle_terminal_kill,
        AcpRequestHandler handle_terminal_release,
        AcpRequestHandler handle_unknown_ext_request,
        AcpNotificationHandler handle_session_update,
    );

    fn handle_ext_request(
        &self,
        method: &str,
        handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()> {
        self.inner.handle_ext_request(method, handler)
    }

    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        self.inner.handle_ext_notification(method, handler)
    }

    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.initialize()
    }

    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        match self.start.clone() {
            Some(check) => check.start(Arc::clone(&self.inner)).boxed(),
            None => self.inner.start(),
        }
    }

    fn shared_process_key(&self) -> Option<String> {
        self.inner.shared_process_key()
    }

    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        self.inner.get_events()
    }

    fn drain_events(&self) -> BoxFuture<'static, ()> {
        self.inner.drain_events()
    }

    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        self.inner.get_mode_state()
    }

    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        self.inner.get_config_options()
    }

    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        self.inner.config_option_changes()
    }

    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.request(method, params)
    }

    fn load_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.inner.load_session(session_id, options)
    }

    fn resume_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.inner.resume_session(session_id, options)
    }

    fn fork_session(
        &self,
        session_id: &str,
        options: AcpSessionActivationOptions,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.inner.fork_session(session_id, options, meta)
    }

    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.close_session()
    }

    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.prompt(payload, options)
    }

    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        self.inner.cancel()
    }

    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        self.inner.terminate_process_group()
    }

    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        if self.start.is_none() {
            return self.inner.set_mode(mode_id);
        }
        let inner = Arc::clone(&self.inner);
        let mode_id = mode_id.to_owned();
        async move {
            let state = inner.get_mode_state().await;
            let state = state.as_ref().map(mode_state_json);
            inner
                .set_mode(antigravity_session_mode(&mode_id, state.as_ref()))
                .await
        }
        .boxed()
    }

    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.set_session_model(model_id, meta)
    }

    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        self.inner.set_model(model)
    }

    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.inner.set_config_option(config_id, value, options)
    }

    fn dispose(&self) -> BoxFuture<'static, ()> {
        close_scope(self.scope.clone()).boxed()
    }
}

#[cfg(test)]
pub(crate) mod driver_tests;
