use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::effect_worker::test_support::{FakeSettings, FakeThreads, records};

/// 2026-10-03T12:00:00.000Z
const NOW: i64 = 1_791_028_800_000;

/// `makeProjection`.
fn make_projection() -> Value {
    json!({
        "thread": {
            "id": "thread:restart",
            "projectId": "restart-project",
            "providerInstanceId": "codex",
            "archivedAt": null,
            "deletedAt": null,
            "lineage": { "parentThreadId": null, "relationshipToParent": null },
            "forkedFrom": null,
        },
        "runs": [{
            "id": "run:restart",
            "threadId": "thread:restart",
            "ordinal": 1,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-6" },
            "providerThreadId": "provider-thread:restart",
            "userMessageId": "message:restart",
            "activeAttemptId": "attempt:restart",
            "status": "running",
            "requestedAt": "2026-10-03T12:00:00.000Z",
            "startedAt": "2026-10-03T12:00:00.000Z",
            "completedAt": null,
        }],
        "providerThreads": [{
            "id": "provider-thread:restart",
            "appThreadId": "thread:restart",
            "ownerNodeId": null,
            "driver": "codex",
            "providerInstanceId": "codex",
            "providerSessionId": "session:restart",
            "nativeThreadRef": {
                "driver": "codex",
                "nativeId": "native-thread",
                "strength": "strong",
            },
            "status": "active",
        }],
        "providerSessions": [{
            "id": "session:restart",
            "driver": "codex",
            "providerInstanceId": "codex",
            "status": "running",
        }],
        "providerTurns": [{
            "id": "turn:restart",
            "providerThreadId": "provider-thread:restart",
            "runAttemptId": "attempt:restart",
            "status": "running",
        }],
    })
}

/// `continueRestartedRun({ threadId, sourceRunId, … })` with the setting on.
async fn continue_run(
    threads: &FakeThreads,
    process_loss_count: Option<i64>,
) -> Result<(), ThreadCallError> {
    let now: Clock = Arc::new(|| NOW);
    continue_restarted_run(
        RestartContinuationServices {
            threads,
            settings: &FakeSettings::continuing(true),
            now: &now,
        },
        ContinueRestartedRunInput {
            thread_id: "thread:restart",
            source_run_id: "run:restart",
            process_loss_count,
            cause: None,
        },
    )
    .await
}

#[test]
fn continues_a_live_turn_whose_session_the_adapter_never_marked_running() {
    let continued = |status: &str| {
        let mut projection = make_projection();
        projection["providerSessions"][0]["status"] = json!(status);
        restart_continuation_run(&records(&projection), NOW).is_some()
    };
    for status in ["starting", "ready", "running", "waiting"] {
        assert!(continued(status), "{status}");
    }
    for status in ["stopped", "error"] {
        assert!(!continued(status), "{status}");
    }
}

#[tokio::test]
async fn a_cancelled_run_continues_with_the_continue_prompt() {
    let mut projection = make_projection();
    projection["runs"][0]["status"] = json!("cancelled");
    projection["runs"][0]["completedAt"] = json!("2026-10-03T12:00:00.000Z");
    projection["providerTurns"][0]["status"] = json!("cancelled");
    let threads = FakeThreads::of(records(&projection));
    continue_run(&threads, None).await.unwrap();
    let commands = threads.commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["text"], CONTINUE_PROMPT);
    assert_eq!(
        commands[0]["commandId"],
        "command:restart-continuation:run:restart"
    );
    assert_eq!(threads.recovered().len(), 1);
}
