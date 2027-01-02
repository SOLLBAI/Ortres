#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::type_complexity,
    clippy::unwrap_used
)]

//! Port of the session tests in `packages/provider-opencode/src/server/adapter.test.ts`. Events
//! are compared as the JSON they are sent as.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt, stream};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::super::abort_descendants::{
    OnDrop, OpenCodeSession, OpenCodeSessionTimeouts, lock, permission_json, settle, settled,
    spread,
};
use super::super::active_open_code_turn::{
    OPENCODE_FLAVOR, OpenCodeAdapterV2Options, OpenCodeFlavor,
};
use super::super::task_session_id::{
    OpenCodeProviderHost, OpenCodeSessionContext, OpenCodeSubscribeFn,
};
use super::OpenCodeSessionRuntime;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy,
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderAdapterV2SteerInput,
    ProviderAdapterV2TurnInput, ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_id_allocator::layer_with_legacy_subagent_threads;
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2ReadThreadSnapshotInput,
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2SessionRuntime,
    ProviderAdapterV2ThreadSnapshot,
};
use crate::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequest, ProviderContinuationRequests,
};
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_inventory::SdkCallFn;
use crate::provider_opencode::server_text_generation::OpenCodeTextFlavor;
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::provider_options::{ModelSelection, ProviderOptionSelection};
use crate::tool_output::tool_output_images;

/// Only bounds a hanging test.
const HANG: Duration = Duration::from_secs(20);
const TIME: &str = "2026-01-01T00:00:00.000Z";

type Answer = BoxFuture<'static, Result<Value, OpenCodeRuntimeError>>;
type Outcome = Result<(), ProviderAdapterV2Error>;

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

async fn join<T>(task: JoinHandle<T>) -> T {
    within("a task", task).await.unwrap()
}

/// `TestClock.adjust(0)`: lets every task that can run do so.
async fn idle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// `promiseGate`.
#[derive(Clone)]
struct Gate(watch::Sender<bool>);

impl Gate {
    fn new() -> Self {
        Self(watch::Sender::new(false))
    }

    fn open(&self) {
        settle(&self.0);
    }

    async fn wait(&self) {
        within("a gate", settled(&self.0)).await;
    }

    /// `answer`, once the gate is open.
    fn then(&self, answer: Answer) -> Answer {
        let gate = self.0.clone();
        Box::pin(async move {
            settled(&gate).await;
            answer.await
        })
    }
}

type Handled = oneshot::Sender<()>;

/// `asyncEventStream`: a pushed event counts as handled once the next one is asked for.
#[derive(Clone)]
struct NativeEvents {
    sender: Arc<Mutex<Option<mpsc::UnboundedSender<(Value, Handled)>>>>,
    receiver: Arc<Mutex<Option<mpsc::UnboundedReceiver<(Value, Handled)>>>>,
}

impl NativeEvents {
    fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded_channel();
        Self {
            sender: Arc::new(Mutex::new(Some(sender))),
            receiver: Arc::new(Mutex::new(Some(receiver))),
        }
    }

    fn close(&self) {
        lock(&self.sender).take();
    }

    fn push(&self, event: Value) -> impl Future<Output = ()> + Send + 'static {
        let (handled, done) = oneshot::channel();
        if let Some(sender) = lock(&self.sender).as_ref() {
            let _ = sender.send((event, handled));
        }
        async move {
            let _ = within("an event to be handled", done).await;
        }
    }

    fn subscribe(&self) -> OpenCodeSubscribeFn {
        let receiver = lock(&self.receiver).take().unwrap();
        let receiver = Mutex::new(Some(receiver));
        Arc::new(move || {
            let receiver = lock(&receiver).take().unwrap();
            let events = stream::unfold(
                (receiver, None::<Handled>),
                |(mut receiver, previous)| async move {
                    if let Some(previous) = previous {
                        let _ = previous.send(());
                    }
                    let (event, handled) = receiver.recv().await?;
                    Some((Ok(event), (receiver, Some(handled))))
                },
            );
            Box::pin(async move { Ok(events.boxed()) })
        })
    }
}

fn data(value: Value) -> Answer {
    Box::pin(async move { Ok(json!({ "data": value })) })
}

/// An SDK call that throws `new Error(message, { cause })`.
fn fails(message: &'static str, cause: Value) -> Answer {
    let error = OpenCodeRuntimeError::with_cause("sdk", message, message).with_cause_value(Some(
        json!({ "name": "Error", "message": message, "cause": cause }),
    ));
    Box::pin(async move { Err(error) })
}

fn hangs() -> Answer {
    Box::pin(std::future::pending())
}

fn native_session(id: &str) -> Value {
    json!({ "id": id, "time": { "created": 1, "updated": 1 } })
}

struct Options {
    /// The native session `session.create` answers with.
    session: &'static str,
    model: &'static str,
    selection: Vec<(&'static str, &'static str)>,
    interaction_mode: ProviderInteractionMode,
    attachments: Vec<Value>,
    app_context: Value,
    flavor: OpenCodeFlavor,
    exit_code: Option<BoxFuture<'static, i64>>,
    timeouts: OpenCodeSessionTimeouts,
    attachment_path: Option<&'static str>,
    extracted_text_path: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// Subagent threads stored before short ids.
    legacy_thread_ids: Vec<&'static str>,
}

impl Options {
    fn new(session: &'static str) -> Self {
        Self {
            session,
            model: "anthropic/claude-sonnet",
            selection: Vec::new(),
            interaction_mode: ProviderInteractionMode::Default,
            attachments: Vec::new(),
            app_context: Value::Null,
            flavor: OPENCODE_FLAVOR,
            exit_code: None,
            timeouts: OpenCodeSessionTimeouts::default(),
            attachment_path: None,
            extracted_text_path: None,
            legacy_thread_ids: Vec::new(),
        }
    }

    /// For a test that lets the ten seconds of a native call pass.
    fn with_short_calls(mut self) -> Self {
        self.timeouts.native_call = Duration::from_millis(100);
        self
    }
}

fn policy(runtime_mode: RuntimeMode) -> ProviderAdapterV2RuntimePolicy {
    ProviderAdapterV2RuntimePolicy {
        runtime_mode,
        interaction_mode: ProviderInteractionMode::Default,
        cwd: Some("/workspace".to_owned()),
        approval_policy: None,
        sandbox_policy: None,
        max_runtime_mode: None,
        workspace: None,
    }
}

struct EventLog {
    stream: ProviderAdapterV2EventStream,
    seen: Vec<Value>,
    /// How many of `seen` a test has taken.
    taken: usize,
}

/// `makeOpenCodeRuntimeHarness`.
struct Harness {
    native: NativeEvents,
    /// Every SDK call.
    calls: Arc<Mutex<Vec<(&'static str, Value)>>>,
    wakes: ProviderContinuationRequests,
    offered: Mutex<Vec<ProviderContinuationRequest>>,
    runtime: Arc<OpenCodeSessionRuntime>,
    provider_thread: Value,
    selection: ModelSelection,
    policy: ProviderAdapterV2RuntimePolicy,
    attachments: Vec<Value>,
    app_context: Value,
    log: tokio::sync::Mutex<EventLog>,
}

impl Harness {
    /// `respond` answers an SDK call, or leaves it to what every session needs.
    async fn open(
        options: Options,
        native: NativeEvents,
        respond: impl Fn(&str, &Value) -> Option<Answer> + Send + Sync + 'static,
    ) -> Self {
        let calls = Arc::<Mutex<Vec<(&'static str, Value)>>>::default();
        let recorded = Arc::clone(&calls);
        let session = options.session;
        let client: SdkCallFn = Arc::new(move |method, parameters| {
            let parameters = parameters.unwrap_or_default();
            lock(&recorded).push((method, parameters.clone()));
            if let Some(answer) = respond(method, &parameters) {
                return answer;
            }
            match method {
                "session.create" => data(native_session(session)),
                "session.get" | "session.update" => {
                    data(native_session(parameters["sessionID"].as_str().unwrap()))
                }
                "session.promptAsync" | "session.abort" => data(json!(true)),
                "session.children" | "session.messages" | "command.list" => data(json!([])),
                _ => fails("not scripted", Value::Null),
            }
        });
        let selection = ModelSelection {
            instance_id: "opencode".to_owned(),
            model: options.model.to_owned(),
            options: Some(
                options
                    .selection
                    .iter()
                    .map(|(id, value)| -> ProviderOptionSelection {
                        serde_json::from_value(json!({ "id": id, "value": value })).unwrap()
                    })
                    .collect(),
            ),
        };
        let mut policy = policy(RuntimeMode::FullAccess);
        policy.interaction_mode = options.interaction_mode;
        let wakes = server_provider_continuation_requests::layer();
        let attachment_path = options.attachment_path;
        let legacy_thread_ids = options.legacy_thread_ids.iter();
        let legacy_thread_ids = legacy_thread_ids.map(|id| (*id).to_owned()).collect();
        let context = OpenCodeSessionContext {
            id_allocator: Arc::new(layer_with_legacy_subagent_threads(legacy_thread_ids)),
            options: Arc::new(OpenCodeAdapterV2Options {
                instance_id: "opencode".to_owned(),
                settings: OpenCodeSettings::default(),
                environment: HashMap::new(),
                gateway: None,
                server_owner: None,
                native_event_logger: None,
                flavor: None,
            }),
            flavor: options.flavor,
            input: ProviderAdapterV2OpenSessionInput {
                thread_id: "thread".to_owned(),
                provider_session_id: "session".to_owned(),
                model_selection: selection.clone(),
                runtime_policy: policy.clone(),
                prompt_suggestions: None,
                resume_from_session: None,
                initial_native_thread_id: None,
                initial_provider_item_identity_version: None,
            },
            cwd: "/workspace".to_owned(),
            client,
            subscribe: native.subscribe(),
            url: "http://test.invalid".to_owned(),
            server_password: None,
            external: options.exit_code.is_none(),
            shared: false,
            exit_code: options.exit_code,
            shared_process_key: String::new(),
            orchestration_system_prompt: String::new(),
            mcp_server_name: None,
            message_id_clock: Arc::default(),
            host: OpenCodeProviderHost {
                cwd: "/workspace".to_owned(),
                base_dir: "/base".to_owned(),
                compatibility: Arc::new(|_, _| None),
                resolve_attachment_path: Arc::new(move |_| attachment_path.map(str::to_owned)),
                resolve_extracted_text_path: options.extracted_text_path,
            },
            continuation_requests: wakes.clone(),
            log_protocol_event: Arc::new(|_| Box::pin(async {})),
            log_warning: Arc::new(|_, _| {}),
            finalizers: Vec::new(),
        };
        let runtime = OpenCodeSession::open(context, options.timeouts)
            .await
            .unwrap();
        let provider_thread = runtime
            .ensure_thread(ProviderAdapterV2EnsureThreadInput {
                thread_id: "thread".to_owned(),
                title: None,
                model_selection: selection.clone(),
                runtime_policy: policy.clone(),
                provider_session_id: None,
                existing_provider_thread: None,
                force_new_native_thread: None,
            })
            .await
            .unwrap();
        Self {
            log: tokio::sync::Mutex::new(EventLog {
                stream: runtime.events(),
                seen: Vec::new(),
                taken: 0,
            }),
            native,
            calls,
            wakes,
            offered: Mutex::default(),
            runtime,
            provider_thread,
            selection,
            policy,
            attachments: options.attachments,
            app_context: options.app_context,
        }
    }

    /// A session whose SDK needs no script.
    async fn plain(session: &'static str) -> Self {
        Self::open(Options::new(session), NativeEvents::new(), |_, _| None).await
    }

    fn session(&self) -> &Arc<OpenCodeSession> {
        self.runtime.session()
    }

    async fn push(&self, event: Value) {
        self.native.push(event).await;
    }

    async fn push_all(&self, events: impl IntoIterator<Item = Value>) {
        for event in events {
            self.push(event).await;
        }
    }

    fn turn(&self, key: &str, text: &str) -> ProviderAdapterV2TurnInput {
        let mut input = json!({
            "appThread": {
                "id": "thread",
                "projectId": "project",
                "title": "OpenCode",
                "providerInstanceId": "opencode",
                "modelSelection": self.selection,
                "runtimeMode": "full-access",
                "interactionMode": self.policy.interaction_mode,
                "branch": null,
                "worktreePath": null,
                "activeProviderThreadId": self.provider_thread["id"],
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": "thread",
                },
                "forkedFrom": null,
                "createdBy": "user",
                "creationSource": "web",
                "createdAt": TIME,
                "updatedAt": TIME,
                "archivedAt": null,
                "settledOverride": null,
                "settledAt": null,
                "lastVisitedAt": null,
                "deletedAt": null,
            },
            "threadId": "thread",
            "runId": format!("run-{key}"),
            "runOrdinal": 1,
            "providerTurnOrdinal": 1,
            "attemptId": format!("attempt-{key}"),
            "rootNodeId": format!("node-{key}"),
            "providerThread": self.provider_thread,
            "message": user_input(&format!("message-{key}"), text, &self.attachments),
            "modelSelection": self.selection,
            "runtimePolicy": self.policy,
        });
        if !self.app_context.is_null() {
            input["appContext"] = self.app_context.clone();
        }
        serde_json::from_value(input).unwrap()
    }

    /// The run a wake asked for.
    fn wake(&self, key: &str) -> ProviderAdapterV2TurnInput {
        let mut input = json!(self.turn(key, ""));
        input["message"]["createdBy"] = json!("agent");
        input["message"]["creationSource"] = json!("provider");
        serde_json::from_value(input).unwrap()
    }

    async fn try_start(&self, input: ProviderAdapterV2TurnInput) -> Outcome {
        within("the turn's start", self.runtime.start_turn(input)).await
    }

    async fn start(&self, input: ProviderAdapterV2TurnInput) {
        self.try_start(input).await.unwrap();
    }

    fn start_task(&self, input: ProviderAdapterV2TurnInput) -> JoinHandle<Outcome> {
        tokio::spawn(self.runtime.start_turn(input))
    }

    fn steer(&self, turn: &Value, text: &str, attachments: &[Value]) -> JoinHandle<Outcome> {
        let input: ProviderAdapterV2SteerInput = serde_json::from_value(json!({
            "threadId": "thread",
            "runId": "run-main",
            "providerThread": self.provider_thread,
            "providerTurnId": turn["id"],
            "message": user_input("steer", text, attachments),
        }))
        .unwrap();
        tokio::spawn(self.runtime.steer_turn(input))
    }

    fn interrupt(&self, turn: &Value) -> JoinHandle<Outcome> {
        let input = ProviderAdapterV2InterruptInput {
            provider_thread: self.provider_thread.clone(),
            provider_turn_id: turn["id"].as_str().unwrap().to_owned(),
            request_runtime_restart: None,
        };
        tokio::spawn(self.runtime.interrupt_turn(input))
    }

    /// Stop on a thread whose turn has ended.
    fn stop(&self) -> JoinHandle<Outcome> {
        let input = ProviderAdapterV2InterruptInput {
            provider_thread: self.provider_thread.clone(),
            provider_turn_id: "provider-turn:settled".to_owned(),
            request_runtime_restart: Some(true),
        };
        tokio::spawn(self.runtime.interrupt_turn(input))
    }

    async fn resume(
        &self,
        provider_thread: &Value,
        runtime_mode: Option<RuntimeMode>,
    ) -> Result<Value, ProviderAdapterV2Error> {
        let mut input: ProviderAdapterV2ResumeThreadInput =
            serde_json::from_value(json!({ "providerThread": provider_thread })).unwrap();
        input.runtime_policy = runtime_mode.map(policy);
        within("the resumed thread", self.runtime.resume_thread(input)).await
    }

    async fn snapshot(&self) -> ProviderAdapterV2ThreadSnapshot {
        let input = ProviderAdapterV2ReadThreadSnapshotInput {
            provider_thread: self.provider_thread.clone(),
        };
        let snapshot = self.runtime.read_thread_snapshot(input);
        within("the snapshot", snapshot).await.unwrap()
    }

    async fn respond(&self, request: &Value, answer: Value) {
        let input = spread(&json!({ "requestId": request["id"] }), answer);
        let input: ProviderAdapterV2RuntimeRequestResponseInput =
            serde_json::from_value(input).unwrap();
        within("the answer", self.runtime.respond_to_runtime_request(input))
            .await
            .unwrap();
    }

    async fn has_background_work(&self) -> bool {
        self.runtime.has_pending_background_work().unwrap().await
    }

    /// The next events up to the first that `matches`, or to the end of the session.
    async fn until(&self, matches: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut log = self.log.lock().await;
        let start = log.taken;
        loop {
            if log.taken == log.seen.len() {
                match within("an event", log.stream.next()).await {
                    None => break,
                    Some(event) => log.seen.push(serde_json::to_value(event.unwrap()).unwrap()),
                }
            }
            log.taken += 1;
            if matches(&log.seen[log.taken - 1]) {
                break;
            }
        }
        log.seen[start..log.taken].to_vec()
    }

    async fn until_terminal(&self) -> Vec<Value> {
        let events = self.until(|event| event["type"] == "turn.terminal").await;
        assert_eq!(events.last().unwrap()["type"], "turn.terminal");
        events
    }

    /// The latest state of every provider turn, in the order they started.
    async fn turns(&self) -> Vec<Value> {
        idle().await;
        let mut log = self.log.lock().await;
        while let Some(Some(event)) = log.stream.next().now_or_never() {
            log.seen.push(serde_json::to_value(event.unwrap()).unwrap());
        }
        latest_turns(&log.seen)
    }

    /// `awaitLatestTurn`.
    async fn latest_turn(&self, matches: impl Fn(&Value) -> bool) -> Value {
        let mut log = self.log.lock().await;
        loop {
            let latest = latest_turns(&log.seen).pop();
            if let Some(turn) = latest.filter(&matches) {
                log.taken = log.seen.len();
                return turn;
            }
            let event = within("a provider turn", log.stream.next()).await.unwrap();
            log.seen.push(serde_json::to_value(event.unwrap()).unwrap());
        }
    }

    async fn running_turn(&self) -> Value {
        self.latest_turn(|turn| turn["status"] == "running").await
    }

    /// The parameters of every call of `method`.
    fn called(&self, method: &str) -> Vec<Value> {
        lock(&self.calls)
            .iter()
            .filter(|(called, _)| *called == method)
            .map(|(_, parameters)| parameters.clone())
            .collect()
    }

    fn prompt_ids(&self) -> Vec<String> {
        texts(&self.called("session.promptAsync"), "messageID")
    }

    fn aborted(&self) -> Vec<String> {
        texts(&self.called("session.abort"), "sessionID")
    }

    /// The continuations offered so far.
    async fn offers(&self) -> Vec<ProviderContinuationRequest> {
        idle().await;
        while let Some(request) = self.wakes.take().now_or_never() {
            lock(&self.offered).push(request);
        }
        lock(&self.offered).clone()
    }
}

fn latest_turns(events: &[Value]) -> Vec<Value> {
    let mut turns: Vec<Value> = Vec::new();
    for event in events {
        if event["type"] == "provider_turn.updated" {
            let turn = event["providerTurn"].clone();
            match turns.iter_mut().find(|known| known["id"] == turn["id"]) {
                Some(known) => *known = turn,
                None => turns.push(turn),
            }
        }
    }
    turns
}

fn texts(values: &[Value], key: &str) -> Vec<String> {
    let text = |value: &Value| value[key].as_str().unwrap().to_owned();
    values.iter().map(text).collect()
}

fn user_input(id: &str, text: &str, attachments: &[Value]) -> Value {
    json!({
        "createdBy": "user",
        "creationSource": "web",
        "messageId": id,
        "text": text,
        "attachments": attachments,
    })
}

fn event(kind: &str, properties: Value) -> Value {
    json!({ "type": kind, "properties": properties })
}

fn user(session: &str, id: &str) -> Value {
    let info = json!({ "id": id, "sessionID": session, "role": "user", "time": { "created": 1 } });
    event(
        "message.updated",
        json!({ "sessionID": session, "info": info }),
    )
}

fn assistant(session: &str, id: &str, parent: Option<&str>, completed: bool) -> Value {
    let mut info = json!({
        "id": id,
        "sessionID": session,
        "role": "assistant",
        "time": if completed {
            json!({ "created": 2, "completed": 3 })
        } else {
            json!({ "created": 2 })
        },
    });
    if let Some(parent) = parent {
        info["parentID"] = json!(parent);
    }
    event(
        "message.updated",
        json!({ "sessionID": session, "info": info }),
    )
}

fn status(session: &str, status: &str) -> Value {
    event(
        "session.status",
        json!({ "sessionID": session, "status": { "type": status } }),
    )
}

fn retry_status(session: &str, attempt: u64, message: &str, next_ms: f64, reason: &str) -> Value {
    event(
        "session.status",
        json!({
            "sessionID": session,
            "status": {
                "type": "retry",
                "attempt": attempt,
                "message": message,
                "next": next_ms,
                "action": { "reason": reason },
            },
        }),
    )
}

fn now_epoch_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

fn session_idle(session: &str) -> Value {
    event("session.idle", json!({ "sessionID": session }))
}

fn compacted(session: &str) -> Value {
    event("session.compacted", json!({ "sessionID": session }))
}

fn session_error(session: &str, name: &str, error: Value) -> Value {
    event(
        "session.error",
        json!({ "sessionID": session, "error": { "name": name, "data": error } }),
    )
}

/// `message.part.updated` of a part made of its place and `rest`.
fn part(session: &str, message: &str, id: &str, rest: Value) -> Value {
    let place = json!({ "id": id, "sessionID": session, "messageID": message });
    event(
        "message.part.updated",
        json!({ "sessionID": session, "part": spread(&place, rest) }),
    )
}

fn text_part(session: &str, message: &str, id: &str, text: &str) -> Value {
    let rest = json!({ "type": "text", "text": text, "time": { "start": 2 } });
    part(session, message, id, rest)
}

fn tool_part(session: &str, message: &str, call: &str, tool: &str, state: Value) -> Value {
    let rest = json!({ "type": "tool", "callID": call, "tool": tool, "state": state });
    part(session, message, &format!("part-{call}"), rest)
}

fn step(session: &str, message: &str, id: &str, tokens: Value) -> Value {
    let rest = json!({ "type": "step-finish", "reason": "stop", "cost": 0.01, "tokens": tokens });
    part(session, message, id, rest)
}

/// What the events of `kind` hold under `key`.
fn all(events: &[Value], kind: &str, key: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|event| event["type"] == kind)
        .map(|event| event[key].clone())
        .collect()
}

fn items(events: &[Value], kind: &str) -> Vec<Value> {
    let items = all(events, "turn_item.updated", "turnItem");
    items
        .into_iter()
        .filter(|item| item["type"] == kind)
        .collect()
}

fn column(values: &[Value], key: &str) -> Vec<Value> {
    values.iter().map(|value| value[key].clone()).collect()
}

fn is_item(event: &Value, kind: &str) -> bool {
    event["type"] == "turn_item.updated" && event["turnItem"]["type"] == kind
}

fn has_reply(events: &[Value], text: &str) -> bool {
    items(events, "assistant_message")
        .iter()
        .any(|item| item["text"] == text)
}

fn terminal(events: &[Value]) -> &Value {
    let terminal = events.iter().find(|event| event["type"] == "turn.terminal");
    terminal.expect("a terminal event")
}

fn failed_session(event: &Value) -> bool {
    event["type"] == "provider_session.updated" && event["providerSession"]["status"] == "error"
}

fn asks_to_reconnect(events: &[Value]) -> bool {
    events
        .iter()
        .filter(|event| failed_session(event))
        .any(|event| {
            let error = event["providerSession"]["lastError"].as_str();
            error.is_some_and(|error| error.contains("reconnect"))
        })
}

// adapter.test.ts:317
#[tokio::test]
async fn cleans_abandoned_native_descendants_before_registering_their_root_thread() {
    let harness = Harness::open(
        Options::new("ses_other"),
        NativeEvents::new(),
        |method, parameters| {
            (method == "session.children" && parameters["sessionID"] == "ses_abandoned")
                .then(|| data(json!([{ "id": "ses_abandoned_child" }])))
        },
    )
    .await;
    let mut abandoned = harness.provider_thread.clone();
    abandoned["nativeThreadRef"]["nativeId"] = json!("ses_abandoned");
    let interrupt = |provider_thread: Value| {
        harness
            .runtime
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread,
                provider_turn_id: "provider-turn:abandoned".to_owned(),
                request_runtime_restart: Some(true),
            })
    };
    interrupt(abandoned).await.unwrap();
    assert_eq!(harness.aborted(), ["ses_abandoned_child"]);
    // The same runtime session remains usable for another registered thread.
    interrupt(harness.provider_thread.clone()).await.unwrap();
}

// adapter.test.ts:361
#[tokio::test]
async fn normalizes_reasoning_variants_for_each_inventory_at_dispatch() {
    for (kind, request) in [
        ("empty", "prompt"),
        ("unsupported", "command"),
        ("supported", "command"),
        ("unknown", "prompt"),
        ("failure", "prompt"),
        ("unset", "prompt"),
        ("unset", "resume"),
    ] {
        let mut options = Options::new("variant");
        options.model = "opencode/big-pickle";
        if kind != "unset" {
            options.selection.push(("variant", "medium"));
        }
        options.selection.push(("agent", "plan"));
        let harness = Harness::open(
            options,
            NativeEvents::new(),
            move |method, _| match method {
                "provider.list" => {
                    let variants = match kind {
                        "failure" => return Some(fails("inventory unavailable", Value::Null)),
                        "supported" => json!({ "medium": {} }),
                        "unsupported" => json!({ "high": {} }),
                        _ => json!({}),
                    };
                    let model = json!({ "id": "big-pickle", "variants": variants });
                    let models = if kind == "unknown" {
                        json!({})
                    } else {
                        json!({ "big-pickle": model })
                    };
                    Some(data(
                        json!({ "all": [{ "id": "opencode", "models": models }] }),
                    ))
                }
                "command.list" => Some(data(json!([{ "name": "review" }]))),
                "session.command" => Some(data(json!(true))),
                _ => None,
            },
        )
        .await;
        let text = match request {
            "command" => "/review staged changes",
            "resume" => "",
            _ => "hello",
        };
        let mut input = harness.turn("main", text);
        input.resume = (request == "resume").then_some(true);
        harness.start(input).await;
        let mut inputs = harness.called("session.promptAsync");
        inputs.extend(harness.called("session.command"));
        assert_eq!(inputs.len(), 1, "{kind} {request}");
        assert_eq!(inputs[0]["agent"], "plan");
        if request == "resume" {
            assert_eq!(inputs[0]["parts"], json!([]));
        }
        let variant = matches!(kind, "supported" | "unknown" | "failure").then(|| json!("medium"));
        assert_eq!(
            inputs[0].get("variant"),
            variant.as_ref(),
            "{kind} {request}"
        );
        if kind == "unset" {
            assert!(harness.called("provider.list").is_empty());
        }
    }
}

// adapter.test.ts:453
#[tokio::test]
async fn reads_a_flavors_own_option_ids_and_reports_its_session_errors() {
    let errors = Arc::<Mutex<Vec<(String, String)>>>::default();
    let reported = Arc::clone(&errors);
    let mut options = Options::new("ses_flavor");
    options.model = "free/coder";
    options.selection = vec![("effort", "max"), ("mode", "ask")];
    options.flavor = OpenCodeFlavor {
        text: OpenCodeTextFlavor {
            driver: "acpRegistry",
            name: "Kilo Code",
            variant_option_id: "effort",
            agent_option_id: "mode",
        },
        move_session: None,
        on_session_error: Some(Arc::new(move |message: &str, model: &str| {
            lock(&reported).push((message.to_owned(), model.to_owned()));
        })),
        ..crate::provider_opencode::server_adapter::active_open_code_turn::OPENCODE_FLAVOR
    };
    let harness = Harness::open(options, NativeEvents::new(), |method, _| {
        let models = json!({ "coder": { "variants": { "max": {} } } });
        (method == "provider.list")
            .then(|| data(json!({ "all": [{ "id": "free", "models": models }] })))
    })
    .await;
    assert_eq!(harness.provider_thread["driver"], "acpRegistry");
    harness.start(harness.turn("main", "hello")).await;
    let input = &harness.called("session.promptAsync")[0];
    assert_eq!(input["variant"], "max");
    assert_eq!(input["agent"], "ask");
    let message = "maximum is 200000 tokens";
    let error = json!({ "message": message });
    harness
        .push(session_error("ses_flavor", "ContextOverflowError", error))
        .await;
    assert_eq!(
        *lock(&errors),
        [(message.to_owned(), "free/coder".to_owned())]
    );
}

#[tokio::test]
async fn names_the_flavor_in_its_errors_and_sends_no_nul() {
    let mut options = Options::new("ses_named");
    options.model = "free/coder";
    options.flavor.text.name = "Kilo Code";
    let harness = Harness::open(options, NativeEvents::new(), |_, _| None).await;
    harness.start(harness.turn("main", "a\0b")).await;
    let input = &harness.called("session.promptAsync")[0];
    assert_eq!(input["parts"][0]["text"], "ab");
    harness.native.close();
    let events = harness.until_terminal().await;
    let message = &events.last().unwrap()["failure"]["message"];
    assert_eq!(message, "Kilo Code event stream ended unexpectedly.");
}

// adapter.test.ts:508
#[tokio::test]
async fn reuses_successful_model_variants_and_retries_failed_inventories() {
    let mut options = Options::new("variant-cache");
    options.model = "opencode/big-pickle";
    options.selection = vec![("variant", "medium")];
    let reads = AtomicUsize::new(0);
    let harness = Harness::open(options, NativeEvents::new(), move |method, _| {
        if method != "provider.list" {
            return None;
        }
        let variants = match reads.fetch_add(1, Ordering::SeqCst) {
            0 => return Some(fails("inventory unavailable", Value::Null)),
            1 => json!({}),
            _ => json!({ "medium": {} }),
        };
        let models = json!({ "big-pickle": { "variants": variants } });
        Some(data(
            json!({ "all": [{ "id": "opencode", "models": models }] }),
        ))
    })
    .await;
    for (has_variant, inventory_calls) in [(true, 1), (false, 2), (false, 2)] {
        harness.start(harness.turn("main", "hello")).await;
        let input = harness.called("session.promptAsync").pop().unwrap();
        let prompt_id = input["messageID"].as_str().unwrap();
        harness.push(user("variant-cache", prompt_id)).await;
        harness.push(session_idle("variant-cache")).await;
        harness.until_terminal().await;
        assert_eq!(input.get("variant").is_some(), has_variant);
        assert_eq!(harness.called("provider.list").len(), inventory_calls);
    }
}

// adapter.test.ts:584
#[tokio::test]
async fn keeps_queued_steers_behind_a_cold_catalog_lookup_and_cancels_them_on_stop() {
    let mut options = Options::new("catalog-admission");
    options.model = "opencode/big-pickle";
    options.selection = vec![("variant", "medium")];
    let calls = Arc::<Mutex<Vec<&'static str>>>::default();
    let recorded = Arc::clone(&calls);
    let catalog_started = Gate::new();
    let started = catalog_started.clone();
    let harness = Harness::open(
        options,
        NativeEvents::new(),
        move |method, _| match method {
            "provider.list" => {
                lock(&recorded).push("catalog");
                started.open();
                let recorded = Arc::clone(&recorded);
                Some(Box::pin(async move {
                    let _aborted = OnDrop::new(|| lock(&recorded).push("catalog-aborted"));
                    std::future::pending().await
                }))
            }
            "session.promptAsync" => {
                lock(&recorded).push("prompt");
                None
            }
            "session.abort" => {
                lock(&recorded).push("abort");
                None
            }
            _ => None,
        },
    )
    .await;
    let start = harness.start_task(harness.turn("main", "hello"));
    catalog_started.wait().await;
    let turn = harness.running_turn().await;
    let first = harness.steer(&turn, "first follow-up", &[]);
    let second = harness.steer(&turn, "second follow-up", &[]);
    idle().await;
    assert_eq!(*lock(&calls), ["catalog"]);

    join(harness.interrupt(&turn)).await.unwrap();
    join(start).await.unwrap();
    assert!(join(first).await.is_err());
    assert!(join(second).await.is_err());
    assert_eq!(*lock(&calls), ["catalog", "catalog-aborted", "abort"]);
}

// adapter.test.ts:671
#[tokio::test]
async fn reports_readable_and_sanitized_session_and_turn_failures() {
    for (sample, expected) in [
        (
            json!({
                "message": "<none>",
                "statusCode": 503,
                "responseBody": "<title> Service\n unavailable </title>",
            }),
            "Service unavailable (HTTP 503).",
        ),
        (
            json!({
                "message": " <NoNe> ",
                "statusCode": 502,
                "responseBody": "bad gateway",
            }),
            "The model provider failed the request (HTTP 502).",
        ),
        (
            json!({ "message": "<none>" }),
            "The model provider failed the request and did not include an error message.",
        ),
        (
            json!({
                "message": "provider says no",
                "statusCode": 503,
                "responseBody": "<title>Unavailable</title>",
            }),
            "provider says no",
        ),
        (
            json!({
                "message": "<none>",
                "statusCode": 503,
                "responseBody":
                    "<title>https://user:secret@example.com/error?token=secret</title>",
            }),
            "https://example.com/error (HTTP 503).",
        ),
    ] {
        let harness = Harness::plain("root").await;
        harness.start(harness.turn("main", "hello")).await;
        harness
            .push(session_error("root", "APIError", sample))
            .await;
        let events = harness.until_terminal().await;
        let session = all(&events, "provider_session.updated", "providerSession").pop();
        assert_eq!(session.unwrap()["lastError"], expected);
        assert_eq!(terminal(&events)["failure"]["message"], expected);
    }
}

// adapter.test.ts:732
#[tokio::test]
async fn classifies_api_error_429_as_a_usage_limit() {
    let harness = Harness::plain("root").await;
    harness.start(harness.turn("main", "hello")).await;
    let error = json!({
        "message": "Provider rejected request",
        "statusCode": 429,
        "isRetryable": true,
    });
    harness.push(session_error("root", "APIError", error)).await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["failure"]["class"], "usage_limit");
}

#[tokio::test]
async fn classifies_an_overloaded_api_error_429_as_a_provider_error() {
    let harness = Harness::plain("root").await;
    harness.start(harness.turn("main", "hello")).await;
    let error = json!({
        "message": "The inference service is overloaded. Please try again later.",
        "statusCode": 429,
        "isRetryable": true,
        "responseBody": "{\"error\":{\"type\":\"server_error\"}}",
    });
    harness.push(session_error("root", "APIError", error)).await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["failure"]["class"], "provider_error");
}

#[tokio::test]
async fn classifies_a_quota_api_error_429_as_a_usage_limit() {
    let harness = Harness::plain("root").await;
    harness.start(harness.turn("main", "hello")).await;
    let error = json!({
        "message": "You've hit your usage limit",
        "statusCode": 429,
        "isRetryable": false,
        "responseBody": "{\"error\":{\"type\":\"insufficient_quota\",\"code\":\"quota_exceeded\"}}",
    });
    harness.push(session_error("root", "APIError", error)).await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["failure"]["class"], "usage_limit");
}

#[tokio::test]
async fn reports_open_code_retry_as_a_visible_turn_item() {
    let harness = Harness::plain("root").await;
    harness.start(harness.turn("main", "hello")).await;
    let next = now_epoch_millis() + 30_000.0;
    harness
        .push(retry_status(
            "root",
            2,
            "Rate limit exceeded. Resets at 2026-12-19T16:21:00-06:00.",
            next,
            "account_rate_limit",
        ))
        .await;
    let events = harness
        .until(|event| {
            event["type"] == "turn_item.updated"
                && event["turnItem"]["type"] == "error"
                && event["turnItem"]["title"] == "Provider retry"
        })
        .await;
    let item = all(&events, "turn_item.updated", "turnItem").pop().unwrap();
    assert_eq!(item["status"], "running");
    assert_eq!(item["retry"]["attempt"], 2);
    assert!(item["retry"]["retryDelayMs"].as_u64().unwrap() > 0);
    assert_eq!(item["failure"]["class"], "usage_limit");
    assert_eq!(item["failure"]["resetAt"], "2026-12-19T22:21:00.000Z");
}

#[tokio::test]
async fn a_429_usage_limit_keeps_the_reset_time_from_the_retry() {
    let harness = Harness::plain("root").await;
    harness.start(harness.turn("main", "hello")).await;
    let next = now_epoch_millis() + 30_000.0;
    harness
        .push(retry_status(
            "root",
            2,
            "Rate limit exceeded. Resets at 2026-12-19T16:21:00-06:00.",
            next,
            "account_rate_limit",
        ))
        .await;
    harness
        .push(session_error(
            "root",
            "APIError",
            json!({ "message": "Rate limit exceeded", "statusCode": 429 }),
        ))
        .await;
    let events = harness.until_terminal().await;
    let terminal = terminal(&events);
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    assert_eq!(terminal["failure"]["resetAt"], "2026-12-19T22:21:00.000Z");
}

/// The rules a policy gives a root session.
fn rules(harness: &Harness, mode: RuntimeMode) -> Value {
    let rules = harness.session().permission_rules(&json!(policy(mode)));
    json!(permission_json(&rules))
}

fn permission_action(rules: &Value, permission: &str) -> Value {
    let rule = rules
        .as_array()
        .unwrap()
        .iter()
        .rfind(|rule| rule["permission"] == "*" || rule["permission"] == permission);
    rule.unwrap()["action"].clone()
}

// adapter.test.ts:774
#[tokio::test]
async fn applies_a_changed_runtime_policy_to_the_session_on_resume_and_turn_start() {
    let permission = Arc::new(Mutex::new(Value::Null));
    let stored = Arc::clone(&permission);
    let harness = Harness::open(
        Options::new("root"),
        NativeEvents::new(),
        move |method, parameters| {
            let mut session = native_session("root");
            match method {
                // `session.get` keeps answering with what the session was created with.
                "session.create" => *lock(&stored) = parameters["permission"].clone(),
                "session.get" => {}
                _ => return None,
            }
            session["permission"] = lock(&stored).clone();
            Some(data(session))
        },
    )
    .await;
    let thread = harness.provider_thread.clone();
    let full_access = rules(&harness, RuntimeMode::FullAccess);
    let supervised = rules(&harness, RuntimeMode::ApprovalRequired);
    assert_ne!(full_access, supervised);
    harness
        .resume(&thread, Some(RuntimeMode::FullAccess))
        .await
        .unwrap();
    assert!(harness.called("session.update").is_empty());

    harness
        .resume(&thread, Some(RuntimeMode::ApprovalRequired))
        .await
        .unwrap();
    let to_supervised = json!({ "sessionID": "root", "permission": supervised });
    assert_eq!(
        harness.called("session.update"),
        std::slice::from_ref(&to_supervised)
    );

    harness.start(harness.turn("main", "hello")).await;
    let to_full_access = json!({ "sessionID": "root", "permission": full_access });
    assert_eq!(
        harness.called("session.update"),
        [to_supervised, to_full_access]
    );
}

fn task_state(status: &str, child: &str, extra: Value) -> Value {
    let state = json!({
        "status": status,
        "input": { "description": "Explore", "prompt": "look around", "subagent_type": "general" },
        "title": "Explore",
        "metadata": { "parentSessionId": "ses_root", "sessionId": child },
        "time": { "start": 3 },
    });
    spread(&state, extra)
}

// adapter.test.ts:827
#[tokio::test]
async fn applies_a_changed_runtime_policy_to_existing_subagent_sessions() {
    let (root, child) = ("ses_root", "ses_child");
    let task_deny = json!([{ "permission": "task", "pattern": "*", "action": "deny" }]);
    let permissions = Arc::new(Mutex::new(HashMap::from([(
        child.to_owned(),
        task_deny.clone(),
    )])));
    let fail_next_child_update = Arc::new(AtomicBool::new(false));
    let updates = Arc::<Mutex<Vec<Value>>>::default();
    let (native, fail_next, updated) = (
        Arc::clone(&permissions),
        Arc::clone(&fail_next_child_update),
        Arc::clone(&updates),
    );
    let harness = Harness::open(
        Options::new(root),
        NativeEvents::new(),
        move |method, input| {
            let id = input["sessionID"].as_str().unwrap_or_default();
            match method {
                "session.get" => {
                    let mut session = native_session(id);
                    if id == child {
                        session["parentID"] = json!(root);
                    }
                    if let Some(permission) = lock(&native).get(id) {
                        session["permission"] = permission.clone();
                    }
                    Some(data(session))
                }
                "session.update" => {
                    if id == child && fail_next.swap(false, Ordering::SeqCst) {
                        return Some(fails("child update failed", Value::Null));
                    }
                    lock(&native).insert(id.to_owned(), input["permission"].clone());
                    lock(&updated).push(input.clone());
                    None
                }
                _ => None,
            }
        },
    )
    .await;
    let thread = harness.provider_thread.clone();
    let child_updates = || {
        let updates = lock(&updates);
        let updates = updates.iter().filter(|update| update["sessionID"] == child);
        updates
            .map(|update| update["permission"].clone())
            .collect::<Vec<_>>()
    };
    lock(&permissions).insert(root.to_owned(), rules(&harness, RuntimeMode::FullAccess));
    harness.start(harness.turn("main", "hello")).await;
    let running = task_state("running", child, json!({}));
    harness
        .push(tool_part(
            root,
            "msg_root_assistant",
            "call_task",
            "task",
            running,
        ))
        .await;
    assert_eq!(
        permission_action(child_updates().last().unwrap(), "bash"),
        "allow"
    );

    let supervised = Some(RuntimeMode::ApprovalRequired);
    harness.resume(&thread, supervised).await.unwrap();
    let child_rules = child_updates();
    assert_eq!(child_rules.len(), 2);
    assert_eq!(permission_action(&child_rules[1], "bash"), "ask");
    assert_eq!(permission_action(&child_rules[1], "task"), "deny");
    let denied = super::permission_ruleset(Some(&task_deny)).unwrap();
    let supervised_policy = json!(policy(RuntimeMode::ApprovalRequired));
    let expected = harness
        .session()
        .child_permission_rules(&supervised_policy, &denied, &[]);
    assert_eq!(child_rules[1], json!(permission_json(&expected)));

    harness
        .resume(&thread, Some(RuntimeMode::FullAccess))
        .await
        .unwrap();
    assert_eq!(
        permission_action(&lock(&permissions)[child], "bash"),
        "allow"
    );

    fail_next_child_update.store(true, Ordering::SeqCst);
    assert!(harness.resume(&thread, supervised).await.is_err());
    harness.resume(&thread, supervised).await.unwrap();
    let permissions = lock(&permissions);
    assert_eq!(permission_action(&permissions[child], "bash"), "ask");
    assert_eq!(permission_action(&permissions[child], "task"), "deny");
}

// adapter.test.ts:930
#[tokio::test]
async fn normalizes_open_code_step_usage() {
    for ending in ["completed", "failed", "unavailable"] {
        let harness = Harness::open(Options::new("root"), NativeEvents::new(), |method, _| {
            let limit = json!({ "limit": { "context": 200_000, "output": 8_000 } });
            let models = json!({ "claude-sonnet": limit });
            (method == "provider.list")
                .then(|| data(json!({ "all": [{ "id": "anthropic", "models": models }] })))
        })
        .await;
        harness.start(harness.turn("main", "hello")).await;
        let prompt_id = harness.prompt_ids().remove(0);
        harness.push(user("root", &prompt_id)).await;
        let step = |id: &str, message: &str| {
            let cache = json!({ "read": 3, "write": 4 });
            let tokens = json!({ "input": 10, "output": 5, "reasoning": 2, "cache": cache });
            step("root", message, id, tokens)
        };
        if ending != "unavailable" {
            let removed = json!({ "sessionID": "root", "messageID": "assistant", "partID": "one" });
            harness
                .push_all([
                    step("one", "assistant"),
                    assistant("root", "assistant", Some(&prompt_id), false),
                    step("one", "assistant"),
                    step("two", "assistant"),
                    event("message.part.removed", removed),
                    assistant("root", "old-assistant", Some("old-prompt"), false),
                    step("old", "old-assistant"),
                ])
                .await;
        }
        if ending == "failed" {
            let error = json!({ "message": "failed" });
            harness
                .push(session_error("root", "UnknownError", error))
                .await;
        } else {
            harness
                .push_all([status("root", "busy"), status("root", "idle")])
                .await;
        }
        let events = harness.until_terminal().await;
        let turn = all(&events, "provider_turn.updated", "providerTurn")
            .pop()
            .unwrap();
        let expected = if ending == "unavailable" {
            json!({
                "usageStatus": "unavailable",
                "usageScope": "main_agent",
                "hasSubagents": false,
            })
        } else {
            json!({
                "usageStatus": if ending == "completed" { "complete" } else { "partial" },
                "usageScope": "main_agent",
                "inputTokens": 34,
                "cachedInputTokens": 6,
                "cacheCreationTokens": 8,
                "outputTokens": 14,
                "reasoningTokens": 4,
                "hasSubagents": false,
            })
        };
        assert_eq!(turn["turnTokenUsage"], expected, "{ending}");
        // The thread's context window reads tokenUsage: the last step's context fill.
        if ending == "completed" {
            assert_eq!(turn["tokenUsage"]["usedTokens"], 22);
            assert_eq!(turn["tokenUsage"]["maxTokens"], 200_000);
        }
    }
}

// adapter.test.ts:1079
// OpenCode 1.18.18 reports a context overflow as session.error, then auto-compacts and continues.
#[tokio::test]
async fn keeps_a_turn_running_through_a_context_overflow_that_open_code_auto_compacts() {
    let harness = Harness::plain("root").await;
    harness.start(harness.turn("main", "hello")).await;
    let prompt_id = harness.prompt_ids().remove(0);
    let message = "This model's maximum context length is 131070 tokens. However, your messages resulted in 140049 tokens.";
    let reply = "post-compaction-assistant";
    harness
        .push_all([
            user("root", &prompt_id),
            status("root", "busy"),
            session_error(
                "root",
                "ContextOverflowError",
                json!({ "message": message }),
            ),
            compacted("root"),
            status("root", "busy"),
            text_part(
                "root",
                reply,
                "post-compaction-text",
                "Post-compaction step",
            ),
            assistant("root", reply, Some(&prompt_id), true),
            status("root", "idle"),
        ])
        .await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "completed");
    assert!(has_reply(&events, "Post-compaction step"));
}

// adapter.test.ts:1181
#[tokio::test]
async fn drops_context_usage_carried_over_from_before_a_completed_compaction() {
    let harness = Harness::plain("root").await;
    let usage = json!({ "contextUsage": { "usedTokens": 150_000, "maxTokens": 160_000 } });
    let carried = spread(&harness.provider_thread, usage);
    let inherited = harness.resume(&carried, None).await.unwrap();
    let mut input = harness.turn("main", "hello");
    input.provider_thread = inherited;
    harness.start(input).await;
    let prompt_id = harness.prompt_ids().remove(0);
    let cache = json!({ "read": 0, "write": 0 });
    let tokens = json!({ "input": 150_000, "output": 40, "reasoning": 0, "cache": cache });
    harness
        .push_all([
            user("root", &prompt_id),
            status("root", "busy"),
            assistant("root", "assistant", Some(&prompt_id), false),
            step("root", "assistant", "pre-compaction-step", tokens),
            compacted("root"),
            status("root", "idle"),
        ])
        .await;
    let events = harness.until_terminal().await;
    let thread = all(&events, "provider_thread.updated", "providerThread")
        .pop()
        .unwrap();
    assert_eq!(thread.get("contextUsage"), Some(&Value::Null));
    let turns = all(&events, "provider_turn.updated", "providerTurn");
    let settled = turns
        .iter()
        .rfind(|turn| !turn["completedAt"].is_null())
        .unwrap();
    assert_eq!(settled.get("tokenUsage"), None);
}

// adapter.test.ts:1269
#[tokio::test]
async fn fails_an_explicit_compaction_that_open_code_reports_as_a_context_overflow() {
    let message = "This model's maximum context length is 131070 tokens.";
    let native = NativeEvents::new();
    let events = native.clone();
    let harness = Harness::open(Options::new("root"), native, move |method, _| {
        let error = json!({ "message": message });
        let overflow = session_error("root", "ContextOverflowError", error);
        (method == "session.summarize").then(|| -> Answer {
            let handled = events.push(overflow);
            Box::pin(async move {
                handled.await;
                Ok(json!({ "data": true }))
            })
        })
    })
    .await;
    harness.start(harness.turn("main", "/compact")).await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["failure"]["message"], message);
    assert!(items(&events, "compaction").is_empty());
}

// adapter.test.ts:1313
#[tokio::test]
async fn preserves_native_multi_select_and_custom_answer_flags_through_a_live_reply() {
    let harness = Harness::open(Options::new("root"), NativeEvents::new(), |method, _| {
        (method == "question.reply").then(|| data(json!(true)))
    })
    .await;
    harness.start(harness.turn("main", "hello")).await;
    let question = json!({
        "header": "Drinks",
        "question": "Which drinks?",
        "multiple": true,
        "custom": false,
        "options": [
            { "label": "Tea", "description": "Hot" },
            { "label": "Water", "description": "Cold" },
        ],
    });
    let asked = json!({ "id": "question", "sessionID": "root", "questions": [question] });
    harness.push(event("question.asked", asked)).await;
    let events = harness
        .until(|event| event["type"] == "runtime_request.updated")
        .await;
    let item = &items(&events, "user_input_request")[0];
    assert_eq!(item["questions"][0]["multiSelect"], true);
    assert_eq!(item["questions"][0]["allowCustomAnswer"], false);
    let request = &events.last().unwrap()["runtimeRequest"];
    let answers = json!({ "question-0-drinks": ["Tea", "Water"] });
    harness
        .respond(request, json!({ "answers": answers }))
        .await;
    assert_eq!(
        harness.called("question.reply")[0]["answers"],
        json!([["Tea", "Water"]])
    );
}

// adapter.test.ts:1388
#[tokio::test]
async fn preserves_tool_lifecycle_approval_kinds_and_late_assistant_text() {
    let (root, late) = ("native-opencode-tool-lifecycle", "late-assistant");
    let harness = Harness::plain(root).await;
    harness.start(harness.turn("main", "hello")).await;
    let pwd = json!({ "command": "pwd" });
    let working = [
        json!({ "status": "pending", "input": pwd, "raw": "" }),
        json!({
            "status": "running",
            "input": pwd,
            "title": "Working directory",
            "time": { "start": 1 },
        }),
        json!({
            "status": "completed",
            "input": pwd,
            "output": "/repo\n",
            "title": "Working directory",
            "metadata": {},
            "time": { "start": 1, "end": 2 },
        }),
    ];
    let ended = [
        json!({
            "status": "error",
            "input": pwd,
            "error": "Command failed",
            "time": { "start": 3, "end": 4 },
        }),
        json!({
            "status": "error",
            "input": { "command": "sleep 60" },
            "error": "Interrupted",
            "metadata": { "interrupted": true },
            "time": { "start": 5, "end": 6 },
        }),
        // OpenCode 1.3 reports a stopped tool only through this message.
        json!({
            "status": "error",
            "input": { "command": "sleep 90" },
            "error": "Tool execution aborted",
            "time": { "start": 6, "end": 7 },
        }),
    ];
    for state in working {
        harness
            .push(tool_part(root, late, "call-working", "bash", state))
            .await;
    }
    for (index, state) in ended.into_iter().enumerate() {
        let call = format!("call-ended-{index}");
        harness
            .push(tool_part(root, late, &call, "bash", state))
            .await;
    }
    for error in ["Task cancelled", "Task failed"] {
        let state = json!({
            "status": "error",
            "input": {
                "description": "Sleep task",
                "prompt": "sleep 120",
                "subagent_type": "general",
            },
            "error": error,
            "time": { "start": 7, "end": 8 },
        });
        harness
            .push(tool_part(root, late, error, "task", state))
            .await;
    }
    let exit = json!({
        "status": "completed",
        "input": { "command": "vp test" },
        "output": "1 failed\n",
        "title": "Run tests",
        "metadata": { "output": "1 failed\n", "exit": 1, "truncated": false },
        "time": { "start": 4, "end": 5 },
    });
    let read = json!({ "status": "pending", "input": { "filePath": "/outside/file" }, "raw": "" });
    let permission = json!({
        "id": "read-permission",
        "sessionID": root,
        "permission": "external_directory",
        "patterns": ["/outside/*"],
        "always": [],
        "metadata": {},
        "tool": { "messageID": late, "callID": "call-read" },
    });
    harness
        .push_all([
            tool_part(root, late, "call-exit", "bash", exit),
            tool_part(root, late, "call-read", "read", read),
            event("permission.asked", permission),
            text_part(root, late, "part-text", "Tool results received"),
            assistant(root, late, None, true),
            compacted(root),
        ])
        .await;
    let events = harness.until(|event| is_item(event, "compaction")).await;
    let commands = items(&events, "command_execution");
    assert_eq!(
        column(&commands, "status"),
        [
            "pending",
            "running",
            "completed",
            "failed",
            "interrupted",
            "interrupted",
            "failed"
        ]
    );
    assert_eq!(
        column(&commands, "input"),
        [
            "pwd", "pwd", "pwd", "pwd", "sleep 60", "sleep 90", "vp test"
        ]
    );
    assert_eq!(commands[2]["output"], "/repo\n");
    assert_eq!(commands[3]["output"], "Command failed");
    assert_eq!(commands[6]["exitCode"], 1);
    let nodes = all(&events, "node.updated", "node");
    let node = nodes
        .iter()
        .rfind(|node| node["id"] == commands[6]["nodeId"]);
    assert_eq!(node.unwrap()["status"], "failed");
    assert_eq!(
        column(&items(&events, "subagent"), "status"),
        ["interrupted", "failed"]
    );
    assert_eq!(
        column(&all(&events, "subagent.updated", "subagent"), "status"),
        ["interrupted", "failed"]
    );
    let requests = all(&events, "runtime_request.updated", "runtimeRequest");
    assert!(
        requests
            .iter()
            .any(|request| request["kind"] == "file-read")
    );
    let replies = items(&events, "assistant_message");
    assert_eq!(replies.last().unwrap()["text"], "Tool results received");
    assert_eq!(replies.last().unwrap()["status"], "completed");
}

#[path = "adapter_connection_tests.rs"]
mod adapter_connection_tests;
#[path = "adapter_wake_tests.rs"]
mod adapter_wake_tests;

// adapter.test.ts:2805
// OpenCode 1.18.32 background tasks complete at launch; children stay busy after root settlement.
#[tokio::test]
async fn keeps_a_background_tasks_subagent_running_until_its_child_ends() {
    let (root, child) = ("ses_root", "ses_child");
    for (ending, outcome) in [
        ("idle", "completed"),
        ("abort", "interrupted"),
        ("error", "failed"),
        ("stop", "interrupted"),
        ("stop-failure", "interrupted"),
    ] {
        let harness = Harness::open(
            Options::new(root),
            NativeEvents::new(),
            move |method, input| {
                let is_root = input["sessionID"] == root;
                match method {
                    "session.get" => Some(data(spread(
                        &native_session(child),
                        json!({ "parentID": root, "permission": [] }),
                    ))),
                    "session.abort" if ending == "stop-failure" && is_root => {
                        Some(fails("root abort failed", Value::Null))
                    }
                    "session.children" if is_root => Some(data(json!([{ "id": child }]))),
                    _ => None,
                }
            },
        )
        .await;
        harness.start(harness.turn("main", "hello")).await;
        let prompt_id = harness.prompt_ids().remove(0);
        let metadata = json!({ "parentSessionId": root, "sessionId": child, "background": true });
        let running = task_state("running", child, json!({ "metadata": metadata }));
        let completed = task_state(
            "completed",
            child,
            json!({
                "metadata": metadata,
                "time": { "start": 3, "end": 3 },
                "output": "Background task started",
            }),
        );
        let task = |state| tool_part(root, "msg_root_assistant", "call_task", "task", state);
        let info = spread(&native_session(child), json!({ "parentID": root }));
        harness
            .push_all([
                user(root, &prompt_id),
                status(root, "busy"),
                event(
                    "session.created",
                    json!({ "sessionID": child, "info": info }),
                ),
                task(running),
            ])
            .await;
        let starts = !matches!(ending, "stop" | "stop-failure" | "error");
        if starts {
            harness.push(user(child, "msg_child_prompt")).await;
        }
        harness.push(task(completed)).await;
        if starts {
            harness.push(status(child, "busy")).await;
        }
        harness.push(status(root, "idle")).await;
        assert_eq!(
            harness.has_background_work().await,
            starts,
            "a running child pins idle release"
        );
        if matches!(ending, "stop" | "stop-failure") {
            if ending == "stop-failure" {
                harness
                    .push_all([user(root, "msg_wake"), status(root, "busy")])
                    .await;
            }
            let stopped = join(harness.stop()).await;
            assert_eq!(stopped.is_err(), ending == "stop-failure");
            assert!(
                harness.aborted().iter().any(|aborted| aborted == child),
                "root abort failure must not skip native child cleanup"
            );
        } else {
            match ending {
                "abort" => {
                    let aborted = session_error(child, "MessageAbortedError", json!({}));
                    harness.push(aborted).await;
                }
                "error" => {
                    let error = json!({ "message": "model unavailable" });
                    harness
                        .push(session_error(child, "UnknownError", error))
                        .await;
                }
                _ => {}
            }
            harness
                .push_all([status(child, "idle"), session_idle(child)])
                .await;
        }
        assert!(
            !harness.has_background_work().await,
            "an idle child must not pin idle release"
        );
        let events = harness
            .until(|event| is_item(event, "subagent") && event["turnItem"]["status"] != "running")
            .await;
        let seen: Vec<String> = events
            .iter()
            .filter_map(|event| match event["type"].as_str()? {
                "subagent.updated" => Some(format!(
                    "subagent {}",
                    event["subagent"]["status"].as_str()?
                )),
                "turn.terminal" => Some(format!("root turn {}", event["status"].as_str()?)),
                _ => None,
            })
            .collect();
        let outcome = format!("subagent {outcome}");
        assert_eq!(
            seen,
            [
                "subagent running",
                "subagent running",
                "root turn completed",
                &outcome
            ],
            "{ending}"
        );
    }
}

// adapter.test.ts:2974
// After a restart the adapter no longer holds the child, so its earlier turns come from OpenCode.
#[tokio::test]
async fn appends_a_resumed_task_childs_turn_after_its_earlier_turns() {
    let (root, child) = ("ses_root", "ses_child");
    for restarted in [false, true] {
        let harness = Harness::open(Options::new(root), NativeEvents::new(), move |method, _| {
            match method {
                "session.get" => Some(data(spread(
                    &native_session(child),
                    json!({ "parentID": root, "permission": [] }),
                ))),
                // OpenCode may have stored the resume prompt before its event reaches the
                // adapter.
                "session.messages" => Some(data(json!([
                    { "info": { "id": "msg_child_first", "role": "user" }, "parts": [] },
                    { "info": { "id": "msg_child_resume", "role": "user" }, "parts": [] },
                ]))),
                _ => None,
            }
        })
        .await;
        harness.start(harness.turn("main", "hello")).await;
        let prompt_id = harness.prompt_ids().remove(0);
        let task = |call: &str, state| tool_part(root, "msg_root_assistant", call, "task", state);
        harness
            .push_all([user(root, &prompt_id), status(root, "busy")])
            .await;
        if !restarted {
            let ended = json!({ "time": { "start": 3, "end": 4 }, "output": "done" });
            harness
                .push_all([
                    task("first", task_state("running", child, json!({}))),
                    user(child, "msg_child_first"),
                    status(child, "busy"),
                    status(child, "idle"),
                    session_idle(child),
                    task("first", task_state("completed", child, ended)),
                ])
                .await;
        }
        // The lead resumes the same child session by passing its task_id.
        let input = json!({ "input": {
            "description": "Explore",
            "prompt": "look around",
            "subagent_type": "general",
            "task_id": child,
        } });
        harness
            .push_all([
                task("resume", task_state("running", child, input)),
                user(child, "msg_child_resume"),
                status(child, "busy"),
            ])
            .await;
        let turns: Vec<Value> = harness
            .turns()
            .await
            .into_iter()
            .filter(|turn| turn["providerThreadId"].as_str().unwrap().contains(child))
            .collect();
        let threads: HashSet<String> = texts(&turns, "providerThreadId").into_iter().collect();
        assert_eq!(threads.len(), 1);
        let ordinals = if restarted { vec![2] } else { vec![1, 2] };
        assert_eq!(column(&turns, "ordinal"), ordinals);
    }
}

fn completed_tool(input: Value, output: &str, title: &str) -> Value {
    json!({
        "status": "completed",
        "input": input,
        "output": output,
        "title": title,
        "metadata": {},
        "time": { "start": 1, "end": 2 },
    })
}

#[tokio::test]
async fn a_call_marked_as_pruned_in_a_later_turn_stays_with_its_own() {
    let harness = Harness::plain("prune").await;
    harness.start(harness.turn("main", "hello")).await;
    let sent = completed_tool(json!({ "message": "Done" }), "Posted", "Send");
    let mut pruned = sent.clone();
    pruned["time"]["compacted"] = json!(3);
    harness
        .push(tool_part("prune", "earlier", "old", "team_send", pruned))
        .await;
    harness
        .push(tool_part("prune", "answer", "new", "team_send", sent))
        .await;
    let events = harness.until(|event| is_item(event, "dynamic_tool")).await;
    let calls = items(&events, "dynamic_tool");
    assert_eq!(calls.len(), 1);
    assert!(calls[0]["nativeItemRef"].to_string().contains("part-new"));
}

// adapter.test.ts:3093
#[tokio::test]
async fn projects_open_code_read_output_and_search_titles_from_native_tool_calls() {
    let directory = "<path>/workspace/src</path>\n<type>directory</type>\n<entries>\nenv.ts\nlib/\n\n(2 entries)\n</entries>";
    let file = "<path>/workspace/src/env.ts</path>\n<type>file</type>\n<content>\n1: hello\n2: </content> literal\n3: world\n</content>";
    let with_instructions = "<path>/workspace/src/env.ts</path>\n<type>file</type>\n<content>1: hello\n\n(End of file - total 1 lines)\n</content>\n\n<system-reminder>\nProject instructions\n</system-reminder>";
    let missing_path = &directory[directory.find("<type>").unwrap()..];
    let missing_close = &file[..file.rfind("\n</content>").unwrap()];
    let plain = "---\nfile body";
    let env = json!({ "filePath": "/workspace/src/env.ts" });
    let src = json!({ "filePath": "/workspace/src" });
    let calls = [
        ("read", json!({ "filePath": "src/env.ts" }), plain),
        ("read", src.clone(), directory),
        ("read", env.clone(), file),
        ("read", env.clone(), with_instructions),
        ("read", src.clone(), missing_path),
        ("read", env, missing_close),
        ("custom_read", src, directory),
        (
            "grep",
            json!({ "pattern": "TODO", "path": "apps/web" }),
            plain,
        ),
        (
            "websearch",
            json!({ "query": "OpenCode documentation" }),
            plain,
        ),
        (
            "glob",
            json!({ "pattern": "missing", "path": "apps/web" }),
            "",
        ),
        ("codesearch", json!({}), " \n\t"),
    ];
    let harness = Harness::open(Options::new("search"), NativeEvents::new(), |method, _| {
        (method == "mcp.status").then(|| data(json!({})))
    })
    .await;
    harness.start(harness.turn("main", "hello")).await;
    for (index, (tool, input, output)) in calls.into_iter().enumerate() {
        let state = completed_tool(input, output, tool);
        let call = format!("call-{index}");
        harness
            .push(tool_part("search", "assistant-search", &call, tool, state))
            .await;
    }
    harness.push(compacted("search")).await;
    let events = harness.until(|event| is_item(event, "compaction")).await;
    let reads = items(&events, "dynamic_tool");
    assert_eq!(reads[0]["title"], "Read src/env.ts");
    let shown: Vec<(&str, &str)> = reads
        .iter()
        .map(|item| {
            let text = |key: &str| item[key].as_str().unwrap();
            (text("toolName"), text("output"))
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("read", plain),
            ("read", "env.ts\nlib/\n\n(2 entries)"),
            ("read", "1: hello\n2: </content> literal\n3: world"),
            (
                "read",
                "1: hello\n\n(End of file - total 1 lines)\n\n<system-reminder>\nProject instructions\n</system-reminder>"
            ),
            ("read", missing_path),
            ("read", missing_close),
            ("custom_read", directory),
        ]
    );
    let files = items(&events, "file_search");
    assert_eq!(files[0]["title"], "Searched TODO in web");
    assert_eq!(files[0]["pattern"], "TODO");
    assert_eq!(
        files[0]["results"],
        json!([{ "fileName": "apps/web", "preview": plain }])
    );
    let web = items(&events, "web_search");
    assert_eq!(web[0]["patterns"], json!(["OpenCode documentation"]));
    assert_eq!(web[0]["results"], json!([{ "snippet": plain }]));
    let missing = files
        .iter()
        .find(|item| item["pattern"] == "missing")
        .unwrap();
    assert_eq!(missing.get("results"), None);
    let empty = web
        .iter()
        .find(|item| item.get("patterns").is_none())
        .unwrap();
    assert_eq!(empty.get("results"), None);
}

// adapter.test.ts:3220
#[tokio::test]
async fn drops_cancelled_open_code_todos_so_a_finished_list_completes() {
    let harness = Harness::plain("todos").await;
    harness.start(harness.turn("main", "hello")).await;
    let todos = json!([
        { "content": "Write the fix", "status": "completed", "priority": "high" },
        { "content": "Try another approach", "status": "cancelled", "priority": "low" },
        { "content": "Add a test", "status": "completed", "priority": "medium" },
    ]);
    harness
        .push(event(
            "todo.updated",
            json!({ "sessionID": "todos", "todos": todos }),
        ))
        .await;
    let events = harness.until(|event| event["type"] == "plan.updated").await;
    let plan = &events.last().unwrap()["plan"];
    assert_eq!(plan["kind"], "todo_list");
    let steps = plan["steps"].as_array().unwrap();
    assert_eq!(column(steps, "text"), ["Write the fix", "Add a test"]);
    assert_eq!(column(steps, "status"), ["completed", "completed"]);
    assert_eq!(plan["status"], "completed");
}

// adapter.test.ts:3273
#[tokio::test]
async fn presents_open_code_mcp_calls_without_treating_remote_tools_as_local_edits() {
    let output = "<path>/workspace/src</path>\n<type>directory</type>\n<entries>\nenv.ts\nlib/\n\n(2 entries)\n</entries>";
    let harness = Harness::open(Options::new("mcp"), NativeEvents::new(), |method, _| {
        let connected = json!({ "status": "connected" });
        (method == "mcp.status").then(|| {
            data(json!({
                "my.server_with_underscores": connected,
                "ambiguous": connected,
                "ambiguous_server": connected,
                "code": connected,
                "apply": connected,
            }))
        })
    })
    .await;
    harness.start(harness.turn("main", "hello")).await;
    let tool = |call: &str, tool: &str, state| tool_part("mcp", "mcp-assistant", call, tool, state);
    for status in ["running", "completed", "error"] {
        let image = "data:image/png;base64,iVBORw0KGgo=";
        let state = json!({
            "status": status,
            "input": { "document": "remote-doc" },
            "title": "Edit remote document",
            "metadata": {},
            "output": output,
            "attachments": [{ "type": "file", "mime": "image/png", "url": image }],
            "error": "failed",
            "time": { "start": 1, "end": 2 },
        });
        let name = "my_server_with_underscores_edit_document";
        harness.push(tool("mcp-call", name, state)).await;
    }
    let ambiguous = completed_tool(json!({}), "", "Ambiguous tool");
    let name = "ambiguous_server_edit_document";
    harness.push(tool("ambiguous-call", name, ambiguous)).await;
    for name in ["code_search", "apply_patch"] {
        let input = json!({ "query": "needle", "filePath": "local.ts" });
        let state = completed_tool(input, "done", &format!("Native {name}"));
        harness.push(tool(name, name, state)).await;
    }
    harness.push(compacted("mcp")).await;
    let events = harness.until(|event| is_item(event, "compaction")).await;
    let shown = all(&events, "turn_item.updated", "turnItem");
    let titled = |title: &str| shown.iter().find(|item| item["title"] == title).unwrap();
    assert_eq!(titled("Native code_search")["type"], "web_search");
    assert_eq!(titled("Native apply_patch")["type"], "file_change");
    let items = items(&events, "dynamic_tool");
    assert_eq!(
        column(&items[..3], "status"),
        ["running", "completed", "failed"]
    );
    assert_eq!(
        column(&items[..3], "title"),
        [
            "Edit remote document",
            "Edit remote document",
            "edit document"
        ]
    );
    for item in &items[..3] {
        assert_eq!(
            item["toolSource"],
            json!({
                "key": "mcp:my.server_with_underscores",
                "name": "my.server with underscores",
                "kind": "integration",
            })
        );
        assert_eq!(item["input"], json!({ "document": "remote-doc" }));
    }
    let images = tool_output_images(&items[1]["output"]);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(images[0].data.as_deref(), Some("iVBORw0KGgo="));
    assert_eq!(items[3]["toolName"], name);
    assert_eq!(items[3].get("toolSource"), None);
    assert_eq!(harness.called("mcp.status").len(), 1);
}

// adapter.test.ts:3441
#[tokio::test]
async fn admits_a_native_command_on_its_user_receipt_before_generation_completes() {
    let (called, release) = (Gate::new(), Gate::new());
    let (started, answer) = (called.clone(), release.clone());
    let mut options = Options::new("native-command");
    options.attachment_path = Some("/workspace/review-notes.txt");
    options.attachments = vec![json!({
        "type": "file",
        "id": "notes",
        "name": "review-notes.txt",
        "mimeType": "text/plain",
        "sizeBytes": 24,
    })];
    let harness = Harness::open(
        options,
        NativeEvents::new(),
        move |method, _| match method {
            "command.list" => Some(data(json!([{ "name": "git/review" }]))),
            "session.command" => {
                started.open();
                Some(answer.then(data(json!(true))))
            }
            _ => None,
        },
    )
    .await;
    let start = harness.start_task(harness.turn("main", "/git/review staged changes"));
    called.wait().await;
    let call = harness.called("session.command").remove(0);
    assert_eq!(call["command"], "git/review");
    assert_eq!(call["arguments"], "staged changes");
    assert_eq!(call["model"], "anthropic/claude-sonnet");
    let parts = call["parts"].as_array().unwrap();
    assert_eq!(column(parts, "filename"), ["review-notes.txt"]);
    let message_id = call["messageID"].as_str().unwrap();
    harness.push(user("native-command", message_id)).await;
    join(start).await.unwrap();
    assert!(harness.prompt_ids().is_empty());
    release.open();
}

// adapter.test.ts:3526
#[tokio::test]
async fn keeps_an_admitted_native_command_running_when_its_http_request_times_out() {
    let (called, reject) = (Gate::new(), Gate::new());
    let (started, answer) = (called.clone(), reject.clone());
    let harness = Harness::open(
        Options::new("command"),
        NativeEvents::new(),
        move |method, _| match method {
            "command.list" => Some(data(json!([{ "name": "review" }]))),
            "session.command" => {
                started.open();
                let cause = json!({
                    "name": "HeadersTimeoutError",
                    "code": "UND_ERR_HEADERS_TIMEOUT",
                });
                Some(answer.then(fails("fetch failed", cause)))
            }
            _ => None,
        },
    )
    .await;
    let start = harness.start_task(harness.turn("main", "/review staged changes"));
    called.wait().await;
    let call = harness.called("session.command").remove(0);
    let message_id = call["messageID"].as_str().unwrap();
    harness.push(user("command", message_id)).await;
    join(start).await.unwrap();
    // Node's fetch gives up on a command still running in OpenCode after 300 s.
    reject.open();
    harness
        .push_all([status("command", "busy"), session_idle("command")])
        .await;
    let events = harness.until_terminal().await;
    assert_eq!(
        terminal(&events)["status"],
        "completed",
        "a command admitted by its user receipt must not fail when its HTTP request times out"
    );
}

// The deadline `submitPrompt` gives a command that is neither answered nor received.
#[tokio::test]
async fn a_native_command_without_a_receipt_fails_at_its_deadline() {
    let options = Options::new("command").with_short_calls();
    let harness = Harness::open(options, NativeEvents::new(), |method, _| match method {
        "command.list" => Some(data(json!([{ "name": "review" }]))),
        "session.command" => Some(hangs()),
        _ => None,
    })
    .await;
    // The deadline aborts the admission, so only the turn reports the failure.
    harness.start(harness.turn("main", "/review")).await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["failure"]["class"], "provider_error");
}

// adapter.test.ts:3603
#[tokio::test]
async fn compacts_with_the_native_summarize_api_and_emits_a_completed_compaction() {
    let native = NativeEvents::new();
    let events = native.clone();
    let harness = Harness::open(Options::new("compact"), native, move |method, _| {
        (method == "session.summarize").then(|| -> Answer {
            let events = events.clone();
            Box::pin(async move {
                let mut summary = assistant("compact", "msg_summary", None, true);
                summary["properties"]["info"]["summary"] = json!(true);
                events.push(summary).await;
                let text = text_part("compact", "msg_summary", "prt_summary", "## Objective");
                events.push(text).await;
                Ok(json!({ "data": true }))
            })
        })
    })
    .await;
    harness.start(harness.turn("main", "/compact")).await;
    let events = harness.until_terminal().await;
    assert_eq!(
        harness.called("session.summarize"),
        [json!({
            "sessionID": "compact",
            "providerID": "anthropic",
            "modelID": "claude-sonnet",
            "auto": false,
        })]
    );
    assert!(harness.prompt_ids().is_empty());
    assert!(
        all(&events, "message.updated", "message").is_empty(),
        "the summary written for the model is not a reply"
    );
    let compactions = items(&events, "compaction");
    assert_eq!(column(&compactions, "status"), ["completed"]);
    assert_eq!(terminal(&events)["status"], "completed");
}

// adapter.test.ts:3685
#[tokio::test]
async fn ends_a_turn_on_the_provider_thread_it_started_on() {
    let harness = Harness::open(Options::new("forked"), NativeEvents::new(), |method, _| {
        (method == "session.summarize").then(|| data(json!(true)))
    })
    .await;
    let forked_row = "provider-thread:opencode-test:forked-run-row";
    let mut input = harness.turn("main", "/compact");
    input.provider_thread["id"] = json!(forked_row);
    harness.start(input).await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["providerThreadId"], forked_row);
}

// adapter.test.ts:3722
#[tokio::test]
async fn does_not_restore_messages_beyond_open_codes_persisted_revert_boundary() {
    let message = |id: &str, role: &str, text: &str| {
        let time = json!({ "created": 1, "completed": 3 });
        let info = json!({ "id": id, "sessionID": "reverted", "role": role, "time": time });
        json!({ "info": info, "parts": [{ "type": "text", "text": text }] })
    };
    let messages = json!([
        message("user-kept", "user", "keep this prompt"),
        message("assistant-kept", "assistant", "keep this answer"),
        message("user-reverted", "user", "remove this prompt"),
        message("assistant-reverted", "assistant", "remove this answer"),
    ]);
    let harness = Harness::open(
        Options::new("reverted"),
        NativeEvents::new(),
        move |method, _| match method {
            "session.get" => {
                let revert = json!({ "revert": { "messageID": "user-reverted" } });
                Some(data(spread(&native_session("reverted"), revert)))
            }
            "session.messages" => Some(data(messages.clone())),
            _ => None,
        },
    )
    .await;
    let snapshot = harness.snapshot().await;
    assert_eq!(
        column(&snapshot.messages, "text"),
        ["keep this prompt", "keep this answer"]
    );
    let payload = snapshot.provider_payload.unwrap();
    let payload = column(payload.as_array().unwrap(), "info");
    assert_eq!(column(&payload, "id"), ["user-kept", "assistant-kept"]);
    let head = &snapshot.provider_thread["nativeConversationHeadRef"];
    assert_eq!(head["nativeId"], "user-kept");
}

// adapter.test.ts:3807
#[tokio::test]
async fn steers_with_the_turns_agent_reasoning_variant_and_system_instructions() {
    let mut options = Options::new("root");
    options.selection = vec![("variant", "high")];
    options.interaction_mode = ProviderInteractionMode::Plan;
    options.app_context = json!([
        { "key": "agent_profile", "text": "Only flag real bugs.", "trusted": true },
        { "key": "mcp_app_item-1", "text": "Pressed: blue" },
    ]);
    let harness = Harness::open(options, NativeEvents::new(), |_, _| None).await;
    harness.start(harness.turn("main", "hello")).await;
    let turn = harness.running_turn().await;
    join(harness.steer(&turn, "also cover the README", &[]))
        .await
        .unwrap();
    let inputs = harness.called("session.promptAsync");
    let start = &inputs[0];
    assert_eq!(start["agent"], "plan");
    assert_eq!(start["variant"], "high");
    let system = start["system"].as_str().unwrap();
    assert!(system.contains("OpenCode"));
    assert!(system.contains("<agent_profile>Only flag real bugs.</agent_profile>"));
    assert!(!system.contains("Pressed: blue"));
    for key in ["agent", "variant", "system"] {
        assert_eq!(inputs[1][key], start[key]);
    }
}

// adapter.test.ts:3867
#[tokio::test]
async fn keeps_a_newly_admitted_prompt_alive_across_stale_idle_and_delayed_busy_evidence() {
    let root = "native-opencode-race";
    let started: [Gate; 3] = std::array::from_fn(|_| Gate::new());
    let released: [Gate; 2] = std::array::from_fn(|_| Gate::new());
    let status_read: [Gate; 2] = std::array::from_fn(|_| Gate::new());
    let (starting, releasing, reading) = (started.clone(), released.clone(), status_read.clone());
    let (prompts, reads) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let harness =
        Harness::open(
            Options::new(root),
            NativeEvents::new(),
            move |method, _| match method {
                "session.promptAsync" => {
                    let prompt = prompts.fetch_add(1, Ordering::SeqCst);
                    starting[prompt].open();
                    Some(match releasing.get(prompt) {
                        Some(release) => release.then(data(json!(true))),
                        None => hangs(),
                    })
                }
                "session.status" => {
                    reading[reads.fetch_add(1, Ordering::SeqCst).min(1)].open();
                    Some(data(json!({ root: { "type": "busy" } })))
                }
                _ => None,
            },
        )
        .await;
    let start = harness.start_task(harness.turn("main", "hello"));
    started[0].wait().await;
    harness.push(status(root, "idle")).await;
    released[0].open();
    join(start).await.unwrap();
    let first = harness.prompt_ids().remove(0);
    let id = first.strip_prefix("msg_").unwrap();
    assert_eq!(id.len(), 40);
    let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    assert!(id.bytes().take(12).all(is_hex));
    assert!(id.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    harness
        .push_all([status(root, "busy"), user(root, "stale-user-message")])
        .await;
    assert!(
        harness.called("session.status").is_empty(),
        "an unrelated user message must not release prompt admission"
    );
    harness
        .push_all([status(root, "idle"), user(root, &first)])
        .await;
    status_read[0].wait().await;

    let turn = harness.running_turn().await;
    let steer = harness.steer(&turn, "follow up", &[]);
    started[1].wait().await;
    let second = harness.prompt_ids().remove(1);
    assert_ne!(second, first);
    released[1].open();
    join(steer).await.unwrap();
    harness
        .push_all([
            status(root, "busy"),
            user(root, &first),
            status(root, "idle"),
            user(root, &second),
        ])
        .await;
    status_read[1].wait().await;
    let pending = harness.steer(&turn, "pending when stopped", &[]);
    started[2].wait().await;
    join(harness.interrupt(&turn)).await.unwrap();
    assert_eq!(harness.aborted(), [root]);
    assert!(join(pending).await.is_err());
    let after_stop = harness.steer(&turn, "must not pass the pending stop", &[]);
    assert!(join(after_stop).await.is_err());
    assert_eq!(harness.prompt_ids().len(), 3);
    harness.push(status(root, "idle")).await;
    let stopped = harness
        .latest_turn(|turn| !turn["completedAt"].is_null())
        .await;
    assert_eq!(stopped["status"], "interrupted");
}

// adapter.test.ts:4185
// The lookup is synchronous here, so Stop wins it by marking the turn while it runs.
#[tokio::test]
async fn rejects_steering_when_stop_wins_the_extracted_text_lookup() {
    let looked_up = Arc::new(AtomicBool::new(false));
    let opened = Arc::<OnceLock<Arc<OpenCodeSession>>>::default();
    let mut options = Options::new("root");
    options.attachment_path = Some("/workspace/report.docx");
    let (lookup, session) = (Arc::clone(&looked_up), Arc::clone(&opened));
    options.extracted_text_path = Some(Arc::new(move |_| {
        let state = session.get().unwrap().thread("root").unwrap();
        let turn = lock(&state.state).active_turn.clone().unwrap();
        lock(&turn.state).interrupted = true;
        lookup.store(true, Ordering::SeqCst);
        Some("/workspace/report.docx.txt".to_owned())
    }));
    let harness = Harness::open(options, NativeEvents::new(), |_, _| None).await;
    assert!(opened.set(Arc::clone(harness.session())).is_ok());
    harness.start(harness.turn("main", "hello")).await;
    let turn = harness.running_turn().await;
    let report = json!({
        "type": "file",
        "id": "report-docx",
        "name": "report.docx",
        "mimeType": "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "sizeBytes": 1,
    });
    let steer = harness.steer(&turn, "read this", &[report]);
    assert!(join(steer).await.is_err());
    assert!(looked_up.load(Ordering::SeqCst));
    join(harness.interrupt(&turn)).await.unwrap();
    assert_eq!(harness.prompt_ids().len(), 1);
    harness.push(status("root", "idle")).await;
    let stopped = harness
        .latest_turn(|turn| !turn["completedAt"].is_null())
        .await;
    assert_eq!(stopped["status"], "interrupted");
}

/// What Kilo sends when it starts on a prompt, answers it and goes idle.
fn answered(session: &str, prompt: &str, text: &str) -> [Value; 6] {
    let id = format!("answer-to-{prompt}");
    [
        status(session, "busy"),
        assistant(session, &id, Some(prompt), false),
        text_part(session, &id, &format!("{id}-text"), text),
        assistant(session, &id, Some(prompt), true),
        status(session, "idle"),
        session_idle(session),
    ]
}

#[tokio::test]
async fn keeps_the_turn_open_until_kilo_answers_the_messages_it_queued() {
    let harness = Harness::plain("queue").await;
    harness.start(harness.turn("main", "hello")).await;
    let first = harness.prompt_ids().remove(0);
    harness.push(user("queue", &first)).await;
    let turn = harness.running_turn().await;
    for text in ["also the README", "and the tests"] {
        join(harness.steer(&turn, text, &[])).await.unwrap();
        let prompt = harness.prompt_ids().pop().unwrap();
        harness.push(user("queue", &prompt)).await;
    }
    let prompts = harness.prompt_ids();
    for prompt in &prompts[..2] {
        harness.push_all(answered("queue", prompt, "Working")).await;
        assert_eq!(harness.turns().await[0]["status"], "running");
    }
    harness
        .push_all(answered("queue", &prompts[2], "All done"))
        .await;
    let events = harness.until_terminal().await;
    assert!(has_reply(&events, "All done"));
    assert_eq!(terminal(&events)["status"], "completed");
}

#[tokio::test]
async fn a_turn_does_not_end_with_the_answer_to_an_earlier_message() {
    let harness = Harness::plain("late").await;
    harness.start(harness.turn("main", "hello")).await;
    let prompt = harness.prompt_ids().remove(0);
    harness.push(user("late", &prompt)).await;
    harness.push_all(answered("late", "earlier", "Old")).await;
    assert_eq!(harness.turns().await[0]["status"], "running");
    harness.push_all(answered("late", &prompt, "New")).await;
    let events = harness.until_terminal().await;
    assert!(has_reply(&events, "New"));
    assert_eq!(terminal(&events)["status"], "completed");
}

#[tokio::test]
async fn ends_the_turn_when_the_session_never_starts_on_a_queued_message() {
    let mut options = Options::new("dropped");
    options.timeouts.queued_prompt = Duration::from_millis(5);
    let harness = Harness::open(options, NativeEvents::new(), |method, _| {
        (method == "session.status").then(|| data(json!({ "dropped": { "type": "idle" } })))
    })
    .await;
    harness.start(harness.turn("main", "hello")).await;
    let first = harness.prompt_ids().remove(0);
    harness.push(user("dropped", &first)).await;
    let turn = harness.running_turn().await;
    join(harness.steer(&turn, "also the README", &[]))
        .await
        .unwrap();
    harness
        .push(user("dropped", &harness.prompt_ids()[1]))
        .await;
    harness
        .push_all(answered("dropped", &first, "Working"))
        .await;
    let events = harness.until_terminal().await;
    assert_eq!(terminal(&events)["status"], "completed");
}

// adapter.test.ts:4268
#[tokio::test]
async fn completes_the_turn_when_the_session_goes_idle_around_a_rejected_steer() {
    for timing in [
        "during",
        "idle-during-status",
        "busy-during-status",
        "after-refused-connection",
    ] {
        let native = NativeEvents::new();
        let events = native.clone();
        let (status_read, status_rechecked) = (Gate::new(), Gate::new());
        let (read, rechecked) = (status_read.clone(), status_rechecked.clone());
        let (prompts, reads) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let harness = Harness::open(Options::new("steer"), native, move |method, _| {
            // Pushes an event, then answers.
            let after = |event: &str, answer: Answer| -> Answer {
                let handled = events.push(status("steer", event));
                Box::pin(async move {
                    handled.await;
                    answer.await
                })
            };
            let reports = |status: &str| data(json!({ "steer": { "type": status } }));
            match method {
                "session.status" => {
                    let count = reads.fetch_add(1, Ordering::SeqCst) + 1;
                    read.open();
                    Some(match (timing, count) {
                        ("busy-during-status", 1) => after("busy", reports("idle")),
                        ("busy-during-status", _) => {
                            rechecked.open();
                            reports(if count == 2 { "busy" } else { "idle" })
                        }
                        ("idle-during-status", 1) => after("idle", reports("busy")),
                        ("after-refused-connection", _) => reports("busy"),
                        _ => reports("idle"),
                    })
                }
                "session.promptAsync" => {
                    if prompts.fetch_add(1, Ordering::SeqCst) == 0 {
                        return None;
                    }
                    // The SDK wraps an HTTP error reply in an Error with its status on `cause`.
                    let cause = json!({ "body": "steer rejected", "status": 503 });
                    let rejected = fails("steer rejected", cause);
                    Some(match timing {
                        "during" => after("idle", rejected),
                        "after-refused-connection" => {
                            fails("fetch failed", json!({ "code": "ECONNREFUSED" }))
                        }
                        _ => rejected,
                    })
                }
                _ => None,
            }
        })
        .await;
        harness.start(harness.turn("main", "hello")).await;
        harness.push(user("steer", &harness.prompt_ids()[0])).await;
        let turn = harness.running_turn().await;
        let steer = harness.steer(&turn, "also cover the README", &[]);
        assert!(join(steer).await.is_err(), "{timing}");
        status_read.wait().await;
        if timing == "busy-during-status" {
            status_rechecked.wait().await;
        }
        if matches!(timing, "busy-during-status" | "after-refused-connection") {
            assert_eq!(harness.turns().await[0]["status"], "running", "{timing}");
            harness.push(status("steer", "idle")).await;
        }
        let events = harness.until_terminal().await;
        assert_eq!(terminal(&events)["status"], "completed", "{timing}");
        if timing != "busy-during-status" {
            let reads = if timing == "idle-during-status" { 2 } else { 1 };
            assert_eq!(harness.called("session.status").len(), reads, "{timing}");
        }
    }
}

// adapter.test.ts:4400
#[tokio::test]
async fn keeps_the_turn_for_a_steer_whose_reply_was_lost_until_its_output_lands() {
    let prompts = AtomicUsize::new(0);
    let harness = Harness::open(
        Options::new("lost"),
        NativeEvents::new(),
        move |method, _| {
            match method {
                // OpenCode took the steer but has not saved its message yet.
                "session.status" => Some(data(json!({ "lost": { "type": "idle" } }))),
                "session.promptAsync" => match prompts.fetch_add(1, Ordering::SeqCst) {
                    0 => None,
                    2 => Some(fails("Service Unavailable", json!({ "status": 503 }))),
                    _ => Some(fails("fetch failed", json!({ "code": "UND_ERR_SOCKET" }))),
                },
                _ => None,
            }
        },
    )
    .await;
    harness.start(harness.turn("main", "hello")).await;
    harness.push(user("lost", &harness.prompt_ids()[0])).await;
    let turn = harness.running_turn().await;
    let text = "also cover the README";
    assert!(join(harness.steer(&turn, text, &[])).await.is_err());
    // T3 retries a failed steer; this retry's request is refused outright.
    assert!(join(harness.steer(&turn, text, &[])).await.is_err());
    // A real status read answers before OpenCode saves the steer's message.
    idle().await;
    harness
        .push_all([
            user("lost", &harness.prompt_ids()[1]),
            assistant("lost", "steer-answer", None, false),
            text_part(
                "lost",
                "steer-answer",
                "steer-answer-text",
                "README covered",
            ),
            assistant("lost", "steer-answer", None, true),
            status("lost", "idle"),
        ])
        .await;
    let events = harness.until_terminal().await;
    assert!(has_reply(&events, "README covered"));
    assert_eq!(terminal(&events)["status"], "completed");
}

// adapter.test.ts:4520
#[tokio::test]
async fn interrupts_an_initial_prompt_while_its_sdk_request_is_pending() {
    let prompt_started = Gate::new();
    let started = prompt_started.clone();
    let harness = Harness::open(
        Options::new("initial-stop"),
        NativeEvents::new(),
        move |method, _| match method {
            "session.promptAsync" => {
                started.open();
                Some(hangs())
            }
            "session.status" => Some(data(json!({ "initial-stop": { "type": "idle" } }))),
            _ => None,
        },
    )
    .await;
    let start = harness.start_task(harness.turn("main", "hello"));
    prompt_started.wait().await;
    let turn = harness.running_turn().await;
    join(harness.interrupt(&turn)).await.unwrap();
    join(start).await.unwrap();
    harness.push(status("initial-stop", "idle")).await;
    let events = harness.until_terminal().await;
    assert_eq!(harness.aborted().len(), 1);
    assert_eq!(terminal(&events)["status"], "interrupted");
    assert!(terminal(&events)["failure"].is_null());
    assert!(!events.iter().any(failed_session));
    harness.turns().await;
    let log = harness.log.lock().await;
    let terminals = log
        .seen
        .iter()
        .filter(|event| event["type"] == "turn.terminal");
    assert_eq!(terminals.count(), 1);
}

// adapter.test.ts:4686
#[tokio::test]
async fn reports_an_unanswered_session_abort_as_an_interrupt_timeout() {
    // Only the Stop request hangs; session teardown still gets an answer.
    let aborts = AtomicUsize::new(0);
    let options = Options::new("root").with_short_calls();
    let harness = Harness::open(options, NativeEvents::new(), move |method, _| {
        (method == "session.abort" && aborts.fetch_add(1, Ordering::SeqCst) == 0).then(hangs)
    })
    .await;
    harness.start(harness.turn("main", "hello")).await;
    let turn = harness.running_turn().await;
    let error = join(harness.interrupt(&turn)).await.unwrap_err();
    let ProviderAdapterV2Error::InterruptTimeout {
        provider_thread_id,
        provider_turn_id,
        ..
    } = error
    else {
        panic!("expected an interrupt timeout");
    };
    assert_eq!(json!(provider_thread_id), harness.provider_thread["id"]);
    assert_eq!(json!(provider_turn_id), turn["id"]);
}

// adapter.test.ts:4739
#[tokio::test]
async fn fails_an_active_turn_when_the_open_code_event_stream_ends_cleanly() {
    let harness = Harness::plain("eof").await;
    harness.start(harness.turn("main", "hello")).await;
    harness.native.close();
    let events = harness.until(|_| false).await;
    assert!(events.iter().any(failed_session));
    assert_eq!(terminal(&events)["status"], "failed");
    assert_eq!(terminal(&events)["failure"]["class"], "transport_error");
    assert_eq!(terminal(&events)["threadDisposition"], "broken");
    assert!(
        harness
            .try_start(harness.turn("main", "hello"))
            .await
            .is_err()
    );
}

// adapter.test.ts:4779
#[tokio::test]
async fn fails_compaction_when_its_response_races_stream_termination() {
    let (summarizing, release) = (Gate::new(), Gate::new());
    let (started, answer) = (summarizing.clone(), release.clone());
    let harness = Harness::open(
        Options::new("eof"),
        NativeEvents::new(),
        move |method, _| {
            (method == "session.summarize").then(|| {
                started.open();
                answer.then(data(json!(true)))
            })
        },
    )
    .await;
    let start = harness.start_task(harness.turn("main", "/compact"));
    summarizing.wait().await;
    harness.native.close();
    release.open();
    let _ = join(start).await;
    let events = harness.until(|_| false).await;
    let terminals: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "turn.terminal")
        .collect();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "failed");
    assert_eq!(terminals[0]["failure"]["class"], "transport_error");
    assert!(items(&events, "compaction").is_empty());
}

// adapter.test.ts:4840
#[tokio::test]
async fn does_not_register_a_turn_after_the_open_code_event_stream_ends() {
    let (updating, release) = (Gate::new(), Gate::new());
    let (started, answer) = (updating.clone(), release.clone());
    let harness = Harness::open(
        Options::new("eof"),
        NativeEvents::new(),
        move |method, _| {
            (method == "session.update").then(|| {
                started.open();
                answer.then(data(native_session("eof")))
            })
        },
    )
    .await;
    let mut input = harness.turn("main", "hello");
    input.runtime_policy = policy(RuntimeMode::ApprovalRequired);
    let start = harness.start_task(input);
    updating.wait().await;
    harness.native.close();
    harness.until(|_| false).await;
    release.open();
    assert!(join(start).await.is_err());
    assert!(harness.prompt_ids().is_empty());
}

#[tokio::test]
async fn closing_a_session_stops_its_native_work_once_and_runs_its_finalizers() {
    let harness = Harness::open(
        Options::new("root"),
        NativeEvents::new(),
        |method, input| {
            (method == "session.children" && input["sessionID"] == "root")
                .then(|| data(json!([{ "id": "child" }])))
        },
    )
    .await;
    let order = Arc::<Mutex<Vec<u8>>>::default();
    for step in [1, 2] {
        let order = Arc::clone(&order);
        let finalizer: BoxFuture<'static, ()> = Box::pin(async move { lock(&order).push(step) });
        lock(&harness.session().finalizers).push(finalizer);
    }
    within("the close", harness.runtime.close()).await;
    within("the second close", harness.runtime.close()).await;
    assert_eq!(harness.aborted(), ["root", "child"]);
    assert_eq!(*lock(&order), [2, 1]);
    assert!(
        harness
            .try_start(harness.turn("main", "hello"))
            .await
            .is_err()
    );
}

// adapter.test.ts:5028
#[tokio::test]
async fn adopts_the_handed_over_provider_thread_identity_on_session_create() {
    let created = AtomicUsize::new(0);
    let harness = Harness::open(
        Options::new("ses_native"),
        NativeEvents::new(),
        move |method, _| {
            (method == "session.create").then(|| {
                let id = created.fetch_add(1, Ordering::SeqCst);
                data(native_session(&format!("ses_native_{id}")))
            })
        },
    )
    .await;
    let ensure = |existing_provider_thread: Option<Value>| {
        harness
            .runtime
            .ensure_thread(ProviderAdapterV2EnsureThreadInput {
                thread_id: "thread".to_owned(),
                title: None,
                model_selection: harness.selection.clone(),
                runtime_policy: harness.policy.clone(),
                provider_session_id: None,
                existing_provider_thread,
                force_new_native_thread: None,
            })
    };
    let handed_over = json!({
        "id": "thread:provider:opencode:native-thread:pending:run:adopt:1",
        "driver": "opencode",
        "providerInstanceId": "opencode",
        "providerSessionId": null,
        "appThreadId": "thread",
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "status": "not_loaded",
        "firstRunOrdinal": 1,
        "lastRunOrdinal": 1,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": TIME,
        "updatedAt": TIME,
    });
    let adopted = ensure(Some(handed_over.clone())).await.unwrap();
    assert_eq!(adopted["id"], handed_over["id"]);
    assert_eq!(adopted["nativeThreadRef"]["nativeId"], "ses_native_1");
    let minted = ensure(None).await.unwrap();
    assert_ne!(minted["id"], handed_over["id"]);
    assert_eq!(minted["nativeThreadRef"]["nativeId"], "ses_native_2");
    let inputs = harness.called("session.create");
    assert_eq!(inputs.len(), 3);
    assert!(inputs.iter().all(|input| input.get("title").is_none()));
}

// adapter.test.ts:5289
#[tokio::test]
async fn rewind_forks_history_and_validates_the_retained_boundary() {
    for invalid in [false, true] {
        let (source, fork) = ("rewind-source", "rewind-fork");
        let harness = Harness::open(
            Options::new(source),
            NativeEvents::new(),
            move |method, input| match method {
                "session.messages" => {
                    let removed = user(source, "first-user")["properties"]["info"].clone();
                    let is_kept = input["sessionID"] == source || invalid;
                    Some(data(if is_kept {
                        json!([{ "info": removed, "parts": [] }])
                    } else {
                        json!([])
                    }))
                }
                "session.fork" => Some(data(native_session(fork))),
                "session.update" => Some(data(json!({}))),
                _ => None,
            },
        )
        .await;
        let input = serde_json::from_value(json!({
            "providerThread": harness.provider_thread,
            "target": {
                "type": "thread_start",
                "checkpointId": "rewind-checkpoint",
                "appRunOrdinal": 0,
            },
            "providerThreadTurns": [],
        }))
        .unwrap();
        let result = within("the rewind", harness.runtime.rollback_thread(input)).await;
        let forks = harness.called("session.fork");
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0]["sessionID"], source);
        assert_eq!(forks[0]["messageID"], "first-user");
        // A native revert would change workspace files.
        assert!(harness.called("session.revert").is_empty());
        let updates = harness.called("session.update").len();
        if invalid {
            let error = result.unwrap_err();
            assert!(matches!(
                error,
                ProviderAdapterV2Error::RollbackThread { .. }
            ));
            assert_eq!(updates, 0);
        } else {
            let snapshot = result.unwrap();
            let thread = &snapshot.provider_thread;
            assert_eq!(thread["nativeThreadRef"]["nativeId"], fork);
            assert!(snapshot.messages.is_empty());
            assert_eq!(updates, 1);
        }
    }
}

/// The child thread a task call projects, on a plain OpenCode that stored `legacy_thread_ids`.
async fn projected_child_thread(legacy_thread_ids: Vec<&'static str>) -> Value {
    let (root, child) = ("ses_root", "ses_child");
    let mut options = Options::new(root);
    options.legacy_thread_ids = legacy_thread_ids;
    let harness = Harness::open(options, NativeEvents::new(), move |method, input| {
        let id = input["sessionID"].as_str().unwrap_or_default();
        (method == "session.get" && id == child).then(|| {
            let mut session = native_session(id);
            session["parentID"] = json!(root);
            data(session)
        })
    })
    .await;
    harness.start(harness.turn("main", "hello")).await;
    let running = task_state("running", child, json!({}));
    let call = tool_part(root, "msg_root_assistant", "call_task", "task", running);
    harness.push(call).await;
    let events = harness
        .until(|event| event["type"] == "app_thread.created")
        .await;
    events.last().unwrap()["appThread"]["id"].clone()
}

#[tokio::test]
async fn keeps_the_thread_id_of_a_subagent_stored_before_short_ids() {
    let stored = "thread:provider:opencode:native-thread:ses_child";
    assert_eq!(projected_child_thread(vec![stored]).await, stored);
    let short = projected_child_thread(Vec::new()).await;
    let short = short.as_str().unwrap();
    assert!(short.starts_with("thread:subagent:"), "{short}");
}
