#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `makeAcpReplayRuntime` for the provider adapters' tests: an agent that follows the entries of a
//! TypeScript replay transcript, and an [`AcpRuntime`] over it that writes what `AcpSessionRuntime`
//! writes. Every frame the script does not expect fails the test, and so does one left unused.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::acp_runtime::*;
use super::acp_session_runtime_options::{AcpSessionRuntimeLayer, AcpSessionRuntimeOptions};
use super::acp_session_scope::lock;
use super::acp_session_test_support::{
    RecordingRuntime, TestHost, TestIds, open_session_input, turn_input,
};
use super::make_acp_adapter_v2::AcpAdapterV2Services;
use super::node_status::AcpDeferred;
use super::{AcpAdapterV2RuntimeInput, AcpClientInfo};
use crate::acp_session_config::{
    AcpSessionModeState, collect_session_config_option_values, find_session_config_option,
    parse_session_mode_state,
};
use crate::acp_session_update::AcpParsedSessionEvent;
use crate::provider_acp::server_client_terminals::AcpClientTerminalsServices;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2TurnInput,
};
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2EventStream, ProviderAdapterV2SessionRuntime,
};
use crate::provider_core::server_provider_host::ProviderHostPaths;
use crate::provider_options::{ModelSelection, OptionValue};
use crate::server_acp_session_router::{AcpError, AcpRequestContext};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_acp_session_runtime::events::update_mode_state;
use crate::server_mcp_provider_sessions::{McpProviderSessions, make as make_mcp_sessions};

pub const WORKSPACE: &str = "/work";

pub type WireInput = AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>;

/// A runtime input of a new session in [`WORKSPACE`].
pub fn wire_input() -> WireInput {
    let input = turn_input();
    AcpAdapterV2RuntimeInput {
        cwd: WORKSPACE.to_owned(),
        runtime_policy: input.runtime_policy,
        model_selection: input.model_selection,
        extra_roots: None,
        mcp_servers: vec![],
        acp_mcp_servers: None,
        http_mcp_servers: None,
        process_environment: None,
        shared_processes: None,
        resume_session_id: None,
        interrupt_prompt_on_cancel: None,
        session_meta: None,
        client_capabilities: None,
        client_info: AcpClientInfo {
            name: "t3-code".to_owned(),
            title: None,
            version: "0.0.0".to_owned(),
        },
        request_logger: None,
        protocol_logging: Default::default(),
        on_termination: Arc::new(|_| std::future::ready(()).boxed()),
        on_outgoing_response_failure: None,
        on_outgoing_response: None,
        on_incoming_request: None,
        agent_scope_thread_id: None,
    }
}

/// `outbound`; `"<any>"` stands for any params.
pub fn outbound(method: &str, params: Value) -> Value {
    json!({
        "type": "expect_outbound",
        "label": method,
        "frame": { "kind": "request", "method": method, "params": params },
    })
}

/// `answer`.
pub fn answer(method: &str, result: Value) -> Value {
    json!({
        "type": "emit_inbound",
        "label": format!("{method}.result"),
        "frame": { "kind": "response", "method": method, "result": result },
    })
}

/// `makeProviderReplayGate`: holds the first frame of each label until the test releases it.
#[derive(Clone, Default)]
pub struct WireGate(Arc<HashMap<String, (AcpDeferred, AcpDeferred)>>);

impl WireGate {
    pub fn new(labels: &[&str]) -> Self {
        Self(Arc::new(
            labels
                .iter()
                .map(|label| ((*label).to_owned(), Default::default()))
                .collect(),
        ))
    }

    pub fn release(&self, label: &str) {
        self.0[label].1.succeed(());
    }

    pub async fn wait_for_reached(&self, label: &str) {
        soon(self.0[label].0.wait()).await;
    }

    async fn hold(&self, label: &str) {
        if let Some((reached, released)) = self.0.get(label) {
            reached.succeed(());
            released.wait().await;
        }
    }
}

struct Outbound {
    method: String,
    params: Value,
    answer: Option<oneshot::Sender<Result<Value, AcpError>>>,
}

#[derive(Default)]
struct WireState {
    session_id: String,
    initialize_result: Value,
    mode_state: Option<AcpSessionModeState>,
    started: Option<AcpSessionRuntimeStartResult>,
}

struct WireShared {
    script: Mutex<VecDeque<Value>>,
    failures: Mutex<Vec<String>>,
    handlers: Arc<RecordingRuntime>,
    state: Mutex<WireState>,
    config_options: watch::Sender<Vec<Value>>,
    gate: WireGate,
    cancel_sent: AcpDeferred,
    ended: AcpDeferred,
    events: mpsc::UnboundedSender<AcpSessionRuntimeEvent>,
    events_receiver: Mutex<Option<mpsc::UnboundedReceiver<AcpSessionRuntimeEvent>>>,
}

/// The runtime of one scripted agent process.
pub struct WireRuntime {
    shared: Arc<WireShared>,
    /// The ones of `shared`.
    handlers: Arc<RecordingRuntime>,
    outbound: mpsc::UnboundedSender<Outbound>,
    cwd: String,
    resume_session_id: Option<String>,
    session_meta: Option<super::AcpSessionMetaFn>,
    initialize_params: Value,
}

fn matches(expected: &Value, actual: Option<&Value>) -> bool {
    match (expected, actual) {
        (Value::String(text), _) if text == "<any>" => true,
        (Value::String(text), Some(Value::String(actual))) if text == "<workspace>" => {
            actual == WORKSPACE
        }
        (Value::Object(expected), Some(Value::Object(actual))) => {
            expected
                .iter()
                .all(|(key, value)| matches(value, actual.get(key)))
                && actual.keys().all(|key| expected.contains_key(key))
        }
        (Value::Array(expected), Some(Value::Array(actual))) => {
            expected.len() == actual.len()
                && expected
                    .iter()
                    .zip(actual)
                    .all(|(expected, actual)| matches(expected, Some(actual)))
        }
        (expected, actual) => Some(expected) == actual,
    }
}

fn wire_error(error: &Value) -> AcpError {
    AcpError {
        code: error["code"].as_i64().unwrap(),
        data: error.get("data").cloned(),
        ..AcpError::invalid_params(error["message"].as_str().unwrap())
    }
}

impl WireShared {
    fn fail(&self, failure: String) {
        lock(&self.failures).push(failure);
    }

    /// What `AcpSessionRuntime` keeps of a session setup.
    fn adopt(&self, session_id: &str, setup: &Value) {
        {
            let mut state = lock(&self.state);
            session_id.clone_into(&mut state.session_id);
            state.mode_state = parse_session_mode_state(setup);
        }
        self.set_config_options(setup);
    }

    fn set_config_options(&self, holder: &Value) {
        if let Some(mode_state) = parse_session_mode_state(holder) {
            lock(&self.state).mode_state = Some(mode_state);
        }
        self.config_options.send_replace(
            holder["configOptions"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
    }

    /// An agent that leaves its mode itself changes the mode option too.
    fn set_current_mode(&self, mode_id: &str) {
        if let Some(state) = &mut lock(&self.state).mode_state {
            update_mode_state(state, mode_id);
        }
        self.config_options.send_modify(|options| {
            for option in options {
                if option["category"] == "mode" {
                    option["currentValue"] = json!(mode_id);
                }
            }
        });
    }

    async fn notify(&self, params: &Value) {
        let update = &params["update"];
        if update["sessionUpdate"] == "config_option_update" {
            self.set_config_options(update);
        }
        if update["sessionUpdate"] == "current_mode_update" {
            self.set_current_mode(update["currentModeId"].as_str().unwrap());
        }
        if let Some(handler) = self.handlers.update_handler() {
            handler(params.clone()).await.unwrap();
        }
    }

    async fn request(self: Arc<Self>, method: String, params: Value, expected: Value) {
        let core = match method.as_str() {
            "session/request_permission" => Some("handle_request_permission"),
            "elicitation/create" => Some("handle_elicitation"),
            _ => None,
        };
        let handler = match core {
            Some(name) => lock(&self.handlers.request_handlers).get(name).cloned(),
            None => lock(&self.handlers.ext_request_handlers)
                .get(&method)
                .cloned(),
        };
        let handler = handler.unwrap_or_else(|| panic!("no handler for {method}"));
        let context = AcpRequestContext {
            request_id: "transport".to_owned(),
            method: method.clone(),
        };
        let result = handler(params, context).await;
        let responded = lock(&self.handlers.on_outgoing_response).clone();
        if let Some(responded) = responded {
            responded("transport".to_owned()).await;
        }
        if result.as_ref().ok() != Some(&expected) {
            self.fail(format!("{method} was answered {result:?}, not {expected}"));
        }
    }

    /// Follows the script until it ends or the runtime is disposed.
    async fn play(self: Arc<Self>, mut received: mpsc::UnboundedReceiver<Outbound>) {
        let mut open: HashMap<String, VecDeque<oneshot::Sender<Result<Value, AcpError>>>> =
            HashMap::new();
        loop {
            let entry = lock(&self.script).front().cloned();
            let Some(entry) = entry else { break };
            let (label, frame) = (entry["label"].as_str().unwrap(), &entry["frame"]);
            let method = frame["method"].as_str().unwrap().to_owned();
            if entry["type"] == "expect_outbound" {
                let Some(sent) = received.recv().await else {
                    return;
                };
                if sent.method != method || !matches(&frame["params"], Some(&sent.params)) {
                    self.fail(format!(
                        "expected {method} {}, got {} {}",
                        frame["params"], sent.method, sent.params
                    ));
                    return;
                }
                if let Some(answer) = sent.answer {
                    open.entry(method).or_default().push_back(answer);
                }
                lock(&self.script).pop_front();
                continue;
            }
            self.gate.hold(label).await;
            lock(&self.script).pop_front();
            match frame["kind"].as_str().unwrap() {
                "notification" if method == "session/update" => {
                    self.notify(&frame["params"]).await;
                }
                "notification" => {
                    let handler = lock(&self.handlers.ext_notification_handlers)
                        .get(&method)
                        .cloned();
                    if let Some(handler) = handler {
                        handler(frame["params"].clone()).await.unwrap();
                    }
                }
                "request" => {
                    let expected = lock(&self.script).pop_front().unwrap();
                    assert_eq!(expected["type"], "expect_outbound");
                    let expected = expected["frame"]["result"].clone();
                    Arc::clone(&self)
                        .request(method, frame["params"].clone(), expected)
                        .await;
                }
                _ => {
                    let result = match frame.get("error") {
                        Some(error) => Err(wire_error(error)),
                        None => Ok(frame["result"].clone()),
                    };
                    // Before the caller resumes, so that a later update stays the newer one.
                    if let (Ok(result), "session/set_config_option") = (&result, method.as_str()) {
                        self.set_config_options(result);
                    }
                    let answer = open.get_mut(&method).and_then(VecDeque::pop_front);
                    let _ = answer.expect("an answer without a request").send(result);
                }
            }
        }
        while let Some(sent) = received.recv().await {
            self.fail(format!("unscripted {} {}", sent.method, sent.params));
        }
    }
}

/// The error of `validateConfigOptionValue`.
fn invalid_value(option: &Value, value: &str, allowed: &[String]) -> AcpError {
    let id = option["id"].as_str().unwrap();
    AcpError::invalid_params(format!(
        "Invalid value \"{value}\" for session config option \"{id}\": expected one of {}",
        allowed.join(", ")
    ))
}

impl WireRuntime {
    fn write(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        let (sender, receiver) = oneshot::channel();
        let sent = self.outbound.send(Outbound {
            method: method.to_owned(),
            params,
            answer: Some(sender),
        });
        let ended = self.shared.ended.clone();
        async move {
            let closed = || AcpError::transport("The ACP process exited", "exit");
            sent.map_err(|_| closed())?;
            tokio::select! {
                biased;
                answer = receiver => answer.map_err(|_| closed())?,
                () = ended.wait() => Err(closed()),
            }
        }
        .boxed()
    }

    fn session_id(&self) -> String {
        lock(&self.shared.state).session_id.clone()
    }

    fn clone_ref(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            handlers: Arc::clone(&self.handlers),
            outbound: self.outbound.clone(),
            cwd: self.cwd.clone(),
            resume_session_id: self.resume_session_id.clone(),
            session_meta: self.session_meta.clone(),
            initialize_params: self.initialize_params.clone(),
        }
    }

    async fn open(
        self,
        method: &'static str,
        session_id: Option<String>,
    ) -> Result<AcpSessionRuntimeStartResult, AcpError> {
        let initialize_result = lock(&self.shared.state).initialize_result.clone();
        let mut params = Map::new();
        if let Some(session_id) = &session_id {
            params.insert("sessionId".to_owned(), json!(session_id));
        }
        params.insert("cwd".to_owned(), json!(self.cwd));
        params.insert("mcpServers".to_owned(), json!([]));
        let meta = self
            .session_meta
            .as_ref()
            .and_then(|meta| meta(&initialize_result));
        if let Some(meta) = meta {
            params.insert("_meta".to_owned(), Value::Object(meta));
        }
        let setup = self.write(method, Value::Object(params)).await?;
        let session_id = session_id
            .or_else(|| setup["sessionId"].as_str().map(str::to_owned))
            .unwrap();
        self.shared.adopt(&session_id, &setup);
        Ok(AcpSessionRuntimeStartResult {
            session_id,
            initialize_result,
            session_setup_result: setup,
        })
    }
}

impl AcpRuntime for WireRuntime {
    forward_acp_handlers!(handlers);

    fn initialize(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        let (runtime, params) = (self.clone_ref(), self.initialize_params.clone());
        async move {
            let result = runtime.write("initialize", params).await?;
            lock(&runtime.shared.state).initialize_result = result.clone();
            Ok(result)
        }
        .boxed()
    }
    fn start(&self) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        let runtime = self.clone_ref();
        async move {
            // A started runtime answers what it started with.
            let started = lock(&runtime.shared.state).started.clone();
            if let Some(started) = started {
                return Ok(started);
            }
            runtime.initialize().await?;
            let resume = runtime.resume_session_id.clone();
            let method = if resume.is_some() {
                "session/load"
            } else {
                "session/new"
            };
            let shared = Arc::clone(&runtime.shared);
            let started = runtime.open(method, resume).await?;
            lock(&shared.state).started = Some(started.clone());
            Ok(started)
        }
        .boxed()
    }
    fn shared_process_key(&self) -> Option<String> {
        None
    }
    fn get_events(&self) -> BoxStream<'static, AcpSessionRuntimeEvent> {
        let receiver = lock(&self.shared.events_receiver).take();
        let receiver = receiver.expect("the events of a runtime are read once");
        futures::stream::unfold(receiver, |mut receiver| async move {
            let event = receiver.recv().await?;
            Some((event, receiver))
        })
        .chain(futures::stream::pending())
        .boxed()
    }
    fn drain_events(&self) -> BoxFuture<'static, ()> {
        std::future::ready(()).boxed()
    }
    fn get_mode_state(&self) -> BoxFuture<'static, Option<AcpSessionModeState>> {
        let shared = Arc::clone(&self.shared);
        async move {
            shared.gate.hold("get_mode_state").await;
            lock(&shared.state).mode_state.clone()
        }
        .boxed()
    }
    fn get_config_options(&self) -> BoxFuture<'static, Vec<Value>> {
        std::future::ready(self.shared.config_options.borrow().clone()).boxed()
    }
    fn config_option_changes(&self) -> BoxStream<'static, Vec<Value>> {
        let shared = Arc::clone(&self.shared);
        let mut receiver = shared.config_options.subscribe();
        receiver.mark_changed();
        futures::stream::unfold((shared, receiver), |(shared, mut receiver)| async move {
            receiver.changed().await.ok()?;
            let options = receiver.borrow_and_update().clone();
            Some((options, (shared, receiver)))
        })
        .boxed()
    }
    fn request(&self, method: &str, params: Value) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.write(method, params)
    }
    fn load_session(
        &self,
        session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.clone_ref()
            .open("session/load", Some(session_id.to_owned()))
            .boxed()
    }
    fn resume_session(
        &self,
        session_id: &str,
        _options: AcpSessionActivationOptions,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        self.clone_ref()
            .open("session/resume", Some(session_id.to_owned()))
            .boxed()
    }
    fn fork_session(
        &self,
        _session_id: &str,
        _options: AcpSessionActivationOptions,
        _meta: Option<Value>,
    ) -> BoxFuture<'static, Result<AcpSessionRuntimeStartResult, AcpError>> {
        panic!("no scripted test forks a session")
    }
    fn close_session(&self) -> BoxFuture<'static, Result<Value, AcpError>> {
        self.write("session/close", json!({ "sessionId": self.session_id() }))
    }
    fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let mut params = Map::from_iter([("sessionId".to_owned(), json!(self.session_id()))]);
        params.extend(payload.as_object().unwrap().clone());
        let params = Value::Object(params);
        lock(&self.handlers.sent).push(("prompt", params.clone()));
        let answer = self.write("session/prompt", params);
        if let Some(dispatched) = options.dispatched {
            dispatched.succeed(());
        }
        answer
    }
    fn cancel(&self) -> BoxFuture<'static, Result<(), AcpError>> {
        let sent = self.outbound.send(Outbound {
            method: "session/cancel".to_owned(),
            params: json!({ "sessionId": self.session_id() }),
            answer: None,
        });
        self.shared.cancel_sent.succeed(());
        std::future::ready(sent.map_err(|_| AcpError::transport("The ACP process exited", "exit")))
            .boxed()
    }
    fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        self.shared.ended.succeed(());
        Some(std::future::ready(Ok(())).boxed())
    }
    fn set_mode(&self, mode_id: &str) -> BoxFuture<'static, Result<Value, AcpError>> {
        let (runtime, mode_id) = (self.clone_ref(), mode_id.to_owned());
        async move {
            let mode_state = runtime.get_mode_state().await;
            if mode_state.is_some_and(|state| state.current_mode_id == mode_id) {
                return Ok(json!({}));
            }
            let options = runtime.get_config_options().await;
            let option = options
                .iter()
                .find(|option| option["category"] == "mode" && option["type"] == "select");
            let id = option.expect("the scripted agents list a mode option")["id"]
                .as_str()
                .unwrap();
            let response = runtime
                .set_config_option(
                    id,
                    OptionValue::String(mode_id.clone()),
                    AcpSetConfigOptionOptions::default(),
                )
                .await?;
            let reported = parse_session_mode_state(&response);
            if let Some(state) = &mut lock(&runtime.shared.state).mode_state {
                state.current_mode_id = reported.map_or(mode_id, |state| state.current_mode_id);
            }
            Ok(json!({}))
        }
        .boxed()
    }
    fn set_session_model(
        &self,
        model_id: &str,
        meta: Option<Value>,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let mut params = json!({ "sessionId": self.session_id(), "modelId": model_id });
        if let Some(meta) = meta {
            params["_meta"] = meta;
        }
        self.write("session/set_model", params)
    }
    fn set_model(&self, model: &str) -> BoxFuture<'static, Result<(), AcpError>> {
        let options = self.shared.config_options.borrow().clone();
        let id = options
            .iter()
            .find(|option| option["category"] == "model")
            .and_then(|option| option["id"].as_str())
            .unwrap_or("model");
        let write = self.set_config_option(
            id,
            OptionValue::String(model.to_owned()),
            AcpSetConfigOptionOptions::default(),
        );
        async move { write.await.map(|_| ()) }.boxed()
    }
    fn set_config_option(
        &self,
        config_id: &str,
        value: OptionValue,
        options: AcpSetConfigOptionOptions,
    ) -> BoxFuture<'static, Result<Value, AcpError>> {
        let OptionValue::String(value) = value else {
            panic!("the scripted agents have select options only");
        };
        let current = self.shared.config_options.borrow().clone();
        if let Some(option) = find_session_config_option(Some(&json!(current)), config_id) {
            let allowed = collect_session_config_option_values(option);
            if !options.allow_unlisted_value && !allowed.contains(&value) {
                return std::future::ready(Err(invalid_value(option, &value, &allowed))).boxed();
            }
            if !options.resend_current_value && option["currentValue"] == value.as_str() {
                return std::future::ready(Ok(json!({ "configOptions": current }))).boxed();
            }
        }
        self.write(
            "session/set_config_option",
            json!({ "sessionId": self.session_id(), "configId": config_id, "value": value }),
        )
    }
    fn dispose(&self) -> BoxFuture<'static, ()> {
        self.shared.ended.succeed(());
        std::future::ready(()).boxed()
    }
}

/// `makeAcpReplayRuntime` with its transcript, for one agent process.
#[derive(Clone)]
pub struct WireScript {
    entries: Vec<Value>,
    gate: WireGate,
    /// Completed once the runtime wrote a `session/cancel`.
    pub cancel_sent: AcpDeferred,
    shared: Arc<Mutex<Option<Arc<WireShared>>>>,
}

impl WireScript {
    pub fn new(entries: Vec<Value>) -> Self {
        Self::gated(entries, WireGate::default())
    }

    pub fn gated(entries: Vec<Value>, gate: WireGate) -> Self {
        Self {
            entries,
            gate,
            cancel_sent: AcpDeferred::new(),
            shared: Arc::default(),
        }
    }

    pub fn runtime(&self, input: WireInput) -> Arc<WireRuntime> {
        let handlers = Arc::new(RecordingRuntime::default());
        lock(&handlers.on_outgoing_response).clone_from(&input.on_outgoing_response);
        let (events, events_receiver) = mpsc::unbounded_channel();
        let shared = Arc::new(WireShared {
            script: Mutex::new(self.entries.clone().into()),
            failures: Mutex::default(),
            handlers: Arc::clone(&handlers),
            state: Mutex::default(),
            config_options: watch::Sender::new(Vec::new()),
            gate: self.gate.clone(),
            cancel_sent: self.cancel_sent.clone(),
            ended: AcpDeferred::new(),
            events,
            events_receiver: Mutex::new(Some(events_receiver)),
        });
        let previous = lock(&self.shared).replace(Arc::clone(&shared));
        assert!(previous.is_none(), "a transcript starts one agent process");
        let (outbound, received) = mpsc::unbounded_channel();
        tokio::spawn(Arc::clone(&shared).play(received));
        Arc::new(WireRuntime {
            shared,
            handlers,
            outbound,
            cwd: input.cwd,
            resume_session_id: input.resume_session_id,
            session_meta: input.session_meta,
            initialize_params: json!({
                "protocolVersion": 2,
                "clientCapabilities": input.client_capabilities,
                "clientInfo": input.client_info,
            }),
        })
    }

    /// The `AcpSessionRuntime.layer` a driver launches its CLI with, over this agent.
    pub fn layer(&self) -> AcpSessionRuntimeLayer {
        let agent = self.clone();
        Arc::new(move |options: AcpSessionRuntimeOptions| {
            let runtime = agent.runtime(AcpAdapterV2RuntimeInput {
                cwd: options.cwd,
                resume_session_id: options.resume_session_id,
                session_meta: options.session_meta,
                client_capabilities: options.client_capabilities,
                client_info: options.client_info,
                on_outgoing_response: options.on_outgoing_response,
                ..wire_input()
            });
            std::future::ready(Ok(runtime as AcpRuntimeRef)).boxed()
        })
    }

    fn started(&self) -> Arc<WireShared> {
        lock(&self.shared).clone().expect("no agent was started")
    }

    /// The params of every prompt sent so far.
    pub fn prompts(&self) -> Vec<Value> {
        let shared = self.started();
        let sent = lock(&shared.handlers.sent);
        sent.iter().map(|(_, params)| params.clone()).collect()
    }

    /// `adoptLateSessionLoad`: the answer to `session/load` comes after its replay went idle.
    pub fn adopt_late_setup(&self, setup: &Value) {
        let shared = self.started();
        let session_id = lock(&shared.state).session_id.clone();
        shared.adopt(&session_id, setup);
        let initialize_result = lock(&shared.state).initialize_result.clone();
        for event in [
            AcpSessionRuntimeEvent::Parsed(AcpParsedSessionEvent::ConfigOptionsUpdated {
                config_options: setup["configOptions"].clone(),
                raw_payload: Value::Null,
            }),
            AcpSessionRuntimeEvent::SessionSetupAdopted {
                result: AcpSessionRuntimeStartResult {
                    session_id,
                    initialize_result,
                    session_setup_result: setup.clone(),
                },
            },
        ] {
            shared.events.send(event).unwrap();
        }
    }

    /// `makeAcpReplayCompletenessAssertion`.
    pub async fn assert_complete(&self) {
        let shared = self.started();
        for _ in 0..500 {
            if lock(&shared.script).is_empty() || !lock(&shared.failures).is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        settle().await;
        assert_eq!(*lock(&shared.failures), Vec::<String>::new());
        let left: Vec<String> = lock(&shared.script)
            .iter()
            .map(|entry| entry["label"].to_string())
            .collect();
        assert_eq!(left, Vec::<String>::new(), "unused frames");
    }
}

/// Fails a test that would hang.
pub async fn soon<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("the session did not get there")
}

pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// The services `makeAcpAdapterV2` reads, on a clock moved by hand.
pub struct WireServices {
    pub host: Arc<TestHost>,
    pub mcp_sessions: McpProviderSessions,
    pub services: AcpAdapterV2Services,
    state_dir: tempfile::TempDir,
}

struct NoPool;

impl AcpSharedProcessPool for NoPool {
    fn can_join(&self, _key: &str, _cwd: &str) -> bool {
        false
    }
}

impl WireServices {
    pub fn make() -> Self {
        let host = Arc::new(TestHost::default());
        let mcp_sessions = make_mcp_sessions();
        let state_dir = tempfile::tempdir().unwrap();
        let path = state_dir.path().to_string_lossy().into_owned();
        let services = AcpAdapterV2Services {
            host: host.clone(),
            paths: ProviderHostPaths {
                cwd: path.clone(),
                base_dir: path.clone(),
                state_dir: path.clone(),
                provider_status_cache_dir: path.clone(),
                attachments_dir: path,
            },
            id_allocator: Arc::new(TestIds),
            mcp_sessions: mcp_sessions.clone(),
            client_terminals: AcpClientTerminalsServices::live(),
            make_shared_process_pool: Arc::new(|_| Arc::new(NoPool)),
        };
        Self {
            host,
            mcp_sessions,
            services,
            state_dir,
        }
    }

    /// `TestClock.adjust`: every sleeper on the way wakes at its own time.
    pub async fn advance(&self, duration: Duration) {
        let mut left = duration;
        settle().await;
        while !left.is_zero() {
            let step = self.host.next_wake().map_or(left, |wake| wake.min(left));
            self.host.advance(step);
            left -= step;
            settle().await;
        }
    }
}

/// One open session of `adapter`.
pub struct WireSession {
    pub runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    events: ProviderAdapterV2EventStream,
    pub provider_thread: Value,
    runtime_policy: Value,
    thread_id: String,
}

pub fn selection(model: &str, options: &[(&str, &str)]) -> ModelSelection {
    let options: Vec<Value> = options
        .iter()
        .map(|(id, value)| json!({ "id": id, "value": value }))
        .collect();
    let mut selection = json!({ "instanceId": "instance", "model": model });
    if !options.is_empty() {
        selection["options"] = json!(options);
    }
    serde_json::from_value(selection).unwrap()
}

static THREADS: AtomicU64 = AtomicU64::new(1);

impl WireSession {
    /// A session in the folder [`WORKSPACE`].
    pub async fn open(
        adapter: &dyn ProviderAdapterV2,
        runtime_mode: &str,
        model_selection: ModelSelection,
        load_session_id: Option<&str>,
    ) -> Result<Self, ProviderAdapterV2Error> {
        Self::open_in(
            adapter,
            json!(WORKSPACE),
            runtime_mode,
            model_selection,
            load_session_id,
        )
        .await
    }

    pub async fn open_in(
        adapter: &dyn ProviderAdapterV2,
        cwd: Value,
        runtime_mode: &str,
        model_selection: ModelSelection,
        load_session_id: Option<&str>,
    ) -> Result<Self, ProviderAdapterV2Error> {
        let runtime_policy =
            json!({ "runtimeMode": runtime_mode, "interactionMode": "default", "cwd": cwd });
        Self::open_with(adapter, runtime_policy, model_selection, load_session_id).await
    }

    /// `runtime_policy` is also the one of every [`turn`](Self::turn).
    pub async fn open_with(
        adapter: &dyn ProviderAdapterV2,
        runtime_policy: Value,
        model_selection: ModelSelection,
        load_session_id: Option<&str>,
    ) -> Result<Self, ProviderAdapterV2Error> {
        let thread_id = format!("thread-{}", THREADS.fetch_add(1, Ordering::Relaxed));
        let policy = serde_json::from_value(runtime_policy.clone()).unwrap();
        let runtime = soon(adapter.open_session(ProviderAdapterV2OpenSessionInput {
            thread_id: thread_id.clone(),
            initial_native_thread_id: load_session_id.map(str::to_owned),
            model_selection: model_selection.clone(),
            runtime_policy: policy,
            ..open_session_input()
        }))
        .await?;
        let events = runtime.events();
        let provider_thread = soon(runtime.ensure_thread(ProviderAdapterV2EnsureThreadInput {
            thread_id: thread_id.clone(),
            title: None,
            model_selection,
            runtime_policy: serde_json::from_value(runtime_policy.clone()).unwrap(),
            provider_session_id: None,
            existing_provider_thread: None,
            force_new_native_thread: None,
        }))
        .await?;
        Ok(Self {
            runtime,
            events,
            provider_thread,
            runtime_policy,
            thread_id,
        })
    }

    pub fn thread_id(&self) -> &str {
        &self.thread_id
    }

    pub fn turn(&self, ordinal: u64, selection: ModelSelection) -> ProviderAdapterV2TurnInput {
        let mut input = json!(turn_input());
        input["threadId"] = json!(self.thread_id);
        input["appThread"]["id"] = json!(self.thread_id);
        input["runId"] = json!(format!("run-{ordinal}"));
        input["attemptId"] = json!(format!("attempt-{ordinal}"));
        input["rootNodeId"] = json!(format!("node-{ordinal}"));
        input["message"]["messageId"] = json!(format!("message-{ordinal}"));
        input["message"]["text"] = json!("Say hello");
        input["providerThread"] = self.provider_thread.clone();
        input["runOrdinal"] = json!(ordinal);
        input["providerTurnOrdinal"] = json!(ordinal);
        input["modelSelection"] = json!(selection);
        input["runtimePolicy"] = self.runtime_policy.clone();
        serde_json::from_value(input).unwrap()
    }

    pub async fn start(&self, ordinal: u64, selection: ModelSelection) {
        soon(self.runtime.start_turn(self.turn(ordinal, selection)))
            .await
            .unwrap();
    }

    pub async fn next(&mut self) -> Value {
        let event = soon(self.events.next()).await.unwrap().unwrap();
        serde_json::to_value(event).unwrap()
    }

    pub async fn until(&mut self, matches: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            seen.push(self.next().await);
            if seen.last().is_some_and(&matches) {
                return seen;
            }
        }
    }

    /// Accepts the next approval the session asks for; the events up to it.
    pub async fn accept_approval(&mut self) -> Vec<Value> {
        let seen = self
            .until(|event| {
                event["type"] == "runtime_request.updated"
                    && event["runtimeRequest"]["status"] == "pending"
            })
            .await;
        let request_id = &seen.last().unwrap()["runtimeRequest"]["id"];
        let response = json!({ "requestId": request_id, "decision": "accept" });
        soon(
            self.runtime
                .respond_to_runtime_request(serde_json::from_value(response).unwrap()),
        )
        .await
        .unwrap();
        seen
    }

    /// `collectTurn`.
    pub async fn collect_turn(&mut self) -> Vec<Value> {
        self.until(|event| event["type"] == "turn.terminal").await
    }

    /// The events already sent, without waiting for more.
    pub async fn sent_events(&mut self) -> Vec<Value> {
        settle().await;
        let mut seen = Vec::new();
        while let Some(Some(event)) = self.events.next().now_or_never() {
            seen.push(serde_json::to_value(event.unwrap()).unwrap());
        }
        seen
    }

    pub fn interrupt(&self, provider_turn_id: &str) -> ProviderAdapterV2InterruptInput {
        ProviderAdapterV2InterruptInput {
            provider_thread: self.provider_thread.clone(),
            provider_turn_id: provider_turn_id.to_owned(),
            request_runtime_restart: None,
        }
    }

    /// Closes the session, as the end of the TypeScript scope does.
    pub async fn close(self, script: &WireScript) {
        drop((self.runtime, self.events));
        script.assert_complete().await;
    }
}

/// The last state of the turn items of one type.
pub fn last_item<'a>(events: &'a [Value], kind: &str) -> &'a Value {
    events
        .iter()
        .rev()
        .filter(|event| event["type"] == "turn_item.updated")
        .map(|event| &event["turnItem"])
        .find(|item| item["type"] == kind)
        .unwrap_or_else(|| panic!("no {kind} item"))
}

/// The provider turn as its last update left it.
pub fn last_turn(events: &[Value]) -> &Value {
    let updated = events
        .iter()
        .rfind(|event| event["type"] == "provider_turn.updated");
    &updated.unwrap()["providerTurn"]
}

fn update(session_id: &str, update: Value) -> Value {
    json!({
        "type": "emit_inbound",
        "label": update["sessionUpdate"],
        "frame": {
            "kind": "notification",
            "method": "session/update",
            "params": { "sessionId": session_id, "update": update },
        },
    })
}

/// A prompt whose command the user approves, then one the agent refuses with `error`.
pub fn whole_turn_frames(session_id: &str, error: &Value) -> Vec<Value> {
    let tool = json!({
        "toolCallId": "call-1",
        "title": "Terminal",
        "kind": "execute",
        "status": "pending",
        "rawInput": { "command": "echo hello" },
    });
    let mut started = tool.clone();
    started["sessionUpdate"] = json!("tool_call");
    let mut refused = answer("session/prompt", Value::Null);
    refused["frame"] = json!({ "kind": "response", "method": "session/prompt", "error": error });
    vec![
        outbound("session/prompt", json!("<any>")),
        update(session_id, started),
        json!({
            "type": "emit_inbound",
            "label": "session/request_permission",
            "frame": {
                "kind": "request",
                "method": "session/request_permission",
                "params": {
                    "sessionId": session_id,
                    "toolCall": tool,
                    "options": [
                        { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" },
                    ],
                },
            },
        }),
        json!({
            "type": "expect_outbound",
            "label": "session/request_permission.result",
            "frame": {
                "kind": "response",
                "method": "session/request_permission",
                "result": { "outcome": { "outcome": "selected", "optionId": "allow-once" } },
            },
        }),
        update(
            session_id,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call-1",
                "status": "completed",
                "content": [
                    { "type": "content", "content": { "type": "text", "text": "hello" } },
                ],
            }),
        ),
        update(
            session_id,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Done." },
            }),
        ),
        update(
            session_id,
            json!({ "sessionUpdate": "usage_update", "used": 2500, "size": 10000 }),
        ),
        answer("session/prompt", json!({ "stopReason": "end_turn" })),
        outbound("session/prompt", json!("<any>")),
        refused,
    ]
}

/// Runs [`whole_turn_frames`] through `adapter` and gives the failure of the refused prompt.
pub async fn run_whole_turn(
    adapter: &dyn ProviderAdapterV2,
    script: &WireScript,
    model: &str,
) -> Value {
    let mut session = WireSession::open(adapter, "approval-required", selection(model, &[]), None)
        .await
        .unwrap();
    session.start(1, selection(model, &[])).await;
    let mut events = session.accept_approval().await;
    events.extend(session.collect_turn().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    let command = last_item(&events, "command_execution");
    assert_eq!(command["status"], "completed");
    assert_eq!(command["input"], "echo hello");
    // The orchestrator settles the row of an answered approval.
    assert_eq!(
        last_item(&events, "approval_request")["requestKind"],
        "command"
    );
    assert_eq!(last_item(&events, "assistant_message")["text"], "Done.");
    let context = events
        .iter()
        .filter(|event| event["type"] == "provider_thread.updated")
        .map(|event| &event["providerThread"]["contextUsage"])
        .rfind(|usage| !usage.is_null())
        .unwrap();
    assert_eq!(*context, json!({ "usedTokens": 2500, "maxTokens": 10000 }));
    // These agents report no tokens per turn.
    assert_eq!(
        last_turn(&events)["turnTokenUsage"]["usageStatus"],
        "unavailable"
    );

    session.start(2, selection(model, &[])).await;
    let refused = session.collect_turn().await.pop().unwrap();
    assert_eq!(refused["status"], "failed");
    session.close(script).await;
    refused["failure"].clone()
}
