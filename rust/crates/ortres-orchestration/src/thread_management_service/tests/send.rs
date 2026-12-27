use serde_json::{Value, json};

use super::fixture::{FakeOrchestrator, Setup, World, accepted, records};
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::thread_management_service::{
    SendDelivery, ThreadManagementError, ThreadManagementFailure, ThreadManagementSendInput,
    ThreadManagementSendMode as Mode,
};

const PROJECT: &str = "project:thread-management:worktree-gone";
const THREAD: &str = "thread:thread-management:worktree-gone";
const RUN: &str = "run:thread-management:worktree-gone";
const MESSAGE: &str = "message:thread-management:worktree-gone";

fn send(mode: Mode) -> ThreadManagementSendInput {
    ThreadManagementSendInput {
        project_id: PROJECT.to_owned(),
        command_id: "command:thread-management:worktree-gone".to_owned(),
        thread_id: THREAD.to_owned(),
        message_id: MESSAGE.to_owned(),
        scheduled_task_id: None,
        sender_thread_id: None,
        linked_sender: None,
        text: "Reply with ok.".to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        mode,
        fresh_context: false,
        output_schema: None,
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
    }
}

/// The thread, with a running turn when `running`.
fn thread(running: bool) -> FakeOrchestrator {
    let attempt = "attempt:thread-management:worktree-gone";
    let of_a_turn = |row: Value| if running { json!([row]) } else { json!([]) };
    FakeOrchestrator::default().with_thread(records(json!({
        "thread": {
            "id": THREAD,
            "projectId": PROJECT,
            "deletedAt": null,
            "archivedAt": null,
            "worktreePath": "/worktrees/gone",
            "branch": "t3/gone",
            "modelSelection": { "instanceId": "codex", "model": "test" },
        },
        "runs": of_a_turn(json!({ "id": RUN, "status": "running", "activeAttemptId": attempt })),
        "providerTurns": of_a_turn(json!({ "runAttemptId": attempt, "status": "running" })),
    })))
}

/// Codex is off until a user turns it on, so a send needs the setting.
fn codex_enabled(orchestrator: FakeOrchestrator, worktree_restore_fails: bool) -> World {
    Setup {
        orchestrator,
        settings: json!({ "providerInstances": { "codex": { "driver": "codex", "enabled": true } } }),
        worktree_restore_fails,
        ..Setup::default()
    }
    .build()
}

async fn send_with_a_missing_worktree(running: bool) -> (&'static str, Vec<String>) {
    let world = codex_enabled(thread(running), true);
    let error = world.threads.send_to_thread(&send(Mode::Auto)).await;
    let Err(ThreadManagementFailure::Management(error)) = error else {
        panic!("{error:?}")
    };
    // The mock records no message, so a dispatched send ends in the projection read.
    let orchestrator = &world.threads.services.orchestrator;
    (error.tag(), orchestrator.dispatched_types())
}

#[tokio::test]
async fn send_to_thread_with_a_missing_worktree_that_cannot_be_recreated_fails_a_send_that_starts_a_turn()
 {
    let (tag, dispatched) = send_with_a_missing_worktree(false).await;
    assert_eq!(tag, "ThreadManagementWorktreeRestoreError");
    assert!(dispatched.is_empty());
}

#[tokio::test]
async fn send_to_thread_with_a_missing_worktree_that_cannot_be_recreated_still_steers_a_running_turn()
 {
    let (tag, dispatched) = send_with_a_missing_worktree(true).await;
    assert_eq!(tag, "ThreadManagementDurableRunProjectionError");
    assert_eq!(dispatched, ["message.dispatch"]);
}

#[tokio::test]
async fn a_send_reports_how_its_message_was_delivered() {
    let steers = json!({ "type": "steer_active", "targetRunId": RUN });
    let restarts = json!({ "type": "restart_active", "targetRunId": RUN });
    let queues = json!({ "type": "queue_after_active" });
    let starts = json!({ "type": "start_immediately" });
    for (mode, fresh, running, intent, dispatch_mode, delivery) in [
        (
            Mode::Auto,
            false,
            false,
            "turn_start",
            &starts,
            SendDelivery::Started,
        ),
        (
            Mode::Auto,
            false,
            true,
            "steer",
            &steers,
            SendDelivery::Steered,
        ),
        (
            Mode::Queue,
            false,
            true,
            "queued_turn",
            &queues,
            SendDelivery::Queued,
        ),
        (
            Mode::Steer,
            false,
            true,
            "steer",
            &steers,
            SendDelivery::Steered,
        ),
        (
            Mode::Restart,
            false,
            true,
            "steer",
            &restarts,
            SendDelivery::Restarted,
        ),
        // A fresh send never joins a running turn.
        (
            Mode::Steer,
            true,
            true,
            "queued_turn",
            &queues,
            SendDelivery::Queued,
        ),
        (
            Mode::Restart,
            true,
            true,
            "queued_turn",
            &queues,
            SendDelivery::Queued,
        ),
    ] {
        let orchestrator = FakeOrchestrator {
            dispatch: Box::new(move |orchestrator, _| {
                orchestrator.change(|records| {
                    records
                        .runs
                        .push(json!({ "id": "run:sent", "status": "running" }));
                    records.messages = vec![json!({ "id": MESSAGE, "runId": "run:sent" })];
                    records.turn_items = vec![json!({
                        "type": "user_message",
                        "messageId": MESSAGE,
                        "inputIntent": intent,
                    })];
                });
                Ok(accepted())
            }),
            ..thread(running)
        };
        let world = codex_enabled(orchestrator, false);
        let input = ThreadManagementSendInput {
            fresh_context: fresh,
            ..send(mode)
        };
        let sent = world.threads.send_to_thread(&input).await.unwrap();
        assert_eq!(sent.delivery, delivery, "{mode:?} {intent}");
        assert_eq!(sent.run["id"], "run:sent");
        let orchestrator = &world.threads.services.orchestrator;
        let command = orchestrator.dispatched.lock().unwrap()[0].clone();
        assert_eq!(command["dispatchMode"], *dispatch_mode);
        assert_eq!(command.get("freshContext"), fresh.then_some(&json!(true)));
        assert_eq!(
            command.get("deliveryIntent"),
            (mode == Mode::Auto).then_some(&json!("auto"))
        );
    }
}

#[tokio::test]
async fn a_restart_that_became_the_next_turn_is_told_from_a_start() {
    let orchestrator = FakeOrchestrator {
        dispatch: Box::new(|orchestrator, _| {
            orchestrator.change(|records| {
                records
                    .runs
                    .push(json!({ "id": "run:next", "status": "queued" }));
                records.messages = vec![json!({ "id": MESSAGE, "runId": "run:next" })];
            });
            Ok(OrchestratorV2DispatchResult {
                stored_events: vec![json!({
                    "event": {
                        "type": "turn-item.updated",
                        "payload": { "type": "run_interrupt_request", "runId": RUN },
                    },
                })],
                ..accepted()
            })
        }),
        ..thread(true)
    };
    let world = codex_enabled(orchestrator, false);
    let sent = world.threads.send_to_thread(&send(Mode::Restart)).await;
    let sent = sent.unwrap();
    assert_eq!(sent.delivery, SendDelivery::Restarted);
    assert_eq!(sent.turn_item, None);
}

#[tokio::test]
async fn an_explicit_steer_needs_a_running_turn() {
    for (mode, done) in [(Mode::Steer, "steered"), (Mode::Restart, "restarted")] {
        let world = codex_enabled(thread(false), false);
        let error = world.threads.send_to_thread(&send(mode)).await.unwrap_err();
        assert!(matches!(
            error,
            ThreadManagementFailure::Management(ThreadManagementError::NoSteerableRun { .. })
        ));
        assert_eq!(
            error.to_string(),
            format!("Thread {THREAD} has no running turn that can be {done}.")
        );
    }
}
