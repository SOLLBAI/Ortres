//! What `scripts/acp-mock-agent.ts` does with `T3_ACP_ANTIGRAVITY=1`, as an [`AcpRuntime`] in this
//! process: no agent is started. A test replaces `prompt`, as the TypeScript cases override it on
//! the runtime, and calls the handlers the adapter registered.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use futures::channel::mpsc;
use ortres_provider::acp_session_config::AcpSessionMode;
use ortres_provider::acp_session_update::{AcpParsedSessionEvent, parse_session_update_event};
use ortres_provider::antigravity_session_repairs::normalize_antigravity_session_update;
use ortres_provider::provider_acp::server_adapter::acp_runtime::AcpSessionRuntimeEvent;
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use ortres_provider::provider_acp::server_adapter::node_status::AcpDeferred;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use ortres_provider::server_acp_session_router::AcpRequestContext;
use tokio::sync::watch;

use super::super::*;
use crate::provider::acp::antigravity_acp_support::{
    AntigravityAcpRuntimeInput, make_antigravity_acp_runtime,
};

pub(super) const SESSION_ID: &str = "mock-session-1";

/// The options of one `prompt` override: the agent, the `session/prompt` params and the options.
pub(super) type PromptFn = Arc<
    dyn Fn(Agent, Value, AcpPromptOptions) -> BoxFuture<'static, Result<Value, AcpError>>
        + Send
        + Sync,
>;

pub(super) fn end_turn() -> Result<Value, AcpError> {
    Ok(json!({ "stopReason": "end_turn" }))
}

/// What the runtime was asked to start with.
#[derive(Default)]
pub(super) struct Started {
    pub client_capabilities: Value,
    pub client_info_name: String,
    /// The `_meta` of `session/new`.
    pub session_meta: Option<Value>,
    pub extra_roots: Option<Vec<String>>,
    pub on_termination: Option<AcpCallback<AcpError>>,
    pub on_outgoing_response: Option<AcpCallback<String>>,
}

#[derive(Default)]
pub(super) struct Script {
    /// `T3_ACP_AGENT_VERSION`.
    pub version: Option<&'static str>,
    /// `T3_ACP_AVAILABLE_COMMANDS`.
    pub commands: Vec<&'static str>,
    /// Added to the `initialize` answer's `agentCapabilities`.
    pub prompt_capabilities: Option<Value>,
    pub prompt: Option<PromptFn>,
}

struct State {
    script: Script,
    requests: Mutex<HashMap<String, AcpRequestHandler>>,
    notifications: Mutex<HashMap<String, AcpNotificationHandler>>,
    mode: Mutex<String>,
    model: Mutex<String>,
    config_options: watch::Sender<Vec<Value>>,
    started: Mutex<Started>,
    prompts: Mutex<Vec<Value>>,
    modes_set: Mutex<Vec<String>>,
    cancels: AtomicUsize,
    /// Completed by the first `drain_events`.
    drained: AcpDeferred,
    /// The parsed `AvailableCommandsUpdated` events, until the adapter takes the stream.
    events: mpsc::UnboundedSender<AcpSessionRuntimeEvent>,
    event_stream: Mutex<Option<mpsc::UnboundedReceiver<AcpSessionRuntimeEvent>>>,
}

#[derive(Clone)]
pub(super) struct Agent(Arc<State>);

impl Agent {
    pub fn new(script: Script) -> Self {
        let (events, event_stream) = mpsc::unbounded();
        let agent = Self(Arc::new(State {
            script,
            requests: Mutex::default(),
            notifications: Mutex::default(),
            mode: Mutex::new("default".to_owned()),
            model: Mutex::new("gemini-test-low".to_owned()),
            config_options: watch::Sender::new(Vec::new()),
            started: Mutex::default(),
            prompts: Mutex::default(),
            modes_set: Mutex::default(),
            cancels: AtomicUsize::new(0),
            drained: AcpDeferred::new(),
            events,
            event_stream: Mutex::new(Some(event_stream)),
        }));
        agent.publish_config_options();
        agent
    }

    pub fn with_prompt(prompt: PromptFn) -> Self {
        Self::new(Script {
            prompt: Some(prompt),
            ..Script::default()
        })
    }

    /// The layer a driver launches its CLI with: every launch is an agent of its own.
    pub fn layer(prompt: PromptFn) -> AcpSessionRuntimeLayer {
        Arc::new(move |options| {
            let agent = Self::new(Script {
                version: Some("1.5.12"),
                prompt: Some(Arc::clone(&prompt)),
                ..Script::default()
            });
            async move { Ok(agent.attach(options)) }.boxed()
        })
    }

    /// `makeAntigravityAcpRuntime` over this agent.
    pub fn make_runtime(&self) -> MakeAntigravityRuntime {
        let agent = self.clone();
        let layer: AcpSessionRuntimeLayer = Arc::new(move |options| {
            let agent = agent.clone();
            async move { Ok(agent.attach(options)) }.boxed()
        });
        Arc::new(move |input: AntigravityAdapterV2RuntimeInput| {
            let layer = Arc::clone(&layer);
            async move {
                let spawn = AcpSpawnInput {
                    command: "agy".to_owned(),
                    args: vec!["acp".to_owned()],
                    cwd: input.input.cwd.clone(),
                    env: None,
                    extend_env: None,
                    shell: None,
                };
                make_antigravity_acp_runtime(
                    &layer,
                    AntigravityAcpRuntimeInput {
                        options: AcpSessionRuntimeOptions::from_adapter_input(input.input, spawn),
                        on_authorization_url: None,
                        client_file_reads: input.client_file_reads,
                        runtime_version: None,
                        session_system_prompt_append: Some(
                            input.session_system_prompt_append.to_owned(),
                        ),
                        auth_method: None,
                    },
                )
                .await
                .map_err(AntigravityRuntimeError::Acp)
            }
            .boxed()
        })
    }

    fn attach(&self, options: AcpSessionRuntimeOptions) -> AcpRuntimeRef {
        let session_meta = options
            .session_meta
            .and_then(|session_meta| session_meta(&self.initialize_result()));
        *lock(&self.0.started) = Started {
            client_capabilities: options.client_capabilities.unwrap_or_default(),
            client_info_name: options.client_info.name,
            session_meta: session_meta.map(Value::Object),
            extra_roots: options.extra_roots,
            on_termination: options.on_termination,
            on_outgoing_response: options.on_outgoing_response,
        };
        Arc::new(self.clone())
    }

    fn initialize_result(&self) -> Value {
        let version = self.0.script.version.unwrap_or("0.0.0");
        let mut capabilities = json!({});
        if let Some(prompt) = &self.0.script.prompt_capabilities {
            capabilities["promptCapabilities"] = prompt.clone();
        }
        json!({
            "protocolVersion": 2,
            "agentInfo": { "name": "t3-acp-mock-agent", "version": version },
            "agentCapabilities": capabilities,
        })
    }

    fn config_options_now(&self) -> Vec<Value> {
        let select = |id: &str, name: &str, current: &str, options: &[(&str, &str)]| {
            let options: Vec<Value> = options
                .iter()
                .map(|(value, name)| json!({ "value": value, "name": name }))
                .collect();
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
                &[
                    ("gemini-test-low", "Gemini Test Low"),
                    ("gemini-test-high", "Gemini Test High"),
                ],
            ),
            select(
                "mode",
                "Mode",
                &lock(&self.0.mode),
                &[
                    ("default", "Default"),
                    ("auto_edit", "Auto edit"),
                    ("yolo", "YOLO"),
                ],
            ),
        ]
    }

    fn publish_config_options(&self) {
        self.0
            .config_options
            .send_replace(self.config_options_now());
    }

    fn notification_handler(&self, name: &str) -> Option<AcpNotificationHandler> {
        lock(&self.0.notifications).get(name).cloned()
    }

    /// A `session/update` of the session, through `transformSessionUpdate`.
    pub async fn send(&self, update: Value) {
        let handler = self
            .notification_handler("session_update")
            .expect("the adapter must handle session updates");
        let notification = normalize_antigravity_session_update(
            &json!({ "sessionId": SESSION_ID, "update": update }),
        );
        for event in parse_session_update_event(&notification).events {
            if matches!(
                event,
                AcpParsedSessionEvent::AvailableCommandsUpdated { .. }
            ) {
                // Closed once the adapter dropped the stream.
                let _ = self
                    .0
                    .events
                    .unbounded_send(AcpSessionRuntimeEvent::Parsed(event));
            }
        }
        handler(notification)
            .await
            .expect("the adapter accepts the update");
    }

    async fn call(&self, name: &str, params: Value, method: &str) -> Result<Value, AcpError> {
        let handler = lock(&self.0.requests)
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("the adapter must handle {method}"));
        let request_id = format!("test-{method}");
        let context = AcpRequestContext {
            request_id: request_id.clone(),
            method: method.to_owned(),
        };
        let answer = handler(params, context).await;
        let responded = lock(&self.0.started).on_outgoing_response.clone();
        if let Some(responded) = responded {
            responded(request_id).await;
        }
        answer
    }

    pub async fn request_permission(&self, request: Value) -> Result<Value, AcpError> {
        self.call("permission", request, "session/request_permission")
            .await
    }

    pub async fn read_text_file(&self, request: Value) -> Result<Value, AcpError> {
        self.call("read_text_file", request, "fs/read_text_file")
            .await
    }

    pub fn has_request_handler(&self, name: &str) -> bool {
        lock(&self.0.requests).contains_key(name)
    }

    pub fn started<T>(&self, read: impl FnOnce(&Started) -> T) -> T {
        read(&lock(&self.0.started))
    }

    /// The content blocks of every `session/prompt`.
    pub fn prompts(&self) -> Vec<Value> {
        lock(&self.0.prompts).clone()
    }

    pub fn modes_set(&self) -> Vec<String> {
        lock(&self.0.modes_set).clone()
    }

    pub fn current_mode(&self) -> String {
        lock(&self.0.mode).clone()
    }

    pub fn cancels(&self) -> usize {
        self.0.cancels.load(Ordering::SeqCst)
    }

    pub fn drained(&self) -> AcpDeferred {
        self.0.drained.clone()
    }

    async fn publish_commands(&self) {
        let advertised = |commands: Vec<Value>| json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands });
        self.send(advertised(vec![
            json!({ "name": "plan", "description": "Plan a task", "input": { "hint": "task" } }),
            json!({ "name": "logout", "description": "Sign out" }),
        ]))
        .await;
        if !self.0.script.commands.is_empty() {
            let commands = self
                .0
                .script
                .commands
                .iter()
                .map(|name| json!({ "name": name, "description": format!("{name} command") }))
                .collect();
            self.send(advertised(commands)).await;
        }
    }

    async fn setup(self) -> AcpSessionRuntimeStartResult {
        self.publish_commands().await;
        AcpSessionRuntimeStartResult {
            session_id: SESSION_ID.to_owned(),
            initialize_result: self.initialize_result(),
            session_setup_result: json!({
                "sessionId": SESSION_ID,
                "configOptions": self.config_options_now(),
            }),
        }
    }

    fn open(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let agent = self.clone();
        async move { Ok(agent.setup().await) }.boxed()
    }

    fn register(&self, name: &str, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
        lock(&self.0.requests).insert(name.to_owned(), handler);
        async {}.boxed()
    }

    fn listen(&self, name: &str, handler: AcpNotificationHandler) -> BoxFuture<'static, ()> {
        lock(&self.0.notifications).insert(name.to_owned(), handler);
        async {}.boxed()
    }

    fn write_config(&self, config_id: &str, value: &str) {
        match config_id {
            "mode" => value.clone_into(&mut lock(&self.0.mode)),
            "model" => value.clone_into(&mut lock(&self.0.model)),
            _ => {}
        }
        self.publish_config_options();
    }
}

macro_rules! registers {
    ($($method:ident => $name:literal,)+) => {
        $(
            fn $method(&self, handler: AcpRequestHandler) -> BoxFuture<'static, ()> {
                self.register($name, handler)
            }
        )+
    };
}

impl AcpRuntime for Agent {
    registers!(
        handle_request_permission => "permission",
        handle_elicitation => "elicitation",
        handle_mcp_connect => "mcp_connect",
        handle_mcp_message => "mcp_message",
        handle_mcp_disconnect => "mcp_disconnect",
        handle_read_text_file => "read_text_file",
        handle_write_text_file => "write_text_file",
        handle_create_terminal => "create_terminal",
        handle_terminal_output => "terminal_output",
        handle_terminal_wait_for_exit => "terminal_wait_for_exit",
        handle_terminal_kill => "terminal_kill",
        handle_terminal_release => "terminal_release",
        handle_unknown_ext_request => "unknown_ext_request",
    );

    fn handle_mcp_notification(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()> {
        self.listen("mcp_notification", handler)
    }
    fn handle_session_update(&self, handler: AcpNotificationHandler) -> BoxFuture<'static, ()> {
        self.listen("session_update", handler)
    }
    fn handle_ext_request(
        &self,
        method: &str,
        handler: AcpRequestHandler,
    ) -> BoxFuture<'static, ()> {
        self.register(method, handler)
    }
    fn handle_ext_notification(
        &self,
        method: &str,
        handler: AcpNotificationHandler,
    ) -> BoxFuture<'static, ()> {
        self.listen(method, handler)
    }
    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        let result = self.initialize_result();
        async move { Ok(result) }.boxed()
    }
    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.open()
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
        self.0.drained.succeed(());
        // Like the real runtime: returns once the adapter has handled every event sent so far.
        let acknowledge = AcpDeferred::new();
        let subscribed = lock(&self.0.event_stream).is_none();
        let sent = subscribed
            && self
                .0
                .events
                .unbounded_send(AcpSessionRuntimeEvent::EventStreamBarrier {
                    acknowledge: acknowledge.clone(),
                })
                .is_ok();
        async move {
            if sent {
                acknowledge.wait().await;
            }
        }
        .boxed()
    }
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        let mode = |id: &str, name: &str| AcpSessionMode {
            id: id.to_owned(),
            name: name.to_owned(),
            description: None,
        };
        let state = AcpSessionModeState {
            current_mode_id: self.current_mode(),
            available_modes: vec![
                mode("default", "Default"),
                mode("auto_edit", "Auto edit"),
                mode("yolo", "YOLO"),
            ],
        };
        async move { Some(state) }.boxed()
    }
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        let options = self.config_options_now();
        async move { options }.boxed()
    }
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        let agent = self.clone();
        let mut receiver = self.0.config_options.subscribe();
        receiver.mark_changed();
        futures::stream::unfold((agent, receiver), |(agent, mut receiver)| async move {
            receiver.changed().await.ok()?;
            let options = receiver.borrow_and_update().clone();
            Some((options, (agent, receiver)))
        })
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
        self.open()
    }
    fn resume_session(
        &self,
        _session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.open()
    }
    fn fork_session(
        &self,
        _session_id: &str,
        _options: AcpSessionActivationOptions,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        panic!("no Antigravity case forks a session")
    }
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        async { Ok(json!({})) }.boxed()
    }
    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.0.prompts).push(payload["prompt"].clone());
        match &self.0.script.prompt {
            Some(prompt) => prompt(self.clone(), payload, options),
            None => {
                if let Some(dispatched) = options.dispatched {
                    dispatched.succeed(());
                }
                async { end_turn() }.boxed()
            }
        }
    }
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        self.0.cancels.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }.boxed()
    }
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        Some(async { Ok(()) }.boxed())
    }
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        lock(&self.0.modes_set).push(mode_id.to_owned());
        self.write_config("mode", mode_id);
        async { Ok(json!({})) }.boxed()
    }
    fn set_session_model(
        &self,
        model_id: &str,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.write_config("model", model_id);
        async { Ok(json!({})) }.boxed()
    }
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        self.write_config("model", model);
        async { Ok(()) }.boxed()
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
        let options = self.config_options_now();
        async move { Ok(json!({ "configOptions": options })) }.boxed()
    }
    fn dispose(&self) -> BoxFuture<'static, ()> {
        async {}.boxed()
    }
}
