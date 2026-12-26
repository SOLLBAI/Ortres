//! The helpers that take values only.

use super::*;

const MINUTE_MS: i64 = 60 * 1000;

fn idle_timeout(
    configured_ms: Option<i64>,
    supports_native_resume: bool,
    team_member: bool,
) -> i64 {
    provider_idle_timeout_ms(ProviderIdleTimeoutInput {
        configured_ms,
        supports_native_resume,
        team_member,
    })
}

#[test]
fn keeps_a_team_members_session_loaded_for_20_minutes() {
    assert_eq!(idle_timeout(None, true, true), 20 * MINUTE_MS);
    assert_eq!(idle_timeout(None, false, true), 20 * MINUTE_MS);
}

#[test]
fn keeps_the_defaults_for_other_sessions() {
    assert_eq!(idle_timeout(None, true, false), 2 * MINUTE_MS);
    assert_eq!(idle_timeout(None, false, false), 5 * MINUTE_MS);
}

#[test]
fn lets_the_operators_setting_win_team_member_or_not() {
    assert_eq!(idle_timeout(Some(30_000), true, true), 30_000);
}

#[test]
fn counts_a_delegated_task_as_a_wake_only_while_its_result_can_be_delivered() {
    let thread = json!({ "archivedAt": null, "deletedAt": null });
    let task = json!({ "origin": "app_owned", "status": "running", "runId": "run-delegating" });
    let run = |disposition: &str| {
        json!({
            "id": "run-delegating",
            "delegatedCompletion": {
                "disposition": disposition,
                "nextGeneration": 1,
                "delivery": null,
            },
        })
    };
    assert!(delegated_task_will_wake(
        &thread,
        &[run("open")],
        std::slice::from_ref(&task)
    ));
    // An interrupted completion wake disposes the cohort, so the result never wakes the thread.
    assert!(!delegated_task_will_wake(
        &thread,
        &[run("disposed")],
        std::slice::from_ref(&task)
    ));
    let mut native = task;
    native["origin"] = json!("provider_native");
    assert!(!delegated_task_will_wake(
        &thread,
        &[run("open")],
        &[native]
    ));
}

#[test]
fn workspace_missing_carries_its_code_and_path() {
    let error = ProviderWorkspaceMissingError {
        thread_id: "thread-1".to_owned(),
        cwd: "/work/app".to_owned(),
    };
    assert_eq!(error.code(), "workspace_missing");
    assert_eq!(
        error.message(),
        "This thread's workspace folder no longer exists or is not a directory: /work/app. Restore the folder at this path before retrying."
    );
}

#[test]
fn reads_only_positive_numbers_from_the_environment() {
    let read = |raw: &str| positive_env_int(Some(raw));
    assert_eq!(read("1500"), Some(1500));
    assert_eq!(read(" 2e3 "), Some(2000));
    assert_eq!(read("1.5"), Some(1));
    for malformed in ["", "  ", "0", "-5", "2 minutes", "NaN", "Infinity"] {
        assert_eq!(read(malformed), None, "{malformed:?}");
    }
    assert_eq!(positive_env_int(None), None);
}

#[test]
fn a_run_owns_its_busy_turns_up_to_its_ordinal() {
    let own = OwnBusyTurns {
        provider_thread_ids: vec!["provider-thread:a".to_owned()],
        through_run_ordinal: 2,
    };
    assert!(is_own_busy_turn(
        &busy_turn_key("provider-thread:a", 1),
        &own
    ));
    assert!(is_own_busy_turn(
        &busy_turn_key("provider-thread:a", 2),
        &own
    ));
    assert!(!is_own_busy_turn(
        &busy_turn_key("provider-thread:a", 3),
        &own
    ));
    assert!(!is_own_busy_turn(
        &busy_turn_key("provider-thread:ab", 1),
        &own
    ));
}

#[test]
fn a_load_key_names_the_native_thread() {
    let native = json!({
        "id": "provider-thread:1",
        "nativeThreadRef": { "driver": "codex", "nativeId": "native-1", "strength": "strong" },
    });
    let load_key = json!({ "providerThread": "codex:native-1" }).to_string();
    assert!(is_load_key_for(Some(&load_key), &native));
    assert!(is_load_key_for(None, &native));
    let mut other = native;
    other["nativeThreadRef"]["nativeId"] = json!("native-2");
    assert!(!is_load_key_for(Some(&load_key), &other));
}

fn session_scoped(event: Value) -> Option<String> {
    let event: ProviderAdapterV2Event = serde_json::from_value(event).unwrap();
    session_scoped_artifact_thread_id(&event).map(str::to_owned)
}

#[test]
fn the_session_stores_only_the_events_no_run_owns() {
    let item = |item_type: &str, run_id: Value, session_scoped: bool| {
        json!({
            "type": "turn_item.updated",
            "driver": "codex",
            "turnItem": { "type": item_type, "threadId": "thread-1", "runId": run_id },
            "sessionScoped": session_scoped,
        })
    };
    let owned = Some("thread-1".to_owned());
    assert_eq!(
        session_scoped(item("approval_request", Value::Null, false)),
        owned
    );
    assert_eq!(
        session_scoped(item("user_input_request", Value::Null, false)),
        owned
    );
    assert_eq!(
        session_scoped(item("approval_request", json!("run-1"), false)),
        None
    );
    assert_eq!(
        session_scoped(item("command_execution", json!("run-1"), false)),
        None
    );
}
