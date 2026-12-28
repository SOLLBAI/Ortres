//! Workflows and their members' own threads: the cases of `ClaudeAdapterV2.test.ts` named in each
//! comment.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::background_tests::{init, notified};
use super::lock;
use super::test_harness::*;
use super::wake_tests::{ended, subagent_started};

const TASK: &str = "task-workflow-run";
const TOOL_USE: &str = "toolu-workflow-run";
const LAUNCHED: &str = r#"{"type":"assistant","effort":"xhigh","uuid":"wf-line-1","message":{"role":"assistant","stop_reason":"end_turn","id":"msg_a1","usage":{"speed":"standard"},"content":[{"type":"text","text":"A1 from the transcript"}]}}"#;

struct Workflow {
    harness: Harness,
    transcripts: PathBuf,
    _config: tempfile::TempDir,
}

fn started() -> Value {
    system_frame(
        "task_started",
        "wf-started",
        json!({
            "task_id": TASK,
            "tool_use_id": TOOL_USE,
            "description": "Run the alpha workflow",
            "task_type": "local_workflow",
            "workflow_name": "probe-wf",
        }),
    )
}

fn call() -> Value {
    tool_frame(TOOL_USE, "Workflow", json!({ "script": "alpha.js" }))
}

/// `workflowSnapshot`: `first` changes the first member; the second has its own state.
fn snapshot(uuid: &str, state: &str, second_state: &str, first: Value) -> Value {
    let mut one = json!({
        "type": "workflow_agent",
        "index": 1,
        "label": "alpha:one",
        "agentId": "a1",
        "state": state,
        "phaseIndex": 1,
        "phaseTitle": "Alpha",
        "model": "claude-opus-5[1m]",
        "promptPreview": "Reply with exactly: A1",
    });
    let mut two = json!({
        "type": "workflow_agent",
        "index": 2,
        "label": "alpha:two",
        "agentId": "a2",
        "state": second_state,
        "phaseIndex": 1,
        "phaseTitle": "Alpha",
        "promptPreview": "Reply with exactly: A2",
    });
    // Claude reports a scheduled member as `start` and only sets startedAt once it runs.
    if state == "start" {
        one["startedAt"] = json!(0);
    }
    if second_state == "start" {
        two["startedAt"] = json!(0);
    }
    if state == "done" {
        one["resultPreview"] = json!("A1 excerpt");
        two["resultPreview"] = json!("A2 excerpt");
    }
    let mut one = with(one, first);
    if one["resultPreview"].is_null() {
        one.as_object_mut().unwrap().remove("resultPreview");
    }
    system_frame(
        "task_progress",
        uuid,
        json!({
            "task_id": TASK,
            "tool_use_id": TOOL_USE,
            "description": "Alpha: alpha:one",
            "workflow_progress": [
                { "type": "workflow_phase", "index": 1, "title": "Alpha" },
                one,
                two,
            ],
        }),
    )
}

fn both(uuid: &str, state: &str) -> Value {
    snapshot(uuid, state, state, json!({}))
}

fn finished(status: &str) -> Value {
    with(
        ended(TASK, TOOL_USE, "Workflow finished."),
        json!({ "status": status }),
    )
}

fn root_ended(reason: &str) -> Value {
    with(
        result_frame("r-root", "Root turn ended."),
        json!({ "terminal_reason": reason, "is_error": reason == "api_error" }),
    )
}

impl Workflow {
    async fn with(mut options: Options) -> Self {
        let config = tempfile::tempdir().unwrap();
        let transcripts = config.path().join("projects").join("workflow");
        std::fs::create_dir_all(&transcripts).unwrap();
        std::fs::write(transcripts.join("agent-a1.jsonl"), format!("{LAUNCHED}\n")).unwrap();
        options.environment.extend(claude_home(config.path()));
        Self {
            harness: start_with(options, "Run the alpha workflow.").await,
            transcripts,
            _config: config,
        }
    }

    async fn new() -> Self {
        Self::with(Options::default()).await
    }

    fn launch_ack(&self) -> Value {
        with(
            tool_result_frame(
                TOOL_USE,
                json!([{ "type": "text", "text": "Workflow launched." }]),
            ),
            json!({
                "tool_use_result": {
                    "taskType": "local_workflow",
                    "runId": "wf_probe",
                    "transcriptDir": self.transcripts.to_string_lossy(),
                },
            }),
        )
    }

    async fn launch(&self, state: &str) {
        for frame in [call(), started(), self.launch_ack(), both("wf-1", state)] {
            self.harness.offer(frame).await;
        }
        assert_eq!(self.members(2).len(), 1);
    }

    /// Ends something that may wait until a member's transcript is flushed.
    async fn settle_with(&self, frame: Value) {
        self.harness.offer(frame).await;
        self.harness.advance(1).await;
    }

    fn updates(&self, wanted: impl Fn(&str) -> bool) -> Vec<Value> {
        self.harness
            .events_of("subagent.updated")
            .iter_mut()
            .map(|event| event["subagent"].take())
            .filter(|subagent| {
                subagent["nativeTaskRef"]["nativeId"]
                    .as_str()
                    .is_some_and(&wanted)
            })
            .collect()
    }

    fn coordinator(&self) -> Value {
        self.updates(|id| id == TASK).pop().unwrap()
    }

    fn members(&self, index: usize) -> Vec<Value> {
        self.updates(|id| id.ends_with(&format!(":agent:{index}")))
    }

    fn member(&self, index: usize) -> Value {
        self.members(index).pop().unwrap()
    }

    fn statuses(&self) -> [Value; 3] {
        [self.coordinator(), self.member(1), self.member(2)].map(|mut row| row["status"].take())
    }

    fn child(&self, index: usize) -> Value {
        self.members(index)[0]["childThreadId"].clone()
    }

    /// The messages of a thread as the events updated them.
    fn messages(&self, thread: &Value) -> Vec<Value> {
        self.harness
            .events_of("message.updated")
            .iter_mut()
            .map(|event| event["message"].take())
            .filter(|message| message["threadId"] == *thread)
            .collect()
    }

    fn texts(&self, thread: &Value) -> Vec<Value> {
        let mut messages = self.messages(thread);
        messages
            .iter_mut()
            .map(|message| message["text"].take())
            .collect()
    }

    fn answers(&self, thread: &Value) -> Vec<Value> {
        let mut messages = self.messages(thread);
        messages.retain(|message| message["role"] == "assistant");
        latest(messages)
            .iter_mut()
            .map(|message| message["text"].take())
            .collect()
    }

    fn threads(&self, id: &Value) -> Vec<Value> {
        let mut events = self.harness.events_of("app_thread.created");
        events.retain(|event| event["appThread"]["id"] == *id);
        events
    }

    fn last_node(&self, thread: &Value) -> Value {
        self.harness
            .events_of("node.updated")
            .iter_mut()
            .map(|event| event["node"].take())
            .rfind(|node| node["threadId"] == *thread)
            .unwrap()
    }

    fn item_updates(&self, thread: &Value) -> Vec<Value> {
        self.harness
            .events_of("turn_item.updated")
            .iter_mut()
            .map(|event| event["turnItem"].take())
            .filter(|item| item["threadId"] == *thread)
            .collect()
    }

    fn shown_items(&self, thread: &Value) -> Vec<String> {
        let mut items = latest(self.item_updates(thread));
        items.sort_by_key(|item| item["ordinal"].as_i64());
        items.iter().map(describe).collect()
    }

    fn transcript(&self, agent: &str) -> PathBuf {
        self.transcripts.join(format!("agent-{agent}.jsonl"))
    }

    fn append(&self, text: &str) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.transcript("a1"))
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    async fn stop(&self, task_id: &str) -> bool {
        self.stop_in(&self.harness.thread, task_id).await
    }

    async fn stop_in(&self, thread: &Value, task_id: &str) -> bool {
        let input = decode(json!({ "providerThread": thread, "taskId": task_id }));
        self.harness.session.stop_task(input).unwrap().await.is_ok()
    }

    async fn stop_subagent(&self) -> bool {
        let input = decode(json!({
            "providerThread": self.harness.thread,
            "nativeTaskId": TASK,
        }));
        let stopped = self.harness.session.stop_subagent(input).unwrap().await;
        stopped.is_ok()
    }

    fn stopped_tasks(&self) -> Vec<Value> {
        self.harness
            .requested("stop_task")
            .iter_mut()
            .map(|request| request["task_id"].take())
            .collect()
    }
}

fn describe(item: &Value) -> String {
    let status = item["status"].as_str().unwrap_or_default();
    match item["type"].as_str().unwrap() {
        "reasoning" => format!("reasoning: {}", item["text"].as_str().unwrap()),
        "command_execution" => format!(
            "command {status}: {}",
            item["output"].as_str().unwrap_or_default()
        ),
        kind @ ("assistant_message" | "user_message") => kind.to_owned(),
        kind => format!("{kind} {status}"),
    }
}

// 24389: "keeps a workflow running after its %s launch reply without an async flag"
#[tokio::test(start_paused = true)]
async fn a_launch_reply_does_not_end_the_workflow() {
    for tool in ["Agent", "Workflow"] {
        let workflow = Workflow::new().await;
        let harness = &workflow.harness;
        for frame in [
            tool_frame(TOOL_USE, tool, json!({})),
            started(),
            workflow.launch_ack(),
            both("wf-1", "start"),
            result_frame("r-1", "Launched."),
        ] {
            harness.offer(frame).await;
        }
        assert_eq!(harness.terminals().len(), 1);
        assert_eq!(workflow.statuses(), ["running", "running", "running"]);
        assert!(harness.has_background_work().await);
        let mut calls = harness.events_of("turn_item.updated");
        calls.retain(|event| {
            event["turnItem"]["type"] == "dynamic_tool"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == TOOL_USE
        });
        let calls: Vec<Value> = calls
            .iter()
            .map(|event| event["turnItem"]["status"].clone())
            .collect();
        let expected: &[&str] = if tool == "Workflow" {
            &["running", "completed"]
        } else {
            &[]
        };
        assert_eq!(calls, expected);
        workflow.settle_with(finished("completed")).await;
        assert_eq!(harness.continuations().len(), 1);
        harness.continue_turn("wf-wake", 2).await;
        harness.advance(1).await;
        harness.offer(result_frame("r-2", "Finished.")).await;
        assert_eq!(harness.terminals().len(), 2);
        assert_eq!(workflow.coordinator()["status"], "completed");
        assert_eq!(workflow.member(1)["status"], "completed");
        assert!(!harness.has_background_work().await);
    }
}

// 24477: "marks a workflow coordinator's script prompt and leaves a subagent brief plain"
#[tokio::test(start_paused = true)]
async fn marks_a_coordinators_script_prompt() {
    let workflow = Workflow::new().await;
    let script =
        "export const meta = { name: \"probe-wf\", description: \"Run the alpha workflow\" };";
    let brief = "Audit the last five commits.";
    for frame in [
        call(),
        with(started(), json!({ "prompt": script })),
        workflow.launch_ack(),
        both("wf-1", "start"),
        system_frame(
            "task_started",
            "auditor",
            json!({
                "task_id": "task-plain-auditor",
                "description": "Audit recent commits",
                "task_type": "local_agent",
                "prompt": brief,
            }),
        ),
    ] {
        workflow.harness.offer(frame).await;
    }
    for (task, text, marked) in [(TASK, script, true), ("task-plain-auditor", brief, false)] {
        let child = workflow.updates(|id| id == task)[0]["childThreadId"].clone();
        let mut messages = workflow.messages(&child);
        messages.retain(|message| message["role"] == "user");
        assert_eq!(messages[0]["text"], text);
        assert_eq!(messages[0]["workflowScript"], marked);
        let mut items = workflow.item_updates(&child);
        items.retain(|item| {
            item["type"] == "user_message" && item["messageId"] == messages[0]["id"]
        });
        assert_eq!(items.last().unwrap()["workflowScript"], marked);
    }
}

// 24564: "stops only a live workflow task and waits for its stopped notification"
#[tokio::test(start_paused = true)]
async fn stops_only_a_live_workflow() {
    let workflow = Workflow::new().await;
    workflow.launch("start").await;
    for task in ["missing-task".to_owned(), format!("{TASK}:agent:1")] {
        assert!(!workflow.stop(&task).await);
    }
    let elsewhere = with(
        workflow.harness.thread.clone(),
        json!({ "nativeThreadRef": { "nativeId": "wrong-session" } }),
    );
    assert!(!workflow.stop_in(&elsewhere, TASK).await);
    assert_eq!(workflow.stopped_tasks(), Vec::<Value>::new());

    assert!(workflow.stop(TASK).await);
    assert_eq!(workflow.stopped_tasks(), [TASK]);
    assert_eq!(workflow.harness.requested("interrupt").len(), 0);
    assert_eq!(lock(&workflow.harness.seen).closes, 0);
    assert_eq!(workflow.coordinator()["status"], "running");
    workflow.settle_with(finished("stopped")).await;
    assert_eq!(workflow.statuses(), ["cancelled", "cancelled", "cancelled"]);
    assert!(!workflow.stop(TASK).await);
    assert_eq!(workflow.stopped_tasks(), [TASK]);
}

// 24672: "projects each workflow member as its own subagent thread"
#[tokio::test(start_paused = true)]
async fn shows_each_member_as_its_own_thread() {
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    let coordinator_items = || {
        let mut events = harness.events_of("turn_item.updated");
        events.retain(|event| {
            event["turnItem"]["type"] == "subagent"
                && event["turnItem"]["nativeItemRef"]["nativeId"] == TASK
        });
        events.len()
    };
    workflow.launch("queued").await;
    let coordinator = workflow.coordinator();
    let (first, second) = (workflow.member(1), workflow.member(2));
    for member in [&first, &second] {
        assert_eq!(member["status"], "pending");
        assert_eq!(member["startedAt"], Value::Null);
        assert_eq!(member["threadId"], coordinator["childThreadId"]);
    }
    let coordinator_thread = &workflow.threads(&coordinator["childThreadId"])[0];
    assert_eq!(
        coordinator_thread["appThread"]["title"],
        "Workflow · probe-wf"
    );
    assert_eq!(first["title"], "alpha:one");
    assert_eq!(first["prompt"], "Reply with exactly: A1");
    assert_eq!(first["model"], "claude-opus-5[1m]");
    assert_ne!(first["childThreadId"], second["childThreadId"]);
    let (thread, other) = (&first["childThreadId"], &second["childThreadId"]);
    let created = workflow.threads(thread).swap_remove(0);
    assert_eq!(created["appThread"]["title"], "alpha:one");
    let mut nodes = harness.events_of("node.updated");
    nodes.retain(|event| {
        event["node"]["nativeItemRef"]["nativeId"] == first["nativeTaskRef"]["nativeId"]
    });
    let shown: Vec<[&Value; 3]> = nodes
        .iter()
        .map(|event| ["kind", "status", "startedAt"].map(|name| &event["node"][name]))
        .collect();
    let pending = json!("pending");
    assert_eq!(
        shown,
        [
            [&json!("subagent"), &pending, &Value::Null],
            [&json!("root_turn"), &pending, &Value::Null],
        ]
    );
    assert_eq!(workflow.texts(thread), ["Reply with exactly: A1"]);
    assert_eq!(workflow.texts(other), ["Reply with exactly: A2"]);

    harness.advance(60).await;
    let started_at = harness.now() - 30_000;
    let running = json!({ "startedAt": started_at });
    let started_iso = iso_from_epoch_ms(started_at);
    harness
        .offer(snapshot("wf-2", "start", "queued", running.clone()))
        .await;
    assert_eq!(workflow.member(1)["status"], "running");
    assert_eq!(workflow.member(1)["startedAt"], started_iso);
    let root = workflow.last_node(thread);
    assert_eq!(root["status"], "running");
    assert_eq!(root["startedAt"], started_iso);

    let items = coordinator_items();
    harness
        .offer(snapshot("wf-3", "start", "queued", running.clone()))
        .await;
    assert!(coordinator_items() > items);
    assert_eq!(workflow.members(1).len(), 2);
    assert_eq!(workflow.members(2).len(), 1);

    let renamed = with(
        running.clone(),
        json!({
            "label": "alpha:review",
            "promptPreview": "Review the change",
            "model": "claude-sonnet-4-6",
        }),
    );
    harness
        .offer(snapshot("wf-4", "start", "queued", renamed.clone()))
        .await;
    let member = workflow.member(1);
    assert_eq!(member["title"], "alpha:review");
    assert_eq!(member["prompt"], "Review the change");
    assert_eq!(member["model"], "claude-sonnet-4-6");
    let threads = workflow.threads(thread);
    let updated = &threads.last().unwrap()["appThread"];
    assert_eq!(updated["title"], "alpha:review");
    assert_eq!(updated["modelSelection"]["model"], "claude-sonnet-4-6");
    assert_eq!(updated["createdAt"], created["appThread"]["createdAt"]);
    assert_eq!(workflow.texts(thread).pop().unwrap(), "Review the change");

    harness.advance(10).await;
    let ended_at = iso_from_epoch_ms(harness.now());
    let no_result = with(renamed.clone(), json!({ "resultPreview": null }));
    harness
        .offer(snapshot("wf-5", "done", "queued", no_result))
        .await;
    let member = workflow.member(1);
    assert_eq!(member["status"], "completed");
    assert_eq!(member["completedAt"], ended_at);
    harness.advance(60).await;
    harness
        .offer(snapshot("wf-6", "done", "queued", renamed))
        .await;
    let member = workflow.member(1);
    assert_eq!(member["result"], "A1 excerpt");
    assert_eq!(member["completedAt"], ended_at);
    assert_eq!(workflow.last_node(thread)["completedAt"], ended_at);

    workflow.settle_with(finished("stopped")).await;
    harness
        .offer(result_frame("r-1", "Launched the workflow."))
        .await;
    assert_eq!(harness.terminals().len(), 1);
    let stopped = workflow.member(2);
    assert_eq!(stopped["status"], "cancelled");
    assert_eq!(stopped["startedAt"], Value::Null);
    let root = workflow.last_node(other);
    assert_eq!(root["status"], "cancelled");
    assert_eq!(root["startedAt"], Value::Null);
}

// 24921: "projects workflow member threads after resuming a restarted session"
#[tokio::test(start_paused = true)]
async fn shows_members_after_resuming_a_restarted_session() {
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    let launch = [(TASK.to_owned(), TOOL_USE.to_owned())];
    lock(&harness.seen).launches.extend(launch);
    let resume = "toolu-resume-workflow";
    for frame in [
        tool_frame(resume, "SendMessage", json!({})),
        with(
            started(),
            json!({ "tool_use_id": resume, "prompt": "Continue the workflow." }),
        ),
        workflow.launch_ack(),
        both("wf-1", "start"),
        result_frame("r-1", "Resumed."),
    ] {
        harness.offer(frame).await;
    }
    assert_eq!(harness.terminals().len(), 1);
    let member = workflow.member(1);
    assert_eq!(member["status"], "running");
    let thread = &member["childThreadId"];
    assert!(!workflow.threads(thread).is_empty());
    assert_eq!(
        workflow.texts(thread),
        ["Reply with exactly: A1", "A1 from the transcript"]
    );
    let recovered = &workflow.coordinator()["childThreadId"];
    let threads = workflow.threads(recovered);
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["createOnly"], true);
    assert_eq!(
        threads[0]["appThread"]["lineage"],
        json!({
            "parentThreadId": THREAD,
            "relationshipToParent": "subagent",
            "rootThreadId": THREAD,
        })
    );
    assert_eq!(threads[0]["appThread"]["createdBy"], "agent");
    assert_eq!(threads[0]["appThread"]["creationSource"], "provider");
    let events = harness.events();
    let position = |wanted: &dyn Fn(&Value) -> bool| events.iter().position(wanted).unwrap();
    let created = position(&|event| {
        event["type"] == "app_thread.created" && event["appThread"]["id"] == *recovered
    });
    let updated = position(&|event| {
        event["type"] == "subagent.updated" && event["subagent"]["childThreadId"] == *recovered
    });
    assert!(created < updated);
}

// 25013: "orders %s arriving during workflow transcript replay". The replay does not suspend here,
// so the live frame is read right after it.
#[tokio::test(start_paused = true)]
async fn orders_frames_that_arrive_during_a_replay() {
    let task = "task-resumed-during-workflow-replay";
    let (initial, resumed) = ("toolu-initial", "toolu-latest");
    let task_started = |tool_use: &str, prompt: &str| {
        with(
            subagent_started(task, tool_use),
            json!({ "uuid": format!("started-{tool_use}"), "prompt": prompt, "spawn_depth": 1 }),
        )
    };
    let task_ended = || ended(task, initial, "Initial result.");
    for arrival in ["root result", "resume", "completion"] {
        let workflow = Workflow::new().await;
        let harness = &workflow.harness;
        workflow.launch("start").await;
        if arrival != "completion" {
            harness.offer(task_started(initial, "Initial work.")).await;
        }
        harness
            .offer(result_frame("r-1", "Launched both tasks."))
            .await;
        workflow.settle_with(finished("completed")).await;
        assert_eq!(harness.continuations().len(), 1);
        if arrival == "completion" {
            harness.offer(task_started(initial, "Initial work.")).await;
        } else {
            harness.offer(task_ended()).await;
        }
        if arrival == "root result" {
            harness.offer(init("init-1")).await;
        }
        let turn = with(
            harness.turn("replay", 2, "Continue."),
            json!({ "message": { "createdBy": "agent", "creationSource": "provider" } }),
        );
        let live = async {
            if arrival == "completion" {
                harness.offer(task_ended()).await;
                return;
            }
            harness
                .offer(notified(result_frame("r-2", "Native wake turn finished.")))
                .await;
            if arrival == "resume" {
                harness.offer(init("init-2")).await;
                harness
                    .offer(task_started(resumed, "Latest live resume."))
                    .await;
            }
        };
        let (replayed, ()) = tokio::join!(harness.start(turn), live);
        replayed.unwrap();
        harness.advance(2).await;
        if arrival == "resume" {
            assert_eq!(harness.terminals().len(), 2);
            assert_eq!(harness.continuations().len(), 2);
            harness.continue_turn("replay-resume", 3).await;
        }
        if arrival != "root result" {
            harness
                .offer(result_frame("r-3", "Workflow answer delivered."))
                .await;
        }
        let latest = workflow.updates(|id| id == task).pop().unwrap();
        if arrival == "resume" {
            assert_eq!(harness.terminals().len(), 3);
            assert_eq!(latest["status"], "running");
            assert_eq!(latest["prompt"], "Latest live resume.");
            assert_eq!(latest["result"], Value::Null);
            assert!(harness.has_background_work().await);
        } else {
            assert_eq!(harness.terminals().len(), 2);
            assert_eq!(latest["status"], "completed");
            assert_eq!(latest["result"], "Initial result.");
            assert!(!harness.has_background_work().await);
            assert_eq!(harness.continuations().len(), 1);
            harness.user_turn("replay-next", 3, "Next task.").await;
        }
    }
}

// 25244: "preserves buffered workflow outcomes when interrupted during replay"
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_replay_keeps_the_buffered_outcomes() {
    let other = json!({
        "uuid": "wf-other",
        "task_id": "task-workflow-buffered-completion",
        "tool_use_id": "toolu-workflow-buffered-completion",
    });
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    workflow.launch("start").await;
    harness.offer(with(started(), other.clone())).await;
    harness
        .offer(with(both("wf-2", "start"), other.clone()))
        .await;
    harness
        .offer(result_frame("r-1", "Launched both workflows."))
        .await;
    workflow.settle_with(finished("completed")).await;
    assert_eq!(harness.continuations().len(), 1);
    harness.offer(with(finished("completed"), other)).await;
    let turn = with(
        harness.turn("replay", 2, "Continue."),
        json!({ "message": { "createdBy": "agent", "creationSource": "provider" } }),
    );
    let (replayed, _) = tokio::join!(harness.start(turn), harness.interrupt("replay", false));
    replayed.unwrap();
    harness.advance(2).await;
    let latest = workflow
        .updates(|id| id == "task-workflow-buffered-completion")
        .pop()
        .unwrap();
    assert_eq!(latest["status"], "completed");
    assert_eq!(latest["result"], "Workflow finished.");
}

// 25365: "stops the run's live workflow after root result %s, continuation=%s, pending Stop=%s"
#[tokio::test(start_paused = true)]
async fn a_failed_root_turn_stops_its_workflow() {
    for (reason, continuation, pending_stop) in [
        ("api_error", false, false),
        ("aborted_streaming", false, false),
        ("api_error", true, false),
        ("api_error", false, true),
        ("aborted_streaming", false, true),
    ] {
        let workflow = Workflow::new().await;
        let harness = &workflow.harness;
        workflow.launch("start").await;
        let stopping = async { !pending_stop || !workflow.stop_subagent().await };
        let ending = async {
            harness.settle().await;
            if continuation {
                harness.offer(result_frame("r-1", "Launched.")).await;
                assert_eq!(harness.terminals().len(), 1);
                let again = json!({ "uuid": "wf-started-again" });
                harness.offer(with(started(), again)).await;
            }
            workflow.settle_with(root_ended(reason)).await;
            if continuation {
                harness.continue_turn("failure-wake", 2).await;
                harness.advance(1).await;
            }
            let terminal = harness.terminals().pop().unwrap();
            let expected = if reason == "api_error" {
                "failed"
            } else {
                "interrupted"
            };
            assert_eq!(terminal["status"], expected);
            assert_eq!(terminal["threadDisposition"], "reusable");
            let stops = if pending_stop { 2 } else { 1 };
            assert_eq!(workflow.stopped_tasks(), vec![TASK; stops]);
        };
        let (refused, ()) = tokio::join!(stopping, ending);
        assert!(refused);
        if pending_stop {
            assert!(!workflow.stop_subagent().await);
        }
        assert!(!harness.has_background_work().await);
        let settled = if reason == "api_error" {
            "failed"
        } else {
            "cancelled"
        };
        assert_eq!(workflow.statuses(), [settled, settled, settled]);
    }
}

fn answer_line(uuid: &str, id: &str, text: &str) -> String {
    let line = json!({
        "type": "assistant",
        "uuid": uuid,
        "message": {
            "role": "assistant",
            "stop_reason": "end_turn",
            "id": id,
            "content": [{ "type": "text", "text": text }],
        },
    });
    format!("{line}\n")
}

// 25474: "clears workflow member metadata only after a successful transcript read"
#[tokio::test(start_paused = true)]
async fn only_a_read_transcript_clears_a_members_metadata() {
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    let shown = || workflow.coordinator()["workflow"]["agents"][0].clone();
    for frame in [
        call(),
        started(),
        workflow.launch_ack(),
        both("wf-1", "done"),
    ] {
        harness.offer(frame).await;
    }
    assert_eq!(shown()["effort"], "xhigh");
    assert_eq!(shown()["speed"], "standard");
    let path = workflow.transcript("a1");
    let saved = path.with_extension("saved");
    std::fs::rename(&path, &saved).unwrap();
    let labelled =
        |uuid: &str, label: &str| snapshot(uuid, "done", "done", json!({ "label": label }));
    workflow
        .settle_with(labelled("wf-2", "alpha:unreadable"))
        .await;
    assert_eq!(shown()["label"], "alpha:unreadable");
    assert_eq!(shown()["effort"], "xhigh");
    assert_eq!(shown()["speed"], "standard");
    std::fs::rename(&saved, &path).unwrap();
    workflow.append(&answer_line(
        "wf-metadata-cleared",
        "msg_new",
        "New answer without metadata",
    ));
    workflow
        .settle_with(labelled("wf-3", "alpha:new-response"))
        .await;
    assert_eq!(shown()["label"], "alpha:new-response");
    harness.offer(result_frame("r-1", "Done.")).await;
    let member = shown();
    assert_eq!(member.get("effort"), None);
    assert_eq!(member.get("speed"), None);
    let mut answers = workflow.messages(&member["childThreadId"]);
    answers.retain(|message| message["role"] == "assistant");
    let answers: Vec<&Value> = answers.iter().map(|message| &message["text"]).collect();
    assert_eq!(
        answers,
        ["A1 from the transcript", "New answer without metadata"]
    );
}

// 25567: "answers settled workflow members from a transcript, or the snapshot excerpt"
#[tokio::test(start_paused = true)]
async fn answers_members_from_their_transcript_or_the_excerpt() {
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    workflow.launch("start").await;
    let (first, second) = (workflow.child(1), workflow.child(2));
    harness
        .offer(result_frame("r-1", "Launched the workflow."))
        .await;
    harness.user_turn("unrelated", 2, "Do another task.").await;
    harness.offer(root_ended("api_error")).await;
    assert_eq!(harness.terminals().len(), 2);
    assert_eq!(workflow.statuses(), ["running", "running", "running"]);

    let done_at = iso_from_epoch_ms(harness.now());
    harness.offer(both("wf-2", "done")).await;
    let coordinator = workflow.coordinator();
    let agents = &coordinator["workflow"]["agents"];
    assert_eq!(agents[0]["state"], "completed");
    assert_eq!(agents[1]["state"], "completed");
    assert_eq!(agents[0]["effort"], "xhigh");
    assert_eq!(agents[0]["speed"], "standard");
    assert_eq!(agents[1].get("effort"), None);
    assert_eq!(agents[1].get("speed"), None);
    assert_eq!(workflow.member(1)["status"], "completed");
    assert_eq!(workflow.member(2)["status"], "completed");
    assert_eq!(workflow.member(1)["completedAt"], done_at);
    assert_eq!(
        workflow.texts(&first),
        ["Reply with exactly: A1", "A1 from the transcript"]
    );
    assert_eq!(
        workflow.texts(&second),
        [
            "Reply with exactly: A2",
            "Partial answer from workflow progress:\n\nA2 excerpt",
        ]
    );

    let coordinators = workflow.updates(|id| id == TASK).len();
    let members = workflow.members(2).len();
    workflow.append(&answer_line("wf-line-4", "msg_a1", "A1 continued"));
    harness.offer(both("wf-3", "done")).await;
    assert!(workflow.updates(|id| id == TASK).len() > coordinators);
    assert_eq!(workflow.texts(&first).pop().unwrap(), "A1 continued");
    assert_eq!(workflow.members(2).len(), members);
    assert_eq!(workflow.texts(&second).len(), 2);
    assert_eq!(
        workflow.answers(&first),
        ["A1 from the transcript", "A1 continued"]
    );

    let late = answer_line("wf-line-5", "msg_a2", "A2 from the transcript");
    std::fs::write(workflow.transcript("a2"), late).unwrap();
    harness.offer(both("wf-4", "done")).await;
    assert_eq!(workflow.members(2).len(), members);
    assert_eq!(
        workflow.texts(&second)[2..],
        [json!("A2 from the transcript")]
    );

    let previous = workflow.member(1)["startedAt"].clone();
    harness.advance(1).await;
    let rewritten = answer_line("wf-line-6", "msg_first", "First answer")
        + &answer_line("wf-line-7", "msg_second", "Second answer");
    std::fs::write(workflow.transcript("a1"), rewritten).unwrap();
    let retried = json!({
        "attempt": 2, "startedAt": 1000, "durationMs": 500, "lastProgressAt": 4432,
    });
    harness
        .offer(snapshot("wf-5", "done", "done", retried))
        .await;
    let answers = workflow.answers(&first);
    assert_eq!(
        answers[answers.len() - 2..],
        ["First answer", "Second answer"]
    );
    let member = workflow.member(1);
    assert_eq!(member["completedAt"], iso_from_epoch_ms(4432));
    assert_ne!(member["startedAt"], previous);
    let coordinator = workflow.coordinator();
    let agent = &coordinator["workflow"]["agents"][0];
    assert_eq!(agent.get("effort"), None);
    assert_eq!(agent.get("speed"), None);

    let attempt = |uuid: &str, state: &str, attempt: u64| {
        snapshot(uuid, state, state, json!({ "attempt": attempt }))
    };
    harness.offer(attempt("wf-6", "start", 3)).await;
    assert_eq!(workflow.member(1)["status"], "running");
    assert_eq!(workflow.member(1)["completedAt"], Value::Null);
    harness.offer(attempt("wf-7", "start", 3)).await;
    let retry = answer_line("wf-line-8", "msg_retry", "A1 retry answer");
    std::fs::write(workflow.transcript("a1"), retry).unwrap();
    harness.offer(attempt("wf-8", "done", 3)).await;
    assert_eq!(workflow.texts(&first).pop().unwrap(), "A1 retry answer");
    assert_eq!(workflow.answers(&first).pop().unwrap(), "A1 retry answer");

    std::fs::remove_file(workflow.transcript("a1")).unwrap();
    harness.offer(attempt("wf-9", "start", 4)).await;
    assert_eq!(
        workflow.coordinator()["workflow"]["agents"][0]["attempt"],
        4
    );
    let answers = workflow.answers(&first);
    let empty = json!({ "attempt": 4, "resultPreview": null });
    harness
        .offer(snapshot("wf-10", "done", "done", empty))
        .await;
    assert_eq!(workflow.member(1)["status"], "completed");
    // An attempt with no transcript and no excerpt adds nothing.
    assert_eq!(workflow.answers(&first), answers);
}

fn line(entry: Value) -> String {
    let base = json!({
        "isSidechain": true, "agentId": "a1", "timestamp": "2026-10-17T05:08:07.524Z",
    });
    format!("{}\n", with(base, entry))
}

fn member_says(uuid: &str, id: &str, block: Value) -> String {
    line(json!({
        "type": "assistant",
        "uuid": uuid,
        "message": {
            "model": "claude-opus-5-5",
            "id": id,
            "type": "message",
            "role": "assistant",
            "content": [block],
        },
    }))
}

fn member_runs(uuid: &str, tool_use: &str, command: &str) -> String {
    let input = json!({ "command": command });
    let block = json!({ "type": "tool_use", "id": tool_use, "name": "Bash", "input": input });
    member_says(uuid, &format!("msg_{uuid}"), block)
}

fn member_result(uuid: &str, tool_use: &str, output: &str, more: Value) -> String {
    let block = json!({ "tool_use_id": tool_use, "type": "tool_result", "content": output });
    line(with(
        json!({
            "type": "user",
            "uuid": uuid,
            "message": { "role": "user", "content": [block] },
        }),
        more,
    ))
}

fn member_transcript() -> String {
    let thinking = json!({
        "type": "thinking", "thinking": "List the files first.", "signature": "sig",
    });
    [
        line(json!({
            "type": "user",
            "uuid": "line-prompt",
            "message": { "role": "user", "content": "Reply with exactly: A1" },
        })),
        line(json!({
            "type": "attachment",
            "uuid": "line-attachment",
            "attachment": { "type": "skill_listing", "content": "- adhd" },
        })),
        line(json!({
            "type": "user",
            "uuid": "line-meta",
            "isMeta": true,
            "message": {
                "role": "user",
                "content": "<system-reminder>context</system-reminder>",
            },
        })),
        member_says("line-thinking", "msg_a1", thinking),
        member_runs("line-bash", "toolu_a1_ls", "ls"),
        member_result("line-ls-result", "toolu_a1_ls", "README.md", json!({})),
        member_says(
            "line-reply",
            "msg_a1_reply",
            json!({ "type": "text", "text": "A1 found README.md" }),
        ),
    ]
    .concat()
}

const SHOWN_TRANSCRIPT: [&str; 4] = [
    "user_message",
    "reasoning: List the files first.",
    "command completed: README.md",
    "assistant_message",
];

// 25881: "streams a running workflow member's conversation from its transcript". The byte offsets
// Node's read observer reports are covered by the transcript reader's own tests.
#[tokio::test(start_paused = true)]
async fn streams_a_running_members_transcript() {
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    std::fs::write(workflow.transcript("a1"), member_transcript()).unwrap();
    workflow.launch("start").await;
    let thread = workflow.child(1);
    let texts = ["Reply with exactly: A1", "A1 found README.md"];
    assert_eq!(workflow.shown_items(&thread), SHOWN_TRANSCRIPT);
    assert_eq!(workflow.texts(&thread), texts);

    let before = workflow.item_updates(&thread).len();
    let added = || -> Vec<String> {
        let updates = workflow.item_updates(&thread);
        updates[before..].iter().map(describe).collect()
    };
    let result = member_result("line-cat-result", "toolu_a1_cat", "hello", json!({}));
    let (half, rest) = result.split_at(40);
    workflow.append(&(member_runs("line-more", "toolu_a1_cat", "cat README.md") + half));
    harness.offer(both("wf-2", "start")).await;
    // Only the new line is shown; the half-written one waits.
    assert_eq!(added(), ["command running: "]);
    workflow.append(rest);
    harness.offer(both("wf-3", "start")).await;
    assert_eq!(added(), ["command running: ", "command completed: hello"]);
    harness.offer(both("wf-4", "start")).await;
    assert_eq!(added().len(), 2);

    workflow.settle_with(both("wf-5", "done")).await;
    assert_eq!(workflow.member(1)["status"], "completed");
    // The settled member adds no second copy of its answer.
    assert_eq!(workflow.texts(&thread), texts);
    assert_eq!(harness.finish("r-1").await, "completed");
}

// 26001: "interrupts the open tool calls of a workflow member that failed"
#[tokio::test(start_paused = true)]
async fn a_failed_members_open_calls_are_interrupted() {
    let workflow = Workflow::new().await;
    let running = member_runs("line-bash", "toolu_a1_ls", "ls");
    std::fs::write(workflow.transcript("a1"), running).unwrap();
    workflow.launch("start").await;
    let thread = workflow.child(1);
    assert_eq!(
        workflow.shown_items(&thread),
        ["user_message", "command running: "]
    );
    workflow.settle_with(finished("failed")).await;
    assert_eq!(workflow.member(1)["status"], "failed");
    assert_eq!(
        workflow.shown_items(&thread),
        ["user_message", "command interrupted: "]
    );
}

// 26051: "shows a workflow member's tool as stopped when Stop cancels the workflow"
#[tokio::test(start_paused = true)]
async fn a_stop_shows_a_members_call_as_stopped() {
    let workflow = Workflow::new().await;
    let harness = &workflow.harness;
    let running = member_runs("line-bash", "toolu_a1_ping", "ping");
    std::fs::write(workflow.transcript("a1"), running).unwrap();
    workflow.launch("start").await;
    let thread = workflow.child(1);
    let at = |seconds: i64| iso_from_epoch_ms(harness.now() + seconds * 1000);
    let failed = |uuid: &str, tool_use: &str, output: &str, more: Value| {
        let is_error = json!([{
            "tool_use_id": tool_use,
            "type": "tool_result",
            "content": output,
            "is_error": true,
        }]);
        let more = with(more, json!({ "message": { "content": is_error } }));
        member_result(uuid, tool_use, output, more)
    };
    let denied = |timestamp: String| {
        json!({
            "toolUseResult": "User rejected tool use",
            "toolDenialKind": "user-rejected",
            "timestamp": timestamp,
        })
    };
    workflow.append(&failed(
        "line-ping",
        "toolu_a1_ping",
        "Exit code 1",
        json!({}),
    ));
    harness.offer(both("wf-2", "start")).await;
    // A declined approval written before Stop but first read after it stays a failure.
    let declined = failed(
        "line-rm-declined",
        "toolu_a1_rm",
        "Declined",
        denied(at(-3600)),
    );
    workflow.append(
        &(member_runs("line-rm", "toolu_a1_rm", "rm")
            + &declined
            + &member_runs("line-sleep", "toolu_a1_sleep", "sleep")),
    );
    assert!(workflow.stop(TASK).await);
    // Claude writes the Stop rejection while the member still reads as running, then reports it
    // as an error.
    workflow.append(&failed(
        "line-sleep-stopped",
        "toolu_a1_sleep",
        "Rejected",
        denied(at(1)),
    ));
    harness.offer(both("wf-3", "start")).await;
    // Claude's last progress tick for a member blocked in one tool predates the Stop.
    let blocked = json!({ "lastProgressAt": harness.now() - 60_000 });
    harness
        .offer(snapshot("wf-4", "error", "error", blocked))
        .await;
    workflow.settle_with(finished("stopped")).await;
    assert_eq!(workflow.member(1)["status"], "cancelled");
    assert_eq!(
        workflow.shown_items(&thread),
        [
            "user_message",
            "command failed: Exit code 1",
            "command failed: Declined",
            "command interrupted: Rejected",
        ]
    );
}

// 26160: "keeps genuine member failures failed around a workflow Stop"
#[tokio::test(start_paused = true)]
async fn a_stop_keeps_genuine_failures() {
    let stops = AtomicUsize::new(0);
    let workflow = Workflow::with(Options {
        answer: Arc::new(move |request| {
            if request["subtype"] == "stop_task" && stops.fetch_add(1, Ordering::Relaxed) == 0 {
                Reply::Failure("rejected")
            } else {
                Reply::Success(json!({}))
            }
        }),
        ..Options::default()
    })
    .await;
    let harness = &workflow.harness;
    workflow.launch("start").await;
    harness
        .offer(snapshot("wf-2", "error", "start", json!({})))
        .await;
    assert_eq!(workflow.member(1)["status"], "failed");
    assert!(!workflow.stop(TASK).await);
    harness.offer(both("wf-3", "error")).await;
    assert_eq!(workflow.member(2)["status"], "failed");
    assert!(workflow.stop(TASK).await);
    harness.offer(both("wf-4", "error")).await;
    assert_eq!(workflow.member(1)["status"], "failed");
    assert_eq!(workflow.member(2)["status"], "failed");
}

// 26230: "reads a settled workflow member's transcript to its end past the read cap"
#[tokio::test(start_paused = true)]
async fn reads_a_settled_members_whole_transcript() {
    let workflow = Workflow::new().await;
    // Exceeds the launch and settle reads combined, at 512 KB each.
    let filler = "x".repeat(16 * 1024);
    let mut transcript: String = (0..80)
        .map(|index| {
            let text = json!({ "type": "text", "text": format!("{index} {filler}") });
            member_says(&format!("early-{index}"), &format!("msg_{index}"), text)
        })
        .collect();
    let answer = json!({ "type": "text", "text": "FINAL ANSWER" });
    transcript += &member_says("line-final", "msg_final", answer);
    std::fs::write(workflow.transcript("a1"), transcript).unwrap();
    workflow.launch("start").await;
    workflow.settle_with(finished("completed")).await;
    let answers = workflow.answers(&workflow.child(1));
    assert_eq!(answers.len(), 81);
    assert_eq!(answers[80], "FINAL ANSWER");
}

// 26284: "re-reads a workflow member's transcript after a restart without new items"
#[tokio::test(start_paused = true)]
async fn a_restart_reads_the_same_items_again() {
    let mut runs = Vec::new();
    for _ in 0..2 {
        let workflow = Workflow::new().await;
        std::fs::write(workflow.transcript("a1"), member_transcript()).unwrap();
        workflow.launch("start").await;
        assert_eq!(workflow.harness.finish("r-1").await, "completed");
        let thread = workflow.child(1);
        assert_eq!(workflow.shown_items(&thread), SHOWN_TRANSCRIPT);
        let ids: Vec<Value> = latest(workflow.item_updates(&thread))
            .iter()
            .map(|item| item["id"].clone())
            .collect();
        runs.push(ids);
    }
    assert!(runs[0].len() >= 4);
    assert_eq!(runs[0], runs[1]);
}
