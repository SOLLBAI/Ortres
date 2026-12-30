//! Threads of the first version, whose transcripts are read when something needs them.

use pretty_assertions::assert_eq;

use super::*;
use crate::orchestrator::OrchestratorError;
use crate::thread_management_service::ThreadManagementFailure;

const LEGACY: &str = r#"
INSERT INTO projection_projects (
  project_id, title, workspace_root, scripts_json, created_at, updated_at
) VALUES (
  'legacy', 'Legacy project', '/tmp/runtime-layer-legacy-project', '[]',
  '2026-01-01T00:00:00.000Z', '2026-01-04T00:00:00.000Z'
);
INSERT INTO projection_threads (
  thread_id, project_id, title, model_selection_json, runtime_mode, interaction_mode, branch,
  worktree_path, created_at, updated_at
) VALUES
  ('metadata', 'legacy', 'Legacy metadata title', '{"instanceId":"codex","model":"gpt-5.4"}',
   'full-access', 'default', 'main', '/tmp/runtime-layer-legacy-project',
   '2026-01-01T00:00:00.000Z', '2026-01-04T00:00:00.000Z'),
  ('failure', 'legacy', 'Legacy failure title', '{"instanceId":"codex","model":"gpt-5.4"}',
   'full-access', 'default', 'main', '/tmp/runtime-layer-legacy-project',
   '2026-01-01T00:00:00.000Z', '2026-01-04T00:00:00.000Z');
INSERT INTO projection_thread_messages (
  message_id, thread_id, role, text, attachments_json, is_streaming, created_at, updated_at
) VALUES
  ('legacy:1', 'metadata', 'user', 'First imported question', '[]', 0,
   '2026-01-01T01:00:00.000Z', '2026-01-01T01:00:00.000Z'),
  ('legacy:2', 'metadata', 'assistant', 'First imported answer', '[]', 0,
   '2026-01-02T01:00:00.000Z', '2026-01-02T01:00:00.000Z'),
  ('legacy:3', 'metadata', 'user', 'Latest imported question', '[]', 0,
   '2026-01-03T01:00:00.000Z', '2026-01-03T01:00:00.000Z'),
  ('legacy:failure', 'failure', 'user', 'Imported context must load before archive', '[]', 0,
   '2026-01-03T01:00:00.000Z', '2026-01-03T01:00:00.000Z');
"#;

async fn execute(world: &World, statements: &str) {
    let sql = &world.runtime.stores.sql;
    let done = sql.run(|connection| connection.execute_batch(statements));
    done.await.unwrap();
}

// apps/server/src/orchestration-v2/runtimeLayer.test.ts:3333
#[tokio::test]
async fn hydrates_imported_transcripts_before_commands_and_propagates_hydration_failures() {
    let world = World::new().await;
    execute(&world, LEGACY).await;
    let stores = &world.runtime.stores;
    stores.legacy_importer.reconcile_shells().await.unwrap();
    assert!(projection_replay::verify(&stores.sql, &stores.event_sink).await);

    let title = json!({"title": "Updated after import"});
    let rename = on("metadata", "thread.metadata.update", title);
    world.dispatch(rename).await;
    let updated = world.projection("metadata").await;
    assert_eq!(updated["thread"]["title"], "Updated after import");
    let messages = list(&updated, "messages").iter();
    let texts: Vec<_> = messages.map(|message| &message["text"]).collect();
    assert_eq!(
        texts,
        [
            "First imported question",
            "First imported answer",
            "Latest imported question"
        ]
    );

    let rename = "ALTER TABLE projection_thread_messages RENAME TO messages_unavailable";
    execute(&world, rename).await;
    let threads = &world.runtime.threads;
    let archive = on("failure", "thread.archive", json!({}));
    let unread = threads.get_thread_projection("failure").await.unwrap_err();
    let refused = threads.dispatch(&archive).await.unwrap_err();
    let rename = "ALTER TABLE messages_unavailable RENAME TO projection_thread_messages";
    execute(&world, rename).await;
    assert!(matches!(unread, OrchestratorError::Projection { .. }));
    let ThreadManagementFailure::Orchestrator(refused) = refused else {
        panic!("{refused:?}");
    };
    assert!(matches!(refused, OrchestratorError::Dispatch { .. }));
    for error in [unread, refused] {
        let cause = error.cause().unwrap().to_string();
        assert!(cause.contains("hydrate transcript for"), "{cause}");
    }
    let orchestrator = &world.runtime.orchestrator;
    let after_failure = orchestrator.get_thread_projection("failure").await;
    let after_failure = after_failure.unwrap();
    assert_eq!(after_failure["thread"]["archivedAt"], Value::Null);

    let retry = json!({"commandId": "retried-archive"});
    let retry = on("failure", "thread.archive", retry);
    world.dispatch(retry).await;
    let after_retry = world.projection("failure").await;
    assert!(!after_retry["thread"]["archivedAt"].is_null());
}

/// What a client that opens an imported thread asks for without subscribing to it.
#[tokio::test]
async fn a_client_reads_an_imported_thread_and_its_items_at_once() {
    let world = World::new().await;
    execute(&world, LEGACY).await;
    let stores = &world.runtime.stores;
    stores.legacy_importer.reconcile_shells().await.unwrap();

    let read = world.runtime.thread_projection("metadata").await.unwrap();
    let messages = list(&read, "messages").iter();
    let texts: Vec<_> = messages.map(|message| &message["text"]).collect();
    assert_eq!(texts.last().unwrap(), &"Latest imported question");
    assert_eq!(read["thread"]["title"], "Legacy metadata title");

    // The first read of this one is for an item.
    let missing = world.runtime.turn_item("failure", "none").await;
    assert_eq!(missing, Ok(json!({ "item": null })));
    let imported = world.projection("failure").await;
    assert_eq!(list(&imported, "messages").len(), 1);

    let error = world.runtime.thread_projection("gone").await.unwrap_err();
    assert_eq!(error["_tag"], "OrchestrationV2GetThreadProjectionError");
    let message = "Failed to load orchestration V2 thread gone";
    assert_eq!(error["message"], message);
    assert_eq!(error["cause"]["name"], "OrchestratorProjectionError");
}

#[tokio::test]
async fn a_transcript_that_cannot_be_read_fails_the_read_of_its_thread() {
    let world = World::new().await;
    execute(&world, LEGACY).await;
    let stores = &world.runtime.stores;
    stores.legacy_importer.reconcile_shells().await.unwrap();
    let rename = "ALTER TABLE projection_thread_messages RENAME TO messages_unavailable";
    execute(&world, rename).await;

    let unread = world.runtime.thread_projection("failure").await;
    let error = unread.unwrap_err();
    assert_eq!(error["_tag"], "OrchestrationV2GetThreadProjectionError");
    assert_eq!(error["threadId"], "failure");
    let cause = error["cause"].to_string();
    assert!(cause.contains("hydrate transcript for"), "{cause}");
}
