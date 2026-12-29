//! `makeWakeHarnessWithOptions` of `ClaudeAdapterV2.test.ts`: an adapter over the real query
//! runner and a CLI held in memory. Tests run on a paused clock, which only moves once every task
//! waits, so [`Harness::settle`] is the point where all input was handled.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_provider::claude_model_catalog::ClaudeModelCatalog;
use ortres_provider::claude_process::ClaudeSpawnOptions;
use ortres_provider::claude_query_runner::{
    ClaudeQueryTimeouts, ClaudeQueryTransport, CloseFuture,
};
use ortres_provider::claude_query_runner_layer::{
    ClaudeAgentSdkQueryOpenInput, ClaudeAgentSdkQueryRunner, ClaudeAgentSdkSessionForkInput,
    ClaudeAgentSdkSubagentLookupInput, ClaudeHistory, ClaudeHistoryWorkerHost,
    ClaudeSessionForkResult,
};
use ortres_provider::claude_query_runner_session::{
    ClaudeAgentSdkQueryRunnerError, ClaudeAgentSdkQuerySession,
};
use ortres_provider::claude_session::{ClaudeExitReport, ClaudeTransport, TransportFuture};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    PromptSuggestionsFlag, ProviderAdapterV2InterruptInput, ProviderAdapterV2OpenSessionInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequest,
};
use ortres_provider::provider_core::server_snapshot::ProviderUsageLimitsReport;
use ortres_provider::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use ortres_provider::server_mcp_provider_sessions::{self, McpProviderSessions};
use ortres_shared::agent_scope::AgentScope;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use super::create::ClaudeAdapterV2DriverEnv;
use super::{ClaudeAdapterV2, ClaudeAdapterV2Input, ClaudeQueryRunner, DRIVER, RunnerResult, lock};
use crate::claude_model_options::bundled_claude_model_catalog;
use crate::provider::claude_code_model_routes::{
    ClaudeModelSettingsReadError, ResolveSettingsOptions, ResolvedSettings,
};
use crate::provider::claude_usage_limits::make_claude_scoped_limit_names;
use crate::provider::drivers::claude_driver::{
    ClaudeAdapterV2Options, ClaudeDriverSettings, always_routed,
};
use crate::provider_installation_gate::ExecutionGate;
use crate::text_generation::claude_text_generation::RouteClaudeModelCatalog;

pub const THREAD: &str = "thread-claude-wake";
pub const NATIVE_SESSION: &str = "native-thread-claude-wake";
pub const CWD: &str = "/workspace";
/// What the clock of a new harness shows.
const STARTED_AT: i64 = 1_790_000_000_000;

/// How the CLI answers a control request.
pub enum Reply {
    Success(Value),
    Failure(&'static str),
    /// The process prints this frame, or each of an array, before it answers.
    After(Value),
    Never,
}

pub type Answer = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;
/// What the process prints as it reads a prompt.
pub type OnPrompt = Arc<dyn Fn(&Value) -> Option<Value> + Send + Sync>;
pub type Resolve = Arc<dyn Fn(&ResolveSettingsOptions) -> Result<Value, String> + Send + Sync>;

#[derive(Default)]
pub struct Seen {
    /// The options of each query opened.
    pub options: Vec<Map<String, Value>>,
    /// The arguments of each process.
    pub arguments: Vec<Vec<String>>,
    pub stdout: Vec<mpsc::UnboundedSender<Value>>,
    /// The user messages the processes read.
    pub offered: Vec<Value>,
    /// The control requests the processes read after `initialize`.
    pub requests: Vec<Value>,
    /// What the processes read back for their own control requests.
    pub responses: Vec<Value>,
    pub events: Vec<Value>,
    pub inits: Vec<String>,
    pub resolved: Vec<ResolveSettingsOptions>,
    pub fail_open: bool,
    /// The session id allocated after the first one.
    pub fresh_session: Option<&'static str>,
    pub forks: Vec<ClaudeAgentSdkSessionForkInput>,
    pub fork_without_head: bool,
    /// The launch call the CLI's storage has for each subagent.
    pub launches: HashMap<String, String>,
    /// The model each subagent's transcript names.
    pub models: HashMap<String, String>,
    pub lookups: Vec<ClaudeAgentSdkSubagentLookupInput>,
    pub continuations: Vec<ProviderContinuationRequest>,
    /// How many processes were closed.
    pub closes: usize,
    /// The answer to the prompt suggestions flag.
    pub prompt_suggestions: bool,
    pub usage_limits: Vec<ProviderUsageLimitsReport>,
    pub stderr: String,
    /// The signal that ends the process, in place of exit code 1.
    pub exit_signal: Option<&'static str>,
}

struct FakeCli {
    seen: Arc<Mutex<Seen>>,
    answer: Answer,
    close_delay: Duration,
    read_delay: Duration,
    on_prompt: OnPrompt,
    to_client: mpsc::UnboundedSender<Value>,
    stdout: mpsc::UnboundedReceiver<Value>,
}

fn control_response(frame: &Value, reply: Reply) -> Option<Value> {
    let id = &frame["request_id"];
    let response = match reply {
        Reply::Success(response) => {
            json!({ "subtype": "success", "request_id": id, "response": response })
        }
        Reply::Failure(error) => json!({ "subtype": "error", "request_id": id, "error": error }),
        Reply::After(_) => json!({ "subtype": "success", "request_id": id, "response": {} }),
        Reply::Never => return None,
    };
    Some(json!({ "type": "control_response", "response": response }))
}

impl ClaudeTransport for FakeCli {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        let frame: Value = serde_json::from_str(line).unwrap();
        let mut taken = Duration::ZERO;
        let answered = match frame["type"].as_str() {
            Some("user") => {
                taken = self.read_delay;
                if let Some(printed) = (self.on_prompt)(&frame) {
                    let _ = self.to_client.send(printed);
                }
                lock(&self.seen).offered.push(frame);
                None
            }
            Some("control_response") => {
                lock(&self.seen).responses.push(frame["response"].clone());
                None
            }
            Some("control_request") if frame["request"]["subtype"] == "initialize" => {
                control_response(&frame, Reply::Success(json!({})))
            }
            Some("control_request") => {
                lock(&self.seen).requests.push(frame["request"].clone());
                let reply = (self.answer)(&frame["request"]);
                match &reply {
                    Reply::After(Value::Array(printed)) => {
                        for frame in printed {
                            let _ = self.to_client.send(frame.clone());
                        }
                    }
                    Reply::After(printed) => {
                        let _ = self.to_client.send(printed.clone());
                    }
                    _ => {}
                }
                control_response(&frame, reply)
            }
            _ => None,
        };
        if let Some(answered) = answered {
            let _ = self.to_client.send(answered);
        }
        Box::pin(async move {
            if !taken.is_zero() {
                tokio::time::sleep(taken).await;
            }
            Ok(())
        })
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        Box::pin(async {
            match self.stdout.recv().await {
                Some(Value::Null) | None => Ok(None),
                Some(line) => Ok(Some(line.to_string())),
            }
        })
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        let seen = lock(&self.seen);
        let report = ClaudeExitReport {
            code: seen.exit_signal.is_none().then_some(1),
            signal: seen.exit_signal.map(str::to_owned),
            stderr_tail: seen.stderr.clone(),
        };
        Box::pin(std::future::ready(Ok(report)))
    }
}

impl ClaudeQueryTransport for FakeCli {
    fn kill_and_wait(self) -> CloseFuture {
        Box::pin(async {})
    }

    fn close(self) -> CloseFuture {
        lock(&self.seen).closes += 1;
        Box::pin(tokio::time::sleep(self.close_delay))
    }
}

/// Records the options and answers with fixed session ids; the rest is the real runner.
struct RecordingRunner {
    runner: Arc<ClaudeAgentSdkQueryRunner<FakeCli>>,
    seen: Arc<Mutex<Seen>>,
    reads_history: bool,
}

impl ClaudeQueryRunner for RecordingRunner {
    fn allocate_session_id(&self) -> String {
        let fresh = lock(&self.seen).fresh_session;
        fresh.unwrap_or(NATIVE_SESSION).to_owned()
    }

    fn open(
        self: Arc<Self>,
        mut input: ClaudeAgentSdkQueryOpenInput,
    ) -> BoxFuture<'static, RunnerResult<ClaudeAgentSdkQuerySession>> {
        {
            let mut seen = lock(&self.seen);
            if std::mem::take(&mut seen.fail_open) {
                let refused = ClaudeAgentSdkQueryRunnerError::message("open", "rejected open");
                return std::future::ready(Err(refused)).boxed();
            }
            seen.options.push(input.options.clone());
        }
        // Without a history of the test, there is no worker to read one with.
        input.resume &= self.reads_history;
        ClaudeQueryRunner::open(Arc::clone(&self.runner), input)
    }

    fn fork_session(
        self: Arc<Self>,
        input: ClaudeAgentSdkSessionForkInput,
    ) -> BoxFuture<'static, RunnerResult<ClaudeSessionForkResult>> {
        assert_eq!(input.session_id, NATIVE_SESSION);
        let mut seen = lock(&self.seen);
        seen.forks.push(input);
        let head = (!seen.fork_without_head).then(|| "fork-head".to_owned());
        std::future::ready(Ok(ClaudeSessionForkResult {
            session_id: "native-fork".to_owned(),
            head_message_id: head,
        }))
        .boxed()
    }

    fn subagent_launch_tool_use_id(
        self: Arc<Self>,
        input: ClaudeAgentSdkSubagentLookupInput,
    ) -> BoxFuture<'static, RunnerResult<Option<String>>> {
        let mut seen = lock(&self.seen);
        let launch = seen.launches.get(&input.agent_id).cloned();
        seen.lookups.push(input);
        std::future::ready(Ok(launch)).boxed()
    }

    fn subagent_model(
        self: Arc<Self>,
        input: ClaudeAgentSdkSubagentLookupInput,
    ) -> BoxFuture<'static, RunnerResult<Option<String>>> {
        let model = lock(&self.seen).models.get(&input.agent_id).cloned();
        std::future::ready(Ok(model)).boxed()
    }
}

/// What a test changes of the adapter.
pub struct Options {
    pub settings: ClaudeDriverSettings,
    pub environment: Vec<(String, String)>,
    pub answer: Answer,
    pub resolve: Resolve,
    /// Where a continued turn reads the history of its session.
    pub history: Option<Arc<dyn ClaudeHistory>>,
    pub read_program: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub installation_gate: Option<Arc<dyn ExecutionGate>>,
    pub idle_compaction: Option<&'static str>,
    pub mcp_sessions: McpProviderSessions,
    /// How long a closed process takes to end.
    pub close_delay: Duration,
    /// How long a prompt's write lasts after the process has the prompt.
    pub read_delay: Duration,
    pub on_prompt: OnPrompt,
    pub prompt_suggestions: bool,
    pub platform: &'static str,
    /// The bundled catalog when absent.
    pub model_catalog: Option<ClaudeModelCatalog>,
    pub route_model_catalog: RouteClaudeModelCatalog,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            settings: ClaudeDriverSettings::default(),
            environment: Vec::new(),
            answer: Arc::new(|request| {
                Reply::Success(match request["subtype"].as_str() {
                    Some("mcp_set_servers") => json!({ "added": [], "removed": [], "errors": {} }),
                    _ => json!({}),
                })
            }),
            resolve: Arc::new(|_| Ok(json!({}))),
            history: None,
            read_program: Arc::new(|| None),
            installation_gate: None,
            idle_compaction: None,
            mcp_sessions: server_mcp_provider_sessions::layer(),
            close_delay: Duration::ZERO,
            read_delay: Duration::ZERO,
            on_prompt: Arc::new(|_| None),
            prompt_suggestions: false,
            platform: "linux",
            model_catalog: None,
            route_model_catalog: Arc::new(|catalog, _, _| std::future::ready(catalog).boxed()),
        }
    }
}

pub struct Harness {
    pub seen: Arc<Mutex<Seen>>,
    pub adapter: Arc<dyn ProviderAdapterV2>,
    pub session: Arc<dyn ProviderAdapterV2SessionRuntime>,
    pub thread: Value,
    pub attachments: tempfile::TempDir,
    pub home: tempfile::TempDir,
    started: tokio::time::Instant,
}

pub fn model_selection() -> Value {
    json!({
        "instanceId": DRIVER,
        "model": "claude-sonnet-4-6",
        "options": [{ "id": "effort", "value": "ultrathink" }],
    })
}

pub fn runtime_policy(cwd: &str) -> Value {
    json!({ "runtimeMode": "full-access", "interactionMode": "default", "cwd": cwd })
}

pub fn decode<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

/// The message a failed provider call shows the user.
pub fn shown_failure(error: &ProviderAdapterV2Error) -> String {
    let cause = error.to_cause();
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&cause),
        ..ProviderFailureInput::default()
    })
    .message
}

impl Harness {
    pub async fn new() -> Self {
        Self::with(Options::default()).await
    }

    pub async fn with(options: Options) -> Self {
        let seen = Arc::new(Mutex::new(Seen {
            prompt_suggestions: options.prompt_suggestions,
            ..Seen::default()
        }));
        let attachments = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let adapter = ClaudeAdapterV2::make(adapter_input(
            &seen,
            options,
            attachments.path().to_string_lossy().into_owned(),
            home.path().to_string_lossy().into_owned(),
        ))
        .await
        .unwrap();
        Self::over(seen, Arc::new(adapter), attachments, home).await
    }

    /// The first session of an adapter whose CLI is recorded in `seen`.
    pub async fn over(
        seen: Arc<Mutex<Seen>>,
        adapter: Arc<dyn ProviderAdapterV2>,
        attachments: tempfile::TempDir,
        home: tempfile::TempDir,
    ) -> Self {
        let started = tokio::time::Instant::now();
        let (session, thread) = open_session(&adapter, &seen, "provider-session-1").await;
        Self {
            seen,
            adapter,
            session,
            thread,
            attachments,
            home,
            started,
        }
    }

    /// Waits until every task waits for input: the paused clock moves only then.
    pub async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    /// What the adapter's clock shows.
    pub fn now(&self) -> i64 {
        STARTED_AT + i64::try_from(self.started.elapsed().as_millis()).unwrap()
    }

    pub async fn advance(&self, seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    pub fn turn(&self, attempt: &str, ordinal: u64, text: &str) -> Value {
        json!({
            "appThread": {
                "id": THREAD,
                "title": "Claude attachment test",
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": THREAD,
                },
                "forkedFrom": null,
            },
            "threadId": THREAD,
            "runId": format!("run-{attempt}"),
            "runOrdinal": 1,
            "providerTurnOrdinal": ordinal,
            "attemptId": attempt,
            "rootNodeId": format!("node-{attempt}"),
            "providerThread": self.thread,
            "message": {
                "createdBy": "user",
                "creationSource": "web",
                "messageId": format!("message-{attempt}"),
                "text": text,
                "attachments": [],
            },
            "modelSelection": model_selection(),
            "runtimePolicy": runtime_policy(CWD),
        })
    }

    pub async fn start(&self, turn: Value) -> Result<(), ProviderAdapterV2Error> {
        let input: ProviderAdapterV2TurnInput = decode(turn);
        self.session.start_turn(input).await
    }

    pub async fn steer(&self, attempt: &str, changes: Value) -> Result<(), ProviderAdapterV2Error> {
        let mut steer = json!({
            "threadId": THREAD,
            "runId": format!("run-{attempt}"),
            "providerThread": self.thread,
            "providerTurnId": provider_turn(attempt),
            "message": {
                "createdBy": "user",
                "creationSource": "web",
                "messageId": format!("steer-{attempt}-{}", self.offered().len()),
                "text": "Which model are you?",
                "attachments": [],
            },
        });
        merge(&mut steer, changes);
        let input: ProviderAdapterV2SteerInput = decode(steer);
        self.session.steer_turn(input).await
    }

    pub async fn interrupt(
        &self,
        attempt: &str,
        restart: bool,
    ) -> Result<(), ProviderAdapterV2Error> {
        self.session
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: self.latest_thread(),
                provider_turn_id: provider_turn(attempt),
                request_runtime_restart: restart.then_some(true),
            })
            .await
    }

    /// Prints a frame from the newest process and waits until it was handled.
    pub async fn offer(&self, frame: Value) {
        let _ = lock(&self.seen).stdout.last().unwrap().send(frame);
        self.settle().await;
    }

    /// Prints frames at once, so the adapter reads the later ones while it handles the first.
    pub async fn offer_all(&self, frames: impl IntoIterator<Item = Value>) {
        let stdout = lock(&self.seen).stdout.last().unwrap().clone();
        for frame in frames {
            let _ = stdout.send(frame);
        }
        self.settle().await;
    }

    /// Starts the turn that orchestration runs for a continuation request.
    pub async fn continue_turn(&self, attempt: &str, ordinal: u64) {
        let turn = with(
            self.turn(attempt, ordinal, "Background task completed."),
            json!({ "message": { "createdBy": "agent", "creationSource": "provider" } }),
        );
        self.start(turn).await.unwrap();
        self.settle().await;
    }

    pub async fn user_turn(&self, attempt: &str, ordinal: u64, text: &str) {
        self.start(self.turn(attempt, ordinal, text)).await.unwrap();
        self.settle().await;
    }

    pub fn continuations(&self) -> Vec<ProviderContinuationRequest> {
        lock(&self.seen).continuations.clone()
    }

    /// The background tasks the thread shows.
    pub fn roster(&self) -> Vec<Value> {
        self.latest_thread()["pendingBackgroundTasks"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    pub async fn has_background_work(&self) -> bool {
        self.session.has_pending_background_work().unwrap().await
    }

    /// The text of the assistant's messages, as the events updated them.
    pub fn assistant_texts(&self) -> Vec<Value> {
        self.events_of("message.updated")
            .into_iter()
            .filter(|event| event["message"]["role"] == "assistant")
            .map(|mut event| event["message"]["text"].take())
            .collect()
    }

    /// The process calls one of the client's callbacks.
    pub async fn ask(&self, id: &str, request: Value) {
        self.offer(json!({ "type": "control_request", "request_id": id, "request": request }))
            .await;
    }

    /// The process asks whether it may use a tool; `id` names the call too.
    pub async fn ask_tool(&self, id: &str, tool_name: &str, input: Value, more: Value) {
        let request = json!({
            "subtype": "can_use_tool",
            "tool_name": tool_name,
            "input": input,
            "tool_use_id": id,
        });
        self.ask(id, with(request, more)).await;
    }

    /// The process withdraws a request it made.
    pub async fn withdraw(&self, id: &str) {
        self.offer(json!({ "type": "control_cancel_request", "request_id": id }))
            .await;
    }

    /// What the process read back for a request, if it was answered.
    pub fn answer_to(&self, id: &str) -> Option<Value> {
        let seen = lock(&self.seen);
        let mut answers = seen
            .responses
            .iter()
            .filter(|response| response["request_id"] == id);
        let answer = answers.next()?;
        assert_eq!(answers.next(), None, "one answer per request");
        assert_eq!(answer["subtype"], "success", "{answer}");
        Some(answer["response"].clone())
    }

    /// The updates of the cards that ask the user.
    pub fn cards(&self) -> Vec<Value> {
        let mut events = self.events_of("runtime_request.updated");
        events
            .iter_mut()
            .map(|event| event["runtimeRequest"].take())
            .collect()
    }

    /// The last request shown, which must still wait.
    pub fn open_card(&self) -> Value {
        let card = self.cards().pop().unwrap();
        assert_eq!(card["status"], "pending");
        card
    }

    pub async fn respond(&self, card: &Value, answer: Value) -> Result<(), ProviderAdapterV2Error> {
        let input = with(json!({ "requestId": card["id"] }), answer);
        let responded = self.session.respond_to_runtime_request(decode(input)).await;
        self.settle().await;
        responded
    }

    /// The updates of plans of one kind.
    pub fn plans(&self, kind: &str) -> Vec<Value> {
        let mut events = self.events_of("plan.updated");
        events.retain(|event| event["plan"]["kind"] == kind);
        events
            .iter_mut()
            .map(|event| event["plan"].take())
            .collect()
    }

    /// The last update of the item a native id belongs to.
    pub fn native_item(&self, native_id: &str) -> Value {
        let events = self.events_of("turn_item.updated");
        let found = events
            .into_iter()
            .rfind(|event| event["turnItem"]["nativeItemRef"]["nativeId"] == native_id);
        found.unwrap()["turnItem"].take()
    }

    /// The updates of the turn items of one type.
    pub fn items(&self, kind: &str) -> Vec<Value> {
        let mut events = self.events_of("turn_item.updated");
        events.retain(|event| event["turnItem"]["type"] == kind);
        events
            .iter_mut()
            .map(|event| event["turnItem"].take())
            .collect()
    }

    /// Ends the running turn and returns its status.
    pub async fn finish(&self, uuid: &str) -> Value {
        let before = self.terminals().len();
        self.offer(result_frame(uuid, "Done.")).await;
        let terminals = self.terminals();
        assert_eq!(terminals.len(), before + 1, "one terminal event per turn");
        terminals.last().unwrap()["status"].clone()
    }

    pub fn events(&self) -> Vec<Value> {
        lock(&self.seen).events.clone()
    }

    pub fn events_of(&self, kind: &str) -> Vec<Value> {
        let mut events = self.events();
        events.retain(|event| event["type"] == kind);
        events
    }

    pub fn terminals(&self) -> Vec<Value> {
        self.events_of("turn.terminal")
    }

    pub fn latest_thread(&self) -> Value {
        self.events_of("provider_thread.updated").pop().map_or_else(
            || self.thread.clone(),
            |event| event["providerThread"].clone(),
        )
    }

    pub fn offered(&self) -> Vec<Value> {
        lock(&self.seen).offered.clone()
    }

    /// The text of the last prompt, its blocks on lines.
    pub fn last_offered_text(&self) -> String {
        let content = self.offered().pop().unwrap()["message"]["content"].clone();
        match content {
            Value::String(text) => text,
            Value::Array(blocks) => blocks
                .iter()
                .map(|block| block["text"].as_str().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }

    pub fn processes(&self) -> usize {
        lock(&self.seen).options.len()
    }

    pub fn options(&self) -> Map<String, Value> {
        lock(&self.seen).options.last().unwrap().clone()
    }

    /// The fields the CLI was sent in control requests of one subtype.
    pub fn requested(&self, subtype: &str) -> Vec<Value> {
        lock(&self.seen)
            .requests
            .iter()
            .filter(|request| request["subtype"] == subtype)
            .cloned()
            .collect()
    }
}

pub fn provider_turn(attempt: &str) -> String {
    derive::provider_turn(DRIVER, &format!("turn:{attempt}"))
}

/// Sets the given fields, and only those, at every depth.
pub fn merge(target: &mut Value, changes: Value) {
    match (target, changes) {
        (Value::Object(target), Value::Object(changes)) => {
            for (name, change) in changes {
                merge(target.entry(name).or_insert(Value::Null), change);
            }
        }
        (target, changes) => *target = changes,
    }
}

pub fn with(mut value: Value, changes: Value) -> Value {
    merge(&mut value, changes);
    value
}

pub async fn open_session(
    adapter: &Arc<dyn ProviderAdapterV2>,
    seen: &Arc<Mutex<Seen>>,
    provider_session_id: &str,
) -> (Arc<dyn ProviderAdapterV2SessionRuntime>, Value) {
    let mut input: ProviderAdapterV2OpenSessionInput = decode(json!({
        "threadId": THREAD,
        "providerSessionId": provider_session_id,
        "modelSelection": model_selection(),
        "runtimePolicy": runtime_policy(CWD),
    }));
    let flag = Arc::clone(seen);
    input.prompt_suggestions = Some(PromptSuggestionsFlag(Arc::new(move || {
        std::future::ready(lock(&flag).prompt_suggestions).boxed()
    })));
    let session = adapter.open_session(input).await.unwrap();
    let thread = session
        .ensure_thread(decode(json!({
            "threadId": THREAD,
            "modelSelection": model_selection(),
            "runtimePolicy": runtime_policy(CWD),
        })))
        .await
        .unwrap();
    let mut events = session.events();
    let recorded = Arc::clone(seen);
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            let event = serde_json::to_value(event.unwrap()).unwrap();
            lock(&recorded).events.push(event);
        }
    });
    (session, thread)
}

fn query_runner(seen: &Arc<Mutex<Seen>>, options: &Options) -> ClaudeAgentSdkQueryRunner<FakeCli> {
    let seen = Arc::clone(seen);
    let answer = Arc::clone(&options.answer);
    let on_prompt = Arc::clone(&options.on_prompt);
    let (close_delay, read_delay) = (options.close_delay, options.read_delay);
    ClaudeAgentSdkQueryRunner {
        spawn: Arc::new(move |launch: ClaudeSpawnOptions, _| {
            let (to_client, stdout) = mpsc::unbounded_channel();
            {
                let mut seen = lock(&seen);
                seen.stdout.push(to_client.clone());
                seen.arguments.push(launch.args);
            }
            let cli = FakeCli {
                seen: Arc::clone(&seen),
                answer: Arc::clone(&answer),
                close_delay,
                read_delay,
                on_prompt: Arc::clone(&on_prompt),
                to_client,
                stdout,
            };
            async move { Ok(cli) }.boxed()
        }),
        history: options.history.clone().unwrap_or_else(|| {
            Arc::new(ClaudeHistoryWorkerHost {
                executable_path: "/nowhere/ortres-node".to_owned(),
                is_executable: false,
                entry: "/nowhere/claude-history-worker.mjs".to_owned(),
            })
        }),
        host_environment: Vec::new(),
        agent_scope: Arc::new(AgentScope),
        protocol_logger_for: None,
        get_subagent_messages: Arc::new(|_, _, _| {
            async { Err("not looked up".to_owned()) }.boxed()
        }),
        log_warning: Arc::new(|_, _| {}),
        timeouts: ClaudeQueryTimeouts {
            boot: Duration::from_secs(20),
            mcp_registration: Duration::from_secs(5),
            close: Duration::from_secs(5),
        },
    }
}

fn adapter_input(
    seen: &Arc<Mutex<Seen>>,
    options: Options,
    attachments_dir: String,
    home_directory: String,
) -> ClaudeAdapterV2Input {
    let runner = Arc::new(query_runner(seen, &options));
    let reads_history = options.history.is_some();
    let limits = Arc::clone(seen);
    let catalog = options
        .model_catalog
        .unwrap_or_else(|| decode(bundled_claude_model_catalog()));
    let inits = Arc::clone(seen);
    let resolved = Arc::clone(seen);
    let resolve = options.resolve;
    let started = tokio::time::Instant::now();
    let continuation_requests = server_provider_continuation_requests::layer();
    let requested = continuation_requests.clone();
    let continued = Arc::clone(seen);
    tokio::spawn(async move {
        loop {
            let request = requested.take().await;
            lock(&continued).continuations.push(request);
        }
    });
    let mut environment = options.environment;
    // Nothing here may read the machine's own Claude settings.
    if !environment
        .iter()
        .any(|(name, _)| name == "CLAUDE_CONFIG_DIR")
    {
        environment.push(("CLAUDE_CONFIG_DIR".to_owned(), home_directory.clone()));
    }
    ClaudeAdapterV2Input {
        instance_id: DRIVER.to_owned(),
        settings: options.settings,
        host_environment: environment.clone(),
        environment,
        home_directory,
        platform: options.platform.to_owned(),
        attachments_dir,
        library_directory: None,
        query_runner: Arc::new(RecordingRunner {
            runner,
            seen: Arc::clone(seen),
            reads_history,
        }),
        continuation_requests,
        mcp_sessions: options.mcp_sessions,
        installation_gate: options.installation_gate,
        resolve_settings: Arc::new(move |asked| {
            let answer = resolve(&asked);
            lock(&resolved).resolved.push(asked);
            async move {
                answer
                    .map(|effective| ResolvedSettings {
                        effective,
                        sources: Vec::new(),
                    })
                    .map_err(|cause| ClaudeModelSettingsReadError { cause })
            }
            .boxed()
        }),
        read_program: options.read_program,
        idle_compaction: {
            let mode = options.idle_compaction.map(str::to_owned);
            Arc::new(move || std::future::ready(mode.clone()).boxed())
        },
        hooks: ClaudeAdapterV2Options {
            scoped_limit_names: Arc::new(Mutex::new(make_claude_scoped_limit_names())),
            on_usage_limits: Arc::new(move |report| {
                lock(&limits).usage_limits.push(report);
                async {}.boxed()
            }),
            on_session_init: Arc::new(move |cwd| lock(&inits).inits.push(cwd)),
            model_catalog: Arc::new(move || std::future::ready(Ok(catalog.clone())).boxed()),
            route_model_catalog: always_routed(options.route_model_catalog),
        },
        clock: Arc::new(move || STARTED_AT + i64::try_from(started.elapsed().as_millis()).unwrap()),
    }
}

/// The services of an adapter that a driver makes; `options.settings` and what the driver hands
/// over itself are not used.
pub fn driver_env(
    seen: &Arc<Mutex<Seen>>,
    options: Options,
    attachments_dir: String,
    home_directory: String,
) -> ClaudeAdapterV2DriverEnv {
    let input = adapter_input(seen, options, attachments_dir, home_directory);
    ClaudeAdapterV2DriverEnv {
        query_runner: input.query_runner,
        continuation_requests: input.continuation_requests,
        mcp_sessions: input.mcp_sessions,
        installation_gate: input.installation_gate,
        resolve_settings: input.resolve_settings,
        host_environment: input.host_environment,
        home_directory: input.home_directory,
        platform: input.platform,
        attachments_dir: input.attachments_dir,
        library_directory: input.library_directory,
        resolve_executable: Arc::new(|_, _, _| None),
        is_executable_file: Arc::new(Box::new(|_| false)),
        get_settings: Arc::new(|| std::future::ready(Ok(json!({}))).boxed()),
        clock: input.clock,
    }
}

/// A session whose first turn runs.
pub async fn start_with(options: Options, text: &str) -> Harness {
    let harness = Harness::with(options).await;
    harness.start(harness.turn("card", 1, text)).await.unwrap();
    harness
}

/// An assistant frame with one content block.
pub fn block_frame(uuid: &str, block: Value) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "session_id": NATIVE_SESSION,
        "parent_tool_use_id": null,
        "message": {
            "id": format!("msg_{uuid}"),
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "content": [block],
        },
    })
}

pub fn tool_frame(id: &str, name: &str, input: Value) -> Value {
    let block = json!({ "type": "tool_use", "id": id, "name": name, "input": input });
    block_frame(&format!("call-{id}"), block)
}

/// A user frame with the results of tool calls.
pub fn results_frame(uuid: &str, results: Value) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "session_id": NATIVE_SESSION,
        "parent_tool_use_id": null,
        "message": { "role": "user", "content": results },
    })
}

pub fn tool_result_frame(id: &str, content: Value) -> Value {
    results_frame(
        &format!("result-{id}"),
        json!([{ "type": "tool_result", "tool_use_id": id, "content": content }]),
    )
}

/// The last update of each value, in the order they first appeared.
pub fn latest(values: Vec<Value>) -> Vec<Value> {
    let mut known: Vec<Value> = Vec::new();
    for value in values {
        match known.iter_mut().find(|other| other["id"] == value["id"]) {
            Some(other) => *other = value,
            None => known.push(value),
        }
    }
    known
}

/// `makeResultFrame`.
pub fn result_frame(uuid: &str, result: &str) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "duration_ms": 10,
        "duration_api_ms": 10,
        "is_error": false,
        "num_turns": 1,
        "result": result,
        "stop_reason": "end_turn",
        "total_cost_usd": 0,
        "usage": {
            "input_tokens": 1,
            "output_tokens": 1,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
        },
        "modelUsage": {},
        "permission_denials": [],
        "uuid": uuid,
        "session_id": NATIVE_SESSION,
        "terminal_reason": "completed",
    })
}

/// `makeAssistantTextFrame`.
pub fn assistant_frame(uuid: &str, text: &str) -> Value {
    json!({
        "type": "assistant",
        "message": {
            "model": "claude-sonnet-4-6",
            "id": format!("msg_{uuid}"),
            "type": "message",
            "role": "assistant",
            "content": [{ "type": "text", "text": text }],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": {
                "input_tokens": 1,
                "output_tokens": 1,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
            },
        },
        "parent_tool_use_id": null,
        "uuid": uuid,
        "session_id": NATIVE_SESSION,
    })
}

pub fn system_frame(subtype: &str, uuid: &str, fields: Value) -> Value {
    with(
        json!({
            "type": "system",
            "subtype": subtype,
            "uuid": uuid,
            "session_id": NATIVE_SESSION,
        }),
        fields,
    )
}

pub fn claude_home(path: &std::path::Path) -> Vec<(String, String)> {
    vec![(
        "CLAUDE_CONFIG_DIR".to_owned(),
        path.to_string_lossy().into_owned(),
    )]
}
