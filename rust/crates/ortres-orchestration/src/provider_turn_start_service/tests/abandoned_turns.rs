//! Turns a failed or interrupted run left running at the provider.

use std::sync::Arc;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::*;
use super::harness::*;
use crate::orchestrator::helpers::find;

fn continuing(previous_turn: PreviousTurn) -> Arc<World> {
    World::new(Options {
        text: "Continue".to_owned(),
        previous_turn: Some(previous_turn),
        ..Options::default()
    })
}

fn previous(run_status: &'static str, turn_status: &'static str) -> PreviousTurn {
    PreviousTurn {
        run_status,
        turn_status,
        ..PreviousTurn::default()
    }
}

fn last_run_status(world: &World) -> Value {
    world.projection().runs.last().unwrap()["status"].clone()
}

#[tokio::test]
async fn recovers_an_abandoned_failed_turn_before_continuing_its_native_conversation() {
    let world = continuing(previous("failed", "running"));

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("interruptTurn"), 1);
    assert_eq!(last_run_status(&world), "running");
    let turn = world.projection().provider_turns[0].clone();
    assert_eq!(turn["status"], "interrupted");
    assert!(!turn["completedAt"].is_null(), "{turn}");
    assert_eq!(world.count("startRootRun"), 1);
    assert_eq!(
        world.root_run().provider_thread["nativeThreadRef"]["nativeId"],
        "existing-native-conversation"
    );
}

#[tokio::test]
async fn recovers_a_running_turn_its_interrupted_run_left_behind_on_a_superseded_attempt() {
    let world = continuing(PreviousTurn {
        superseded_turn: true,
        ..previous("interrupted", "running")
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("interruptTurn"), 1);
    // The steered attempt's turn was already interrupted in the fixture; the
    // repair this asserts is the running turn left on the superseded attempt.
    let turns = world.projection().provider_turns;
    let abandoned = find(&turns, Some(PREVIOUS_TURN)).unwrap();
    assert_eq!(abandoned["status"], "interrupted");
    assert!(!abandoned["completedAt"].is_null(), "{abandoned}");
    assert_eq!(last_run_status(&world), "running");
    assert_eq!(world.count("startRootRun"), 1);
}

#[tokio::test]
async fn continues_without_interrupting_when_recovery_does_not_apply() {
    let rows = [
        ("failed, turn completed", previous("failed", "completed")),
        (
            "completed, turn completed",
            previous("completed", "completed"),
        ),
        (
            "different thread",
            PreviousTurn {
                different_thread: true,
                ..previous("failed", "running")
            },
        ),
        (
            "no live session",
            PreviousTurn {
                no_live_session: true,
                ..previous("failed", "running")
            },
        ),
        (
            "turn already interrupted",
            PreviousTurn {
                interrupt_failure: true,
                ..previous("failed", "interrupted")
            },
        ),
    ];
    for (name, previous_turn) in rows {
        let world = continuing(previous_turn);

        assert_eq!(world.start().await, Ok(()), "{name}");

        assert_eq!(world.count("interruptTurn"), 0, "{name}");
        assert_eq!(last_run_status(&world), "running", "{name}");
    }
}

#[tokio::test]
async fn leaves_delegated_children_to_their_own_runs_when_the_parent_starts_a_turn() {
    let world = continuing(previous("completed", "completed"));
    {
        let projection = &mut world.state().projection;
        let thread_id = projection.thread["id"].clone();
        let run_id = projection.runs[0]["id"].clone();
        let completed_child = |origin: &str| {
            json!({
                "id": format!("node:{origin}"),
                "threadId": thread_id,
                "runId": run_id,
                "parentNodeId": format!("node:{origin}:parent"),
                "origin": origin,
                "createdBy": "agent",
                "driver": "codex",
                "providerInstanceId": "codex",
                "providerThreadId": format!("provider-thread:{origin}"),
                "childThreadId": format!("thread:{origin}"),
                "nativeTaskRef": null,
                "prompt": "work",
                "title": null,
                "model": null,
                "status": "completed",
                "result": "done",
                "startedAt": null,
                "completedAt": null,
                "updatedAt": AT,
            })
        };
        projection.subagents = vec![
            completed_child("provider_native"),
            completed_child("app_owned"),
        ];
    }

    assert_eq!(world.start().await, Ok(()));

    // A delegated child thread has its own run on the shared session; a parent run that also
    // owns it ingests every one of the child's later items a second time.
    let root_run = world.root_run();
    assert_eq!(root_run.related_thread_ids, ["thread:provider_native"]);
    assert_eq!(
        root_run.related_provider_thread_ids,
        ["provider-thread:provider_native"]
    );
}

#[tokio::test]
async fn does_not_start_another_turn_when_abandoned_turn_cleanup_fails() {
    let world = continuing(PreviousTurn {
        interrupt_failure: true,
        ..previous("failed", "running")
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(world.count("interruptTurn"), 1);
    assert_eq!(world.count("startRootRun"), 0);
    assert_eq!(last_run_status(&world), "failed");
}

#[tokio::test]
async fn retries_abandoned_turn_cleanup_without_failing_the_continuation_early() {
    let world = continuing(PreviousTurn {
        interrupt_failure: true,
        ..previous("failed", "running")
    });

    let result = world.start_with_retry().await;

    assert!(
        matches!(result, Err(ProviderTurnStartExit::Failed(_))),
        "{result:?}"
    );
    assert_eq!(last_run_status(&world), "starting");
    assert_eq!(world.count("open"), 0);
}

#[tokio::test]
async fn does_not_start_the_continuation_if_recording_recovery_fails() {
    let world = World::new(Options {
        text: "Continue".to_owned(),
        previous_turn: Some(previous("failed", "running")),
        write_failure: true,
        ..Options::default()
    });

    let result = world.start().await;

    assert!(
        matches!(result, Err(ProviderTurnStartExit::Failed(_))),
        "{result:?}"
    );
    assert_eq!(last_run_status(&world), "starting");
    assert_eq!(world.projection().provider_turns[0]["status"], "running");
    assert_eq!(world.count("open"), 0);
}

#[tokio::test]
async fn does_not_resume_a_continuation_stopped_while_recovery_was_in_flight() {
    let world = continuing(PreviousTurn {
        interrupt_current_run: true,
        ..previous("failed", "running")
    });

    assert_eq!(world.start().await, Ok(()));

    assert_eq!(last_run_status(&world), "interrupted");
    assert_eq!(world.count("open"), 0);
}

#[tokio::test]
async fn a_nul_in_the_native_history_moves_the_conversation_to_a_fresh_session() {
    for (message, resumes) in [
        (
            "Prompt text cannot contain a NUL (U+0000) character. (request id: 1)",
            0,
        ),
        ("Too many requests", 1),
    ] {
        let error = json!({
            "type": "error",
            "id": "previous-error",
            "threadId": THREAD,
            "runId": "previous-failed-run",
            "nodeId": "previous-root",
            "providerThreadId": PROVIDER_THREAD,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": 0,
            "status": "failed",
            "title": "Provider error",
            "startedAt": AT,
            "completedAt": AT,
            "updatedAt": AT,
            "failure": { "class": "provider_error", "message": message, "code": null },
        });
        let world = World::new(Options {
            text: "Continue".to_owned(),
            runs_turns: true,
            native_goals: Some(false),
            goal_driver: Some("acpRegistry"),
            previous_turn: Some(previous("failed", "failed")),
            history: Some(vec![error]),
            ..Options::default()
        });

        assert_eq!(world.start().await, Ok(()), "{message}");

        assert_eq!(world.count("resumeThread"), resumes, "{message}");
        assert_eq!(
            world.root_run().provider_thread["nativeThreadRef"]["nativeId"],
            "fresh-native-thread",
            "{message}"
        );
    }
}
