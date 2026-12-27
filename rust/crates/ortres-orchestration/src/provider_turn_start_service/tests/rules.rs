//! The rules that decide whether a prompt or a request may be sent again, and what a failure says.

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::*;

fn tagged(tag: &str) -> Value {
    json!({ "_tag": tag, "message": tag })
}

/// `error` as the cause of the errors a turn start wraps it in.
fn nested(error: Value) -> Value {
    ProviderAdapterV2Error::TurnStart {
        driver: "claudeAgent".to_owned(),
        thread_id: "thread".to_owned(),
        provider_thread_id: "provider-thread".to_owned(),
        run_id: "run".to_owned(),
        cause: Some(Box::new(
            json!({ "message": "Query failed.", "cause": error }),
        )),
        refused_before_prompt: None,
    }
    .to_cause()
}

fn protocol(driver: &str, detail: &str) -> Value {
    ProviderAdapterV2Error::Protocol {
        driver: driver.to_owned(),
        detail: detail.to_owned(),
        reason: None,
        payload: None,
        cause: None,
    }
    .to_cause()
}

fn turn_start(refused_before_prompt: Option<bool>) -> Value {
    ProviderAdapterV2Error::TurnStart {
        driver: "codex".to_owned(),
        thread_id: "thread".to_owned(),
        provider_thread_id: "provider-thread".to_owned(),
        run_id: "run".to_owned(),
        cause: None,
        refused_before_prompt,
    }
    .to_cause()
}

#[test]
fn every_refusal_tag_means_the_prompt_was_not_read_also_as_a_nested_cause() {
    for tag in [
        "ClaudeBackgroundWorkBlocksQueryReplacementError",
        "ClaudeAppendSystemPromptFileError",
        "ClaudeAppendSystemPromptMissingValueError",
        "ClaudeSettingsLaunchArgError",
        "ClaudeMcpRegistrationTimeoutError",
    ] {
        assert!(refused_before_prompt(&tagged(tag)), "{tag}");
        assert!(refused_before_prompt(&nested(tagged(tag))), "nested {tag}");
        assert!(!outcome_unknown(&tagged(tag)), "{tag}");
    }
}

#[test]
fn a_turn_start_error_and_a_claude_query_that_ended_early_can_refuse_the_prompt() {
    let ended = protocol("claudeAgent", CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL);
    for refused in [turn_start(Some(true)), ended] {
        assert!(refused_before_prompt(&refused), "{refused}");
        assert!(refused_before_prompt(&nested(refused)));
    }
}

#[test]
fn any_other_error_may_have_sent_the_prompt() {
    for error in [
        turn_start(None),
        turn_start(Some(false)),
        protocol("codex", CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL),
        protocol("claudeAgent", "Another detail."),
        tagged("CodexAppServerUnresponsiveError"),
        tagged("ClaudeCodeStartupExitError"),
        // A tag is the error's own; the same text elsewhere is not.
        json!({ "message": "ClaudeSettingsLaunchArgError" }),
        json!({ "refusedBeforePrompt": true }),
        json!("ClaudeSettingsLaunchArgError"),
        Value::Null,
    ] {
        assert!(!refused_before_prompt(&error), "{error}");
        assert!(!refused_before_prompt(&nested(error)));
    }
}

#[test]
fn an_unresponsive_codex_leaves_the_outcome_unknown_also_as_a_nested_cause() {
    let unresponsive = tagged("CodexAppServerUnresponsiveError");
    assert!(outcome_unknown(&unresponsive));
    assert!(outcome_unknown(&nested(unresponsive.clone())));
    assert!(outcome_unknown(&nested(nested(unresponsive))));
    for error in [
        tagged("CodexAppServerProcessExitedError"),
        turn_start(Some(true)),
        json!({ "message": "CodexAppServerUnresponsiveError" }),
        Value::Null,
    ] {
        assert!(!outcome_unknown(&error), "{error}");
        assert!(!outcome_unknown(&nested(error)));
    }
}

#[test]
fn an_interrupt_is_never_a_failure() {
    assert_eq!(
        Stop::from(ProviderAdapterV2Error::Interrupted),
        Stop::Interrupted
    );
    let failed = ProviderAdapterV2Error::SessionStopped {
        driver: "codex".to_owned(),
    };
    assert_eq!(
        Stop::from(failed.clone()),
        Stop::Failed(RunExecutionCause(failed.to_cause()))
    );
}

#[test]
fn a_failure_shows_the_known_message_then_the_cause_then_its_own() {
    let with_cause =
        |cause: Value| json!({ "_tag": "SomeError", "message": "Own.", "cause": cause });
    let cases = [
        (
            with_cause(tagged("ClaudeSettingsLaunchArgError")),
            "ClaudeSettingsLaunchArgError",
        ),
        (with_cause(json!({ "message": "Nested." })), "Nested."),
        (with_cause(json!("Text.")), "Text."),
        (with_cause(json!({ "status": 500 })), "Own."),
        (json!({ "_tag": "SomeError", "message": "Own." }), "Own."),
    ];
    for (error, message) in cases {
        assert_eq!(start_failure_message(&error), message);
    }
}

#[test]
fn errors_encode_as_the_typescript_ones() {
    let error = ProviderTurnStartError {
        run_id: "run".to_owned(),
        cause: Some(RunExecutionCause(json!("Run run was not found."))),
        attempt_id: Some("attempt".to_owned()),
        root_node_id: Some("node".to_owned()),
    };
    assert_eq!(
        error.to_cause().0.to_string(),
        r#"{"_tag":"ProviderTurnStartError","runId":"run","cause":"Run run was not found.","attemptId":"attempt","rootNodeId":"node"}"#
    );
    let without = ProviderTurnStartError {
        run_id: "run".to_owned(),
        ..ProviderTurnStartError::default()
    };
    assert_eq!(
        without.to_cause().0.to_string(),
        r#"{"_tag":"ProviderTurnStartError","runId":"run"}"#
    );
    for (exit_code, message) in [
        (Some(2), "Setup script exited with 2 in '/work'."),
        (None, "Setup script exited with no exit code in '/work'."),
    ] {
        let failed = WorktreeSetupScriptFailedError {
            worktree_path: "/work".to_owned(),
            exit_code,
        };
        assert_eq!(failed.to_string(), message);
    }
}

fn turn(id: &str, attempt_id: Value, status: &str) -> Value {
    json!({ "id": id, "runAttemptId": attempt_id, "providerThreadId": "thread", "status": status })
}

#[test]
fn finds_the_running_turns_of_every_attempt_of_ended_runs() {
    let run = |id: &str, ordinal: i64, status: &str, thread: &str, active: Value| {
        json!({
            "id": id, "ordinal": ordinal, "status": status,
            "providerThreadId": thread, "activeAttemptId": active,
        })
    };
    let runs = [
        run("failed", 1, "failed", "thread", json!("failed:2")),
        run("completed", 2, "completed", "thread", json!("completed:1")),
        run("elsewhere", 3, "interrupted", "other", json!("elsewhere:1")),
        run("rolled", 4, "rolled_back", "thread", Value::Null),
        run("current", 5, "starting", "thread", json!("current:1")),
        run("later", 6, "cancelled", "thread", json!("later:1")),
    ];
    let attempts = [
        ("failed:1", "failed"),
        ("failed:2", "failed"),
        ("completed:1", "completed"),
        ("elsewhere:1", "elsewhere"),
        ("rolled:1", "rolled"),
        ("later:1", "later"),
    ]
    .map(|(id, run_id)| json!({ "id": id, "runId": run_id }));
    let provider_turns = [
        turn("superseded", json!("failed:1"), "running"),
        turn("ended", json!("failed:2"), "completed"),
        turn("completed-run", json!("completed:1"), "running"),
        turn("other-thread", json!("elsewhere:1"), "running"),
        turn("no-attempt", Value::Null, "running"),
        turn("rolled-back", json!("rolled:1"), "running"),
        turn("later-run", json!("later:1"), "running"),
    ];
    let input = AbandonedProviderTurnsInput {
        runs: &runs,
        attempts: &attempts,
        provider_turns: &provider_turns,
    };
    let found: Vec<_> = (abandoned_provider_turns(input, 5, "thread").iter())
        .map(|found| (found.turn["id"].clone(), found.run["id"].clone()))
        .collect();
    assert_eq!(
        found,
        [
            (json!("superseded"), json!("failed")),
            (json!("rolled-back"), json!("rolled")),
        ]
    );
}

/// The accepted attempts of runs `(status, native id)`, oldest first, then a new run on `native`.
fn misses(thread: Value, earlier: &[(&str, Option<&str>)], handoffs: Vec<Value>) -> bool {
    let mut context = TurnStartContext::default();
    let records = &mut context.records;
    records.thread = thread;
    records.context_handoffs = handoffs;
    for (index, (status, native)) in earlier.iter().enumerate() {
        let (run, attempt) = (format!("run:{index}"), format!("attempt:{index}"));
        (records.runs).push(json!({ "id": run, "ordinal": index + 1, "status": status }));
        let mut stored = json!({
            "id": attempt, "runId": run, "attemptOrdinal": 1, "providerThreadId": "provider",
        });
        if let Some(native) = native {
            stored["nativeThreadId"] = json!(native);
        }
        records.attempts.push(stored);
        (records.provider_turns).push(json!({ "runAttemptId": attempt, "status": "completed" }));
    }
    let provider_thread = json!({ "id": "provider", "nativeThreadRef": { "nativeId": "native" } });
    let run = json!({ "id": "run", "ordinal": earlier.len() + 1 });
    native_session_misses_kept_turns(&context, &provider_thread, &run)
}

#[test]
fn a_native_session_misses_kept_turns_after_a_rollback_replaced_it() {
    let thread = || json!({ "forkedFrom": null, "lineage": {} });
    let native = Some("native");
    let kept = [("completed", native), ("completed", native)];
    assert!(!misses(thread(), &kept, Vec::new()));
    assert!(!misses(thread(), &[], Vec::new()));
    // The newest accepted turn was rolled back, also when no native id was stored.
    for id in [native, None] {
        let rolled_back = [("completed", id), ("rolled_back", id)];
        assert!(misses(thread(), &rolled_back, Vec::new()));
    }
    // It ran under another native id.
    let replaced = [("completed", Some("older"))];
    assert!(misses(thread(), &replaced, Vec::new()));
    // Nothing is kept once every run was rolled back, except a fork's inherited history.
    let all = [("rolled_back", native)];
    assert!(!misses(thread(), &all, Vec::new()));
    let fork = json!({ "forkedFrom": { "type": "run" }, "lineage": {} });
    assert!(misses(fork, &all, Vec::new()));
    let side_chat = json!({ "forkedFrom": { "type": "run" }, "lineage": { "sideChat": true } });
    assert!(!misses(side_chat, &all, Vec::new()));
    // A summary that already reached this session holds them.
    let delivered = |status: &str| {
        vec![json!({
            "toProviderThreadId": "provider",
            "delivery": { "nativeThreadId": "native", "status": status },
        })]
    };
    assert!(!misses(thread(), &replaced, delivered("inline")));
    assert!(misses(thread(), &replaced, delivered("pending")));
}
