#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use futures::FutureExt;
use futures::future::BoxFuture;
use pretty_assertions::assert_eq;

use super::*;
use crate::peer::peer_mcp_client::{
    PeerLink, PeerLinkError, PeerLinkErrorReason, ResolvedPeerLink,
};

type Answer = Result<Value, OrchestratorMcpFailure>;

#[derive(Clone)]
struct Call {
    tool: String,
    arguments: Map<String, Value>,
    runtime_mode: RuntimeMode,
}

/// The other environment, played by the test: each tool answers from a list, in order.
struct Peer {
    left: Mutex<HashMap<&'static str, VecDeque<Answer>>>,
    calls: Mutex<Vec<Call>>,
}

impl PeerCalls for Peer {
    fn call<T: DeserializeOwned + Send>(
        &self,
        input: PeerCall,
    ) -> impl Future<Output = Result<T, OrchestratorMcpFailure>> + Send {
        let answer = self
            .left
            .lock()
            .unwrap()
            .get_mut(input.tool.as_str())
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("no answer left for {}", input.tool));
        self.calls.lock().unwrap().push(Call {
            tool: input.tool,
            arguments: input.arguments,
            runtime_mode: input.limits.runtime_mode,
        });
        std::future::ready(answer.map(|value| serde_json::from_value(value).expect("answer")))
    }
}

struct Links(bool);

impl PeerLinks for Links {
    fn enabled(&self) -> BoxFuture<'_, bool> {
        std::future::ready(self.0).boxed()
    }

    fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<PeerLink>, PeerLinkError>> {
        std::future::ready(Ok(None)).boxed()
    }

    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<ResolvedPeerLink, PeerLinkError>> {
        std::future::ready(Err(PeerLinkError::new(
            PeerLinkErrorReason::UnknownLink,
            String::new(),
        )))
        .boxed()
    }

    fn record_outcome<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, ()> {
        std::future::ready(()).boxed()
    }

    fn record_expiry<'a>(&'a self, _: &'a str, _: i64) -> BoxFuture<'a, ()> {
        std::future::ready(()).boxed()
    }
}

struct There {
    peer: Arc<Peer>,
    waits: Arc<Mutex<Vec<Duration>>>,
    links: WorkflowAgentLinks<Peer>,
}

impl There {
    fn calls(&self) -> Vec<Call> {
        self.peer.calls.lock().unwrap().clone()
    }

    fn waits(&self) -> Vec<Duration> {
        self.waits.lock().unwrap().clone()
    }
}

fn peer_with(answers: Vec<(&'static str, Vec<Answer>)>, enabled: bool) -> There {
    let peer = Arc::new(Peer {
        left: Mutex::new(
            answers
                .into_iter()
                .map(|(tool, list)| (tool, list.into()))
                .collect(),
        ),
        calls: Mutex::default(),
    });
    let waits: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let recorded = Arc::clone(&waits);
    let sleep: Sleep = Arc::new(move |duration| {
        recorded.lock().unwrap().push(duration);
        std::future::ready(()).boxed()
    });
    let links = make(Arc::clone(&peer), Arc::new(Links(enabled)), sleep);
    There { peer, waits, links }
}

fn peer(answers: Vec<(&'static str, Vec<Answer>)>) -> There {
    peer_with(answers, true)
}

fn refusal(code: &str, message: &str) -> Answer {
    Err(OrchestratorMcpFailure {
        code: code.to_owned(),
        message: message.to_owned(),
    })
}

fn schema() -> Value {
    json!({ "type": "object" })
}

fn input<'a>(output_schema: &'a Value, project: Option<&'a str>) -> StartInput<'a> {
    StartInput {
        run_id: "run-1",
        workflow: "fix",
        step: "write",
        title: "fix: write",
        prompt: "Write the fix.",
        output_schema: Some(output_schema),
        model: None,
        project,
        thread: None,
        launch: None,
    }
}

fn turn() -> AgentTurn {
    AgentTurn {
        thread_id: "thread-1".to_owned(),
        turn_id: "turn-1".to_owned(),
        environment: None,
        started_at: None,
        failed: None,
    }
}

fn page(projects: &[(&str, &str)], next_cursor: Option<u64>) -> Answer {
    let projects: Vec<Value> = projects
        .iter()
        .map(|(id, root)| json!({ "id": id, "workspaceRoot": root }))
        .collect();
    Ok(json!({ "projects": projects, "nextCursor": next_cursor }))
}

fn launched(run_id: Option<&str>) -> Answer {
    Ok(json!({ "threadId": "thread-1", "runId": run_id }))
}

fn read(runs: &[(&str, &str)], items: Value) -> Answer {
    let runs: Vec<Value> = runs
        .iter()
        .map(|(run_id, status)| json!({ "runId": run_id, "status": status }))
        .collect();
    Ok(json!({ "recentRuns": runs, "items": items, "hasMore": false, "nextPosition": null }))
}

fn run(status: &str) -> Answer {
    read(&[("turn-1", status)], json!([]))
}

fn waited(timed_out: bool) -> Answer {
    Ok(
        json!({ "threadId": "thread-1", "runId": "turn-1", "status": "idle",
               "timedOut": timed_out }),
    )
}

fn waited_with(output: Value) -> Answer {
    Ok(
        json!({ "threadId": "thread-1", "runId": "turn-1", "status": "idle",
               "timedOut": false, "output": output }),
    )
}

fn item(run_id: &str, text: &str, next_text_offset: Option<u64>) -> Value {
    json!({
        "type": "assistant_message",
        "runId": run_id,
        "itemId": "item-9",
        "text": text,
        "textTruncated": next_text_offset.is_some(),
        "nextTextOffset": next_text_offset,
    })
}

#[tokio::test]
async fn starts_a_thread_there_by_the_projects_folder_with_the_steps_key_as_the_request() {
    let there = peer(vec![
        (
            "t3_project_list",
            vec![
                page(&[("p-other", "/work/other")], Some(1)),
                page(&[("p-app", "/work/app")], None),
            ],
        ),
        ("t3_thread_launch", vec![launched(Some("turn-1"))]),
    ]);
    let launch = AgentLaunch {
        workspace: Some(
            json!({ "type": "worktree", "baseRef": "origin/main", "startFromOrigin": true }),
        ),
        runtime_mode: Some("auto-accept-edits".to_owned()),
        interaction_mode: None,
    };
    let schema = schema();
    let step = StartInput {
        launch: Some(&launch),
        ..input(&schema, Some("/work/app"))
    };
    let started = there
        .links
        .start(step, "env-b", "workflow:k", "env-a")
        .await
        .expect("started");
    // A thread keeps how it started.
    let continued = there
        .links
        .start(
            StartInput {
                thread: Some("thread-1"),
                ..step
            },
            "env-b",
            "workflow:c",
            "env-a",
        )
        .await
        .expect_err("continued");
    assert_eq!(
        started,
        AgentTurn {
            environment: Some("env-b".to_owned()),
            ..turn()
        }
    );
    assert!(
        continued
            .reason
            .contains("A continued `thread` keeps how it started")
    );
    let launch = there.calls().pop().expect("launch");
    assert_eq!(
        serde_json::to_string(&launch.arguments).unwrap(),
        serde_json::to_string(&json!({
            "projectId": "p-app",
            "title": "fix: write",
            "runtimeMode": "auto-accept-edits",
            "workspaceStrategy":
                { "type": "worktree", "baseRef": "origin/main", "startFromOrigin": true },
            "message": "Write the fix.",
            "outputSchema": { "type": "object" },
            "clientRequestId": "workflow:k",
            "workflowRun":
                { "environmentId": "env-a", "runId": "run-1", "workflow": "fix", "step": "write" },
        }))
        .unwrap()
    );
    // The link's own access is the ceiling, not a mode narrower than it.
    assert_eq!(launch.runtime_mode, RuntimeMode::FullAccess);
}

#[tokio::test]
async fn registers_a_folder_that_is_not_a_project_there_yet() {
    for (project, title) in [
        ("/work/app", "app"),
        ("/work/team\\api", "team\\api"),
        ("C:\\work\\app", "app"),
    ] {
        let there = peer(vec![
            ("t3_project_list", vec![page(&[], None)]),
            (
                "t3_project_create",
                vec![Ok(json!({ "id": "p-new", "workspaceRoot": project }))],
            ),
            ("t3_thread_launch", vec![launched(Some("turn-1"))]),
        ]);
        let schema = schema();
        there
            .links
            .start(
                input(&schema, Some(project)),
                "env-b",
                "workflow:k",
                "env-a",
            )
            .await
            .expect("started");
        let seen: Vec<(String, Option<Value>)> = there
            .calls()
            .into_iter()
            .map(|call| {
                let named = call
                    .arguments
                    .get("projectId")
                    .or_else(|| call.arguments.get("title"));
                (call.tool, named.cloned())
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("t3_project_list".to_owned(), None),
                ("t3_project_create".to_owned(), Some(json!(title))),
                ("t3_thread_launch".to_owned(), Some(json!("p-new"))),
            ]
        );
    }
}

#[tokio::test]
async fn finds_a_windows_folder_there_however_its_separators_are_written() {
    let there = peer(vec![
        (
            "t3_project_list",
            vec![page(&[("p-app", "C:\\work\\app")], None)],
        ),
        ("t3_thread_launch", vec![launched(Some("turn-1"))]),
    ]);
    let schema = schema();
    there
        .links
        .start(
            input(&schema, Some("C:/work/app")),
            "env-b",
            "workflow:k",
            "env-a",
        )
        .await
        .expect("started");
    let launch = there.calls().pop().expect("launch");
    assert_eq!(launch.arguments.get("projectId"), Some(&json!("p-app")));
}

#[tokio::test]
async fn does_not_start_anything_while_linked_environments_is_off() {
    let there = peer_with(Vec::new(), false);
    let schema = schema();
    let error = there
        .links
        .start(
            input(&schema, Some("/work/app")),
            "env-b",
            "workflow:k",
            "env-a",
        )
        .await
        .expect_err("off");
    assert!(error.reason.contains("Linked environments is off"));
    assert!(there.calls().is_empty());
}

#[tokio::test]
async fn waits_in_pieces_rides_out_a_dropped_route_and_returns_the_output_and_reply() {
    let there = peer(vec![
        (
            "t3_thread_wait",
            vec![
                waited(true),
                refusal("orchestration_error", "unreachable"),
                waited_with(json!({ "branch": "fix/1" })),
            ],
        ),
        (
            "t3_thread_read",
            vec![
                run("completed"),
                read(
                    &[],
                    json!([
                        item("turn-0", "earlier", None),
                        item("turn-1", "Done, ", Some(6)),
                    ]),
                ),
                read(&[], json!([item("turn-1", "pushed.", None)])),
            ],
        ),
    ]);
    let result = there
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect("result");
    assert_eq!(
        result,
        AgentResult {
            ending: "completed".to_owned(),
            detail: String::new(),
            reply: "Done, pushed.".to_owned(),
            output: Some(json!({ "branch": "fix/1" })),
            usage_limited: None,
            reset_at: None,
        }
    );
    let waits = there
        .calls()
        .into_iter()
        .filter(|call| call.tool == "t3_thread_wait")
        .count();
    assert_eq!(waits, 3);
    assert_eq!(there.waits(), [Duration::from_secs(2)]);
}

#[tokio::test]
async fn a_turn_someone_stopped_there_is_stopped_and_a_refused_link_fails_at_once() {
    let stopped = peer(vec![
        ("t3_thread_wait", vec![waited(false)]),
        ("t3_thread_read", vec![run("interrupted")]),
        (
            "t3_thread_interrupt",
            vec![Ok(
                json!({ "threadId": "thread-1", "runId": "turn-1", "status": "interrupted" }),
            )],
        ),
    ]);
    let result = stopped
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect("result");
    assert_eq!(
        result,
        AgentResult {
            ending: "stopped".to_owned(),
            detail: "interrupted".to_owned(),
            reply: String::new(),
            output: None,
            usage_limited: None,
            reset_at: None,
        }
    );
    // Stopping names the step's turn, so a person's turn on that thread keeps going.
    let outcome = stopped
        .links
        .interrupt("thread-1", "env-b", Some("turn-1"))
        .await
        .expect("interrupted");
    assert_eq!(outcome, "ended");
    let call = stopped.calls().pop().expect("interrupt");
    assert_eq!(call.arguments.get("threadId"), Some(&json!("thread-1")));
    assert_eq!(call.arguments.get("runId"), Some(&json!("turn-1")));

    let revoked = peer(vec![(
        "t3_thread_wait",
        vec![refusal("capability_denied", "link revoked")],
    )]);
    let error = revoked
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect_err("revoked");
    assert!(error.reason.contains("link revoked"));
    assert_eq!(revoked.calls().len(), 1);
    assert!(revoked.waits().is_empty());
}

#[tokio::test]
async fn a_turn_that_failed_there_reports_the_turns_error_not_only_its_status() {
    let failure = json!({
        "type": "error",
        "runId": "turn-1",
        "itemId": "item-error",
        "text": "Codex exited with code 1: connection reset",
        "textTruncated": false,
    });
    let there = peer(vec![
        ("t3_thread_wait", vec![waited(false)]),
        (
            "t3_thread_read",
            vec![read(
                &[("turn-1", "failed")],
                json!([item("turn-1", "earlier", None), failure]),
            )],
        ),
    ]);
    let result = there
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect("result");
    assert_eq!(result.ending, "failed");
    assert_eq!(
        result.detail,
        "failed: Codex exited with code 1: connection reset"
    );
    let reads: Vec<Call> = there
        .calls()
        .into_iter()
        .filter(|call| call.tool == "t3_thread_read")
        .collect();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].arguments.get("view"), Some(&json!("activity")));
    assert_eq!(reads[0].arguments.get("limit"), Some(&json!(10)));

    let no_text = peer(vec![
        ("t3_thread_wait", vec![waited(false)]),
        (
            "t3_thread_read",
            vec![read(
                &[("turn-1", "failed")],
                json!([{
                    "type": "error",
                    "runId": "turn-1",
                    "itemId": "item-error",
                    "text": null,
                    "textTruncated": false,
                }]),
            )],
        ),
    ]);
    let result = no_text
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect("result");
    assert_eq!(result.detail, "failed");
}

#[tokio::test]
async fn a_turn_that_ended_without_its_result_is_waited_past_until_a_later_turn_gives_it() {
    // The turn ended. The agent is waiting to be woken, and has submitted nothing.
    let mut waits = vec![waited(false)];
    // Quiet for five minutes, in pieces. A turn that woke in between is under way...
    waits.extend((0..6).map(|_| waited(true)));
    // ...so the wait starts over, and that turn submits.
    waits.push(waited_with(json!({ "head": "abc" })));
    let there = peer(vec![
        ("t3_thread_wait", waits),
        (
            "t3_thread_read",
            vec![
                run("completed"),
                read(&[("turn-2", "running")], json!([])),
                read(&[], json!([])),
            ],
        ),
    ]);
    let result = there
        .links
        .result(&turn(), "env-b", Some(Duration::from_secs(300)))
        .await
        .expect("result");
    assert_eq!(result.output, Some(json!({ "head": "abc" })));
    let waits: Vec<Call> = there
        .calls()
        .into_iter()
        .filter(|call| call.tool == "t3_thread_wait")
        .collect();
    assert!(
        waits
            .iter()
            .skip(1)
            .all(|call| call.arguments.get("untilOutput") == Some(&json!(true)))
    );
}

#[tokio::test]
async fn a_thread_that_stays_quiet_gives_the_turn_back_without_a_result() {
    let mut waits = vec![waited(false)];
    waits.extend((0..6).map(|_| waited(true)));
    let there = peer(vec![
        ("t3_thread_wait", waits),
        (
            "t3_thread_read",
            vec![
                run("completed"),
                // Nothing has run since the turn the step knows.
                run("completed"),
                read(&[], json!([])),
            ],
        ),
    ]);
    let result = there
        .links
        .result(&turn(), "env-b", Some(Duration::from_secs(300)))
        .await
        .expect("result");
    assert_eq!(
        result,
        AgentResult {
            ending: "completed".to_owned(),
            detail: String::new(),
            reply: String::new(),
            output: None,
            usage_limited: None,
            reset_at: None,
        }
    );
}

#[tokio::test]
async fn an_error_that_is_not_final_gives_up_after_six_attempts() {
    let there = peer(vec![(
        "t3_thread_wait",
        (1..=6)
            .map(|attempt| refusal("orchestration_error", &format!("unreachable {attempt}")))
            .collect(),
    )]);
    let error = there
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect_err("gave up");
    assert_eq!(
        error.reason,
        "Environment env-b refused t3_thread_wait: unreachable 6"
    );
    assert_eq!(there.calls().len(), 6);
    assert_eq!(there.waits(), [2, 4, 8, 16, 32].map(Duration::from_secs));
}

#[tokio::test]
async fn a_refused_create_finds_the_project_another_step_made() {
    let there = peer(vec![
        (
            "t3_project_list",
            vec![page(&[], None), page(&[("p-app", "/work/app")], None)],
        ),
        (
            "t3_project_create",
            vec![refusal("invalid_request", "already registered")],
        ),
        ("t3_thread_launch", vec![launched(Some("turn-1"))]),
    ]);
    let schema = schema();
    there
        .links
        .start(
            input(&schema, Some("/work/app")),
            "env-b",
            "workflow:k",
            "env-a",
        )
        .await
        .expect("started");
    let launch = there.calls().pop().expect("launch");
    assert_eq!(launch.arguments.get("projectId"), Some(&json!("p-app")));
}

#[tokio::test]
async fn a_refused_create_with_nothing_to_find_returns_its_own_error() {
    let there = peer(vec![
        ("t3_project_list", vec![page(&[], None), page(&[], None)]),
        (
            "t3_project_create",
            vec![refusal("invalid_request", "no such folder")],
        ),
    ]);
    let schema = schema();
    let error = there
        .links
        .start(
            input(&schema, Some("/work/app")),
            "env-b",
            "workflow:k",
            "env-a",
        )
        .await
        .expect_err("refused");
    assert_eq!(
        error.reason,
        "Environment env-b refused t3_project_create: no such folder"
    );
}

#[tokio::test]
async fn a_turn_no_longer_listed_is_an_error() {
    let there = peer(vec![
        ("t3_thread_wait", vec![waited(false)]),
        ("t3_thread_read", vec![read(&[], json!([]))]),
    ]);
    let error = there
        .links
        .result(&turn(), "env-b", None)
        .await
        .expect_err("gone");
    assert_eq!(
        error.reason,
        "Thread thread-1 in env-b no longer lists turn turn-1."
    );
}

#[tokio::test]
async fn a_thread_launched_without_a_run_is_an_error() {
    let there = peer(vec![("t3_thread_launch", vec![launched(None)])]);
    let schema = schema();
    let error = there
        .links
        .start(
            input(&schema, Some("p-app")),
            "env-b",
            "workflow:k",
            "env-a",
        )
        .await
        .expect_err("no run");
    assert_eq!(
        error.reason,
        "Thread thread-1 in env-b started without a turn for its first message."
    );
}

#[tokio::test]
async fn a_step_without_a_project_or_a_thread_does_not_start() {
    let there = peer(Vec::new());
    let schema = schema();
    let error = there
        .links
        .start(input(&schema, None), "env-b", "workflow:k", "env-a")
        .await
        .expect_err("nowhere");
    assert_eq!(
        error.reason,
        "An agent step needs a `project` to start in, or a `thread` to continue."
    );
}

#[tokio::test]
async fn a_continued_thread_is_sent_the_prompt_in_the_queue() {
    let there = peer(vec![(
        "t3_thread_send",
        vec![Ok(json!({ "threadId": "thread-1", "runId": "turn-2" }))],
    )]);
    let schema = schema();
    let step = StartInput {
        thread: Some("thread-1"),
        ..input(&schema, None)
    };
    let started = there
        .links
        .start(step, "env-b", "workflow:c", "env-a")
        .await
        .expect("sent");
    assert_eq!(started.turn_id, "turn-2");
    let sent = there.calls().pop().expect("send");
    assert_eq!(
        serde_json::to_string(&sent.arguments).unwrap(),
        serde_json::to_string(&json!({
            "threadId": "thread-1",
            "message": "Write the fix.",
            "mode": "queue",
            "outputSchema": { "type": "object" },
            "clientRequestId": "workflow:c",
        }))
        .unwrap()
    );
}

#[tokio::test]
async fn an_output_of_null_is_an_output() {
    let there = peer(vec![
        ("t3_thread_wait", vec![waited_with(Value::Null)]),
        (
            "t3_thread_read",
            vec![run("completed"), read(&[], json!([]))],
        ),
    ]);
    let result = there
        .links
        .result(&turn(), "env-b", Some(Duration::from_secs(300)))
        .await
        .expect("result");
    assert_eq!(result.output, Some(Value::Null));
}
