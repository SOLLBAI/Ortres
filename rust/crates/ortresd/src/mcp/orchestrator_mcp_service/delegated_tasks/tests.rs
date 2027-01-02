//! The cases of `OrchestratorMcpService.test.ts` for the task tools. `Fake` answers in place of
//! the threads, as `Layer.mock` does there.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use tokio::sync::{Notify, Semaphore};

use super::*;
use crate::mcp::mcp_invocation_context::{McpCapability, McpThreadCaller};

const PARENT: &str = "parent";
const CHILD: &str = "child";
const TASK: &str = "node:task";

fn at(minute: u32) -> String {
    format!("2026-10-03T10:{minute:02}:00.000Z")
}

fn rows(value: &Value, key: &str) -> Vec<Value> {
    value[key].as_array().cloned().unwrap_or_default()
}

fn records(value: &Value) -> ThreadRecords {
    ThreadRecords {
        thread: value["thread"].clone(),
        runs: rows(value, "runs"),
        messages: rows(value, "messages"),
        turn_items: rows(value, "turnItems"),
        subagents: rows(value, "subagents"),
        provider_threads: rows(value, "providerThreads"),
        provider_turns: rows(value, "providerTurns"),
        runtime_requests: rows(value, "runtimeRequests"),
        context_transfers: rows(value, "contextTransfers"),
        nodes: rows(value, "nodes"),
        ..ThreadRecords::default()
    }
}

fn thread(id: &str) -> Value {
    json!({
        "id": id,
        "projectId": "project",
        "title": "Child",
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
    })
}

fn run(id: &str, ordinal: i64, status: &str, extra: Value) -> Value {
    let mut run = json!({
        "id": id,
        "userMessageId": format!("message:{id}"),
        "ordinal": ordinal,
        "status": status,
        "providerInstanceId": "codex",
        "rootNodeId": "node:root",
    });
    merge(&mut run, extra);
    run
}

fn merge(into: &mut Value, extra: Value) {
    if let Value::Object(extra) = extra {
        for (key, value) in extra {
            into[key] = value;
        }
    }
}

fn task(extra: Value) -> Value {
    let mut task = json!({
        "id": TASK,
        "threadId": PARENT,
        "origin": "app_owned",
        "childThreadId": CHILD,
        "providerInstanceId": "codex",
        "driver": "codex",
        "model": "gpt-5.6-terra",
        "status": "running",
        "result": null,
        "completionDelivery": { "state": "pending" },
    });
    merge(&mut task, extra);
    task
}

fn parent_of(tasks: Vec<Value>) -> Value {
    json!({ "thread": thread(PARENT), "subagents": tasks })
}

fn child_of(runs: Vec<Value>) -> Value {
    json!({ "thread": thread(CHILD), "runs": runs })
}

type Answer = std::result::Result<Vec<Value>, ThreadManagementFailure>;
type Dispatch = Box<dyn Fn(&Value) -> Answer + Send + Sync>;
type Cancelled = std::result::Result<(), OrchestratorError>;
type Cancel = Box<dyn Fn() -> Cancelled + Send + Sync>;

#[derive(Default)]
struct State {
    threads: Mutex<HashMap<String, Value>>,
    shells: Mutex<HashMap<String, Value>>,
    projects: Mutex<HashMap<String, Project>>,
    resolved_project: Mutex<Option<String>>,
    children: Mutex<HashMap<String, Vec<String>>>,
    dispatched: Mutex<Vec<Value>>,
    dispatch: Mutex<Option<Dispatch>>,
    cancel: Mutex<Option<Cancel>>,
    pending: Mutex<Option<std::result::Result<bool, String>>>,
    subagent_reads: Mutex<Vec<ProjectionRecordFilter>>,
    subscribed: Notify,
    accepted: AtomicBool,
    skip_filter: AtomicBool,
    model_delisted: AtomicBool,
    skip_advertised: AtomicBool,
    resolved: AtomicUsize,
    /// Dispatches of these types wait here for a permit.
    gated: Mutex<HashSet<String>>,
    reached: Notify,
    gate: Option<Semaphore>,
}

#[derive(Clone)]
struct Fake(Arc<State>);

impl Fake {
    fn new(parent: Value, child: Value) -> Self {
        let state = State {
            gate: Some(Semaphore::new(0)),
            ..State::default()
        };
        let fake = Self(Arc::new(state));
        fake.set(PARENT, parent);
        fake.set(CHILD, child);
        fake.shell_of(PARENT, "full-access");
        fake.shell_of(CHILD, "full-access");
        fake
    }

    fn set(&self, id: &str, value: Value) {
        self.0.threads.lock().unwrap().insert(id.to_owned(), value);
    }

    fn shell_of(&self, id: &str, runtime_mode: &str) {
        let shell = json!({
            "id": id,
            "runtimeMode": runtime_mode,
            "interactionMode": "default",
            "deletedAt": null,
        });
        self.0.shells.lock().unwrap().insert(id.to_owned(), shell);
    }

    fn on_dispatch(&self, answer: impl Fn(&Value) -> Answer + Send + Sync + 'static) {
        *self.0.dispatch.lock().unwrap() = Some(Box::new(answer));
    }

    fn on_cancel(&self, answer: impl Fn() -> Cancelled + Send + Sync + 'static) {
        *self.0.cancel.lock().unwrap() = Some(Box::new(answer));
    }

    fn gate(&self, command_type: &str) {
        self.0.gated.lock().unwrap().insert(command_type.to_owned());
    }

    fn open(&self) {
        self.0.gate.as_ref().unwrap().add_permits(100);
    }

    fn dispatched(&self) -> Vec<Value> {
        self.0.dispatched.lock().unwrap().clone()
    }

    fn types(&self) -> Vec<String> {
        let commands = self.dispatched();
        commands
            .iter()
            .map(|command| text_of(command, "type").to_owned())
            .collect()
    }

    fn get(&self, thread_id: &str) -> ThreadRecords {
        records(&self.0.threads.lock().unwrap()[thread_id])
    }
}

impl TaskThreads for Fake {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords>> {
        if fields.contains(&Field::Subagents) {
            self.0.subagent_reads.lock().unwrap().push(filter);
        }
        Box::pin(async move { Ok(self.get(thread_id)) })
    }

    fn child_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords>> {
        self.records(thread_id, fields, filter)
    }

    fn caller_records<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<ThreadRecords>> {
        Box::pin(async move { Ok(self.get(thread_id)) })
    }

    fn background_run<'a>(
        &'a self,
        _scope: &'a McpInvocationScope,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async { Ok(None) })
    }

    fn shell<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move { Ok(self.0.shells.lock().unwrap().get(thread_id).cloned()) })
    }

    fn child_thread_ids<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let children = self.0.children.lock().unwrap();
            Ok(children.get(thread_id).cloned().unwrap_or_default())
        })
    }

    fn result_pending<'a>(
        &'a self,
        _child_thread_id: &'a str,
        _task_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let pending = self.0.pending.lock().unwrap().clone();
            pending
                .unwrap_or(Ok(false))
                .map_err(|error| failure("orchestration_error", error))
        })
    }

    fn event_sequence<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<f64, String>> {
        Box::pin(async { Ok(0.0) })
    }

    fn events(
        &self,
        _input: StreamInput,
    ) -> BoxStream<'static, std::result::Result<Value, String>> {
        self.0.subscribed.notify_one();
        stream::pending().boxed()
    }

    fn has_receipt<'a>(&'a self, _command_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { self.0.accepted.load(Ordering::SeqCst) })
    }

    fn dispatch(
        &self,
        command: Value,
    ) -> BoxFuture<
        'static,
        std::result::Result<OrchestratorV2DispatchResult, ThreadManagementFailure>,
    > {
        let state = Arc::clone(&self.0);
        Box::pin(outlive(async move {
            state.dispatched.lock().unwrap().push(command.clone());
            let gated = state
                .gated
                .lock()
                .unwrap()
                .contains(text_of(&command, "type"));
            if gated {
                state.reached.notify_one();
                state
                    .gate
                    .as_ref()
                    .unwrap()
                    .acquire()
                    .await
                    .unwrap()
                    .forget();
            }
            let answer = state.dispatch.lock().unwrap();
            let events = answer.as_ref().map_or(Ok(Vec::new()), |it| it(&command));
            events.map(|stored_events| OrchestratorV2DispatchResult {
                sequence: 1,
                stored_events,
                replayed: false,
            })
        }))
    }

    fn cancel_delegated_task<'a>(
        &'a self,
        _parent_thread_id: &'a str,
        _task_id: &'a str,
        command: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<(), OrchestratorError>> {
        Box::pin(async move {
            self.0.dispatched.lock().unwrap().push(command.clone());
            let cancel = self.0.cancel.lock().unwrap();
            cancel.as_ref().map_or(Ok(()), |cancel| cancel())
        })
    }

    fn providers(&self) -> BoxFuture<'_, Vec<Value>> {
        Box::pin(async { Vec::new() })
    }

    fn parent_cwd<'a>(&'a self, _parent: &'a ThreadRecords) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }

    fn resolve<'a>(
        &'a self,
        input: ResolveTarget<'a>,
        _cwd: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ResolvedTarget>> {
        self.0.resolved.fetch_add(1, Ordering::SeqCst);
        self.0
            .skip_filter
            .store(input.skip_project_enablement_filter, Ordering::SeqCst);
        *self.0.resolved_project.lock().unwrap() = input.project_id.map(str::to_owned);
        self.0
            .skip_advertised
            .store(input.skip_advertised_model_check, Ordering::SeqCst);
        let delisted = self.0.model_delisted.load(Ordering::SeqCst);
        let skip_advertised = input.skip_advertised_model_check;
        Box::pin(async move {
            if delisted && !skip_advertised {
                return Err(failure(
                    "model_unavailable",
                    "Model gone is not advertised by provider codex.",
                ));
            }
            Ok(ResolvedTarget {
                model_selection: json!({ "instanceId": "codex", "model": "gpt-5.4" }),
                supported_runtime_modes: None,
            })
        })
    }

    fn project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Result<Project>> {
        Box::pin(async move {
            self.0
                .projects
                .lock()
                .unwrap()
                .get(project_id)
                .cloned()
                .ok_or_else(|| {
                    failure(
                        "invalid_request",
                        format!("Project {project_id} was not found."),
                    )
                })
        })
    }

    /// As beside Node, which has it.
    fn remote_delegation(&self) -> Option<Arc<RemoteDelegation>> {
        None
    }
}

#[derive(Default)]
struct Workspaces {
    non_git: bool,
    commit: Option<String>,
    resolved_cwd: Mutex<Option<String>>,
    prepared: Mutex<Vec<String>>,
    ready: Notify,
}

impl DelegationWorkspaces for Workspaces {
    fn is_non_git_project<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { self.non_git })
    }

    fn resolve_commit(&self, cwd: String, _revision: String) -> BoxFuture<'_, Option<String>> {
        *self.resolved_cwd.lock().unwrap() = Some(cwd);
        let commit = self.commit.clone();
        Box::pin(async move { commit })
    }

    fn prepare_run(&self, input: ThreadLaunchPreparationInput) -> BoxFuture<'_, ()> {
        self.prepared.lock().unwrap().push(input.run_id);
        self.ready.notify_one();
        Box::pin(async {})
    }
}

fn scope() -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment".to_owned(),
        capabilities: HashSet::from([McpCapability::Orchestration]),
        issued_at: 1.0,
        request_namespace: "provider-session".to_owned(),
        thread: Some(McpThreadCaller {
            thread_id: PARENT.to_owned(),
            provider_session_id: "provider-session".to_owned(),
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        }),
        client: None,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

#[test]
fn a_task_that_still_runs_in_a_linked_environment_has_no_result_yet() {
    let remote = json!({ "environmentId": "box", "threadId": "there", "label": "Box" });
    let open = task(json!({ "childThreadId": null, "remoteChild": remote }));
    let read = result::remote_result(&open, "running", false);
    assert_eq!(read["status"], "running");
    assert_eq!(read["workState"], "working");
    for key in ["latestTerminalStatus", "latestTerminalSummary", "summary"] {
        assert_eq!(read[key], Value::Null, "{key}");
    }
    let done = task(json!({ "childThreadId": null, "remoteChild": remote, "result": "Done." }));
    let read = result::remote_result(&done, "completed", false);
    assert_eq!(read["workState"], "result_available");
    assert_eq!(read["latestTerminalStatus"], "completed");
}

#[tokio::test]
async fn beside_node_a_task_in_a_linked_environment_is_nodes() {
    let remote = json!({ "environmentId": "box", "threadId": "there", "label": "Box" });
    let open = task(json!({ "childThreadId": null, "remoteChild": remote }));
    let fake = Fake::new(parent_of(vec![open]), child_of(Vec::new()));
    let read = task_status(&fake, &scope(), TASK).await;
    assert!(matches!(read, Err(OrchestratorMcpError::DeferredTool)));
    let input = DelegateTaskInput {
        target: Some(McpTarget {
            environment_id: Some("box".to_owned()),
            ..McpTarget::default()
        }),
        ..DelegateTaskInput::default()
    };
    let workspaces = Arc::new(Workspaces::default());
    let delegated = delegate_task(&fake, workspaces, &scope(), input).await;
    assert!(matches!(delegated, Err(OrchestratorMcpError::DeferredTool)));
    assert!(fake.dispatched().is_empty());
}

async fn status(fake: &Fake) -> Value {
    task_status(fake, &scope(), TASK).await.unwrap()
}

fn refused<T: std::fmt::Debug>(result: Result<T>) -> (&'static str, String) {
    match result {
        Err(OrchestratorMcpError::Failure(failure)) => (failure.code, failure.message),
        other => panic!("not a failure: {other:?}"),
    }
}

fn orchestrator_failure(message: &str) -> OrchestratorError {
    OrchestratorError::Dispatch {
        command_id: "command".to_owned(),
        command_type: "thread.stop".to_owned(),
        cause: Some(message.to_owned().into()),
    }
}

async fn cancel(fake: &Fake) -> Result<Value> {
    let input = TaskCancelInput {
        task_id: TASK.to_owned(),
        reason: None,
        client_request_id: Some("cancel".to_owned()),
    };
    cancel_task(fake, &scope(), input).await
}

#[tokio::test]
async fn retries_terminal_acknowledgement_with_a_fresh_command_id() {
    let done = task(json!({ "title": "Merge", "result": "terminal result", "status": "running" }));
    let transfer = json!({
        "id": "transfer",
        "type": "subagent_result",
        "sourceThreadId": CHILD,
        "targetThreadId": PARENT,
        "sourcePoint": { "runId": "run:child" },
    });
    let runs = vec![
        run(
            "run:child",
            1,
            "completed",
            json!({ "startedAt": at(0), "completedAt": at(10) }),
        ),
        run(
            "run:later",
            2,
            "failed",
            json!({ "startedAt": at(2), "completedAt": at(5) }),
        ),
    ];
    let mut child = child_of(runs);
    child["contextTransfers"] = json!([transfer]);
    let mut working = child_of(rows(&child, "runs"));
    working["subagents"] = json!([task(json!({ "runId": "run:child" }))]);
    let pending = parent_of(vec![task(json!({ "title": "Merge" }))]);
    let fake = Fake::new(pending, working);
    let held = status(&fake).await;
    assert_eq!(held["status"], "running");
    assert_eq!(held["workState"], "waiting_for_children");
    assert_eq!(held["summary"], Value::Null);
    assert_eq!(held["resultContextTransferId"], Value::Null);
    assert!(fake.dispatched().is_empty());

    fake.set(PARENT, parent_of(vec![done]));
    fake.set(CHILD, child);
    fake.on_dispatch(|_| Err(orchestrator_failure("simulated").into()));
    let (code, _) = refused(task_status(&fake, &scope(), TASK).await);
    assert_eq!(code, "orchestration_error");

    fake.on_dispatch(|_| Ok(Vec::new()));
    let result = status(&fake).await;
    assert_eq!(result["status"], "completed");
    assert_eq!(result["summary"], "terminal result");
    assert_eq!(result["latestTerminalRunId"], "run:child");
    assert_eq!(result["latestTerminalStatus"], "completed");
    assert_eq!(result["resultContextTransferId"], "transfer");
    let commands = fake.dispatched();
    assert_eq!(commands.len(), 2);
    assert_ne!(commands[0]["commandId"], commands[1]["commandId"]);

    // `t3_thread_read` showed the same result.
    let caller = scope();
    acknowledge_thread_read(&fake, &caller, TASK).await.unwrap();
    let read = fake.dispatched().pop().unwrap();
    assert_eq!(read["type"], commands[1]["type"]);
    assert_eq!(read["taskId"], TASK);
    assert_ne!(read["commandId"], commands[1]["commandId"]);

    let (code, message) = refused(task_status(&fake, &scope(), "node:missing").await);
    assert_eq!(code, "task_not_found");
    assert!(
        message.contains("No delegated task with id node:missing"),
        "{message}"
    );
    assert!(message.contains("node:task (Merge)"), "{message}");
}

#[tokio::test]
async fn reports_a_restart_cut_child_as_working_until_its_continuation_settles() {
    let cut = run(
        "run:cut",
        1,
        "cancelled",
        json!({ "delegatedTaskId": TASK, "startedAt": at(0), "completedAt": at(5) }),
    );
    let later = run("run:later", 2, "running", json!({}));
    let continuation = run(
        "run:continuation",
        3,
        "running",
        json!({ "delegatedTaskId": TASK, "startedAt": at(6), "restartContinuationOfRunId": "run:cut" }),
    );
    let fake = Fake::new(
        parent_of(vec![task(json!({}))]),
        child_of(vec![cut.clone(), later.clone()]),
    );
    *fake.0.pending.lock().unwrap() = Some(Err("read failed".to_owned()));
    let (code, _) = refused(task_status(&fake, &scope(), TASK).await);
    assert_eq!(code, "orchestration_error");
    assert!(fake.dispatched().is_empty());

    *fake.0.pending.lock().unwrap() = Some(Ok(true));
    let held = status(&fake).await;
    assert_eq!(held["status"], "running");
    assert_eq!(held["workState"], "working");
    assert_eq!(held["summary"], Value::Null);
    assert_eq!(held["latestTerminalRunId"], Value::Null);
    assert_eq!(held["latestTerminalStatus"], Value::Null);
    assert!(fake.dispatched().is_empty());

    let with = |more: Vec<Value>| {
        let mut runs = vec![cut.clone(), later.clone()];
        runs.extend(more);
        child_of(runs)
    };
    fake.set(CHILD, with(vec![continuation.clone()]));
    let continuing = status(&fake).await;
    assert_eq!(continuing["status"], "running");
    assert_eq!(continuing["latestTerminalRunId"], Value::Null);
    assert_eq!(continuing["latestTerminalStatus"], Value::Null);

    // A second restart cut the continuation, and its own continuation declined.
    let mut cut_again = continuation.clone();
    merge(
        &mut cut_again,
        json!({ "status": "cancelled", "completedAt": at(10) }),
    );
    fake.set(CHILD, with(vec![cut_again]));
    *fake.0.pending.lock().unwrap() = Some(Ok(false));
    let settled = status(&fake).await;
    assert_eq!(settled["status"], "cancelled");
    assert_eq!(settled["latestTerminalRunId"], "run:continuation");
    assert_eq!(settled["latestTerminalStatus"], "cancelled");
    assert_eq!(fake.dispatched().len(), 1);

    // A continuation cancelled before it started leaves the cut run as the result.
    let mut unstarted = continuation.clone();
    merge(
        &mut unstarted,
        json!({ "status": "cancelled", "startedAt": null }),
    );
    fake.set(CHILD, with(vec![unstarted.clone()]));
    let result = status(&fake).await;
    assert_eq!(result["latestTerminalRunId"], "run:cut");
    assert_eq!(result["latestTerminalStatus"], "cancelled");

    // That unstarted continuation was itself continued, so the whole chain is still live.
    let mut chained = continuation.clone();
    merge(
        &mut chained,
        json!({ "id": "run:continuation-2", "ordinal": 4, "restartContinuationOfRunId": "run:continuation" }),
    );
    fake.set(CHILD, with(vec![unstarted, chained]));
    let result = status(&fake).await;
    assert_eq!(result["latestTerminalRunId"], Value::Null);
    assert_eq!(result["latestTerminalStatus"], Value::Null);
}

#[tokio::test]
async fn reports_a_child_run_the_provider_has_not_started_yet_as_starting() {
    let starting = |status: &str| {
        let mut child = child_of(vec![run(
            "run:child",
            1,
            status,
            json!({ "delegatedTaskId": TASK }),
        )]);
        child["providerThreads"] =
            json!([{ "status": "not_loaded", "pendingBackgroundTasks": [] }]);
        child
    };
    let fake = Fake::new(
        parent_of(vec![task(json!({ "completionDelivery": null }))]),
        starting("starting"),
    );
    let waiting = status(&fake).await;
    assert_eq!(waiting["status"], "starting");
    assert_eq!(waiting["workState"], "working");
    assert_eq!(waiting["childRunId"], "run:child");
    fake.set(CHILD, starting("running"));
    let started = status(&fake).await;
    assert_eq!(started["status"], "running");
    assert_eq!(started["workState"], "working");
}

#[tokio::test]
async fn takes_a_silent_runs_report_only_from_the_same_tasks_earlier_runs() {
    const SILENT: &str = "Child task completed without an assistant result.";
    let owned_run = |ordinal: i64, task: &str| {
        run(
            &format!("run:{ordinal}"),
            ordinal,
            "completed",
            json!({
                "delegatedTaskId": task,
                "startedAt": format!("2026-10-03T10:0{ordinal}:00.000Z"),
                "completedAt": format!("2026-10-03T10:0{ordinal}:30.000Z"),
            }),
        )
    };
    let child = |ordinal: i64, text: &str| {
        let mut child = child_of(vec![
            owned_run(1, "node:a"),
            owned_run(2, "node:a"),
            owned_run(3, "node:b"),
        ]);
        child["messages"] = json!([{
            "id": format!("message:{ordinal}"),
            "runId": format!("run:{ordinal}"),
            "role": "assistant",
            "text": text,
            "createdAt": at(9),
            "updatedAt": at(9),
        }]);
        child
    };
    let tasks = ["node:a", "node:b"]
        .map(|id| task(json!({ "id": id, "completionDelivery": null })))
        .to_vec();
    let fake = Fake::new(parent_of(tasks), child(1, "REPORT-A"));
    let of = async |id: &str| task_status(&fake, &scope(), id).await.unwrap();
    let reported = of("node:a").await;
    assert_eq!(reported["status"], "completed");
    assert_eq!(reported["summary"], "REPORT-A");
    assert_eq!(reported["latestTerminalRunId"], "run:3");
    assert_eq!(reported["latestTerminalSummary"], SILENT);
    assert_eq!(of("node:b").await["summary"], SILENT);

    // A later task's report is not the result of a task that said nothing.
    fake.set(CHILD, child(3, "REPORT-B"));
    let quiet = of("node:a").await;
    assert_eq!(quiet["summary"], SILENT);
    assert_eq!(quiet["latestTerminalSummary"], "REPORT-B");
    assert_eq!(of("node:b").await["summary"], "REPORT-B");
}

#[tokio::test]
async fn tells_the_parent_to_end_its_turn_only_while_its_task_still_runs() {
    let running = child_of(vec![run(
        "run:child",
        1,
        "running",
        json!({ "delegatedTaskId": TASK }),
    )]);
    let fake = Fake::new(parent_of(vec![task(json!({}))]), running.clone());
    let answer = status(&fake).await;
    assert_eq!(answer["status"], "running");
    assert_eq!(answer["next"], result::RUNNING_TASK_NEXT);
    let keys: Vec<&String> = answer.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "taskId",
            "childThreadId",
            "link",
            "childRunId",
            "childNodeId",
            "status",
            "workState",
            "hasPendingChildRuns",
            "latestTerminalRunId",
            "latestTerminalStatus",
            "latestTerminalSummary",
            "latestTerminalResultContextTransferId",
            "providerInstanceId",
            "model",
            "executedModel",
            "options",
            "summary",
            "resultContextTransferId",
            "hasPendingQuestion",
            "pendingApproval",
            "waitTimedOut",
            "next",
        ]
    );

    // A child waiting on a question needs an answer, not a wake.
    let mut asking = running;
    asking["runtimeRequests"] = json!([{
        "kind": "user_input",
        "status": "pending",
        "responseCapability": { "type": "live" },
    }]);
    fake.set(CHILD, asking);
    let question = status(&fake).await;
    assert_eq!(question["hasPendingQuestion"], true);
    assert_eq!(question.get("next"), None);

    fake.set(
        PARENT,
        parent_of(vec![task(
            json!({ "status": "completed", "result": "done" }),
        )]),
    );
    fake.set(
        CHILD,
        child_of(vec![run(
            "run:child",
            1,
            "completed",
            json!({ "delegatedTaskId": TASK }),
        )]),
    );
    let completed = status(&fake).await;
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed.get("next"), None);
}

#[tokio::test]
async fn does_not_dispose_delivery_when_a_nonterminal_task_has_no_active_child_run() {
    let fake = Fake::new(parent_of(vec![task(json!({}))]), child_of(Vec::new()));
    let (code, _) = refused(cancel(&fake).await);
    assert_eq!(code, "task_not_cancellable");
    assert!(fake.dispatched().is_empty());
}

async fn cancels_an_orphaned_follow_up(runs: Vec<Value>, stopped: &[&str]) {
    let orphan = |status: &str| {
        parent_of(vec![task(
            json!({ "runId": "run:parent", "status": status }),
        )])
    };
    let fake = Fake::new(orphan("running"), child_of(runs));
    let state = Arc::clone(&fake.0);
    let cancelled = orphan("cancelled");
    fake.on_dispatch(move |command| {
        if command["type"] == "subagent.stop" {
            let mut threads = state.threads.lock().unwrap();
            threads.insert(PARENT.to_owned(), cancelled.clone());
        }
        Ok(Vec::new())
    });
    let result = cancel(&fake).await.unwrap();
    assert_eq!(result, json!({ "taskId": TASK, "status": "cancelled" }));
    let commands = fake.dispatched();
    let stops: Vec<&str> = commands
        .iter()
        .filter(|command| command["type"] == "thread.stop")
        .map(|command| text_of(command, "threadId"))
        .collect();
    assert_eq!(stops, stopped);
    let stop = commands
        .iter()
        .find(|command| command["type"] == "subagent.stop")
        .unwrap();
    assert_eq!(
        (&stop["threadId"], &stop["runId"], &stop["subagentId"]),
        (&json!(PARENT), &json!("run:parent"), &json!(TASK))
    );
}

#[tokio::test]
async fn cancels_an_orphaned_follow_up_through_its_parent_when_the_child_has_no_runs() {
    cancels_an_orphaned_follow_up(Vec::new(), &[]).await;
}

#[tokio::test]
async fn cancels_an_orphaned_follow_up_through_its_parent_when_the_child_has_a_finished_run() {
    let finished = run("run:child", 1, "completed", json!({}));
    cancels_an_orphaned_follow_up(vec![finished], &[CHILD]).await;
}

fn running_task() -> Fake {
    Fake::new(
        parent_of(vec![task(json!({}))]),
        child_of(vec![run("run:child", 1, "running", json!({}))]),
    )
}

#[tokio::test]
async fn does_not_dispose_delivery_when_the_child_stop_fails() {
    let fake = running_task();
    fake.on_cancel(|| Err(orchestrator_failure("simulated stop failure")));
    let (code, message) = refused(cancel(&fake).await);
    assert_eq!(code, "task_not_cancellable");
    assert_eq!(
        message,
        "Unable to stop delegated task node:task: simulated stop failure"
    );
    assert_eq!(fake.types(), ["thread.stop"]);
}

#[tokio::test]
async fn returns_cancel_requested_when_post_stop_disposal_fails() {
    let fake = running_task();
    fake.on_dispatch(|_| Err(orchestrator_failure("simulated disposal failure").into()));
    let result = cancel(&fake).await.unwrap();
    assert_eq!(result["status"], "cancel_requested");
    assert_eq!(
        fake.types(),
        ["thread.stop", "delegated_task.completion-delivery.dispose"]
    );
    assert_eq!(fake.dispatched()[0]["reason"], "Stopped by an agent");
}

#[tokio::test]
async fn reports_the_dispatch_cause_when_disposing_a_finished_tasks_delivery_fails() {
    let done = task(json!({ "status": "completed", "result": "Done." }));
    let fake = Fake::new(parent_of(vec![done]), child_of(Vec::new()));
    fake.on_dispatch(|command| {
        if command["type"] == "delegated_task.completion-delivery.dispose" {
            return Err(orchestrator_failure("refused by the orchestrator").into());
        }
        Ok(Vec::new())
    });
    let (code, message) = refused(cancel(&fake).await);
    assert_eq!(code, "orchestration_error");
    assert_eq!(
        message,
        "Unable to dispose delegated task node:task completion delivery: refused by the orchestrator"
    );
}

#[tokio::test]
async fn refuses_to_cancel_a_task_whose_child_now_runs_above_the_parents_modes() {
    let fake = running_task();
    let mut parent = parent_of(vec![task(json!({}))]);
    merge(
        &mut parent["thread"],
        json!({ "runtimeMode": "approval-required", "interactionMode": "plan" }),
    );
    fake.set(PARENT, parent);
    let (code, _) = refused(cancel(&fake).await);
    assert_eq!(code, "runtime_mode_escalation_denied");
    assert!(fake.dispatched().is_empty());
}

fn over_a_grandchild() -> Fake {
    let fake = running_task();
    let mut parent = parent_of(vec![task(json!({}))]);
    merge(
        &mut parent["thread"],
        json!({ "runtimeMode": "approval-required" }),
    );
    fake.set(PARENT, parent);
    fake.shell_of(CHILD, "approval-required");
    fake.shell_of("grandchild", "full-access");
    let children = vec!["grandchild".to_owned()];
    fake.0
        .children
        .lock()
        .unwrap()
        .insert(CHILD.to_owned(), children);
    fake
}

/// No read decodes every task a thread has dispatched.
fn assert_bounded_reads(fake: &Fake) {
    for filter in fake.0.subagent_reads.lock().unwrap().iter() {
        assert!(filter.subagent_ids.is_some() || filter.omit_settled_subagents.is_some());
    }
}

#[tokio::test]
async fn refuses_to_cancel_a_task_when_a_task_under_it_now_runs_above_the_parents_modes() {
    let fake = over_a_grandchild();
    let (code, _) = refused(cancel(&fake).await);
    assert_eq!(code, "runtime_mode_escalation_denied");
    assert!(fake.dispatched().is_empty());
    assert_bounded_reads(&fake);
}

#[tokio::test]
async fn reports_a_task_under_the_child_that_its_user_raises_while_it_is_being_stopped() {
    let fake = over_a_grandchild();
    fake.shell_of("grandchild", "approval-required");
    fake.on_cancel(|| {
        let limit = ortres_orchestration::orchestrator::dispatch_mode_limit().unwrap();
        *limit.refused.unwrap().lock().unwrap() = Some(limit::DispatchModeRefusal {
            thread_id: "grandchild".to_owned(),
            runtime_mode: limit::RuntimeMode::FullAccess,
            interaction_mode: limit::ProviderInteractionMode::Default,
            mode: limit::ExceededMode::Runtime,
        });
        Err(orchestrator_failure("above the limit"))
    });
    let (code, message) = refused(cancel(&fake).await);
    assert_eq!(code, "runtime_mode_escalation_denied");
    assert_eq!(
        message,
        "Thread grandchild now runs in full-access/default mode, above this thread's; its user changed it while the task was being cancelled."
    );
}

#[tokio::test]
async fn checks_the_tasks_under_a_deleted_child_before_cancelling_it() {
    let fake = over_a_grandchild();
    fake.0.shells.lock().unwrap().remove(CHILD);
    let (code, _) = refused(cancel(&fake).await);
    assert_eq!(code, "runtime_mode_escalation_denied");
    assert!(fake.dispatched().is_empty());
}

/// A parent whose run can delegate, and a `delegated_task.request` that makes the task.
fn delegating(run_extra: Value) -> Fake {
    let mut parent = parent_of(vec![task(json!({}))]);
    parent["runs"] = json!([run("run:parent", 1, "running", json!({}))]);
    let fake = Fake::new(
        parent,
        child_of(vec![run("run:child", 1, "running", json!({}))]),
    );
    fake.on_dispatch(move |command| {
        if command["type"] != "delegated_task.request" {
            return Ok(Vec::new());
        }
        let mut payload = json!({ "id": "run:child" });
        merge(&mut payload, run_extra.clone());
        Ok(vec![
            json!({ "event": { "type": "subagent.updated", "payload": task(json!({})) } }),
            json!({ "event": { "type": "run.created", "threadId": CHILD, "payload": payload } }),
        ])
    });
    fake
}

fn delegation(wait: bool) -> DelegateTaskInput {
    DelegateTaskInput {
        task: "Summarize the diff.".to_owned(),
        wait,
        timeout_ms: Some(1.0),
        client_request_id: Some("delegate".to_owned()),
        ..DelegateTaskInput::default()
    }
}

#[tokio::test]
async fn reports_the_dispatch_cause_instead_of_the_generic_wrapper_when_delegating_fails() {
    let fake = delegating(json!({}));
    fake.on_dispatch(|_| Err(orchestrator_failure("refused by the orchestrator").into()));
    let workspaces = Arc::new(Workspaces::default());
    let (code, message) =
        refused(delegate_task(&fake, workspaces, &scope(), delegation(false)).await);
    assert_eq!(code, "orchestration_error");
    assert_eq!(
        message,
        "Unable to create delegated task: refused by the orchestrator"
    );
}

#[tokio::test]
async fn gives_a_worktree_child_in_a_project_whose_folder_holds_several_repositories() {
    let fake = delegating(json!({}));
    let workspaces = Arc::new(Workspaces {
        non_git: true,
        ..Workspaces::default()
    });
    let input = DelegateTaskInput {
        worktree: true,
        ..delegation(false)
    };
    let answer = delegate_task(&fake, workspaces, &scope(), input).await;
    assert_eq!(answer.unwrap()["taskId"], TASK);
    let command = &fake.dispatched()[0];
    assert_eq!(
        command["workspaceStrategy"],
        json!({ "type": "worktree", "baseRef": "HEAD" })
    );
    assert_eq!(command["completionWake"], "always");
    assert_eq!(
        command["commandId"],
        "command:mcp:provider-session:delegate-task:delegate"
    );
}

#[tokio::test]
async fn an_accepted_delegation_replays_without_current_settings_or_a_new_checkout() {
    let fake = delegating(json!({}));
    fake.0.accepted.store(true, Ordering::SeqCst);
    let input = DelegateTaskInput {
        worktree: true,
        ..delegation(false)
    };
    let workspaces = Arc::new(Workspaces::default());
    delegate_task(&fake, workspaces, &scope(), input)
        .await
        .unwrap();
    assert!(fake.0.skip_filter.load(Ordering::SeqCst));
    assert!(fake.0.skip_advertised.load(Ordering::SeqCst));
    assert_eq!(fake.dispatched()[0].get("workspaceStrategy"), None);
}

#[tokio::test]
async fn an_accepted_delegation_replays_after_its_model_leaves_the_catalog() {
    let fake = delegating(json!({}));
    fake.0.accepted.store(true, Ordering::SeqCst);
    fake.0.model_delisted.store(true, Ordering::SeqCst);
    let target = Some(McpTarget {
        provider_instance_id: Some("codex".to_owned()),
        model: Some("gone".to_owned()),
        ..McpTarget::default()
    });
    let workspaces = Arc::new(Workspaces::default());
    let retried = delegate_task(
        &fake,
        Arc::clone(&workspaces),
        &scope(),
        DelegateTaskInput {
            target: target.clone(),
            ..delegation(false)
        },
    )
    .await
    .unwrap();
    assert_eq!(retried["taskId"], TASK);
    assert!(fake.0.skip_advertised.load(Ordering::SeqCst));

    fake.0.accepted.store(false, Ordering::SeqCst);
    let (code, message) = refused(
        delegate_task(
            &fake,
            workspaces,
            &scope(),
            DelegateTaskInput {
                target,
                client_request_id: Some("delegate-fresh".to_owned()),
                ..delegation(false)
            },
        )
        .await,
    );
    assert_eq!(code, "model_unavailable");
    assert_eq!(message, "Model gone is not advertised by provider codex.");
}

#[tokio::test]
async fn refuses_a_child_broader_than_its_parent_before_any_write() {
    let fake = delegating(json!({}));
    let mut parent = parent_of(Vec::new());
    parent["runs"] = json!([run("run:parent", 1, "running", json!({}))]);
    merge(
        &mut parent["thread"],
        json!({ "runtimeMode": "approval-required" }),
    );
    fake.set(PARENT, parent);
    let input = DelegateTaskInput {
        runtime_mode: Some(RuntimeMode::FullAccess),
        ..delegation(false)
    };
    let workspaces = Arc::new(Workspaces::default());
    let (code, _) = refused(delegate_task(&fake, workspaces, &scope(), input).await);
    assert_eq!(code, "runtime_mode_escalation_denied");
    assert!(fake.dispatched().is_empty());
}

async fn prepares_a_child_whose_caller_goes_away(wait: bool) {
    let fake = delegating(json!({ "workspacePreparation": { "type": "root" } }));
    fake.gate("delegated_task.request");
    let workspaces = Arc::new(Workspaces::default());
    let caller = tokio::spawn({
        let (fake, workspaces) = (fake.clone(), Arc::clone(&workspaces));
        async move { delegate_task(&fake, workspaces, &scope(), delegation(wait)).await }
    });
    fake.0.reached.notified().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    fake.open();
    workspaces.ready.notified().await;
    assert_eq!(*workspaces.prepared.lock().unwrap(), ["run:child"]);
    // The wake, if any, is sent by a task of its own.
    let wakes = if wait { 1 } else { 0 };
    let sent = || {
        let types = fake.types();
        types
            .iter()
            .filter(|sent| *sent == "delegated_task.wake-policy")
            .count()
    };
    let settled = tokio::time::timeout(Duration::from_secs(5), async {
        while sent() < wakes {
            tokio::task::yield_now().await;
        }
    });
    settled.await.unwrap();
    assert_eq!(sent(), wakes);
}

#[tokio::test]
async fn prepares_a_delegated_child_whose_async_caller_goes_away_after_its_run_commits() {
    prepares_a_child_whose_caller_goes_away(false).await;
}

#[tokio::test]
async fn prepares_a_delegated_child_whose_wait_caller_goes_away_after_its_run_commits() {
    prepares_a_child_whose_caller_goes_away(true).await;
}

#[tokio::test]
async fn a_wait_that_times_out_upgrades_the_wake_and_answers_the_running_task() {
    let fake = delegating(json!({}));
    let workspaces = Arc::new(Workspaces::default());
    let answer = delegate_task(&fake, workspaces, &scope(), delegation(true)).await;
    let answer = answer.unwrap();
    assert_eq!(answer["waitTimedOut"], true);
    assert_eq!(answer["status"], "running");
    assert_eq!(
        fake.types(),
        ["delegated_task.request", "delegated_task.wake-policy"]
    );
    assert_eq!(fake.dispatched()[0]["completionWake"], "settled_only");
}

#[tokio::test]
async fn leaves_a_result_undelivered_when_the_caller_goes_away_after_its_wait_times_out() {
    let fake = delegating(json!({}));
    fake.gate("delegated_task.wake-policy");
    let workspaces = Arc::new(Workspaces::default());
    let caller = tokio::spawn({
        let fake = fake.clone();
        async move { delegate_task(&fake, workspaces, &scope(), delegation(true)).await }
    });
    fake.0.reached.notified().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    fake.set(
        PARENT,
        parent_of(vec![task(
            json!({ "status": "completed", "result": "Reviewed." }),
        )]),
    );
    fake.open();
    assert!(
        !fake
            .types()
            .contains(&"delegated_task.completion-delivery.acknowledge".to_owned())
    );
}

fn other_project(archived: bool) -> Project {
    Project {
        id: "other".to_owned(),
        title: "Other".to_owned(),
        workspace_root: "/work/other".to_owned(),
        repository_identity: None,
        favicon_path: None,
        project_icon: None,
        default_model_selection: Some(json!({
            "instanceId": "codex",
            "model": "gpt-5.4",
        })),
        default_thread_env_mode: None,
        auto_pull: false,
        scripts: Vec::new(),
        tracked_folders: Vec::new(),
        pinned_at: None,
        archived_at: archived.then(|| "2026-10-01T00:00:00.000Z".to_owned()),
        created_at: "2026-10-01T00:00:00.000Z".to_owned(),
        updated_at: "2026-10-01T00:00:00.000Z".to_owned(),
        deleted_at: None,
    }
}

fn target_project(project_id: &str) -> Option<McpTarget> {
    Some(McpTarget {
        project_id: Some(project_id.to_owned()),
        ..McpTarget::default()
    })
}

#[tokio::test]
async fn gives_a_task_in_another_project_that_project_as_its_home() {
    let fake = delegating(json!({}));
    fake.0
        .projects
        .lock()
        .unwrap()
        .insert("other".to_owned(), other_project(false));
    let workspaces = Arc::new(Workspaces::default());
    let input = DelegateTaskInput {
        target: target_project("other"),
        ..delegation(false)
    };
    let answer = delegate_task(&fake, workspaces, &scope(), input)
        .await
        .unwrap();
    assert_eq!(answer["taskId"], TASK);
    let command = &fake.dispatched()[0];
    assert_eq!(command["projectId"], "other");
    assert_eq!(command.get("workspaceStrategy"), None);
    assert_eq!(
        *fake.0.resolved_project.lock().unwrap(),
        Some("other".to_owned())
    );
}

#[tokio::test]
async fn gives_a_worktree_task_in_another_project_a_checkout_of_that_project() {
    let fake = delegating(json!({}));
    fake.0
        .projects
        .lock()
        .unwrap()
        .insert("other".to_owned(), other_project(false));
    let workspaces = Arc::new(Workspaces {
        commit: Some("other-sha".to_owned()),
        ..Workspaces::default()
    });
    let input = DelegateTaskInput {
        target: target_project("other"),
        worktree: true,
        ..delegation(false)
    };
    delegate_task(&fake, workspaces.clone(), &scope(), input)
        .await
        .unwrap();
    let command = &fake.dispatched()[0];
    assert_eq!(command["projectId"], "other");
    assert_eq!(
        command["workspaceStrategy"],
        json!({ "type": "worktree", "baseRef": "other-sha", "startFromOrigin": false })
    );
    assert_eq!(
        *workspaces.resolved_cwd.lock().unwrap(),
        Some("/work/other".to_owned())
    );
}

#[tokio::test]
async fn refuses_a_missing_or_archived_target_project() {
    let workspaces = Arc::new(Workspaces::default());
    let missing = delegating(json!({}));
    let input = DelegateTaskInput {
        target: target_project("missing"),
        ..delegation(false)
    };
    let (code, message) =
        refused(delegate_task(&missing, Arc::clone(&workspaces), &scope(), input).await);
    assert_eq!(code, "invalid_request");
    assert_eq!(message, "Project missing was not found.");
    assert!(missing.dispatched().is_empty());

    let archived = delegating(json!({}));
    archived
        .0
        .projects
        .lock()
        .unwrap()
        .insert("other".to_owned(), other_project(true));
    let input = DelegateTaskInput {
        target: target_project("other"),
        ..delegation(false)
    };
    let (code, message) = refused(delegate_task(&archived, workspaces, &scope(), input).await);
    assert_eq!(code, "invalid_request");
    assert_eq!(message, "Project other is not available.");
    assert!(archived.dispatched().is_empty());
}

#[tokio::test]
async fn refuses_a_caller_without_an_active_run_for_another_project() {
    let parent = parent_of(Vec::new());
    let fake = Fake::new(parent, child_of(vec![]));
    fake.0
        .projects
        .lock()
        .unwrap()
        .insert("other".to_owned(), other_project(false));
    let workspaces = Arc::new(Workspaces::default());
    let input = DelegateTaskInput {
        target: target_project("other"),
        ..delegation(false)
    };
    let (code, _) = refused(delegate_task(&fake, workspaces, &scope(), input).await);
    assert_eq!(code, "parent_not_active");
    assert!(fake.dispatched().is_empty());
}
