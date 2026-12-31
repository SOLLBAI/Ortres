use core::prelude::v1::test;
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::{Value, json};

use super::state::{provider_status, recovery, run_stop, shows_setup, thread_error, upcoming};
use super::view::goal_usage;
use crate::screens::thread::composer::recorded::{
    composer, config, connect, projection, setup, working,
};
use crate::theme::{Theme, apply_to_gpui_kit};

const RESET: &str = "2026-06-20T05:00:00.000Z";
const RESET_MS: i64 = 1_781_931_600_000;

fn limited(session_error: Value) -> Value {
    json!({
        "runs": [
            { "id": "old", "ordinal": 1, "status": "completed",
              "completedAt": "2026-06-20T00:00:00.000Z" },
            { "id": "r", "ordinal": 2, "status": "failed", "rootNodeId": "n",
              "completedAt": "2026-06-20T01:00:00.000Z" },
            { "id": "next", "ordinal": 3, "status": "queued" },
        ],
        "turnItems": [{ "id": "e", "type": "error", "status": "failed", "runId": "r",
            "nodeId": "n", "ordinal": 1, "updatedAt": "2026-06-20T01:00:00.000Z",
            "failure": { "class": "usage_limit", "message": "Limit", "resetAt": RESET } }],
        "providerSessions": [{ "id": "s", "providerInstanceId": "claudeAgent",
            "status": "stopped", "lastError": session_error }],
    })
}

#[test]
fn the_error_is_that_of_the_run_that_ran_last() {
    let error = thread_error(&projection(&limited(Value::Null))).unwrap();
    assert!(error.is_usage_limit());
    assert_eq!(error.run_id.as_deref(), Some("r"));
    assert_eq!(error.reset_at.as_deref(), Some(RESET));
    // A later error of the session is about something else.
    let error = thread_error(&projection(&limited(json!("Crashed")))).unwrap();
    assert_eq!(
        (&*error.message, error.is_usage_limit()),
        ("Crashed", false)
    );
    assert_eq!(thread_error(&projection(&json!({}))), None);
}

#[test]
fn a_message_inside_json_is_unwrapped() {
    let mut error = thread_error(&projection(&limited(Value::Null))).unwrap();
    assert_eq!(error.words(), "Limit");
    error.message = r#"{"error":{"message":"Too long"}}"#.to_owned();
    assert_eq!(error.words(), "Too long");
}

#[test]
fn a_usage_limit_offers_to_resume_until_it_is_scheduled() {
    let error = thread_error(&projection(&limited(Value::Null))).unwrap();
    let read = |more: Value, pending, now| {
        let mut thread = json!({ "id": "t" });
        thread
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        recovery(&error, &Row::from(thread), pending, now, |at| {
            at.to_string()
        })
    };
    let before = RESET_MS - 1000;
    let fresh = read(json!({}), false, before);
    assert!(fresh.can_schedule && !fresh.resumes && !fresh.reset_passed);
    assert_eq!(fresh.description, format!("Resets {RESET_MS}"));
    let held = json!({ "limitRecovery": { "runId": "r", "resetAt": RESET,
        "autoResume": true, "snooze": true }, "snoozedUntil": RESET });
    let held = read(held, false, before);
    assert!(held.resumes && held.is_snoozed);
    assert_eq!(held.description, format!("Resumes {RESET_MS}"));
    let passed = read(json!({}), false, RESET_MS);
    assert_eq!(passed.description, format!("Reset {RESET_MS}"));
    assert!(!read(json!({}), true, before).can_schedule);
    assert!(!read(json!({ "settledOverride": "settled" }), false, before).can_schedule);
}

#[test]
fn a_time_names_its_day_only_when_it_is_not_today() {
    const HOUR: i64 = 3_600_000;
    let today = RESET_MS;
    assert_eq!(upcoming(today, today, false), "5:00 AM");
    assert_eq!(upcoming(today + 8 * HOUR, today, true), "13:00");
    assert_eq!(
        upcoming(today + 24 * HOUR, today, false),
        "tomorrow at 5:00 AM"
    );
    assert_eq!(
        upcoming(today + 11 * 24 * HOUR, today, false),
        "7/1 5:00 AM"
    );
}

#[test]
fn a_provider_speaks_up_only_when_something_is_wrong() {
    let config = config();
    assert_eq!(provider_status(&config["providers"][0]), None);
    let mut codex = config["providers"][1].clone();
    let status = provider_status(&codex).unwrap();
    assert_eq!(status.title, "Codex is unauthenticated");
    assert_eq!(status.message, "Sign in via the CLI to authenticate again.");
    assert!(!status.is_warning && !status.has_setup);
    codex["setup"] = json!({ "canAuthenticate": true });
    let status = provider_status(&codex).unwrap();
    assert_eq!(status.message, "Open provider setup to sign in.");
    codex["status"] = json!("disabled");
    assert_eq!(provider_status(&codex), None);
    codex["status"] = json!("ready");
    codex["compatibilityAdvisory"] = json!({ "status": "unsupported", "message": "Too old" });
    let status = provider_status(&codex).unwrap();
    assert_eq!(status.title, "Codex 1.0.0 is unsupported");
    assert!(status.is_warning);
}

#[test]
fn a_stop_shows_until_its_result_or_until_the_agent_hangs() {
    let read = |status: &str, more: Value| {
        let mut items = vec![
            json!({ "id": "a", "type": "run_interrupt_request", "runId": "r",
            "startedAt": RESET }),
        ];
        items.extend(more.as_array().unwrap().clone());
        let runs = json!([{ "id": "r", "ordinal": 1, "status": status }]);
        run_stop(&projection(&json!({ "runs": runs, "turnItems": items })))
    };
    let stopping = read("running", json!([])).unwrap();
    assert!(!stopping.is_unresponsive);
    assert_eq!(stopping.requested_at, Some(RESET_MS));
    let result = json!([{ "id": "b", "type": "run_interrupt_result", "runId": "r" }]);
    assert_eq!(read("running", result), None);
    assert_eq!(read("interrupted", json!([])), None);
    let hangs = json!([{ "id": "b", "type": "run_interrupt_request", "runId": "r",
        "startedAt": RESET, "unresponsiveAt": RESET }]);
    assert!(read("interrupted", hangs).unwrap().is_unresponsive);
}

#[test]
fn a_finished_setup_goes_once_the_agent_started_unless_its_script_failed() {
    let mut snapshot = setup();
    assert!(shows_setup(&snapshot, false, true));
    assert!(!shows_setup(&snapshot, true, true));
    snapshot["stages"] = json!([]);
    assert!(!shows_setup(&snapshot, false, true));
    assert!(shows_setup(&snapshot, false, false));
    snapshot["phase"] = json!("running");
    assert!(shows_setup(&snapshot, true, true));
    assert!(!shows_setup(&Value::Null, false, false));
}

#[test]
fn a_goal_says_what_it_used() {
    let goal = json!({ "tokensUsed": 48_200, "tokenBudget": 2_000_000,
        "timeUsedSeconds": 30, "checks": 1 });
    assert_eq!(
        goal_usage(&goal).as_deref(),
        Some("48k / 2m tokens · 1 check")
    );
    assert_eq!(goal_usage(&json!({ "tokensUsed": 0 })), None);
}

#[gpui_kit::test]
fn a_closed_banner_stays_closed_and_the_goal_draws(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
        connect(config(), cx).unwrap();
    });
    let cx = cx.add_empty_window();
    let composer = cx.update(|window, cx| composer(Some(&working()), window, cx));
    composer.update(cx, |composer, cx| {
        assert_eq!(composer.draw_banner_stack(cx).len(), 1);
        composer.dismiss_banner("key".to_owned(), cx);
        assert!(composer.is_dismissed("key", cx) && !composer.is_dismissed("other", cx));
    });
}
