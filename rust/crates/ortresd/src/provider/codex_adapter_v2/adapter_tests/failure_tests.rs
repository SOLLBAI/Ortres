//! Provider retries, models at capacity and how failed runs end, and the suggestion after a good one.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::ready;
use ortres_provider::provider_adapter_input::{
    PromptSuggestionsFlag, ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
};
use ortres_provider::provider_options::{OptionValue, ProviderOptionSelection};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::sleep;

use super::super::params::CODEX_PROMPT_SUGGESTION_PROMPT;
use super::harness::{
    Entry, Harness, Setup, answer, delayed, exchange, expect, held, labelled, model_selection,
    notify, of_type, preamble, refuse, replay_turn, turn_completed, turn_items, with_id,
};

const THREAD: &str = "failure-thread";
const TURN: &str = "failure-turn";
pub const PROMPT: &str = "Continue.";
const RESET_AT: &str = "2033-05-19T07:20:00.000Z";

pub fn failed(thread: &str, turn: &str, error: &Value) -> Entry {
    let mut native = replay_turn(turn, "failed");
    native["error"] = error.clone();
    notify(
        "turn/completed",
        json!({ "threadId": thread, "turn": native }),
    )
}

fn error(thread: &str, turn: &str, will_retry: bool, error: &Value) -> Entry {
    notify(
        "error",
        json!({
            "threadId": thread,
            "turnId": turn,
            "willRetry": will_retry,
            "error": error,
        }),
    )
}

/// The `turn/start` of a next attempt, which sends no message again.
pub fn retry_start(id: u64, thread: &str) -> Entry {
    let mut start = preamble(thread, "", "").swap_remove(5);
    if let Entry::Expect(frame) = &mut start {
        frame["id"] = json!(id);
        frame["params"]["input"] = json!([]);
    }
    start
}

fn started(thread: &str, turn: &str) -> Entry {
    notify(
        "turn/started",
        json!({ "threadId": thread, "turn": replay_turn(turn, "inProgress") }),
    )
}

pub fn turn_answer(id: u64, turn: &str) -> Entry {
    answer(
        id,
        "turn/start",
        json!({ "turn": replay_turn(turn, "inProgress") }),
    )
}

fn interrupted(id: u64, thread: &str, turn: &str) -> [Entry; 2] {
    exchange(
        id,
        "turn/interrupt",
        json!({ "threadId": thread, "turnId": turn }),
        json!({ "result": {} }),
    )
}

fn capacity_error() -> Value {
    json!({
        "message": "Selected model is at capacity. Please try a different model.",
        "codexErrorInfo": "serverOverloaded",
    })
}

fn retries(events: &[Value]) -> Vec<Value> {
    turn_items(events, "error")
}

fn running_turns(events: &[Value]) -> usize {
    of_type(events, "provider_turn.updated")
        .iter()
        .filter(|event| event["providerTurn"]["status"] == "running")
        .count()
}

/// Waits until a retry was shown this many times.
pub async fn retrying(harness: &Harness, count: usize) -> Value {
    let running = |events: &[Value]| -> Vec<Value> {
        let rows = retries(events).into_iter();
        rows.filter(|row| row["status"] == "running").collect()
    };
    harness
        .until_events(|events| running(events).len() >= count)
        .await;
    running(&harness.events()).swap_remove(count - 1)
}

async fn turn_begins(harness: &Harness, turn: &str) {
    harness
        .until_events(|events| {
            of_type(events, "provider_turn.updated")
                .iter()
                .any(|event| event["providerTurn"]["nativeTurnRef"]["nativeId"] == turn)
        })
        .await;
}

fn steer(input: ProviderAdapterV2TurnInput, turn: &str, text: &str) -> ProviderAdapterV2SteerInput {
    let mut message = input.message;
    message.text = text.to_owned();
    ProviderAdapterV2SteerInput {
        thread_id: input.thread_id,
        run_id: input.run_id,
        provider_thread: input.provider_thread,
        provider_turn_id: derive::provider_turn("codex", turn),
        message,
        model_selection: None,
        app_context: None,
    }
}

/// `makeCodexTestTurnInput` for the thread's second run.
fn second_turn(harness: &Harness, attempt_id: &str, text: &str) -> ProviderAdapterV2TurnInput {
    let mut input = harness.turn(attempt_id, text);
    input.run_ordinal = 2;
    input.provider_turn_ordinal = 2;
    input
}

fn capacity_delay(attempt: u32) -> u64 {
    (2_000 * 2_u64.pow(attempt - 1)).min(30_000)
}

/// The script of one row of the capacity table.
pub fn capacity_script(outcome: &str) -> Vec<Entry> {
    let native = |attempt: u32| format!("{THREAD}-{attempt}");
    let failure = |attempt: u32| {
        [
            error(THREAD, &native(attempt), false, &capacity_error()),
            failed(THREAD, &native(attempt), &capacity_error()),
        ]
    };
    let mut entries = preamble(THREAD, &native(0), PROMPT);
    let changes_tier = outcome == "keep-changed-tier";
    if changes_tier {
        entries.extend(exchange(
            4,
            "thread/settings/update",
            json!({ "threadId": THREAD, "serviceTier": "fast" }),
            json!({ "result": {} }),
        ));
    }
    if outcome == "completion-only" {
        entries.extend([failure(0)[1].clone(), failure(0)[1].clone()]);
    } else {
        entries.extend(failure(0));
    }
    let renames = outcome == "started-first";
    if renames {
        entries.extend(exchange(
            4,
            "thread/name/set",
            json!({ "threadId": THREAD, "name": "Renamed" }),
            json!({ "result": {} }),
        ));
    }
    for attempt in 1..=capacity_retries(outcome) {
        let id = 3 + u64::from(attempt) + u64::from(changes_tier || renames);
        let turn = native(attempt);
        let mut start = retry_start(id, THREAD);
        if let (true, Entry::Expect(frame)) = (changes_tier, &mut start) {
            frame["params"]["serviceTier"] = json!("fast");
        }
        let begins = started(THREAD, &turn);
        let answered = turn_answer(id, &turn);
        entries.push(start);
        match outcome {
            "start-fails" => entries.push(refuse(id, "turn/start", -32603, "Start failed")),
            "started-first" => entries.extend([begins, answered]),
            "completed-first" => {
                entries.extend([begins, turn_completed(THREAD, &turn, "completed"), answered]);
            }
            "new-run" => {
                entries.extend([begins, turn_completed(THREAD, &turn, "completed")]);
                let next = preamble(THREAD, &native(2), "Next task.");
                entries.extend([with_id(&next[5], 5), with_id(&next[6], 5), next[7].clone()]);
                entries.extend(failure(2));
                entries.push(answered);
            }
            "stop-starting" => {
                entries.push(labelled("late start", begins));
                entries.extend(interrupted(5, THREAD, &turn));
                entries.push(answered);
            }
            _ => entries.extend([answered, begins]),
        }
        match outcome {
            "exhaust" => entries.extend(failure(attempt)),
            "recover" | "keep-changed-tier" | "completion-only" | "started-first" => {
                entries.push(turn_completed(THREAD, &turn, "completed"));
            }
            "stop-starting" => entries.push(turn_completed(THREAD, &turn, "interrupted")),
            "stop-continued" => {
                entries.extend(interrupted(5, THREAD, &turn));
                entries.push(turn_completed(THREAD, &turn, "interrupted"));
            }
            "steer" => {
                entries.extend(exchange(
                    5,
                    "turn/steer",
                    json!({
                        "threadId": THREAD,
                        "expectedTurnId": turn,
                        "input": [{ "type": "text", "text": "Use the smaller change." }],
                    }),
                    json!({ "result": { "turnId": turn } }),
                ));
                entries.push(turn_completed(THREAD, &turn, "completed"));
            }
            _ => {}
        }
    }
    entries
}

fn capacity_retries(outcome: &str) -> u32 {
    match outcome {
        "exhaust" => 5,
        "stop" => 0,
        _ => 1,
    }
}

// CodexAdapterV2.test.ts:5558
#[tokio::test(start_paused = true)]
async fn retries_a_turn_at_capacity() {
    for (outcome, status) in [
        ("recover", "completed"),
        ("completion-only", "completed"),
        ("exhaust", "failed"),
        ("stop", "interrupted"),
        ("stop-continued", "interrupted"),
        ("stop-starting", "interrupted"),
        ("started-first", "completed"),
        ("completed-first", "completed"),
        ("new-run", "completed"),
        ("steer", "completed"),
        ("start-fails", "failed"),
        ("keep-changed-tier", "completed"),
    ] {
        let first = format!("{THREAD}-0");
        let harness = Setup::new(&format!("capacity-{outcome}"), capacity_script(outcome))
            .gate(delayed(&[("late start", 1_000)]))
            .start()
            .await;
        let input = harness.turn("capacity-attempt", PROMPT);
        harness.session.start_turn(input.clone()).await.unwrap();
        if outcome == "keep-changed-tier" {
            turn_begins(&harness, &first).await;
            let mut selection = model_selection();
            selection.options = Some(vec![ProviderOptionSelection {
                id: "serviceTier".to_owned(),
                value: OptionValue::String("fast".to_owned()),
            }]);
            harness
                .session
                .apply_model_selection(ProviderAdapterV2ApplyModelSelectionInput {
                    provider_thread: harness.provider_thread.clone(),
                    model_selection: selection,
                })
                .await;
        }
        for attempt in 1..=capacity_retries(outcome).max(1) {
            let shown = retrying(&harness, attempt as usize).await;
            assert_eq!(
                shown["retry"],
                json!({
                    "attempt": attempt,
                    "maxAttempts": 5,
                    "retryDelayMs": capacity_delay(attempt),
                }),
                "{outcome}"
            );
            assert_eq!(harness.terminals(), Vec::<Value>::new(), "{outcome}");
            match outcome {
                "stop" => harness.interrupt(&first).await.unwrap(),
                "started-first" => {
                    harness
                        .session
                        .apply_thread_title(ProviderAdapterV2ApplyThreadTitleInput {
                            provider_thread: harness.provider_thread.clone(),
                            title: "Renamed".to_owned(),
                        })
                        .await;
                }
                "steer" => harness
                    .session
                    .steer_turn(steer(input.clone(), &first, "Use the smaller change."))
                    .await
                    .unwrap(),
                "stop-starting" => {
                    harness.until_sent("turn/start", 2).await;
                    harness.interrupt(&first).await.unwrap();
                }
                "stop-continued" => {
                    turn_begins(&harness, &format!("{THREAD}-1")).await;
                    harness.interrupt(&first).await.unwrap();
                }
                _ => {}
            }
        }
        harness.await_terminals(1).await;
        assert_eq!(harness.terminal_statuses(), [status], "{outcome}");
        if outcome == "new-run" {
            let next = second_turn(&harness, "capacity-next-task", "Next task.");
            harness.session.start_turn(next).await.unwrap();
            let shown = retrying(&harness, 2).await;
            assert_eq!(shown["retry"]["attempt"], 1);
            continue;
        }
        // A retry that a Stop prevented would start within this time.
        sleep(Duration::from_secs(40)).await;
        assert_eq!(harness.terminals().len(), 1, "{outcome}");
        let attempts = 1 + capacity_retries(outcome) as usize;
        assert_eq!(
            harness.seen.params_of("turn/start").len(),
            attempts,
            "{outcome}"
        );
        let events = harness.events();
        let running = if outcome == "start-fails" {
            1
        } else {
            attempts
        };
        assert_eq!(running_turns(&events), running, "{outcome}");
        let rows = retries(&events);
        let last = rows.last().unwrap();
        assert!(
            ["completed", "failed", "interrupted"].contains(&last["status"].as_str().unwrap()),
            "{outcome}: {last}"
        );
        assert!(
            rows.iter().all(|row| row["id"] == last["id"]),
            "{outcome}: {rows:#?}"
        );
    }
}

fn disconnected(message: &str, details: &str, status: Value) -> Value {
    json!({
        "message": message,
        "additionalDetails": details,
        "codexErrorInfo": { "responseStreamDisconnected": { "httpStatusCode": status } },
    })
}

fn command(event: &str) -> Entry {
    let completed = event == "completed";
    notify(
        &format!("item/{event}"),
        json!({
            "threadId": THREAD,
            "turnId": TURN,
            "startedAtMs": 1_782_622_445_000_u64,
            "completedAtMs": 1_782_622_445_010_u64,
            "item": {
                "type": "commandExecution",
                "id": "command-after-retry",
                "command": "pwd",
                "cwd": "/workspace",
                "processId": "42",
                "source": "unifiedExecStartup",
                "status": if completed { "completed" } else { "inProgress" },
                "commandActions": [{ "type": "unknown", "command": "pwd" }],
                "aggregatedOutput": completed.then_some("/workspace\n"),
                "exitCode": completed.then_some(0),
                "durationMs": completed.then_some(10),
            },
        }),
    )
}

// CodexAdapterV2.test.ts:6123
#[tokio::test]
async fn resolves_a_retry_once_the_provider_goes_on() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    let first = disconnected(
        "Reconnecting... 2/5",
        "The response stream disconnected.",
        json!(529),
    );
    let waiting = disconnected(
        "Reconnecting... waiting for network",
        "Connection failed: error sending request",
        Value::Null,
    );
    entries.push(error(THREAD, TURN, true, &first));
    entries.push(error(THREAD, TURN, true, &waiting));
    entries.push(command("started"));
    entries.push(command("completed"));
    entries.push(turn_completed(THREAD, TURN, "completed"));
    let harness = Setup::new("provider-retry", entries).start().await;
    harness.run_turn("provider-retry-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let events = harness.events();
    let rows = retries(&events);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["status"], "running");
    assert_eq!(rows[0]["failure"]["code"], "responseStreamDisconnected");
    assert_eq!(
        rows[0]["retry"],
        json!({ "attempt": 2, "maxAttempts": 5, "retryDelayMs": null })
    );
    assert_eq!(
        rows[1]["retry"],
        json!({ "attempt": 3, "maxAttempts": null, "retryDelayMs": null })
    );
    assert_eq!(rows[2]["id"], rows[0]["id"]);
    assert_eq!(rows[2]["status"], "completed");
    assert_eq!(rows[2]["title"], "Provider recovered");
    let position = |found: &dyn Fn(&Value) -> bool| events.iter().position(found).unwrap();
    let recovered = position(&|event| {
        event["turnItem"]["type"] == "error" && event["turnItem"]["status"] == "completed"
    });
    let resumed = position(&|event| {
        event["turnItem"]["type"] == "command_execution" && event["turnItem"]["input"] == "pwd"
    });
    let terminal = position(&|event| event["type"] == "turn.terminal");
    assert!(recovered < resumed && resumed < terminal);
}

// CodexAdapterV2.test.ts:6289
#[tokio::test]
async fn orders_a_later_failure_after_the_progress_of_its_turn() {
    for tail in ["retry", "failure"] {
        let notice = disconnected(
            "Reconnecting... 1/5",
            "The response stream disconnected.",
            json!(529),
        );
        let mut entries = preamble(THREAD, TURN, PROMPT);
        entries.push(error(THREAD, TURN, true, &notice));
        entries.push(command("started"));
        entries.push(command("completed"));
        if tail == "retry" {
            entries.push(error(THREAD, TURN, true, &notice));
        }
        let status = if tail == "retry" {
            "completed"
        } else {
            "failed"
        };
        entries.push(turn_completed(THREAD, TURN, status));
        let harness = Setup::new(&format!("later-{tail}"), entries).start().await;
        harness.run_turn("later-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let events = harness.events();
        let rows = retries(&events);
        let command = turn_items(&events, "command_execution").swap_remove(0);
        let (id, ordinal) = if tail == "retry" {
            let last = rows.last().unwrap();
            (last["id"].clone(), last["ordinal"].clone())
        } else {
            let terminal = harness.terminals().swap_remove(0);
            (
                terminal["failureItemId"].clone(),
                terminal["failureItemOrdinal"].clone(),
            )
        };
        assert!(ordinal.as_u64() > command["ordinal"].as_u64(), "{tail}");
        assert!(id.is_string(), "{tail}");
        assert_ne!(id, rows[0]["id"], "{tail}");
    }
}

// CodexAdapterV2.test.ts:6037
#[tokio::test(start_paused = true)]
async fn stops_a_stalled_429_retry_by_its_allowance() {
    struct StalledCase {
        name: &'static str,
        /// `None` when no account read is expected; `Some(None)` refuses it.
        account: Option<Option<Value>>,
        snapshot: Option<Value>,
        details: Option<&'static str>,
        code: Option<&'static str>,
        class: &'static str,
        reset_at: Option<&'static str>,
    }
    let cases = [
        StalledCase {
            name: "account-unavailable",
            account: Some(None),
            snapshot: None,
            details: None,
            code: None,
            class: "provider_error",
            reset_at: None,
        },
        StalledCase {
            name: "expired-snapshot",
            account: Some(None),
            snapshot: Some(limits("codex", 300)),
            details: None,
            code: None,
            class: "provider_error",
            reset_at: None,
        },
        StalledCase {
            name: "exhausted-account",
            account: Some(Some(limits("codex", 2_000_100_000))),
            snapshot: None,
            details: None,
            code: None,
            class: "usage_limit",
            reset_at: Some(RESET_AT),
        },
        StalledCase {
            name: "quota-message",
            account: None,
            snapshot: None,
            details: Some("You’ve hit your usage limit. Try again at Nov 11th, 2033 3:37 PM."),
            code: None,
            class: "usage_limit",
            reset_at: Some("2033-11-11T09:38:00.000Z"),
        },
        StalledCase {
            name: "retry-exhaustion",
            account: Some(None),
            snapshot: None,
            details: None,
            code: Some("responseTooManyFailedAttempts"),
            class: "usage_limit",
            reset_at: None,
        },
    ];
    for case in cases {
        let code = case.code.unwrap_or("responseStreamDisconnected");
        let details = case
            .details
            .unwrap_or("exceeded retry limit, last status: 429 Too Many Requests");
        let error_info = if code == "responseTooManyFailedAttempts" {
            json!({ "responseTooManyFailedAttempts": { "httpStatusCode": 429 } })
        } else {
            json!({ "responseStreamDisconnected": { "httpStatusCode": 429 } })
        };
        let notice = |attempt: u64| {
            error(
                THREAD,
                TURN,
                true,
                &json!({
                    "message": format!("Reconnecting... {attempt}/5"),
                    "additionalDetails": details,
                    "codexErrorInfo": error_info.clone(),
                }),
            )
        };
        let mut entries = preamble(THREAD, TURN, PROMPT);
        entries.push(notice(1));
        if let Some(rate_limits) = &case.snapshot {
            entries.push(snapshot(rate_limits));
        }
        // A later notice in the same retry window must not push the deadline back.
        entries.push(labelled("second notice", notice(2)));
        entries.extend(interrupted(4, THREAD, TURN));
        if let Some(account) = &case.account {
            let read = "account/rateLimits/read";
            entries.push(expect(5, read, Value::Null));
            entries.push(match account {
                Some(rate_limits) => answer(5, read, json!({ "rateLimits": rate_limits })),
                None => refuse(5, read, -32600, "Not signed in."),
            });
        }
        entries.push(turn_completed(THREAD, TURN, "interrupted"));
        let mut setup = Setup::new(&format!("retry-stall-{}", case.name), entries);
        setup.change_options = Some(Box::new(|options| {
            options
                .environment
                .insert("TZ".to_owned(), "Asia/Dhaka".to_owned());
        }));
        let harness = setup
            .gate(delayed(&[("second notice", 300_000)]))
            .start()
            .await;
        harness.run_turn("retry-stall-attempt", PROMPT).await;
        retrying(&harness, 1).await;
        sleep(Duration::from_secs(9 * 60)).await;
        assert_eq!(harness.terminals(), Vec::<Value>::new(), "{}", case.name);
        sleep(Duration::from_secs(59)).await;
        assert_eq!(harness.terminals(), Vec::<Value>::new(), "{}", case.name);
        harness.await_terminals(1).await;
        harness.until_sent("turn/interrupt", 1).await;
        let terminal = harness.terminals().swap_remove(0);
        let failure = &terminal["failure"];
        let expected_message = if case.class == "usage_limit" {
            details.to_owned()
        } else {
            format!("The provider rate-limited the request and the retry timed out.\n{details}")
        };
        assert_eq!(terminal["status"], "failed", "{}", case.name);
        assert_eq!(failure["class"], case.class, "{}", case.name);
        assert_eq!(failure["retryable"], false, "{}", case.name);
        assert_eq!(failure["code"], code, "{}", case.name);
        assert_eq!(
            failure["message"],
            expected_message.as_str(),
            "{}",
            case.name
        );
        assert_eq!(
            failure.get("resetAt").cloned().unwrap_or(Value::Null),
            case.reset_at.map_or(Value::Null, |at| json!(at)),
            "{}",
            case.name
        );
        assert_eq!(terminal["retry"]["attempt"], 2, "{}", case.name);
        assert_eq!(terminal["threadDisposition"], "reusable", "{}", case.name);
        assert_eq!(
            harness.seen.params_of("account/rateLimits/read").len(),
            if case.account.is_some() { 1 } else { 0 },
            "{}",
            case.name
        );
    }
}

fn limits(limit_id: &str, resets_at: u64) -> Value {
    json!({
        "limitId": limit_id,
        "primary": { "usedPercent": 100, "resetsAt": resets_at, "windowDurationMins": 300 },
    })
}

fn snapshot(rate_limits: &Value) -> Entry {
    notify(
        "account/rateLimits/updated",
        json!({ "rateLimits": rate_limits }),
    )
}

/// One row of the table of terminal failures: `class`, then only what differs from
/// `usageLimitExceeded` in a completion without a notice before it.
fn terminal_rows() -> Vec<(&'static str, &'static str, Value)> {
    let sharing_limit = "stream disconnected before completion: The ChatGPT user has reached their Subscription Sharing usage limit. Ask the user to try again after their usage limit resets or use an API key instead.";
    let stream =
        |status: Value| json!({ "responseStreamDisconnected": { "httpStatusCode": status } });
    let exhausted =
        |status: Value| json!({ "responseTooManyFailedAttempts": { "httpStatusCode": status } });
    let long = |end: &str| format!("{}{end}", "Connection lost. ".repeat(300));
    let encrypted = json!({
        "error": {
            "type": "invalid_request_error",
            "code": "invalid_encrypted_content",
            "message": "Encrypted content could not be decrypted or parsed.",
        },
        "headers": { "x-codex-turn-state": "dummy-sensitive" },
        "status": 400,
    });
    let null = Value::Null;
    vec![
        ("first-request-reset", "usage_limit", json!({})),
        ("newer-reset-during-read", "usage_limit", json!({})),
        ("replacement", "provider_error", json!({ "notice": true })),
        ("late-reset", "usage_limit", json!({})),
        (
            "matching-details",
            "usage_limit",
            json!({ "notice": true, "noticeDetails": "Detailed provider allowance explanation." }),
        ),
        ("deferred-reset", "usage_limit", json!({})),
        (
            "retry",
            "usage_limit",
            json!({ "notice": true, "willRetry": true }),
        ),
        (
            "message-reset",
            "usage_limit",
            json!({ "message": "You’ve hit your usage limit. Visit https://chatgpt.com/codex/settings/usage to purchase more credits or try again at Nov 11th, 2033 3:37 PM." }),
        ),
        (
            "exhausted-429",
            "usage_limit",
            json!({ "info": exhausted(json!(429)) }),
        ),
        (
            "exhausted-500",
            "provider_error",
            json!({ "info": exhausted(json!(500)) }),
        ),
        (
            "disconnected-completion",
            "transport_error",
            json!({ "info": stream(null.clone()) }),
        ),
        (
            "disconnected-notification",
            "transport_error",
            json!({ "info": stream(null.clone()), "notice": true }),
        ),
        (
            "connection-failed",
            "transport_error",
            json!({ "info": { "responseStreamConnectionFailed": { "httpStatusCode": null } } }),
        ),
        (
            "http-connection-failed",
            "transport_error",
            json!({ "info": { "httpConnectionFailed": { "httpStatusCode": null } } }),
        ),
        (
            "http-provider-failure",
            "provider_error",
            json!({ "info": { "httpConnectionFailed": { "httpStatusCode": 503 } } }),
        ),
        (
            "chatgpt-workspace-limit",
            "usage_limit",
            json!({
                "info": "other",
                "details": "subscription_sharing_workplace_individual_usage_limit_exceeded",
                "notice": true,
                "usedBefore": true,
                "code": "subscription_sharing_workplace_individual_usage_limit_exceeded",
                "shows": "workspace admin",
            }),
        ),
        (
            "chatgpt-sharing-prose-retry",
            "usage_limit",
            json!({
                "info": stream(null.clone()),
                "message": sharing_limit,
                "notice": true,
                "willRetry": true,
                "usedBefore": true,
                "code": "subscription_sharing_usage_limit_exceeded",
                "shows": "Usage settings",
            }),
        ),
        (
            "chatgpt-sharing-prose",
            "usage_limit",
            json!({
                "info": stream(null.clone()),
                "message": sharing_limit,
                "resetAfter": true,
                "code": "subscription_sharing_usage_limit_exceeded",
                "shows": "Usage settings",
            }),
        ),
        (
            "invalid-encrypted-history",
            "provider_error",
            json!({
                "info": "other",
                "message": encrypted.to_string(),
                "notice": true,
                "code": "invalid_encrypted_content",
                "shows": "encrypted conversation history",
            }),
        ),
        (
            "terminal-disconnection",
            "transport_error",
            json!({ "terminal": "Connection lost.", "terminalInfo": stream(null.clone()) }),
        ),
        (
            "sharing-code-mention-retry",
            "transport_error",
            json!({
                "info": stream(null.clone()),
                "message": "Transport unavailable; this is not subscription_sharing_usage_limit_exceeded.",
                "notice": true,
                "willRetry": true,
            }),
        ),
        (
            "generic-disconnection",
            "transport_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": "Connection lost.",
                "terminal": "Connection lost.",
            }),
        ),
        (
            "generic-replacement",
            "provider_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": "Connection lost.",
                "terminal": "A different failure.",
            }),
        ),
        (
            "generic-http-status",
            "provider_error",
            json!({
                "info": stream(json!(503)),
                "notice": true,
                "details": "Connection lost.",
                "terminal": "Connection lost.",
            }),
        ),
        (
            "generic-truncated-replacement",
            "provider_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": long("Network cause."),
                "terminal": long("Different cause."),
            }),
        ),
        (
            "generic-terminal-status",
            "provider_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": "Connection lost.",
                "terminal": "Connection lost.",
                "terminalInfo": stream(json!(503)),
            }),
        ),
        (
            "generic-exhaustion",
            "transport_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": "Connection lost.",
                "terminal": "Connection lost.",
                "terminalInfo": exhausted(null.clone()),
                "completionInfo": exhausted(null.clone()),
            }),
        ),
        (
            "generic-blank-details",
            "transport_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": " ",
                "terminal": "Provider stopped this request.",
            }),
        ),
        (
            "generic-exhaustion-status",
            "provider_error",
            json!({
                "info": stream(null.clone()),
                "notice": true,
                "details": "Connection lost.",
                "terminal": "Connection lost.",
                "terminalInfo": exhausted(json!(503)),
                "completionInfo": exhausted(null),
            }),
        ),
    ]
}

/// `field` of `row`, or `default` when it says nothing.
fn or(row: &Value, field: &str, default: Value) -> Value {
    row.get(field).cloned().unwrap_or(default)
}

fn terminal_script(name: &str, class: &str, row: &Value) -> Vec<Entry> {
    let message = or(row, "message", json!("Provider stopped this request."));
    let info = or(row, "info", json!("usageLimitExceeded"));
    let noticed = row["notice"] == true;
    let terminal = row.get("terminal");
    let main = snapshot(&limits("codex", 2_000_100_000));
    let newer = snapshot(&limits("codex", 2_000_200_000));
    let premium = json!({ "limitId": "premium", "primary": null, "secondary": null });
    let (limit_child, limit_child_turn) = ("native-limit-child", "limit-child-turn");
    let reads_reset = matches!(name, "first-request-reset" | "newer-reset-during-read");
    let deferred = name == "deferred-reset";

    let mut entries = preamble(THREAD, TURN, PROMPT);
    if row["usedBefore"] == true || deferred {
        entries.push(main.clone());
    }
    if reads_reset {
        entries.push(snapshot(&premium));
    }
    if deferred {
        entries.push(notify(
            "item/completed",
            json!({
                "threadId": THREAD,
                "turnId": TURN,
                "item": {
                    "type": "subAgentActivity",
                    "id": "limit-child-spawn",
                    "kind": "started",
                    "agentThreadId": limit_child,
                    "agentPath": "/root/limit_child",
                },
            }),
        ));
        entries.push(started(limit_child, limit_child_turn));
    }
    if noticed {
        let details = or(row, "details", or(row, "noticeDetails", Value::Null));
        entries.push(error(
            THREAD,
            TURN,
            row["willRetry"] == true || terminal.is_some(),
            &json!({
                "message": message,
                "codexErrorInfo": info,
                "additionalDetails": details,
            }),
        ));
    }
    if let Some(terminal) = terminal {
        let info = or(row, "terminalInfo", json!("other"));
        let last = json!({ "message": terminal, "codexErrorInfo": info });
        entries.push(error(THREAD, TURN, false, &last));
    }
    let mut completion = match terminal {
        Some(terminal) => json!({ "message": terminal }),
        None if name == "replacement" => json!({ "message": "A different failure." }),
        None => json!({ "message": message }),
    };
    if terminal.is_some() {
        completion["codexErrorInfo"] = or(row, "completionInfo", json!("other"));
    } else if !noticed || name == "matching-details" || row.get("details").is_some() {
        completion["codexErrorInfo"] = info;
    }
    entries.push(failed(THREAD, TURN, &completion));
    // Only a usage limit whose reset is not known yet asks for the account.
    if class == "usage_limit" && row.get("code").is_none() && !deferred && name != "message-reset" {
        let read = "account/rateLimits/read";
        entries.push(expect(4, read, Value::Null));
        if name == "newer-reset-during-read" {
            entries.push(newer.clone());
        }
        entries.push(if reads_reset {
            let result = json!({
                "rateLimits": premium,
                "rateLimitsByLimitId": { "codex": limits("codex", 2_000_100_000) },
            });
            answer(4, read, result)
        } else {
            refuse(4, read, -32600, "Not signed in.")
        });
    }
    if name == "late-reset" {
        entries.push(labelled("late", main.clone()));
    }
    if row["resetAfter"] == true {
        entries.push(main);
    }
    if deferred {
        entries.push(newer);
        entries.push(turn_completed(limit_child, limit_child_turn, "completed"));
    }
    entries
}

// CodexAdapterV2.test.ts:9128
#[tokio::test]
async fn classifies_a_failed_turn_by_what_codex_said() {
    for (name, class, row) in terminal_rows() {
        let (release, gate) = held("late");
        let (reported, mut reports) = watch::channel(0);
        let mut setup = Setup::new(&format!("limit-{name}"), terminal_script(name, class, &row));
        setup.change_options = Some(Box::new(move |options| {
            // A proxy can strip the snapshot; then only the text has the reset, in Codex's zone.
            options
                .environment
                .insert("TZ".to_owned(), "Asia/Dhaka".to_owned());
            options.on_usage_limits = Some(Arc::new(move |_| {
                reported.send_modify(|count| *count += 1);
                ready(()).boxed()
            }));
        }));
        let harness = setup.gate(gate).start().await;
        harness.run_turn("limit-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let terminal = harness.terminals().swap_remove(0);
        let failure = &terminal["failure"];
        let message = failure["message"].as_str().unwrap();
        assert_eq!(terminal["status"], "failed", "{name}");
        assert_eq!(failure["class"], class, "{name}");
        assert!(!message.contains("dummy-sensitive"), "{name}");
        assert_eq!(terminal["threadDisposition"], "reusable", "{name}");
        match name {
            "message-reset" => assert_eq!(failure["resetAt"], "2033-11-11T09:38:00.000Z"),
            "deferred-reset" | "first-request-reset" => {
                assert_eq!(failure["resetAt"], RESET_AT, "{name}");
            }
            "newer-reset-during-read" => {
                assert_eq!(failure["resetAt"], "2033-05-20T11:06:40.000Z");
            }
            "matching-details" => {
                assert_eq!(message, "Detailed provider allowance explanation.");
            }
            _ => {}
        }
        let shows_reset = |events: &[Value]| {
            retries(events)
                .iter()
                .any(|row| row["failure"]["resetAt"] == RESET_AT)
        };
        if row["resetAfter"] == true {
            reports.wait_for(|count| *count > 0).await.unwrap();
            assert!(!shows_reset(&harness.events()), "{name}");
        }
        if name == "late-reset" {
            assert!(!shows_reset(&harness.events()));
            release.send_replace(true);
            harness.until_events(shows_reset).await;
        }
        if row["willRetry"] == true {
            assert_eq!(terminal["retry"]["attempt"], 1, "{name}");
        }
        if let Some(shows) = row["shows"].as_str() {
            assert_eq!(failure["code"], row["code"], "{name}");
            assert!(message.contains(shows), "{name}: {message}");
            assert_eq!(failure["resetAt"], Value::Null, "{name}");
        }
    }
}

// CodexAdapterV2.test.ts:9711
#[tokio::test]
async fn honors_the_http_status_of_the_completion() {
    let exhausted = "responseTooManyFailedAttempts";
    let stream = "responseStreamDisconnected";
    let null = || Value::Null;
    for (code, noticed, completed, will_retry, class) in [
        (exhausted, json!(500), json!(429), false, "usage_limit"),
        (exhausted, json!(429), json!(500), true, "provider_error"),
        (exhausted, json!(429), null(), false, "usage_limit"),
        (exhausted, json!(429), null(), true, "usage_limit"),
        (stream, null(), json!(503), false, "provider_error"),
        (stream, json!(503), null(), false, "transport_error"),
        (stream, null(), json!(503), true, "provider_error"),
        (stream, null(), null(), false, "transport_error"),
    ] {
        let name = format!("{code}-{noticed}-{completed}-{will_retry}");
        let message = "Provider stopped this request.";
        let details = "Detailed notification evidence.";
        let info = |status: &Value| json!({ code: { "httpStatusCode": status } });
        let mut entries = preamble(THREAD, TURN, PROMPT);
        let notice = json!({
            "message": message,
            "codexErrorInfo": info(&noticed),
            "additionalDetails": details,
        });
        entries.push(error(THREAD, TURN, will_retry, &notice));
        let completion = json!({ "message": message, "codexErrorInfo": info(&completed) });
        entries.push(failed(THREAD, TURN, &completion));
        if class == "usage_limit" {
            let read = "account/rateLimits/read";
            entries.push(expect(4, read, Value::Null));
            entries.push(refuse(4, read, -32600, "Not signed in."));
        }
        let harness = Setup::new("exhaustion-status", entries).start().await;
        harness.run_turn("exhaustion-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let terminal = harness.terminals().swap_remove(0);
        assert_eq!(terminal["status"], "failed", "{name}");
        assert_eq!(terminal["failure"]["class"], class, "{name}");
        assert_eq!(terminal["failure"]["code"], code, "{name}");
        assert_eq!(terminal["threadDisposition"], "reusable", "{name}");
        let noticed_class = match (code == exhausted, &noticed) {
            (true, status) if *status == 429 => "usage_limit",
            (false, Value::Null) => "transport_error",
            _ => "provider_error",
        };
        let shown = if class == noticed_class {
            details
        } else {
            message
        };
        assert_eq!(terminal["failure"]["message"], shown, "{name}");
        if will_retry {
            assert_eq!(terminal["retry"]["attempt"], 1, "{name}");
        }
    }
}

// CodexAdapterV2.test.ts:9864
#[tokio::test]
async fn fails_the_turn_for_an_error_info_it_does_not_know() {
    let message =
        "The 'gpt-5-codex' model is not supported when using Codex with a ChatGPT account.";
    let unlisted = json!({
        "message": message,
        "codexErrorInfo": "modelNotFound",
        "additionalDetails": null,
    });
    let mut entries = preamble(THREAD, TURN, "say hi");
    entries.push(error(THREAD, TURN, false, &unlisted));
    entries.push(failed(THREAD, TURN, &unlisted));
    let harness = Setup::new("unlisted-error-info", entries).start().await;
    harness.run_turn("unlisted-attempt", "say hi").await;
    harness.await_terminals(1).await;
    let terminal = harness.terminals().swap_remove(0);
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["message"], message);
}

fn sample(id: u64, turn: &str, text: &str) -> [Entry; 2] {
    exchange(
        id,
        "thread/sample",
        json!({
            "threadId": THREAD,
            "expectedTurnId": turn,
            "prompt": CODEX_PROMPT_SUGGESTION_PROMPT,
            "effort": "low",
        }),
        json!({ "result": { "sourceTurnId": turn, "text": text } }),
    )
}

/// A session whose Labs flag for suggestions is on until the test turns it off.
async fn suggesting(scenario: &str, entries: Vec<Entry>) -> (Harness, Arc<AtomicBool>) {
    let enabled = Arc::new(AtomicBool::new(true));
    let mut setup = Setup::new(scenario, entries);
    let flag = Arc::clone(&enabled);
    setup.prompt_suggestions = Some(PromptSuggestionsFlag(Arc::new(move || {
        ready(flag.load(Ordering::SeqCst)).boxed()
    })));
    (setup.start().await, enabled)
}

fn suggestions(harness: &Harness) -> Vec<Value> {
    of_type(&harness.events(), "prompt_suggestion.updated")
}

/// A second turn of the thread, which starts with request `id`.
fn next_turn(id: u64, turn: &str) -> Vec<Entry> {
    let mut next = preamble(THREAD, turn, PROMPT).split_off(5);
    next[0] = with_id(&next[0], id);
    next[1] = with_id(&next[1], id);
    next
}

// CodexAdapterV2.test.ts:3320
#[tokio::test]
async fn never_samples_for_a_delegated_thread_or_once_turned_off() {
    let parent = "thread-codex-suggestion-parent";
    for (delegation, field, value) in [
        (
            "subagent",
            "lineage",
            json!({
                "parentThreadId": parent,
                "relationshipToParent": "subagent",
                "rootThreadId": parent,
            }),
        ),
        (
            "remote",
            "delegatedFrom",
            json!({
                "environmentId": "environment-codex-suggestion-parent",
                "threadId": parent,
                "title": "Parent",
            }),
        ),
        ("toggled-off", "lineage", Value::Null),
    ] {
        // The second turn is a barrier: a stray sample of the first is sent before it ends.
        let mut entries = preamble(THREAD, TURN, PROMPT);
        entries.push(turn_completed(THREAD, TURN, "completed"));
        entries.extend(next_turn(4, "second-turn"));
        entries.push(turn_completed(THREAD, "second-turn", "completed"));
        let scenario = format!("no-suggestion-{delegation}");
        let (harness, enabled) = suggesting(&scenario, entries).await;
        if delegation == "toggled-off" {
            enabled.store(false, Ordering::SeqCst);
        }
        let mut first = harness.turn("suggest-1", PROMPT);
        let mut second = second_turn(&harness, "suggest-2", PROMPT);
        for input in [&mut first, &mut second] {
            input.app_thread[field] = value.clone();
        }
        harness.session.start_turn(first).await.unwrap();
        harness.await_terminals(1).await;
        harness.session.start_turn(second).await.unwrap();
        harness.await_terminals(2).await;
        assert_eq!(harness.terminal_statuses(), ["completed", "completed"]);
        assert_eq!(
            harness.seen.params_of("thread/sample"),
            Vec::<Value>::new(),
            "{delegation}"
        );
    }
}

// CodexAdapterV2.test.ts:3420
#[tokio::test]
async fn drops_a_sample_that_imitates_the_wake_of_a_delegated_task() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(turn_completed(THREAD, TURN, "completed"));
    entries.extend(sample(
        4,
        TURN,
        "Delegated task (Read README) [completed]: Here is the first line of the README.",
    ));
    entries.extend(next_turn(5, "second-turn"));
    entries.push(turn_completed(THREAD, "second-turn", "completed"));
    entries.extend(sample(6, "second-turn", "add tests for subtract"));
    let (harness, _) = suggesting("suggestion-delegated-wake", entries).await;
    harness.run_turn("wake-1", PROMPT).await;
    harness.await_terminals(1).await;
    harness.until_sent("thread/sample", 1).await;
    let second = second_turn(&harness, "wake-2", PROMPT);
    harness.session.start_turn(second).await.unwrap();
    harness
        .until_events(|events| !of_type(events, "prompt_suggestion.updated").is_empty())
        .await;
    let texts: Vec<_> = suggestions(&harness)
        .iter()
        .map(|event| event["text"].clone())
        .collect();
    assert_eq!(texts, ["add tests for subtract"]);
}

// CodexAdapterV2.test.ts:3540
#[tokio::test]
async fn suggests_the_next_prompt_after_a_completed_turn() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.push(turn_completed(THREAD, TURN, "completed"));
    entries.extend(sample(4, TURN, "  add tests for subtract\n"));
    let (harness, _) = suggesting("suggestion", entries).await;
    let input = harness.turn("suggest", PROMPT);
    let run_id = input.run_id.clone();
    harness.session.start_turn(input).await.unwrap();
    harness
        .until_events(|events| !of_type(events, "prompt_suggestion.updated").is_empty())
        .await;
    assert_eq!(
        suggestions(&harness),
        [json!({
            "type": "prompt_suggestion.updated",
            "driver": "codex",
            "threadId": harness.thread_id,
            "runId": run_id,
            "text": "add tests for subtract",
        })]
    );
}
