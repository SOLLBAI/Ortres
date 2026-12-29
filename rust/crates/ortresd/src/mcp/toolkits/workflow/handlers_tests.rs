use std::sync::Mutex;

use futures::stream::BoxStream;
use pretty_assertions::assert_eq;

use super::*;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::mcp::mcp_invocation_context::McpClientCaller;
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::tasks::handlers::tests::{failure_code, scope, success};
use crate::workflows::workflows::{
    Delivery, OFF, Reply, RunPredicate, SignalOutcome, StartResult, UnfinishedRun, Workflows,
};

/// The caller of the shared `scope`.
const OWN: &str = "thread:tasks";

/// One run and one stored value; keeps the writes it is asked for.
#[derive(Default)]
struct Runs {
    writes: Mutex<Vec<Value>>,
}

impl Runs {
    fn wrote<'a, T: Send + 'a>(&self, write: Value, answer: T) -> Reply<'a, T> {
        self.writes.lock().unwrap().push(write);
        ready(Ok(answer))
    }

    fn writes(&self) -> Vec<Value> {
        self.writes.lock().unwrap().clone()
    }
}

fn ready<'a, T: Send + 'a>(answer: Result<T, WorkflowError>) -> Reply<'a, T> {
    futures::future::ready(answer).boxed()
}

/// As the engine answers it: the tags last.
fn run(run_id: &str) -> Value {
    json!({
        "runId": run_id, "workflow": "greet", "version": 1, "title": "Greet", "status": "waiting",
        "detail": null, "result": null, "pauses": 0, "retired": false, "resumesAt": null,
        "parentRunId": null, "parentStep": null, "startedAt": "s", "updatedAt": "u",
        "endedAt": null, "tags": ["a"],
    })
}

impl WorkflowsService for Runs {
    fn start<'a>(
        &'a self,
        workflow: &'a str,
        input: Value,
        options: StartOptions,
    ) -> Reply<'a, StartResult> {
        let run_id = "run-1".to_owned();
        let write = json!(["start", workflow, input, options.idempotency_key]);
        self.wrote(write, StartResult { run_id })
    }

    fn signal<'a>(
        &'a self,
        address: SignalAddress,
        value: Value,
        options: SignalOptions,
    ) -> Reply<'a, SignalOutcome> {
        let write = json!(["signal", format!("{address:?}"), value, options.id]);
        self.wrote(write, SignalOutcome::Buffered)
    }

    fn answer<'a>(&'a self, run_id: &'a str, name: &'a str, value: Value) -> Reply<'a, ()> {
        self.wrote(json!(["answer", run_id, name, value]), ())
    }

    fn resume<'a>(&'a self, run_id: &'a str) -> Reply<'a, ()> {
        self.wrote(json!(["resume", run_id]), ())
    }

    fn cancel<'a>(&'a self, run_id: &'a str, reason: Option<&'a str>) -> Reply<'a, ()> {
        self.wrote(json!(["cancel", run_id, reason]), ())
    }

    fn get<'a>(&'a self, run_id: &'a str) -> Reply<'a, Value> {
        let step = json!({ "name": "hello" });
        ready(Ok(
            json!({ "run": run(run_id), "references": ["x"], "steps": [step] }),
        ))
    }

    fn list<'a>(&'a self, filter: Option<ListFilter>) -> Reply<'a, Vec<Value>> {
        let is_waiting = filter.is_some_and(|filter| filter.status.as_deref() == Some("waiting"));
        ready(Ok(is_waiting.then(|| run("run-1")).into_iter().collect()))
    }

    fn wait_for<'a>(&'a self, run_id: &'a str, _done: RunPredicate) -> Reply<'a, Value> {
        ready(Ok(run(run_id)))
    }

    fn questions<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        let question = |name: &str| json!({ "runId": "run-1", "name": name, "request": {}, "askedAt": "a", "thread": null });
        let mut review = question("review");
        review["kind"] = json!("review");
        ready(Ok(vec![question("plain"), review]))
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Vec<UnfinishedRun>> {
        futures::future::ready(Vec::new()).boxed()
    }

    fn hooks<'a>(&'a self) -> Reply<'a, Vec<Value>> {
        ready(Ok(vec![
            json!({ "workflow": "greet", "name": "in", "path": "/p" }),
        ]))
    }

    fn deliver<'a>(&'a self, _delivery: Delivery) -> Reply<'a, Option<StartResult>> {
        ready(Ok(None))
    }

    fn stored<'a>(&'a self, prefix: &'a str) -> Reply<'a, Vec<StoredValue>> {
        ready(Ok(vec![StoredValue {
            key: format!("{prefix}k"),
            value: json!(1),
        }]))
    }

    fn store_set<'a>(&'a self, key: &'a str, value: Value) -> Reply<'a, ()> {
        self.wrote(json!(["store_set", key, value]), ())
    }

    fn store_delete<'a>(&'a self, key: &'a str) -> Reply<'a, ()> {
        self.wrote(json!(["store_delete", key]), ())
    }

    fn watch(&self) -> BoxStream<'static, Value> {
        futures::StreamExt::boxed(futures::stream::empty())
    }

    fn counts(&self) -> BoxStream<'static, Value> {
        futures::StreamExt::boxed(futures::stream::empty())
    }

    fn sweep<'a>(&'a self) -> Reply<'a, ()> {
        ready(Ok(()))
    }
}

fn read(arguments: Value) -> Option<Input> {
    decode(arguments.as_object().unwrap().clone())
}

async fn asked(workflows: &dyn WorkflowsService, arguments: Value) -> ToolOutcome {
    match act(workflows, read(arguments).unwrap()).await {
        Ok(value) => ToolOutcome::Success(value),
        Err(refusal) => refusal.into(),
    }
}

async fn refusal(arguments: Value) -> String {
    let runs = Runs::default();
    let (code, message) = failure_code(asked(&runs, arguments).await).unwrap();
    assert_eq!(code, "invalid_request");
    assert_eq!(runs.writes(), Vec::<Value>::new());
    message
}

#[tokio::test]
async fn a_started_run_is_answered_as_the_tool_declares_it() {
    let runs = Runs::default();
    let start = json!({ "action": "start", "workflow": "greet", "idempotencyKey": "k" });
    let started = success(asked(&runs, start).await);
    let names =
        |value: &Value| -> Vec<String> { value.as_object().unwrap().keys().cloned().collect() };
    assert_eq!(names(&started), ["run", "steps"]);
    assert_eq!(names(&started["run"]), RUN_FIELDS);
    let given_null = json!({
        "action": "start", "workflow": "greet", "idempotencyKey": "k", "input": null,
    });
    success(asked(&runs, given_null).await);
    assert_eq!(
        runs.writes(),
        [
            json!(["start", "greet", {}, "k"]),
            json!(["start", "greet", null, "k"]),
        ]
    );
}

#[tokio::test]
async fn the_reads_filter_and_write_nothing() {
    let runs = Runs::default();
    let listed = success(asked(&runs, json!({ "action": "list", "status": "waiting" })).await);
    assert_eq!(listed["runs"][0]["tags"], json!(["a"]));
    let none = success(asked(&runs, json!({ "action": "list" })).await);
    assert_eq!(none, json!({ "runs": [] }));
    let questions = asked(&runs, json!({ "action": "questions", "kind": "review" })).await;
    let questions = success(questions);
    assert_eq!(questions["questions"].as_array().unwrap().len(), 1);
    assert_eq!(questions["questions"][0]["name"], "review");
    let all = success(asked(&runs, json!({ "action": "store" })).await);
    assert_eq!(all, json!({ "entries": [{ "key": "k", "value": 1 }] }));
    assert_eq!(runs.writes(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_signal_goes_to_the_one_address_it_names() {
    let runs = Runs::default();
    let signal = json!({
        "action": "signal", "value": null, "runId": "r", "wait": " w ", "signalId": "s",
    });
    let sent = success(asked(&runs, signal).await);
    assert_eq!(sent, json!({ "delivery": "buffered" }));
    let address = SignalAddress::Run {
        run_id: "r".to_owned(),
        wait: " w ".to_owned(),
    };
    let expected = json!(["signal", format!("{address:?}"), null, "s"]);
    assert_eq!(runs.writes(), [expected]);

    let both = json!({ "action": "signal", "value": 1, "runId": "r", "channel": "c" });
    assert_eq!(
        refusal(both).await,
        "Address a signal with `runId` and `wait`, or with `workflow` and `channel`, not both."
    );
    let half = json!({ "action": "signal", "value": 1, "workflow": "w" });
    assert_eq!(
        refusal(half).await,
        "Address a signal with `runId` and `wait`, or `workflow` and `channel`."
    );
}

#[tokio::test]
async fn an_action_names_the_first_argument_it_lacks() {
    for (arguments, missing) in [
        (json!({ "action": "read" }), "runId"),
        (json!({ "action": "start" }), "workflow"),
        (
            json!({ "action": "start", "workflow": "w" }),
            "idempotencyKey",
        ),
        (json!({ "action": "signal", "runId": "r" }), "value"),
        (json!({ "action": "store_set", "value": 1 }), "key"),
        (json!({ "action": "store_set", "key": "k" }), "value"),
        (json!({ "action": "store_delete" }), "key"),
        (json!({ "action": "cancel" }), "runId"),
    ] {
        let expected = format!("This action needs `{missing}`.");
        assert_eq!(refusal(arguments).await, expected);
    }
}

#[tokio::test]
async fn the_store_and_the_run_are_read_back_after_a_write() {
    let runs = Runs::default();
    let set = json!({ "action": "store_set", "key": "a", "value": null });
    let set = success(asked(&runs, set).await);
    assert_eq!(set, json!({ "entries": [{ "key": "ak", "value": 1 }] }));
    success(asked(&runs, json!({ "action": "store_delete", "key": "a" })).await);
    let cancel = json!({ "action": "cancel", "runId": "r", "reason": "" });
    let cancelled = success(asked(&runs, cancel).await);
    assert_eq!(cancelled["run"]["runId"], "r");
    success(asked(&runs, json!({ "action": "resume", "runId": "r" })).await);
    assert_eq!(
        runs.writes(),
        [
            json!(["store_set", "a", null]),
            json!(["store_delete", "a"]),
            json!(["cancel", "r", ""]),
            json!(["resume", "r"]),
        ]
    );
}

#[tokio::test]
async fn a_refusal_of_the_service_keeps_its_words() {
    let listed = asked(&Workflows::off(), json!({ "action": "list" })).await;
    let refused = Some(("invalid_request".to_owned(), OFF.to_owned()));
    assert_eq!(failure_code(listed), refused);
    let read = json!({ "action": "read", "runId": "gone" });
    let missing = "Workflow run gone was not found.".to_owned();
    let refused = Some(("invalid_request".to_owned(), missing));
    let read = asked(&Workflows::disabled(), read).await;
    assert_eq!(failure_code(read), refused);
}

#[test]
fn leaves_to_node_what_it_would_refuse_or_trim() {
    for arguments in [
        json!({}),
        json!({ "action": "delete" }),
        json!({ "action": "read", "runId": " r" }),
        json!({ "action": "read", "runId": null }),
        json!({ "action": "list", "status": "done" }),
        json!({ "action": "store", "key": "  " }),
        json!({ "action": "list", "limit": 1 }),
    ] {
        assert_eq!(read(arguments), None);
    }
}

#[tokio::test]
async fn only_the_owners_full_access_may_change_runs() {
    let threads = Threads::of([live_thread_shell(OWN)]);
    let mut outside = scope();
    outside.thread = None;
    outside.client = Some(McpClientCaller {
        session_id: "outside".to_owned(),
        label: "Outside".to_owned(),
        access: AuthMcpClientAccess::AutoAcceptEdits,
        linked: false,
        link_expires_at: None,
        narrowed_to: None,
        sender_thread: None,
        hosted_app_url: None,
    });
    for (action, allowed) in [
        (Action::List, true),
        (Action::Store, true),
        (Action::Hooks, false),
        (Action::Start, false),
    ] {
        let checked = check_here(&action.access(), &outside, &threads).await;
        assert_eq!(checked.is_ok(), allowed, "{action:?}");
    }
}

struct Stops(Option<StopWorkflowReason>);

impl StopsWorkflow for Stops {
    fn stop_workflow<'a>(
        &'a self,
        input: &'a StopWorkflowInput,
    ) -> BoxFuture<'a, Result<(), StopWorkflowError>> {
        let refused = self.0.map(|reason| StopWorkflowError {
            thread_id: input.thread_id.clone(),
            subagent_id: input.subagent_id.clone(),
            reason,
            cause: None,
        });
        futures::future::ready(refused.map_or(Ok(()), Err)).boxed()
    }
}

#[tokio::test]
async fn a_stopped_workflow_answers_nothing_and_a_refusal_says_why() {
    let threads = Threads::of([live_thread_shell(OWN)]);
    let input = StopWorkflowInput {
        thread_id: OWN.to_owned(),
        subagent_id: "subagent".to_owned(),
    };
    let stopped = stop_in(&threads, &Stops(None), &scope(), &input).await;
    assert_eq!(success(stopped), json!({}));
    for (reason, code, message) in [
        (
            StopWorkflowReason::NotRunning,
            "invalid_request",
            "This workflow is no longer running.",
        ),
        (
            StopWorkflowReason::Unavailable,
            "orchestration_error",
            "This workflow has no live provider task.",
        ),
    ] {
        let refused = stop_in(&threads, &Stops(Some(reason)), &scope(), &input).await;
        let expected = Some((code.to_owned(), message.to_owned()));
        assert_eq!(failure_code(refused), expected);
    }
}

#[test]
fn a_stop_for_a_linked_environment_is_nodes() {
    let read = |arguments: Value| decode_stop(arguments.as_object().unwrap().clone(), "here");
    let here = json!({ "threadId": "t", "subagentId": "s", "environmentId": "here" });
    let input = StopWorkflowInput {
        thread_id: "t".to_owned(),
        subagent_id: "s".to_owned(),
    };
    assert_eq!(read(here), Some(input));
    for arguments in [
        json!({ "threadId": "t", "subagentId": "s", "environmentId": "there" }),
        json!({ "threadId": "t", "subagentId": " s" }),
        json!({ "threadId": "t" }),
        json!({ "threadId": "t", "subagentId": "s", "reason": "x" }),
    ] {
        assert_eq!(read(arguments), None);
    }
}
