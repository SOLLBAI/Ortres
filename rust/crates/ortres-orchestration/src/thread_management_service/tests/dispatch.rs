use serde_json::{Value, json};

use super::fixture::{FakeOrchestrator, Setup, World, over, records};
use crate::command_receipt_store::{
    self, AnyCommandReceiptV2, CommandReceiptStoreV2Shape, CommandReceiptV2, CommandReceiptV2Status,
};
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use crate::thread_management_service::dispatch::existing_thread_ids_for_command;
use crate::thread_management_service::{
    ThreadManagementError, ThreadManagementFailure, ThreadManagementInterruptInput,
    ThreadManagementInterruptResult, ThreadManagementProvenance, with_creation_provenance,
};

const PROJECT: &str = "project:thread-management:chokepoint";
const THREAD: &str = "thread:thread-management:chokepoint";

#[test]
fn stamps_authoritative_provenance_on_commands_that_create_threads_or_messages() {
    let created = json!({
        "type": "thread.create",
        "createdBy": "agent",
        "creationSource": "mcp",
        "commandId": "command:thread-management:create",
        "threadId": "thread:thread-management:create",
        "projectId": "project:thread-management",
        "title": "Thread management",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5-codex" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "linkOrigin": { "sessionId": "forged", "label": "Somewhere else" },
        "delegatedFrom": {
            "environmentId": "environment:elsewhere",
            "threadId": "thread:elsewhere",
            "title": "Somewhere else",
        },
        "initialMessage": {
            "messageId": "message:thread-management:forged",
            "text": "Forged",
            "attachments": [],
        },
        "workflowRun": {
            "environmentId": "environment:elsewhere",
            "runId": "run-1",
            "workflow": "fix",
            "step": "write",
        },
    });
    let provenance = ThreadManagementProvenance {
        created_by: "user".to_owned(),
        creation_source: "web".to_owned(),
    };
    assert_eq!(
        with_creation_provenance(created, &provenance),
        json!({
            "type": "thread.create",
            "createdBy": "user",
            "creationSource": "web",
            "commandId": "command:thread-management:create",
            "threadId": "thread:thread-management:create",
            "projectId": "project:thread-management",
            "title": "Thread management",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5-codex" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
        })
    );
    let stopped = json!({ "type": "thread.stop", "createdBy": "agent" });
    assert_eq!(
        with_creation_provenance(stopped.clone(), &provenance),
        stopped
    );
}

#[test]
fn a_command_names_the_threads_whose_transcript_it_needs() {
    let command = |kind: &str| {
        json!({
            "type": kind,
            "threadId": "own",
            "sourceThreadId": "source",
            "targetThreadId": "target",
            "parentThreadId": "parent",
        })
    };
    for (kind, expected) in [
        ("thread.create", &[][..]),
        ("thread.visit", &[]),
        ("thread.mark-unread", &[]),
        ("thread.fork", &["source"]),
        ("thread.merge_back", &["source", "target"]),
        ("thread.created.record", &["parent", "target"]),
        ("delegated_task.request", &["parent"]),
        ("delegated_task.remote.stop", &["parent"]),
        ("message.dispatch", &["own"]),
    ] {
        assert_eq!(existing_thread_ids_for_command(&command(kind)), expected);
    }
    let mut merged = command("thread.merge_back");
    merged["targetThreadId"] = json!("source");
    assert_eq!(existing_thread_ids_for_command(&merged), ["source"]);
}

/// A thread whose instance its project disabled.
fn disabled_instance() -> World {
    Setup {
        orchestrator: FakeOrchestrator::default().with_thread(records(json!({
            "thread": {
                "id": THREAD,
                "projectId": PROJECT,
                "deletedAt": null,
                "modelSelection": { "instanceId": "codex_work", "model": "test" },
            },
        }))),
        settings: json!({
            "providerInstances": { "codex_work": { "driver": "codex", "enabled": true } },
            "projectSettingsOverrides": {
                PROJECT: { "providerInstances": { "codex_work": { "enabled": false } } },
            },
        }),
        ..Setup::default()
    }
    .build()
}

fn continuation(command_id: &str) -> Value {
    json!({
        "type": "message.dispatch",
        "commandId": command_id,
        "threadId": THREAD,
        "messageId": "message:thread-management:chokepoint",
        "text": "Background task completed.",
        "attachments": [],
        "dispatchMode": { "type": "queue_after_active" },
        "createdBy": "agent",
        "creationSource": "server",
    })
}

#[tokio::test]
async fn the_dispatch_chokepoint_refuses_a_continuation_message_dispatch_on_a_project_disabled_instance_before_reaching_the_orchestrator()
 {
    let world = disabled_instance();
    let command = continuation("command:thread-management:chokepoint-disabled");
    let error = world.threads.dispatch(&command).await.unwrap_err();

    let ThreadManagementFailure::Management(ThreadManagementError::ProviderInstanceDisabled {
        project_id,
        instance_id,
    }) = &error
    else {
        panic!("{error:?}")
    };
    assert_eq!(
        (project_id.as_str(), instance_id.as_str()),
        (PROJECT, "codex_work")
    );
    assert_eq!(
        error.to_string(),
        format!("Provider instance \"codex_work\" is disabled for project {PROJECT}.")
    );
    let orchestrator = &world.threads.services.orchestrator;
    assert!(orchestrator.dispatched_types().is_empty());
}

pub async fn insert_receipt(world: &World, thread_id: &str, command_id: &str, command_type: &str) {
    let receipt = AnyCommandReceiptV2::Thread(CommandReceiptV2 {
        command_id: command_id.to_owned(),
        thread_id: thread_id.to_owned(),
        command_type: command_type.to_owned(),
        accepted_at: "2026-01-01T00:00:00.000Z".to_owned(),
        result_sequence: 1,
        status: CommandReceiptV2Status::Accepted,
        error: None,
    });
    let inserted = world
        .receipts
        .run(move |connection| command_receipt_store::layer(connection).insert_if_absent(&receipt));
    assert!(inserted.await.unwrap());
}

#[tokio::test]
async fn a_replay_of_an_already_accepted_command_id_dispatches_despite_the_instance_now_being_disabled()
 {
    let world = disabled_instance();
    let command_id = "command:thread-management:chokepoint-replay";
    insert_receipt(&world, THREAD, command_id, "message.dispatch").await;

    let dispatched = world.threads.dispatch(&continuation(command_id)).await;
    dispatched.unwrap();
    let orchestrator = &world.threads.services.orchestrator;
    assert_eq!(orchestrator.dispatched_types(), ["message.dispatch"]);
}

#[tokio::test]
async fn a_transcript_that_cannot_be_read_fails_the_command() {
    let world = over(FakeOrchestrator::default());
    let command = continuation("command:thread-management:unknown-thread");
    let error = world.threads.dispatch(&command).await.unwrap_err();
    assert!(matches!(
        error,
        ThreadManagementFailure::Orchestrator(OrchestratorError::Projection { .. })
    ));
}

#[tokio::test]
async fn an_interrupt_cancels_a_queued_run_and_stops_an_active_one() {
    let run = |id: &str, ordinal: i64, status: &str| json!({ "id": id, "ordinal": ordinal, "status": status });
    let world = over(FakeOrchestrator::default().with_thread(records(json!({
        "thread": { "id": THREAD, "projectId": PROJECT, "deletedAt": null },
        "runs": [
            run("run:ended", 1, "completed"),
            run("run:active", 2, "running"),
            run("run:queued", 3, "queued"),
        ],
    }))));
    let interrupt = async |run_id: Option<&str>, reason: Option<&str>| {
        let input = ThreadManagementInterruptInput {
            project_id: PROJECT.to_owned(),
            command_id: "command:interrupt".to_owned(),
            thread_id: THREAD.to_owned(),
            run_id: run_id.map(str::to_owned),
            reason: reason.map(str::to_owned),
        };
        world.threads.interrupt_thread(&input).await
    };
    let requested = |id: &str, ordinal: i64, status: &str| {
        ThreadManagementInterruptResult::InterruptRequested {
            run: run(id, ordinal, status),
            dispatch: OrchestratorV2DispatchResult {
                sequence: 1,
                ..OrchestratorV2DispatchResult::default()
            },
        }
    };
    assert_eq!(
        interrupt(Some("run:ended"), None).await.unwrap(),
        ThreadManagementInterruptResult::AlreadyTerminal {
            run: run("run:ended", 1, "completed"),
        }
    );
    let unknown = interrupt(Some("run:unknown"), None).await.unwrap_err();
    assert_eq!(
        unknown.to_string(),
        format!("Run run:unknown does not belong to thread {THREAD}.")
    );
    assert_eq!(
        interrupt(Some("run:queued"), Some("no")).await.unwrap(),
        requested("run:queued", 3, "queued")
    );
    assert_eq!(
        interrupt(None, Some("Enough")).await.unwrap(),
        requested("run:active", 2, "running")
    );
    let orchestrator = &world.threads.services.orchestrator;
    assert_eq!(
        *orchestrator.dispatched.lock().unwrap(),
        [
            json!({
                "type": "queued-run.cancel",
                "commandId": "command:interrupt",
                "threadId": THREAD,
                "runId": "run:queued",
            }),
            json!({
                "type": "run.interrupt",
                "commandId": "command:interrupt",
                "threadId": THREAD,
                "runId": "run:active",
                "reason": "Enough",
            }),
        ]
    );
    orchestrator.change(|records| {
        records.runs[1]["status"] = json!("interrupted");
    });
    assert_eq!(
        interrupt(None, None).await.unwrap(),
        ThreadManagementInterruptResult::NoActiveRun
    );
}
