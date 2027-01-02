#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::type_complexity
)]

//! Port of the session tests in `packages/provider-cursor/src/server/adapter.test.ts`. Events
//! are compared as the JSON they are sent as.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::super::cursor_mcp_servers;
use super::super::cursor_projection_target::{
    CursorAdapterServices, CursorAdapterV2Options, CursorProviderHost, id_allocator,
    make_cursor_adapter_v2, spread, t3_orchestration_prompt,
};
use super::CursorSessionRuntime;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2AppContextEntry, ProviderAdapterV2EnsureThreadInput,
    ProviderAdapterV2InterruptInput, ProviderAdapterV2OpenSessionInput,
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
    ProviderInteractionMode, RuntimeMode,
};
use crate::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2EventStream,
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2RollbackTarget,
    ProviderAdapterV2RollbackThreadInput, ProviderAdapterV2SessionRuntime,
};
use crate::provider_core::server_provider_continuation_requests::{
    self, ContinuationDelivery, ProviderContinuationRequests,
};
use crate::provider_cursor::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::{
    CursorAgentSdkSendCallbacks, OnBackgroundShellFn,
};
use crate::provider_cursor::server_cursor_agent_sdk::{
    CursorAgentSdkOpenInput, CursorAgentSdkRun, CursorAgentSdkRunner, CursorAgentSdkRunnerError,
    CursorAgentSdkSendInput, CursorAgentSdkSession, CursorBackgroundShellEvent, CursorContextUsage,
    CursorSdkCall,
};
use crate::provider_cursor::server_workspace_mcp_servers::cursor_workspace_mcp_servers_for_home;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_options::ModelSelection;
use crate::server_mcp_provider_sessions::{self, McpProviderSessions};
use crate::server_mcp_session::McpProviderSessionConfig;

const INSTANCE_ID: &str = "cursor";
/// Only bounds a hanging test.
const HANG: Duration = Duration::from_secs(20);

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(HANG, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

fn ready<T: Send + 'static>(value: Result<T, CursorAgentSdkRunnerError>) -> CursorSdkCall<T> {
    Box::pin(async { value })
}

type RunOutcome = Result<Value, CursorAgentSdkRunnerError>;
type SendFn = Box<
    dyn Fn(
            CursorAgentSdkSendInput,
            CursorAgentSdkSendCallbacks,
        ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>>
        + Send
        + Sync,
>;
type OpenFn = Box<
    dyn Fn(CursorAgentSdkOpenInput) -> Result<Arc<FakeSession>, CursorAgentSdkRunnerError>
        + Send
        + Sync,
>;

struct FakeRunner {
    open: OpenFn,
}

impl CursorAgentSdkRunner for FakeRunner {
    fn open(
        &self,
        input: CursorAgentSdkOpenInput,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
        ready((self.open)(input).map(|session| session as Arc<dyn CursorAgentSdkSession>))
    }

    fn assert_complete(&self) -> CursorSdkCall<()> {
        ready(Ok(()))
    }
}

type CheckpointedFn = Box<dyn Fn(Option<String>) -> bool + Send + Sync>;
type RewindFn = Box<dyn Fn(String) -> Result<(), CursorAgentSdkRunnerError> + Send + Sync>;

struct FakeSession {
    agent_id: String,
    send: SendFn,
    messages: Vec<Value>,
    context_usage: Option<CursorContextUsage>,
    run_checkpointed: Option<CheckpointedFn>,
    rewind_after_run: Option<RewindFn>,
    is_alive: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    closed: Arc<AtomicUsize>,
}

impl FakeSession {
    fn new(
        agent_id: &str,
        send: impl Fn(
            CursorAgentSdkSendInput,
            CursorAgentSdkSendCallbacks,
        ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            agent_id: agent_id.to_owned(),
            send: Box::new(send),
            messages: Vec::new(),
            context_usage: None,
            run_checkpointed: None,
            rewind_after_run: None,
            is_alive: None,
            closed: Arc::default(),
        }
    }
}

impl CursorAgentSdkSession for FakeSession {
    fn agent_id(&self) -> String {
        self.agent_id.clone()
    }

    fn send(
        &self,
        input: CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>> {
        (self.send)(input, callbacks)
    }

    fn list_messages(&self) -> CursorSdkCall<Vec<Value>> {
        ready(Ok(self.messages.clone()))
    }

    fn read_context_usage(&self) -> Option<CursorSdkCall<Option<CursorContextUsage>>> {
        self.context_usage
            .as_ref()
            .map(|usage| ready(Ok(Some(*usage))))
    }

    fn run_checkpointed(&self, run_id: Option<String>) -> Option<CursorSdkCall<bool>> {
        self.run_checkpointed
            .as_ref()
            .map(|checkpointed| ready(Ok(checkpointed(run_id))))
    }

    fn rewind_after_run(&self, run_id: String) -> Option<CursorSdkCall<()>> {
        self.rewind_after_run
            .as_ref()
            .map(|rewind| ready(rewind(run_id)))
    }

    fn is_alive(&self) -> Option<bool> {
        self.is_alive.as_ref().map(|alive| alive())
    }

    fn close(&self) -> CursorSdkCall<()> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        ready(Ok(()))
    }
}

type SteerFn = Box<dyn Fn(String) -> Value + Send + Sync>;

struct FakeRun {
    agent_id: String,
    run_id: String,
    wait: Box<dyn Fn() -> CursorSdkCall<Value> + Send + Sync>,
    cancel: Box<dyn Fn() + Send + Sync>,
    steer: Option<SteerFn>,
}

impl FakeRun {
    fn new(
        agent_id: &str,
        run_id: &str,
        wait: impl Fn() -> CursorSdkCall<Value> + Send + Sync + 'static,
    ) -> Self {
        Self {
            agent_id: agent_id.to_owned(),
            run_id: run_id.to_owned(),
            wait: Box::new(wait),
            cancel: Box::new(|| {}),
            steer: None,
        }
    }

    /// A run whose wait answers at once.
    fn settled(agent_id: &str, run_id: &str, outcome: RunOutcome) -> Self {
        Self::new(agent_id, run_id, move || ready(outcome.clone()))
    }
}

impl CursorAgentSdkRun for FakeRun {
    fn run_id(&self) -> String {
        self.run_id.clone()
    }

    fn agent_id(&self) -> String {
        self.agent_id.clone()
    }

    fn wait(&self) -> CursorSdkCall<Value> {
        (self.wait)()
    }

    fn cancel(&self) -> CursorSdkCall<()> {
        (self.cancel)();
        ready(Ok(()))
    }

    fn steer(&self, text: String) -> Option<CursorSdkCall<Value>> {
        self.steer.as_ref().map(|steer| ready(Ok(steer(text))))
    }
}

fn run(run: FakeRun) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>> {
    ready(Ok(Arc::new(run) as Arc<dyn CursorAgentSdkRun>))
}

fn result(run_id: &str, status: &str) -> Value {
    json!({
        "id": run_id,
        "requestId": "native-request",
        "status": status,
        "model": { "id": "composer-2.5" },
        "durationMs": 1,
    })
}

async fn deliver(callbacks: &CursorAgentSdkSendCallbacks, update: Value) {
    let on_delta = callbacks.on_delta.as_ref().unwrap();
    on_delta(update).await.unwrap();
}

/// A runner whose one agent sends `updates` before each run starts, and then settles it.
fn scripted(agent_id: &'static str, updates: Vec<Value>, outcome: RunOutcome) -> FakeRunner {
    scripted_with_usage(agent_id, updates, outcome, None)
}

fn scripted_with_usage(
    agent_id: &'static str,
    updates: Vec<Value>,
    outcome: RunOutcome,
    context_usage: Option<CursorContextUsage>,
) -> FakeRunner {
    FakeRunner {
        open: Box::new(move |_| {
            let updates = updates.clone();
            let outcome = outcome.clone();
            let mut session = FakeSession::new(agent_id, move |_, callbacks| {
                let updates = updates.clone();
                let outcome = outcome.clone();
                Box::pin(async move {
                    for update in updates {
                        deliver(&callbacks, update).await;
                    }
                    Ok(
                        Arc::new(FakeRun::settled(agent_id, "native-cursor-run", outcome))
                            as Arc<dyn CursorAgentSdkRun>,
                    )
                })
            });
            session.context_usage.clone_from(&context_usage);
            Ok(Arc::new(session))
        }),
    }
}

fn selection(model: &str) -> ModelSelection {
    ModelSelection {
        instance_id: INSTANCE_ID.to_owned(),
        model: model.to_owned(),
        options: None,
    }
}

fn policy(cwd: &str) -> ProviderAdapterV2RuntimePolicy {
    ProviderAdapterV2RuntimePolicy {
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: ProviderInteractionMode::Default,
        cwd: Some(cwd.to_owned()),
        approval_policy: None,
        sandbox_policy: None,
        max_runtime_mode: None,
        workspace: None,
    }
}

fn mcp_session(thread_id: &str, device: bool) -> McpProviderSessionConfig {
    McpProviderSessionConfig {
        environment_id: "cursor-environment".to_owned(),
        thread_id: thread_id.to_owned(),
        provider_session_id: "cursor-session".to_owned(),
        provider_instance_id: INSTANCE_ID.to_owned(),
        project_id: None,
        agent_profile_id: None,
        endpoint: "http://127.0.0.1:43123/mcp".to_owned(),
        authorization_header: "Bearer synthetic-cursor-token".to_owned(),
        browser_tools_available: true,
        capabilities: Some(if device {
            HashSet::from(["device".to_owned()])
        } else {
            HashSet::new()
        }),
        agent_device_environment: None,
        inference_gateway: None,
        has_pending_wake: None,
    }
}

type Logs = Arc<Mutex<Vec<(String, Value)>>>;

/// One open session with its thread, and what its services saw.
struct Harness {
    workspace: tempfile::TempDir,
    cwd: String,
    name: &'static str,
    model: &'static str,
    mcp_sessions: McpProviderSessions,
    wakes: ProviderContinuationRequests,
    logs: Logs,
    runtime: Arc<CursorSessionRuntime>,
    events: ProviderAdapterV2EventStream,
    provider_thread: Value,
}

struct HarnessOptions {
    name: &'static str,
    model: &'static str,
    mcp: bool,
    interrupt_timeout: Option<Duration>,
}

impl Harness {
    async fn open(name: &'static str, model: &'static str, runner: FakeRunner) -> Self {
        let options = HarnessOptions {
            name,
            model,
            mcp: false,
            interrupt_timeout: None,
        };
        Self::open_with(options, runner, |_, _| {}).await
    }

    async fn open_with(
        options: HarnessOptions,
        runner: FakeRunner,
        configure: impl FnOnce(&mut CursorAdapterServices, &mut CursorAdapterV2Options),
    ) -> Self {
        let HarnessOptions {
            name,
            model,
            mcp,
            interrupt_timeout,
        } = options;
        let workspace = tempfile::tempdir().unwrap();
        let mut cwd = workspace.path().to_str().unwrap().to_owned();
        let thread_id = format!("cursor-{name}-thread");
        let mcp_sessions = server_mcp_provider_sessions::layer();
        if mcp {
            mcp_sessions.set(mcp_session(&thread_id, false));
        }
        let wakes = server_provider_continuation_requests::layer();
        let logs = Logs::default();
        let mut services = CursorAdapterServices::new(
            Arc::new(runner),
            CursorProviderHost {
                base_dir: cwd.clone(),
                resolve_attachment_path: Arc::new(|attachment| {
                    attachment
                        .get("path")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                }),
                resolve_extracted_text_path: None,
            },
            mcp_sessions.clone(),
            wakes.clone(),
            Arc::new(t3_orchestration_prompt),
        );
        // No test may read the developer's own Cursor files.
        services.cursor_workspace_mcp_servers =
            Arc::new(|_, _, _| Box::pin(async { Ok(Map::new()) }));
        if let Some(interrupt_timeout) = interrupt_timeout {
            services.interrupt_timeout = interrupt_timeout;
        }
        let sink = Arc::clone(&logs);
        services.log_warning = Arc::new(move |message, annotations| {
            sink.lock().unwrap().push((message.to_owned(), annotations));
        });
        let mut adapter_options = CursorAdapterV2Options {
            instance_id: INSTANCE_ID.to_owned(),
            environment: HashMap::from([
                ("HOME".to_owned(), cwd.clone()),
                ("USERPROFILE".to_owned(), cwd.clone()),
            ]),
            get_models: None,
            get_sdk_models: None,
        };
        configure(&mut services, &mut adapter_options);
        if let Some(overridden) = adapter_options.environment.remove("TEST_CWD") {
            cwd = overridden;
        }
        let adapter = make_cursor_adapter_v2(adapter_options, services);
        assert_eq!(adapter.driver(), "cursor");
        let runtime = adapter.open_cursor_session(ProviderAdapterV2OpenSessionInput {
            thread_id: thread_id.clone(),
            provider_session_id: format!("cursor-{name}-session"),
            model_selection: selection(model),
            runtime_policy: policy(&cwd),
            prompt_suggestions: None,
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
        });
        let provider_thread = runtime
            .ensure_thread(ensure_input(&thread_id, model, &cwd))
            .await
            .unwrap();
        Self {
            events: runtime.events(),
            workspace,
            cwd,
            name,
            model,
            mcp_sessions,
            wakes,
            logs,
            runtime,
            provider_thread,
        }
    }

    fn thread_id(&self) -> String {
        format!("cursor-{}-thread", self.name)
    }

    fn turn_input(&self, ordinal: u64, text: &str) -> ProviderAdapterV2TurnInput {
        let name = self.name;
        let now = "2026-01-01T00:00:00.000Z";
        serde_json::from_value(json!({
            "threadId": self.thread_id(),
            "providerThread": self.provider_thread,
            "modelSelection": selection(self.model),
            "runtimePolicy": policy(&self.cwd),
            "runId": format!("cursor-{name}-run-{ordinal}"),
            "runOrdinal": ordinal,
            "providerTurnOrdinal": ordinal,
            "attemptId": format!("cursor-{name}-attempt-{ordinal}"),
            "rootNodeId": format!("cursor-{name}-root-{ordinal}"),
            "appThread": {
                "id": self.thread_id(),
                "projectId": format!("cursor-{name}-project"),
                "createdBy": "user",
                "creationSource": "web",
                "title": format!("Cursor {name}"),
                "providerInstanceId": INSTANCE_ID,
                "modelSelection": selection(self.model),
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "branch": null,
                "worktreePath": null,
                "activeProviderThreadId": self.provider_thread["id"],
                "lineage": {
                    "parentThreadId": null,
                    "relationshipToParent": null,
                    "rootThreadId": self.thread_id(),
                },
                "forkedFrom": null,
                "createdAt": now,
                "updatedAt": now,
                "archivedAt": null,
                "settledOverride": null,
                "settledAt": null,
                "lastVisitedAt": null,
                "deletedAt": null,
            },
            "message": message(&format!("cursor-{name}-message-{ordinal}"), text),
        }))
        .unwrap()
    }

    async fn start(&self, input: ProviderAdapterV2TurnInput) {
        within("the turn's start", self.runtime.start_turn(input))
            .await
            .unwrap();
    }

    async fn resume(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> Result<(), ProviderAdapterV2Error> {
        let message_id = input.message.message_id.clone();
        let input = spread(&json!(input), json!({ "messageId": message_id }));
        let input = serde_json::from_value(input).unwrap();
        within("the resumed turn", self.runtime.resume_turn(input).unwrap()).await
    }

    async fn next(&mut self) -> Value {
        let event = within("an event", self.events.next()).await.unwrap();
        serde_json::to_value(event.unwrap()).unwrap()
    }

    async fn next_where(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        loop {
            let event = self.next().await;
            if matches(&event) {
                return event;
            }
        }
    }

    async fn until_terminal(&mut self) -> Vec<Value> {
        let mut events = Vec::new();
        loop {
            events.push(self.next().await);
            if events.last().unwrap()["type"] == "turn.terminal" {
                return events;
            }
        }
    }

    async fn next_completed(&mut self) {
        self.next_where(|event| event["type"] == "turn.terminal" && event["status"] == "completed")
            .await;
    }

    /// Runs one turn and returns its events.
    async fn turn(&mut self, text: &str) -> Vec<Value> {
        self.start(self.turn_input(1, text)).await;
        self.until_terminal().await
    }

    async fn interrupt(&self, provider_turn_id: &Value, restart: Option<bool>) {
        let input = ProviderAdapterV2InterruptInput {
            provider_thread: self.provider_thread.clone(),
            provider_turn_id: provider_turn_id.as_str().unwrap().to_owned(),
            request_runtime_restart: restart,
        };
        within("the interrupt", self.runtime.interrupt_turn(input))
            .await
            .unwrap();
    }

    async fn interrupt_running(&mut self) {
        let running = self
            .next_where(|event| {
                event["type"] == "provider_turn.updated"
                    && event["providerTurn"]["status"] == "running"
            })
            .await;
        self.interrupt(&running["providerTurn"]["id"], None).await;
    }

    fn rollback(
        &self,
        target: ProviderAdapterV2RollbackTarget,
    ) -> ProviderAdapterV2RollbackThreadInput {
        ProviderAdapterV2RollbackThreadInput {
            provider_thread: self.provider_thread.clone(),
            target,
            provider_thread_turns: Vec::new(),
        }
    }

    fn logged(&self, message: &str) -> Vec<Value> {
        let logs = self.logs.lock().unwrap();
        logs.iter()
            .filter(|(logged, _)| logged == message)
            .map(|(_, annotations)| annotations.clone())
            .collect()
    }
}

fn ensure_input(thread_id: &str, model: &str, cwd: &str) -> ProviderAdapterV2EnsureThreadInput {
    ProviderAdapterV2EnsureThreadInput {
        thread_id: thread_id.to_owned(),
        title: None,
        model_selection: selection(model),
        runtime_policy: policy(cwd),
        provider_session_id: None,
        existing_provider_thread: None,
        force_new_native_thread: None,
    }
}

fn message(id: &str, text: &str) -> Value {
    json!({
        "messageId": id,
        "createdBy": "user",
        "creationSource": "web",
        "text": text,
        "attachments": [],
    })
}

fn thread_start() -> ProviderAdapterV2RollbackTarget {
    ProviderAdapterV2RollbackTarget::ThreadStart {
        checkpoint_id: "cursor-checkpoint".to_owned(),
        app_run_ordinal: 0,
    }
}

fn of_type<'a>(events: &'a [Value], kind: &'a str) -> impl DoubleEndedIterator<Item = &'a Value> {
    events.iter().filter(move |event| event["type"] == kind)
}

/// The turn items of one type.
fn items<'a>(events: &'a [Value], kind: &'a str) -> impl DoubleEndedIterator<Item = &'a Value> {
    of_type(events, "turn_item.updated")
        .map(|event| &event["turnItem"])
        .filter(move |item| item["type"] == kind)
}

fn tool(kind: &str, call_id: &str, tool_call: Value) -> Value {
    json!({
        "type": kind,
        "modelCallId": "native-model-call",
        "callId": call_id,
        "toolCall": tool_call,
    })
}

fn text_delta(text: &str) -> Value {
    json!({ "type": "text-delta", "text": text })
}

fn sent_text(input: &CursorAgentSdkSendInput) -> String {
    let text = input.message.get("text").unwrap_or(&input.message);
    text.as_str().unwrap().to_owned()
}

/// `path.join`.
fn join(base: &str, parts: &[&str]) -> String {
    let mut path = Path::new(base).to_path_buf();
    path.extend(parts);
    path.to_str().unwrap().to_owned()
}

// adapter.test.ts:70 (5 cases)
#[tokio::test]
async fn projects_cursor_tasks_and_unfinished_tools() {
    /// `lateModel`: undefined, null, or a model.
    type LateModel = Option<Option<&'static str>>;
    let cases: [(&str, Option<&str>, LateModel); 5] = [
        ("finished", None, None),
        ("cancelled", Some("claude-opus-4-6"), None),
        ("error", Some("custom-fable"), None),
        ("finished", None, Some(Some("gpt-6-sol"))),
        ("finished", Some("gpt-6-sol"), Some(None)),
    ];
    for (status, model, late_model) in cases {
        let task = |model: Option<&str>| {
            let mut args = json!({
                "description": "Review",
                "prompt": "Review the code.",
                "subagentType": { "kind": "unspecified" },
                "agentId": "cursor-task-agent",
                "mode": "unspecified",
            });
            if let Some(model) = model {
                args["model"] = json!(model);
            }
            json!({ "type": "task", "args": args })
        };
        let mut updates = match late_model {
            Some(late_model) => vec![
                tool("tool-call-started", "task-call", task(model)),
                tool("tool-call-completed", "task-call", task(late_model)),
            ],
            // Recorded tasks stream partial args before start, then end without completion.
            None => vec![
                tool("partial-tool-call", "task-call", task(model)),
                tool("tool-call-started", "task-call", task(model)),
            ],
        };
        let read = |path: &str| json!({ "type": "read", "args": { "path": path } });
        let read_value = json!({ "fileSize": 3, "content": "ok\n", "totalLines": 1 });
        updates.extend([
            tool("tool-call-started", "read-secret", read("secret.txt")),
            tool("tool-call-started", "read-open", read("open.txt")),
            tool(
                "tool-call-completed",
                "read-open",
                spread(
                    &read("open.txt"),
                    json!({ "result": { "status": "success", "value": read_value } }),
                ),
            ),
            tool(
                "tool-call-completed",
                "shell-exit-1",
                json!({
                    "type": "shell",
                    "args": { "command": "vp test" },
                    "result": {
                        "status": "success",
                        "value": {
                            "exitCode": 1,
                            "signal": "",
                            "stdout": "",
                            "stderr": "1 failed",
                            "executionTime": 1,
                        },
                    },
                }),
            ),
        ]);
        let sent_with_mcp = Arc::new(AtomicBool::new(false));
        let saw_mcp = Arc::clone(&sent_with_mcp);
        let outcome = result("native-cursor-run", status);
        let agent = "native-cursor-lifecycle";
        let runner = FakeRunner {
            open: Box::new(move |_| {
                let (updates, outcome) = (updates.clone(), outcome.clone());
                let saw_mcp = Arc::clone(&saw_mcp);
                Ok(Arc::new(FakeSession::new(
                    agent,
                    move |input, callbacks| {
                        let has_mcp = input.options.unwrap().get("mcpServers").is_some();
                        saw_mcp.store(has_mcp, Ordering::SeqCst);
                        let (updates, outcome) = (updates.clone(), outcome.clone());
                        Box::pin(async move {
                            for update in updates {
                                deliver(&callbacks, update).await;
                            }
                            Ok(
                                Arc::new(FakeRun::settled(agent, "native-cursor-run", Ok(outcome)))
                                    as Arc<dyn CursorAgentSdkRun>,
                            )
                        })
                    },
                )))
            }),
        };
        let options = HarnessOptions {
            name: "lifecycle",
            model: "composer-2.5",
            mcp: true,
            interrupt_timeout: None,
        };
        let mut harness = Harness::open_with(options, runner, |_, _| {}).await;
        assert_eq!(
            harness.provider_thread["nativeMetadata"]["cursorStoreCwd"],
            json!(harness.cwd)
        );
        let events = harness.turn("Review the code.").await;
        assert!(sent_with_mcp.load(Ordering::SeqCst));

        let rows: Vec<&Value> = of_type(&events, "subagent.updated")
            .map(|event| &event["subagent"])
            .collect();
        let last = rows.last().unwrap();
        assert_eq!(rows[0]["status"], "running");
        assert_eq!(rows[0]["model"], json!(model));
        assert_eq!(last["model"], json!(late_model.flatten().or(model)));
        let unfinished = match status {
            "finished" => "interrupted",
            "error" => "failed",
            _ => "cancelled",
        };
        let expected = match (late_model, status) {
            (Some(_), _) => "completed",
            (None, "finished") => "idle",
            (None, _) => unfinished,
        };
        assert_eq!(last["status"], expected);
        assert_ne!(last["completedAt"], Value::Null);

        let reads: BTreeMap<&str, Value> = items(&events, "dynamic_tool")
            .filter(|item| item["toolName"] == "Read")
            .map(|item| {
                let row = json!({
                    "status": item["status"],
                    "output": item.get("output"),
                    "done": !item["completedAt"].is_null(),
                });
                (item["title"].as_str().unwrap(), row)
            })
            .collect();
        assert_eq!(
            reads,
            BTreeMap::from([
                (
                    "Read secret.txt",
                    json!({ "status": unfinished, "output": null, "done": true })
                ),
                (
                    "Read open.txt",
                    json!({ "status": "completed", "output": read_value, "done": true })
                ),
            ])
        );
        let nodes: BTreeMap<&str, &str> = of_type(&events, "node.updated")
            .map(|event| &event["node"])
            .filter(|node| node["kind"] == "tool_call")
            .map(|node| {
                (
                    node["nativeItemRef"]["nativeId"].as_str().unwrap(),
                    node["status"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            nodes,
            BTreeMap::from([
                ("read-secret", unfinished),
                ("read-open", "completed"),
                ("shell-exit-1", "failed"),
            ])
        );
    }
}

struct TurnEndCase {
    reason: &'static str,
    updates: Vec<Value>,
    wait: RunOutcome,
    /// The failure's class and message.
    failure: Option<(&'static str, &'static str)>,
    answers: Option<Vec<&'static str>>,
    usage: Option<Value>,
    context_fill: Option<CursorContextUsage>,
}

impl TurnEndCase {
    fn new(
        reason: &'static str,
        updates: Vec<Value>,
        wait: RunOutcome,
        failure: Option<(&'static str, &'static str)>,
    ) -> Self {
        Self {
            reason,
            updates,
            wait,
            failure,
            answers: None,
            usage: None,
            context_fill: None,
        }
    }
}

// adapter.test.ts:330 (11 cases)
#[tokio::test]
async fn ends_the_turn_with() {
    const NO_PROGRESS: &str = "Agent turn stopped after repeated resume attempts made no progress";
    const DISCONNECTED: &str = "Connection failed repeatedly";
    let error = |error: Value| -> RunOutcome {
        Ok(json!({ "id": "native-cursor-run", "status": "error", "error": error }))
    };
    let failed = |message: &str| error(json!({ "message": message }));
    let turn_ended = || json!({ "type": "turn-ended" });
    let blocked = "Model Blocked Please ask your admin to enable access to Claude Fable 5.";
    let cases = [
        TurnEndCase::new(
            "the SDK's detailed plan usage limit code",
            vec![],
            error(json!({
                "message": "You've hit your usage limit",
                "code": "PRO_USER_USAGE_LIMIT",
            })),
            Some(("usage_limit", "You've hit your usage limit")),
        ),
        TurnEndCase::new(
            "the weekly usage limit Cursor reports with its pricing code",
            vec![],
            error(json!({
                "message": "Weekly usage limit reached. It resets in 5 days.",
                "code": "USAGE_PRICING_REQUIRED",
            })),
            Some((
                "usage_limit",
                "Weekly usage limit reached. It resets in 5 days.",
            )),
        ),
        TurnEndCase::new(
            "a model outside the plan that shares the weekly limit's code",
            vec![],
            error(json!({
                "message": "Claude Opus 5.5 is not included in your weekly usage",
                "code": "USAGE_PRICING_REQUIRED",
            })),
            Some((
                "provider_error",
                "Claude Opus 5.5 is not included in your weekly usage",
            )),
        ),
        TurnEndCase::new(
            "a capacity refusal Cursor reports as exhausted capacity",
            vec![],
            error(json!({
                "message": "Unable to reach the model provider.",
                "code": "RESOURCE_EXHAUSTED",
            })),
            Some((
                "provider_error",
                "The model provider is rate-limiting or temporarily out of capacity. Please try again in a moment.",
            )),
        ),
        TurnEndCase::new(
            "the error Cursor's run ended with",
            vec![],
            failed(blocked),
            Some(("provider_error", blocked)),
        ),
        TurnEndCase::new(
            "the SDK rate limit that broke the run",
            vec![],
            // As the runner builds it from the thrown error.
            Err(CursorAgentSdkRunnerError {
                cause_value: Some(json!({
                    "message": "Too many requests",
                    "code": "resource_exhausted",
                    "status": 429,
                })),
                ..CursorAgentSdkRunnerError::new(
                    "run.wait",
                    "Too many requests (resource_exhausted, HTTP 429)",
                )
            }),
            Some((
                "provider_error",
                "The model provider is rate-limiting or temporarily out of capacity. Please try again in a moment.",
            )),
        ),
        TurnEndCase::new(
            "a transport dump sent after earlier commentary",
            vec![
                text_delta("Checking the build first."),
                json!({ "type": "step-completed", "stepId": 1, "stepDurationMs": 1 }),
                text_delta("Error: RetriableError: WritableIterable is closed"),
            ],
            Ok(result("native-cursor-run", "finished")),
            Some((
                "transport_error",
                "Error: RetriableError: WritableIterable is closed",
            )),
        ),
        TurnEndCase::new(
            "no failure when Cursor's resume after the turn ended made no progress",
            vec![
                text_delta("The answer."),
                turn_ended(),
                text_delta("A regenerated closing."),
                turn_ended(),
            ],
            failed(NO_PROGRESS),
            None,
        ),
        TurnEndCase::new(
            "the error a continuation after the turn ended stopped with",
            vec![
                text_delta("The answer."),
                turn_ended(),
                text_delta("Following up on the stop hook."),
            ],
            failed(NO_PROGRESS),
            Some(("provider_error", NO_PROGRESS)),
        ),
        TurnEndCase {
            answers: Some(vec![]),
            ..TurnEndCase::new(
                "no answer from a resume after the turn ended that made no progress",
                vec![turn_ended()],
                Ok(json!({
                    "id": "native-cursor-run",
                    "status": "error",
                    "error": { "message": NO_PROGRESS },
                    "result": "A regenerated closing.",
                })),
                None,
            )
        },
        TurnEndCase::new(
            "no failure when the connection fails after the turn ended",
            vec![text_delta("Done."), turn_ended()],
            failed(DISCONNECTED),
            None,
        ),
        TurnEndCase::new(
            "a connection failure before the turn ends",
            vec![text_delta("Working.")],
            failed(DISCONNECTED),
            Some(("provider_error", DISCONNECTED)),
        ),
        TurnEndCase::new(
            "a connection failure during a continuation after the turn ended",
            vec![
                text_delta("Done."),
                turn_ended(),
                json!({ "type": "step-started", "stepId": 2 }),
            ],
            failed(DISCONNECTED),
            Some(("provider_error", DISCONNECTED)),
        ),
        TurnEndCase {
            usage: Some(json!({
                "inputTokens": 31_961,
                "cachedInputTokens": 0,
                "cacheCreationTokens": 31_955,
                "outputTokens": 181,
            })),
            context_fill: Some(CursorContextUsage {
                used_tokens: 8_304,
                max_tokens: 200_000,
            }),
            ..TurnEndCase::new(
                "the token usage Cursor reported",
                vec![
                    text_delta("Done."),
                    json!({
                        "type": "turn-ended",
                        "usage": {
                            "inputTokens": 31_961,
                            "outputTokens": 181,
                            "cacheReadTokens": 0,
                            "cacheWriteTokens": 31_955,
                        },
                    }),
                ],
                Ok(result("native-cursor-run", "finished")),
                None,
            )
        },
    ];
    for case in cases {
        let reason = case.reason;
        let runner = scripted_with_usage(
            "native-cursor-failure",
            case.updates,
            case.wait,
            case.context_fill,
        );
        let mut harness = Harness::open("failure", "claude-fable-5", runner).await;
        let events = harness.turn("hi").await;
        let terminal = events.last().unwrap();
        let status = if case.failure.is_none() {
            "completed"
        } else {
            "failed"
        };
        assert_eq!(terminal["status"], status, "{reason}");
        assert_eq!(
            terminal["failure"]["class"],
            json!(case.failure.map(|(class, _)| class)),
            "{reason}"
        );
        assert_eq!(
            terminal["failure"]["message"],
            json!(case.failure.map(|(_, message)| message)),
            "{reason}"
        );
        if let Some(answers) = case.answers {
            let texts: Vec<&Value> = of_type(&events, "message.updated")
                .filter(|event| event["message"]["role"] == "assistant")
                .map(|event| &event["message"]["text"])
                .collect();
            assert_eq!(json!(texts), json!(answers), "{reason}");
        }
        if let Some(usage) = case.usage {
            let turn = of_type(&events, "provider_turn.updated")
                .map(|event| &event["providerTurn"])
                .rfind(|turn| !turn["completedAt"].is_null())
                .unwrap();
            for (key, value) in usage.as_object().unwrap() {
                assert_eq!(&turn["turnTokenUsage"][key], value, "{reason}: {key}");
            }
            assert_eq!(turn["tokenUsage"]["usedTokens"], 8_304);
            assert_eq!(turn["tokenUsage"]["maxTokens"], 200_000);
        }
    }
}

// adapter.test.ts:658
#[tokio::test]
async fn fails_standalone_sdk_transport_diagnostics_and_compacts_with_sdk_summarize() {
    let summarize_requests: Arc<Mutex<Vec<bool>>> = Arc::default();
    let requests = Arc::clone(&summarize_requests);
    let runner = FakeRunner {
        open: Box::new(move |_| {
            let requests = Arc::clone(&requests);
            Ok(Arc::new(FakeSession::new(
                "native-cursor-error",
                move |input, _| {
                    let mut requests = requests.lock().unwrap();
                    requests.push(input.summarize == Some(true));
                    let run_id = format!("native-cursor-run-{}", requests.len());
                    let text = if requests.len() == 1 {
                        "Error: RetriableError: WritableIterable is closed"
                    } else {
                        "Summary of the conversation so far"
                    };
                    let outcome = spread(&result(&run_id, "finished"), json!({ "result": text }));
                    run(FakeRun::settled(
                        "native-cursor-error",
                        &run_id,
                        Ok(outcome),
                    ))
                },
            )))
        }),
    };
    let mut harness = Harness::open("error", "composer-2.5", runner).await;
    let first = harness.turn("continue").await;
    let terminal = first.last().unwrap();
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["class"], "transport_error");

    let input = harness.turn_input(2, "ignored by compactThread");
    let compact = harness.runtime.compact_thread(input).unwrap();
    within("the compaction", compact).await.unwrap();
    let events = harness.until_terminal().await;
    assert_eq!(*summarize_requests.lock().unwrap(), [false, true]);
    assert!(
        !json!(events)
            .to_string()
            .contains("Summary of the conversation so far")
    );
}

// adapter.test.ts:807
#[tokio::test]
async fn marks_failed_turns_as_prompt_dropped_only_when_cursor_did_not_checkpoint_the_run() {
    let send_calls = Arc::new(AtomicUsize::new(0));
    let runner = FakeRunner {
        open: Box::new(move |_| {
            let send_calls = Arc::clone(&send_calls);
            let mut session = FakeSession::new("native-cursor-dropped", move |_, _| {
                let call = send_calls.fetch_add(1, Ordering::SeqCst) + 1;
                let run_id = format!("native-cursor-run-{call}");
                let outcome = json!({
                    "id": run_id,
                    "status": "error",
                    "error": {
                        "message": "AI Model Not Found Invalid parameters for registry model: \"gemini-4-neon\"",
                    },
                });
                run(FakeRun::settled(
                    "native-cursor-dropped",
                    &run_id,
                    Ok(outcome),
                ))
            });
            session.run_checkpointed = Some(Box::new(|run_id| {
                run_id.as_deref() == Some("native-cursor-run-2")
            }));
            Ok(Arc::new(session))
        }),
    };
    let mut harness = Harness::open("dropped", "gemini-4-neon", runner).await;
    for (ordinal, dropped) in [(1, Some(true)), (2, None)] {
        harness.start(harness.turn_input(ordinal, "Resume")).await;
        let events = harness.until_terminal().await;
        let terminal = events.last().unwrap();
        assert_eq!(terminal["status"], "failed");
        assert_eq!(
            terminal.get("promptDropped"),
            dropped.map(Value::Bool).as_ref()
        );
        let turn = of_type(&events, "provider_turn.updated")
            .next_back()
            .unwrap();
        assert_eq!(
            turn["providerTurn"].get("promptDropped"),
            dropped.map(Value::Bool).as_ref()
        );
    }
}

#[derive(Default)]
struct DeviceScript {
    sent: Vec<String>,
    rewound_after: Vec<String>,
    rewind_fails: bool,
    next_run_fails: bool,
    next_summary: Option<Value>,
    created_agents: usize,
}

struct DeviceTurn {
    compact: bool,
    native_thread_has_turns: Option<bool>,
    model: &'static str,
    fails: bool,
    summary: Option<Value>,
    app_context: Option<Vec<ProviderAdapterV2AppContextEntry>>,
}

impl DeviceTurn {
    fn new(model: &'static str) -> Self {
        Self {
            compact: false,
            native_thread_has_turns: None,
            model,
            fails: false,
            summary: None,
            app_context: None,
        }
    }
}

struct DeviceConversation {
    harness: Harness,
    script: Arc<Mutex<DeviceScript>>,
    ordinal: u64,
    last_events: Vec<Value>,
}

impl DeviceConversation {
    /// Which instructions the turn sent: orchestration, devices, runtime.
    async fn send(&mut self, turn: DeviceTurn) -> (bool, bool, bool) {
        self.ordinal += 1;
        {
            let mut script = self.script.lock().unwrap();
            script.next_run_fails = turn.fails;
            script.next_summary = turn.summary;
        }
        let mut input = self.harness.turn_input(self.ordinal, "Open the app.");
        input.model_selection = selection(turn.model);
        input.native_thread_has_turns = turn.native_thread_has_turns;
        input.app_context = turn.app_context;
        if turn.compact {
            let compact = self.harness.runtime.compact_thread(input).unwrap();
            within("the compaction", compact).await.unwrap();
        } else {
            self.harness.start(input).await;
        }
        self.last_events = self.harness.until_terminal().await;
        let sent = self.last_sent();
        (
            sent.contains("## Ortres orchestration"),
            sent.contains("## Ortres devices"),
            sent.contains("<runtime_info>"),
        )
    }

    fn last_sent(&self) -> String {
        self.script.lock().unwrap().sent.last().unwrap().clone()
    }

    fn last_provider_turn(&self) -> Value {
        let last = of_type(&self.last_events, "provider_turn.updated").next_back();
        last.unwrap()["providerTurn"].clone()
    }

    fn set_device_access(&self, device: bool) {
        let session = mcp_session(&self.harness.thread_id(), device);
        self.harness.mcp_sessions.set(session);
    }
}

fn device_runner(script: &Arc<Mutex<DeviceScript>>) -> FakeRunner {
    let script = Arc::clone(script);
    FakeRunner {
        open: Box::new(move |input| {
            let agent_id = input.agent_id.unwrap_or_else(|| {
                let mut script = script.lock().unwrap();
                script.created_agents += 1;
                format!("native-cursor-device-{}", script.created_agents)
            });
            let send_script = Arc::clone(&script);
            let agent = agent_id.clone();
            let mut session = FakeSession::new(&agent_id, move |input, callbacks| {
                let text = sent_text(&input);
                let mut script = send_script.lock().unwrap();
                script.sent.push(text.clone());
                let run_id = format!("native-cursor-run-{}", script.sent.len());
                let fails = std::mem::take(&mut script.next_run_fails);
                let summary = script.next_summary.take();
                let outcome = if fails {
                    spread(
                        &result(&run_id, "error"),
                        json!({ "error": { "message": "transient failure" } }),
                    )
                } else {
                    result(&run_id, "finished")
                };
                let agent_id = agent.clone();
                run(FakeRun::new(&agent, &run_id, move || {
                    let callbacks = callbacks.clone();
                    // The SDK echoes the text it was sent, instructions included.
                    let echo = json!({
                        "type": "user-message-appended",
                        "userMessage": {
                            "type": "user_message",
                            "session_id": agent_id,
                            "text": text,
                        },
                    });
                    let summary = summary.clone();
                    let outcome = outcome.clone();
                    Box::pin(async move {
                        deliver(&callbacks, echo).await;
                        if let Some(summary) = summary {
                            let completed = json!({ "type": "summary-completed" });
                            deliver(&callbacks, spread(&completed, summary)).await;
                        }
                        Ok(outcome)
                    })
                }))
            });
            let rewind_script = Arc::clone(&script);
            session.rewind_after_run = Some(Box::new(move |run_id| {
                let mut script = rewind_script.lock().unwrap();
                if script.rewind_fails {
                    return Err(CursorAgentSdkRunnerError::new(
                        "agent.rewind",
                        "store unavailable",
                    ));
                }
                script.rewound_after.push(run_id);
                Ok(())
            }));
            Ok(Arc::new(session))
        }),
    }
}

// adapter.test.ts:950
#[tokio::test]
async fn sends_t3_instructions_to_each_cursor_conversation_that_lacks_them() {
    const COMPOSER: &str = "composer-2.5";
    const NEON: &str = "gemini-4-neon";
    let script: Arc<Mutex<DeviceScript>> = Arc::default();
    let harness = Harness::open("device", COMPOSER, device_runner(&script)).await;
    // Starts at run 5: a conversation from before device instructions existed, now resumed.
    let mut chat = DeviceConversation {
        harness,
        script,
        ordinal: 4,
        last_events: Vec::new(),
    };
    let plain = || DeviceTurn::new(COMPOSER);
    let neon = || DeviceTurn::new(NEON);

    chat.set_device_access(true);
    assert_eq!(chat.send(plain()).await, (false, true, true));
    assert_eq!(chat.send(plain()).await, (false, false, false));
    chat.send(DeviceTurn {
        compact: true,
        ..plain()
    })
    .await;
    assert_eq!(
        chat.send(plain()).await,
        (true, true, true),
        "compaction drops what the conversation was told"
    );
    chat.set_device_access(false);
    assert_eq!(chat.send(plain()).await, (false, false, false));
    chat.set_device_access(true);
    assert_eq!(
        chat.send(plain()).await,
        (false, true, false),
        "device access turned on later"
    );
    assert_eq!(chat.send(plain()).await, (false, false, false));

    let failing = |turn: DeviceTurn| DeviceTurn {
        fails: true,
        ..turn
    };
    assert_eq!(
        chat.send(failing(neon())).await,
        (false, false, true),
        "a model change resends runtime instructions"
    );
    assert_eq!(
        chat.send(plain()).await,
        (false, false, true),
        "reverting after a failed model-change run resends runtime instructions"
    );
    assert!(chat.last_sent().contains("as composer-2.5"));
    assert_eq!(
        chat.send(failing(plain())).await,
        (false, false, false),
        "an unchanged turn omits runtime instructions even when it fails"
    );
    assert_eq!(
        chat.send(plain()).await,
        (false, false, false),
        "a failed unchanged turn keeps delivered runtime instructions"
    );
    assert_eq!(chat.send(failing(neon())).await, (false, false, true));
    assert_eq!(
        chat.send(neon()).await,
        (false, false, true),
        "a failed turn does not record runtime instructions as delivered"
    );
    assert!(chat.last_sent().contains("as gemini-4-neon"));
    let summarized = |turn: DeviceTurn, summary: Value| DeviceTurn {
        summary: Some(summary),
        ..turn
    };
    assert_eq!(
        chat.send(summarized(neon(), json!({ "failed": true })))
            .await,
        (false, false, false)
    );
    assert_eq!(
        chat.send(summarized(neon(), json!({}))).await,
        (false, false, false),
        "a failed auto-compaction keeps delivered instructions"
    );
    assert_eq!(
        chat.send(neon()).await,
        (true, true, true),
        "auto-compaction drops what the conversation was told"
    );
    assert_eq!(chat.send(neon()).await, (false, false, false));

    let kept_turn = chat.last_provider_turn();
    chat.send(neon()).await;
    let rollback_to_kept = chat
        .harness
        .rollback(ProviderAdapterV2RollbackTarget::ProviderTurn {
            checkpoint_id: "cursor-device-kept-checkpoint".to_owned(),
            app_run_ordinal: chat.ordinal - 1,
            provider_turn: kept_turn.clone(),
            message: None,
        });
    let with_turns = |has_turns| DeviceTurn {
        native_thread_has_turns: Some(has_turns),
        ..DeviceTurn::new(NEON)
    };
    chat.script.lock().unwrap().rewind_fails = true;
    let failed = chat
        .harness
        .runtime
        .rollback_thread(rollback_to_kept.clone())
        .await;
    assert!(matches!(
        failed,
        Err(ProviderAdapterV2Error::RollbackThread { .. })
    ));
    chat.script.lock().unwrap().rewind_fails = false;
    assert_eq!(
        chat.send(with_turns(true)).await,
        (false, false, false),
        "a failed rewind leaves the conversation, and what it was told, unchanged"
    );
    let rewound = chat
        .harness
        .runtime
        .rollback_thread(rollback_to_kept)
        .await
        .unwrap();
    assert_eq!(
        json!(chat.script.lock().unwrap().rewound_after),
        json!([kept_turn["nativeTurnRef"]["nativeId"]])
    );
    assert_eq!(
        rewound.provider_thread["nativeThreadRef"], chat.harness.provider_thread["nativeThreadRef"],
        "Cursor rewinds the same agent"
    );
    assert_eq!(
        chat.send(with_turns(true)).await,
        (true, true, true),
        "the rewound conversation may have dropped instructions a later turn carried"
    );

    let rolled_back = chat
        .harness
        .runtime
        .rollback_thread(chat.harness.rollback(thread_start()))
        .await
        .unwrap()
        .provider_thread;
    let before = &chat.harness.provider_thread;
    assert_eq!(rolled_back["id"], before["id"]);
    assert_ne!(
        rolled_back["nativeThreadRef"]["nativeId"], before["nativeThreadRef"]["nativeId"],
        "a rollback to the thread's start has no checkpoint to rewind onto"
    );
    chat.harness.provider_thread = rolled_back;
    assert_eq!(
        chat.send(with_turns(false)).await,
        (true, true, true),
        "the fresh agent after a rollback has been told nothing"
    );

    let with_profile = |instructions: &str| DeviceTurn {
        app_context: Some(vec![
            ProviderAdapterV2AppContextEntry {
                key: "agent_profile".to_owned(),
                text: instructions.to_owned(),
                trusted: Some(true),
            },
            ProviderAdapterV2AppContextEntry {
                key: "mcp_app_item-1".to_owned(),
                text: "Pressed: blue".to_owned(),
                trusted: None,
            },
        ]),
        ..DeviceTurn::new(NEON)
    };
    chat.send(with_profile("Only flag real bugs.")).await;
    assert!(
        chat.last_sent()
            .contains("<agent_profile>Only flag real bugs.</agent_profile>")
    );
    assert!(!chat.last_sent().contains("Pressed: blue"));
    assert!(
        !json!(chat.last_events)
            .to_string()
            .contains("Only flag real bugs."),
        "the profile never reaches what the app shows"
    );
    chat.send(with_profile("Only flag real bugs.")).await;
    assert!(
        !chat.last_sent().contains("<agent_profile>"),
        "a delivered profile is not resent"
    );
    let edited = "<agent_profile>Only flag security bugs.</agent_profile>";
    chat.send(with_profile("Only flag security bugs.")).await;
    assert!(
        chat.last_sent().contains(edited),
        "an edited profile is sent again"
    );
    chat.send(summarized(
        with_profile("Only flag security bugs."),
        json!({}),
    ))
    .await;
    chat.send(with_profile("Only flag security bugs.")).await;
    assert!(
        chat.last_sent().contains(edited),
        "compaction drops the delivered profile"
    );
}

#[derive(Default)]
struct SteerScript {
    sent: Vec<String>,
    resumed_runs: Vec<usize>,
    checkpointed_runs: HashSet<String>,
    run_ends: Vec<watch::Sender<Option<&'static str>>>,
    callbacks: Vec<CursorAgentSdkSendCallbacks>,
}

/// Runs that settle when the test, or a cancel, ends them.
fn open_ended_runner(script: &Arc<Mutex<SteerScript>>) -> FakeRunner {
    const AGENT: &str = "native-cursor-steer";
    let script = Arc::clone(script);
    FakeRunner {
        open: Box::new(move |_| {
            let send_script = Arc::clone(&script);
            let mut session = FakeSession::new(AGENT, move |input, callbacks| {
                let mut script = send_script.lock().unwrap();
                script.sent.push(sent_text(&input));
                let call = script.sent.len();
                if input.resume == Some(true) {
                    script.resumed_runs.push(call);
                }
                let run_id = format!("native-cursor-run-{call}");
                let ended = watch::Sender::new(None);
                script.run_ends.push(ended.clone());
                script.callbacks.push(callbacks);
                let cancelled = ended.clone();
                let id = run_id.clone();
                run(FakeRun {
                    cancel: Box::new(move || {
                        cancelled.send_replace(Some("cancelled"));
                    }),
                    ..FakeRun::new(AGENT, &run_id, move || {
                        let mut ended = ended.subscribe();
                        let id = id.clone();
                        Box::pin(async move {
                            let status = ended.wait_for(Option::is_some).await.unwrap().unwrap();
                            Ok(result(&id, status))
                        })
                    })
                })
            });
            // Cursor keeps a cancelled run in the conversation only once it saved a checkpoint.
            let script = Arc::clone(&script);
            session.run_checkpointed = Some(Box::new(move |run_id| {
                let script = script.lock().unwrap();
                let run_id =
                    run_id.unwrap_or_else(|| format!("native-cursor-run-{}", script.sent.len()));
                script.checkpointed_runs.contains(&run_id)
            }));
            Ok(Arc::new(session))
        }),
    }
}

// adapter.test.ts:1309
#[tokio::test]
async fn carries_a_dropped_prompt_forward_and_resumes_a_checkpointed_one_natively() {
    let script: Arc<Mutex<SteerScript>> = Arc::default();
    let mut harness = Harness::open("steer", "composer-2.5", open_ended_runner(&script)).await;
    let sent = |index: usize| script.lock().unwrap().sent[index].clone();
    let resumed = || script.lock().unwrap().resumed_runs.clone();
    let checkpoint = |run: usize| {
        let run_id = format!("native-cursor-run-{run}");
        script.lock().unwrap().checkpointed_runs.insert(run_id);
    };
    let finish = |index: usize| {
        let ended = script.lock().unwrap().run_ends[index].clone();
        ended.send_replace(Some("finished"));
    };

    let unknown = harness.resume(harness.turn_input(1, "")).await.unwrap_err();
    let ProviderAdapterV2Error::TurnStart {
        cause: Some(cause), ..
    } = unknown
    else {
        panic!("expected a turn start error, got {unknown:?}");
    };
    assert_eq!(
        cause["_tag"], "ProviderResumeUnsupportedError",
        "nothing Cursor checkpointed and no known stopped request: nothing to resume"
    );
    assert!(script.lock().unwrap().sent.is_empty());

    let first_prompt = "Write me a 1000 word story about a dog.";
    let steer_text = "No wait, a pig please.";
    harness.start(harness.turn_input(1, first_prompt)).await;
    harness.interrupt_running().await;
    harness.start(harness.turn_input(2, steer_text)).await;
    assert_eq!(script.lock().unwrap().sent.len(), 2);
    let steered = sent(1);
    assert!(steered.contains(steer_text));
    assert!(
        steered.contains(first_prompt),
        "the interrupted prompt is missing from the run that replaces it"
    );
    assert!(
        steered.contains("<runtime_info>"),
        "an interrupted first run did not deliver runtime instructions"
    );

    finish(1);
    harness.next_completed().await;
    harness.start(harness.turn_input(3, "Now a cow.")).await;
    assert!(
        !sent(2).contains(first_prompt),
        "a finished turn carries nothing forward"
    );
    assert!(
        !sent(2).contains("<runtime_info>"),
        "a finished turn delivered runtime instructions"
    );

    // Stopped before Cursor checkpointed it: resume replays the exact request Cursor dropped.
    harness.interrupt_running().await;
    harness.resume(harness.turn_input(4, "")).await.unwrap();
    assert!(resumed().is_empty());
    assert_eq!(sent(3), sent(2));

    // Stopped after a checkpoint: Cursor's own ResumeAction continues it, with no message.
    checkpoint(4);
    harness.interrupt_running().await;
    harness.resume(harness.turn_input(5, "")).await.unwrap();
    assert_eq!(resumed(), [5]);
    assert_eq!(sent(4), "");

    // The resumed run is stopped before its own checkpoint; the request is still in history.
    harness.interrupt_running().await;
    harness.resume(harness.turn_input(6, "")).await.unwrap();
    assert_eq!(resumed(), [5, 6]);

    harness.interrupt_running().await;
    harness
        .start(harness.turn_input(7, "Make it shorter."))
        .await;
    assert!(
        !sent(6).contains("Now a cow."),
        "a request Cursor checkpointed is not carried forward"
    );

    // A turn that ended without a Stop (a usage limit, say) resumes from Cursor's checkpoint,
    // and stays resumable when that resume is stopped before saving its own.
    checkpoint(7);
    finish(6);
    harness.next_completed().await;
    harness.resume(harness.turn_input(8, "")).await.unwrap();
    harness.interrupt_running().await;
    harness.resume(harness.turn_input(9, "")).await.unwrap();
    assert_eq!(resumed(), [5, 6, 8, 9]);

    // Compaction before a checkpointed stop invalidates the interrupted run's runtime
    // instructions, so a subsequent native resume completion must not suppress them on the
    // follow-up turn.
    finish(8);
    harness.next_completed().await;
    let neon = |mut input: ProviderAdapterV2TurnInput| {
        input.model_selection = selection("gemini-4-neon");
        input
    };
    harness
        .start(neon(harness.turn_input(10, "Switch model.")))
        .await;
    assert!(sent(9).contains("as gemini-4-neon"));
    let callbacks = script.lock().unwrap().callbacks[9].clone();
    deliver(&callbacks, json!({ "type": "summary-completed" })).await;
    checkpoint(10);
    harness.interrupt_running().await;
    harness
        .resume(neon(harness.turn_input(11, "")))
        .await
        .unwrap();
    assert_eq!(sent(10), "");
    finish(10);
    harness.next_completed().await;
    harness
        .start(neon(harness.turn_input(12, "After resume.")))
        .await;
    assert!(
        sent(11).contains("as gemini-4-neon"),
        "native resume after compaction must not mark invalidated runtime instructions delivered"
    );
}

// adapter.test.ts:1580
#[tokio::test]
async fn projects_cursor_directory_trees_and_lint_diagnostics_as_file_search_results() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().to_str().unwrap();
    let ls_node = |path: &str, files: Value, directories: Value| {
        json!({
            "childrenDirs": directories,
            "childrenFiles": files,
            "childrenWereProcessed": true,
            "fullSubtreeExtensionCounts": {},
            "numFiles": 0,
            "absPath": path,
        })
    };
    let ls = |path: &str, result: Value| json!({ "type": "ls", "args": { "path": path }, "result": result });
    let tree = |root: Value| json!({ "status": "success", "value": { "directoryTreeRoot": root } });
    let failed = |error: &str| json!({ "status": "error", "error": error });
    let nested = ls_node(
        &join(workspace, &["src", "nested"]),
        json!([{ "name": "util.ts" }]),
        json!([]),
    );
    let src = ls_node(
        &join(workspace, &["src"]),
        json!([{ "name": "index.ts" }]),
        json!([nested]),
    );
    let empty = join(workspace, &["empty"]);
    let missing = join(workspace, &["missing"]);
    let weather = json!({
        "type": "mcp",
        "args": {
            "providerIdentifier": "weather",
            "toolName": "get_weather",
            "args": { "city": "Berlin" },
        },
    });
    let mut counts = Map::new();
    counts.insert(
        workspace.to_owned(),
        json!({
            "type": "count",
            "output": {
                "counts": [
                    { "file": "src/a.ts", "count": 1 },
                    { "file": "src/b.ts", "count": 3 },
                ],
                "total": 4,
            },
        }),
    );
    let done = |call_id: &str, tool_call: Value| tool("tool-call-completed", call_id, tool_call);
    let updates = vec![
        tool("tool-call-started", "mcp-weather", weather.clone()),
        done(
            "mcp-weather",
            spread(
                &weather,
                json!({ "result": {
                    "status": "success",
                    "value": {
                        "content": [
                            { "text": { "text": "Preview complete" } },
                            { "image": { "data": "iVBORw0KGgo=", "mimeType": "image/png" } },
                        ],
                        "isError": false,
                    },
                } }),
            ),
        ),
        done(
            "read-file",
            json!({
                "type": "read",
                "args": { "path": "src/env.ts" },
                "result": {
                    "status": "success",
                    "value": { "fileSize": 12, "content": "---\nfile body", "totalLines": 2 },
                },
            }),
        ),
        done(
            "ls-nested",
            ls(
                workspace,
                tree(ls_node(
                    workspace,
                    json!([{ "name": "README.md" }]),
                    json!([src]),
                )),
            ),
        ),
        done(
            "ls-empty",
            ls(&empty, tree(ls_node(&empty, json!([]), json!([])))),
        ),
        done("ls-failed", ls(&missing, failed("ENOENT"))),
        done(
            "grep-failed",
            json!({
                "type": "grep",
                "args": { "pattern": "TODO", "path": "src" },
                "result": failed("search failed"),
            }),
        ),
        done(
            "grep-counts",
            json!({
                "type": "grep",
                "args": { "pattern": "TODO", "outputMode": "count" },
                "result": { "status": "success", "value": { "workspaceResults": counts } },
            }),
        ),
        done(
            "glob-failed",
            json!({
                "type": "glob",
                "args": { "globPattern": "*.ts" },
                "result": failed("search failed"),
            }),
        ),
        done(
            "lints",
            json!({
                "type": "readLints",
                "args": { "paths": ["src/a.ts", "src/b.ts"] },
                "result": {
                    "status": "success",
                    "value": {
                        "totalFiles": 2,
                        "totalDiagnostics": 3,
                        "fileDiagnostics": [
                            {
                                "path": "src/a.ts",
                                "diagnosticsCount": 2,
                                "diagnostics": [
                                    {
                                        "message": "Unused variable",
                                        "code": "TS6133",
                                        "source": "ts",
                                        "severity": "warning",
                                        "range": { "start": { "line": 0, "character": 4 } },
                                    },
                                    {
                                        "message": "Cannot find name",
                                        "code": "TS2304",
                                        "source": "ts",
                                        "severity": "error",
                                        "range": { "start": { "line": 11 } },
                                    },
                                ],
                            },
                            {
                                "path": "src/b.ts",
                                "diagnosticsCount": 1,
                                "diagnostics": [
                                    {
                                        "message": "File-level diagnostic",
                                        "code": "TS0",
                                        "source": "ts",
                                        "severity": "information",
                                    },
                                ],
                            },
                        ],
                    },
                },
            }),
        ),
        done(
            "lints-empty",
            json!({
                "type": "readLints",
                "args": { "paths": ["src/clean.ts"] },
                "result": {
                    "status": "success",
                    "value": {
                        "totalFiles": 1,
                        "totalDiagnostics": 0,
                        "fileDiagnostics": [
                            { "path": "src/clean.ts", "diagnosticsCount": 0, "diagnostics": [] },
                        ],
                    },
                },
            }),
        ),
        done(
            "lints-failed",
            json!({
                "type": "readLints",
                "args": { "paths": ["src/a.ts"] },
                "result": failed("lint failed"),
            }),
        ),
        tool(
            "tool-call-started",
            "slow-shell",
            json!({ "type": "shell", "args": { "command": "slow-shell" } }),
        ),
        tool(
            "tool-call-started",
            "fast-shell",
            json!({ "type": "shell", "args": { "command": "fast-shell" } }),
        ),
        json!({
            "type": "shell-tool-call-delta",
            "callId": "slow-shell",
            "modelCallId": "native-model-call",
            "stream": "stdout",
            "content": "tick 1\n",
        }),
        json!({
            "type": "shell-output-delta",
            "event": { "case": "exit", "value": { "code": 0 }, "toolCallId": "slow-shell" },
        }),
    ];
    let runner = scripted(
        "native-cursor-search",
        updates,
        Ok(result("native-cursor-run", "finished")),
    );
    let mut harness = Harness::open("search", "composer-2.5", runner).await;
    let events = harness.turn("inspect the workspace").await;

    let mcp_items: Vec<&Value> = items(&events, "dynamic_tool")
        .filter(|item| item["toolName"] == "mcp__weather__get_weather")
        .collect();
    let statuses: Vec<&Value> = mcp_items.iter().map(|item| &item["status"]).collect();
    assert_eq!(json!(statuses), json!(["running", "completed"]));
    for item in &mcp_items {
        assert_eq!(item["title"], "get weather");
        assert_eq!(
            item["toolSource"],
            json!({ "key": "mcp:weather", "name": "weather", "kind": "integration" })
        );
        assert_eq!(item["input"], json!({ "city": "Berlin" }));
    }
    let shells: HashMap<&str, &Value> = items(&events, "command_execution")
        .map(|item| (item["id"].as_str().unwrap(), &item["input"]))
        .collect();
    let deltas: Vec<Value> = of_type(&events, "command_output.delta")
        .map(|event| {
            let command = shells[event["itemId"].as_str().unwrap()];
            json!({ "command": command, "chunk": event["chunk"] })
        })
        .collect();
    assert_eq!(
        deltas,
        [json!({ "command": "slow-shell", "chunk": "tick 1\n" })]
    );
    let images = crate::tool_output::tool_output_images(&mcp_items.last().unwrap()["output"]);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(images[0].data.as_deref(), Some("iVBORw0KGgo="));
    let reads: Vec<Value> = items(&events, "dynamic_tool")
        .filter(|item| item["toolName"] == "Read" && item["status"] == "completed")
        .map(|item| json!({ "title": item["title"], "input": item["input"] }))
        .collect();
    assert_eq!(
        reads,
        [json!({ "title": "Read src/env.ts", "input": { "path": "src/env.ts" } })]
    );
    let searches: Vec<Value> = items(&events, "file_search")
        .filter(|item| item["status"] != "running")
        .map(|item| json!([item["pattern"], item["status"], item.get("results")]))
        .collect();
    let expected = [
        json!([workspace, "completed", [
            { "fileName": join(workspace, &["README.md"]) },
            { "fileName": join(workspace, &["src", "index.ts"]) },
            { "fileName": join(workspace, &["src", "nested", "util.ts"]) },
        ]]),
        json!([empty, "completed", null]),
        json!([missing, "failed", [{ "fileName": missing, "preview": "ENOENT" }]]),
        json!(["TODO", "failed", [{ "fileName": "src", "preview": "search failed" }]]),
        json!(["TODO", "completed", [
            { "fileName": "src/a.ts", "preview": "1 match" },
            { "fileName": "src/b.ts", "preview": "3 matches" },
        ]]),
        json!(["*.ts", "failed", [{ "fileName": ".", "preview": "search failed" }]]),
        json!(["src/a.ts, src/b.ts", "completed", [
            { "fileName": "src/a.ts", "line": 1, "column": 5, "preview": "Unused variable" },
            { "fileName": "src/a.ts", "line": 12, "preview": "Cannot find name" },
            { "fileName": "src/b.ts", "preview": "File-level diagnostic" },
        ]]),
        json!(["src/clean.ts", "completed", null]),
        json!(["src/a.ts", "failed", [{ "fileName": "src/a.ts", "preview": "lint failed" }]]),
    ];
    assert_eq!(searches, expected);
}

/// `runCursorTaskTurn`: one turn whose only tool is a Task that streams `task_updates`, then
/// completes with `conversation_steps` as the saved transcript. Returns the events and the child
/// thread's id.
async fn run_cursor_task_turn(
    task_updates: Vec<Value>,
    conversation_steps: Value,
) -> (Vec<Value>, Value) {
    let task = json!({
        "type": "task",
        "args": {
            "description": "Explore",
            "prompt": "Read package.json.",
            "subagentType": { "kind": "unspecified" },
            "agentId": "cursor-task-agent",
            "mode": "unspecified",
        },
    });
    let mut updates = vec![tool("tool-call-started", "task-call", task.clone())];
    updates.extend(task_updates.into_iter().map(|task_update| {
        json!({
            "type": "tool-call-delta",
            "modelCallId": "model-call",
            "callId": "task-call",
            "taskUpdate": task_update,
        })
    }));
    let completed = json!({ "result": {
        "status": "success",
        "value": {
            "conversationSteps": conversation_steps,
            "isBackground": false,
            "backgroundReason": "unspecified",
        },
    } });
    updates.push(tool(
        "tool-call-completed",
        "task-call",
        spread(&task, completed),
    ));
    let runner = scripted(
        "native-cursor-task",
        updates,
        Ok(result("native-cursor-run", "finished")),
    );
    let mut harness = Harness::open("task", "composer-2.5", runner).await;
    let events = harness.turn("Spawn a subagent.").await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    let subagent = of_type(&events, "subagent.updated").next_back().unwrap();
    let child_thread_id = subagent["subagent"]["childThreadId"].clone();
    assert!(child_thread_id.is_string());
    (events, child_thread_id)
}

// adapter.test.ts:2062
#[tokio::test]
async fn projects_subagent_directory_trees_cursor_serialized_without_empty_lists() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().to_str().unwrap();
    // The SDK serializes subagent steps with protobuf toJson(), which omits empty repeated fields.
    let steps = json!([
        { "toolCall": {
            "toolCallId": "tool:ls",
            "lsToolCall": {
                "args": { "path": workspace },
                "result": { "success": { "directoryTreeRoot": {
                    "absPath": workspace,
                    "childrenWereProcessed": true,
                    "childrenDirs": [{
                        "absPath": join(workspace, &["src"]),
                        "childrenFiles": [{ "name": "index.ts" }],
                        "childrenWereProcessed": true,
                        "numFiles": 1,
                    }],
                } } },
            },
        } },
        { "toolCall": {
            "toolCallId": "tool:lints",
            "readLintsToolCall": { "args": {}, "result": { "success": {} } },
        } },
        { "toolCall": {
            "toolCallId": "tool:lints-clean-file",
            "readLintsToolCall": {
                "args": {},
                "result": { "success": { "fileDiagnostics": [{ "path": "src/clean.ts" }] } },
            },
        } },
        { "toolCall": {
            "toolCallId": "tool:mcp",
            "mcpToolCall": {
                "args": {
                    "providerIdentifier": "docs",
                    "toolName": "lookup",
                    "args": { "query": "ls" },
                },
                "result": { "success": {} },
            },
        } },
    ]);
    let (events, child_thread_id) = run_cursor_task_turn(vec![], steps).await;
    let rows: Vec<Value> = of_type(&events, "turn_item.updated")
        .map(|event| &event["turnItem"])
        .filter(|item| item["threadId"] == child_thread_id)
        .filter_map(|item| match item["type"].as_str().unwrap() {
            "file_search" => Some(json!({
                "status": item["status"],
                "pattern": item["pattern"],
                "results": item.get("results").cloned().unwrap_or_else(|| json!([])),
            })),
            "dynamic_tool" => Some(json!({
                "status": item["status"],
                "toolName": item["toolName"],
                "output": item["output"],
            })),
            _ => None,
        })
        .collect();
    assert_eq!(
        rows,
        [
            json!({
                "status": "completed",
                "pattern": workspace,
                "results": [{ "fileName": join(workspace, &["src", "index.ts"]) }],
            }),
            json!({ "status": "completed", "pattern": "", "results": [] }),
            json!({ "status": "completed", "pattern": "", "results": [] }),
            json!({
                "status": "completed",
                "toolName": "mcp__docs__lookup",
                "output": { "content": [], "isError": false },
            }),
        ]
    );
}

fn read_step(call_id: &str, path: &str) -> Value {
    json!({ "toolCall": {
        "toolCallId": call_id,
        "readToolCall": { "args": { "path": path }, "result": { "success": {} } },
    } })
}

fn answer_step(text: &str) -> Value {
    json!({ "assistantMessage": { "text": text } })
}

fn read_result(path: &str, content: &str) -> Value {
    json!({
        "type": "read",
        "args": { "path": path },
        "result": {
            "status": "success",
            "value": { "content": content, "totalLines": 1, "fileSize": content.len() },
        },
    })
}

// adapter.test.ts:2283
#[tokio::test]
async fn streams_cursor_task_updates_into_the_child_thread_before_the_task_completes() {
    let read = json!({ "type": "read", "args": { "path": "package.json" } });
    let (events, child_thread_id) = run_cursor_task_turn(
        vec![
            json!({ "type": "thinking-delta", "text": "Reading package.json." }),
            json!({ "type": "thinking-completed", "thinkingDurationMs": 1 }),
            text_delta("Looking."),
            json!({ "type": "step-completed", "stepId": 1, "stepDurationMs": 1 }),
            text_delta("Reading it."),
            tool("tool-call-started", "nested-read", read),
            tool(
                "tool-call-completed",
                "nested-read",
                read_result("package.json", "{\"name\":\"fixture\"}"),
            ),
        ],
        json!([
            answer_step("Looking."),
            answer_step("Reading it."),
            read_step("nested-read", "package.json"),
            answer_step("The name is fixture."),
        ]),
    )
    .await;
    let task_completed_at = events
        .iter()
        .position(|event| {
            event["type"] == "subagent.updated" && event["subagent"]["status"] == "completed"
        })
        .unwrap();
    let is_child = |event: &&Value| {
        event["type"] == "turn_item.updated" && event["turnItem"]["threadId"] == child_thread_id
    };
    for kind in ["reasoning", "dynamic_tool", "assistant_message"] {
        assert!(
            events[..task_completed_at]
                .iter()
                .filter(is_child)
                .any(|event| event["turnItem"]["type"] == kind),
            "{kind} reached the child thread before the task completed"
        );
    }
    let completed: Vec<(&str, &str)> = events
        .iter()
        .filter(is_child)
        .map(|event| &event["turnItem"])
        .filter(|item| item["status"] == "completed")
        .filter_map(|item| {
            let kind = item["type"].as_str().unwrap();
            let shown = match kind {
                "reasoning" | "assistant_message" => &item["text"],
                "dynamic_tool" => &item["toolName"],
                _ => return None,
            };
            Some((kind, shown.as_str().unwrap()))
        })
        .collect();
    assert_eq!(
        completed,
        [
            ("reasoning", "Reading package.json."),
            ("assistant_message", "Looking."),
            ("assistant_message", "Reading it."),
            ("dynamic_tool", "Read"),
            ("assistant_message", "The name is fixture."),
        ]
    );
}

// adapter.test.ts:2364
#[tokio::test]
async fn fills_a_cursor_task_child_from_its_saved_steps_where_live_updates_fell_short() {
    let read = |path: &str| json!({ "type": "read", "args": { "path": path } });
    let (events, child_thread_id) = run_cursor_task_turn(
        vec![
            json!({ "type": "step-started", "stepId": 1 }),
            tool("tool-call-started", "open", read("open.json")),
            tool("tool-call-started", "lost", read("lost.json")),
            tool(
                "tool-call-completed",
                "live",
                read_result("live.json", "{}"),
            ),
            json!({ "type": "step-completed", "stepId": 1, "stepDurationMs": 1 }),
        ],
        json!([
            read_step("open", "open.json"),
            read_step("live", "live.json"),
            read_step("saved", "saved.json"),
            answer_step("Saved answer."),
        ]),
    )
    .await;
    let mut final_items = BTreeMap::new();
    for event in of_type(&events, "turn_item.updated") {
        let item = &event["turnItem"];
        if item["threadId"] != child_thread_id {
            continue;
        }
        let shown = match item["type"].as_str().unwrap() {
            "dynamic_tool" => &item["title"],
            "assistant_message" => &item["text"],
            _ => continue,
        };
        final_items.insert(shown.as_str().unwrap(), item["status"].as_str().unwrap());
    }
    assert_eq!(
        final_items,
        BTreeMap::from([
            ("Read open.json", "completed"),
            ("Read lost.json", "interrupted"),
            ("Read live.json", "completed"),
            ("Read saved.json", "completed"),
            ("Saved answer.", "completed"),
        ])
    );
}

#[tokio::test]
async fn keeps_saved_cursor_task_steps_without_call_ids_as_separate_child_items() {
    let saved_read = |path: &str| json!({ "type": "read", "args": { "path": path } });
    let (events, child_thread_id) = run_cursor_task_turn(
        vec![],
        json!([
            { "toolCall": { "readToolCall": {
                "args": { "path": "one.json" },
                "result": { "success": {} },
            } } },
            { "toolCall": { "readToolCall": {
                "args": { "path": "two.json" },
                "result": { "success": {} },
            } } },
            { "type": "toolCall", "message": saved_read("three.json") },
            { "type": "toolCall", "message": saved_read("four.json") },
            read_step("1", "five.json"),
        ]),
    )
    .await;
    let mut item_ids_by_title = BTreeMap::new();
    for event in of_type(&events, "turn_item.updated") {
        let item = &event["turnItem"];
        if item["threadId"] != child_thread_id || item["type"] != "dynamic_tool" {
            continue;
        }
        item_ids_by_title.insert(
            item["title"].as_str().unwrap_or_default().to_owned(),
            item["id"].as_str().unwrap_or_default().to_owned(),
        );
    }
    assert_eq!(
        item_ids_by_title
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "Read five.json",
            "Read four.json",
            "Read one.json",
            "Read three.json",
            "Read two.json",
        ]
    );
    let unique: std::collections::HashSet<&String> = item_ids_by_title.values().collect();
    assert_eq!(unique.len(), 5);
}

// adapter.test.ts:2445
#[tokio::test]
async fn keeps_the_last_256_kib_of_streamed_shell_output_when_the_result_carries_none() {
    let chunks: Vec<String> = (0..3000).map(|index| format!("{index:.<255}\n")).collect();
    let shell = json!({ "type": "shell", "args": { "command": "yes" } });
    let mut updates = vec![tool("tool-call-started", "shell-call", shell.clone())];
    updates.extend(chunks.iter().map(|chunk| {
        json!({
            "type": "shell-output-delta",
            "event": {
                "case": "stdout",
                "value": { "data": chunk },
                "toolCallId": "shell-call",
            },
        })
    }));
    let completed = json!({ "result": {
        "status": "success",
        "value": {
            "exitCode": 0,
            "signal": "",
            "stdout": "",
            "stderr": "",
            "executionTime": 0,
        },
    } });
    updates.push(tool(
        "tool-call-completed",
        "shell-call",
        spread(&shell, completed),
    ));
    let runner = scripted(
        "native-cursor-shell",
        updates,
        Ok(result("native-cursor-run", "finished")),
    );
    let mut harness = Harness::open("shell", "composer-2.5", runner).await;
    let events = harness.turn("hi").await;
    let output = items(&events, "command_execution")
        .rfind(|item| item["status"] == "completed")
        .unwrap()["output"]
        .as_str()
        .unwrap();
    let all = chunks.concat();
    assert!(output == &all[all.len() - 256 * 1024..]);
}

/// `listed`: the background tasks each provider thread update names.
fn listed(event: &Value) -> Value {
    let tasks: Vec<String> = event["providerThread"]["pendingBackgroundTasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| {
            let awaited = if task["awaited"] == true {
                " awaited"
            } else {
                ""
            };
            format!("{}{awaited}", task["taskId"].as_str().unwrap())
        })
        .collect();
    json!({ "tasks": tasks, "sessionScoped": event["sessionScoped"] == true })
}

// adapter.test.ts:2596
#[tokio::test]
async fn lists_background_shells_holds_for_awaited_ones_stops_them_and_wakes_when_one_exits() {
    const AGENT: &str = "native-cursor-background";
    let stopped: Arc<Mutex<Vec<String>>> = Arc::default();
    let reporter: Arc<Mutex<Option<OnBackgroundShellFn>>> = Arc::default();
    let pid = |id: &str| Some(id.parse::<i64>().unwrap() * 10);
    let started = {
        let stopped = Arc::clone(&stopped);
        move |id: &str| {
            let stopped = Arc::clone(&stopped);
            let stopped_id = id.to_owned();
            CursorBackgroundShellEvent::Started {
                id: id.to_owned(),
                pid: pid(id),
                command: format!("sleep {id}"),
                stop: Arc::new(move || stopped.lock().unwrap().push(stopped_id.clone())),
            }
        }
    };
    let ended =
        move |id: &str, stopped: bool, exit_code: Option<i64>, output_path: Option<&str>| {
            CursorBackgroundShellEvent::Ended {
                id: id.to_owned(),
                pid: pid(id),
                command: format!("sleep {id}"),
                stopped,
                exit_code,
                output_path: output_path.map(str::to_owned),
            }
        };
    let runner = {
        let reporter = Arc::clone(&reporter);
        let started = started.clone();
        FakeRunner {
            open: Box::new(move |_| {
                let reporter = Arc::clone(&reporter);
                let started = started.clone();
                Ok(Arc::new(FakeSession::new(AGENT, move |_, callbacks| {
                    let report = callbacks.on_background_shell.clone().unwrap();
                    *reporter.lock().unwrap() = Some(Arc::clone(&report));
                    let started = started.clone();
                    Box::pin(async move {
                        let on_startup_phase = callbacks.on_startup_phase.clone().unwrap();
                        on_startup_phase("plugins".to_owned()).await;
                        on_startup_phase("plugins".to_owned()).await;
                        for id in ["6", "7", "8"] {
                            report(started(id)).await;
                        }
                        // Shell 6 exits after the agent's turn ended, before the run settles.
                        Ok(Arc::new(FakeRun::new(AGENT, "native-cursor-run", move || {
                            let callbacks = callbacks.clone();
                            let report = Arc::clone(&report);
                            Box::pin(async move {
                                deliver(&callbacks, json!({ "type": "turn-ended" })).await;
                                report(ended("6", false, Some(0), None)).await;
                                Ok(result("native-cursor-run", "finished"))
                            })
                        })) as Arc<dyn CursorAgentSdkRun>)
                    })
                })))
            }),
        }
    };
    let mut harness = Harness::open("background", "composer-2.5", runner).await;
    let events = harness.turn("hi").await;
    let report = reporter.lock().unwrap().clone().unwrap();
    // The phase the SDK reported while starting is published once and cleared when the run starts.
    let phases: Vec<&Value> = of_type(&events, "provider_session.updated")
        .map(|event| &event["providerSession"]["startupPhase"])
        .collect();
    assert_eq!(json!(phases), json!(["plugins", null]));
    let last_listed = of_type(&events, "provider_thread.updated").next_back();
    assert_eq!(
        listed(last_listed.unwrap()),
        json!({ "tasks": ["7", "8"], "sessionScoped": false })
    );
    // Idle release keeps the session while a shell runs.
    let runtime = Arc::clone(&harness.runtime);
    assert_eq!(runtime.background_tasks_end_with_process(), Some(true));
    assert!(runtime.has_pending_background_work().unwrap().await);

    // The agent names a shell by the pid Cursor showed it.
    let awaited = runtime
        .await_background_tasks(ProviderAdapterV2AwaitBackgroundTasksInput {
            provider_thread: harness.provider_thread.clone(),
            task_ids: vec!["70".to_owned(), "missing".to_owned()],
            awaited: true,
        })
        .unwrap()
        .await
        .unwrap();
    assert_eq!(awaited.matched, ["70"]);
    assert_eq!(
        listed(&harness.next().await),
        json!({ "tasks": ["7 awaited", "8"], "sessionScoped": true })
    );
    report(ended("8", false, Some(1), Some("/terminals/8.txt"))).await;
    assert_eq!(
        listed(&harness.next().await),
        json!({ "tasks": ["7 awaited"], "sessionScoped": true })
    );

    // Rolling back stops what the discarded runs left running, so it cannot wake the thread.
    runtime
        .rollback_thread(harness.rollback(thread_start()))
        .await
        .unwrap();
    assert_eq!(*stopped.lock().unwrap(), ["7"]);
    // A wake still queued when the rollback landed is dropped.
    let first_wake = within("the first wake", harness.wakes.take()).await;
    let dispatch = first_wake.dispatch_if_current.as_ref().unwrap();
    let woken = dispatch(Box::pin(async { Ok(json!("woken")) })).await;
    assert!(woken.is_none());
    report(ended("7", true, None, None)).await;
    assert_eq!(
        listed(&harness.next().await),
        json!({ "tasks": [], "sessionScoped": true })
    );

    let terminal = events.last().unwrap();
    harness
        .interrupt(&terminal["providerTurnId"], Some(true))
        .await;
    assert_eq!(*stopped.lock().unwrap(), ["7"]);
    // A shell of the stopped run that is reported late is stopped, not kept.
    report(started("9")).await;
    assert_eq!(*stopped.lock().unwrap(), ["7", "9"]);
    assert!(!runtime.has_pending_background_work().unwrap().await);

    let second_wake = within("the second wake", harness.wakes.take()).await;
    let wakes: Vec<Value> = [&first_wake, &second_wake]
        .into_iter()
        .map(|wake| {
            json!({
                "threadId": wake.thread_id,
                "providerThreadId": wake.provider_thread_id,
                "delivery": wake.delivery.map(ContinuationDelivery::as_str),
                "detail": wake.detail,
                "notification": wake.notification,
            })
        })
        .collect();
    let wake = |detail: &str, outcome: &str, summary: &str, command: &str| {
        json!({
            "threadId": harness.thread_id(),
            "providerThreadId": harness.provider_thread["id"],
            "delivery": "message_text",
            "detail": detail,
            "notification": {
                "source": { "kind": "command" },
                "outcome": outcome,
                "summary": summary,
                "detail": command,
            },
        })
    };
    assert_eq!(
        wakes,
        [
            wake(
                "Background command completed (exit 0): sleep 6",
                "completed",
                "Command \"sleep 6\" finished (exit 0)",
                "sleep 6",
            ),
            wake(
                "Background command completed (exit 1): sleep 8\n\nOutput: /terminals/8.txt",
                "failed",
                "Command \"sleep 8\" failed (exit 1)",
                "sleep 8",
            ),
        ]
    );
}

// adapter.test.ts:2865.
#[tokio::test]
async fn names_a_custom_model_cursors_account_catalog_rejects() {
    const CUSTOM: &str = "deepseek/deepseek-v4.1-flash";
    // The SDK checks every create, resume, and send model against the account catalog.
    fn check_model(method: &str, options: &Value) -> Result<(), CursorAgentSdkRunnerError> {
        let model = options.pointer("/model/id").and_then(Value::as_str);
        let Some(model) = model.filter(|model| *model != "composer-2.5") else {
            return Ok(());
        };
        let message = format!(
            "Cannot use this model: {model}. Available models: default, composer-2.5. Use Cursor.models.list() to discover valid selections."
        );
        Err(CursorAgentSdkRunnerError {
            cause_value: Some(json!({
                "message": message,
                (crate::provider_cursor::server_sdk::CURSOR_SDK_ERROR_KIND): "ConfigurationError",
            })),
            ..CursorAgentSdkRunnerError::new(method, message)
        })
    }
    let runner = FakeRunner {
        open: Box::new(|input| {
            check_model(&format!("agent.{}", input.operation), &input.options)?;
            Ok(Arc::new(FakeSession::new(
                "native-cursor-custom-model",
                |input, _| match check_model("run.start", &input.options.unwrap()) {
                    Err(error) => ready(Err(error)),
                    Ok(()) => panic!("unexpected Cursor run"),
                },
            )))
        }),
    };
    let harness = Harness::open("custom-model", "composer-2.5", runner).await;
    let expected = "Cursor cannot run the model \"deepseek/deepseek-v4.1-flash\". Cursor only runs models from your Cursor account. Choose one of those, or use OpenCode for OpenRouter and other API-key models.";
    let failure_message = |cause: &Value| {
        make_provider_failure(&ProviderFailureInput {
            cause: Some(cause),
            ..ProviderFailureInput::default()
        })
        .message
    };

    // The send is rejected while the catalog model's agent is live.
    let mut input = harness.turn_input(1, "Hello.");
    input.model_selection = selection(CUSTOM);
    let send_failure = harness.runtime.start_turn(input).await.unwrap_err();
    assert_eq!(failure_message(&send_failure.to_cause()), expected);

    let create = ensure_input(&harness.thread_id(), CUSTOM, &harness.cwd);
    let create_failure = harness.runtime.ensure_thread(create).await.unwrap_err();
    assert_eq!(create_failure.tag(), "ProviderAdapterEnsureThreadError");
    assert_eq!(failure_message(&create_failure.to_cause()), expected);
    let logged = harness.logged("orchestration-v2.cursor-operation-failed");
    assert_eq!(logged.len(), 1);
    assert_eq!(logged[0]["operation"], "ensureThread");
    assert_eq!(failure_message(&logged[0]["cause"]), expected);
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)
    }
}

// adapter.test.ts:3314. Where links need rights the user lacks, the checkout is opened directly.
#[tokio::test]
async fn starts_mcp_json_servers_that_use_cursors_workspace_variables() {
    const AGENT: &str = "native-cursor-mcp";
    let scratch = tempfile::tempdir().unwrap();
    let workspace = scratch.path().join("workspace");
    let home = scratch.path().join("home");
    // Cursor resolves the project root through symlinks, as git does.
    std::fs::create_dir_all(workspace.join("packages").join("app")).unwrap();
    let link = scratch.path().join("link");
    let checkout = match symlink_dir(&workspace, &link) {
        Ok(()) => link,
        Err(_) => workspace.clone(),
    };
    let cwd = checkout.join("packages").join("app");
    git(&workspace, &["init"]);
    // Git prints forward slashes on Windows, and the loader passes its spelling through.
    let project_root = git(&cwd, &["rev-parse", "--show-toplevel"]);
    let cwd = cwd.to_str().unwrap().to_owned();
    std::fs::create_dir_all(workspace.join(".cursor")).unwrap();
    let project_mcp = workspace.join(".cursor").join("mcp.json");
    std::fs::write(
        &project_mcp,
        r#"{
          // Cursor's editor accepts comments here.
          "mcpServers": {
            "repro": { "command": "node", "args": ["${workspaceFolder}/server.mjs"], "startupTimeoutSec": 120 },
            "plain": { "command": "node", "args": ["server.mjs"] },
            "argument-only": { "command": "node", "args": ["server.mjs", "--workspace", "${workspaceFolder}"] },
            "env-only": { "command": "node", "args": ["server.mjs"], "env": { "PROJECT_ROOT": "${workspaceFolder}" } },
            "cwd-only": { "command": "node", "args": ["server.mjs"], "cwd": "${workspaceFolder}" },
            "unset-env": { "command": "node", "env": { "CONFIG": "${env:T3_MCP_UNSET}" } },
            "wrapped": { "command": "proto", "args": ["run", "node", "--", "${workspaceFolder}/server.mjs"] },
            "label": { "command": "node", "args": ["server.mjs", "--label", "${workspaceFolder}/client"] },
            "env-file": { "command": "node", "args": ["${workspaceFolder}/server.mjs"], "envFile": ".env.mcp" },
            "tool-filter": { "command": "node", "args": ["${workspaceFolder}/server.mjs"], "enabledTools": ["read_file"] },
            "off": { "command": "node", "args": ["${workspaceFolder}/off.mjs"] },
            "typed": { "type": "${env:MCP_TYPE}", "command": "node", "args": ["server.mjs"] },
            "plugin-docs-search": { "command": "node", "args": ["${workspaceFolder}/search.mjs"] },
          },
        }"#,
    )
    .unwrap();
    // Cursor keeps per-project state under a directory named after the project path.
    let project_directory = project_root
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let state_directory = home
        .join(".cursor")
        .join("projects")
        .join(project_directory);
    std::fs::create_dir_all(&state_directory).unwrap();
    let user_mcp = home.join(".cursor").join("mcp.json");
    std::fs::write(
        &user_mcp,
        json!({
            "mcpServers": {
                "repro": { "command": "node", "args": ["${userHome}/shadowed.mjs"] },
                "docs": {
                    "url": "https://docs.example/${workspaceFolderBasename}",
                    "headers": { "Authorization": "Bearer ${env:DOCS_TOKEN}" },
                    "tls": { "caBundle": "${userHome}/ca.pem" },
                },
            },
        })
        .to_string(),
    )
    .unwrap();
    let set_disabled = |contents: &str| {
        std::fs::write(state_directory.join("mcp-disabled.json"), contents).unwrap();
    };
    set_disabled("[\"off\"]");

    let opened_with: Arc<Mutex<Option<Value>>> = Arc::default();
    let sent_with: Arc<Mutex<Vec<Value>>> = Arc::default();
    let runner = {
        let (opened_with, sent_with) = (Arc::clone(&opened_with), Arc::clone(&sent_with));
        FakeRunner {
            open: Box::new(move |input| {
                *opened_with.lock().unwrap() = Some(input.options["mcpServers"].clone());
                let sent_with = Arc::clone(&sent_with);
                Ok(Arc::new(FakeSession::new(AGENT, move |input, _| {
                    let options = input.options.unwrap();
                    sent_with
                        .lock()
                        .unwrap()
                        .push(options["mcpServers"].clone());
                    ready(Err(CursorAgentSdkRunnerError::new("run.start", "sent")))
                })))
            }),
        }
    };
    let user_home = home.to_str().unwrap().to_owned();
    let options = HarnessOptions {
        name: "mcp",
        model: "composer-2.5",
        mcp: true,
        interrupt_timeout: None,
    };
    let load_home = user_home.clone();
    let elsewhere = scratch.path().join("override");
    let harness = Harness::open_with(options, runner, |services, adapter_options| {
        services.cursor_workspace_mcp_servers =
            Arc::new(move |cwd, environment, include_project| {
                let home = load_home.clone();
                Box::pin(async move {
                    cursor_workspace_mcp_servers_for_home(
                        &cwd,
                        &environment,
                        include_project,
                        home,
                        &Vec::new(),
                    )
                    .await
                    .map_err(|error| error.to_string())
                })
            });
        let elsewhere = elsewhere.to_str().unwrap().to_owned();
        adapter_options.environment = HashMap::from([
            ("HOME".to_owned(), elsewhere.clone()),
            ("CURSOR_DATA_DIR".to_owned(), elsewhere),
            ("DOCS_TOKEN".to_owned(), "docs-token".to_owned()),
            ("MCP_TYPE".to_owned(), "stdio".to_owned()),
            ("TEST_CWD".to_owned(), cwd.clone()),
        ]);
    })
    .await;
    let session = mcp_session(&harness.thread_id(), false);
    let t3_servers = cursor_mcp_servers(Some(&session), &[]).unwrap();
    // The agent is created with T3's server only; the resolved servers go with each turn.
    assert_eq!(opened_with.lock().unwrap().as_ref(), Some(&t3_servers));

    let send_turn = async |ordinal: u64, runtime_mode: RuntimeMode| {
        let mut input = harness.turn_input(ordinal, "Hello.");
        input.runtime_policy.runtime_mode = runtime_mode;
        harness.runtime.start_turn(input).await.unwrap_err();
        let sent = sent_with.lock().unwrap();
        assert_eq!(sent.len() as u64, ordinal);
        sent.last().unwrap().clone()
    };
    let with_t3 = |servers: Value| spread(&servers, t3_servers.clone());
    let repro = json!({
        "command": "node",
        "args": [format!("{project_root}/server.mjs")],
        "startupTimeoutSec": 120,
        "cwd": project_root,
    });
    let cwd_only = json!({ "command": "node", "args": ["server.mjs"], "cwd": project_root });
    assert_eq!(
        send_turn(1, RuntimeMode::FullAccess).await,
        with_t3(json!({ "repro": repro, "cwd-only": cwd_only }))
    );
    // A server switched off between turns stays off on the next one.
    set_disabled("[\"off\",\"repro\"]");
    assert_eq!(
        send_turn(2, RuntimeMode::FullAccess).await,
        with_t3(json!({ "cwd-only": cwd_only }))
    );
    // Unreadable disabled state starts none of the overrides, and the turn still goes out.
    set_disabled("[");
    assert_eq!(send_turn(3, RuntimeMode::FullAccess).await, t3_servers);
    // A restricted turn starts no command the checkout names; the user's own file still applies.
    set_disabled("[]");
    for (ordinal, runtime_mode) in [
        (4, RuntimeMode::ApprovalRequired),
        (5, RuntimeMode::AutoAcceptEdits),
        (6, RuntimeMode::Auto),
    ] {
        assert_eq!(
            send_turn(ordinal, runtime_mode).await,
            with_t3(json!({ "repro": {
                "command": "node",
                "args": [format!("{user_home}/shadowed.mjs")],
                "cwd": project_root,
            } }))
        );
    }
    std::fs::write(
        &project_mcp,
        json!({ "mcpServers": { "plain": { "command": "node", "args": ["server.mjs"] } } })
            .to_string(),
    )
    .unwrap();
    std::fs::remove_file(&user_mcp).unwrap();
    let environment = HashMap::from([("MCP_TYPE".to_owned(), "stdio".to_owned())]);
    let servers =
        cursor_workspace_mcp_servers_for_home(&cwd, &environment, true, user_home, &Vec::new())
            .await
            .unwrap();
    assert_eq!(servers, Map::new());
}

// adapter.test.ts:3573
#[tokio::test]
async fn rewrites_skills_on_live_steers_and_returns_a_decline_without_waiting_for_completion() {
    const AGENT: &str = "native-cursor-steer";
    const RUN: &str = "native-cursor-steer-run";
    let steered: Arc<Mutex<Vec<String>>> = Arc::default();
    let cancelled = Arc::new(AtomicUsize::new(0));
    let declines = Arc::new(AtomicBool::new(false));
    let runner = {
        let (steered, cancelled, declines) = (
            Arc::clone(&steered),
            Arc::clone(&cancelled),
            Arc::clone(&declines),
        );
        FakeRunner {
            open: Box::new(move |_| {
                let (steered, cancelled, declines) = (
                    Arc::clone(&steered),
                    Arc::clone(&cancelled),
                    Arc::clone(&declines),
                );
                Ok(Arc::new(FakeSession::new(AGENT, move |_, _| {
                    let finished = watch::Sender::new(false);
                    let finish = finished.clone();
                    let (steered, cancelled, declines) = (
                        Arc::clone(&steered),
                        Arc::clone(&cancelled),
                        Arc::clone(&declines),
                    );
                    run(FakeRun {
                        cancel: Box::new(move || {
                            cancelled.fetch_add(1, Ordering::SeqCst);
                            finish.send_replace(true);
                        }),
                        steer: Some(Box::new(move |text| {
                            steered.lock().unwrap().push(text);
                            if declines.load(Ordering::SeqCst) {
                                json!("revert_to_followup")
                            } else {
                                json!("complete_delivered")
                            }
                        })),
                        ..FakeRun::new(AGENT, RUN, move || {
                            let mut finished = finished.subscribe();
                            Box::pin(async move {
                                finished.wait_for(|finished| *finished).await.unwrap();
                                Ok(result(RUN, "cancelled"))
                            })
                        })
                    })
                })))
            }),
        }
    };
    let harness = Harness::open("steer", "composer-2.5", runner).await;
    let skills = harness.workspace.path().join(".cursor").join("skills");
    for (name, contents) in [
        ("review", "# Review\nReview the code."),
        (
            "grill-me",
            "---\nname: grill-me\ndescription: Grill the plan.\ndisable-model-invocation: true\n---\nAsk one question at a time.",
        ),
    ] {
        std::fs::create_dir_all(skills.join(name)).unwrap();
        std::fs::write(skills.join(name).join("SKILL.md"), contents).unwrap();
    }
    assert_eq!(
        harness.runtime.provider_session()["capabilities"]["turns"]["activeSteeringAcceptsAttachments"],
        false
    );
    let provider_turn_id = id_allocator::provider_turn(RUN);
    harness
        .start(harness.turn_input(1, "Review the code."))
        .await;
    let steer = |id: &str, text: &str| {
        let input: ProviderAdapterV2SteerInput = serde_json::from_value(json!({
            "threadId": harness.thread_id(),
            "runId": "cursor-steer-run-1",
            "providerThread": harness.provider_thread,
            "providerTurnId": provider_turn_id,
            "message": message(id, text),
        }))
        .unwrap();
        within("the steer", harness.runtime.steer_turn(input))
    };
    steer("follow-up", "$review Look at the tests instead.")
        .await
        .unwrap();
    assert_eq!(
        *steered.lock().unwrap(),
        ["/review Look at the tests instead."]
    );
    assert_eq!(cancelled.load(Ordering::SeqCst), 0);
    // Cursor hides `disable-model-invocation` skills from the model, so the SDK prompt must carry
    // them.
    steer("user-only-skill", "$grill-me My plan.")
        .await
        .unwrap();
    assert!(
        steered
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .contains("Ask one question at a time.")
    );

    declines.store(true, Ordering::SeqCst);
    let declined = steer("declined", "Stop and do this.").await.unwrap_err();
    assert_eq!(steered.lock().unwrap().last().unwrap(), "Stop and do this.");
    assert_eq!(cancelled.load(Ordering::SeqCst), 0);
    assert!(matches!(
        declined,
        ProviderAdapterV2Error::SteerDeclined { .. }
    ));
    harness.interrupt(&json!(provider_turn_id), None).await;
    assert_eq!(cancelled.load(Ordering::SeqCst), 1);
}

// adapter.test.ts:3778
#[tokio::test]
async fn reopens_a_fresh_session_when_a_cached_worker_session_is_no_longer_alive() {
    const AGENT: &str = "native-cursor-reopen";
    let first_alive = Arc::new(AtomicBool::new(true));
    let first_closed = Arc::new(AtomicUsize::new(0));
    let opens: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::default();
    let sends: Arc<Mutex<Vec<usize>>> = Arc::default();
    let runner = {
        let (first_alive, first_closed) = (Arc::clone(&first_alive), Arc::clone(&first_closed));
        let (opens, sends) = (Arc::clone(&opens), Arc::clone(&sends));
        FakeRunner {
            open: Box::new(move |input| {
                let mut opens = opens.lock().unwrap();
                opens.push((input.operation, input.agent_id));
                let number = opens.len();
                let sends = Arc::clone(&sends);
                let mut session = FakeSession::new(AGENT, move |_, _| {
                    sends.lock().unwrap().push(number);
                    let run_id = format!("run-{number}");
                    let outcome = spread(&result(&run_id, "finished"), json!({ "result": "ok" }));
                    run(FakeRun::settled(AGENT, &run_id, Ok(outcome)))
                });
                let first_alive = Arc::clone(&first_alive);
                session.is_alive = Some(Box::new(move || {
                    number != 1 || first_alive.load(Ordering::SeqCst)
                }));
                if number == 1 {
                    session.closed = Arc::clone(&first_closed);
                }
                Ok(Arc::new(session))
            }),
        }
    };
    let mut harness = Harness::open("dead-worker", "composer-2.5", runner).await;
    assert_eq!(*opens.lock().unwrap(), [("create".to_owned(), None)]);

    // Simulate the first worker terminating after ensureThread.
    first_alive.store(false, Ordering::SeqCst);
    let events = harness.turn("Continue on a fresh worker.").await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    assert_eq!(first_closed.load(Ordering::SeqCst), 1);
    assert_eq!(
        *opens.lock().unwrap(),
        [
            ("create".to_owned(), None),
            ("resume".to_owned(), Some(AGENT.to_owned())),
        ]
    );
    assert_eq!(*sends.lock().unwrap(), [2]);
}

// Not in adapter.test.ts: what the port has to get right on its own.

#[tokio::test]
async fn an_interrupt_ends_the_turn_when_the_run_never_settles() {
    let runner = FakeRunner {
        open: Box::new(|_| {
            Ok(Arc::new(FakeSession::new("native-cursor-stuck", |_, _| {
                run(FakeRun::new("native-cursor-stuck", "stuck-run", || {
                    Box::pin(std::future::pending())
                }))
            })))
        }),
    };
    let options = HarnessOptions {
        name: "stuck",
        model: "composer-2.5",
        mcp: false,
        interrupt_timeout: Some(Duration::ZERO),
    };
    let mut harness = Harness::open_with(options, runner, |_, _| {}).await;
    harness.start(harness.turn_input(1, "hi")).await;
    let busy = harness
        .runtime
        .start_turn(harness.turn_input(2, "again"))
        .await
        .unwrap_err();
    assert_eq!(
        busy.to_cause()["cause"]["reason"],
        json!("previous_turn_active")
    );
    harness.interrupt_running().await;
    let events = harness.until_terminal().await;
    assert_eq!(events.last().unwrap()["status"], "interrupted");
    assert_eq!(
        harness
            .logged("orchestration-v2.cursor-interrupt-timeout")
            .len(),
        1
    );
}

#[tokio::test]
async fn a_dropped_start_clears_the_startup_phase_and_leaves_no_turn() {
    let reached = Arc::new(tokio::sync::Notify::new());
    let runner = {
        let reached = Arc::clone(&reached);
        FakeRunner {
            open: Box::new(move |_| {
                let reached = Arc::clone(&reached);
                Ok(Arc::new(FakeSession::new(
                    "native-cursor-drop",
                    move |_, callbacks| {
                        let reached = Arc::clone(&reached);
                        Box::pin(async move {
                            callbacks.on_startup_phase.clone().unwrap()("plugins".to_owned()).await;
                            reached.notify_one();
                            std::future::pending().await
                        })
                    },
                )))
            }),
        }
    };
    let mut harness = Harness::open("drop", "composer-2.5", runner).await;
    let mut start = harness.runtime.start_turn(harness.turn_input(1, "hi"));
    within("the send", async {
        tokio::select! {
            _ = &mut start => panic!("the send never answers"),
            () = reached.notified() => {}
        }
    })
    .await;
    drop(start);
    let started = harness.next().await;
    assert_eq!(started["providerSession"]["startupPhase"], "plugins");
    let cleared = harness.next().await;
    assert_eq!(cleared["type"], "provider_session.updated");
    assert_eq!(cleared["providerSession"].get("startupPhase"), None);
    // No turn was registered, so the thread can be rolled back.
    harness
        .runtime
        .rollback_thread(harness.rollback(thread_start()))
        .await
        .unwrap();
}

#[tokio::test]
async fn reads_a_snapshot_and_closes_its_agent_once() {
    let closed = Arc::new(AtomicUsize::new(0));
    let runner = {
        let closed = Arc::clone(&closed);
        FakeRunner {
            open: Box::new(move |_| {
                let mut session = FakeSession::new("native-cursor-snapshot", |_, _| {
                    ready(Err(CursorAgentSdkRunnerError::new("run.start", "unused")))
                });
                session.messages = vec![
                    json!({ "type": "user", "uuid": "message-1", "message": { "text": "hi" } }),
                    json!({ "type": "assistant", "uuid": "message-2", "message": {} }),
                ];
                session.closed = Arc::clone(&closed);
                Ok(Arc::new(session))
            }),
        }
    };
    let harness = Harness::open("snapshot", "composer-2.5", runner).await;
    let snapshot = harness
        .runtime
        .read_thread_snapshot(ProviderAdapterV2ReadThreadSnapshotInput {
            provider_thread: harness.provider_thread.clone(),
        })
        .await
        .unwrap();
    assert_eq!(snapshot.messages.len(), 1);
    assert_eq!(
        snapshot.messages[0]["id"],
        json!(id_allocator::message("message-1"))
    );
    assert_eq!(snapshot.messages[0]["createdBy"], "user");
    assert_eq!(snapshot.messages[0]["text"], "hi");
    let payload = snapshot.provider_payload.unwrap();
    assert_eq!(payload["agentId"], "native-cursor-snapshot");
    assert_eq!(payload["messages"].as_array().unwrap().len(), 2);

    harness.runtime.close().await;
    harness.runtime.close().await;
    assert_eq!(closed.load(Ordering::SeqCst), 1);
    let after = harness
        .runtime
        .start_turn(harness.turn_input(1, "hi"))
        .await
        .unwrap_err();
    assert_eq!(
        after.to_cause()["cause"]["_tag"],
        "ProviderAdapterSessionStoppedError"
    );
}

#[tokio::test]
async fn sends_images_with_the_text_and_names_an_unreadable_one() {
    let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
    let runner = {
        let sent = Arc::clone(&sent);
        FakeRunner {
            open: Box::new(move |_| {
                let sent = Arc::clone(&sent);
                Ok(Arc::new(FakeSession::new(
                    "native-cursor-image",
                    move |input, _| {
                        sent.lock().unwrap().push(input.message);
                        let outcome = result("native-cursor-run", "finished");
                        run(FakeRun::settled(
                            "native-cursor-image",
                            "native-cursor-run",
                            Ok(outcome),
                        ))
                    },
                )))
            }),
        }
    };
    let mut harness = Harness::open("image", "composer-2.5", runner).await;
    let path = join(&harness.cwd, &["shot.png"]);
    let mut input = harness.turn_input(1, "look");
    input.message.attachments = vec![json!({
        "type": "image",
        "id": "shot",
        "name": "shot.png",
        "mimeType": "image/png",
        "sizeBytes": 3,
        "path": path,
    })];
    let unreadable = harness.runtime.start_turn(input.clone()).await.unwrap_err();
    let cause = &unreadable.to_cause()["cause"];
    assert_eq!(cause["detail"], "Failed to read attachment 'shot'.");
    assert_eq!(cause["reason"], "attachment_unreadable");

    std::fs::write(&path, b"png").unwrap();
    harness.start(input).await;
    harness.until_terminal().await;
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0]["images"],
        json!([{ "data": "cG5n", "mimeType": "image/png" }])
    );
    assert!(sent[0]["text"].as_str().unwrap().starts_with("look"));
}
