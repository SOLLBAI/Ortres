#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `apps/server/src/project/ProjectService.deletion.test.ts`.

use ortres_orchestration::command_receipt_store::CommandReceiptV2Status;
use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_orchestration::thread_deletion::plan_thread_deletion;
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::thread_records::deletion::get_deletion_records;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::test_fixture::*;
use super::*;

fn fixture() -> Fixture {
    Fixture::with_metadata(
        Arc::new(Repositories(Box::new(|_| None))),
        Arc::new(Icons(Box::new(|_| Ok(None)))),
    )
}

async fn seed_project(fixture: &Fixture, project_id: &str) {
    fixture
        .execute(&format!(
            "INSERT INTO projection_projects (
               project_id, title, workspace_root, default_model_selection_json,
               scripts_json, created_at, updated_at, deleted_at
             ) VALUES (
               '{project_id}', 'Deletion test', '/work/{project_id}', NULL,
               '[]', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', NULL
             )"
        ))
        .await;
}

async fn seed_legacy_thread(fixture: &Fixture, project_id: &str, thread_id: &str, title: &str) {
    fixture
        .execute(&format!(
            r#"INSERT INTO projection_threads (
                 thread_id, project_id, title, model_selection_json,
                 runtime_mode, interaction_mode, branch, worktree_path, latest_turn_id,
                 created_at, updated_at, archived_at, deleted_at
               ) VALUES (
                 '{thread_id}', '{project_id}', '{title}',
                 '{{"instanceId":"codex","model":"gpt-5.4"}}',
                 'full-access', 'default', NULL, NULL, NULL,
                 '2026-01-01T00:00:00.000Z', '2026-01-04T00:00:00.000Z', NULL, NULL
               )"#
        ))
        .await;
}

async fn write_threads(fixture: &Fixture, project_id: &str, thread_ids: &[&str]) {
    let events = (thread_ids.iter())
        .map(|thread_id| native_thread_created(project_id, thread_id))
        .collect();
    fixture
        .sink
        .write(WriteWithEffectsInput {
            events,
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn projection(fixture: &Fixture, thread_id: &str) -> Value {
    let read = fixture
        .deps
        .sql
        .run(|connection| read_thread_projection(connection, thread_id))
        .await;
    let ThreadProjectionRead::Projection(projection) = read.unwrap() else {
        panic!("{thread_id} has a projection");
    };
    projection
}

async fn is_deleted(fixture: &Fixture, thread_id: &str) -> bool {
    !projection(fixture, thread_id).await["thread"]["deletedAt"].is_null()
}

fn delete(command_id: &str, project_id: &str, force: Option<bool>) -> ProjectDeleteInput {
    ProjectDeleteInput {
        command_id: command_id.to_owned(),
        project_id: project_id.to_owned(),
        force,
    }
}

fn is_child_failure(error: &ProjectServiceError) -> bool {
    matches!(
        error,
        ProjectServiceError::Operation(ProjectOperationError {
            operation: ProjectOperation::DeleteThread,
            ..
        })
    )
}

/// Fails the second child it is asked to delete.
struct FailingSecondChild {
    sink: Arc<SqlEventSink>,
    attempts: Mutex<Vec<String>>,
}

impl ProjectEventSink for FailingSecondChild {
    fn commit_project_command(
        &self,
        input: CommitProjectCommandInput,
    ) -> BoxFuture<'_, Result<CommitProjectCommandResult, EventSinkWriteError>> {
        Box::pin(self.sink.commit_project_command(input))
    }

    fn commit_rejected_project_command(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> BoxFuture<'_, Result<ProjectCommandReceiptV2, EventSinkWriteError>> {
        Box::pin(self.sink.commit_rejected_project_command(input))
    }

    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<CommitCommandResult, EventSinkWriteError>> {
        Box::pin(async move {
            let attempt = {
                let mut attempts = self.attempts.lock().unwrap();
                attempts.push(input.thread_id.clone());
                attempts.len()
            };
            if attempt == 2 {
                return Err(EventSinkWriteError {
                    event_count: i64::try_from(input.events.len()).unwrap(),
                    command_id: Some(input.command_id),
                    cause: Some(json!("Injected failure for the second child")),
                });
            }
            self.sink.commit_command(input).await
        })
    }
}

#[tokio::test]
async fn retries_a_partial_project_deletion_without_repeating_child_events_or_cleanup() {
    let fixture = fixture();
    let project_id = "project:partial-deletion";
    let thread_ids = ["thread:delete-a", "thread:delete-b"];
    let command_id = "command:partial-project-delete";
    seed_project(&fixture, project_id).await;
    fixture.set_time("2026-09-04T12:00:00.000Z");
    write_threads(&fixture, project_id, &thread_ids).await;
    let sink = Arc::new(FailingSecondChild {
        sink: Arc::clone(&fixture.sink),
        attempts: Mutex::default(),
    });
    let service = fixture.service_over(Arc::clone(&sink) as Arc<dyn ProjectEventSink>);
    let input = delete(command_id, project_id, Some(true));
    let failure = service.delete(input.clone()).await.unwrap_err();
    assert!(is_child_failure(&failure), "{failure:?}");
    let attempts = sink.attempts.lock().unwrap().clone();
    let [first, failed] = attempts.as_slice() else {
        panic!("both children were attempted: {attempts:?}");
    };
    assert_ne!(first, failed);
    assert!(
        service
            .get_by_id(project_id, false)
            .await
            .unwrap()
            .is_some()
    );
    assert!(is_deleted(&fixture, first).await);
    assert!(!is_deleted(&fixture, failed).await);

    let read_deletions = || {
        fixture.rows(
            "SELECT stream_id, event_type, sequence, command_id
             FROM orchestration_events
             WHERE event_type IN ('thread.deleted', 'project.deleted')
             ORDER BY sequence ASC",
        )
    };
    let read_cleanup = || {
        fixture.rows(
            "SELECT thread_id, effect_type, effect_id, command_id
             FROM orchestration_v2_effect_outbox
             ORDER BY effect_id ASC",
        )
    };
    let cleanup_of = |thread_id: &str| {
        let command_id = format!("{command_id}:delete-thread:{thread_id}");
        [
            "preview.cleanup",
            "scheduled-tasks.cleanup",
            "terminal.cleanup",
        ]
        .map(|effect| {
            let effect_id = format!("effect:{command_id}:{effect}");
            [thread_id, effect, &effect_id, &command_id]
                .map(|cell| json!(cell))
                .to_vec()
        })
    };
    let partial_events = read_deletions().await;
    let partial_cleanup = read_cleanup().await;
    assert_eq!(partial_events.len(), 1);
    assert_eq!(
        json!(partial_events[0][..2]),
        json!([first, "thread.deleted"])
    );
    assert_eq!(partial_cleanup, cleanup_of(first));

    let deleted = service.delete(input).await.unwrap();
    assert!(deleted.deleted_at.is_some());
    assert_eq!(service.get_by_id(project_id, false).await.unwrap(), None);
    assert_eq!(
        *sink.attempts.lock().unwrap(),
        [first.as_str(), failed, failed]
    );
    for thread_id in thread_ids {
        assert!(is_deleted(&fixture, thread_id).await);
    }
    let final_events = read_deletions().await;
    let kinds: Vec<_> = final_events.iter().map(|event| &event[..2]).collect();
    assert_eq!(
        json!(kinds),
        json!([
            [first, "thread.deleted"],
            [failed, "thread.deleted"],
            [project_id, "project.deleted"],
        ])
    );
    assert_eq!(final_events[0], partial_events[0]);
    assert_eq!(final_events[2][3], command_id);
    let mut expected = [cleanup_of(first), cleanup_of(failed)].concat();
    expected.sort_by_key(|effect| effect[2].as_str().map(str::to_owned));
    assert_eq!(read_cleanup().await, expected);
}

#[tokio::test]
async fn hydrates_a_migrated_transcript_before_deleting_its_project_and_cleaning_attachments() {
    let fixture = fixture();
    let project_id = "project:legacy-deletion";
    let thread_id = "thread:legacy-deletion";
    let command_id = "command:legacy-project-delete";
    seed_project(&fixture, project_id).await;
    seed_legacy_thread(&fixture, project_id, thread_id, "Legacy thread").await;
    let screenshot = r#"[{"type":"image","id":"legacy_screenshot","name":"screenshot.png","mimeType":"image/png","sizeBytes":128}]"#;
    for (day, role, text, attachments) in [
        (1, "user", "First question with screenshot", screenshot),
        (2, "assistant", "First answer", "[]"),
        (3, "user", "Follow-up question", "[]"),
        (4, "assistant", "Follow-up answer", "[]"),
    ] {
        let at = format!("2026-01-0{day}T01:00:00.000Z");
        fixture
            .execute(&format!(
                "INSERT INTO projection_thread_messages (
                   message_id, thread_id, turn_id, role, text, attachments_json,
                   is_streaming, created_at, updated_at
                 ) VALUES (
                   'message:legacy-delete:{day}', '{thread_id}', NULL, '{role}', '{text}',
                   '{attachments}', 0, '{at}', '{at}'
                 )"
            ))
            .await;
    }
    fixture.set_time("2026-09-04T12:00:00.000Z");
    let importer = &fixture.deps.legacy_importer;
    let service = fixture.service();
    let imported = importer.reconcile_shells().await.unwrap();
    assert_eq!(
        (
            imported.imported_thread_count,
            imported.imported_message_count
        ),
        (1, 2)
    );
    assert_eq!(importer.pending_thread_count().await.unwrap(), 1);
    let messages = |projection: &Value| projection["messages"].as_array().unwrap().clone();
    let shell = messages(&projection(&fixture, thread_id).await);
    let shell_ids: Vec<_> = shell.iter().map(|message| &message["id"]).collect();
    assert_eq!(
        shell_ids,
        ["message:legacy-delete:3", "message:legacy-delete:4"]
    );
    assert!(
        (shell.iter()).all(|message| message["attachments"] == json!([])),
        "{shell:?}"
    );

    let deleted = service.delete(delete(command_id, project_id, Some(true)));
    assert!(deleted.await.unwrap().deleted_at.is_some());
    assert_eq!(service.get_by_id(project_id, false).await.unwrap(), None);
    assert!(is_deleted(&fixture, thread_id).await);
    assert_eq!(messages(&projection(&fixture, thread_id).await).len(), 4);
    assert_eq!(importer.pending_thread_count().await.unwrap(), 0);
    let rows = fixture
        .rows(&format!(
            "SELECT v2.deleted_at IS NOT NULL, project.deleted_at IS NOT NULL
             FROM orchestration_v2_projection_threads AS v2
             JOIN projection_projects AS project ON project.project_id = v2.project_id
             WHERE v2.thread_id = '{thread_id}'"
        ))
        .await;
    assert_eq!(json!(rows), json!([[1, 1]]));
    let legacy_events = fixture
        .rows(&format!(
            "SELECT sequence FROM orchestration_events
             WHERE application_event_version = 1 AND stream_id = '{thread_id}'"
        ))
        .await;
    assert_eq!(json!(legacy_events), json!([]));

    let cleanup = fixture
        .rows(&format!(
            "SELECT command_id, status, payload_json
             FROM orchestration_v2_effect_outbox
             WHERE thread_id = '{thread_id}' AND effect_type = 'attachment.cleanup'"
        ))
        .await;
    assert_eq!(cleanup.len(), 1);
    assert_eq!(
        cleanup[0][0],
        json!(format!("{command_id}:delete-thread:{thread_id}"))
    );
    assert_eq!(cleanup[0][1], "pending");
    let request: Value = serde_json::from_str(cleanup[0][2].as_str().unwrap()).unwrap();
    assert_eq!(
        request,
        json!({ "type": "attachment.cleanup", "attachmentIds": ["legacy_screenshot"] })
    );
}

#[tokio::test]
async fn rejects_a_child_deletion_command_id_already_accepted_for_an_unrelated_thread() {
    let fixture = fixture();
    let project_id = "project:receipt-collision";
    let other_project_id = "project:unrelated-receipt";
    let thread_id = "thread:receipt-collision";
    let other_thread_id = "thread:unrelated-receipt";
    let command_id = "command:collision-project-delete";
    seed_project(&fixture, project_id).await;
    seed_project(&fixture, other_project_id).await;
    let service = fixture.service();
    write_threads(&fixture, project_id, &[thread_id]).await;
    let accepted = fixture.sink.commit_command(CommitCommandInput {
        command_id: format!("{command_id}:delete-thread:{thread_id}"),
        command_type: "thread.create".to_owned(),
        thread_id: other_thread_id.to_owned(),
        accepted_at: "2026-01-01T00:00:00.000Z".to_owned(),
        events: vec![native_thread_created(other_project_id, other_thread_id)],
        effects: Vec::new(),
        cancel_unsettled_effects: None,
        update_delegated_completion_only_run_id: None,
    });
    let accepted = accepted.await.unwrap().receipt;
    assert_eq!(accepted.status, CommandReceiptV2Status::Accepted);

    let failure = service.delete(delete(command_id, project_id, Some(true)));
    let failure = failure.await.unwrap_err();
    assert!(is_child_failure(&failure), "{failure:?}");
    let project = service.get_by_id(project_id, false).await.unwrap();
    assert!(project.is_some());
    assert!(!is_deleted(&fixture, thread_id).await);
    assert!(!is_deleted(&fixture, other_thread_id).await);
    let deletions = fixture
        .rows(
            "SELECT sequence FROM orchestration_events
             WHERE event_type IN ('thread.deleted', 'project.deleted')",
        )
        .await;
    assert_eq!(json!(deletions), json!([]));
    let cleanup = fixture
        .rows("SELECT effect_id FROM orchestration_v2_effect_outbox")
        .await;
    assert_eq!(json!(cleanup), json!([]));
}

#[tokio::test]
async fn deletes_a_project_without_force_once_its_imported_threads_were_deleted_in_v2() {
    let fixture = fixture();
    let project_id = "project:imported-emptied";
    let thread_id = "thread:imported-emptied";
    seed_project(&fixture, project_id).await;
    seed_legacy_thread(&fixture, project_id, thread_id, "Imported thread").await;
    fixture.set_time("2026-09-04T12:00:00.000Z");
    let importer = &fixture.deps.legacy_importer;
    let service = fixture.service();
    importer.reconcile_shells().await.unwrap();
    let early = service.delete(delete("command:emptied:early", project_id, None));
    let early = early.await.unwrap_err();
    assert_eq!(early.tag(), "ProjectNotEmptyError");
    assert_eq!(
        early.message(),
        "Project project:imported-emptied is not empty."
    );

    importer.ensure_transcript(thread_id).await.unwrap();
    let command_id = "command:emptied:thread-delete";
    let records = fixture
        .deps
        .sql
        .run(|connection| get_deletion_records(connection, thread_id))
        .await
        .unwrap();
    let now = "2026-09-04T12:00:00.000Z";
    let plan = plan_thread_deletion(
        &json!({ "type": "thread.delete", "commandId": command_id, "threadId": thread_id }),
        &records,
        &[],
        now,
        |thread_id, command_id| {
            Ok(allocate::event(allocate::EventInput {
                thread_id: Some(thread_id),
                command_id: Some(command_id),
                provider_session_id: None,
            }))
        },
    )
    .unwrap();
    let committed = fixture.sink.commit_command(CommitCommandInput {
        command_id: command_id.to_owned(),
        command_type: "thread.delete".to_owned(),
        thread_id: thread_id.to_owned(),
        accepted_at: now.to_owned(),
        events: plan.events,
        effects: (plan.effects.into_iter())
            .map(|effect| serde_json::from_value(effect).unwrap())
            .collect(),
        cancel_unsettled_effects: None,
        update_delegated_completion_only_run_id: None,
    });
    committed.await.unwrap();
    let legacy = fixture
        .rows("SELECT deleted_at FROM projection_threads")
        .await;
    assert_eq!(json!(legacy), json!([[null]]));

    let deleted = service.delete(delete("command:emptied:project-delete", project_id, None));
    assert!(deleted.await.unwrap().deleted_at.is_some());
    assert_eq!(service.get_by_id(project_id, false).await.unwrap(), None);
}

/// The TypeScript case goes on to run `ProjectSettingsOverrideSweep.sweep`, which has no Rust
/// version yet.
async fn clears_a_deleted_projects_settings_overrides(worktree_cleanup: Option<Value>) {
    let fixture = fixture();
    let project_id = "project:overrides-cleanup";
    seed_project(&fixture, project_id).await;
    let service = fixture.service();
    let mut entry = json!({
        "providerInstances": { "codex_work": { "enabled": true } },
        "defaultAutoPull": true,
    });
    if let Some(policy) = &worktree_cleanup {
        entry["worktreeCleanup"] = policy.clone();
    }
    let patch = json!({ "projectSettingsOverrides": { project_id: entry } });
    fixture.settings.update(patch);
    assert!(fixture.settings.overrides(project_id).is_some());

    let deleted = service.delete(delete(
        "command:overrides-cleanup:project-delete",
        project_id,
        None,
    ));
    deleted.await.unwrap();
    assert_eq!(
        fixture.settings.overrides(project_id),
        worktree_cleanup
            .map(|policy| json!({ "worktreeCleanup": policy, "providerInstances": {} }))
    );
}

#[tokio::test]
async fn clears_a_deleted_projects_settings_overrides_keeping_no_worktree_cleanup_policy() {
    clears_a_deleted_projects_settings_overrides(None).await;
}

#[tokio::test]
async fn clears_a_deleted_projects_settings_overrides_keeping_its_off_worktree_cleanup_policy() {
    clears_a_deleted_projects_settings_overrides(Some(json!({ "mode": "off" }))).await;
}

#[tokio::test]
async fn clears_a_deleted_projects_settings_overrides_keeping_its_legacy_worktree_cleanup_policy() {
    clears_a_deleted_projects_settings_overrides(Some(Value::Null)).await;
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:862
#[tokio::test]
async fn waits_for_an_in_flight_thread_update_before_planning_deletion() {
    let fixture = fixture();
    let (project_id, thread_id) = ("project:concurrent", "thread:concurrent");
    seed_project(&fixture, project_id).await;
    write_threads(&fixture, project_id, &[thread_id]).await;
    let service = fixture.service();
    let deletion = service.delete(delete("command:delete", project_id, Some(true)));

    // The update holds the thread first, and commits only after the deletion had its chance.
    let update = async {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        assert!(!is_deleted(&fixture, thread_id).await);
        let mut thread = projection(&fixture, thread_id).await["thread"].clone();
        thread["title"] = json!("Updated before deletion");
        let event = json!({
            "id": "updated",
            "type": "thread.metadata-updated",
            "threadId": thread_id,
            "occurredAt": "2026-01-02T00:00:00.000Z",
            "payload": thread,
        });
        let update = WriteWithEffectsInput {
            events: vec![event],
            ..Default::default()
        };
        fixture.sink.write(update).await.unwrap();
    };
    let commands = &fixture.deps.thread_commands;
    let update = commands.with_lock(thread_id.to_owned(), update);
    let ((), deleted) = futures::join!(update, deletion);

    assert!(deleted.unwrap().deleted_at.is_some());
    let thread = &projection(&fixture, thread_id).await["thread"];
    assert!(!thread["deletedAt"].is_null());
    assert_eq!(thread["title"], "Updated before deletion");
}
