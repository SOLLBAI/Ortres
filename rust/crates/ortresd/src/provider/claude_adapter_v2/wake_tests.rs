//! Turns Claude starts by itself and the continuation runs that show them: the cases of
//! `ClaudeAdapterV2.test.ts` named in each comment.

use std::sync::Arc;
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::background_tests::*;
use super::test_harness::*;
use super::{DRIVER, lock};

const WAKE_TEXT: &str = "WAKE_DONE";
const SECOND_TASK: &str = "b2ndwake";
const SECOND_TOOL_USE: &str = "toolu_second_wake";
const USAGE_LIMIT: &str = "You've hit your session limit · resets 11:10am (Australia/Sydney)";

fn second_started() -> Value {
    task_started(SECOND_TASK, SECOND_TOOL_USE, "Second sleep", true)
}

pub(super) fn ended(task: &str, tool_use: &str, summary: &str) -> Value {
    with(
        build_notification(),
        json!({
            "uuid": format!("ended-{task}"),
            "task_id": task,
            "tool_use_id": tool_use,
            "output_file": format!("/tmp/claude-replay/tasks/{task}.output"),
            "summary": summary,
        }),
    )
}

fn second_ended() -> Value {
    ended(SECOND_TASK, SECOND_TOOL_USE, "Second sleep completed")
}

pub(super) fn wake_assistant() -> Value {
    assistant_frame("a-wake", WAKE_TEXT)
}

pub(super) fn wake_result() -> Value {
    notified(result_frame("r-wake", WAKE_TEXT))
}

fn first_result() -> Value {
    result_frame("r-1", "Kicked off the build in the background.")
}

pub(super) fn subagent_started(task: &str, tool_use: &str) -> Value {
    system_frame(
        "task_started",
        &format!("started-{task}"),
        json!({
            "task_id": task,
            "tool_use_id": tool_use,
            "description": "Audit recent commits",
            "subagent_type": "general-purpose",
            "is_backgrounded": true,
            "task_type": "local_agent",
            "prompt": "Audit the last five commits.",
        }),
    )
}

/// A turn that started these tasks and completed.
pub(super) async fn idle_with(frames: impl IntoIterator<Item = Value>) -> Harness {
    let harness = start_with(Options::default(), "Run the builds in the background.").await;
    let mut frames: Vec<Value> = frames.into_iter().collect();
    frames.push(first_result());
    harness.offer_all(frames).await;
    assert_eq!(harness.terminals().len(), 1);
    harness
}

pub(super) async fn offer_each(harness: &Harness, frames: impl IntoIterator<Item = Value>) {
    for frame in frames {
        harness.offer(frame).await;
    }
}

/// The continuation run ended before it started.
pub(super) async fn retire(harness: &Harness, index: usize) {
    let request = harness.continuations().swap_remove(index);
    (request.on_run_ended_without_starting.unwrap())().await;
    harness.settle().await;
}

fn assert_continuations(harness: &Harness, count: usize) {
    assert_eq!(harness.continuations().len(), count);
}

fn shows(harness: &Harness, text: &str) -> bool {
    harness.assistant_texts().contains(&json!(text))
}

pub(super) fn subagent_statuses(harness: &Harness, task: &str) -> Vec<Value> {
    harness
        .events_of("subagent.updated")
        .iter()
        .map(|event| &event["subagent"])
        .filter(|subagent| subagent["nativeTaskRef"]["nativeId"] == task)
        .map(|subagent| subagent["status"].clone())
        .collect()
}

// 17681: "buffers wake output and requests a single continuation run"
#[tokio::test(start_paused = true)]
async fn buffers_wake_output_and_asks_for_one_continuation() {
    let harness = idle_with([build_started()]).await;
    assert_eq!(harness.terminals()[0]["status"], "completed");
    assert!(harness.has_background_work().await);
    assert_continuations(&harness, 0);

    harness.offer(build_notification()).await;
    assert_continuations(&harness, 0);
    assert!(!harness.has_background_work().await);

    harness.offer(wake_assistant()).await;
    let request = harness.continuations().pop().unwrap();
    assert_eq!(request.thread_id, THREAD);
    assert_eq!(json!(request.provider_thread_id), harness.thread["id"]);
    assert_eq!(request.driver, DRIVER);
    assert_eq!(request.detail.as_deref(), Some(SUMMARY));

    harness.offer(wake_result()).await;
    assert_continuations(&harness, 1);
    assert_eq!(harness.terminals().len(), 1);
    assert!(harness.has_background_work().await);
}

// 17730: "starts the wake run when Claude opens the wake turn, before its output"
#[tokio::test(start_paused = true)]
async fn asks_for_the_wake_run_when_claude_opens_the_turn() {
    let harness = idle_with([build_started()]).await;
    harness.offer(build_notification()).await;
    assert_continuations(&harness, 0);
    harness.offer(init("init-wake")).await;
    assert_continuations(&harness, 1);
    assert_eq!(harness.continuations()[0].detail.as_deref(), Some(SUMMARY));

    harness.continue_turn("wake-2", 2).await;
    assert_eq!(harness.terminals().len(), 1);
    offer_each(&harness, [wake_assistant(), wake_result()]).await;
    assert_eq!(harness.terminals()[1]["status"], "completed");
    assert_continuations(&harness, 1);
    assert!(shows(&harness, WAKE_TEXT));
}

// 17792: "offers a later wake after an earlier wake's continuation dispatch failed"
#[tokio::test(start_paused = true)]
async fn offers_a_later_wake_after_a_failed_dispatch() {
    let harness = idle_with([build_started(), second_started()]).await;
    offer_each(&harness, [build_notification(), init("init-wake")]).await;
    assert_continuations(&harness, 1);
    offer_each(&harness, [wake_assistant(), wake_result()]).await;

    // A failed dispatch never attaches the wake turn; `clear_if_current` is the only release.
    let failed = harness.continuations().swap_remove(0);
    (failed.clear_if_current.unwrap())().await;
    harness.settle().await;
    assert!(harness.roster().iter().all(|task| task["taskId"] != TASK));

    offer_each(&harness, [second_ended(), init("init-second")]).await;
    assert_continuations(&harness, 2);
}

// 17868: "keeps a newer wake's output when a stale continuation request is cleared"
#[tokio::test(start_paused = true)]
async fn a_stale_release_keeps_the_newer_wakes_output() {
    let harness = idle_with([build_started(), second_started()]).await;
    offer_each(&harness, [build_notification(), init("init-wake")]).await;
    assert_continuations(&harness, 1);
    harness.continue_turn("wake-2", 2).await;
    offer_each(&harness, [wake_assistant(), wake_result()]).await;
    assert_eq!(harness.terminals().len(), 2);

    offer_each(&harness, [second_ended(), init("init-second")]).await;
    assert_continuations(&harness, 2);
    retire(&harness, 0).await;
    let done = "Second build done.";
    offer_each(
        &harness,
        [
            assistant_frame("a-second", done),
            notified(result_frame("r-second", done)),
        ],
    )
    .await;
    assert_continuations(&harness, 2);
    harness.continue_turn("wake-3", 3).await;
    assert_eq!(harness.terminals().len(), 3);
    let shown = harness.items("assistant_message");
    assert!(shown.iter().any(|item| item["text"] == done));
}

// 17983: "offers the next wake when a cancelled wake's release arrives after it opened"
#[tokio::test(start_paused = true)]
async fn a_late_release_still_offers_the_wake_that_opened_meanwhile() {
    let harness = idle_with([build_started(), second_started()]).await;
    offer_each(
        &harness,
        [
            build_notification(),
            init("init-wake"),
            wake_assistant(),
            wake_result(),
            second_ended(),
            init("init-second"),
        ],
    )
    .await;
    assert_continuations(&harness, 1);
    retire(&harness, 0).await;
    offer_each(
        &harness,
        [
            assistant_frame("a-second", WAKE_TEXT),
            result_frame("r-second", "Done."),
        ],
    )
    .await;
    assert_continuations(&harness, 2);
}

fn agent_started() -> Value {
    with(build_started(), json!({ "task_type": "local_agent" }))
}

// 18053: "does not offer a wake again when it is cancelled before its first root frame"
#[tokio::test(start_paused = true)]
async fn a_wake_cancelled_before_it_opens_is_not_offered_again() {
    let harness = idle_with([agent_started()]).await;
    harness.offer(build_notification()).await;
    assert_continuations(&harness, 1);
    retire(&harness, 0).await;
    offer_each(
        &harness,
        [init("init-wake"), wake_assistant(), wake_result()],
    )
    .await;
    assert_continuations(&harness, 1);
    harness.offer(init("init-next")).await;
    assert_continuations(&harness, 2);
}

// 18100: "offers a later task's wake when a cancelled wake never opens"
#[tokio::test(start_paused = true)]
async fn offers_a_later_tasks_wake_when_a_cancelled_wake_never_opens() {
    let harness = idle_with([agent_started(), second_started()]).await;
    // Claude never opens a wake for the agent's notification.
    harness.offer(build_notification()).await;
    assert_continuations(&harness, 1);
    retire(&harness, 0).await;
    offer_each(
        &harness,
        [
            second_ended(),
            init("init-second"),
            assistant_frame("a-second", "Built."),
            result_frame("r-second", "Built."),
        ],
    )
    .await;
    assert_continuations(&harness, 2);
}

// 18169: "does not replay a subagent that finished inside a cancelled wake (ended by $ending,
// cancelled $cancelled)"
#[tokio::test(start_paused = true)]
async fn a_subagent_that_finished_in_a_cancelled_wake_is_not_replayed() {
    let (task, tool_use) = ("fg-agent", "toolu-fg-agent");
    for (by_notification, while_running) in [(true, false), (false, false), (false, true)] {
        let harness = idle_with([build_started(), second_started()]).await;
        // The first wake runs a subagent to completion before its result.
        offer_each(&harness, [build_notification(), init("init-wake")]).await;
        assert_continuations(&harness, 1);
        let mut started = subagent_started(task, tool_use);
        started.as_object_mut().unwrap().remove("is_backgrounded");
        let work = json!({ "parent_tool_use_id": tool_use });
        offer_each(
            &harness,
            [
                wake_assistant(),
                started,
                with(assistant_frame("a-child", "Reading the build log."), work),
            ],
        )
        .await;
        if while_running {
            retire(&harness, 0).await;
        }
        let ending = if by_notification {
            ended(task, tool_use, "Inspected")
        } else {
            tool_result_frame(tool_use, json!("Inspected"))
        };
        offer_each(&harness, [ending, wake_result()]).await;
        if !while_running {
            retire(&harness, 0).await;
        }
        offer_each(&harness, [second_ended(), init("init-second")]).await;
        assert_continuations(&harness, 2);
        harness.continue_turn("subagent-2", 2).await;
        let done = "Second build done.";
        offer_each(
            &harness,
            [
                assistant_frame("a-second", done),
                notified(result_frame("r-second", done)),
            ],
        )
        .await;
        assert_eq!(harness.terminals().len(), 2);
        assert!(!subagent_statuses(&harness, task).contains(&json!("running")));
        assert!(!harness.has_background_work().await);
    }
}

// 18337: "offers a cancelled wake once when an empty lifecycle result precedes its turn"
#[tokio::test(start_paused = true)]
async fn an_empty_result_before_a_cancelled_wakes_turn_does_not_offer_it_again() {
    let harness = idle_with([build_started(), second_started()]).await;
    offer_each(&harness, [build_notification(), init("init-wake")]).await;
    assert_continuations(&harness, 1);
    harness.offer(empty_notified("r-empty")).await;
    retire(&harness, 0).await;
    offer_each(
        &harness,
        [init("init-real"), wake_assistant(), wake_result()],
    )
    .await;
    assert_continuations(&harness, 1);
    offer_each(&harness, [second_ended(), init("init-second")]).await;
    assert_continuations(&harness, 2);
}

// 18415: "does not offer a cancelled wake again for its trailing empty lifecycle result"
#[tokio::test(start_paused = true)]
async fn a_trailing_empty_result_does_not_offer_a_cancelled_wake_again() {
    let harness = idle_with([build_started()]).await;
    offer_each(
        &harness,
        [
            build_notification(),
            init("init-wake"),
            wake_assistant(),
            wake_result(),
            init("init-trailing"),
            empty_notified("r-empty"),
        ],
    )
    .await;
    assert_continuations(&harness, 1);
    retire(&harness, 0).await;
    assert_continuations(&harness, 1);
}

// 18469: "offers a subagent's wake that arrives behind a cancelled wake (notified %s)"
#[tokio::test(start_paused = true)]
async fn offers_a_subagents_wake_behind_a_cancelled_one() {
    let (task, tool_use) = ("bg-agent", "toolu-bg-agent");
    for before_the_result in [true, false] {
        let agent = with(
            task_started(task, tool_use, "Audit", true),
            json!({ "task_type": "local_agent" }),
        );
        let harness = idle_with([build_started(), agent]).await;
        let wake = [build_notification(), init("init-wake"), wake_assistant()];
        offer_each(&harness, wake).await;
        assert_continuations(&harness, 1);
        let notification = ended(task, tool_use, "Agent finished");
        if before_the_result {
            retire(&harness, 0).await;
            offer_each(&harness, [notification, wake_result()]).await;
        } else {
            offer_each(&harness, [wake_result(), notification]).await;
            retire(&harness, 0).await;
        }
        assert_continuations(&harness, 2);
        let detail = harness.continuations()[1].detail.clone();
        assert_eq!(detail.as_deref(), Some("Agent finished"));
    }
}

// 18543: "keeps an exited background command on the roster until its wake run starts (empty level
// %s notification)"
#[tokio::test(start_paused = true)]
async fn an_exited_command_stays_listed_until_its_wake_run_starts() {
    for empty_level in ["none", "before", "after", "sibling"] {
        let sibling = empty_level == "sibling";
        let tasks: &[&str] = if sibling {
            &[TASK, SECOND_TASK]
        } else {
            &[TASK]
        };
        let harness = start_with(Options::default(), "Run the build in the background.").await;
        harness.offer(build_started()).await;
        if sibling {
            harness.offer(second_started()).await;
        }
        await_tasks(&harness, tasks, true).await;
        harness.offer(first_result()).await;
        assert_eq!(harness.terminals().len(), 1);

        let after_first_turn = harness.events().len();
        if empty_level == "before" || sibling {
            harness.offer(roster_frame("empty", &[])).await;
        }
        harness.offer(build_notification()).await;
        if empty_level == "after" {
            harness.offer(roster_frame("empty", &[])).await;
        }
        // Query replacement reads the internal roster, which the exit already cleared.
        assert!(!harness.has_background_work().await);
        harness.offer(init("init-wake")).await;
        harness.continue_turn("roster-2", 2).await;
        offer_each(&harness, [wake_assistant(), wake_result()]).await;
        assert_eq!(harness.terminals().len(), 2);

        let events = harness.events();
        let wake_start = events
            .iter()
            .position(|event| {
                event["type"] == "provider_turn.updated"
                    && event["providerTurn"]["runAttemptId"] == "roster-2"
            })
            .unwrap();
        let expected: Vec<(&str, bool)> = tasks.iter().map(|task| (*task, true)).collect();
        for event in &events[after_first_turn..wake_start] {
            if event["type"] == "provider_thread.updated" {
                let roster = event["providerThread"]["pendingBackgroundTasks"].as_array();
                assert_eq!(marks(roster.unwrap()), expected, "{empty_level}");
                assert_eq!(event["pendingBackgroundWork"], true, "{empty_level}");
            }
        }
        if !sibling {
            assert_eq!(marks(&harness.roster()), []);
            continue;
        }
        assert_eq!(marks(&harness.roster()), [(SECOND_TASK, true)]);
        let last = harness.events_of("provider_thread.updated").pop().unwrap();
        assert_eq!(last["pendingBackgroundWork"], true);
        offer_each(&harness, [second_ended(), init("init-second")]).await;
        harness.continue_turn("roster-3", 3).await;
        let done = "Second command finished.";
        offer_each(
            &harness,
            [
                assistant_frame("a-second", done),
                notified(result_frame("r-second", done)),
            ],
        )
        .await;
        assert_eq!(harness.terminals().len(), 3);
        assert_eq!(marks(&harness.roster()), []);
    }
}

pub(super) fn error_frame(uuid: &str, error: &str, params: Value) -> Value {
    let mut frame = with(
        assistant_frame(uuid, "Claude could not complete this request."),
        json!({ "error": error }),
    );
    if !params.is_null() {
        frame["api_error_params"] = params;
    }
    frame
}

fn failed_wake(result: &str, status: u64) -> Value {
    with(
        notified(result_frame("r-failed", result)),
        json!({ "is_error": true, "api_error_status": status, "terminal_reason": "api_error" }),
    )
}

// 18705: "carries a rejected wake rate limit into the continuation failure (event=%s)"
#[tokio::test(start_paused = true)]
async fn a_wakes_usage_limit_fails_its_continuation() {
    let resets_at = 1_790_298_600;
    for standalone_event in [true, false] {
        let harness = idle_with([build_started()]).await;
        harness.offer(build_notification()).await;
        let window = |resets_at: u64| json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": resets_at });
        let mut embedded = resets_at;
        if standalone_event {
            let info = with(window(resets_at), json!({ "overageStatus": "rejected" }));
            harness
                .offer(json!({
                    "type": "rate_limit_event",
                    "rate_limit_info": info,
                    "uuid": "limit-event",
                    "session_id": NATIVE_SESSION,
                }))
                .await;
            assert_continuations(&harness, 0);
            // A conflicting embedded time must not replace the event for this window.
            embedded += 3_600;
        }
        let params = json!({ "rate_limit_info": window(embedded) });
        harness
            .offer(error_frame("a-limit", "rate_limit", params))
            .await;
        assert_continuations(&harness, 1);
        harness.offer(failed_wake(USAGE_LIMIT, 429)).await;
        assert_continuations(&harness, 1);
        // An empty lifecycle result arriving before the wake run opens must not replace the
        // root's usage-limit result.
        offer_each(&harness, [init("init-empty"), empty_notified("r-empty")]).await;
        harness.continue_turn("limit-2", 2).await;
        let terminal = harness.terminals().swap_remove(1);
        assert_eq!(terminal["status"], "failed");
        assert_eq!(terminal["failure"]["class"], "usage_limit");
        assert_eq!(terminal["failure"]["resetAt"], "2026-09-25T01:10:00.000Z");
        if standalone_event {
            let pause = harness.items("system_notice").swap_remove(0);
            let message = pause["message"].as_str().unwrap();
            assert!(message.contains("This turn is paused until the 5-hour limit"));
        }
    }
}

// 18820: "dates a buffered wake gateway limit from its arrival, not the continuation replay"
#[tokio::test(start_paused = true)]
async fn dates_a_gateway_limit_from_when_the_wake_arrived() {
    let harness = idle_with([build_started()]).await;
    harness.offer(build_notification()).await;
    harness
        .offer(error_frame("a-limit", "server_error", Value::Null))
        .await;
    assert_continuations(&harness, 1);
    let arrived_at = harness.now();
    let message = concat!(
        "API Error: 503 [cpa/claude-opus-5-5] [429]: ",
        r#"{"type":"error","error":{"type":"rate_limit_error","#,
        r#""message":"All credentials are cooling down"}} (reset after 2h54m21s)"#,
    );
    harness.offer(failed_wake(message, 503)).await;
    harness.advance(3_600).await;
    harness.continue_turn("gateway-2", 2).await;
    let terminal = harness.terminals().swap_remove(1);
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["class"], "usage_limit");
    let resets_at = arrived_at + (2 * 3_600 + 54 * 60 + 21) * 1_000;
    assert_eq!(
        terminal["failure"]["resetAt"],
        json!(ortres_provider::claude_result_failure::iso_from_epoch_ms(
            resets_at
        ))
    );
}

fn suggestion(uuid: &str, text: &str) -> Value {
    json!({
        "type": "prompt_suggestion",
        "suggestion": text,
        "uuid": uuid,
        "session_id": NATIVE_SESSION,
    })
}

// 18900: "leaves buffered wake messages for the continuation queued behind a user turn"
#[tokio::test(start_paused = true)]
async fn a_user_turn_leaves_the_wake_to_its_queued_continuation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    std::fs::write(&path, "{}").unwrap();
    let mut options = Options::default();
    options.settings.launch_args = format!("--settings \"{}\"", path.display());
    let harness = start_with(options, "Run the build in the background.").await;
    harness.offer_all([build_started(), first_result()]).await;
    offer_each(&harness, [build_notification(), wake_result()]).await;
    assert_continuations(&harness, 1);

    std::fs::remove_file(&path).unwrap();
    harness
        .user_turn("user", 2, "How is the build going?")
        .await;
    assert_eq!(harness.offered().len(), 2);
    assert_eq!(harness.terminals().len(), 1);
    assert!(harness.has_background_work().await);
    let answer = "The build passed; nothing else pending.";
    harness.offer(result_frame("r-2", answer)).await;
    assert_eq!(harness.terminals()[1]["status"], "completed");
    assert!(!shows(&harness, WAKE_TEXT));

    harness.continue_turn("wake", 3).await;
    assert_eq!(harness.terminals()[2]["status"], "completed");
    assert_eq!(harness.offered().len(), 2);
    assert!(shows(&harness, WAKE_TEXT));
    let names_the_task = |event: &Value| {
        event["type"] != "provider_thread.updated" && event.to_string().contains(TASK)
    };
    assert!(!harness.events().iter().any(names_the_task));
    assert!(!harness.has_background_work().await);

    // The continuation settled with no result of its own, so a late suggestion belongs to B.
    harness
        .offer(suggestion("s-1", "Check the build logs"))
        .await;
    harness.user_turn("ship", 4, "Ship it.").await;
    harness.offer(result_frame("r-4", "Shipped.")).await;
    assert_eq!(harness.terminals().len(), 4);
    harness
        .offer(suggestion("s-2", "Open the release notes"))
        .await;
    let suggestions: Vec<(Value, Value)> = harness
        .events_of("prompt_suggestion.updated")
        .iter()
        .map(|event| (event["runId"].clone(), event["text"].clone()))
        .collect();
    assert_eq!(
        suggestions,
        [(json!("run-ship"), json!("Open the release notes"))]
    );
}

/// A wake that waits for its run, and the turn of the user it was folded into.
async fn with_absorbed_wake(started: impl IntoIterator<Item = Value>) -> Harness {
    let mut frames: Vec<Value> = started.into_iter().collect();
    frames.push(build_notification());
    let harness = idle_with(frames).await;
    offer_each(&harness, [init("init-wake"), wake_assistant()]).await;
    assert_continuations(&harness, 1);
    // Claude folds this prompt into the wake turn it already opened, so one result ends both.
    harness
        .user_turn("user", 2, "Any update on the pull request?")
        .await;
    assert_eq!(harness.offered().len(), 2);
    harness
}

fn absorbing_result() -> Value {
    result_frame("r-2", "Checks passed and the pull request is up to date.")
}

// 19044: "settles a continuation whose wake turn a user turn absorbed"
#[tokio::test(start_paused = true)]
async fn settles_a_continuation_whose_wake_a_user_turn_absorbed() {
    let harness = with_absorbed_wake([build_started()]).await;
    harness.offer(absorbing_result()).await;
    assert_eq!(harness.terminals().len(), 2);
    harness.continue_turn("wake", 3).await;
    assert_eq!(harness.terminals()[2]["status"], "completed");
    assert!(shows(&harness, WAKE_TEXT));
}

// 19121: "offers a later wake when a wake a user turn absorbed is cancelled %s that turn ends"
#[tokio::test(start_paused = true)]
async fn offers_a_later_wake_after_an_absorbed_one_is_cancelled() {
    for before in [true, false] {
        let harness = with_absorbed_wake([build_started(), second_started()]).await;
        if before {
            retire(&harness, 0).await;
        }
        harness.offer(absorbing_result()).await;
        assert_eq!(harness.terminals().len(), 2);
        if !before {
            retire(&harness, 0).await;
        }
        offer_each(&harness, [second_ended(), init("init-second")]).await;
        assert_continuations(&harness, 2);
    }
}

// 19209: "ignores a zero-turn task-notification origin result during a normal user turn"
#[tokio::test(start_paused = true)]
async fn a_stale_notification_result_does_not_end_a_user_turn() {
    let harness = start_with(Options::default(), "Continue after interrupt.").await;
    assert_eq!(harness.offered().len(), 1);
    let stale = "Stale task-notification origin text that must not appear.";
    let probe = "Probe after stale task-notification result.";
    let recovery = "Recovered after the interrupt; continuing.";
    // After interrupt recovery, stale task notifications and their results can precede the root
    // stream.
    offer_each(
        &harness,
        [
            with(
                ended("task-stale-stopped", "toolu-stale-stopped", ""),
                json!({ "status": "stopped" }),
            ),
            with(empty_notified("r-stale"), json!({ "result": stale })),
            assistant_frame("a-probe", probe),
        ],
    )
    .await;
    assert!(shows(&harness, probe));
    assert_eq!(harness.terminals().len(), 0);
    assert!(!shows(&harness, stale));
    harness
        .offer_all([
            assistant_frame("a-recovery", recovery),
            result_frame("r-recovery", recovery),
        ])
        .await;
    assert_eq!(harness.terminals()[0]["status"], "completed");
    assert!(shows(&harness, recovery));
    assert!(!shows(&harness, stale));
}

fn idle_user_frame(uuid: &str, content: &str) -> Value {
    json!({
        "type": "user",
        "message": { "role": "user", "content": content },
        "parent_tool_use_id": null,
        "uuid": uuid,
        "session_id": NATIVE_SESSION,
    })
}

// 19292: "does not count the echo of a live model switch as background work"
#[tokio::test(start_paused = true)]
async fn the_echo_of_a_model_switch_is_no_background_work() {
    // As the CLI does, answer set_model with its echo before the next turn attaches.
    let harness = Harness::with(Options {
        answer: Arc::new(|request| match request["subtype"].as_str() {
            Some("set_model") => {
                let model = request["model"].as_str().unwrap();
                let text =
                    format!("<local-command-stdout>Set model to `{model}`</local-command-stdout>");
                let echo = with(idle_user_frame("echo", &text), json!({ "isReplay": true }));
                Reply::After(echo)
            }
            _ => Reply::Success(json!({})),
        }),
        ..Options::default()
    })
    .await;
    for (ordinal, model) in [(1, "claude-opus-5-5"), (2, "claude-sonnet-4-6")] {
        let mut turn = harness.turn(&format!("model-{ordinal}"), ordinal, "Request");
        turn["modelSelection"] = json!({ "instanceId": DRIVER, "model": model });
        harness.start(turn).await.unwrap();
        harness.finish(&format!("model-result-{ordinal}")).await;
    }
    let changes = harness.requested("set_model");
    assert_eq!(changes.last().unwrap()["model"], "claude-sonnet-4-6");
    assert_continuations(&harness, 0);
    assert!(!harness.has_background_work().await);
    // A root user frame the CLI produced on its own still marks a wake.
    harness
        .offer(idle_user_frame("own", "A background task finished."))
        .await;
    assert!(harness.has_background_work().await);
}

// 19356: "emits one interrupted terminal for a positive task-notification result racing interrupt"
#[tokio::test(start_paused = true)]
async fn a_notification_result_that_races_a_stop_ends_the_turn_once() {
    let harness = start_with(
        Options {
            close_delay: Duration::from_millis(500),
            ..Options::default()
        },
        "Stop this task.",
    )
    .await;
    let late = with(
        notified(result_frame("r-late", "Late result after interrupt.")),
        json!({ "num_turns": 7 }),
    );
    let (stopped, ()) = tokio::join!(harness.interrupt("card", false), async {
        harness.settle().await;
        harness.offer(late).await;
    });
    stopped.unwrap();
    harness.settle().await;
    let terminals = harness.terminals();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "interrupted");
}

// 19418: "settles a continuation turn immediately when no wake output is buffered"
#[tokio::test(start_paused = true)]
async fn a_continuation_without_a_wake_settles_at_once() {
    let harness = Harness::new().await;
    harness.continue_turn("wake", 1).await;
    assert_eq!(harness.terminals()[0]["status"], "completed");
    assert_eq!(harness.offered(), Vec::<Value>::new());
}

// 19564: "keeps the wake run open for the turn Claude opens right after $label"
#[tokio::test(start_paused = true)]
async fn the_wake_run_waits_for_the_turn_opened_after_an_empty_one() {
    let subagents = [
        ("task-wake-pair-a", "toolu_wake_pair_a"),
        ("task-wake-pair-b", "toolu_wake_pair_b"),
    ];
    for quota_failure_first in [false, true] {
        let started = subagents.map(|(task, tool_use)| subagent_started(task, tool_use));
        let harness = idle_with(started).await;
        // Both subagents end together. Claude runs an empty turn for the first notification and
        // opens the real one a millisecond later, all before the wake run attaches.
        let mut frames: Vec<Value> = subagents
            .iter()
            .map(|(task, tool_use)| ended(task, tool_use, "AUDITED"))
            .collect();
        // A rejected wake that precedes the empty turn must not settle the run the live turn owns.
        if quota_failure_first {
            frames.push(error_frame("a-limit", "rate_limit", Value::Null));
            frames.push(failed_wake(USAGE_LIMIT, 429));
        }
        frames.extend([init("init-1"), empty_notified("r-empty"), init("init-2")]);
        harness.offer_all(frames).await;
        assert_continuations(&harness, 1);

        harness.continue_turn("pair-2", 2).await;
        // Claude is still thinking, so the run stays working rather than settling with nothing.
        assert_eq!(harness.terminals().len(), 1);
        offer_each(&harness, [wake_assistant(), wake_result()]).await;
        assert_eq!(harness.terminals()[1]["status"], "completed");
        assert_continuations(&harness, 1);
        let messages = harness.events_of("message.updated");
        assert!(messages.iter().any(|event| {
            event["message"]["runId"] == "run-pair-2" && event["message"]["text"] == WAKE_TEXT
        }));
    }
}

// 15648: "preserves settled background work until an explicit stop"
#[tokio::test(start_paused = true)]
async fn settled_background_work_lives_until_a_stop() {
    let harness = idle_with([build_started()]).await;
    assert_eq!(harness.roster()[0]["taskId"], TASK);
    assert!(harness.has_background_work().await);
    let settled = harness.latest_thread();
    let replacement = with(
        harness.turn("replacement", 2, "Continue in a fresh session."),
        json!({ "providerThread": { "nativeThreadRef": { "nativeId": "replacement-session" } } }),
    );
    assert!(harness.start(replacement).await.is_err());
    assert_eq!(lock(&harness.seen).closes, 0);
    assert!(harness.has_background_work().await);
    assert_eq!(harness.latest_thread(), settled);

    harness.interrupt("card", true).await.unwrap();
    harness.settle().await;
    assert_eq!(lock(&harness.seen).closes, 1);
    assert_eq!(marks(&harness.roster()), []);
    assert!(!harness.has_background_work().await);
    assert_continuations(&harness, 0);
}

// 16208: "clears the replaced sibling native thread roster when openQuery switches processes"
#[tokio::test(start_paused = true)]
async fn switching_native_threads_clears_the_replaced_ones_roster() {
    let harness = Harness::new().await;
    let sibling_session = "native-thread-roster-b";
    lock(&harness.seen).fresh_session = Some(sibling_session);
    let sibling = harness
        .session
        .ensure_thread(decode(json!({
            "threadId": "thread-roster-b",
            "modelSelection": model_selection(),
            "runtimePolicy": runtime_policy(CWD),
        })))
        .await
        .unwrap();
    assert_ne!(
        sibling["nativeThreadRef"]["nativeId"],
        harness.thread["nativeThreadRef"]["nativeId"]
    );
    let pending = async |thread: &Value| {
        let pending = harness
            .session
            .has_pending_background_work_for_thread(thread.clone(), None);
        pending.unwrap().await
    };
    harness
        .user_turn("roster-a", 1, "Background work on A.")
        .await;
    harness
        .offer_all([
            task_started("task-roster-a", "toolu-roster-a", "work on A", true),
            result_frame("r-a", "A settled with background work."),
        ])
        .await;
    assert_eq!(harness.terminals()[0]["status"], "completed");
    assert_eq!(
        harness.roster(),
        [json!({
            "taskId": "task-roster-a",
            "description": "work on A",
            "kind": "command",
            "nativeItemId": "toolu-roster-a",
        })]
    );
    assert!(harness.has_background_work().await);
    assert!(pending(&harness.thread).await);
    assert!(!pending(&sibling).await);

    let turn = with(
        harness.turn("roster-b", 1, "Background work on B."),
        json!({
            "threadId": "thread-roster-b",
            "appThread": { "id": "thread-roster-b" },
            "providerThread": with(sibling.clone(), json!({ "status": "active" })),
        }),
    );
    harness.start(turn).await.unwrap();
    harness.settle().await;
    assert_eq!(harness.processes(), 2);
    let last_update = |thread: &Value| {
        let mut updates = harness.events_of("provider_thread.updated");
        updates.retain(|event| event["providerThread"]["id"] == thread["id"]);
        updates.pop().unwrap()["providerThread"].take()
    };
    let replaced = last_update(&harness.thread);
    assert_eq!(replaced["status"], "idle");
    assert_eq!(replaced["pendingBackgroundTasks"], json!([]));
    assert!(!pending(&harness.thread).await);

    let on_sibling = |frame: Value| with(frame, json!({ "session_id": sibling_session }));
    let started = task_started("task-roster-b", "toolu-roster-b", "work on B", true);
    harness.offer(on_sibling(started)).await;
    assert!(pending(&sibling).await);
    assert!(harness.has_background_work().await);
    assert!(!pending(&harness.thread).await);

    let failed = with(
        result_frame("r-b", "B failed"),
        json!({
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": ["B failed"],
            "terminal_reason": "model_error",
        }),
    );
    harness.offer(on_sibling(failed)).await;
    assert_eq!(harness.terminals()[1]["status"], "failed");
    assert_eq!(
        last_update(&sibling)["pendingBackgroundTasks"],
        json!([{
            "taskId": "task-roster-b",
            "description": "work on B",
            "kind": "command",
            "nativeItemId": "toolu-roster-b",
        }])
    );
    assert!(!pending(&harness.thread).await);
    assert!(pending(&sibling).await);
    assert!(harness.has_background_work().await);
}

/// A Stop closes the first process, and a turn that arrives meanwhile replaces it. The adapter
/// lets the first process end before it starts the second.
async fn stop_raced_by_a_turn() -> Harness {
    let harness = start_with(
        Options {
            close_delay: Duration::from_millis(500),
            ..Options::default()
        },
        "Audit the last commits in the background.",
    )
    .await;
    harness
        .offer_all([
            subagent_started("raced-agent", "toolu-raced-agent"),
            result_frame("r-1", "Launched the audit."),
        ])
        .await;
    assert_eq!(
        subagent_statuses(&harness, "raced-agent").pop(),
        Some(json!("running"))
    );
    race_stop(&harness, "card", "b", 2).await;
    harness
        .offer(subagent_started("own-agent", "toolu-own-agent"))
        .await;
    assert_eq!(
        subagent_statuses(&harness, "own-agent").pop(),
        Some(json!("running"))
    );
    harness
}

async fn race_stop(harness: &Harness, stopped: &str, next: &str, ordinal: u64) {
    let processes = harness.processes();
    let (stop, ()) = tokio::join!(harness.interrupt(stopped, true), async {
        harness.settle().await;
        harness.user_turn(next, ordinal, "Carry on.").await;
    });
    stop.unwrap();
    assert_eq!(harness.processes(), processes + 1);
}

// 19859: "ends a subagent whose process a Stop closed while a new turn replaced it"
#[tokio::test(start_paused = true)]
async fn a_replaced_process_ends_its_subagent() {
    let harness = stop_raced_by_a_turn().await;
    harness.offer(result_frame("r-2", "Resumed.")).await;
    assert_eq!(harness.terminals().len(), 2);
    assert_eq!(
        subagent_statuses(&harness, "raced-agent").pop(),
        Some(json!("cancelled"))
    );
    assert_eq!(
        subagent_statuses(&harness, "own-agent").pop(),
        Some(json!("running"))
    );
}

pub(super) async fn stop_subagent(harness: &Harness, task: &str) -> Result<Option<Value>, String> {
    let input = decode(json!({
        "providerThread": with(harness.latest_thread(), json!({ "status": "active" })),
        "nativeTaskId": task,
    }));
    let stopped = harness.session.stop_subagent(input).unwrap().await;
    stopped
        .map(|outcome| outcome.map(|outcome| serde_json::to_value(outcome).unwrap()))
        .map_err(|error| shown_failure(&error))
}

// 19897: "stops a subagent whose process a Stop closed while a new turn replaced it"
#[tokio::test(start_paused = true)]
async fn a_subagent_of_a_replaced_process_is_already_stopped() {
    let harness = stop_raced_by_a_turn().await;
    let stopped = stop_subagent(&harness, "raced-agent").await.unwrap();
    assert_eq!(stopped.unwrap()["status"], "cancelled");
}

// 19927: "leaves a stopping replacement's subagent to that replacement's exit"
#[tokio::test(start_paused = true)]
async fn each_process_ends_only_its_own_subagents() {
    let harness = stop_raced_by_a_turn().await;
    let last = |task: &str| subagent_statuses(&harness, task).pop();
    harness.offer(result_frame("r-2", "Done.")).await;
    assert_eq!(last("raced-agent"), Some(json!("cancelled")));
    assert_eq!(last("own-agent"), Some(json!("running")));
    race_stop(&harness, "b", "c", 3).await;
    harness.offer(result_frame("r-3", "Done.")).await;
    assert_eq!(last("own-agent"), Some(json!("cancelled")));
    assert_eq!(subagent_statuses(&harness, "own-agent").len(), 2);
    harness.user_turn("d", 4, "Carry on.").await;
    harness.offer(result_frame("r-4", "Done.")).await;
    assert_eq!(harness.terminals().len(), 4);
}

/// A turn whose thinking option only a new process can take.
fn restart_turn(harness: &Harness, attempt: &str, ordinal: u64) -> Value {
    with(
        harness.turn(attempt, ordinal, "Continue on another model."),
        json!({
            "modelSelection": {
                "model": "claude-haiku-4-5-20251001",
                "options": [{ "id": "thinking", "value": false }],
            },
            "providerThread": { "status": "active" },
        }),
    )
}

// 23226: "resets Waiting roster and wake eligibility when the CLI process is replaced"
#[tokio::test(start_paused = true)]
async fn a_new_process_owes_no_wake_of_the_old_one() {
    let harness = idle_with([build_started(), roster_frame("empty", &[])]).await;
    assert!(!harness.has_background_work().await);
    harness
        .start(restart_turn(&harness, "reset-b", 2))
        .await
        .unwrap();
    harness.settle().await;
    assert_eq!(harness.processes(), 2);
    assert!(!harness.has_background_work().await);
    let shown = harness.latest_thread();
    assert_eq!(shown["status"], "active");
    assert_eq!(marks(&harness.roster()), []);
    harness.offer(build_notification()).await;
    assert_continuations(&harness, 0);
    assert_eq!(harness.finish("r-2").await, "completed");
}

// 23405: "preserves buffered local_bash notification classification across model/policy query
// replacement"
#[tokio::test(start_paused = true)]
async fn a_buffered_notification_survives_a_new_process() {
    let harness = idle_with([build_started()]).await;
    assert!(harness.has_background_work().await);
    harness.offer(build_notification()).await;
    assert_continuations(&harness, 0);
    harness
        .start(restart_turn(&harness, "replace-user", 2))
        .await
        .unwrap();
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.finish("r-2").await, "completed");
    assert!(!harness.has_background_work().await);
    assert_continuations(&harness, 0);
    harness.offer(wake_result()).await;
    assert_continuations(&harness, 1);
    assert_eq!(harness.continuations()[0].detail.as_deref(), Some(SUMMARY));
    let continuation = with(
        restart_turn(&harness, "replace-wake", 3),
        json!({ "message": { "createdBy": "agent", "creationSource": "provider" } }),
    );
    harness.start(continuation).await.unwrap();
    harness.settle().await;
    assert_eq!(harness.terminals().len(), 3);
    assert!(shows(&harness, WAKE_TEXT));
    assert_eq!(harness.events_of("subagent.updated"), Vec::<Value>::new());
    for event in harness.events() {
        assert!(event["type"] != "node.updated" || event["node"]["kind"] != "subagent");
        let is_roster = event["type"] == "provider_thread.updated";
        assert!(is_roster || !event.to_string().contains(TASK));
    }
    assert!(!harness.has_background_work().await);
}

// 23593: "refuses a thinking change that would kill a running background subagent"
#[tokio::test(start_paused = true)]
async fn refuses_a_change_that_would_end_a_running_subagent() {
    let harness = idle_with([subagent_started("task-running", "toolu-running")]).await;
    let pending = async |thread: Value, include_subagents: bool| {
        let options = decode(json!({ "includeSubagents": include_subagents }));
        let pending = harness
            .session
            .has_pending_background_work_for_thread(thread, Some(options));
        pending.unwrap().await
    };
    assert!(!pending(harness.thread.clone(), false).await);
    assert!(pending(harness.thread.clone(), true).await);
    let sibling = with(
        harness.thread.clone(),
        json!({ "nativeThreadRef": { "nativeId": "sibling-native-session" } }),
    );
    assert!(!pending(sibling, true).await);

    let refused = harness
        .start(restart_turn(&harness, "switch-b", 2))
        .await
        .unwrap_err();
    assert_eq!(
        shown_failure(&refused),
        "Claude is still running background agents or commands, and this model or setting change would end them. Wait for them to finish, or press Stop, then send the message again."
    );
    assert_eq!(harness.processes(), 1);
    harness.interrupt("card", true).await.unwrap();
    harness
        .start(restart_turn(&harness, "switch-c", 2))
        .await
        .unwrap();
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.finish("r-2").await, "completed");
    harness.user_turn("switch-d", 3, "Switch back.").await;
    assert_eq!(harness.processes(), 3);
}

// 23791: "keeps the live process when its replacement cannot read the append file"
#[tokio::test(start_paused = true)]
async fn an_unreadable_append_file_leaves_the_live_process() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("rules.md");
    std::fs::write(&path, "File sentinel\n").unwrap();
    let mut options = Options::default();
    options.settings.launch_args = "--append-system-prompt-file rules.md".to_owned();
    let harness = Harness::with(options).await;
    let cwd = directory.path().to_string_lossy().into_owned();
    let in_folder = |turn: Value| with(turn, json!({ "runtimePolicy": { "cwd": cwd } }));
    let turn = harness.turn("append-a", 1, "What is the sentinel?");
    harness.start(in_folder(turn)).await.unwrap();
    assert_eq!(harness.finish("r-1").await, "completed");
    std::fs::remove_file(&path).unwrap();
    // A thinking change cannot apply live, so this turn must replace the process.
    let refused = harness
        .start(in_folder(restart_turn(&harness, "append-b", 2)))
        .await
        .unwrap_err();
    let message = shown_failure(&refused);
    assert!(message.contains("rules.md"), "{message}");
    assert_eq!(harness.processes(), 1);
    assert_eq!(lock(&harness.seen).closes, 0);
}

// 23933: "keeps the process and its roster when a model change meets a running background shell"
#[tokio::test(start_paused = true)]
async fn a_refused_model_change_keeps_the_background_shell() {
    let harness = idle_with([build_started()]).await;
    assert!(harness.has_background_work().await);
    let refused = harness.start(restart_turn(&harness, "refused-b", 2)).await;
    assert!(refused.is_err());
    assert_eq!(harness.processes(), 1);
    assert_eq!(lock(&harness.seen).closes, 0);
    assert_eq!(marks(&harness.roster()), [(TASK, false)]);
    assert!(harness.has_background_work().await);
}
