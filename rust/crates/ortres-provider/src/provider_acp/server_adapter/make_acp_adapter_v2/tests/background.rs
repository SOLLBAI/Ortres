//! Work that outlives its prompt: subagents, background tasks and the runs their output starts.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpBackgroundToolMutation, AcpRead,
};
use crate::provider_acp::server_adapter::node_status::acp_post_settle_wake_evidence;
use crate::provider_acp::server_adapter::{
    AcpBackgroundTaskMutation, AcpBackgroundTaskStatus, AcpCallback,
};
use crate::provider_core::server_provider_continuation_requests::{
    DispatchExit, ProviderContinuationRequest,
};
use crate::xai_tool_calls::normalize_xai_acp_tool_call_state;

type Offers = Arc<Mutex<Vec<ProviderContinuationRequest>>>;
type Mutate = Arc<Mutex<Option<AcpCallback<AcpBackgroundTaskMutation>>>>;

pub(super) fn turn_id(ordinal: u64) -> String {
    format!("turn:provider-instance:instance:mock-session-1:turn:{ordinal}")
}

pub(super) fn collects(offers: &Offers) -> AcpCallback<ProviderContinuationRequest> {
    let offers = Arc::clone(offers);
    Arc::new(move |request| {
        lock(&offers).push(request);
        Box::pin(std::future::ready(()))
    })
}

pub(super) fn continues(flavor: &mut AcpSessionFlavor) {
    flavor.enable_post_settle_continuation = Some(AcpNegotiatedFlag::Fixed(true));
}

impl Open {
    pub(super) async fn has_background_work(&self) -> bool {
        let pending = self.runtime.has_pending_background_work();
        soon(pending.expect("the runtime tells its background work")).await
    }

    /// The events already sent, without waiting for more.
    pub(super) async fn sent_events(&mut self) -> Vec<Value> {
        settle().await;
        let mut seen = Vec::new();
        while let Some(Some(event)) = self.events.next().now_or_never() {
            seen.push(serde_json::to_value(event.unwrap()).unwrap());
        }
        seen
    }

    /// The run a continuation request starts.
    async fn start_continuation(&self, ordinal: u64) {
        let mut input = self.turn_json(ordinal);
        input["message"]["createdBy"] = json!("agent");
        input["message"]["creationSource"] = json!("provider");
        input["message"]["text"] = json!("Background task completed.");
        self.start_json(input).await;
    }

    async fn through_terminal(&mut self) -> Vec<Value> {
        self.until(|event| event["type"] == "turn.terminal").await
    }
}

fn completed_subagents(events: &[Value]) -> usize {
    subagent_items(events)
        .iter()
        .filter(|item| item["status"] == "completed")
        .count()
}

fn says(events: &[Value], text: &str) -> bool {
    events.iter().any(|event| {
        event["type"] == "message.updated"
            && event["message"]["role"] == "assistant"
            && event["message"]["text"]
                .as_str()
                .is_some_and(|shown| shown.contains(text))
    })
}

struct Interrupted {
    /// Keeps the state folder.
    _harness: Harness,
    open: Open,
    /// From now on the agent reports its subagent as finished.
    completes: Arc<AtomicBool>,
    offers: Offers,
    subagent: Value,
}

/// A turn stopped after its prompt ended, while its subagent still runs.
async fn interrupted_with_a_subagent(continuation: bool) -> Interrupted {
    let completes = Arc::new(AtomicBool::new(false));
    let (phase, offers) = (Arc::clone(&completes), Offers::default());
    let settled = AcpDeferred::new();
    let harness = adapter_with(
        |flavor| {
            flavor.defer_finalize_for_background_work = Some(AcpNegotiatedFlag::Fixed(true));
            if continuation {
                continues(flavor);
            }
            flavor.extract_subagent_update = Some(Arc::new(move |tool| {
                let update = if phase.load(Ordering::SeqCst) {
                    AcpAdapterV2SubagentUpdate {
                        prompt: String::new(),
                        title: None,
                        ..subagent_update(
                            "task-generic-1",
                            AcpSubagentUpdateStatus::Completed,
                            Some("SUB_DONE"),
                        )
                    }
                } else {
                    subagent_update("task-generic-1", AcpSubagentUpdateStatus::Running, None)
                };
                (tool.tool_call_id == "tool-call-generic-1").then_some(AcpAdapterV2SubagentUpdate {
                    suppress_normal_tool: false,
                    ..update
                })
            }));
        },
        |native, _| {
            for _ in 0..3 {
                play(native, generic_tool());
            }
        },
        |options| {
            options.continuation_requests = continuation.then(|| collects(&offers));
            options.test_hooks = Some(AcpAdapterV2TestHooks {
                after_prompt_settled_with_background_work: Some(signal(&settled)),
                ..AcpAdapterV2TestHooks::default()
            });
        },
    )
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    soon(settled.wait()).await;
    soon(
        open.runtime
            .interrupt_turn(open.interrupt(FIRST_TURN, false)),
    )
    .await
    .unwrap();
    let events = open.through_terminal().await;
    assert_eq!(events.last().unwrap()["status"], "interrupted");
    let subagent = subagent_items(&events).pop().unwrap();
    Interrupted {
        _harness: harness,
        open,
        completes,
        offers,
        subagent,
    }
}

// 9347
#[tokio::test]
async fn carries_a_live_subagent_across_an_interrupt_so_the_next_turn_can_complete_it() {
    let mut stopped = interrupted_with_a_subagent(false).await;
    stopped.completes.store(true, Ordering::SeqCst);
    let open = &mut stopped.open;
    open.start(2).await;
    open.advance(Duration::from_secs(3)).await;
    let events = open.through_terminal().await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    let carried = subagent_items(&events)
        .into_iter()
        .rfind(|item| item["id"] == stopped.subagent["id"])
        .unwrap();
    assert_eq!(carried["status"], "completed");
}

// 9693
#[tokio::test]
async fn a_session_load_replay_leaves_no_background_work_pending() {
    let harness = adapter_with(
        |flavor| {
            continues(flavor);
            flavor.normalize_tool_call = Some(Arc::new(normalize_xai_acp_tool_call_state));
        },
        |_, _| {},
        |options| options.continuation_requests = Some(collects(&Offers::default())),
    )
    .await;
    let open = harness.open(None).await;
    assert!(!open.has_background_work().await);
    // A large session/load replays its tail after the session is active.
    for update in [
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "old reply from history" },
        }),
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "replayed-tool-1",
            "title": "run_command",
            "kind": "execute",
            "status": "completed",
            "rawInput": { "command": "echo old" },
        }),
    ] {
        let mut replayed = in_session(update);
        replayed["_meta"] = json!({ "isReplay": true });
        open.emit_update(replayed).await;
    }
    settle().await;
    assert!(!open.has_background_work().await);
    let snapshot = open
        .runtime
        .read_thread_snapshot(ProviderAdapterV2ReadThreadSnapshotInput {
            provider_thread: open.thread.clone(),
        })
        .await
        .unwrap();
    let texts: Vec<_> = snapshot
        .messages
        .iter()
        .map(|message| &message["text"])
        .collect();
    assert_eq!(texts, ["old reply from history"]);
}

// 10020
#[tokio::test]
async fn a_user_turn_shows_a_waiting_terminal_but_leaves_wake_traffic_for_its_continuation() {
    const WAKE: &str = "BUFFERED_WAKE_AFTER_USER_ATTACH";
    let mut stopped = interrupted_with_a_subagent(true).await;
    let (open, offers) = (&mut stopped.open, &stopped.offers);
    assert!(open.has_background_work().await);

    let mut detached = open.thread.clone();
    detached["nativeThreadRef"] = Value::Null;
    let refused = soon(open.runtime.ensure_thread(ensure(Some(detached), true))).await;
    assert!(matches!(
        refused,
        Err(ProviderAdapterV2Error::EnsureThread { .. })
    ));
    let preserved = soon(open.runtime.ensure_thread(ensure(None, false)))
        .await
        .unwrap();
    assert_eq!(native_id(&preserved), native_id(&open.thread));
    assert!(open.has_background_work().await);

    stopped.completes.store(true, Ordering::SeqCst);
    open.emit_update(in_session(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "tool-call-generic-1",
        "title": "background subagent",
        "kind": "other",
        "status": "completed",
        "rawOutput": { "content": "SUB_DONE" },
    })))
    .await;
    open.emit_update(message(WAKE)).await;
    // The end of an interrupted run's subagent waits for a turn that shows it.
    assert_eq!(completed_subagents(&open.sent_events().await), 0);
    assert_eq!(lock(offers).len(), 1);
    assert!(open.has_background_work().await);

    let mut input = open.turn_json(2);
    input["message"]["text"] = json!("What finished while the prior turn was settling?");
    open.start_json(input).await;
    open.advance(Duration::from_secs(3)).await;
    let events = open.through_terminal().await;
    let ended = events.last().unwrap();
    assert_eq!(ended["providerTurnId"], turn_id(2));
    assert_eq!(ended["status"], "completed");
    assert_eq!(completed_subagents(&events), 1);
    assert!(!says(&events, WAKE));
    assert!(open.has_background_work().await);

    open.start_continuation(3).await;
    open.advance(Duration::from_secs(3)).await;
    let events = open.through_terminal().await;
    let ended = events.last().unwrap();
    assert_eq!(ended["providerTurnId"], turn_id(3));
    assert_eq!(ended["status"], "completed");
    assert!(says(&events, WAKE));
    assert!(!open.has_background_work().await);
}

fn monitor(kind: &str, tool_call_id: &str, status: &str) -> Value {
    let mut update = json!({
        "sessionUpdate": kind,
        "toolCallId": tool_call_id,
        "status": status,
    });
    if status == "pending" {
        update["title"] = json!("Monitor: mock background task");
        update["kind"] = json!("execute");
        update["rawInput"] = json!({});
    }
    in_session(update)
}

/// The agent asks for the output of `task_id`.
fn asks(kind: &str, tool_call_id: &str, task_id: &str) -> Value {
    in_session(json!({
        "sessionUpdate": kind,
        "toolCallId": tool_call_id,
        "title": "get_command_or_subagent_output",
        "kind": "other",
        "status": "pending",
        "rawInput": { "task_id": task_id },
    }))
}

fn fetched(tool_call_id: &str, output: &str) -> Value {
    in_session(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": tool_call_id,
        "title": "get_command_or_subagent_output",
        "kind": "other",
        "status": "completed",
        "rawOutput": { "output": output },
    }))
}

/// `fetches` pairs the tool that polls a task with the task.
fn polls_tasks(flavor: &mut AcpSessionFlavor, fetches: &'static [(&str, &str)]) {
    flavor.extract_background_task_completion = Some(Arc::new(move |tool| {
        let done = tool.status == Some(AcpToolCallStatus::Completed);
        fetches
            .iter()
            .filter(|(fetch, _)| *fetch == tool.tool_call_id)
            .map(|(_, task_id)| AcpBackgroundToolMutation {
                task_id: (*task_id).to_owned(),
                status: if done {
                    AcpBackgroundTaskStatus::Completed
                } else {
                    AcpBackgroundTaskStatus::Running
                },
                append_output: if done { "MONITOR_LISTING_TOKEN" } else { "" }.to_owned(),
            })
            .collect()
    }));
}

fn names_tasks(flavor: &mut AcpSessionFlavor, monitors: &'static [(&str, &str)]) {
    flavor.extract_background_task_id = Some(Arc::new(move |tool| {
        monitors
            .iter()
            .find(|(monitor, _)| *monitor == tool.tool_call_id)
            .map(|(_, task_id)| (*task_id).to_owned())
    }));
}

/// Reads `Monitor "task" ended` for the tasks of `monitors`.
fn ended_tasks(monitors: &[(&str, &str)], text: &str) -> Vec<AcpBackgroundToolMutation> {
    monitors
        .iter()
        .filter(|(_, task_id)| text.contains(&format!("Monitor \"{task_id}\" ended")))
        .map(|(_, task_id)| AcpBackgroundToolMutation {
            task_id: (*task_id).to_owned(),
            status: AcpBackgroundTaskStatus::Completed,
            append_output: String::new(),
        })
        .collect()
}

// 10675
#[tokio::test]
async fn a_late_report_of_a_task_handled_in_its_turn_leaves_no_background_work_pending() {
    let offers = Offers::default();
    let harness = adapter_with(
        |flavor| {
            continues(flavor);
            names_tasks(flavor, &[("tool-call-monitor-1", "task-monitor-1")]);
            polls_tasks(flavor, &[("tool-call-fetch-1", "task-monitor-1")]);
        },
        |native, _| {
            play(
                native,
                ScriptedPrompt {
                    updates: vec![
                        monitor("tool_call_update", "tool-call-monitor-1", "pending"),
                        monitor("tool_call_update", "tool-call-monitor-1", "in_progress"),
                        asks("tool_call_update", "tool-call-fetch-1", "task-monitor-1"),
                        fetched("tool-call-fetch-1", "MONITOR_LISTING_TOKEN"),
                        message("Monitor listing ready in-turn."),
                    ],
                    ..answer(ended())
                },
            );
        },
        |options| options.continuation_requests = Some(collects(&offers)),
    )
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    assert_eq!(open.terminal().await["status"], "completed");
    open.emit_update(fetched("tool-call-fetch-1", "MONITOR_LISTING_TOKEN_LATE"))
        .await;
    settle().await;
    assert_eq!(lock(&offers).len(), 0);
    assert!(!open.has_background_work().await);
}

// 10814
#[tokio::test]
async fn keeps_a_buffered_continuation_current_when_a_user_turn_starts_before_its_dispatch() {
    const WAKE: &str = "BUFFERED_WAKE_QUEUED_AFTER_USER";
    let (offers, release) = (Offers::default(), AcpDeferred::new());
    let gate = release.clone();
    let harness = adapter_with(
        |flavor| {
            continues(flavor);
            flavor.defer_finalize_for_background_work = Some(AcpNegotiatedFlag::Fixed(true));
        },
        move |native, _| {
            play(native, answer(ended()));
            play(
                native,
                ScriptedPrompt {
                    gate: Some(gate.clone()),
                    ..answer(ended())
                },
            );
        },
        |options| options.continuation_requests = Some(collects(&offers)),
    )
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    assert_eq!(open.terminal().await["status"], "completed");
    open.emit_update(message(WAKE)).await;
    assert_eq!(lock(&offers).len(), 1);
    let dispatch = lock(&offers)[0].dispatch_if_current.clone().unwrap();

    open.start(2).await;
    settle().await;
    assert_eq!(open.agents.prompts().len(), 2);
    let dispatched = Arc::new(AtomicBool::new(false));
    let ran = Arc::clone(&dispatched);
    let outcome: Option<DispatchExit> = soon(dispatch(Box::pin(async move {
        ran.store(true, Ordering::SeqCst);
        Ok(Value::Null)
    })))
    .await;
    assert!(outcome.is_some() && dispatched.load(Ordering::SeqCst));

    release.succeed(());
    let ended = open.terminal().await;
    assert_eq!(ended["providerTurnId"], turn_id(2));
    assert_eq!(ended["status"], "completed");
    assert!(open.has_background_work().await);

    open.start_continuation(3).await;
    open.advance(Duration::from_secs(3)).await;
    let events = open.through_terminal().await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    assert!(says(&events, WAKE));
    assert!(!open.has_background_work().await);
}

struct Monitored {
    /// Keeps the state folder.
    _harness: Harness,
    open: Open,
    offers: Offers,
    mutate: Mutate,
    /// Each ends the prompt of its turn.
    gates: Vec<AcpDeferred>,
}

impl Monitored {
    async fn report(&self, task_id: &str, status: AcpBackgroundTaskStatus) {
        let mutate = lock(&self.mutate).clone().unwrap();
        mutate(AcpBackgroundTaskMutation {
            session_id: "mock-session-1".to_owned(),
            task_id: task_id.to_owned(),
            status,
            output: None,
            report: None,
        })
        .await;
    }

    fn offered(&self) -> usize {
        lock(&self.offers).len()
    }
}

/// A session whose agent runs `monitors`, each a tool call and its task, in prompts that wait.
async fn monitored(
    monitors: &'static [(&str, &str)],
    configure: impl FnOnce(&mut AcpSessionFlavor),
) -> Monitored {
    let (offers, mutate) = (Offers::default(), Mutate::default());
    let gates = vec![AcpDeferred::new(), AcpDeferred::new()];
    let (captured, held) = (Arc::clone(&mutate), gates.clone());
    let harness = adapter_with(
        |flavor| {
            continues(flavor);
            names_tasks(flavor, monitors);
            flavor.extract_background_tool_mutation =
                Some(Arc::new(move |text| ended_tasks(monitors, text)));
            flavor.register_extensions = Some(Arc::new(move |context| {
                *lock(&captured) = Some(context.apply_background_task_mutation);
                Box::pin(std::future::ready(Ok(())))
            }));
            configure(flavor);
        },
        move |native, _| {
            for gate in &held {
                play(
                    native,
                    ScriptedPrompt {
                        gate: Some(gate.clone()),
                        ..answer(ended())
                    },
                );
            }
        },
        |options| options.continuation_requests = Some(collects(&offers)),
    )
    .await;
    let open = harness.open(None).await;
    open.start(1).await;
    settle().await;
    Monitored {
        _harness: harness,
        open,
        offers,
        mutate,
        gates,
    }
}

// 11013
#[tokio::test]
async fn staggered_completions_before_the_end_wait_for_native_wake_output() {
    const MONITORS: &[(&str, &str)] = &[
        ("tool-call-monitor-a", "task-monitor-a"),
        ("tool-call-monitor-b", "task-monitor-b"),
    ];
    for polled in [false, true] {
        let mut test = monitored(MONITORS, |_| {}).await;
        for (tool_call_id, _) in MONITORS {
            for (kind, status) in [
                ("tool_call", "pending"),
                ("tool_call_update", "in_progress"),
            ] {
                test.open
                    .emit_update(monitor(kind, tool_call_id, status))
                    .await;
            }
        }
        test.report("task-monitor-a", AcpBackgroundTaskStatus::Running)
            .await;
        test.report("task-monitor-b", AcpBackgroundTaskStatus::Running)
            .await;
        test.report("task-monitor-a", AcpBackgroundTaskStatus::Completed)
            .await;
        assert_eq!(test.offered(), 0);
        if polled {
            let done = monitor("tool_call_update", "tool-call-monitor-b", "completed");
            test.open.emit_update(done).await;
        }
        test.gates[0].succeed(());
        assert_eq!(test.open.terminal().await["status"], "completed");
        assert_eq!(test.offered(), 0);

        if !polled {
            let notice = in_session(json!({
                "sessionUpdate": "user_message_chunk",
                "content": {
                    "type": "text",
                    "text": "Monitor \"task-monitor-b\" ended: [monitor ended: exit 0]",
                },
            }));
            let extract: AcpRead<str, Vec<AcpBackgroundToolMutation>> =
                Arc::new(|text| ended_tasks(MONITORS, text));
            assert!(!acp_post_settle_wake_evidence(&notice, Some(&extract)));
            test.open.emit_update(notice).await;
            assert_eq!(test.offered(), 0);
        }
        assert!(test.open.has_background_work().await);
        test.open
            .emit_update(message("Both background tasks finished."))
            .await;
        assert_eq!(test.offered(), 1);
    }
}

// 11236
#[tokio::test]
async fn monitors_read_in_their_turn_never_open_a_wake_run() {
    let mut test = monitored(
        &[
            ("tool-call-monitor-1", "task-monitor-1"),
            ("tool-call-monitor-2", "task-monitor-2"),
        ],
        |flavor| {
            polls_tasks(
                flavor,
                &[
                    ("tool-call-fetch-1", "task-monitor-1"),
                    ("tool-call-fetch-2", "task-monitor-2"),
                ],
            );
        },
    )
    .await;
    for ordinal in [1_u64, 2] {
        if ordinal == 2 {
            test.open.start(2).await;
            settle().await;
        }
        let task_id = format!("task-monitor-{ordinal}");
        let monitor_id = format!("tool-call-monitor-{ordinal}");
        let fetch_id = format!("tool-call-fetch-{ordinal}");
        let open = &test.open;
        open.emit_update(monitor("tool_call", &monitor_id, "pending"))
            .await;
        open.emit_update(monitor("tool_call_update", &monitor_id, "in_progress"))
            .await;
        test.report(&task_id, AcpBackgroundTaskStatus::Running)
            .await;
        open.emit_update(asks("tool_call", &fetch_id, &task_id))
            .await;
        let listing = fetched(&fetch_id, "MONITOR_LISTING_TOKEN");
        open.emit_update(listing).await;
        open.emit_update(message("Monitor listing ready in-turn."))
            .await;
        test.report(&task_id, AcpBackgroundTaskStatus::Completed)
            .await;
        assert_eq!(test.offered(), 0);
        let index = usize::try_from(ordinal).unwrap() - 1;
        test.gates[index].succeed(());
        let ended = test.open.terminal().await;
        assert_eq!(ended["providerTurnId"], turn_id(ordinal));
        assert_eq!(ended["status"], "completed");

        if ordinal == 1 {
            // The agent acknowledges the notice of a run it already summarized.
            for (kind, text) in [
                (
                    "user_message_chunk",
                    "<monitor-event taskId=\"task-monitor-1\">Monitor \"task-monitor-1\" ended</monitor-event>",
                ),
                (
                    "agent_thought_chunk",
                    "That monitor event is the same run I already summarized.",
                ),
                (
                    "agent_message_chunk",
                    "That monitor event is the same run I already summarized above.",
                ),
            ] {
                let update = json!({
                    "sessionUpdate": kind,
                    "content": { "type": "text", "text": text },
                });
                test.open.emit_update(in_session(update)).await;
            }
            settle().await;
        }
        assert_eq!(test.offered(), 0);
        assert!(!test.open.has_background_work().await);
    }
}
