//! Background tasks, Monitors and scheduled wakeups: the cases of `ClaudeAdapterV2.test.ts` named
//! in each comment.

use ortres_shared::agent_awareness::background_work_holds_completion;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::test_harness::*;

pub(super) const TASK: &str = "bdqirlcyw";
pub(super) const TOOL_USE: &str = "toolu_01Rs6JNNf5SqHRxpq5DeJHrW";
const DESCRIPTION: &str = "Background sleep test";
pub(super) const SUMMARY: &str =
    r#"Background command "Background sleep test" completed (exit code 0)"#;

async fn started(text: &str) -> Harness {
    start_with(Options::default(), text).await
}

pub(super) fn task_started(
    task: &str,
    tool_use: &str,
    description: &str,
    backgrounded: bool,
) -> Value {
    system_frame(
        "task_started",
        &format!("started-{task}"),
        json!({
            "task_id": task,
            "tool_use_id": tool_use,
            "description": description,
            "is_backgrounded": backgrounded,
            "task_type": "local_bash",
        }),
    )
}

pub(super) fn build_started() -> Value {
    task_started(TASK, TOOL_USE, DESCRIPTION, true)
}

pub(super) fn build_notification() -> Value {
    system_frame(
        "task_notification",
        "build-ended",
        json!({
            "task_id": TASK,
            "tool_use_id": TOOL_USE,
            "status": "completed",
            "output_file": format!("/tmp/claude-replay/tasks/{TASK}.output"),
            "summary": SUMMARY,
        }),
    )
}

pub(super) fn roster_frame(uuid: &str, tasks: &[(&str, &str)]) -> Value {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|(task, description)| {
            json!({ "task_id": task, "task_type": "local_bash", "description": description })
        })
        .collect();
    system_frame("background_tasks_changed", uuid, json!({ "tasks": tasks }))
}

pub(super) fn init(uuid: &str) -> Value {
    system_frame("init", uuid, json!({}))
}

pub(super) fn notified(result: Value) -> Value {
    with(result, json!({ "origin": { "kind": "task-notification" } }))
}

/// The result of the empty turn Claude runs for a notification.
pub(super) fn empty_notified(uuid: &str) -> Value {
    let mut result = with(notified(result_frame(uuid, "")), json!({ "num_turns": 0 }));
    result.as_object_mut().unwrap().remove("terminal_reason");
    result
}

fn live_failure() -> Value {
    with(
        result_frame("live-failure", "API Error: 502 Bad Gateway"),
        json!({ "is_error": true, "api_error_status": 502, "terminal_reason": "api_error" }),
    )
}

pub(super) fn marks(tasks: &[Value]) -> Vec<(&str, bool)> {
    tasks
        .iter()
        .map(|task| (task["taskId"].as_str().unwrap(), task["awaited"] == true))
        .collect()
}

pub(super) async fn await_tasks(harness: &Harness, tasks: &[&str], awaited: bool) -> Vec<String> {
    let input = decode(json!({
        "providerThread": harness.thread,
        "taskIds": tasks,
        "awaited": awaited,
    }));
    let result = harness.session.await_background_tasks(input).unwrap().await;
    harness.settle().await;
    result.unwrap().matched
}

pub(super) fn schedule_wakeup(harness: &Harness, id: &str, seconds: Option<i64>) -> [Value; 2] {
    let input = match seconds {
        Some(seconds) => json!({ "delaySeconds": seconds, "prompt": "say WOKE", "reason": "wake" }),
        None => json!({ "stop": true }),
    };
    let scheduled_for = seconds.map_or(0, |seconds| harness.now() + seconds * 1_000);
    [
        tool_frame(id, "ScheduleWakeup", input),
        with(
            tool_result_frame(id, json!("Scheduled.")),
            json!({
                "tool_use_result": {
                    "scheduledFor": scheduled_for,
                    "clampedDelaySeconds": 60,
                    "wasClamped": false,
                },
            }),
        ),
    ]
}

async fn with_scheduled_wakeup(result: Value) -> Harness {
    let harness = started("Wake up in a minute.").await;
    let mut frames = Vec::from(schedule_wakeup(
        &harness,
        "toolu_schedule_wakeup_1",
        Some(60),
    ));
    frames.push(result);
    harness.offer_all(frames).await;
    assert_eq!(harness.terminals().len(), 1);
    harness
}

fn holds_completion(harness: &Harness) -> bool {
    background_work_holds_completion(&harness.roster())
}

fn monitor_started(task: &str, tool_use: &str, description: &str, command: &str) -> [Value; 3] {
    [
        tool_frame(
            tool_use,
            "Monitor",
            json!({ "description": description, "command": command }),
        ),
        task_started(task, tool_use, description, true),
        with(
            tool_result_frame(tool_use, json!(format!("Monitor started (task {task})."))),
            json!({ "tool_use_result": { "taskId": task, "persistent": false } }),
        ),
    ]
}

// 13960: "uses task_started as an incremental roster fallback, keeps its tool call, and clears
// internal work on empty snapshot"
#[tokio::test(start_paused = true)]
async fn lists_started_tasks_with_their_calls_before_a_roster_arrives() {
    let harness = started("Run the build in the background.").await;
    let audit = "python3 audit.py > audit.log 2>&1";
    let sleeps = [
        ("timer", "sleep 1740; date", true),
        ("computed_timer", "sleep $((29 * 60)); date", true),
        ("quoted_timer", r#"sleep "60" && date"#, true),
        ("single_quoted_timer", "sleep '60'; date", true),
        (
            "quoted_computed_timer",
            r#"sleep "$((29 * 60))"; date"#,
            true,
        ),
        ("expanded_timer", r#"sleep "${DELAY:-60}"; date"#, true),
        (
            "unit_timer",
            r#"sleep 5m && echo "Time to check the build""#,
            true,
        ),
        (
            "quoted_note_timer",
            r#"sleep 60 && echo "Timer finished; check build""#,
            true,
        ),
        ("endless_sleep", "sleep infinity", false),
        ("delayed_server", "sleep 5 && npm run dev", false),
        (
            "substituted_server",
            r#"sleep 60; echo "$(npm run dev)""#,
            false,
        ),
    ];
    let mut frames = vec![
        tool_frame(
            TOOL_USE,
            "Bash",
            json!({ "command": audit, "run_in_background": true }),
        ),
        build_started(),
        // Claude moves a long foreground command to the background mid-turn.
        tool_frame(
            "toolu_moved_build",
            "Bash",
            json!({ "command": "vp run build" }),
        ),
        task_started("moved-build", "toolu_moved_build", "vp run build", false),
        roster_frame("both", &[(TASK, "Audit"), ("moved-build", "vp run build")]),
    ];
    for (task, command, _) in sleeps {
        let input = json!({ "command": command, "run_in_background": true });
        frames.push(tool_frame(&format!("toolu_{task}"), "Bash", input));
    }
    for (task, _, _) in sleeps {
        let tool_use = format!("toolu_{task}");
        frames.push(task_started(
            task,
            &tool_use,
            "Wait before the next check",
            true,
        ));
    }
    frames.push(result_frame(
        "r-1",
        "Kicked off the build in the background.",
    ));
    harness.offer_all(frames).await;
    assert_eq!(harness.terminals().len(), 1);

    let roster = harness.roster();
    let mut expected = vec![(TASK, false), ("moved-build", false)];
    expected.extend(sleeps.map(|(task, _, awaited)| (task, awaited)));
    assert_eq!(marks(&roster), expected);
    assert_eq!(roster[0]["nativeItemId"], TOOL_USE);
    let launch = |task: &Value| (task["command"].clone(), task["itemId"].clone());
    let item = harness.native_item(TOOL_USE)["id"].clone();
    assert_eq!(launch(&roster[0]), (json!(audit), item.clone()));
    let moved = harness.native_item("toolu_moved_build")["id"].clone();
    assert_eq!(launch(&roster[1]), (json!("vp run build"), moved));

    harness.offer(roster_frame("one", &[(TASK, "Audit")])).await;
    assert_eq!(launch(&harness.roster()[0]), (json!(audit), item));

    // A foreground command that later moves to the background keeps its tool call too.
    harness
        .offer_all([
            task_started(
                "moved-shell",
                "toolu_moved_shell",
                "Foreground build",
                false,
            ),
            system_frame(
                "background_tasks_changed",
                "three",
                json!({ "tasks": [
                    {
                        "task_id": "subagent-shell",
                        "task_type": "local_bash",
                        "description": "sleep 150",
                        "parent_task_id": "agent-1",
                    },
                    { "task_id": TASK, "task_type": "local_bash", "description": DESCRIPTION },
                    {
                        "task_id": "moved-shell",
                        "task_type": "local_bash",
                        "description": "Foreground build",
                    },
                ] }),
            ),
        ])
        .await;
    let roster = harness.roster();
    assert_eq!(roster[0]["parentTaskId"], "agent-1");
    assert_eq!(roster[1]["nativeItemId"], TOOL_USE);
    assert_eq!(roster[2]["nativeItemId"], "toolu_moved_shell");

    harness.offer(roster_frame("empty", &[])).await;
    assert!(harness.roster().iter().any(|task| task["taskId"] == TASK));
    assert!(!harness.has_background_work().await);
}

// 14247: "holds only the background tasks the agent marks awaited, until they end"
#[tokio::test(start_paused = true)]
async fn marks_only_the_tasks_the_agent_waits_for() {
    let harness = started("Run the tests in the background and the dev server.").await;
    let server = "dev-server";
    let both = [(TASK, TASK), (server, server)];
    let reversed = [(server, server), (TASK, TASK)];
    harness.offer(roster_frame("r-1", &both)).await;
    assert_eq!(harness.roster().len(), 2);

    let matched = await_tasks(&harness, &[TASK, "already-finished"], true).await;
    assert_eq!(matched, [TASK]);
    assert_eq!(marks(&harness.roster()), [(TASK, true), (server, false)]);
    // A replacing level rebuilds every entry; the mark must survive it.
    harness.offer(roster_frame("r-2", &reversed)).await;
    assert_eq!(marks(&harness.roster()), [(server, false), (TASK, true)]);

    // Once the task ends, a reused id starts unmarked.
    harness.offer(build_notification()).await;
    assert_eq!(harness.roster().len(), 1);
    harness.offer(roster_frame("r-3", &reversed)).await;
    assert_eq!(marks(&harness.roster()), [(server, false), (TASK, false)]);

    await_tasks(&harness, &[server], true).await;
    assert_eq!(marks(&harness.roster()), [(server, true), (TASK, false)]);
    assert_eq!(await_tasks(&harness, &[server], false).await, [server]);
    assert_eq!(marks(&harness.roster()), [(server, false), (TASK, false)]);
    assert_eq!(harness.finish("done").await, "completed");
}

// 14375: "keeps a running Claude monitor typed after many newer monitors end"
#[tokio::test(start_paused = true)]
async fn keeps_a_running_monitor_typed_after_many_newer_ones_end() {
    let harness = started("Watch the deploy, then re-arm short watches.").await;
    let command = "sleep 8 && echo MONITOR_DONE";
    let mut frames = Vec::new();
    for index in 0..=65 {
        let task = format!("monitor-task-{index}");
        let tool_use = format!("toolu_monitor_{index}");
        let description = format!("Monitor {index}");
        frames.extend(monitor_started(&task, &tool_use, &description, command));
        if index > 0 {
            let ended = json!({
                "task_id": task,
                "tool_use_id": tool_use,
                "status": "completed",
                "output_file": format!("/tmp/claude-replay/tasks/{task}.output"),
                "summary": format!(r#"Monitor "{description}" stream ended"#),
            });
            let uuid = format!("ended-{index}");
            frames.push(system_frame("task_notification", &uuid, ended));
        }
    }
    let level = [("monitor-task-0", "Monitor 0")];
    frames.push(roster_frame("level-1", &level));
    frames.push(result_frame("r-1", "Watching."));
    harness.offer_all(frames).await;
    assert_eq!(harness.terminals().len(), 1);

    assert_eq!(
        harness.roster(),
        [json!({
            "taskId": "monitor-task-0",
            "kind": "monitor",
            "awaited": true,
            "description": "Monitor 0",
            "nativeItemId": "toolu_monitor_0",
            "command": command,
            "itemId": harness.native_item("toolu_monitor_0")["id"],
            "sourceThreadId": THREAD,
        })]
    );
    let released = await_tasks(&harness, &["monitor-task-0"], false).await;
    assert_eq!(released, ["monitor-task-0"]);
    harness.offer(roster_frame("level-2", &level)).await;
    assert_eq!(harness.roster()[0].get("awaited"), None);
}

/// Claude folds a prompt into the wake turn it already opened, so one result ends both.
async fn absorb(harness: &Harness, settled: &mut u64, result: Value) {
    *settled += 1;
    harness
        .user_turn(&format!("user-{settled}"), *settled, "Any survivors yet?")
        .await;
    assert_eq!(harness.offered().len() as u64, *settled);
    harness.offer(result).await;
    assert_eq!(harness.terminals().len() as u64, *settled);
}

// 14555: "tags a Claude Monitor event wake as a monitor update (it $monitorWake, later wake
// $laterWake)"
#[tokio::test(start_paused = true)]
async fn tags_a_monitor_event_wake_as_a_monitor_update() {
    for (monitor_wake_absorbed, absorbed) in [(false, false), (false, true), (true, true)] {
        let harness = started("Watch the mutation run and report each survivor.").await;
        let task = "bi5kfx7xp";
        let mut frames = Vec::from(monitor_started(
            task,
            "toolu_monitor_events",
            "line monitor",
            "./mutate.sh",
        ));
        frames.push(result_frame("r-1", "STARTED"));
        harness.offer_all(frames).await;

        let answer = "Covered. Waiting for the rest.";
        harness.offer(init("init-monitor")).await;
        harness.offer(assistant_frame("a-monitor", answer)).await;
        let continuations = harness.continuations();
        assert_eq!(continuations.len(), 1);
        let notification = continuations[0].notification.clone().unwrap();
        assert_eq!(notification["source"], json!({ "kind": "monitor" }));
        assert_eq!(notification["outcome"], "updated");

        let mut settled = 1;
        let result = result_frame("r-monitor", answer);
        if monitor_wake_absorbed {
            absorb(&harness, &mut settled, result).await;
        } else {
            harness.offer(notified(result)).await;
        }

        // A wake buffered behind the queued Monitor continuation must not run under its tag.
        harness.offer(init("init-later")).await;
        let scheduled = json!("Scheduled answer.");
        harness
            .offer(assistant_frame("a-later", "Scheduled answer."))
            .await;
        if absorbed {
            let result = result_frame("r-later", "No survivors yet.");
            absorb(&harness, &mut settled, result).await;
        } else {
            harness
                .offer(result_frame("r-later", "Scheduled answer."))
                .await;
        }
        harness.continue_turn("continuation-2", settled + 1).await;
        assert_eq!(harness.terminals().len() as u64, settled + 1);
        assert!(!harness.assistant_texts().contains(&scheduled));
        // With no result of its own in the buffer, the later wake reads as another Monitor event.
        let later = harness.continuations()[1].notification.clone();
        let kind = later.map(|notification| notification["source"]["kind"].clone());
        assert_eq!(kind, absorbed.then(|| json!("monitor")));

        harness.continue_turn("continuation-3", settled + 2).await;
        let terminals = harness.terminals();
        assert_eq!(terminals.len() as u64, settled + 2);
        assert_eq!(terminals.last().unwrap()["status"], "completed");
        assert!(harness.assistant_texts().contains(&scheduled));
        assert_eq!(harness.continuations().len(), 2);
        let roster = harness.roster();
        assert_eq!(roster[0]["kind"], "monitor");
        assert_eq!(marks(&roster[..1]), [(task, true)]);
    }
}

// 14827: "a fired ScheduleWakeup holds completion only while its wake turn reschedules"
#[tokio::test(start_paused = true)]
async fn a_fired_wakeup_holds_completion_only_while_its_turn_reschedules() {
    // Claude fires one-shot wakeups early, so the wake init can precede scheduledFor.
    for (rescheduled, fired_after) in [(false, 60), (true, 60), (false, 30)] {
        let harness = with_scheduled_wakeup(result_frame("r-1", "Scheduled.")).await;
        assert!(holds_completion(&harness));
        // A wakeup past the idle timeout must keep the session from being released.
        assert!(harness.has_background_work().await);

        harness.advance(fired_after).await;
        harness.offer(init("init-wake")).await;
        assert_eq!(harness.continuations().len(), 1);
        harness.continue_turn("wakeup-2", 2).await;
        if rescheduled {
            for frame in schedule_wakeup(&harness, "toolu_schedule_wakeup_2", Some(60)) {
                harness.offer(frame).await;
            }
        }
        harness.offer(assistant_frame("a-2", "WOKE")).await;
        harness.offer(result_frame("r-2", "WOKE")).await;
        assert_eq!(harness.terminals()[1]["status"], "completed");
        assert_eq!(holds_completion(&harness), rescheduled);
        assert_eq!(harness.has_background_work().await, rescheduled);
    }
}

// 14893: "a user turn before the wakeup fires keeps the pending wakeup's hold"
#[tokio::test(start_paused = true)]
async fn a_user_turn_before_the_wakeup_keeps_its_hold() {
    let harness = with_scheduled_wakeup(result_frame("r-1", "Scheduled.")).await;
    harness.advance(10).await;
    harness.user_turn("user", 2, "What time is it?").await;
    harness.offer(init("init-2")).await;
    harness.offer(assistant_frame("a-2", "Noon.")).await;
    harness.offer(result_frame("r-2", "Noon.")).await;
    assert_eq!(harness.terminals()[1]["status"], "completed");
    assert!(holds_completion(&harness));
    assert!(harness.has_background_work().await);
}

async fn with_build_and_wakeup() -> Harness {
    let harness = started("Run the build in the background and check back in two minutes.").await;
    let mut frames = vec![build_started()];
    frames.extend(schedule_wakeup(&harness, "toolu_fallback", Some(120)));
    frames.push(result_frame(
        "r-1",
        "Kicked off the build in the background.",
    ));
    harness.offer_all(frames).await;
    assert_eq!(harness.terminals().len(), 1);
    harness
}

// 14932: "a task notification waking Claude just before the wakeup keeps its hold"
#[tokio::test(start_paused = true)]
async fn a_notification_just_before_the_wakeup_keeps_its_hold() {
    let harness = with_build_and_wakeup().await;
    harness.advance(60).await;
    // Claude runs an empty turn for the notification and opens the real one right after, both
    // before the wake run attaches.
    harness.offer(build_notification()).await;
    harness
        .offer_all([init("init-1"), empty_notified("r-empty"), init("init-2")])
        .await;
    assert_eq!(harness.continuations().len(), 1);
    harness.continue_turn("task-2", 2).await;
    harness.offer(assistant_frame("a-2", "WAKE_DONE")).await;
    harness
        .offer(notified(result_frame("r-2", "WAKE_DONE")))
        .await;
    assert_eq!(harness.terminals()[1]["status"], "completed");
    assert!(holds_completion(&harness));
    assert!(harness.has_background_work().await);
}

// 15011: "an early wakeup after an idle task notification releases its hold (empty result:
// $emptyResult)"
#[tokio::test(start_paused = true)]
async fn an_early_wakeup_after_an_idle_notification_releases_its_hold() {
    for empty_result in [true, false] {
        let harness = with_build_and_wakeup().await;
        harness.advance(10).await;
        harness.offer(build_notification()).await;
        if empty_result {
            harness.offer(empty_notified("r-empty")).await;
        }
        harness.advance(80).await;
        harness.offer(init("init-wake")).await;
        assert_eq!(harness.continuations().len(), 1);
        harness.continue_turn("notified-2", 2).await;
        harness.offer(assistant_frame("a-2", "Built.")).await;
        harness.offer(result_frame("r-2", "Built.")).await;
        assert_eq!(harness.terminals()[1]["status"], "completed");
        assert!(!holds_completion(&harness));
        assert!(!harness.has_background_work().await);
    }
}

// 15094: "a failed turn on a live Claude process keeps the pending wakeup's hold"
#[tokio::test(start_paused = true)]
async fn a_failed_turn_on_a_live_process_keeps_the_wakeups_hold() {
    let harness = with_scheduled_wakeup(with(
        result_frame("r-1", "API Error: 529 overloaded"),
        json!({
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": ["API Error: 529 overloaded"],
            "terminal_reason": "model_error",
        }),
    ))
    .await;
    assert_eq!(harness.terminals()[0]["status"], "failed");
    assert!(holds_completion(&harness));
    assert!(harness.has_background_work().await);
}

// 15132: "keeps background tasks waitable after a turn fails on a live process"
#[tokio::test(start_paused = true)]
async fn keeps_tasks_waitable_after_a_turn_fails_on_a_live_process() {
    let harness = started("Run the build in the background.").await;
    harness.offer_all([build_started(), live_failure()]).await;
    assert_eq!(harness.terminals()[0]["status"], "failed");
    assert_eq!(marks(&harness.roster()), [(TASK, false)]);
    assert!(harness.has_background_work().await);
    assert_eq!(await_tasks(&harness, &[TASK], true).await, [TASK]);
}

// 15178: "clears background tasks when the Claude process exits mid-turn"
#[tokio::test(start_paused = true)]
async fn clears_tasks_when_the_process_exits_mid_turn() {
    let harness = started("Run the build in the background.").await;
    harness.offer(build_started()).await;
    assert!(harness.has_background_work().await);
    harness.offer(Value::Null).await;
    assert_eq!(harness.terminals()[0]["status"], "failed");
    assert_eq!(harness.roster(), [json!(null); 0]);
    assert!(!harness.has_background_work().await);
}

// 15214: "wakes the idle thread when a task outlives a turn that failed on a live process"
#[tokio::test(start_paused = true)]
async fn wakes_the_thread_when_a_task_outlives_a_failed_turn() {
    let harness = started("Run the build in the background.").await;
    harness.offer_all([build_started(), live_failure()]).await;
    assert_eq!(harness.terminals()[0]["status"], "failed");
    harness.offer(build_notification()).await;
    harness.offer(assistant_frame("a-wake", "WAKE_DONE")).await;
    let details: Vec<Option<String>> = harness
        .continuations()
        .into_iter()
        .map(|request| request.detail)
        .collect();
    assert_eq!(details, [Some(SUMMARY.to_owned())]);
}

// 15249: "ScheduleWakeup stop:true releases the pending wakeup's hold"
#[tokio::test(start_paused = true)]
async fn a_cancelled_wakeup_releases_its_hold() {
    let harness = started("Schedule a wakeup, then cancel it.").await;
    let mut frames = Vec::from(schedule_wakeup(&harness, "toolu_set", Some(60)));
    frames.extend(schedule_wakeup(&harness, "toolu_stop", None));
    frames.push(result_frame("r-1", "Cancelled."));
    harness.offer_all(frames).await;
    assert_eq!(harness.terminals().len(), 1);
    assert!(!holds_completion(&harness));
    assert!(!harness.has_background_work().await);
}

fn stop_hook_with_crons(id: &str, session_crons: Option<Value>) -> Value {
    let mut input = json!({
        "hook_event_name": "Stop",
        "session_id": NATIVE_SESSION,
        "transcript_path": "/transcript.jsonl",
        "cwd": CWD,
    });
    if let Some(session_crons) = session_crons {
        input["session_crons"] = session_crons;
    }
    json!({ "subtype": "hook_callback", "callback_id": id, "input": input })
}

fn session_cron(id: &str, schedule: &str) -> Value {
    json!({
        "id": id,
        "schedule": schedule,
        "recurring": true,
        "prompt": "Check the build.",
    })
}

// CronCreate and /loop jobs live only in the Claude process, which the Stop hook reports
// through `session_crons`. They keep the idle session alive and are listed until removed.
#[tokio::test(start_paused = true)]
async fn a_pending_session_cron_keeps_the_session_alive_until_removed() {
    let harness = started("Check the build every few minutes.").await;
    harness
        .ask(
            "stop-cron-1",
            stop_hook_with_crons(
                "stop-cron-1",
                Some(json!([session_cron("35f28405", "7 */3 * * *")])),
            ),
        )
        .await;
    assert_eq!(harness.answer_to("stop-cron-1"), Some(json!({})));
    harness.offer(result_frame("r-1", "Scheduled.")).await;
    assert_eq!(harness.terminals().len(), 1);
    assert_eq!(
        harness.roster(),
        [json!({
            "taskId": "claude-session-cron:35f28405",
            "description": "Scheduled job (7 */3 * * *)",
            "kind": "command",
        })]
    );
    // The job is listed but does not hold the thread Working between runs.
    assert!(!holds_completion(&harness));
    let thread = harness.latest_thread();
    let pending = harness
        .session
        .has_pending_background_work_for_thread(thread, None);
    assert!(!pending.unwrap().await);
    // It outlives the idle timeout because the session sees pending background work.
    assert!(harness.has_background_work().await);

    // Deleting the last job lets the session be released again.
    harness.user_turn("delete", 2, "Delete the job.").await;
    harness.offer(init("init-2")).await;
    harness
        .ask(
            "stop-cron-2",
            stop_hook_with_crons("stop-cron-2", Some(json!([]))),
        )
        .await;
    assert_eq!(harness.answer_to("stop-cron-2"), Some(json!({})));
    harness.offer(result_frame("r-2", "Deleted.")).await;
    assert_eq!(harness.terminals().len(), 2);
    assert_eq!(harness.roster(), [json!(null); 0]);
    assert!(!harness.has_background_work().await);
}

// Stop on an idle thread waiting for a session cron closes Claude and drops the job.
#[tokio::test(start_paused = true)]
async fn stopping_the_thread_ends_pending_session_crons() {
    let harness = started("Check the build every few minutes.").await;
    harness
        .ask(
            "stop-cron-1",
            stop_hook_with_crons(
                "stop-cron-1",
                Some(json!([session_cron("35f28405", "7 */3 * * *")])),
            ),
        )
        .await;
    harness.offer(result_frame("r-1", "Scheduled.")).await;
    assert!(harness.has_background_work().await);

    harness.interrupt("card", true).await.unwrap();
    harness.settle().await;
    assert_eq!(super::lock(&harness.seen).closes, 1);
    assert_eq!(harness.roster(), [json!(null); 0]);
    assert!(!harness.has_background_work().await);
}

// A process that exits mid-turn takes its scheduled jobs with it.
#[tokio::test(start_paused = true)]
async fn a_process_that_exits_mid_turn_clears_session_crons() {
    let harness = started("Check the build every few minutes.").await;
    harness
        .ask(
            "stop-cron-1",
            stop_hook_with_crons(
                "stop-cron-1",
                Some(json!([session_cron("35f28405", "7 */3 * * *")])),
            ),
        )
        .await;
    harness.offer(Value::Null).await;
    assert_eq!(harness.terminals()[0]["status"], "failed");
    assert_eq!(harness.roster(), [json!(null); 0]);
    assert!(!harness.has_background_work().await);
}

// 15294: "Stop on a thread waiting for a ScheduleWakeup closes Claude and drops the hold"
#[tokio::test(start_paused = true)]
async fn stop_on_a_thread_that_waits_for_a_wakeup_closes_claude() {
    let harness = with_scheduled_wakeup(result_frame("r-1", "Scheduled.")).await;
    assert!(holds_completion(&harness));
    // The wakeup alone must not refuse a model or mode change.
    let thread = harness.latest_thread();
    let pending = harness
        .session
        .has_pending_background_work_for_thread(thread, None);
    assert!(!pending.unwrap().await);

    harness.interrupt("card", true).await.unwrap();
    harness.settle().await;
    // The wakeup lives in the CLI process, so Stop must close it.
    assert_eq!(super::lock(&harness.seen).closes, 1);
    assert_eq!(harness.roster(), [json!(null); 0]);
    assert!(!harness.has_background_work().await);
}

// 15330: "tails foreground Bash output under the physical cwd the query launched in"
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn follows_the_output_of_a_foreground_command_under_the_physical_folder() {
    let root = tempfile::tempdir().unwrap();
    let real = std::fs::canonicalize(root.path()).unwrap().join("real");
    let launched_in = root.path().join("link");
    std::fs::create_dir_all(real.join("project")).unwrap();
    std::os::unix::fs::symlink(real.join("project"), &launched_in).unwrap();
    let uid = ortres_shared::host_process::user_id().unwrap();
    let tasks = real
        .join(format!("tmp/claude-{uid}/project"))
        .join(NATIVE_SESSION)
        .join("tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(tasks.join("foreground-bash-task.output"), "line 1\n").unwrap();
    // The session opens in /workspace; a relative TMPDIR puts Claude's task files under whichever
    // folder the CLI was launched in.
    let harness = Harness::with(Options {
        environment: vec![("TMPDIR".to_owned(), "../tmp".to_owned())],
        ..Options::default()
    })
    .await;
    let launched_in = launched_in.to_string_lossy().into_owned();
    let turn = with(
        harness.turn("card", 1, "Run the build."),
        json!({ "runtimePolicy": runtime_policy(&launched_in) }),
    );
    harness.start(turn).await.unwrap();
    assert_eq!(harness.options()["cwd"], json!(launched_in));
    harness
        .offer_all([
            tool_frame(
                "toolu_foreground_bash",
                "Bash",
                json!({ "command": "vp run build", "description": "Build" }),
            ),
            task_started(
                "foreground-bash-task",
                "toolu_foreground_bash",
                "vp run build",
                false,
            ),
            with(
                tool_result_frame("toolu_foreground_bash", json!("line 1")),
                json!({
                    "tool_use_result": { "stdout": "line 1\n", "stderr": "", "interrupted": false },
                }),
            ),
            result_frame("r-1", "Built."),
        ])
        .await;
    assert_eq!(harness.terminals().len(), 1);
    let deltas = harness.events_of("command_output.delta");
    let chunks: Vec<&Value> = deltas.iter().map(|event| &event["chunk"]).collect();
    assert_eq!(chunks, ["line 1\n"]);
}
