#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Port of `apps/server/src/provider/Drivers/AntigravityDriver.test.ts`. What
//! `scripts/acp-mock-agent.ts` does there is a runtime in this process, picked by the launched
//! command, so nothing is spawned.

use std::collections::BTreeMap;
use std::future::ready;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use futures::channel::mpsc;
use ortres_provider::acp_session_config::AcpSessionMode;
use ortres_provider::acp_session_update::parse_session_update_event;
use ortres_provider::provider_acp::server_adapter::acp_mcp_call_launcher::AcpMcpContext;
use ortres_provider::provider_acp::server_adapter::acp_negotiated_flag::acp_provider_capabilities_v2;
use ortres_provider::provider_acp::server_adapter::acp_runtime::AcpSharedProcessPool;
use ortres_provider::provider_acp::server_adapter::acp_session::{
    AcpSessionHost, T3AcpInstructionState,
};
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_provider::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services,
};
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2OpenSessionInput,
};
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::layer_with_legacy_subagent_threads;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::HostResolverServices;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_provider::provider_core::server_text_generation_operations::{
    GitBranchNames, ProviderTextGeneration,
};
use ortres_provider::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use ortres_provider::provider_failure::known_provider_failure_message;
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::runtime_instructions::t3_acp_prompt_with_instructions;
use ortres_provider::server_mcp_provider_sessions::{
    McpProviderSessions, make as make_mcp_sessions,
};
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::host_process;
use ortres_shared::node_runtime::SelfInvocation;
use ortres_shared::server_settings::ANTIGRAVITY_DEFAULT_MODEL;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::code::{AntigravityDriverInstance, create_antigravity_provider_instance};
use super::*;
use crate::antigravity_auth_support::rule_copies_json::{BrowserPreflightResult, CollectedText};
use crate::antigravity_auth_support::{
    ANTIGRAVITY_AUTH_BROWSER_MARKER, ANTIGRAVITY_AUTH_STDOUT_PREFIX, BROWSER_PREFLIGHT_URL,
    resolve_antigravity_instance_directories,
};
use crate::provider::antigravity_installation::{AntigravityInstallationError, AntigravityLease};
use crate::provider::codex_installation::ProviderInstallState;
use crate::provider::document_text;
use crate::provider::model_manifest::{
    BUNDLED_MODEL_MANIFEST, provider_compatibility, resolve_provider_catalog,
};
use crate::provider::provider_compatibility::CompatibilityAdvisory;
use crate::provider::user_input_attachments::{ChatAttachment, resolve_attachment_path};

/// The host of `acp_registry_host`, whose own is private.
struct SessionHost {
    attachments_dir: String,
}

impl AcpSessionHost for SessionHost {
    fn now_ms(&self) -> i64 {
        let since = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    }
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        async move { tokio::time::sleep(duration).await }.boxed()
    }
    fn random_uuid(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
    fn cwd(&self) -> String {
        host_process::working_directory()
    }
    fn href(&self, url: &str) -> Option<String> {
        reqwest::Url::parse(url).ok().map(String::from)
    }
    fn log_info(&self, message: &str, annotations: Value) {
        tracing::info!(%annotations, "{message}");
    }
    fn log_warning(&self, message: &str, annotations: Value) {
        tracing::warn!(%annotations, "{message}");
    }
    fn log_error(&self, message: &str, annotations: Value) {
        tracing::error!(%annotations, "{message}");
    }
    fn t3_acp_prompt_with_instructions(
        &self,
        prompt: &str,
        state: T3AcpInstructionState,
        previous_state: Option<T3AcpInstructionState>,
        user_request_first: bool,
    ) -> String {
        t3_acp_prompt_with_instructions(prompt, state, previous_state, user_request_first)
    }
    fn resolve_attachment_path(&self, attachment: &Value) -> Option<String> {
        let attachment: ChatAttachment = serde_json::from_value(attachment.clone()).ok()?;
        resolve_attachment_path(&self.attachments_dir, &attachment)
    }
    fn resolve_extracted_text_path(&self, path: &str) -> Option<String> {
        // The resolver only reads file metadata, so it finishes on its first poll.
        document_text::resolve_extracted_text_path(path)
            .now_or_never()
            .flatten()
    }
    // The adapter answers these two itself; without it there is no MCP session and no flavor.
    fn read_mcp_context(&self, _thread_id: Option<String>) -> BoxFuture<'static, AcpMcpContext> {
        std::future::ready(AcpMcpContext::default()).boxed()
    }
    fn read_capabilities(&self) -> BoxFuture<'static, Value> {
        std::future::ready(acp_provider_capabilities_v2()).boxed()
    }
}

const AUTHORIZATION_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A51234%2F&state=fixture-state";

/// Fails a test that would hang.
pub(crate) async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("the driver did not get there")
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The options of `makeExecutable`.
#[derive(Clone, Default)]
struct AgentScript {
    login_required: bool,
    new_session_error_data: Option<Value>,
    initial_mode: Option<&'static str>,
    agent_version: Option<&'static str>,
}

struct Launch {
    command: String,
    args: Vec<String>,
    cwd: String,
    extend_env: Option<bool>,
    environment: HashMap<String, String>,
    closed: Arc<AtomicBool>,
}

impl Launch {
    /// `TMPDIR`, which is `TEMP` on Windows.
    fn temp_directory(&self) -> &str {
        let name = if cfg!(windows) { "TEMP" } else { "TMPDIR" };
        &self.environment[name]
    }

    fn is_gone(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
            && !Path::new(&self.cwd).exists()
            && !Path::new(self.temp_directory()).exists()
    }
}

#[derive(Default)]
struct Agents {
    scripts: Mutex<HashMap<String, AgentScript>>,
    launches: Mutex<Vec<Launch>>,
    preflights: Mutex<Vec<HashMap<String, String>>>,
    requests: Mutex<Vec<(String, Value)>>,
}

impl Agents {
    fn layer(self: &Arc<Self>) -> AcpSessionRuntimeLayer {
        let agents = Arc::clone(self);
        Arc::new(move |options| {
            let runtime: AcpRuntimeRef = Arc::new(agents.launch(options));
            ready(Ok(runtime)).boxed()
        })
    }

    fn launch(self: &Arc<Self>, options: AcpSessionRuntimeOptions) -> Agent {
        let spawn = &options.spawn;
        let script = lock(&self.scripts)[&spawn.command].clone();
        let closed = Arc::new(AtomicBool::new(false));
        lock(&self.launches).push(Launch {
            command: spawn.command.clone(),
            args: spawn.args.clone(),
            cwd: spawn.cwd.clone(),
            extend_env: spawn.extend_env,
            environment: spawn.env.clone().unwrap_or_default(),
            closed: Arc::clone(&closed),
        });
        let (events, event_stream) = mpsc::unbounded();
        Agent(Arc::new(AgentState {
            agents: Arc::clone(self),
            mode: Mutex::new(script.initial_mode.unwrap_or("default").to_owned()),
            script,
            options,
            closed,
            initialized: AtomicBool::new(false),
            model: Mutex::new("gemini-test-low".to_owned()),
            events,
            event_stream: Mutex::new(Some(event_stream)),
        }))
    }

    fn record(&self, method: &str, params: Value) {
        lock(&self.requests).push((method.to_owned(), params));
    }

    fn requests(&self) -> Vec<(String, Value)> {
        lock(&self.requests).clone()
    }

    fn params(&self, method: &str) -> Vec<Value> {
        let requests = self.requests();
        let named = requests.into_iter().filter(|(name, _)| name == method);
        named.map(|(_, params)| params).collect()
    }
}

struct AgentState {
    agents: Arc<Agents>,
    script: AgentScript,
    options: AcpSessionRuntimeOptions,
    closed: Arc<AtomicBool>,
    initialized: AtomicBool,
    mode: Mutex<String>,
    model: Mutex<String>,
    events: mpsc::UnboundedSender<AcpSessionRuntimeEvent>,
    event_stream: Mutex<Option<mpsc::UnboundedReceiver<AcpSessionRuntimeEvent>>>,
}

#[derive(Clone)]
struct Agent(Arc<AgentState>);

impl Agent {
    fn initialize_result(&self) -> Value {
        json!({
            "protocolVersion": 1,
            "agentInfo": {
                "name": "t3-acp-mock-agent",
                "version": self.0.script.agent_version.unwrap_or("1.5.12"),
            },
            "agentCapabilities": { "loadSession": true },
            "authMethods": [{ "id": "oauth-personal", "name": "Log in with Google" }],
        })
    }

    fn config_options(&self) -> Vec<Value> {
        let select = |id: &str, name: &str, current: &str, options: Value| {
            json!({
                "id": id, "name": name, "category": id, "type": "select",
                "currentValue": current, "options": options,
            })
        };
        vec![
            select(
                "model",
                "Model",
                &lock(&self.0.model),
                json!([
                    { "value": "gemini-test-low", "name": "Gemini Test Low" },
                    { "value": "gemini-test-high", "name": "Gemini Test High" },
                ]),
            ),
            select(
                "mode",
                "Mode",
                &lock(&self.0.mode),
                json!([
                    { "value": "default", "name": "Default" },
                    { "value": "auto_edit", "name": "Auto edit" },
                    { "value": "yolo", "name": "YOLO" },
                ]),
            ),
        ]
    }

    async fn first_output(&self) -> Result<(), AcpError> {
        if self.0.script.login_required {
            let line = format!("{ANTIGRAVITY_AUTH_STDOUT_PREFIX}{AUTHORIZATION_URL}\n");
            let transform = self.0.options.transform_stdout.as_ref().unwrap();
            let mut stdout = transform(futures::stream::iter([Ok(line.into_bytes())]).boxed());
            while let Some(chunk) = stdout.next().await {
                chunk?;
            }
        }
        Ok(())
    }

    async fn initialize_once(self) -> Result<Value, AcpError> {
        self.first_output().await?;
        if !self.0.initialized.swap(true, Ordering::SeqCst) {
            let capabilities = self.0.options.client_capabilities.clone();
            let params = json!({ "clientCapabilities": capabilities });
            self.0.agents.record("initialize", params);
        }
        Ok(self.initialize_result())
    }

    async fn open(self) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let state = &self.0;
        let initialize_result = self.clone().initialize_once().await?;
        assert_eq!(state.options.authenticate_eagerly, Some(true));
        let method_id = json!({ "methodId": state.options.auth_method_id });
        state.agents.record("auth/login", method_id);
        let mcp_servers = state.options.mcp_servers.as_ref().map(Vec::len);
        let params = json!({ "mcpServers": mcp_servers });
        state.agents.record("session/new", params);
        if let Some(data) = &state.script.new_session_error_data {
            let mut error = AcpError::internal_error(None, Some(data.clone()));
            error.method = Some("session/new".to_owned());
            error.operation = Some("receive-response".to_owned());
            return Err(error);
        }
        let commands = json!({
            "sessionId": "mock-session-1",
            "update": {
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "plan", "description": "Plan a task", "input": { "hint": "task" } },
                    { "name": "logout", "description": "Sign out" },
                ],
            },
        });
        for event in parse_session_update_event(&commands).events {
            let _ = state
                .events
                .unbounded_send(AcpSessionRuntimeEvent::Parsed(event));
        }
        Ok(AcpSessionRuntimeStartResult {
            session_id: "mock-session-1".to_owned(),
            initialize_result,
            session_setup_result: json!({
                "sessionId": "mock-session-1",
                "configOptions": self.config_options(),
            }),
        })
    }

    /// `session/set_config_option`, which the runtime leaves out for the current value.
    fn write_config(&self, config_id: &str, value: &str) {
        let current = match config_id {
            "mode" => &self.0.mode,
            "model" => &self.0.model,
            _ => return,
        };
        let mut current = lock(current);
        if *current != value {
            value.clone_into(&mut current);
            let params = json!({ "configId": config_id, "value": value });
            self.0.agents.record("session/set_config_option", params);
        }
    }
}

macro_rules! ignores_handlers {
    ($($handler:ident $method:ident,)+) => {
        $(
            fn $method(&self, _handler: $handler) -> BoxFuture<'static, ()> {
                ready(()).boxed()
            }
        )+
    };
}

impl AcpRuntime for Agent {
    ignores_handlers!(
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
        _method: &str,
        _handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()> {
        ready(()).boxed()
    }
    fn handle_ext_notification(
        &self,
        _method: &str,
        _handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        ready(()).boxed()
    }
    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.clone().initialize_once().boxed()
    }
    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.clone().open().boxed()
    }
    fn shared_process_key(&self) -> Option<String> {
        None
    }
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        match lock(&self.0.event_stream).take() {
            Some(events) => events.boxed(),
            None => futures::stream::pending().boxed(),
        }
    }
    fn drain_events(&self) -> BoxFuture<'static, ()> {
        let acknowledge = AcpDeferred::new();
        let barrier = AcpSessionRuntimeEvent::EventStreamBarrier {
            acknowledge: acknowledge.clone(),
        };
        let subscribed = lock(&self.0.event_stream).is_none();
        let sent = subscribed && self.0.events.unbounded_send(barrier).is_ok();
        async move {
            if sent {
                acknowledge.wait().await;
            }
        }
        .boxed()
    }
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        let mode = |id: &str| AcpSessionMode {
            id: id.to_owned(),
            name: id.to_owned(),
            description: None,
        };
        let state = AcpSessionModeState {
            current_mode_id: lock(&self.0.mode).clone(),
            available_modes: ["default", "auto_edit", "yolo"].map(mode).to_vec(),
        };
        ready(Some(state)).boxed()
    }
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        ready(self.config_options()).boxed()
    }
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        futures::stream::iter([self.config_options()])
            .chain(futures::stream::pending())
            .boxed()
    }
    fn request(&self, method: &str, _params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        panic!("the Antigravity mock answers no {method}")
    }
    fn load_session(
        &self,
        _session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        panic!("no case loads a session")
    }
    fn resume_session(
        &self,
        _session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        panic!("no case resumes a session")
    }
    fn fork_session(
        &self,
        _session_id: &str,
        _options: AcpSessionActivationOptions,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        panic!("no case forks a session")
    }
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        ready(Ok(json!({}))).boxed()
    }
    fn prompt(
        &self,
        _payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        if let Some(dispatched) = options.dispatched {
            dispatched.succeed(());
        }
        ready(Ok(json!({ "stopReason": "end_turn" }))).boxed()
    }
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        ready(Ok(())).boxed()
    }
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        Some(ready(Ok(())).boxed())
    }
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.write_config("mode", mode_id);
        ready(Ok(json!({}))).boxed()
    }
    fn set_session_model(
        &self,
        model_id: &str,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.write_config("model", model_id);
        ready(Ok(json!({}))).boxed()
    }
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        self.write_config("model", model);
        ready(Ok(())).boxed()
    }
    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        _options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        if let OptionValue::String(value) = &value {
            self.write_config(config_id, value);
        }
        ready(Ok(json!({ "configOptions": self.config_options() }))).boxed()
    }
    fn dispose(&self) -> BoxFuture<'static, ()> {
        self.0.closed.store(true, Ordering::SeqCst);
        ready(()).boxed()
    }
}

/// `layerInstallation` with its `controls`.
struct Installation {
    managed_directory: std::path::PathBuf,
    selected: Mutex<AntigravityExecutable>,
    fail_resolution: AtomicBool,
    /// `{ binaryPath, path }`.
    acquisitions: Mutex<Vec<(Option<String>, Option<String>)>>,
    leases: Arc<Mutex<HashMap<String, usize>>>,
    /// The key and the version of every lease given out.
    leased: Mutex<Vec<(String, Option<String>)>>,
}

impl Installation {
    fn selected(&self) -> Result<AntigravityExecutable, AntigravityInstallationError> {
        if self.fail_resolution.load(Ordering::SeqCst) {
            return Err(AntigravityInstallationError {
                operation: "resolve".to_owned(),
                detail: "Fixture resolution failed.".to_owned(),
                cause: None,
            });
        }
        Ok(lock(&self.selected).clone())
    }

    fn releases(&self) -> Vec<Option<String>> {
        let held = lock(&self.leases);
        lock(&self.leased)
            .iter()
            .filter(|(key, _)| !held.contains_key(key))
            .map(|(_, version)| version.clone())
            .collect()
    }
}

impl AntigravityInstallationService for Installation {
    fn managed_directory(&self) -> &Path {
        &self.managed_directory
    }
    fn resolve<'a>(
        &'a self,
        _binary_path: Option<&'a str>,
        _environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityExecutable, AntigravityInstallationError>> {
        ready(self.selected()).boxed()
    }
    fn acquire<'a>(
        &'a self,
        binary_path: Option<&'a str>,
        environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityLease, AntigravityInstallationError>> {
        lock(&self.acquisitions).push((
            binary_path.map(str::to_owned),
            environment.and_then(|environment| environment.get("PATH").cloned()),
        ));
        let lease = self.selected().map(|executable| {
            let mut leased = lock(&self.leased);
            let key = leased.len().to_string();
            leased.push((key.clone(), executable.version.clone()));
            lock(&self.leases).insert(key.clone(), 1);
            AntigravityLease {
                executable,
                leases: Arc::clone(&self.leases),
                key,
            }
        });
        ready(lease).boxed()
    }
    fn compatibility(&self, version: &str) -> Option<CompatibilityAdvisory> {
        let manifest = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
        provider_compatibility(manifest, DRIVER_KIND, Some(version))
    }
    fn start(&self) -> BoxFuture<'_, Result<ProviderInstallState, AntigravityInstallationError>> {
        panic!("no case installs")
    }
    fn cancel<'a>(
        &'a self,
        _operation_id: &'a str,
    ) -> BoxFuture<'a, Result<ProviderInstallState, AntigravityInstallationError>> {
        panic!("no case cancels an install")
    }
    fn state(&self) -> ProviderInstallState {
        panic!("no case reads the install state")
    }
    fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        futures::stream::pending().boxed()
    }
    fn check_for_update(&self) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }
    fn remove<'a>(
        &'a self,
        _protected_binary_paths: &'a [String],
    ) -> BoxFuture<'a, Result<(), AntigravityInstallationError>> {
        panic!("no case removes the install")
    }
}

struct NoRegistry;

impl RegistryClient for NoRegistry {
    fn get(
        &self,
        _url: String,
        _accept: &'static str,
    ) -> BoxFuture<'static, Result<(u16, String), String>> {
        panic!("Unexpected quota request")
    }
}

struct NoPool;

impl AcpSharedProcessPool for NoPool {
    fn can_join(&self, _key: &str, _cwd: &str) -> bool {
        false
    }
}

const INSTANCE_ID: &str = "t3-antigravity-driver-test";
const INSTANCE_PATH: &str = "/instance-bin:/usr/bin";
const BLOCKED_CREDENTIAL_KEYS: [&str; 4] = [
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_GENAI_USE_VERTEXAI",
];

pub(crate) struct Fixture {
    root: TempDir,
    agents: Arc<Agents>,
    installation: Arc<Installation>,
    mcp_sessions: McpProviderSessions,
    directories: AntigravityInstanceDirectories,
    first: AntigravityExecutable,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for folder in ["state", "home", "attachments"] {
            std::fs::create_dir(root.path().join(folder)).unwrap();
        }
        let agents = Arc::new(Agents::default());
        let first = make_executable(root.path(), &agents, "runtime 'one", AgentScript::default());
        Self {
            installation: Arc::new(Installation {
                managed_directory: root.path().to_owned(),
                selected: Mutex::new(first.clone()),
                fail_resolution: AtomicBool::new(false),
                acquisitions: Mutex::default(),
                leases: Arc::default(),
                leased: Mutex::default(),
            }),
            directories: resolve_antigravity_instance_directories(
                &text(&root.path().join("state")),
                INSTANCE_ID,
            ),
            mcp_sessions: make_mcp_sessions(),
            root,
            agents,
            first,
        }
    }

    fn folder(&self, name: &str) -> String {
        text(&self.root.path().join(name))
    }

    fn make_executable(&self, name: &str, script: AgentScript) -> AntigravityExecutable {
        make_executable(self.root.path(), &self.agents, name, script)
    }

    fn select(&self, executable: &AntigravityExecutable) {
        *lock(&self.installation.selected) = executable.clone();
    }

    fn acp(&self) -> AcpDriverServices {
        AcpDriverServices {
            adapter: AcpAdapterV2Services {
                host: Arc::new(SessionHost {
                    attachments_dir: self.folder("attachments"),
                }),
                paths: ProviderHostPaths {
                    cwd: text(self.root.path()),
                    base_dir: text(self.root.path()),
                    state_dir: self.folder("state"),
                    provider_status_cache_dir: self.folder("state"),
                    attachments_dir: self.folder("attachments"),
                },
                id_allocator: Arc::new(layer_with_legacy_subagent_threads(Default::default())),
                mcp_sessions: self.mcp_sessions.clone(),
                client_terminals: AcpClientTerminalsServices::live(),
                make_shared_process_pool: Arc::new(|_| Arc::new(NoPool)),
            },
            session_runtime: self.agents.layer(),
            native_events: None,
            self_invocation: SelfInvocation {
                command: "/t3/node".to_owned(),
                entrypoint: Some("/t3/bin.mjs".to_owned()),
            },
            host_environment: HashMap::from([("PATH".to_owned(), "/usr/bin".to_owned())]),
            home: self.folder("home"),
            platform: host_process::platform().to_owned(),
        }
    }

    fn profile(&self) -> AntigravityProfileServices {
        let agents = Arc::clone(&self.agents);
        AntigravityProfileServices {
            host: HostProcess {
                executable_path: "/node".to_owned(),
                is_executable: false,
                arguments: Vec::new(),
                platform: host_process::platform().to_owned(),
                environment: HashMap::new(),
            },
            home_directory: self.folder("home"),
            exists: Arc::new(|_| false),
            run_browser_preflight: Arc::new(move |command| {
                lock(&agents.preflights).push(command.env);
                let reported =
                    format!("{ANTIGRAVITY_AUTH_BROWSER_MARKER}\"{BROWSER_PREFLIGHT_URL}\"\n");
                ready(Ok(BrowserPreflightResult {
                    stderr: CollectedText {
                        bytes: reported.into_bytes(),
                        truncated: false,
                    },
                    ..BrowserPreflightResult::default()
                }))
                .boxed()
            }),
            sleep: Arc::new(|_| futures::future::pending().boxed()),
        }
    }

    pub(crate) fn env(&self) -> AntigravityDriverEnv {
        let ticks = Arc::new(AtomicUsize::new(0));
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let now_ms = i64::try_from(now_ms.as_millis()).unwrap();
        AntigravityDriverEnv {
            installation: Arc::clone(&self.installation) as Arc<dyn AntigravityInstallationService>,
            acp: self.acp(),
            snapshot: DriverSnapshotServices {
                get_settings: Arc::new(|| Ok(json!({}))),
                subscribe_settings: Arc::new(|| Ok(futures::stream::pending().boxed())),
                should_run_background_work: Arc::new(|_| false),
                await_server_ready: None,
                log_error: Arc::new(|error| panic!("{error}")),
                commands: ProbeCommands {
                    spawn_and_collect: Arc::new(|_, _, _, _| panic!("no command is expected")),
                    sleep: Arc::new(|_| futures::future::pending().boxed()),
                },
                http_client: Arc::new(NoRegistry),
                latest_versions: Arc::new(ProviderLatestVersions::new()),
                maintenance: HostResolverServices::live(),
                kernel_release: "6.0.0".to_owned(),
                now_iso: Arc::new(move || {
                    let tick = ticks.fetch_add(1, Ordering::SeqCst);
                    format!("2026-07-18T12:{:02}:{:02}.000Z", tick / 60 % 60, tick % 60)
                }),
            },
            profile: self.profile(),
            run_usage_command: Arc::new(|_| {
                let cause = "no usage is expected".to_owned();
                ready(Err(AntigravityUsageProbeError { cause })).boxed()
            }),
            current_model_catalog: Arc::new(move || {
                let manifest = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
                resolve_provider_catalog(manifest, DRIVER_KIND, now_ms)
            }),
            refresh_model_catalog: Arc::new(|| {}),
            continuation_requests: None,
            branch_names: Arc::new(GitBranchNames),
            scope: Scope::default(),
        }
    }

    async fn create(self, environment: &[(&str, &str)], enabled: bool) -> Harness {
        let environment = [
            ("PATH", INSTANCE_PATH),
            ("T3_ACP_ANTIGRAVITY", "1"),
            ("GEMINI_API_KEY", "must-not-be-used"),
            ("google_api_key", "must-not-be-used"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/must-not-be-used.json"),
            ("GOOGLE_GENAI_USE_VERTEXAI", "true"),
            ("GEMINI_HOME", "/must-not-be-used"),
            ("BROWSER", "must-not-run"),
        ]
        .iter()
        .chain(environment)
        .map(|(name, value)| json!({ "name": name, "value": value, "sensitive": false }))
        .collect();
        let env = self.env();
        let scope = env.scope.clone();
        let input = ProviderDriverCreateInput {
            instance_id: INSTANCE_ID.to_owned(),
            display_name: Some("Google test account".to_owned()),
            accent_color: None,
            environment,
            enabled,
            config: AntigravityDriverSettings::default(),
            inference_server_id: None,
        };
        let made = soon(create_antigravity_provider_instance(input, env, &scope)).await;
        Harness {
            made: made.unwrap_or_else(|error| panic!("{}", error.detail)),
            fixture: self,
        }
    }
}

fn make_executable(
    root: &Path,
    agents: &Agents,
    name: &str,
    script: AgentScript,
) -> AntigravityExecutable {
    let directory = root.join(name);
    let executable_path = text(&directory.join("agy"));
    lock(&agents.scripts).insert(executable_path.clone(), script);
    AntigravityExecutable {
        executable_path,
        source: AntigravitySource::Managed,
        version: Some(name.to_owned()),
        managed_version_directory: Some(text(&directory)),
    }
}

struct Harness {
    made: AntigravityDriverInstance,
    fixture: Fixture,
}

type OpenedSession = Arc<dyn ProviderAdapterV2SessionRuntime>;

impl Harness {
    async fn new() -> Self {
        Fixture::new().create(&[], true).await
    }

    async fn refresh(&self) -> Result<(), String> {
        let refresh = self.made.instance.refresh_models.as_ref().unwrap();
        soon(refresh()).await.map_err(|error| error.detail)
    }

    fn snapshot(&self) -> Value {
        json!(self.made.provider.get_snapshot())
    }

    fn agents(&self) -> &Agents {
        &self.fixture.agents
    }

    fn adapter(&self) -> &AcpAdapterV2 {
        let adapter = &self.made.instance.orchestration_adapter;
        adapter.downcast_ref::<AcpAdapterV2>().unwrap()
    }

    /// `openSession` and `ensureThread`.
    async fn open(
        &self,
        thread_id: &str,
        runtime_mode: &str,
        workspace: &Path,
    ) -> Result<OpenedSession, ProviderAdapterV2Error> {
        let policy = json!({
            "runtimeMode": runtime_mode, "interactionMode": "default", "cwd": text(workspace),
        });
        let open: ProviderAdapterV2OpenSessionInput = serde_json::from_value(json!({
            "threadId": thread_id,
            "providerSessionId": format!("provider-session-{thread_id}"),
            "modelSelection": selection(),
            "runtimePolicy": policy,
        }))
        .unwrap();
        let session = soon(self.adapter().open_session(open)).await?;
        soon(session.ensure_thread(ProviderAdapterV2EnsureThreadInput {
            thread_id: thread_id.to_owned(),
            title: None,
            model_selection: selection(),
            runtime_policy: serde_json::from_value(policy).unwrap(),
            provider_session_id: None,
            existing_provider_thread: None,
            force_new_native_thread: None,
        }))
        .await?;
        Ok(session)
    }

    /// Waits for the processes and folders of every launch to be gone.
    async fn assert_closed(&self) {
        soon(async {
            while !lock(&self.agents().launches).iter().all(Launch::is_gone) {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    fn agent_args(&self) -> Vec<String> {
        [
            "acp",
            "--disable-telemetry",
            "--gemini-dir",
            &native(&self.fixture.directories.profile),
            "--app-data-dir",
            "antigravity-acp",
        ]
        .map(str::to_owned)
        .to_vec()
    }
}

/// `path` with the separators of this platform, as the agent gets it.
fn native(path: &str) -> String {
    let path: std::path::PathBuf = Path::new(path).components().collect();
    path.to_string_lossy().into_owned()
}

fn selection() -> ModelSelection {
    serde_json::from_value(json!({ "instanceId": INSTANCE_ID, "model": "gemini-test-low" }))
        .unwrap()
}

fn names<'a>(list: &'a Value, key: &str) -> Vec<&'a str> {
    let list = list.as_array().unwrap().iter();
    list.map(|entry| entry[key].as_str().unwrap()).collect()
}

fn versions(executables: &[&AntigravityExecutable]) -> Vec<Option<String>> {
    let versions = executables
        .iter()
        .map(|executable| executable.version.clone());
    versions.collect()
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:315
#[tokio::test]
async fn refreshes_the_selected_executable_and_limits_form_capabilities_to_chat() {
    let h = Harness::new().await;
    h.refresh().await.unwrap();
    let snapshot = h.snapshot();
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["auth"]["status"], "authenticated");
    assert_eq!(
        names(&snapshot["models"], "slug"),
        ["gemini-test-low", "gemini-test-high"]
    );
    let aliases = snapshot["models"][0]["aliases"].as_array().unwrap();
    assert!(aliases.contains(&json!(ANTIGRAVITY_DEFAULT_MODEL)));
    let models = snapshot["models"].as_array().unwrap();
    assert!(models.iter().all(|model| model["isLegacy"] != true));
    assert_eq!(
        names(&snapshot["slashCommands"], "name"),
        ["plan", "logout"]
    );
    assert_eq!(snapshot["supportsTextGeneration"], true);

    let second = h
        .fixture
        .make_executable("runtime two", AgentScript::default());
    h.fixture.select(&second);
    h.refresh().await.unwrap();

    let acquisition = (Some(String::new()), Some(INSTANCE_PATH.to_owned()));
    assert_eq!(
        *lock(&h.fixture.installation.acquisitions),
        [acquisition.clone(), acquisition]
    );
    {
        let launches = lock(&h.agents().launches);
        let commands: Vec<&str> = launches.iter().map(|launch| &*launch.command).collect();
        assert_eq!(
            commands,
            [&*h.fixture.first.executable_path, &*second.executable_path]
        );
        for launch in launches.iter() {
            assert_eq!(launch.args, h.agent_args());
            assert_eq!(
                launch.environment["GEMINI_HOME"],
                native(&h.fixture.directories.profile)
            );
            assert_eq!(launch.environment["AGY_ACP_FORCE_FILE_STORAGE"], "1");
            assert_eq!(launch.extend_env, Some(false));
        }
        let preflights = lock(&h.agents().preflights);
        assert_eq!(preflights.len(), 2);
        let environments = launches
            .iter()
            .map(|launch| &launch.environment)
            .chain(preflights.iter());
        for environment in environments {
            let leaked: Vec<&String> = environment
                .keys()
                .filter(|key| BLOCKED_CREDENTIAL_KEYS.contains(&&*key.to_uppercase()))
                .collect();
            assert_eq!(leaked, Vec::<&String>::new());
        }
    }
    assert_eq!(
        h.fixture.installation.releases(),
        versions(&[&h.fixture.first, &second])
    );
    let requests = h.agents().requests();
    let methods: Vec<&str> = requests.iter().map(|(method, _)| &**method).collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "auth/login",
            "session/new",
            "initialize",
            "auth/login",
            "session/new"
        ]
    );
    assert_eq!(
        h.agents().params("auth/login"),
        vec![json!({ "methodId": "oauth-personal" }); 2]
    );
    // The number of servers.
    assert_eq!(
        h.agents().params("session/new"),
        vec![json!({ "mcpServers": 0 }); 2]
    );
    h.assert_closed().await;

    let text_generation = &h.made.instance.text_generation;
    let text_generation = text_generation
        .downcast_ref::<ProviderTextGeneration>()
        .unwrap();
    // The mock writes no title, so only the launch counts.
    let _ = soon(text_generation.generate_thread_title(
        &h.fixture.directories.profile,
        &selection(),
        ThreadTitlePromptInput {
            linked_context: None,
            message: "Name this thread".to_owned(),
            project_title: None,
            previous_title: None,
            fork_source: None,
            attachments: None,
            instructions: None,
        },
    ))
    .await;
    let workspace = tempfile::tempdir().unwrap();
    let thread_id = "thread-antigravity-capabilities";
    let chat = h.open(thread_id, "approval-required", workspace.path());
    let _chat = chat.await.unwrap();

    // The real runtime adds `session: { notices, compaction }` when it writes `initialize`.
    let helper = json!({
        "clientCapabilities": {
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        },
    });
    assert_eq!(
        h.agents().params("initialize"),
        [
            // Two model refreshes, then thread title generation.
            helper.clone(),
            helper.clone(),
            helper,
            json!({
                "clientCapabilities": {
                    "fs": { "readTextFile": true, "writeTextFile": false },
                    "terminal": false,
                    "elicitation": { "form": {} },
                },
            }),
        ]
    );

    // The agy CLI rejects `yolo` and `auto_edit`; it stays in `default` and T3 answers its
    // requests.
    let cli = AgentScript {
        initial_mode: Some("auto_edit"),
        ..AgentScript::default()
    };
    h.fixture
        .select(&h.fixture.make_executable("runtime cli", cli));
    for runtime_mode in ["full-access", "auto-accept-edits"] {
        let before = h.agents().requests().len();
        let thread_id = format!("thread-antigravity-cli-{runtime_mode}");
        let session = h.open(&thread_id, runtime_mode, workspace.path());
        let _session = session.await.unwrap();
        let args = lock(&h.agents().launches).last().unwrap().args.clone();
        assert_eq!(args, h.agent_args());
        let modes: Vec<Value> = h
            .agents()
            .requests()
            .into_iter()
            .skip(before)
            .filter(|(method, params)| {
                method == "session/set_config_option" && params["configId"] == "mode"
            })
            .map(|(_, params)| params["value"].clone())
            .collect();
        assert_eq!(modes, ["default"]);
    }
}

fn assert_environment(launch: &Launch, expected: [(&str, &str); 5]) {
    let actual: BTreeMap<&str, &str> = expected
        .iter()
        .filter_map(|(name, _)| Some((*name, launch.environment.get(*name)?.as_str())))
        .collect();
    assert_eq!(actual, BTreeMap::from(expected));
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:467
#[tokio::test]
async fn gives_a_thread_session_its_own_ortres_thread_and_mcp_fallback_environment() {
    let ambient = [
        ("ORTRES_THREAD_ID", "thread-antigravity-ambient"),
        ("T3_ACP_MCP_ENDPOINT", "http://127.0.0.1:9/ambient"),
        ("T3_ACP_MCP_AUTHORIZATION", "Bearer ambient-token"),
        ("T3_ACP_MCP_NODE", "/ambient/node"),
        ("T3_ACP_MCP_ENTRYPOINT", "/ambient/entrypoint.mjs"),
    ];
    let h = Fixture::new().create(&ambient, true).await;
    h.refresh().await.unwrap();
    let endpoint = "http://127.0.0.1:43126/mcp";
    let thread_id = "thread-antigravity-process-environment";
    h.fixture.mcp_sessions.set(McpProviderSessionConfig {
        environment_id: "environment-antigravity-process-environment".to_owned(),
        thread_id: thread_id.to_owned(),
        provider_session_id: "mcp-session-antigravity-process-environment".to_owned(),
        provider_instance_id: INSTANCE_ID.to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: endpoint.to_owned(),
        authorization_header: "Bearer antigravity-thread-token".to_owned(),
        browser_tools_available: false,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    });
    {
        let workspace = tempfile::tempdir().unwrap();
        let session = h.open(thread_id, "approval-required", workspace.path());
        drop(session.await.unwrap());
    }

    {
        // Gemini Enterprise can strip the native MCP servers, and the documented `acp-mcp-call`
        // fallback reads these from the shell.
        let launches = lock(&h.agents().launches);
        assert_eq!(launches.len(), 2);
        assert_environment(
            &launches[1],
            [
                ("ORTRES_THREAD_ID", thread_id),
                ("T3_ACP_MCP_ENDPOINT", endpoint),
                (
                    "T3_ACP_MCP_AUTHORIZATION",
                    "Bearer antigravity-thread-token",
                ),
                ("T3_ACP_MCP_NODE", "/t3/node"),
                ("T3_ACP_MCP_ENTRYPOINT", "/t3/bin.mjs"),
            ],
        );
        // Model refresh and sign-in launches are not part of a thread.
        assert_environment(&launches[0], ambient);
    }
    h.assert_closed().await;
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:540
#[tokio::test]
async fn refuses_to_open_a_session_on_a_path_executable_older_than_1_5() {
    let h = Harness::new().await;
    let old = AgentScript {
        agent_version: Some("1.4.5"),
        ..AgentScript::default()
    };
    let old = AntigravityExecutable {
        source: AntigravitySource::Path,
        version: None,
        ..h.fixture.make_executable("runtime old", old)
    };
    h.fixture.select(&old);
    let error = {
        let workspace = tempfile::tempdir().unwrap();
        let thread_id = "thread-antigravity-old-runtime";
        let opened = h.open(thread_id, "approval-required", workspace.path());
        opened.await.err().unwrap()
    };
    let message = format!(
        "Antigravity 1.4.5 does not work with this Ortres release. Update the Antigravity executable at {} to >=1.5.12 <2, then retry.",
        old.executable_path
    );
    assert_eq!(
        known_provider_failure_message(Some(&error.to_cause())),
        Some(message.clone())
    );
    assert_eq!(h.refresh().await, Err(message));
    assert!(!h.agents().params("initialize").is_empty());
    assert_eq!(h.agents().params("session/new"), Vec::<Value>::new());
    h.assert_closed().await;
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:576
#[tokio::test]
async fn closes_refresh_processes_and_clears_account_metadata_when_google_sign_in_is_required() {
    let h = Harness::new().await;
    h.refresh().await.unwrap();
    let signed_out = AgentScript {
        login_required: true,
        ..AgentScript::default()
    };
    let signed_out = h.fixture.make_executable("runtime signed-out", signed_out);
    h.fixture.select(&signed_out);
    let error = h.refresh().await.unwrap_err();
    assert!(error.contains("Sign in to Antigravity"), "{error}");
    let snapshot = h.snapshot();
    assert_eq!(snapshot["auth"]["status"], "unauthenticated");
    assert_eq!(snapshot["models"], json!([]));
    assert_eq!(snapshot["slashCommands"], json!([]));
    assert_eq!(snapshot["supportsTextGeneration"], false);
    assert_eq!(lock(&h.fixture.installation.acquisitions).len(), 2);
    assert_eq!(
        h.fixture.installation.releases(),
        versions(&[&h.fixture.first, &signed_out])
    );
    h.assert_closed().await;
}

fn assert_catalog_kept(before: &Value, after: &Value) {
    assert_eq!(after["models"], before["models"]);
    assert_eq!(after["auth"], before["auth"]);
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:596
#[tokio::test]
async fn keeps_the_previous_catalog_when_executable_resolution_fails() {
    let h = Harness::new().await;
    h.refresh().await.unwrap();
    let before = h.snapshot();
    let installation = &h.fixture.installation;
    installation.fail_resolution.store(true, Ordering::SeqCst);
    let error = h.refresh().await.unwrap_err();
    assert_eq!(error, "Fixture resolution failed.");
    assert_catalog_kept(&before, &h.snapshot());
    assert_eq!(lock(&installation.acquisitions).len(), 2);
    assert_eq!(installation.releases(), versions(&[&h.fixture.first]));
    h.assert_closed().await;
}

impl Harness {
    async fn refresh_failing_with(&self, name: &str, data: Value) -> String {
        let script = AgentScript {
            new_session_error_data: Some(data),
            ..AgentScript::default()
        };
        self.fixture
            .select(&self.fixture.make_executable(name, script));
        self.refresh().await.unwrap_err()
    }
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:613
#[tokio::test]
async fn reports_the_missing_socks_dependency_when_session_creation_fails_and_keeps_the_catalog() {
    let h = Harness::new().await;
    h.refresh().await.unwrap();
    let before = h.snapshot();
    let data = json!({ "details": "python-socks is required to use a SOCKS proxy" });
    assert_eq!(
        h.refresh_failing_with("runtime socks", data).await,
        "Could not refresh Antigravity models. The previous model list is unchanged. Antigravity reported: python-socks is required to use a SOCKS proxy"
    );
    assert_catalog_kept(&before, &h.snapshot());
    h.assert_closed().await;
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:634
#[tokio::test]
async fn never_copies_unrecognized_agent_error_details_into_the_refresh_error() {
    let h = Harness::new().await;
    h.refresh().await.unwrap();
    let before = h.snapshot();
    let generic = "Could not refresh Antigravity models. The previous model list is unchanged.";
    let secret = "https://accounts.example.test/o/oauth2?code=sk-secret-123";
    let traceback = format!(
        "Traceback (most recent call last):\n  proxy {secret}\npython-socks is required to use a SOCKS proxy"
    );
    let known = h
        .refresh_failing_with("runtime socks with extra", json!({ "details": traceback }))
        .await;
    assert_eq!(
        known,
        format!("{generic} Antigravity reported: python-socks is required to use a SOCKS proxy")
    );
    for (name, data) in [
        (
            "runtime unknown details",
            json!({ "details": format!("Token refresh failed for {secret}") }),
        ),
        (
            "runtime object details",
            json!({ "details": { "stack": "secret frame", "env": { "HOME": "/" } } }),
        ),
        (
            "runtime no details",
            json!(["python-socks is required to use a SOCKS proxy"]),
        ),
    ] {
        assert_eq!(h.refresh_failing_with(name, data).await, generic);
    }
    let after = h.snapshot();
    assert_catalog_kept(&before, &after);
    assert!(!after.to_string().contains("sk-secret-123"));
    h.assert_closed().await;
}

// apps/server/src/provider/Drivers/AntigravityDriver.test.ts:671
#[tokio::test]
async fn removes_runtime_temp_directories_left_by_a_previous_server_on_create() {
    let fixture = Fixture::new();
    let runtime_temp = Path::new(&fixture.directories.runtime_temp).to_owned();
    let legacy_root = Path::new(&fixture.directories.profile)
        .join("antigravity-acp")
        .join("tmp");
    for root in [&runtime_temp, &legacy_root] {
        let orphan = root.join("run-orphan").join("_MEI123").join("google3");
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::write(orphan.join("payload.bin"), "stale").unwrap();
    }
    let h = fixture.create(&[], false).await;
    assert!(!runtime_temp.exists());
    assert!(!legacy_root.exists());
    assert_eq!(h.snapshot()["enabled"], false);
    assert!(lock(&h.fixture.installation.acquisitions).is_empty());
}
