//! A launch through the message intake, which gives the thread its own copies of the files.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::fixture::{Harness, PROJECT, send_input};
use crate::attachment_claims::{ChatAttachment, ServerConfigLike, resolve_attachment_path};
use crate::orchestrator::prelude::list;
use crate::orchestrator::world::codex;
use crate::thread_launch_service::ThreadLaunchService;
use crate::thread_management_service::tests::fixture::management_of;
use crate::thread_management_service::{ThreadManagementFailure, ThreadManagementSendMode as Mode};
use crate::thread_message_intake::tests::{Folder, Paths, files, pending_id};
use crate::thread_message_intake::{
    ThreadLaunchFailure, ThreadLaunchResult, ThreadLaunches, ThreadMessageIntake,
    ThreadMessageIntakeError, ThreadMessageIntakeServices, layer,
};

const THREAD: &str = "intake-thread";

/// Launches, and then loses the result.
struct LostResult(Arc<ThreadLaunchService>);

impl ThreadLaunches for LostResult {
    fn launch<'a>(
        &'a self,
        input: &'a Value,
    ) -> BoxFuture<'a, Result<ThreadLaunchResult, ThreadLaunchFailure>> {
        Box::pin(async move {
            ThreadLaunches::launch(&*self.0, input).await?;
            Err(ThreadLaunchFailure::Launch {
                operation: "create-thread",
                command_id: input["commandId"].as_str().unwrap().to_owned(),
                project_id: PROJECT.to_owned(),
                thread_id: None,
                cause: "lost result after acceptance".into(),
            })
        })
    }
}

struct Uploads(Folder);

impl Uploads {
    fn new() -> Self {
        let folder = std::env::temp_dir().join(format!("ortres-launch-{}", random_uuid_v4()));
        std::fs::create_dir(&folder).unwrap();
        Self(Folder(folder))
    }

    fn dir(&self) -> String {
        self.0.0.to_str().unwrap().to_owned()
    }

    fn intake(&self, harness: &Harness, launches: Arc<dyn ThreadLaunches>) -> ThreadMessageIntake {
        layer(ThreadMessageIntakeServices {
            threads: management_of(&harness.threads),
            launches,
            answer_paths: Arc::new(Paths),
            config: ServerConfigLike {
                attachments_dir: self.dir(),
            },
            fs: Arc::new(files(Arc::new(Semaphore::new(1000)))),
            ensure_extracted: Arc::new(|_| Box::pin(async { None })),
        })
    }

    fn path(&self, attachment: &Value) -> String {
        let attachment: ChatAttachment = serde_json::from_value(attachment.clone()).unwrap();
        resolve_attachment_path(&self.dir(), &attachment).unwrap()
    }

    fn upload(&self, attachment: &Value, bytes: &[u8]) {
        std::fs::write(self.path(attachment), bytes).unwrap();
    }

    fn bytes(&self, attachment: &Value) -> Vec<u8> {
        std::fs::read(self.path(attachment)).unwrap()
    }

    /// How many files belong to a thread.
    fn claimed(&self) -> usize {
        let entries = std::fs::read_dir(&self.0.0).unwrap();
        let names = entries.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.filter(|name| !name.starts_with("pending-")).count()
    }
}

fn message(projection: &Value, id: &str) -> Value {
    let mut messages = list(projection, "messages").iter();
    messages
        .find(|message| message["id"] == id)
        .unwrap()
        .clone()
}

fn launch_failure(failure: ThreadMessageIntakeError) -> (&'static str, &'static str) {
    let ThreadMessageIntakeError::Launch(ThreadLaunchFailure::Launch {
        operation, cause, ..
    }) = failure
    else {
        panic!("expected ThreadLaunchError, got {failure:?}");
    };
    let cause = cause.downcast_ref::<ThreadManagementFailure>();
    (operation, cause.map_or("", ThreadManagementFailure::tag))
}

#[tokio::test]
async fn shared_intake_preserves_durable_attachment_bytes_after_a_lost_launch_result() {
    let uploads = Uploads::new();
    let harness = Harness::new().await;
    let attachment = json!({
        "type": "image",
        "id": pending_id(),
        "name": "image.png",
        "mimeType": "image/png",
        "sizeBytes": 4,
    });
    uploads.upload(&attachment, &[1, 2, 3, 4]);
    let input = json!({
        "commandId": "intake-launch",
        "threadId": THREAD,
        "projectId": PROJECT,
        "title": "New thread",
        "modelSelection": codex(),
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "workspaceStrategy": {"type": "root"},
        "createdBy": "user",
        "creationSource": "web",
        "initialMessage": {
            "messageId": "intake-first",
            "text": "First [file](t3-context://v1/file/intake-file)",
            "context": {
                "version": 1,
                "records": [{
                    "version": 1,
                    "contextId": "intake-file",
                    "kind": "file",
                    "label": "image.png",
                    "attachmentId": attachment["id"],
                    "name": "image.png",
                    "mimeType": "image/png",
                    "sizeBytes": 4,
                }],
            },
            "attachments": [attachment],
        },
    });
    let losing = uploads.intake(
        &harness,
        Arc::new(LostResult(Arc::clone(&harness.launches))),
    );
    let failed = harness.world.ends(losing.launch_thread(&input)).await;
    assert_eq!(failed.unwrap_err().tag(), "ThreadLaunchError");
    let accepted = harness.world.projection(THREAD).await;
    let stored = message(&accepted, "intake-first");
    let stored_file = &stored["attachments"][0];
    assert_ne!(stored_file["id"], attachment["id"]);
    let record = &stored["context"]["records"][0];
    assert_eq!(record["attachmentId"], stored_file["id"]);
    let mut items = list(&accepted, "turnItems").iter();
    let user_item = items
        .find(|item| item["type"] == "user_message" && item["messageId"] == stored["id"])
        .unwrap();
    assert_eq!(user_item["context"], stored["context"]);
    assert_eq!(uploads.bytes(stored_file), [1, 2, 3, 4]);
    assert_eq!(uploads.bytes(&attachment), [1, 2, 3, 4]);

    let intake = uploads.intake(&harness, Arc::clone(&harness.launches) as _);
    let launch = async |input: &Value| harness.world.ends(intake.launch_thread(input)).await;
    let dispatch = async |command: &Value| {
        harness
            .world
            .ends(intake.dispatch_command(command.clone(), true))
            .await
    };
    let replayed = launch(&input).await.unwrap().projection;
    assert_eq!(replayed["messages"][0]["id"], stored["id"]);
    assert_eq!(
        replayed["messages"][0]["attachments"],
        stored["attachments"]
    );
    assert_eq!(uploads.claimed(), 1);

    let mut duplicate = input.clone();
    duplicate["commandId"] = json!("intake-duplicate-create");
    duplicate["initialMessage"]["messageId"] = json!("intake-duplicate");
    let duplicate = launch(&duplicate).await.unwrap_err();
    assert_eq!(
        launch_failure(duplicate),
        ("create-thread", "OrchestratorThreadAlreadyExistsError")
    );
    assert_eq!(uploads.claimed(), 1);
    assert_eq!(uploads.bytes(stored_file), [1, 2, 3, 4]);
    assert_eq!(uploads.bytes(&attachment), [1, 2, 3, 4]);

    let mut missing_project = input.clone();
    missing_project["commandId"] = json!("intake-no-project");
    missing_project["projectId"] = json!("missing-project");
    let missing_project = launch(&missing_project).await.unwrap_err();
    assert_eq!(missing_project.tag(), "ThreadLaunchError");
    assert_eq!(uploads.claimed(), 1);
    let sent = |command_id: &str, thread_id: &str, message_id: &str, text: &str, mode: &str| {
        json!({
            "type": "message.dispatch",
            "commandId": command_id,
            "threadId": thread_id,
            "messageId": message_id,
            "text": text,
            "attachments": [attachment],
            "dispatchMode": {"type": mode},
            "createdBy": "user",
            "creationSource": "web",
        })
    };
    let missing_thread = sent(
        "intake-no-thread",
        "missing-thread",
        "intake-missing",
        "Missing",
        "start_immediately",
    );
    let missing_thread = dispatch(&missing_thread).await.unwrap_err();
    assert_eq!(missing_thread.tag(), "OrchestratorProjectionError");
    assert_eq!(uploads.claimed(), 1);

    let second = sent(
        "intake-dispatch",
        THREAD,
        "intake-second",
        "Second",
        "queue_after_active",
    );
    dispatch(&second).await.unwrap();
    dispatch(&second).await.unwrap();
    let queued = harness.world.projection(THREAD).await;
    let mut runs = list(&queued, "runs").iter();
    let queued_run = runs
        .find(|run| run["userMessageId"] == "intake-second")
        .unwrap();
    assert_eq!(queued_run["status"], json!("queued"));
    let kept = message(&queued, "intake-second")["attachments"][0].clone();
    let file = json!({
        "type": "file",
        "id": format!("{}-pdf", pending_id()),
        "name": "queued.pdf",
        "mimeType": "application/pdf",
        "sizeBytes": 4,
    });
    uploads.upload(&file, &[5, 6, 7, 8]);
    let edit = |command_id: &str, text: &str, attachments: Value| {
        json!({
            "type": "queued-run.edit",
            "commandId": command_id,
            "threadId": THREAD,
            "runId": queued_run["id"],
            "text": text,
            "attachments": attachments,
        })
    };
    let edited = edit("intake-edit", "Edited with a file", json!([kept, file]));
    dispatch(&edited).await.unwrap();
    dispatch(&edited).await.unwrap();
    let edited = message(&harness.world.projection(THREAD).await, "intake-second");
    let attachments = list(&edited, "attachments");
    assert_eq!(attachments.len(), 2);
    assert_eq!(attachments[0], kept);
    assert_ne!(attachments[1]["id"], file["id"]);
    assert_eq!(uploads.bytes(&attachments[1]), [5, 6, 7, 8]);
    assert_eq!(uploads.bytes(&file), [5, 6, 7, 8]);
    let before_rejected_edit = uploads.claimed();
    let rejected = dispatch(&edit("intake-edit-rejected", "", json!([file]))).await;
    assert_eq!(
        rejected.unwrap_err().tag(),
        "OrchestratorCommandRejectedError"
    );
    assert_eq!(uploads.claimed(), before_rejected_edit);
    assert_eq!(uploads.bytes(&file), [5, 6, 7, 8]);

    let mut third = send_input("intake-send", THREAD, "intake-third", "Third", Mode::Queue);
    third.attachments = vec![attachment.clone()];
    third.created_by = "agent".to_owned();
    third.creation_source = "mcp".to_owned();
    for _ in 0..2 {
        let sent = harness.world.ends(intake.send_to_thread(&third)).await;
        sent.unwrap();
    }
    assert_eq!(uploads.claimed(), 4);
    let last = harness.world.projection(THREAD).await;
    let messages = list(&last, "messages");
    assert_eq!(messages.len(), 3);
    for message in messages {
        assert_eq!(uploads.bytes(&message["attachments"][0]), [1, 2, 3, 4]);
    }
}

#[tokio::test]
async fn a_launch_input_with_an_unknown_mode_is_refused_before_anything_is_stored() {
    let harness = Harness::new().await;
    let input = json!({
        "commandId": "intake-unknown-mode",
        "threadId": THREAD,
        "projectId": PROJECT,
        "title": "New thread",
        "modelSelection": codex(),
        "runtimeMode": "everything",
        "interactionMode": "default",
        "workspaceStrategy": {"type": "root"},
        "createdBy": "user",
        "creationSource": "web",
    });
    let refused = ThreadLaunches::launch(&*harness.launches, &input).await;
    let Err(ThreadLaunchFailure::Launch { operation, .. }) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(operation, "resolve-project");
    assert_eq!(harness.world.shell(THREAD).await, None);
}
