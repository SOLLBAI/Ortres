//! Port of `packages/provider-muse/src/server/adapter.test.ts`. Events are compared as the JSON
//! they are sent as.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::{FutureExt, StreamExt};
use ortres_shared::agent_scope::{AgentScope, AgentScopeCommand, AgentScopeShape};
use pretty_assertions::assert_eq;
use tokio::sync::{mpsc, oneshot};

use super::snapshot::MuseSessionRuntime;
use super::tools_with_native_rows::{
    MUSE_DEFAULT_MODEL, MuseAdapterServices, MuseAdapterV2, MuseProviderHost, make_muse_adapter_v2,
    now_iso, spread,
};
use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireSession, last_item, last_turn, selection,
};
use crate::provider_adapter_input::{
    OrchestrationV2Actor, OrchestrationV2CreationSource, ProviderAdapterV2AppContextEntry,
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2RuntimeWorkspace,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnMessage, ProviderApprovalDecision,
    ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_driver_snapshot_test_support::create_input;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2EventStream, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_core::server_provider_continuation_requests::{DispatchExit, EffectFuture};
use crate::provider_muse::server_driver::create_muse_provider_instance;
use crate::provider_muse::server_driver::driver_tests::driver_env;
use crate::provider_muse::server_usage_limits::ProviderUsageLimitsReport;
use crate::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
use crate::server_mcp_provider_sessions::{self, McpProviderSessions};
use crate::server_mcp_session::McpProviderSessionConfig;

const INSTANCE_ID: &str = "muse_work";
const THREAD_ID: &str = "thread-muse-test";
const MODEL: &str = "muse-spark-1.3-contributor";
/// Only bounds a hanging test.
const HANG: Duration = Duration::from_secs(20);

type Answer = Result<Value, MuseRpcError>;

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn idle_dispatch() -> EffectFuture<DispatchExit> {
    Box::pin(async { Ok(Value::Null) })
}

fn runtime_policy() -> ProviderAdapterV2RuntimePolicy {
    ProviderAdapterV2RuntimePolicy {
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: ProviderInteractionMode::Default,
        cwd: None,
        approval_policy: None,
        sandbox_policy: None,
        max_runtime_mode: None,
        workspace: None,
    }
}

fn model_selection(instance_id: &str) -> ModelSelection {
    ModelSelection {
        instance_id: instance_id.to_owned(),
        model: MODEL.to_owned(),
        options: Some(vec![ProviderOptionSelection {
            id: "reasoningEffort".to_owned(),
            value: OptionValue::String("max".to_owned()),
        }]),
    }
}

fn plain_error(message: &str) -> MuseRpcError {
    MuseRpcError {
        message: message.to_owned(),
        code: None,
        kind: None,
    }
}

fn msp_error(code: i64, message: &str, kind: &str) -> MuseRpcError {
    MuseRpcError {
        message: message.to_owned(),
        code: Some(code),
        kind: Some(kind.to_owned()),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct NativeCall {
    method: String,
    params: Value,
    command_id: Option<String>,
}

impl NativeCall {
    fn command_id(&self) -> &str {
        self.command_id.as_deref().unwrap()
    }
}

enum Queued {
    Ready(Answer),
    Pending(oneshot::Receiver<Answer>),
}

struct FakeMuse {
    id_prefix: String,
    sequence: Mutex<u64>,
    calls: Mutex<Vec<NativeCall>>,
    call_sender: mpsc::UnboundedSender<NativeCall>,
    call_receiver: tokio::sync::Mutex<mpsc::UnboundedReceiver<NativeCall>>,
    session_id: Mutex<String>,
    capabilities: Mutex<Vec<String>>,
    history: Mutex<Vec<Value>>,
    responses: Mutex<HashMap<String, VecDeque<Queued>>>,
    notify: Mutex<Option<MuseNotificationHandler>>,
    on_process_exit: Mutex<Option<OnMuseProcessExit>>,
    connection_closed: watch::Sender<bool>,
    host_exited: watch::Sender<Option<MuseProcessExit>>,
    /// When `close` was first called.
    closing: watch::Sender<Option<Instant>>,
    close_count: Mutex<usize>,
    close_gate: Mutex<Option<watch::Receiver<bool>>>,
}

fn make_fake_muse(id_prefix: &str) -> Arc<FakeMuse> {
    let (call_sender, call_receiver) = mpsc::unbounded_channel();
    Arc::new(FakeMuse {
        id_prefix: id_prefix.to_owned(),
        sequence: Mutex::new(0),
        calls: Mutex::default(),
        call_sender,
        call_receiver: tokio::sync::Mutex::new(call_receiver),
        session_id: Mutex::default(),
        capabilities: Mutex::default(),
        history: Mutex::default(),
        responses: Mutex::default(),
        notify: Mutex::new(None),
        on_process_exit: Mutex::new(None),
        connection_closed: watch::channel(false).0,
        host_exited: watch::channel(None).0,
        closing: watch::channel(None).0,
        close_count: Mutex::new(0),
        close_gate: Mutex::new(None),
    })
}

fn fake_muse() -> Arc<FakeMuse> {
    make_fake_muse("native")
}

async fn wait_true(mut flag: watch::Receiver<bool>) {
    let _ = flag.wait_for(|set| *set).await;
}

fn settle_exit(exited: &watch::Sender<Option<MuseProcessExit>>, code: i64) {
    exited.send_if_modified(|current| {
        let first = current.is_none();
        if first {
            *current = Some(MuseProcessExit {
                code: Some(code),
                signal: None,
            });
        }
        first
    });
}

impl FakeMuse {
    fn respond(&self, call: NativeCall) -> MuseRpcFuture {
        self.calls.lock().unwrap().push(call.clone());
        self.call_sender.send(call.clone()).unwrap();
        let session_id = str_of(&call.params, "sessionId");
        let opens =
            ["session/start", "session/resume", "session/read"].contains(&call.method.as_str());
        if opens {
            *self.session_id.lock().unwrap() = session_id.clone();
        }
        let queued = self
            .responses
            .lock()
            .unwrap()
            .get_mut(&call.method)
            .and_then(VecDeque::pop_front);
        let answer = match queued {
            Some(Queued::Ready(answer)) => answer,
            Some(Queued::Pending(answer)) => {
                return Box::pin(async move { answer.await.unwrap() });
            }
            None => Ok(match call.method.as_str() {
                _ if opens => json!({
                    "session": { "sessionId": session_id, "modelId": MODEL, "activeTurnId": null },
                    "history": { "items": *self.history.lock().unwrap() },
                }),
                "turn/start" => json!({ "turnId": call.command_id }),
                "turn/steer" => json!({ "turnId": call.params["expectedTurnId"] }),
                "session/compact" => json!({ "status": "accepted" }),
                _ => json!({}),
            }),
        };
        Box::pin(async move { answer })
    }

    fn queue_response(&self, method: &str, answer: Answer) {
        self.queue(method, Queued::Ready(answer));
    }

    /// Queues an answer the test gives later.
    fn hold_response(&self, method: &str) -> oneshot::Sender<Answer> {
        let (sender, receiver) = oneshot::channel();
        self.queue(method, Queued::Pending(receiver));
        sender
    }

    fn queue(&self, method: &str, answer: Queued) {
        self.responses
            .lock()
            .unwrap()
            .entry(method.to_owned())
            .or_default()
            .push_back(answer);
    }

    fn emit(&self, method: &str, params: Value) {
        let session_id = self.session_id.lock().unwrap().clone();
        self.emit_host_wide(method, spread(&json!({ "sessionId": session_id }), params));
    }

    fn emit_host_wide(&self, method: &str, params: Value) {
        if let Some(notify) = self.notify.lock().unwrap().as_ref() {
            notify(method.to_owned(), params);
        }
    }

    async fn take_call(&self, method: &str) -> NativeCall {
        within(method, async {
            let mut calls = self.call_receiver.lock().await;
            loop {
                let call = calls.recv().await.unwrap();
                if call.method == method {
                    return call;
                }
            }
        })
        .await
    }

    fn count(&self, method: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|call| call.method == method).count()
    }

    fn first_call(&self, method: &str) -> NativeCall {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .find(|call| call.method == method)
            .cloned()
            .unwrap()
    }

    fn close_count(&self) -> usize {
        *self.close_count.lock().unwrap()
    }

    fn has_exited(&self) -> bool {
        self.host_exited.borrow().is_some()
    }

    async fn wait_exited(&self) {
        within("the host's exit", self.exited()).await;
    }

    fn hold_close(&self) -> watch::Sender<bool> {
        let (gate, held) = watch::channel(false);
        *self.close_gate.lock().unwrap() = Some(held);
        gate
    }

    fn exit_process(&self) {
        let on_exit = self.on_process_exit.lock().unwrap().clone().unwrap();
        on_exit(MuseProcessExit {
            code: Some(1),
            signal: None,
        });
    }

    fn disconnect(&self) {
        self.connection_closed.send_replace(true);
        settle_exit(&self.host_exited, 1);
    }

    fn complete_turn(&self, turn_id: &str) {
        self.emit(
            "turn/completed",
            json!({ "turnId": turn_id, "terminal": "completed" }),
        );
    }
}

impl MuseHost for FakeMuse {
    fn mint_command_id(&self) -> String {
        let mut sequence = self.sequence.lock().unwrap();
        *sequence += 1;
        format!("{}-{sequence}", self.id_prefix)
    }

    fn command(&self, method: &str, params: Value, options: MuseCommandOptions) -> MuseRpcFuture {
        self.respond(NativeCall {
            method: method.to_owned(),
            params,
            command_id: options.command_id,
        })
    }

    fn request(&self, method: &str, params: Value) -> MuseRpcFuture {
        self.respond(NativeCall {
            method: method.to_owned(),
            params,
            command_id: None,
        })
    }

    fn on_notification(&self, handler: MuseNotificationHandler) {
        *self.notify.lock().unwrap() = Some(handler);
    }

    fn on_protocol_error(&self, _handler: MuseProtocolErrorHandler) {}

    fn on_server_request(&self, _handler: MuseServerRequestHandler) {}

    fn closed(&self) -> BoxFuture<'static, ()> {
        Box::pin(wait_true(self.connection_closed.subscribe()))
    }

    fn granted_capabilities(&self) -> Vec<String> {
        self.capabilities.lock().unwrap().clone()
    }

    fn exited(&self) -> BoxFuture<'static, MuseProcessExit> {
        let mut exited = self.host_exited.subscribe();
        Box::pin(async move {
            exited
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|exit| exit.clone())
                .unwrap_or_default()
        })
    }

    fn stderr_tail(&self) -> Vec<String> {
        Vec::new()
    }

    fn close(&self) -> BoxFuture<'static, Result<(), String>> {
        *self.close_count.lock().unwrap() += 1;
        self.closing
            .send_if_modified(|at| at.is_none() && at.replace(Instant::now()).is_none());
        let gate = self.close_gate.lock().unwrap().clone();
        let closed = self.connection_closed.clone();
        let exited = self.host_exited.clone();
        Box::pin(async move {
            if let Some(gate) = gate {
                wait_true(gate).await;
            }
            closed.send_replace(true);
            settle_exit(&exited, 0);
            Ok(())
        })
    }
}

fn str_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

/// A scope whose `stop` runs the test's callback.
struct TestScope {
    unit: &'static str,
    on_stop: Box<dyn Fn(String) + Send + Sync>,
}

impl AgentScopeShape for TestScope {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        _name: String,
        _thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        let unit = Some(self.unit.to_owned());
        Box::pin(async move {
            AgentScopeCommand {
                command,
                args,
                unit,
            }
        })
    }

    fn oom_killed(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        AgentScope.oom_killed(thread_id)
    }

    fn stop(&self, unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        (self.on_stop)(unit);
        Box::pin(async {})
    }

    fn kill(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        AgentScope.kill(thread_id)
    }

    fn clear(&self, thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        AgentScope.clear(thread_id)
    }
}

type HostOptions = Arc<Mutex<Vec<crate::server_sdk::MuseSdkHostOptions>>>;

struct Setup {
    initial_native_thread_id: Option<String>,
    policy: ProviderAdapterV2RuntimePolicy,
    options: MuseAdapterV2Options,
    services: MuseAdapterServices,
    host_options: HostOptions,
    home: tempfile::TempDir,
}

fn setup(fake: &Arc<FakeMuse>) -> Setup {
    setup_with_replacement(fake, fake)
}

fn setup_with_replacement(fake: &Arc<FakeMuse>, replacement: &Arc<FakeMuse>) -> Setup {
    let host_options = HostOptions::default();
    let opened = Arc::clone(&host_options);
    let (first, later) = (Arc::clone(fake), Arc::clone(replacement));
    let create_host: CreateMuseHostFn = Arc::new(move |options, on_process_exit| {
        let mut opened = opened.lock().unwrap();
        let selected = Arc::clone(if opened.is_empty() { &first } else { &later });
        opened.push(options);
        *selected.on_process_exit.lock().unwrap() = Some(on_process_exit);
        Box::pin(async move { Ok(selected as Arc<dyn MuseHost>) })
    });
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_string_lossy().into_owned();
    let provider_host = MuseProviderHost {
        cwd: path.clone(),
        base_dir: path,
        resolve_attachment_path: Arc::new(|_| None),
        resolve_extracted_text_path: None,
    };
    Setup {
        initial_native_thread_id: None,
        policy: runtime_policy(),
        options: MuseAdapterV2Options {
            instance_id: INSTANCE_ID.to_owned(),
            settings: MuseSettings {
                enabled: true,
                binary_path: "muse".to_owned(),
                custom_models: Vec::new(),
            },
            environment: HashMap::from([("PATH".to_owned(), "/fake/bin".to_owned())]),
            model_catalog: None,
            create_host,
            request_timeout_ms: None,
            native_event_logger: None,
            on_usage_limits: None,
            continuation_requests: None,
        },
        services: MuseAdapterServices::new(
            provider_host,
            server_mcp_provider_sessions::make(),
            Arc::new(AgentScope),
        ),
        host_options,
        home,
    }
}

impl Setup {
    /// Where `TestClock` starts, so the resets in these cases stay in the future.
    fn at_epoch(mut self) -> Self {
        self.services.now_ms = Arc::new(|| 0);
        self
    }

    fn resuming(mut self, native_id: &str) -> Self {
        self.initial_native_thread_id = Some(native_id.to_owned());
        self
    }

    fn policy(mut self, policy: ProviderAdapterV2RuntimePolicy) -> Self {
        self.policy = policy;
        self
    }

    fn mcp_sessions(mut self, sessions: &McpProviderSessions) -> Self {
        self.services.mcp_sessions = sessions.clone();
        self
    }

    /// Collects the continuations the adapter offers.
    fn offers(&mut self) -> mpsc::UnboundedReceiver<ProviderContinuationRequest> {
        let (sender, receiver) = mpsc::unbounded_channel();
        self.options.continuation_requests = Some(Arc::new(move |request| {
            let _ = sender.send(request);
            Box::pin(async {})
        }));
        receiver
    }

    fn usage_reports(&mut self) -> Arc<Mutex<Vec<ProviderUsageLimitsReport>>> {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::clone(&reports);
        self.options.on_usage_limits = Some(Arc::new(move |report| {
            received.lock().unwrap().push(report);
            Box::pin(async {})
        }));
        reports
    }

    /// Opens the session without attaching a native one.
    async fn open(self) -> Harness {
        let adapter = make_muse_adapter_v2(self.options, self.services);
        let runtime = within(
            "the session",
            adapter.open_muse_session(ProviderAdapterV2OpenSessionInput {
                thread_id: THREAD_ID.to_owned(),
                provider_session_id: format!("session-{INSTANCE_ID}"),
                model_selection: model_selection(INSTANCE_ID),
                runtime_policy: self.policy.clone(),
                prompt_suggestions: None,
                resume_from_session: None,
                initial_native_thread_id: self.initial_native_thread_id,
                initial_provider_item_identity_version: None,
            }),
        )
        .await
        .unwrap();
        Harness {
            events: runtime.events(),
            adapter,
            runtime,
            policy: self.policy,
            provider_thread: Value::Null,
            unread: VecDeque::new(),
            all_events: Vec::new(),
            ended: None,
            _home: self.home,
        }
    }

    async fn try_harness(self) -> (Harness, Result<(), ProviderAdapterV2Error>) {
        let mut harness = self.open().await;
        let ensured = harness.ensure(None).await;
        let result = ensured.map(|thread| harness.provider_thread = thread);
        (harness, result)
    }

    async fn harness(self) -> Harness {
        let (harness, result) = self.try_harness().await;
        result.unwrap();
        harness
    }
}

struct Turn {
    native_id: String,
    id: String,
}

struct Harness {
    adapter: MuseAdapterV2,
    runtime: Arc<MuseSessionRuntime>,
    events: ProviderAdapterV2EventStream,
    policy: ProviderAdapterV2RuntimePolicy,
    provider_thread: Value,
    unread: VecDeque<Value>,
    all_events: Vec<Value>,
    ended: Option<Result<(), ProviderAdapterV2Error>>,
    _home: tempfile::TempDir,
}

impl Harness {
    fn receive(
        &mut self,
        event: Option<Result<crate::adapter_event::ProviderAdapterV2Event, ProviderAdapterV2Error>>,
    ) {
        match event {
            Some(Ok(event)) => {
                let event = serde_json::to_value(event).unwrap();
                self.all_events.push(event.clone());
                self.unread.push_back(event);
            }
            Some(Err(error)) => self.ended = Some(Err(error)),
            None => self.ended = Some(Ok(())),
        }
    }

    /// Every event sent so far, oldest first.
    fn all(&mut self) -> &[Value] {
        while self.ended.is_none() {
            // Unconstrained: tokio's task budget must not end the drain early.
            let next = tokio::task::unconstrained(self.events.next()).now_or_never();
            let Some(event) = next else {
                break;
            };
            self.receive(event);
        }
        &self.all_events
    }

    fn any(&mut self, kind: &str, matches: impl Fn(&Value) -> bool) -> bool {
        self.all()
            .iter()
            .any(|event| event["type"] == kind && matches(event))
    }

    fn all_of(&mut self, kind: &str) -> Vec<Value> {
        self.all()
            .iter()
            .filter(|event| event["type"] == kind)
            .cloned()
            .collect()
    }

    async fn take_event_where(&mut self, kind: &str, matches: impl Fn(&Value) -> bool) -> Value {
        within(kind, async {
            loop {
                while let Some(event) = self.unread.pop_front() {
                    if event["type"] == kind && matches(&event) {
                        return event;
                    }
                }
                assert!(self.ended.is_none(), "the events ended before {kind}");
                let event = self.events.next().await;
                self.receive(event);
            }
        })
        .await
    }

    async fn take_event(&mut self, kind: &str) -> Value {
        self.take_event_where(kind, |_| true).await
    }

    async fn take_pending_request(&mut self) -> Value {
        let event = self
            .take_event_where("runtime_request.updated", |event| {
                event["runtimeRequest"]["status"] == "pending"
            })
            .await;
        event["runtimeRequest"].clone()
    }

    async fn take_terminal(&mut self) -> Value {
        self.take_event("turn.terminal").await
    }

    async fn events_ended(&mut self) -> Result<(), ProviderAdapterV2Error> {
        within("the end of the events", async {
            loop {
                if let Some(ended) = &self.ended {
                    return ended.clone();
                }
                let event = self.events.next().await;
                self.receive(event);
            }
        })
        .await
    }

    async fn ensure(&self, existing: Option<Value>) -> Result<Value, ProviderAdapterV2Error> {
        within(
            "ensureThread",
            self.runtime
                .ensure_thread(ProviderAdapterV2EnsureThreadInput {
                    thread_id: THREAD_ID.to_owned(),
                    title: None,
                    model_selection: model_selection(INSTANCE_ID),
                    runtime_policy: self.policy.clone(),
                    provider_session_id: None,
                    existing_provider_thread: existing,
                    force_new_native_thread: None,
                }),
        )
        .await
    }

    fn turn_input(&self, run_ordinal: u64) -> ProviderAdapterV2TurnInput {
        turn_input(&self.provider_thread, run_ordinal, &self.policy)
    }

    async fn start(&self, input: ProviderAdapterV2TurnInput) -> Result<(), ProviderAdapterV2Error> {
        within("startTurn", self.runtime.start_turn(input)).await
    }

    async fn compact(&self, run_ordinal: u64) {
        let compacting = self
            .runtime
            .compact_thread(self.turn_input(run_ordinal))
            .unwrap();
        within("compactThread", compacting).await.unwrap();
    }

    fn interrupt(
        &self,
        turn_id: &str,
        restart: Option<bool>,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.runtime
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: self.provider_thread.clone(),
                provider_turn_id: turn_id.to_owned(),
                request_runtime_restart: restart,
            })
    }

    fn decide(
        &self,
        request: &Value,
        decision: ProviderApprovalDecision,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>> {
        self.runtime
            .respond_to_runtime_request(ProviderAdapterV2RuntimeRequestResponseInput {
                request_id: str_of(request, "id"),
                decision: Some(decision),
                feedback: None,
                answers: None,
            })
    }

    async fn answer(&self, request: &Value, answers: Value) -> Result<(), ProviderAdapterV2Error> {
        let answering =
            self.runtime
                .respond_to_runtime_request(ProviderAdapterV2RuntimeRequestResponseInput {
                    request_id: str_of(request, "id"),
                    decision: None,
                    feedback: None,
                    answers: Some(answers),
                });
        within("the answer", answering).await
    }

    async fn snapshot(&self) -> ProviderAdapterV2ThreadSnapshot {
        let reading = self
            .runtime
            .read_thread_snapshot(ProviderAdapterV2ReadThreadSnapshotInput {
                provider_thread: self.provider_thread.clone(),
            });
        within("the snapshot", reading).await.unwrap()
    }

    async fn has_background_work(&self) -> bool {
        self.runtime.has_pending_background_work().unwrap().await
    }

    async fn start_conversation(&mut self, fake: &FakeMuse, ordinal: u64) -> Turn {
        self.start(self.turn_input(ordinal)).await.unwrap();
        let call = fake.take_call("turn/start").await;
        let event = self.take_running_turn().await;
        Turn {
            native_id: call.command_id().to_owned(),
            id: str_of(&event, "id"),
        }
    }

    async fn take_running_turn(&mut self) -> Value {
        let event = self
            .take_event_where("provider_turn.updated", |event| {
                event["providerTurn"]["status"] == "running"
            })
            .await;
        event["providerTurn"].clone()
    }

    async fn take_session_error(&mut self) {
        self.take_event_where("provider_session.updated", |event| {
            event["providerSession"]["status"] == "error"
        })
        .await;
    }
}

fn preallocated_provider_thread() -> Value {
    let now = now_iso();
    json!({
        "id": "preallocated-muse-thread",
        "driver": MUSE_PROVIDER,
        "providerInstanceId": INSTANCE_ID,
        "providerSessionId": format!("session-{INSTANCE_ID}"),
        "appThreadId": THREAD_ID,
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": now,
        "updatedAt": now,
    })
}

fn turn_input(
    provider_thread: &Value,
    run_ordinal: u64,
    policy: &ProviderAdapterV2RuntimePolicy,
) -> ProviderAdapterV2TurnInput {
    let now = now_iso();
    let thread_id = str_of(provider_thread, "appThreadId");
    let instance_id = str_of(provider_thread, "providerInstanceId");
    let selection = model_selection(&instance_id);
    ProviderAdapterV2TurnInput {
        app_thread: json!({
            "id": thread_id,
            "projectId": "project-muse-test",
            "title": "Muse test",
            "createdBy": "user",
            "creationSource": "web",
            "providerInstanceId": instance_id,
            "modelSelection": selection,
            "runtimeMode": policy.runtime_mode,
            "interactionMode": policy.interaction_mode,
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": provider_thread["id"],
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": thread_id,
            },
            "forkedFrom": null,
            "createdAt": now,
            "updatedAt": now,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        }),
        thread_id,
        run_id: format!("run-{run_ordinal}"),
        run_ordinal,
        native_thread_has_turns: None,
        provider_turn_ordinal: run_ordinal,
        restart_continuation_of_run_id: None,
        resume: None,
        attempt_id: format!("attempt-{run_ordinal}"),
        root_node_id: format!("root-{run_ordinal}"),
        provider_thread: provider_thread.clone(),
        message: ProviderAdapterV2TurnMessage {
            message_id: format!("message-{run_ordinal}"),
            text: "Hello Muse".to_owned(),
            attachments: Vec::new(),
            created_by: OrchestrationV2Actor::User,
            creation_source: OrchestrationV2CreationSource::Web,
            scheduled_task_id: None,
            sender_thread_id: None,
        },
        inline_context_length: None,
        model_selection: selection,
        runtime_policy: policy.clone(),
        app_context: None,
    }
}

fn subscription_usage() -> Value {
    json!({
        "window": {
            "usedPercent": 0,
            "windowDurationMins": 300,
            "resetsAtMs": 1791465557000_i64,
        },
        "weekly": { "usedPercent": 5, "resetsAtMs": 1791763200000_i64 },
        "tier": "tier-1",
        "observedAtMs": 1791447762610_i64,
    })
}

const QUOTA_MESSAGE: &str = "API error 429: Subscription quota exhausted. Your usage window resets soon. (rate_limit_error)";
const RELAYED_QUOTA_MESSAGE: &str = "API error 429: All credentials for model muse-wonder-1.0-contributor are cooling down (last error: rate_limit_exceeded: Subscription quota exhausted. Your usage window resets at 2026-10-13T10:45:52Z.) (after 10 provider attempts)";

fn approval_named(approval_id: &str, turn_id: &str) -> Value {
    json!({
        "approvalId": approval_id,
        "turnId": turn_id,
        "currentRequirementId": { "approvalId": approval_id, "sourceIndex": 0 },
        "availableChoices": [
            { "choiceId": "once", "label": "Allow once", "decision": "approved", "scope": "once" },
            { "choiceId": "deny", "label": "Deny", "decision": "denied", "scope": "once" },
        ],
        "subject": { "kind": "shell", "command": "touch result.txt" },
    })
}

fn approval(turn_id: &str) -> Value {
    approval_named("approval-1", turn_id)
}

fn child_approval() -> Value {
    spread(
        &approval("child-run-1"),
        json!({ "subagentOrigin": { "subagentId": "a7" } }),
    )
}

fn background_child(turn_id: &str) -> Value {
    json!({
        "turnId": turn_id,
        "item": {
            "itemId": "background-child",
            "kind": "subagent",
            "revision": 1,
            "status": "inProgress",
            "turnId": turn_id,
            "subagentId": "subagent-1",
            "controlStatus": "running",
            "childSessionId": "child-session-1",
            "objective": "Finish in the background",
        },
    })
}

fn mcp_config(browser_tools_available: bool) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "test-environment".to_owned(),
        thread_id: THREAD_ID.to_owned(),
        provider_session_id: "test-session".to_owned(),
        provider_instance_id: INSTANCE_ID.to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43210/mcp".to_owned(),
        authorization_header: "Bearer thread-scoped-test-token".to_owned(),
        browser_tools_available,
        capabilities: None,
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    }
}

#[tokio::test]
async fn connects_the_threads_mcp_credential_on_native_start_and_resume() {
    let sessions = server_mcp_provider_sessions::make();
    for native_id in [None, Some("saved-native-session")] {
        sessions.set(mcp_config(true));
        let fake = fake_muse();
        fake.capabilities
            .lock()
            .unwrap()
            .push("sessionMcp".to_owned());
        let mut setup = setup(&fake).mcp_sessions(&sessions);
        setup.initial_native_thread_id = native_id.map(str::to_owned);
        let harness = setup.harness().await;
        let method = if native_id.is_some() {
            "session/resume"
        } else {
            "session/start"
        };
        let call = fake.take_call(method).await;
        assert_eq!(
            call.params["config"],
            json!({
                "mcpServers": {
                    "t3-code": {
                        "transport": "streamableHttp",
                        "mode": "optional",
                        "url": "http://127.0.0.1:43210/mcp",
                        "headers": { "Authorization": "Bearer thread-scoped-test-token" },
                    },
                },
            })
        );
        sessions.clear(THREAD_ID);
        harness.start(harness.turn_input(1)).await.unwrap();
        let turn = fake.take_call("turn/start").await;
        assert!(
            turn.params["input"]
                .to_string()
                .contains("pull_request_linking")
        );
    }
}

#[tokio::test]
async fn sends_the_agent_profile_to_muse_without_showing_it_as_the_users_message() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let profile = "<agent_profile>Only flag real bugs.</agent_profile>";
    let mut input = harness.turn_input(1);
    input.app_context = Some(vec![
        ProviderAdapterV2AppContextEntry {
            key: "agent_profile".to_owned(),
            text: "Only flag real bugs.".to_owned(),
            trusted: Some(true),
        },
        ProviderAdapterV2AppContextEntry {
            key: "mcp_app_item-1".to_owned(),
            text: "Pressed: blue".to_owned(),
            trusted: None,
        },
    ]);
    harness.start(input).await.unwrap();
    let call = fake.take_call("turn/start").await;
    let input = call.params["input"].to_string();
    assert!(input.contains(profile));
    assert!(!input.contains("Pressed: blue"));
    assert_eq!(call.params["displayText"], "Hello Muse");
    let native_id = call.command_id();
    fake.emit(
        "item/started",
        json!({
            "turnId": native_id,
            "item": {
                "itemId": "user-echo",
                "turnId": native_id,
                "kind": "userMessage",
                "status": "completed",
                "revision": 1,
                "text": format!("{profile}\n\nHello Muse"),
            },
        }),
    );
    fake.complete_turn(native_id);
    assert_eq!(harness.take_terminal().await["status"], "completed");
    let events = serde_json::to_string(harness.all()).unwrap();
    assert!(!events.contains("Only flag real bugs."));
}

#[tokio::test]
async fn selects_the_runtime_modes_permission_profile_on_native_start_and_resume() {
    for (runtime_mode, profile, approval_mode) in [
        (RuntimeMode::ApprovalRequired, ":ask-me", "promptUnmatched"),
        (RuntimeMode::FullAccess, ":unrestricted", "allowAll"),
    ] {
        let policy = ProviderAdapterV2RuntimePolicy {
            runtime_mode,
            ..runtime_policy()
        };
        let fresh = fake_muse();
        let _fresh = setup(&fresh).policy(policy.clone()).harness().await;
        let started = fresh.take_call("session/start").await;
        assert_eq!(started.params["permissionProfile"], profile);
        assert_eq!(started.params["approvalMode"], approval_mode);

        let saved = fake_muse();
        let _saved = setup(&saved)
            .resuming("saved-session")
            .policy(policy)
            .harness()
            .await;
        let resumed = saved.take_call("session/resume").await;
        assert_eq!(resumed.params["permissionProfile"], profile);
        let mode = saved.take_call("session/setApprovalMode").await;
        assert_eq!(mode.params["mode"], approval_mode);
    }
}

#[tokio::test]
async fn rejects_a_host_without_session_mcp_support_before_opening_a_native_session() {
    let sessions = server_mcp_provider_sessions::make();
    sessions.set(mcp_config(false));
    let fake = fake_muse();
    let (_harness, outcome) = setup(&fake).mcp_sessions(&sessions).try_harness().await;
    assert!(outcome.is_err());
    assert_eq!(fake.count("session/start"), 0);
}

#[tokio::test]
async fn retries_a_missing_native_session_with_a_cleared_ref_on_the_same_healthy_host() {
    for kind in ["sessionNotFound", "notFound"] {
        let fake = fake_muse();
        let allocated = preallocated_provider_thread();
        let mut harness = setup(&fake).resuming("missing-session").open().await;
        fake.queue_response(
            "session/resume",
            Err(msp_error(-32000, "Saved session is absent", kind)),
        );
        let missing = spread(
            &allocated,
            json!({ "nativeThreadRef": native_ref("missing-session") }),
        );
        assert!(harness.ensure(Some(missing)).await.is_err());
        assert_eq!(fake.close_count(), 0);
        let fresh = harness.ensure(Some(allocated.clone())).await.unwrap();
        assert_eq!(fresh["id"], allocated["id"]);
        assert_ne!(fresh["nativeThreadRef"]["nativeId"], "missing-session");
        assert_eq!(fake.close_count(), 0);
        let input = turn_input(&fresh, 1, &runtime_policy());
        harness.start(input).await.unwrap();
        let admitted = fake.take_call("turn/start").await;
        assert_eq!(admitted.params["reasoningEffort"], "max");
        fake.complete_turn(admitted.command_id());
        harness.take_terminal().await;
    }
}

#[tokio::test]
async fn rejects_cross_instance_ensure_requests_without_closing_the_current_valid_host() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let other = spread(
        &harness.provider_thread,
        json!({ "providerInstanceId": "other-account" }),
    );
    assert!(harness.ensure(Some(other)).await.is_err());
    assert_eq!(fake.close_count(), 0);
    harness.start_conversation(&fake, 1).await;
}

#[tokio::test]
async fn pins_windows_turns_to_muses_verbatim_root_and_starts_muse_in_the_plain_path() {
    let fake = fake_muse();
    let mut setup = setup(&fake).policy(ProviderAdapterV2RuntimePolicy {
        cwd: Some(r"C:\work\repo".to_owned()),
        workspace: Some(ProviderAdapterV2RuntimeWorkspace {
            folders: Vec::new(),
            extra_roots: vec![r"C:\work\api".to_owned()],
        }),
        ..runtime_policy()
    });
    setup.services.platform = "win32".to_owned();
    let host_options = Arc::clone(&setup.host_options);
    let mut harness = setup.harness().await;
    harness.start_conversation(&fake, 1).await;
    // Muse 1.4.3 accepts only verbatim canonical roots.
    assert_eq!(
        fake.first_call("turn/start").params["workspaceRoots"],
        json!([r"\\?\C:\work\repo", r"\\?\C:\work\api"])
    );
    // The muse.cmd launcher runs under cmd.exe, which cannot start in a verbatim directory.
    assert_eq!(
        host_options.lock().unwrap()[0].cwd.as_deref(),
        Some(r"C:\work\repo")
    );
}

#[tokio::test]
async fn pins_sessions_and_turns_to_native_canonical_case() {
    let fake = fake_muse();
    let mut setup = setup(&fake).policy(ProviderAdapterV2RuntimePolicy {
        cwd: Some("/workspace/EEVEE".to_owned()),
        ..runtime_policy()
    });
    setup.services.platform = "darwin".to_owned();
    setup.services.realpath = Arc::new(|_| Box::pin(async { Some("/workspace/eevee".to_owned()) }));
    let mut harness = setup.harness().await;
    harness.start_conversation(&fake, 1).await;
    let session_start = fake.first_call("session/start");
    assert_eq!(session_start.params["workspaceRoot"], "/workspace/eevee");
    assert_eq!(
        fake.first_call("turn/start").params["workspaceRoots"],
        json!([session_start.params["workspaceRoot"]])
    );
}

#[tokio::test]
async fn stops_at_a_meta_usage_limit_until_every_exhausted_window_resets() {
    let fake = fake_muse();
    let mut setup = setup(&fake).at_epoch();
    let reports = setup.usage_reports();
    let mut harness = setup.harness().await;
    let mut usage = subscription_usage();
    usage["window"]["usedPercent"] = json!(103);
    fake.emit_host_wide("usage/changed", usage);
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn.native_id,
            "terminal": "failed",
            "reason": QUOTA_MESSAGE,
            "error": { "kind": "modelError", "message": QUOTA_MESSAGE, "retryable": false },
        }),
    );
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "reusable");
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    assert_eq!(terminal["failure"]["resetAt"], "2026-10-08T13:19:17.000Z");
    let reported: Vec<Value> = reports
        .lock()
        .unwrap()
        .iter()
        .map(|report| json!([report.auth_label, report.windows[0].used_percent]))
        .collect();
    assert_eq!(reported, [json!(["tier-1", 100.0])]);
    assert!(harness.any("turn_item.updated", |event| {
        event["turnItem"]["type"] == "error" && event["turnItem"]["title"] == "Usage limit reached"
    }));

    let next = harness.start_conversation(&fake, 2).await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": next.native_id,
            "terminal": "failed",
            "error": { "message": "API error 429: Rate limit exceeded. (rate_limit_error)" },
        }),
    );
    let throttled = harness.take_terminal().await;
    assert_eq!(throttled["failure"]["class"], "provider_error");
}

#[tokio::test]
async fn resumes_a_quota_stop_at_the_reset_the_refusal_names() {
    let fake = fake_muse();
    let mut harness = setup(&fake).at_epoch().harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn.native_id,
            "terminal": "failed",
            "reason": RELAYED_QUOTA_MESSAGE,
            "error": { "kind": "modelError", "message": RELAYED_QUOTA_MESSAGE, "retryable": true },
        }),
    );
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    assert_eq!(terminal["failure"]["resetAt"], "2026-10-13T10:45:52.000Z");
}

#[tokio::test]
async fn limits_a_stop_muse_types_as_quota_at_the_reset_it_reports() {
    let fake = fake_muse();
    let mut harness = setup(&fake).at_epoch().harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn.native_id,
            "terminal": "failed",
            "error": {
                "kind": "modelError",
                "message": "Model request refused.",
                "quota": {
                    "limitKind": "tierLimit",
                    "resetsAtMs": subscription_usage()["window"]["resetsAtMs"],
                },
                "retryable": true,
            },
        }),
    );
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    assert_eq!(terminal["failure"]["resetAt"], "2026-10-08T13:19:17.000Z");
}

#[tokio::test]
async fn skips_an_unreadable_usage_report_without_ending_the_session() {
    let fake = fake_muse();
    let mut setup = setup(&fake);
    let reports = setup.usage_reports();
    let mut harness = setup.harness().await;
    fake.emit_host_wide("usage/changed", json!({ "window": "not usage" }));
    let mut usage = subscription_usage();
    usage["window"]["usedPercent"] = json!(103);
    usage["window"]["resetsAtMs"] = json!(1e16);
    fake.emit_host_wide("usage/changed", usage);
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn.native_id,
            "terminal": "failed",
            "error": { "message": QUOTA_MESSAGE },
        }),
    );
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    assert_eq!(terminal["failure"].get("resetAt"), None);
    assert!(reports.lock().unwrap().is_empty());
    assert_eq!(fake.close_count(), 0);
}

#[tokio::test]
async fn moves_a_resumed_session_on_another_model_back_to_the_catalog_default() {
    let fake = fake_muse();
    let mut setup = setup(&fake).resuming("saved-session");
    setup.options.model_catalog = Some(Arc::new(|| {
        Box::pin(async {
            vec![
                json!({
                    "slug": "account-default",
                    "name": "Default",
                    "isCustom": false,
                    "isDefault": true,
                    "capabilities": null,
                }),
                json!({
                    "slug": MODEL,
                    "name": "Other",
                    "isCustom": false,
                    "isDefault": false,
                    "capabilities": null,
                }),
            ]
        })
    }));
    let harness = setup.harness().await;
    let mut input = harness.turn_input(1);
    input.model_selection.model = MUSE_DEFAULT_MODEL.to_owned();
    input.app_thread["modelSelection"] = json!(input.model_selection);
    harness.start(input).await.unwrap();
    let set_model = fake.take_call("session/setModel").await;
    assert_eq!(
        set_model.params["model"],
        json!({ "modelId": "account-default", "providerId": "meta" })
    );
    fake.take_call("turn/start").await;
}

#[tokio::test]
async fn settles_partial_messages_and_pending_approvals_before_a_provider_failure() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit(
        "item/started",
        json!({
            "turnId": turn.native_id,
            "item": {
                "itemId": "partial",
                "turnId": turn.native_id,
                "kind": "agentMessage",
                "status": "inProgress",
                "revision": 1,
                "text": "Partial answer",
            },
        }),
    );
    fake.emit("approval/requested", approval(&turn.native_id));
    harness.take_pending_request().await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn.native_id,
            "terminal": "failed",
            "error": { "message": "Provider rejected this turn: api_key=abc123" },
        }),
    );
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "reusable");
    assert_eq!(
        terminal["failure"]["message"],
        "Provider rejected this turn: api_key=[REDACTED]"
    );
    let sessions = harness.all_of("provider_session.updated");
    assert_eq!(
        sessions.last().unwrap()["providerSession"]["lastError"],
        terminal["failure"]["message"]
    );
    assert!(harness.any("message.updated", |event| {
        event["message"]["streaming"] == false && event["message"]["text"] == "Partial answer"
    }));
    assert!(harness.any("runtime_request.updated", |event| {
        event["runtimeRequest"]["status"] == "cancelled"
    }));
    harness.start_conversation(&fake, 2).await;
}

#[tokio::test]
async fn closes_its_sdk_host_exactly_once_on_session_teardown_with_normal_shutdown() {
    let fake = fake_muse();
    let stopped = Arc::new(Mutex::new(Vec::new()));
    let mut setup = setup(&fake);
    let (host, record) = (Arc::clone(&fake), Arc::clone(&stopped));
    setup.services.agent_scope = Arc::new(TestScope {
        unit: "t3code-muse-test.scope",
        on_stop: Box::new(move |unit| record.lock().unwrap().push((unit, host.has_exited()))),
    });
    let harness = setup.harness().await;
    within("the close", harness.runtime.close()).await;
    assert_eq!(fake.close_count(), 1);
    assert_eq!(
        *stopped.lock().unwrap(),
        [("t3code-muse-test.scope".to_owned(), true)]
    );
    fake.wait_exited().await;
}

/// The TS advances a test clock to 12999 ms and then 13000 ms. The crate's tokio has no paused
/// clock, so this measures a short timeout; `a_scoped_host_gets_thirteen_seconds_to_close` pins
/// the real one.
#[tokio::test]
async fn closes_its_sdk_host_exactly_once_on_session_teardown_with_inherited_pipe_shutdown() {
    const CLOSE_TIMEOUT: Duration = Duration::from_millis(200);
    let fake = fake_muse();
    let pipe_closed = Arc::new(fake.hold_close());
    let stopped = Arc::new(Mutex::new(Vec::new()));
    let mut setup = setup(&fake);
    setup.services.sdk_close_timeout = CLOSE_TIMEOUT;
    let (host, record, pipe) = (
        Arc::clone(&fake),
        Arc::clone(&stopped),
        Arc::clone(&pipe_closed),
    );
    setup.services.agent_scope = Arc::new(TestScope {
        unit: "t3code-muse-test.scope",
        on_stop: Box::new(move |unit| {
            let waited = host.closing.borrow().unwrap().elapsed();
            record
                .lock()
                .unwrap()
                .push((unit, host.has_exited(), waited >= CLOSE_TIMEOUT / 2));
            pipe.send_replace(true);
        }),
    });
    let harness = setup.harness().await;
    let runtime = Arc::clone(&harness.runtime);
    let releasing = tokio::spawn(async move { runtime.close().await });
    let mut closing = fake.closing.subscribe();
    within("the close to begin", closing.wait_for(Option::is_some))
        .await
        .unwrap();
    assert_eq!(fake.close_count(), 1);
    within("the close", releasing).await.unwrap();
    assert_eq!(fake.close_count(), 1);
    assert_eq!(
        *stopped.lock().unwrap(),
        [("t3code-muse-test.scope".to_owned(), false, true)]
    );
    fake.wait_exited().await;
}

async fn closes_a_newly_opened_host(method: &str, initial: Option<&str>, answer: Value) {
    let fake = fake_muse();
    fake.queue_response(method, Ok(answer));
    let mut setup = setup(&fake);
    setup.initial_native_thread_id = initial.map(str::to_owned);
    let (_harness, result) = setup.try_harness().await;
    assert!(result.is_err());
    fake.wait_exited().await;
    assert_eq!(fake.close_count(), 1);
    assert_eq!(fake.count("turn/start"), 0);
}

#[tokio::test]
async fn closes_a_newly_opened_host_when_registration_returns_another_identity() {
    let answer = json!({
        "session": { "sessionId": "unexpected-session", "modelId": MODEL, "activeTurnId": null },
        "history": { "items": [] },
    });
    closes_a_newly_opened_host("session/start", None, answer).await;
}

#[tokio::test]
async fn closes_a_newly_opened_host_when_registration_returns_an_unavailable_projection() {
    let answer = json!({
        "session": { "sessionId": "saved-session", "modelId": MODEL, "activeTurnId": null },
        "history": { "items": null, "mode": "none", "noneReason": "projectionUnavailable" },
    });
    closes_a_newly_opened_host("session/resume", Some("saved-session"), answer).await;
}

#[tokio::test]
async fn settles_an_active_turn_and_reaps_its_scope_on_raw_exit_before_inherited_stdio_closes() {
    let fake = fake_muse();
    let pipe_closed = fake.hold_close();
    let units = Arc::new(Mutex::new(Vec::new()));
    let (stopped, mut stops) = mpsc::unbounded_channel();
    let mut setup = setup(&fake);
    let record = Arc::clone(&units);
    setup.services.agent_scope = Arc::new(TestScope {
        unit: "t3code-muse-exit.scope",
        on_stop: Box::new(move |unit| {
            record.lock().unwrap().push(unit);
            let _ = stopped.send(());
        }),
    });
    let mut harness = setup.harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit("approval/requested", approval(&turn.native_id));
    harness.take_pending_request().await;
    fake.exit_process();
    within("the scope to stop", stops.recv()).await.unwrap();
    assert_eq!(*units.lock().unwrap(), ["t3code-muse-exit.scope"]);
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "broken");
    assert!(!fake.has_exited());
    assert!(!*fake.connection_closed.borrow());
    assert!(harness.any("runtime_request.updated", |event| {
        event["runtimeRequest"]["status"] == "cancelled"
    }));
    pipe_closed.send_replace(true);
    fake.disconnect();
    let _ = harness.events_ended().await;
    assert!(harness.start(harness.turn_input(2)).await.is_err());
    assert_eq!(harness.all_of("turn.terminal").len(), 1);
    assert_eq!(fake.count("turn/start"), 1);
    within("the close", harness.runtime.close()).await;
    assert_eq!(*units.lock().unwrap(), ["t3code-muse-exit.scope"]);
}

#[tokio::test]
async fn settles_an_active_turn_once_when_both_the_connection_and_host_exit_unexpectedly() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let first = harness.start_conversation(&fake, 1).await;
    fake.emit("item/started", background_child(&first.native_id));
    let child = harness.take_event("app_thread.created").await;
    let child_thread_id = child["appThread"]["id"].clone();
    fake.complete_turn(&first.native_id);
    harness.take_terminal().await;
    let second = harness.start_conversation(&fake, 2).await;
    fake.emit("approval/requested", approval(&second.native_id));
    harness.take_pending_request().await;
    fake.disconnect();
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "broken");
    assert!(harness.any("runtime_request.updated", |event| {
        event["runtimeRequest"]["status"] == "cancelled"
    }));
    assert!(harness.events_ended().await.is_err());
    assert!(harness.any("subagent.updated", |event| {
        event["subagent"]["childThreadId"] == child_thread_id
            && event["subagent"]["status"] == "failed"
    }));
    assert!(harness.any("node.updated", |event| {
        event["node"]["threadId"] == child_thread_id
            && event["node"]["kind"] == "root_turn"
            && event["node"]["status"] == "failed"
    }));
    assert!(harness.start(harness.turn_input(3)).await.is_err());
    let terminals = harness.all_of("turn.terminal");
    let second_run = terminals.iter().filter(|event| event["runOrdinal"] == 2);
    assert_eq!(second_run.count(), 1);
    assert_eq!(fake.count("turn/start"), 2);
}

#[tokio::test]
async fn turns_a_delivery_gap_into_a_broken_terminal_and_rejects_subsequent_work() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    harness.start_conversation(&fake, 1).await;
    fake.emit("view/gap", json!({}));
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "broken");
    fake.wait_exited().await;
    assert_eq!(fake.close_count(), 1);
    let _ = harness.events_ended().await;
    assert!(harness.start(harness.turn_input(2)).await.is_err());
    assert_eq!(fake.count("turn/start"), 1);
}

#[tokio::test]
async fn uses_the_latest_native_approval_requirement_and_waits_for_its_resolution_event() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit("approval/requested", approval(&turn.native_id));
    let first = harness.take_pending_request().await;
    let requirement = json!({ "approvalId": "approval-1", "sourceIndex": 1 });
    fake.emit(
        "approval/updated",
        spread(
            &approval(&turn.native_id),
            json!({ "currentRequirementId": requirement }),
        ),
    );
    let refreshed = harness.take_pending_request().await;
    assert_eq!(refreshed["id"], first["id"]);
    within(
        "the decision",
        harness.decide(&first, ProviderApprovalDecision::Accept),
    )
    .await
    .unwrap();
    let decision = fake.take_call("approval/decide").await;
    assert_eq!(decision.params["requirementId"], requirement);
    assert_eq!(decision.params["choiceId"], "once");
    assert!(!harness.any("runtime_request.updated", |event| {
        event["runtimeRequest"]["status"] == "resolved"
    }));
    fake.emit(
        "approval/resolved",
        json!({ "approvalId": "approval-1", "turnId": turn.native_id }),
    );
    let resolved = harness
        .take_event_where("runtime_request.updated", |event| {
            event["runtimeRequest"]["status"] == "resolved"
        })
        .await;
    assert_eq!(resolved["runtimeRequest"]["id"], first["id"]);
    let repeated = harness.decide(&first, ProviderApprovalDecision::Accept);
    assert!(within("the repeat", repeated).await.is_err());
}

#[tokio::test]
async fn keeps_the_users_decision_when_muse_settles_before_acknowledging_it() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit("approval/requested", approval(&turn.native_id));
    let pending = harness.take_pending_request().await;
    let acknowledgement = fake.hold_response("approval/decide");
    let responding = tokio::spawn(harness.decide(&pending, ProviderApprovalDecision::Decline));
    fake.take_call("approval/decide").await;
    fake.emit(
        "approval/resolved",
        json!({ "approvalId": "approval-1", "turnId": turn.native_id, "decision": "abort" }),
    );
    let resolved = harness
        .take_event_where("runtime_request.updated", |event| {
            event["runtimeRequest"]["status"] == "resolved"
        })
        .await;
    assert_eq!(resolved["runtimeRequest"]["decision"], "decline");
    acknowledgement.send(Ok(json!({}))).unwrap();
    within("the decision", responding).await.unwrap().unwrap();
}

#[tokio::test]
async fn lets_a_user_turn_take_a_held_muse_report_turn_approvals_included() {
    let fake = fake_muse();
    let mut setup = setup(&fake);
    let mut offers = setup.offers();
    let mut harness = setup.harness().await;
    fake.emit("turn/started", json!({ "turnId": "report-1" }));
    let offer = within("the offer", offers.recv()).await.unwrap();
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit("approval/requested", approval("report-1"));
    let asked = harness.take_pending_request().await;
    within(
        "the decision",
        harness.decide(&asked, ProviderApprovalDecision::Accept),
    )
    .await
    .unwrap();
    fake.take_call("approval/decide").await;
    fake.emit(
        "approval/resolved",
        json!({ "approvalId": "approval-1", "turnId": "report-1" }),
    );
    fake.complete_turn("report-1");
    fake.complete_turn(&turn.native_id);
    assert_eq!(harness.take_terminal().await["status"], "completed");
    assert!(
        offer.dispatch_if_current.unwrap()(idle_dispatch())
            .await
            .is_none()
    );
    assert!(offers.try_recv().is_err());
}

async fn hides_a_workflow_childs_automatic_approval(turn_ended: bool) {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    if turn_ended {
        fake.complete_turn(&turn.native_id);
        harness.take_terminal().await;
    }
    let acknowledgement = fake.hold_response("approval/decide");
    let before = harness.all().len();
    fake.emit("approval/requested", child_approval());
    let decision = fake.take_call("approval/decide").await;
    assert_eq!(decision.params["choiceId"], "once");
    assert_eq!(
        harness.snapshot().await.runtime_requests,
        Vec::<Value>::new()
    );
    assert_eq!(harness.all()[before..].to_vec(), Vec::<Value>::new());
    if !turn_ended {
        let parent = approval_named("parent-approval", &turn.native_id);
        fake.emit("approval/requested", parent.clone());
        let shown = harness.take_event("runtime_request.updated").await;
        assert_eq!(shown["runtimeRequest"]["status"], "pending");
        harness.take_event("provider_session.updated").await;
        fake.emit("approval/resolved", parent);
        // The child remains unacknowledged when the visible request stops blocking the turn.
        let session = harness.take_event("provider_session.updated").await;
        assert_eq!(session["providerSession"]["status"], "running");
    }
    fake.emit("approval/resolved", child_approval());
    let resolved = harness.take_event("runtime_request.updated").await;
    assert_eq!(resolved["runtimeRequest"]["status"], "resolved");
    assert_eq!(resolved["runtimeRequest"]["decision"], "accept");
    assert_eq!(
        resolved["runtimeRequest"].get("providerTurnId"),
        Some(&Value::Null)
    );
    let node = harness.take_event("node.updated").await;
    let item = harness.take_event("turn_item.updated").await;
    assert_eq!(node["node"]["status"], "completed");
    assert_eq!(item["turnItem"]["status"], "completed");
    acknowledgement.send(Ok(json!({}))).unwrap();
}

#[tokio::test]
async fn hides_a_workflow_childs_automatic_approval_after_its_turn_ended() {
    hides_a_workflow_childs_automatic_approval(true).await;
}

#[tokio::test]
async fn hides_a_workflow_childs_automatic_approval_while_its_turn_runs() {
    hides_a_workflow_childs_automatic_approval(false).await;
}

#[tokio::test]
async fn reveals_only_the_current_failed_child_approval_and_sends_the_users_decline() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    harness.start_conversation(&fake, 1).await;
    let outdated = fake.hold_response("approval/decide");
    let current = fake.hold_response("approval/decide");
    let child = spread(
        &approval("child-run-1"),
        json!({
            "subagentOrigin": {
                "subagentId": "a7",
                "childRunId": "child-run-1",
                "childSessionId": "child-session",
            },
        }),
    );
    fake.emit("approval/requested", child.clone());
    fake.take_call("approval/decide").await;
    fake.emit(
        "approval/updated",
        json!({
            "approvalId": child["approvalId"],
            "availableChoices": child["availableChoices"],
            "subject": child["subject"],
            "subagentOrigin": child["subagentOrigin"],
            "currentRequirementId": { "approvalId": "approval-1", "sourceIndex": 1 },
        }),
    );
    let second = fake.take_call("approval/decide").await;
    assert_eq!(
        second.params["requirementId"],
        json!({ "approvalId": "approval-1", "sourceIndex": 1 })
    );
    outdated
        .send(Err(msp_error(
            -32053,
            "Stale requirement",
            "approvalRequirementStale",
        )))
        .unwrap();
    current
        .send(Err(msp_error(
            -32052,
            "Choice rejected",
            "approvalChoiceInvalid",
        )))
        .unwrap();
    let asked = harness.take_event("runtime_request.updated").await["runtimeRequest"].clone();
    assert_eq!(asked["status"], "pending");
    let waiting = harness.take_event("provider_session.updated").await;
    assert_eq!(waiting["providerSession"]["status"], "waiting");
    assert_eq!(
        harness.snapshot().await.runtime_requests,
        std::slice::from_ref(&asked)
    );
    assert_eq!(harness.all_of("runtime_request.updated").len(), 1);
    within(
        "the decision",
        harness.decide(&asked, ProviderApprovalDecision::Decline),
    )
    .await
    .unwrap();
    let decline = fake.take_call("approval/decide").await;
    assert_eq!(decline.params["choiceId"], "deny");
    assert_eq!(
        decline.params["requirementId"],
        second.params["requirementId"]
    );
    fake.emit("approval/resolved", child);
    let resolved = harness.take_event("runtime_request.updated").await;
    assert_eq!(resolved["runtimeRequest"]["decision"], "decline");
}

#[tokio::test]
async fn does_not_resurrect_a_settled_child_approval_when_its_automatic_answer_fails() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    harness.start_conversation(&fake, 1).await;
    let acknowledgement = fake.hold_response("approval/decide");
    let child = child_approval();
    fake.emit("approval/requested", child.clone());
    fake.take_call("approval/decide").await;
    fake.emit("approval/resolved", child.clone());
    let resolved = harness.take_event("runtime_request.updated").await;
    assert_eq!(resolved["runtimeRequest"]["status"], "resolved");
    acknowledgement
        .send(Err(msp_error(
            -32051,
            "Already resolved",
            "approvalAlreadyResolved",
        )))
        .unwrap();
    // A later rejected answer provides an observable milestone after the stale rejection.
    fake.queue_response("approval/decide", Err(plain_error("Choice rejected")));
    fake.emit(
        "approval/requested",
        spread(
            &child,
            json!({
                "approvalId": "approval-2",
                "currentRequirementId": { "approvalId": "approval-2", "sourceIndex": 0 },
            }),
        ),
    );
    let asked = harness.take_event("runtime_request.updated").await;
    assert_eq!(
        asked["runtimeRequest"]["nativeRequestRef"]["nativeId"],
        "approval-2"
    );
    let statuses: Vec<Value> = harness
        .all_of("runtime_request.updated")
        .iter()
        .map(|event| event["runtimeRequest"]["status"].clone())
        .collect();
    assert_eq!(statuses, ["resolved", "pending"]);
}

#[tokio::test]
async fn keeps_a_workflow_childs_approval_pending_for_the_user_past_the_turns_end() {
    let fake = fake_muse();
    let mut harness = setup(&fake)
        .policy(ProviderAdapterV2RuntimePolicy {
            runtime_mode: RuntimeMode::ApprovalRequired,
            ..runtime_policy()
        })
        .harness()
        .await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit("approval/requested", child_approval());
    let asked = harness.take_event("runtime_request.updated").await["runtimeRequest"].clone();
    assert_eq!(asked.get("providerTurnId"), Some(&Value::Null));
    fake.complete_turn(&turn.native_id);
    harness.take_terminal().await;
    assert!(!harness.any("runtime_request.updated", |event| {
        event["runtimeRequest"]["status"] != "pending"
    }));
    within(
        "the decision",
        harness.decide(&asked, ProviderApprovalDecision::Decline),
    )
    .await
    .unwrap();
    let decision = fake.take_call("approval/decide").await;
    assert_eq!(decision.params["choiceId"], "deny");
}

#[tokio::test]
async fn validates_structured_answers_and_preserves_selected_labels_with_a_custom_note() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit(
        "userInput/requested",
        json!({
            "userInputId": "question-1",
            "turnId": turn.native_id,
            "questions": [{
                "id": "approach",
                "header": "Approach",
                "question": "Which approach?",
                "options": [{ "label": "Small" }, { "label": "Large" }],
                "selection": { "mode": "single" },
            }],
        }),
    );
    let pending = harness
        .take_event_where("runtime_request.updated", |event| {
            event["runtimeRequest"]["kind"] == "user_input"
        })
        .await["runtimeRequest"]
        .clone();
    let invalid = harness
        .answer(&pending, json!({ "approach": ["Small", "Large"] }))
        .await;
    assert!(invalid.is_err());
    assert_eq!(fake.count("userInput/answer"), 0);
    harness
        .answer(
            &pending,
            json!({ "approach": ["Small", "Keep tests focused"] }),
        )
        .await
        .unwrap();
    let response = fake.take_call("userInput/answer").await;
    assert_eq!(
        response.params["answers"],
        json!([
            { "questionId": "approach", "selectedLabel": "Small", "note": "Keep tests focused" },
        ])
    );
    fake.emit(
        "userInput/settled",
        json!({
            "userInputId": "question-1",
            "turnId": turn.native_id,
            "answers": response.params["answers"],
        }),
    );
    harness
        .take_event_where("runtime_request.updated", |event| {
            event["runtimeRequest"]["status"] == "resolved"
        })
        .await;
}

#[tokio::test]
async fn steers_only_the_active_native_turn_and_waits_for_confirmed_interruption() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let input = harness.turn_input(1);
    let steer = |turn_id: &str, text: &str| {
        harness.runtime.steer_turn(ProviderAdapterV2SteerInput {
            thread_id: THREAD_ID.to_owned(),
            run_id: input.run_id.clone(),
            provider_thread: harness.provider_thread.clone(),
            provider_turn_id: turn_id.to_owned(),
            message: ProviderAdapterV2TurnMessage {
                text: text.to_owned(),
                ..input.message.clone()
            },
            model_selection: None,
            app_context: None,
        })
    };
    let invalid = within("steerTurn", steer("unrelated-turn", "Hello Muse")).await;
    assert!(invalid.is_err());
    assert_eq!(fake.count("turn/steer"), 0);
    within("steerTurn", steer(&turn.id, "Focus on the parser"))
        .await
        .unwrap();
    let steered = fake.take_call("turn/steer").await;
    assert_eq!(steered.params["expectedTurnId"], turn.native_id);
    let interrupt = tokio::spawn(harness.interrupt(&turn.id, None));
    let interrupted = fake.take_call("turn/interrupt").await;
    assert_eq!(interrupted.params["turnId"], turn.native_id);
    fake.emit(
        "turn/completed",
        json!({ "turnId": turn.native_id, "terminal": "cancelled" }),
    );
    within("the interruption", interrupt)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(harness.take_terminal().await["status"], "interrupted");
}

#[tokio::test]
async fn resumes_the_requested_native_session_and_reads_the_same_session_snapshot() {
    let fake = fake_muse();
    let native_item = json!({
        "itemId": "prior-message",
        "turnId": "prior-turn",
        "kind": "agentMessage",
        "status": "completed",
        "revision": 1,
        "text": "Previous answer",
    });
    fake.history.lock().unwrap().push(native_item.clone());
    fake.queue_response(
        "session/resume",
        Ok(json!({
            "session": { "sessionId": "saved-session", "modelId": MODEL, "activeTurnId": null },
            "viewCursor": "",
            "history": { "items": null, "mode": "none", "noneReason": "excluded" },
        })),
    );
    let mut harness = setup(&fake).resuming("saved-session").harness().await;
    let resumed = fake.take_call("session/resume").await;
    assert_eq!(resumed.params["sessionId"], "saved-session");
    // Loading the saved session is reported while Muse answers, then cleared.
    let mut phases = Vec::new();
    for _ in 0..2 {
        let update = harness.take_event("provider_session.updated").await;
        phases.push(update["providerSession"]["startupPhase"].clone());
    }
    assert_eq!(phases, [json!("resume"), Value::Null]);
    assert_eq!(resumed.params["excludeItems"], true);
    assert_eq!(fake.count("session/start"), 0);
    assert_eq!(
        harness.provider_thread["nativeThreadRef"]["nativeId"],
        "saved-session"
    );
    let snapshot = harness.snapshot().await;
    assert_eq!(
        snapshot.provider_thread["nativeThreadRef"]["nativeId"],
        "saved-session"
    );
    assert_eq!(snapshot.provider_payload, Some(json!([native_item])));
    assert_eq!(snapshot.messages[0]["text"], "Previous answer");
}

async fn completes_a_turn_after_an_idle_host_dies(resume: bool) {
    let fake = make_fake_muse("first");
    let recovery = make_fake_muse("second");
    let mut harness = setup_with_replacement(&fake, &recovery)
        .resuming("saved-session")
        .harness()
        .await;
    fake.disconnect();
    harness.take_session_error().await;

    let existing = if resume {
        harness.provider_thread.clone()
    } else {
        spread(&harness.provider_thread, json!({ "nativeThreadRef": null }))
    };
    let re_ensured = harness.ensure(Some(existing)).await.unwrap();
    let method = if resume {
        "session/resume"
    } else {
        "session/start"
    };
    let registered = recovery.take_call(method).await;
    let native_id = &re_ensured["nativeThreadRef"]["nativeId"];
    assert_eq!(&registered.params["sessionId"], native_id);
    assert_eq!(re_ensured["id"], harness.provider_thread["id"]);
    assert_eq!(native_id == "saved-session", resume);

    let input = turn_input(&re_ensured, 1, &runtime_policy());
    harness.start(input).await.unwrap();
    let started = recovery.take_call("turn/start").await;
    recovery.complete_turn(started.command_id());
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "completed");
    assert_eq!(terminal["providerThreadId"], re_ensured["id"]);
    assert_eq!(terminal["threadDisposition"], "reusable");
}

#[tokio::test]
async fn completes_a_turn_after_an_idle_host_dies_and_resumes_the_saved_session() {
    completes_a_turn_after_an_idle_host_dies(true).await;
}

#[tokio::test]
async fn completes_a_turn_after_an_idle_host_dies_and_starts_a_fresh_session() {
    completes_a_turn_after_an_idle_host_dies(false).await;
}

#[tokio::test]
async fn discards_a_dead_hosts_pending_continuation_before_relaunching() {
    let fake = make_fake_muse("first");
    let recovery = make_fake_muse("second");
    let mut setup = setup_with_replacement(&fake, &recovery).resuming("saved-session");
    let mut offers = setup.offers();
    let mut harness = setup.harness().await;
    fake.emit("turn/started", json!({ "turnId": "dead-host-report" }));
    let continuation = within("the offer", offers.recv()).await.unwrap();
    assert!(harness.has_background_work().await);
    fake.disconnect();
    harness.take_session_error().await;
    assert!(!harness.has_background_work().await);
    assert!(
        continuation.dispatch_if_current.unwrap()(idle_dispatch())
            .await
            .is_none()
    );

    let re_ensured = harness
        .ensure(Some(harness.provider_thread.clone()))
        .await
        .unwrap();
    let mut input = turn_input(&re_ensured, 1, &runtime_policy());
    input.message.created_by = OrchestrationV2Actor::Agent;
    input.message.creation_source = OrchestrationV2CreationSource::Provider;
    harness.start(input).await.unwrap();
    let running = harness.take_event("provider_turn.updated").await;
    assert_ne!(
        running["providerTurn"]["nativeTurnRef"]["nativeId"],
        "dead-host-report"
    );
    assert_eq!(harness.take_terminal().await["status"], "completed");
}

#[tokio::test]
async fn serializes_interruption_behind_pending_turn_admission_without_losing_the_target() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let admission = fake.hold_response("turn/start");
    let starting = tokio::spawn(harness.runtime.start_turn(harness.turn_input(1)));
    let call = fake.take_call("turn/start").await;
    let running = harness.take_running_turn().await;
    let stopping = tokio::spawn(harness.interrupt(&str_of(&running, "id"), None));
    admission
        .send(Ok(json!({ "turnId": call.command_id })))
        .unwrap();
    within("startTurn", starting).await.unwrap().unwrap();
    let interrupted = fake.take_call("turn/interrupt").await;
    assert_eq!(interrupted.params["turnId"], call.command_id());
    fake.emit(
        "turn/completed",
        json!({ "turnId": call.command_id, "terminal": "cancelled" }),
    );
    within("the interruption", stopping).await.unwrap().unwrap();
    assert_eq!(harness.take_terminal().await["status"], "interrupted");
}

#[tokio::test]
async fn keeps_an_intentionally_interrupted_compaction_closed_on_ensure_thread() {
    let fake = fake_muse();
    let recovery = make_fake_muse("replacement");
    let mut harness = setup_with_replacement(&fake, &recovery).harness().await;
    harness.compact(1).await;
    let running = harness.take_event("provider_turn.updated").await;
    let turn_id = str_of(&running["providerTurn"], "id");
    within("the interruption", harness.interrupt(&turn_id, None))
        .await
        .unwrap();
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "interrupted");
    assert_eq!(terminal["threadDisposition"], "broken");
    assert_eq!(harness.events_ended().await, Ok(()));
    let result = harness.ensure(Some(harness.provider_thread.clone())).await;
    assert!(result.is_err());
    assert_eq!(*recovery.calls.lock().unwrap(), []);
}

#[tokio::test]
async fn reports_a_no_op_compaction_as_a_visible_failure_and_permits_another_turn() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    fake.queue_response(
        "session/compact",
        Ok(json!({ "status": "noop", "reason": "no_compactable_history" })),
    );
    harness.compact(1).await;
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "reusable");
    harness.start_conversation(&fake, 2).await;
}

#[tokio::test]
async fn reports_a_compaction_rejected_at_admission_on_its_own_terminal() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    fake.queue_response(
        "session/compact",
        Err(plain_error("command rejected: run_active")),
    );
    harness.compact(1).await;
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["threadDisposition"], "reusable");
    assert!(str_of(&terminal["failure"], "message").contains("run_active"));
    harness.start_conversation(&fake, 2).await;
}

#[tokio::test]
async fn treats_recovering_an_already_ended_turn_as_done() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.complete_turn(&turn.native_id);
    assert_eq!(harness.take_terminal().await["status"], "completed");
    within("the interruption", harness.interrupt(&turn.id, Some(true)))
        .await
        .unwrap();
    harness.start_conversation(&fake, 2).await;
}

#[tokio::test]
async fn does_not_acknowledge_stop_on_an_ended_turn_while_a_background_subagent_runs() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    fake.emit("item/started", background_child(&turn.native_id));
    harness.take_event("app_thread.created").await;
    fake.complete_turn(&turn.native_id);
    harness.take_terminal().await;
    let stopped = within("the interruption", harness.interrupt(&turn.id, Some(true))).await;
    assert!(stopped.is_err());
    assert!(harness.has_background_work().await);
}

/// A harness whose first turn ended and that holds the wake `background-wake`.
async fn harness_with_wake(fake: &Arc<FakeMuse>) -> (Harness, ProviderContinuationRequest) {
    let mut setup = setup(fake);
    let mut offers = setup.offers();
    let mut harness = setup.harness().await;
    let previous = harness.start_conversation(fake, 1).await;
    fake.complete_turn(&previous.native_id);
    harness.take_terminal().await;
    fake.emit("turn/started", json!({ "turnId": "background-wake" }));
    let offer = within("the offer", offers.recv()).await.unwrap();
    (harness, offer)
}

#[tokio::test]
async fn ends_a_compaction_whose_item_names_the_held_wake_as_its_run() {
    let fake = fake_muse();
    let (mut harness, _offer) = harness_with_wake(&fake).await;
    fake.complete_turn("background-wake");
    harness.compact(2).await;
    fake.emit(
        "item/completed",
        json!({
            "item": {
                "itemId": "manual-compact",
                "kind": "compaction",
                "revision": 1,
                "status": "completed",
                "turnId": "background-wake",
                "outcome": "compacted",
            },
        }),
    );
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["runOrdinal"], 2);
    assert_eq!(terminal["status"], "completed");
    assert!(harness.has_background_work().await);
}

#[tokio::test]
async fn drops_a_held_wake_when_stop_closes_the_compacting_host() {
    let fake = fake_muse();
    let (mut harness, continuation) = harness_with_wake(&fake).await;
    harness.compact(2).await;
    let running = harness.take_running_turn().await;
    let stopping = harness.interrupt(&str_of(&running, "id"), Some(true));
    within("the interruption", stopping).await.unwrap();
    assert!(!harness.has_background_work().await);
    assert!(
        continuation.dispatch_if_current.unwrap()(idle_dispatch())
            .await
            .is_none()
    );
}

#[tokio::test]
async fn keeps_a_running_wake_held_when_muse_declines_compaction() {
    let fake = fake_muse();
    let (mut harness, _offer) = harness_with_wake(&fake).await;
    fake.queue_response(
        "session/compact",
        Err(plain_error("command rejected: run_active")),
    );
    harness.compact(2).await;
    let terminal = harness.take_terminal().await;
    assert_eq!(terminal["status"], "failed");
    assert!(harness.has_background_work().await);
    let stopping = harness.interrupt(&str_of(&terminal, "providerTurnId"), Some(true));
    assert!(within("the interruption", stopping).await.is_err());
}

#[tokio::test]
async fn projects_native_todos_with_stable_identity_and_removes_cancelled_steps() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let native_id = &turn.native_id;
    fake.emit(
        "item/completed",
        json!({
            "turnId": native_id,
            "item": {
                "itemId": "todo-tool",
                "turnId": native_id,
                "kind": "toolCall",
                "tool": "write_todos",
                "revision": 1,
                "status": "completed",
            },
        }),
    );
    fake.emit(
        "item/started",
        json!({
            "turnId": native_id,
            "item": {
                "itemId": "reminder",
                "turnId": native_id,
                "kind": "reminderChild",
                "revision": 1,
                "status": "inProgress",
                "fallbackText": "Reminder child session",
            },
        }),
    );
    fake.emit(
        "session/todoListChanged",
        json!({
            "items": [
                { "text": " Investigate ", "status": "completed" },
                { "text": "Fix", "status": "inProgress" },
                { "text": "Discarded", "status": "cancelled" },
                { "text": "  ", "status": "pending" },
            ],
        }),
    );
    let is_todo_list = |event: &Value| event["turnItem"]["type"] == "todo_list";
    let first = harness
        .take_event_where("turn_item.updated", is_todo_list)
        .await["turnItem"]
        .clone();
    let steps: Vec<Value> = first["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| json!({ "text": step["text"], "status": step["status"] }))
        .collect();
    assert_eq!(
        steps,
        [
            json!({ "text": "Investigate", "status": "completed" }),
            json!({ "text": "Fix", "status": "running" }),
        ]
    );
    fake.emit(
        "session/todoListChanged",
        json!({
            "items": [
                { "text": "Investigate", "status": "completed" },
                { "text": "Fix", "status": "completed" },
            ],
        }),
    );
    let next = harness
        .take_event_where("turn_item.updated", is_todo_list)
        .await["turnItem"]
        .clone();
    assert_eq!(next["id"], first["id"]);
    assert_eq!(next["nodeId"], first["nodeId"]);
    assert_eq!(next["planId"], first["planId"]);
    assert!(harness.any("plan.updated", |event| {
        event["plan"]["id"] == first["planId"] && event["plan"]["status"] == "completed"
    }));
    assert!(!harness.any("turn_item.updated", |event| {
        event["turnItem"]["type"] == "dynamic_tool"
    }));
    let capabilities = harness.adapter.get_capabilities().await.unwrap();
    assert_eq!(capabilities["planning"]["emitsPlanUpdated"], true);
    assert_eq!(capabilities["planning"]["emitsTodoList"], true);
}

async fn take_retry_row(harness: &mut Harness) -> Value {
    harness
        .take_event_where("turn_item.updated", |event| {
            event["turnItem"]["type"] == "error"
        })
        .await["turnItem"]
        .clone()
}

async fn retry(
    harness: &mut Harness,
    fake: &FakeMuse,
    turn_id: &str,
    method: &str,
    record: &str,
    attempt: u64,
    params: &Value,
) -> Value {
    let scheduled = json!({
        "turnId": turn_id,
        "attempt": attempt,
        "nextAttempt": attempt + 1,
        "sourceRange": { "first": { "id": record }, "last": { "id": record } },
    });
    fake.emit(method, spread(&scheduled, params.clone()));
    take_retry_row(harness).await
}

#[tokio::test]
async fn keeps_each_retry_chain_on_one_row_that_settles_when_the_turn_moves_on() {
    const TURN: &str = "turn/retryScheduled";
    const MODEL_RETRY: &str = "turn/modelRetryScheduled";
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let id = turn.native_id.as_str();
    let timeout =
        json!({ "maxAttempts": 2, "retryDelayMs": 1000, "reason": "no first model event" });
    let turn_retry = retry(&mut harness, &fake, id, TURN, "record-1", 1, &timeout).await;
    assert_eq!(turn_retry["status"], "running");
    assert_eq!(
        turn_retry["failure"]["message"],
        "no first model event. Retrying in 1s."
    );
    assert_eq!(
        turn_retry["retry"],
        json!({ "attempt": 1, "maxAttempts": 1, "retryDelayMs": 1000 })
    );
    let http = json!({
        "maxAttempts": 10, "errorKind": "server", "httpStatus": 504, "retryDelayMs": 1000,
    });
    let model_retry = retry(&mut harness, &fake, id, MODEL_RETRY, "record-2", 1, &http).await;
    assert_eq!(
        model_retry["failure"]["message"],
        "Model request failed (HTTP 504). Retrying in 1s."
    );
    let next_chain = retry(&mut harness, &fake, id, TURN, "record-3", 1, &timeout).await;
    let ids: HashSet<String> = [&turn_retry, &model_retry, &next_chain]
        .map(|row| str_of(row, "id"))
        .into();
    assert_eq!(ids.len(), 3);
    let throttled = spread(&http, json!({ "httpStatus": 429, "retryDelayMs": 60000 }));
    let same_chain = retry(
        &mut harness,
        &fake,
        id,
        MODEL_RETRY,
        "record-4",
        2,
        &throttled,
    )
    .await;
    assert_eq!(same_chain["id"], model_retry["id"]);
    assert_eq!(
        same_chain["retry"],
        json!({ "attempt": 2, "maxAttempts": 9, "retryDelayMs": 60000 })
    );

    fake.emit(
        "item/started",
        json!({
            "turnId": id,
            "item": {
                "itemId": "answer",
                "turnId": id,
                "kind": "agentMessage",
                "revision": 1,
                "status": "inProgress",
            },
        }),
    );
    let mut recovered = Vec::new();
    for _ in 0..3 {
        let row = take_retry_row(&mut harness).await;
        recovered.push(format!(
            "{} {} {}",
            str_of(&row, "id"),
            str_of(&row, "status"),
            str_of(&row["failure"], "message")
        ));
    }
    let mut expected = [
        format!(
            "{} completed no first model event",
            str_of(&turn_retry, "id")
        ),
        format!(
            "{} completed no first model event",
            str_of(&next_chain, "id")
        ),
        format!(
            "{} completed Model request failed (HTTP 429)",
            str_of(&same_chain, "id")
        ),
    ];
    recovered.sort();
    expected.sort();
    assert_eq!(recovered, expected);

    let stalled = retry(&mut harness, &fake, id, MODEL_RETRY, "record-5", 1, &http).await;
    fake.emit(
        "turn/completed",
        json!({ "turnId": id, "terminal": "failed", "error": { "message": "Muse gave up" } }),
    );
    let stopped = take_retry_row(&mut harness).await;
    assert_eq!(stopped["id"], stalled["id"]);
    assert_eq!(stopped["status"], "interrupted");
}

#[tokio::test]
async fn opens_a_prompt_and_result_child_thread_for_a_native_subagent() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let native_id = &turn.native_id;
    fake.emit(
        "item/started",
        json!({
            "turnId": native_id,
            "item": {
                "itemId": "sub-1",
                "kind": "subagent",
                "revision": 1,
                "status": "inProgress",
                "turnId": native_id,
                "subagentId": "subagent-1",
                "controlStatus": "running",
                "childSessionId": "child-session-1",
                "objective": "Check the thing",
                "role": "general-purpose",
            },
        }),
    );
    let created = harness.take_event("app_thread.created").await["appThread"].clone();
    fake.emit(
        "item/updated",
        json!({
            "turnId": native_id,
            "item": {
                "itemId": "sub-1",
                "kind": "subagent",
                "revision": 2,
                "status": "inProgress",
                "turnId": native_id,
                "subagentId": "subagent-1",
                "controlStatus": "resultReady",
                "childSessionId": "child-session-1",
                "objective": "Check the thing",
                "result": { "summary": "All done" },
            },
        }),
    );
    let completed = harness
        .take_event_where("subagent.updated", |event| {
            event["subagent"]["status"] == "completed"
        })
        .await;
    assert_eq!(completed["subagent"]["title"], created["title"]);
    let result = harness
        .take_event_where("message.updated", |event| {
            event["message"]["threadId"] == created["id"] && event["message"]["role"] == "assistant"
        })
        .await;
    assert_eq!(result["message"]["text"], "All done");
    fake.complete_turn(native_id);
    assert_eq!(harness.take_terminal().await["status"], "completed");
}

#[tokio::test]
async fn lists_a_running_subagent_under_its_turn_items_native_id_as_muse_reveals_it() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let revisions = [
        json!({ "revision": 1, "status": "inProgress" }),
        json!({ "revision": 2, "status": "inProgress", "subagentId": "" }),
        json!({ "revision": 3, "status": "inProgress", "subagentId": "subagent-1" }),
        json!({
            "revision": 4,
            "status": "inProgress",
            "subagentId": "subagent-1",
            "childSessionId": "child-session-1",
        }),
        json!({
            "revision": 5,
            "status": "completed",
            "subagentId": "subagent-1",
            "childSessionId": "child-session-1",
        }),
    ];
    let mut listed = Vec::new();
    for fields in revisions {
        let method = if fields["revision"] == 1 {
            "item/started"
        } else {
            "item/updated"
        };
        let item = json!({ "itemId": "sub-1", "kind": "subagent", "turnId": turn.native_id });
        fake.emit(
            method,
            json!({ "turnId": turn.native_id, "item": spread(&item, fields) }),
        );
        let item = harness
            .take_event_where("turn_item.updated", |event| {
                event["turnItem"]["type"] == "subagent"
            })
            .await;
        let threads = harness.all_of("provider_thread.updated");
        let roster: Vec<Value> = threads
            .last()
            .and_then(|event| event["providerThread"]["pendingBackgroundTasks"].as_array())
            .into_iter()
            .flatten()
            .map(|task| task["taskId"].clone())
            .collect();
        listed.push(json!({
            "nativeId": item["turnItem"]["nativeItemRef"]["nativeId"],
            "roster": roster,
        }));
    }
    assert_eq!(
        listed,
        [
            json!({ "nativeId": "sub-1", "roster": ["sub-1"] }),
            json!({ "nativeId": "sub-1", "roster": ["sub-1"] }),
            json!({ "nativeId": "subagent-1", "roster": ["subagent-1"] }),
            json!({ "nativeId": "child-session-1", "roster": ["child-session-1"] }),
            json!({ "nativeId": "child-session-1", "roster": [] }),
        ]
    );
}

fn workflow_item(turn_id: &str, revision: u64, children: Value) -> Value {
    json!({
        "turnId": turn_id,
        "item": {
            "itemId": "wf-1",
            "kind": "workflow",
            "revision": revision,
            "status": "inProgress",
            "turnId": turn_id,
            "entryId": "Probe workflow",
            "children": children,
        },
    })
}

#[tokio::test]
async fn keeps_a_workflow_childs_first_label_after_later_revisions_drop_it() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let children =
        json!([{ "childId": "c1", "attempt": 1, "status": "scheduled", "label": "ping" }]);
    fake.emit("item/started", workflow_item(&turn.native_id, 1, children));
    let scheduled = harness.take_event("subagent.updated").await;
    assert_eq!(scheduled["subagent"]["title"], "ping");
    let children = json!([{ "childId": "c1", "attempt": 1, "status": "started" }]);
    fake.emit("item/updated", workflow_item(&turn.native_id, 2, children));
    let started = harness
        .take_event_where("subagent.updated", |event| {
            event["subagent"]["status"] == "running"
        })
        .await;
    assert_eq!(started["subagent"]["title"], "ping");
}

#[tokio::test]
async fn shows_a_workflow_child_that_completed_with_a_failure_kind_as_failed() {
    let fake = fake_muse();
    let mut harness = setup(&fake).harness().await;
    let turn = harness.start_conversation(&fake, 1).await;
    let children = json!([{
        "childId": "c1",
        "attempt": 1,
        "status": "finished",
        "terminal": "completed",
        "failureKind": "budget_exhausted",
    }]);
    fake.emit("item/started", workflow_item(&turn.native_id, 1, children));
    let child = harness.take_event("subagent.updated").await;
    assert_eq!(child["subagent"]["status"], "failed");
    assert_eq!(child["subagent"]["result"], "budget_exhausted");
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_a_driver_instance() {
    let fake = fake_muse();
    let host = Arc::clone(&fake);
    let create_host: CreateMuseHostFn = Arc::new(move |options, on_process_exit| {
        // The probe of an enabled instance; the fake is the host of the session alone.
        if options.read_only == Some(true) {
            let error = crate::server_sdk::MuseSdkError::new("connect", "no probe here");
            return Box::pin(async move { Err(error) });
        }
        *host.on_process_exit.lock().unwrap() = Some(on_process_exit);
        let host = Arc::clone(&host) as Arc<dyn MuseHost>;
        Box::pin(async move { Ok(host) })
    });
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_str().unwrap();
    let (env, _) = driver_env(path, create_host);
    let config = crate::provider_muse::settings::MuseSettings::default();
    let input = create_input("instance", config);
    let (instance, _snapshot) = create_muse_provider_instance(input, env).await.unwrap();
    let adapter = &*instance.orchestration_adapter;
    let model = || selection(MODEL, &[]);
    let mut session =
        WireSession::open_in(adapter, json!(path), "approval-required", model(), None)
            .await
            .unwrap();

    session.start(1, model()).await;
    let turn = fake.take_call("turn/start").await;
    let turn_id = turn.command_id();
    fake.emit("approval/requested", approval(turn_id));
    let mut events = session.accept_approval().await;
    assert_eq!(
        fake.take_call("approval/decide").await.params["choiceId"],
        "once"
    );
    fake.emit(
        "approval/resolved",
        json!({ "approvalId": "approval-1", "turnId": turn_id }),
    );
    for (method, revision, status) in [
        ("item/started", 1, "inProgress"),
        ("item/completed", 2, "completed"),
    ] {
        fake.emit(
            method,
            json!({
                "turnId": turn_id,
                "item": {
                    "itemId": "approval-1",
                    "turnId": turn_id,
                    "kind": "toolCall",
                    "tool": "bash",
                    "revision": revision,
                    "status": status,
                    "args": json!({ "command": "touch result.txt" }).to_string(),
                },
            }),
        );
    }
    fake.emit(
        "session/contextUsage",
        json!({ "windowTokens": 1_007_997, "usedTokens": 33_048, "pressure": "normal" }),
    );
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn_id,
            "terminal": "completed",
            "usage": {
                "inputTokens": 120,
                "outputTokens": 30,
                "cachedTokens": 0,
                "reasoningTokens": 10,
            },
        }),
    );
    events.extend(session.collect_turn().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    let command = last_item(&events, "command_execution");
    assert_eq!(command["status"], "completed");
    assert_eq!(command["input"], "touch result.txt");
    assert_eq!(
        last_item(&events, "approval_request")["status"],
        "completed"
    );
    let ended = last_turn(&events);
    assert_eq!(ended["tokenUsage"]["usedTokens"], 33_048);
    assert_eq!(ended["tokenUsage"]["maxTokens"], 1_007_997);
    assert_eq!(ended["turnTokenUsage"]["usageStatus"], "complete");
    assert_eq!(ended["turnTokenUsage"]["inputTokens"], 120);
    assert_eq!(ended["turnTokenUsage"]["outputTokens"], 30);

    session.start(2, model()).await;
    let turn = fake.take_call("turn/start").await;
    fake.emit(
        "turn/completed",
        json!({
            "turnId": turn.command_id(),
            "terminal": "failed",
            "error": { "message": "Provider rejected this turn" },
        }),
    );
    let failed = session.collect_turn().await.pop().unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["failure"]["message"], "Provider rejected this turn");
}
