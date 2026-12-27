//! Starts whose store or provider fails, and what becomes of the run.

use std::sync::Arc;

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_store::control_reads::ProjectionStoreV2Error;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::*;
use super::harness::*;

fn continuing(options: Options) -> Arc<World> {
    World::new(Options {
        text: "Continue".to_owned(),
        ..options
    })
}

fn last_run_status(world: &World) -> Value {
    world.projection().runs.last().unwrap()["status"].clone()
}

#[tokio::test]
async fn fails_a_starting_run_when_its_recovery_state_cannot_be_read() {
    let world = continuing(Options {
        recovery_read_failure: true,
        ..Options::default()
    });

    let _ = world.start().await;

    assert_eq!(world.count("open"), 0);
    assert_eq!(world.count("startRootRun"), 0);
    assert_never_started(&world, "failed");
    assert_matches(
        &json!(world.turn_items()),
        &json!([{ "type": "error", "status": "failed" }]),
    );
}

#[tokio::test]
async fn terminalizes_a_starting_run_when_its_provider_session_cannot_open() {
    let world = continuing(Options {
        open_failure: Some(json!({ "message": "DESCRIPTION is not valid ACP JSON" })),
        ..Options::default()
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("open"), 1);
    assert_eq!(world.count("startRootRun"), 0);
    let writes = world.state().guarded_writes.clone();
    assert!(
        writes
            .iter()
            .any(|write| write.active_attempt_id == ATTEMPT && write.expected_status == "starting")
    );
    assert_never_started(&world, "failed");
    assert_matches(
        &json!(world.turn_items()),
        &json!([{
            "type": "error",
            "status": "failed",
            "failure": {
                "class": "provider_error",
                "message": "DESCRIPTION is not valid ACP JSON",
            },
        }]),
    );
}

#[tokio::test]
async fn leaves_the_run_starting_when_a_session_open_failure_will_be_retried() {
    let world = continuing(Options {
        open_failure: Some(json!({ "message": "provider session rejected" })),
        ..Options::default()
    });

    let result = world.start_with_retry().await;

    assert!(
        matches!(result, Err(ProviderTurnStartExit::Failed(_))),
        "{result:?}"
    );
    assert_eq!(world.count("writeIfRunCurrent"), 0);
    assert_eq!(last_run_status(&world), "starting");
}

// Here and below: Codex raises its ensure and resume errors, which have no `cause` in Rust yet.
#[tokio::test]
async fn fails_rather_than_retries_a_provider_thread_request_with_an_unknown_outcome() {
    let world = continuing(Options {
        ensure_thread_failure: Some(json!({
            "_tag": "CodexAppServerUnresponsiveError", "method": "thread/start",
        })),
        ..Options::default()
    });

    assert_eq!(world.start_with_retry().await, Ok(()));

    assert_eq!(world.count("startRootRun"), 0);
    assert_eq!(last_run_status(&world), "failed");
}

#[tokio::test]
async fn fails_rather_than_starts_a_fresh_thread_when_a_resume_outcome_is_unknown() {
    let world = continuing(Options {
        resume_failure: Some(ProviderAdapterV2Error::EventStream {
            driver: "codex".to_owned(),
            provider_session_id: "resume-provider-session".to_owned(),
            detached_thread_id: None,
            raised_by_t3: None,
            cause: Some(Box::new(json!({
                "_tag": "CodexAppServerUnresponsiveError", "method": "thread/resume",
            }))),
        }),
        ..Options::default()
    });

    assert_eq!(world.start_with_retry().await, Ok(()));

    assert_eq!(world.count("ensureThread"), 0);
    assert_eq!(world.count("startRootRun"), 0);
    assert_eq!(last_run_status(&world), "failed");
}

#[tokio::test]
async fn fails_the_run_without_a_retry_when_the_provider_needs_sign_in() {
    let error = ProviderAdapterV2Error::OpenSession {
        driver: "antigravity".to_owned(),
        provider_session_id: "new-provider-session".to_owned(),
        requires_sign_in: Some(true),
        cause: None,
    };
    let world = continuing(Options {
        open_failure: Some(error.to_cause()),
        ..Options::default()
    });

    assert_eq!(world.start_with_retry().await, Ok(()));

    assert_eq!(world.count("open"), 1);
    assert_eq!(last_run_status(&world), "failed");
    assert_matches(
        &json!(world.turn_items()),
        &json!([{
            "type": "error",
            "status": "failed",
            "failure": {
                "class": "provider_error",
                "message": "Failed to open antigravity provider session new-provider-session.",
            },
        }]),
    );
}

#[tokio::test]
async fn does_not_terminalize_a_provider_session_open_interruption() {
    let world = continuing(Options {
        interrupt_open: true,
        ..Options::default()
    });

    let result = world.start().await;

    assert_eq!(result, Err(ProviderTurnStartExit::Interrupted));
    assert_eq!(world.count("writeIfRunCurrent"), 0);
    assert_eq!(world.count("startRootRun"), 0);
    assert_eq!(last_run_status(&world), "starting");
    assert_eq!(world.events(), Vec::<Value>::new());
}

#[tokio::test]
async fn does_not_overwrite_a_run_interrupted_while_its_provider_session_opens() {
    let world = continuing(Options {
        open_failure: Some(json!({ "message": "provider session rejected" })),
        interrupt_run_before_open_failure: true,
        ..Options::default()
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("writeIfRunCurrent"), 1);
    assert_eq!(world.count("startRootRun"), 0);
    let projection = world.projection();
    assert_eq!(last_run_status(&world), "interrupted");
    assert_eq!(projection.attempts[0]["status"], "pending");
    assert_eq!(projection.nodes[0]["status"], "pending");
    assert_eq!(projection.turn_items, Vec::<Value>::new());
    assert_eq!(world.events(), Vec::<Value>::new());
}

#[tokio::test]
async fn checks_the_runs_status_without_loading_the_threads_history() {
    let world = continuing(Options {
        previous_turn: Some(PreviousTurn {
            run_status: "completed",
            turn_status: "completed",
            ..PreviousTurn::default()
        }),
        ..Options::default()
    });

    assert_eq!(world.start().await, Ok(()));

    let controls = world.root_run();
    let start = (controls.should_start_provider_turn)().await;
    assert!(matches!(start, Ok(true)), "{start:?}");
    let finalize = (controls.should_finalize_run)().await;
    assert!(matches!(finalize, Ok(true)), "{finalize:?}");
    // Each check needs one run row; the recovery projection reads every run and open turn item.
    // The one read left is the start's inherited background items snapshot, not a status check.
    assert_eq!(
        world.count("getRuntimeRecoveryProjection"),
        1,
        "recovery projection reads beyond the inherited background items snapshot"
    );
}

#[tokio::test]
async fn fails_the_run_instead_of_replacing_a_native_thread_another_client_holds() {
    let detail = "This conversation is open in another Codex client.";
    let world = continuing(Options {
        resume_failure: Some(ProviderAdapterV2Error::ThreadInUse {
            driver: "codex".to_owned(),
            provider_thread_id: "new-provider-thread".to_owned(),
            detail: detail.to_owned(),
            cause: Box::new(json!({
                "name": "Error",
                "message": "thread native-resume-thread already has an active writer",
            })),
        }),
        ..Options::default()
    });

    let result = world.start().await;

    assert_eq!(world.count("ensureThread"), 0);
    assert_eq!(result, Ok(()));
    assert_eq!(world.count("startRootRun"), 0);
    let projection = world.projection();
    assert_eq!(
        projection.provider_threads.last().unwrap()["nativeThreadRef"]["nativeId"],
        "native-resume-thread"
    );
    assert_eq!(projection.context_handoffs, Vec::<Value>::new());
    assert_matches(
        projection.runs.last().unwrap(),
        &json!({ "status": "failed", "startedAt": null }),
    );
    assert_matches(
        &json!(projection.turn_items),
        &json!([{
            "type": "error",
            "title": "Provider turn failed to start",
            "failure": { "class": "provider_error", "message": detail },
        }]),
    );
}

#[tokio::test]
async fn does_not_mistake_a_failed_state_read_for_a_superseded_run() {
    let world = continuing(Options {
        fail_reads_after_running: true,
        ..Options::default()
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(last_run_status(&world), "running");
    let controls = world.root_run();
    let start = (controls.should_start_provider_turn)().await;
    assert!(
        matches!(start, Err(ProjectionStoreV2Error::Read(_))),
        "{start:?}"
    );
    let finalize = (controls.should_finalize_run)().await;
    assert!(
        matches!(finalize, Err(ProjectionStoreV2Error::Read(_))),
        "{finalize:?}"
    );
}
