#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Port of `apps/server/src/orchestration-v2/legacy/LegacyV1ThreadImporter.test.ts`.

use std::future::Future;
use std::pin::Pin;

use futures::future::{BoxFuture, FutureExt as _};
use futures::poll;
use futures::stream::TryStreamExt as _;
use ortres_store::projection_apply::{ProjectionWriter, record_projected_sequence};
use ortres_store::shell_snapshot::{
    ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION, get_shell_snapshot,
};
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::thread_pull_requests::ChangeRequestLink;
use pretty_assertions::assert_eq;
use rusqlite::{Connection, params};
use std::sync::Arc;

use super::chunks::{LegacyV1ThreadImporter, layer};
use super::*;
use crate::event_sink::sql_context::{self, EventSinkOptions, SqlEventSink};
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::sql_client::SqlClient;
use crate::sql_client::tests::DatabaseFolder;

const NOTHING: LegacyV1ImportSummary = imported(0, 0);

const fn imported(threads: usize, messages: usize) -> LegacyV1ImportSummary {
    LegacyV1ImportSummary {
        imported_thread_count: threads,
        imported_message_count: messages,
    }
}

struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

/// The schema and rows Node's migrations leave behind.
fn database() -> Connection {
    database_in(Connection::open_in_memory().unwrap())
}

fn database_in(connection: Connection) -> Connection {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        connection
            .execute_batch(statement.as_str().unwrap())
            .unwrap();
    }
    for (table, rows) in schema["rows"].as_object().unwrap() {
        if table.starts_with("orchestration_v2_message_search") {
            continue;
        }
        for cells in rows.as_object().unwrap().values() {
            let cells: Vec<_> = (cells.as_array().unwrap().iter())
                .map(|cell| cell.as_str().unwrap())
                .collect();
            let insert = format!("INSERT INTO \"{table}\" VALUES ({})", cells.join(", "));
            connection.execute_batch(&insert).unwrap();
        }
    }
    connection
}

/// `layerTest`.
struct Fixture {
    sql: SqlClient,
    sink: Arc<SqlEventSink>,
    importer: LegacyV1ThreadImporter,
}

fn importer_on(sql: &SqlClient, sink: &Arc<SqlEventSink>) -> LegacyV1ThreadImporter {
    layer(
        sql.clone(),
        Arc::clone(sink),
        Arc::new(NoHosts),
        Arc::new(|| 1_791_295_200_000),
    )
}

fn fixture() -> Fixture {
    fixture_on(SqlClient::new(database()))
}

fn fixture_on(sql: SqlClient) -> Fixture {
    let sink = Arc::new(sql_context::layer(
        sql.clone(),
        EventSinkOptions {
            hosts: Arc::new(NoHosts),
            now: Arc::new(|| 1_791_295_200_000),
            batch_provider_commits: true,
            is_viewed: Arc::new(|_| false),
        },
    ));
    let importer = importer_on(&sql, &sink);
    Fixture {
        sql,
        sink,
        importer,
    }
}

impl Fixture {
    async fn execute(&self, statements: &str) {
        self.sql
            .run(|connection| connection.execute_batch(statements))
            .await
            .unwrap();
    }

    /// Every row, each cell as SQLite holds it.
    async fn select(&self, query: &str) -> Vec<Vec<rusqlite::types::Value>> {
        self.sql
            .run(|connection| {
                let mut statement = connection.prepare(query).unwrap();
                let columns = statement.column_count();
                statement
                    .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            })
            .await
    }

    async fn texts(&self, query: &str) -> Vec<String> {
        let rows = self.select(query).await;
        rows.into_iter()
            .map(|row| match row.into_iter().next() {
                Some(rusqlite::types::Value::Text(text)) => text,
                cell => panic!("{cell:?} is not text"),
            })
            .collect()
    }

    /// `projections.getThreadProjection`.
    async fn projection(&self, thread_id: &str) -> Value {
        let read = self
            .sql
            .run(|connection| read_thread_projection(connection, thread_id))
            .await;
        match read.unwrap() {
            ThreadProjectionRead::Projection(projection) => projection,
            other => panic!("no projection of {thread_id}: {other:?}"),
        }
    }

    async fn write(&self, event: Value) {
        let events = vec![event];
        self.sink
            .write(WriteWithEffectsInput {
                events,
                ..Default::default()
            })
            .await
            .unwrap();
    }

    async fn event_ids(&self, thread_id: &str) -> Vec<String> {
        self.texts(&format!(
            "SELECT event_id FROM orchestration_events
             WHERE application_event_version = 2 AND stream_id = '{thread_id}'
             ORDER BY sequence"
        ))
        .await
    }

    /// `maintenance.verify` (`testkit/ProjectionReplay.ts`).
    async fn verify(&self) -> bool {
        let expected = self
            .texts(
                "SELECT DISTINCT stream_id FROM orchestration_events
                 WHERE application_event_version = 2
                   AND aggregate_kind = 'thread'
                   AND event_type = 'thread.created'
                 ORDER BY stream_id ASC",
            )
            .await;
        let actual = self
            .texts("SELECT thread_id FROM orchestration_v2_projection_threads ORDER BY thread_id")
            .await;
        for thread_id in &actual {
            self.projection(thread_id).await;
        }
        let sequence = self
            .sink
            .writes
            .event_store
            .latest_sequence(None)
            .await
            .unwrap();
        let metadata: (i64, i64) = self
            .sql
            .run(|connection| {
                connection.query_row(
                    "SELECT schema_version, last_sequence
                     FROM orchestration_v2_projection_metadata
                     WHERE projection_name = 'thread-projections'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .await
            .unwrap();
        expected == actual
            && metadata.0 == ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION
            && metadata.1 as f64 == sequence
    }

    /// `maintenance.rebuild`: the projections, made again from the whole event log.
    async fn rebuild(&self) -> bool {
        let events: Vec<Value> = self
            .sink
            .writes
            .event_store
            .read(None, None, None, None, None)
            .try_collect()
            .await
            .unwrap();
        self.sql
            .run(|connection| {
                connection.execute_batch("BEGIN").unwrap();
                for table in [
                    "projection_context_transfers",
                    "projection_context_handoffs",
                    "projection_checkpoints",
                    "projection_checkpoint_scopes",
                    "projection_turn_items",
                    "projection_plans",
                    "projection_messages",
                    "projection_runtime_requests",
                    "projection_provider_turns",
                    "projection_provider_threads",
                    "projection_provider_session_bindings",
                    "projection_provider_sessions",
                    "projection_subagents",
                    "projection_nodes",
                    "projection_run_attempts",
                    "projection_runs",
                    "projection_threads",
                    "turn_item_positions",
                ] {
                    connection
                        .execute(&format!("DELETE FROM orchestration_v2_{table}"), [])
                        .unwrap();
                }
                let writer = ProjectionWriter {
                    connection,
                    hosts: &NoHosts,
                };
                for stored in &events {
                    let event = &stored["event"];
                    writer.apply(event, None).unwrap();
                    if event["type"] == "turn-item.updated" {
                        connection
                            .execute(
                                "INSERT INTO orchestration_v2_turn_item_positions
                                   (thread_id, turn_item_id, ordinal)
                                 VALUES (?1, ?2, ?3)
                                 ON CONFLICT(thread_id, turn_item_id)
                                 DO UPDATE SET ordinal = excluded.ordinal",
                                params![
                                    event["threadId"].as_str(),
                                    event["payload"]["id"].as_str(),
                                    event["payload"]["ordinal"].as_i64(),
                                ],
                            )
                            .unwrap();
                    }
                }
                let last = events.last().unwrap()["sequence"].as_f64().unwrap();
                record_projected_sequence(connection, last as i64, "2026-10-06T14:00:00.000Z")
                    .unwrap();
                connection.execute_batch("COMMIT").unwrap();
            })
            .await;
        self.verify().await
    }

    /// A transaction that keeps every other statement waiting until it is dropped.
    fn blocker(&self) -> BoxFuture<'_, Result<(), rusqlite::Error>> {
        Box::pin(self.sql.with_transaction(std::future::pending()))
    }

    /// Runs `work` up to its `statement`th statement (from 1), which waits for the returned
    /// transaction. The connection's lock is fair, so each blocker queued behind a statement
    /// holds the next one back.
    async fn stop_at_statement<T>(
        &self,
        mut work: Pin<&mut impl Future<Output = T>>,
        statement: usize,
    ) -> BoxFuture<'_, Result<(), rusqlite::Error>> {
        let mut held = self.blocker();
        assert!(poll!(held.as_mut()).is_pending());
        assert!(poll!(work.as_mut()).is_pending());
        for _ in 1..statement {
            let mut next = self.blocker();
            assert!(poll!(next.as_mut()).is_pending());
            drop(held);
            assert!(poll!(work.as_mut()).is_pending());
            assert!(poll!(next.as_mut()).is_pending());
            held = next;
        }
        held
    }
}

fn numbers(links: &Value) -> Vec<i64> {
    let links = links.as_array().unwrap();
    links
        .iter()
        .map(|link| link["number"].as_i64().unwrap())
        .collect()
}

fn fields(items: &Value, field: &str) -> Vec<String> {
    let items = items.as_array().unwrap();
    items
        .iter()
        .map(|item| item[field].as_str().unwrap().to_owned())
        .collect()
}

async fn seed_legacy_threads(f: &Fixture) {
    f.execute(
        "INSERT INTO projection_projects (
           project_id, title, workspace_root, scripts_json, created_at, updated_at
         ) VALUES (
           'project:background', 'Legacy project', '/tmp/legacy-background', '[]',
           '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
         )",
    )
    .await;
    for thread_id in ["thread:first", "thread:later"] {
        f.execute(&format!(
            r#"INSERT INTO projection_threads (
                 thread_id, project_id, title, model_selection_json, runtime_mode,
                 interaction_mode, created_at, updated_at
               ) VALUES (
                 '{thread_id}', 'project:background', 'Legacy thread',
                 '{{"instanceId":"codex","model":"gpt-5.4"}}', 'full-access', 'default',
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
               );
               INSERT INTO projection_thread_messages (
                 message_id, thread_id, role, text, is_streaming, created_at, updated_at
               ) VALUES
                 ('{thread_id}:old', '{thread_id}', 'user', 'Old question', 0,
                   '2026-01-01T01:00:00.000Z', '2026-01-01T01:00:00.000Z'),
                 ('{thread_id}:latest', '{thread_id}', 'user', 'Latest question', 0,
                   '2026-01-02T01:00:00.000Z', '2026-01-02T01:00:00.000Z')"#
        ))
        .await;
    }
}

async fn seed_pending_transcripts(f: &Fixture) {
    seed_legacy_threads(f).await;
    f.importer.reconcile_shells().await.unwrap();
}

/// Makes `thread:first`'s transcript unreadable. Its shell is imported already.
async fn break_first_transcript(f: &Fixture) {
    f.execute(
        "UPDATE projection_thread_messages SET text = X'FF' WHERE message_id = 'thread:first:old'",
    )
    .await;
}

// LegacyV1ThreadImporter.test.ts:84. On the writer the V1 tables look empty at first, so what is
// imported then was read by the reader.
#[tokio::test]
async fn routes_shell_selectors_to_readers_while_imports_stay_writable() {
    let folder = DatabaseFolder::new();
    let writer = folder.writer();
    writer.pragma_update(None, "journal_mode", "wal").unwrap();
    let f = fixture_on(SqlClient::new(database_in(writer)).with_reader(folder.reader()));
    seed_legacy_threads(&f).await;
    f.execute(
        "CREATE TEMP VIEW projection_threads AS
           SELECT * FROM main.projection_threads WHERE 0;
         CREATE TEMP VIEW projection_thread_messages AS
           SELECT * FROM main.projection_thread_messages WHERE 0",
    )
    .await;
    assert_eq!(f.importer.pending_thread_count().await.unwrap(), 2);
    assert_eq!(f.importer.reconcile_shells().await.unwrap(), imported(2, 2));
    f.execute(
        "UPDATE orchestration_v2_projection_threads
         SET payload_json = json_remove(payload_json, '$.pinnedAt')
         WHERE thread_id = 'thread:later'",
    )
    .await;
    assert_eq!(f.importer.reconcile_shells().await.unwrap(), imported(1, 0));
    assert_eq!(
        f.importer.import_pending_transcripts().await,
        imported(2, 2)
    );
    f.execute("DROP VIEW temp.projection_threads; DROP VIEW temp.projection_thread_messages")
        .await;
    assert_eq!(f.importer.reconcile_shells().await.unwrap(), NOTHING);
    f.sql
        .with_transaction(async {
            f.execute(
                r#"INSERT INTO projection_threads (
                     thread_id, project_id, title, model_selection_json, runtime_mode,
                     interaction_mode, created_at, updated_at
                   ) VALUES (
                     'thread:uncommitted', 'project:background', 'Uncommitted legacy title',
                     '{"instanceId":"codex","model":"gpt-5.4"}', 'full-access', 'default',
                     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
                   );
                   INSERT INTO projection_thread_messages (
                     message_id, thread_id, role, text, is_streaming, created_at, updated_at
                   ) VALUES (
                     'message:uncommitted', 'thread:uncommitted', 'user', 'Uncommitted preview', 0,
                     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
                   );
                   UPDATE orchestration_v2_projection_threads
                   SET payload_json = json_remove(payload_json, '$.pinnedAt')
                   WHERE thread_id = 'thread:first';
                   UPDATE projection_threads SET pinned_at = '2026-01-01T00:00:00.000Z'
                   WHERE thread_id = 'thread:first'"#,
            )
            .await;
            let result = f.importer.reconcile_shells().await.unwrap();
            assert_eq!(result, imported(2, 1));
            let repaired = f.projection("thread:first").await;
            assert_eq!(repaired["thread"]["pinnedAt"], "2026-01-01T00:00:00.000Z");
            let imported = f.projection("thread:uncommitted").await;
            assert_eq!(imported["messages"][0]["text"], "Uncommitted preview");
            assert_eq!(imported["thread"]["title"], "Uncommitted legacy title");
            Ok::<_, rusqlite::Error>(())
        })
        .await
        .unwrap();
}

// LegacyV1ThreadImporter.test.ts:150. The read fails on a stored row instead of an injected
// defect.
#[tokio::test]
async fn keeps_hydrating_later_transcripts_and_leaves_the_failed_thread_pending() {
    let f = fixture();
    seed_pending_transcripts(&f).await;
    break_first_transcript(&f).await;
    let failed = f.importer.ensure_transcript("thread:first").await;
    assert_eq!(
        failed.unwrap_err().message(),
        "Failed to hydrate transcript for legacy v1 thread thread:first."
    );

    assert_eq!(
        f.importer.import_pending_transcripts().await,
        imported(1, 1)
    );

    let later = f.projection("thread:later").await;
    assert_eq!(
        fields(&later["messages"], "text"),
        ["Old question", "Latest question"]
    );
    use rusqlite::types::Value::{Null, Text};
    assert_eq!(
        f.select(
            "SELECT thread_id, transcript_imported_at, last_error
             FROM orchestration_v2_legacy_imports
             WHERE transcript_imported_at IS NULL OR last_error IS NOT NULL"
        )
        .await,
        [vec![
            Text("thread:first".to_owned()),
            Null,
            Text("Transcript hydration failed; retry on next open.".to_owned()),
        ]]
    );
}

// LegacyV1ThreadImporter.test.ts:191. Interrupting a future is dropping it.
#[tokio::test]
async fn an_interrupted_import_marks_nothing() {
    let f = fixture();
    seed_pending_transcripts(&f).await;
    let marked = "SELECT thread_id FROM orchestration_v2_legacy_imports
                  WHERE transcript_imported_at IS NOT NULL OR last_error IS NOT NULL";
    // The pending threads, the import row, then the transcript.
    {
        let mut import = Box::pin(f.importer.import_pending_transcripts());
        let held = f.stop_at_statement(import.as_mut(), 3).await;
        drop(import);
        drop(held);
    }
    assert_eq!(f.texts(marked).await, Vec::<String>::new());

    break_first_transcript(&f).await;
    // The transcript read fails, so the fourth statement writes the retry marker.
    {
        let mut import = Box::pin(f.importer.import_pending_transcripts());
        let held = f.stop_at_statement(import.as_mut(), 4).await;
        drop(import);
        drop(held);
    }
    assert_eq!(f.texts(marked).await, Vec::<String>::new());

    // One statement further the marker is there, so the import did stop right before it.
    {
        let mut import = Box::pin(f.importer.import_pending_transcripts());
        let held = f.stop_at_statement(import.as_mut(), 4).await;
        drop(held);
        assert!(poll!(import.as_mut()).is_pending());
        drop(import);
    }
    assert_eq!(f.texts(marked).await, ["thread:first"]);
}

// LegacyV1ThreadImporter.test.ts:227
#[tokio::test]
async fn imports_legacy_rows_with_malformed_timestamps_and_keeps_the_archive_marker() {
    let f = fixture();
    let malformed = "2026-07-13T14:13:00.3NZ";
    f.execute(&format!(
        r#"INSERT INTO projection_projects (
             project_id, title, workspace_root, scripts_json, created_at, updated_at
           ) VALUES (
             'project:malformed', 'Legacy project', '/tmp/legacy-malformed', '[]',
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
           );
           INSERT INTO projection_threads (
             thread_id, project_id, title, model_selection_json, runtime_mode,
             interaction_mode, created_at, updated_at, archived_at
           ) VALUES (
             'thread:malformed', 'project:malformed', 'Legacy thread',
             '{{"instanceId":"codex","model":"gpt-5.4"}}', 'full-access', 'default',
             '2026-07-13T14:00:00.000Z', '{malformed}', '{malformed}'
           );
           INSERT INTO projection_thread_messages (
             message_id, thread_id, role, text, is_streaming, created_at, updated_at
           ) VALUES (
             'message:malformed', 'thread:malformed', 'user', 'Question', 0,
             '{malformed}', '2026-07-13T14:13:00.000Z'
           )"#
    ))
    .await;

    assert_eq!(f.importer.reconcile_shells().await.unwrap(), imported(1, 1));
    let projection = f.projection("thread:malformed").await;
    assert!(!projection["thread"]["archivedAt"].is_null());
    assert_eq!(fields(&projection["messages"], "text"), ["Question"]);
}

// LegacyV1ThreadImporter.test.ts:273
#[tokio::test]
async fn caches_the_absent_legacy_transcript_for_a_native_v2_thread() {
    let f = fixture();
    let thread_id = "thread:v2-born";
    let now = "2026-01-01T00:00:00.000Z";
    f.write(json!({
        "id": "event:v2-born",
        "type": "thread.created",
        "threadId": thread_id,
        "occurredAt": now,
        "payload": {
            "id": thread_id,
            "projectId": "project:v2-born",
            "title": "Native V2 thread",
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-6" },
            "createdBy": "user",
            "creationSource": "web",
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": {
                "parentThreadId": null, "relationshipToParent": null, "rootThreadId": thread_id,
            },
            "forkedFrom": null,
            "createdAt": now,
            "updatedAt": now,
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        },
    }))
    .await;
    let before = f.projection(thread_id).await;

    // The first read makes one lookup: it waits for the connection once and then answers.
    {
        let mut first = Box::pin(f.importer.ensure_transcript(thread_id));
        let held = f.stop_at_statement(first.as_mut(), 1).await;
        drop(held);
        assert_eq!(first.now_or_never().unwrap().unwrap(), NOTHING);
    }
    // The others answer while nothing can read the database.
    let mut held = f.blocker();
    assert!(poll!(held.as_mut()).is_pending());
    for _ in 1..3 {
        let read = f.importer.ensure_transcript(thread_id).now_or_never();
        assert_eq!(read.unwrap().unwrap(), NOTHING);
    }
    drop(held);
    assert_eq!(f.projection(thread_id).await, before);
}

const LEGACY_IMPORT: &str = r##"
INSERT INTO projection_projects (
  project_id, title, workspace_root, default_model_selection_json, scripts_json,
  created_at, updated_at, deleted_at
) VALUES (
  'project:legacy-import', 'Legacy project', '/tmp/legacy-project',
  '{"instanceId":"codex","model":"gpt-5.4"}', '[]',
  '2026-01-01T00:00:00.000Z', '2026-01-04T00:00:00.000Z', NULL
);
INSERT INTO projection_threads (
  thread_id, project_id, title, model_selection_json, runtime_mode, interaction_mode, branch,
  worktree_path, latest_turn_id, created_at, updated_at, archived_at, settled_override,
  settled_at, unsettled_at, snoozed_until, snoozed_at, pinned_at, pin_order_key,
  linked_pull_request_json, deleted_at
) VALUES (
  'thread:legacy-import', 'project:legacy-import', 'Migrated conversation',
  '{"instanceId":"codex","model":"gpt-5.4"}', 'full-access', 'default', ' main ',
  ' /tmp/legacy-project ', NULL, '2026-01-01T00:00:00.000Z', '2026-01-04T00:00:00.000Z',
  NULL, NULL, NULL, '2026-01-03T12:00:00.000Z', '2026-02-01T00:00:00.000Z',
  '2026-01-04T00:00:00.000Z', '2026-01-02T00:00:00.000Z', 'm',
  '{"projectId":"project:legacy-import","repository":"pingdotgg/t3code","number":9000,"url":"https://github.com/pingdotgg/t3code/pull/9000"}',
  NULL
);
INSERT INTO projection_thread_messages (
  message_id, thread_id, turn_id, role, text, attachments_json, is_streaming, created_at,
  updated_at
) VALUES
  ('message:legacy:1', 'thread:legacy-import', NULL, 'user', 'First question', '[]', 0,
    '2026-01-01T01:00:00.000Z', '2026-01-01T01:00:00.000Z'),
  ('message:legacy:2', 'thread:legacy-import', NULL, 'assistant', 'First answer', '[]', 0,
    '2026-01-02T01:00:00.000Z', '2026-01-02T01:00:00.000Z'),
  ('message:legacy:3', 'thread:legacy-import', NULL, 'user', 'Follow-up question', '[]', 0,
    '2026-01-03T01:00:00.000Z', '2026-01-03T01:00:00.000Z'),
  ('message:legacy:4', 'thread:legacy-import', NULL, 'assistant', 'Partial answer', '[]', 1,
    '2026-01-04T01:00:00.000Z', '2026-01-04T01:00:00.000Z');
UPDATE projection_thread_messages
SET context_json = CASE message_id
  WHEN 'message:legacy:2' THEN '{broken-json'
  WHEN 'message:legacy:3' THEN '{"version":2,"records":[]}'
  ELSE '{"version":1,"records":[{"version":1,"contextId":"ctx_1","kind":"skill","label":"$test","name":"test"}]}'
END
WHERE thread_id = 'thread:legacy-import';
INSERT INTO projection_thread_pull_requests (
  thread_id, host, repository, number, url, source, linked_at, snapshot_json
) VALUES
  ('thread:legacy-import', 'github.com', 'pingdotgg/t3code', 9002,
    'https://github.com/pingdotgg/t3code/pull/9002', 'created', '2026-01-03T00:00:00.000Z',
    '{"state":"open","title":"Second PR","headBranch":"feature-two","baseBranch":"main","isDraft":false,"updatedAt":"2026-01-03T00:00:00.000Z","syncedAt":"2026-01-03T00:00:00.000Z"}'),
  ('thread:legacy-import', 'github.com', 'pingdotgg/t3code', 9003,
    'https://github.com/pingdotgg/t3code/pull/9003', 'manual', '2026-01-04T00:00:00.000Z', NULL);
"##;

fn texts_and_contexts(projection: &Value) -> Vec<(&str, Option<&Value>)> {
    let messages = projection["messages"].as_array().unwrap();
    messages
        .iter()
        .map(|message| (message["text"].as_str().unwrap(), message.get("context")))
        .collect()
}

// LegacyV1ThreadImporter.test.ts:337. `listLinkedPullRequestThreads` belongs to ortresd, so the
// links it reads are read here from the stored thread.
#[tokio::test]
async fn imports_lightweight_shells_hydrates_transcripts_and_remains_idempotent() {
    let f = fixture();
    let thread_id = "thread:legacy-import";
    f.execute(LEGACY_IMPORT).await;
    let valid_context = json!({
        "version": 1,
        "records": [{
            "version": 1, "contextId": "ctx_1", "kind": "skill", "label": "$test", "name": "test",
        }],
    });
    let source = "SELECT * FROM projection_thread_messages
                  WHERE thread_id = 'thread:legacy-import' ORDER BY message_id";
    let source_messages = f.select(source).await;

    assert_eq!(f.importer.pending_thread_count().await.unwrap(), 1);
    let shell_import = f.importer.reconcile_shells().await.unwrap();
    assert_eq!(f.importer.pending_thread_count().await.unwrap(), 1);
    assert_eq!(shell_import, imported(1, 2));
    assert_eq!(f.event_ids(thread_id).await.len(), 6);

    assert!(f.verify().await);
    let shell = f.projection(thread_id).await;
    let thread = &shell["thread"];
    assert_eq!(thread["historyOrigin"], "v1_import");
    assert_eq!(thread["branch"], "main");
    assert_eq!(thread["worktreePath"], "/tmp/legacy-project");
    assert_eq!(thread["pinnedAt"], "2026-01-02T00:00:00.000Z");
    assert_eq!(thread["pinOrderKey"], "m");
    assert_eq!(thread["snoozedUntil"], "2026-02-01T00:00:00.000Z");
    assert_eq!(thread["unsettledAt"], "2026-01-03T12:00:00.000Z");
    assert_eq!(thread["linkedPullRequest"]["number"], 9000);
    assert_eq!(numbers(&thread["pullRequests"]), [9002, 9003, 9000]);
    assert_eq!(thread["pullRequests"][0]["snapshot"]["title"], "Second PR");
    assert_eq!(
        f.texts(
            "SELECT thread.thread_id
             FROM orchestration_v2_projection_threads AS thread
             JOIN json_each(thread.payload_json, '$.pullRequests') AS link
             WHERE json_extract(link.value, '$.host') = 'github.com'
               AND json_extract(link.value, '$.repository') = 'pingdotgg/t3code'
               AND json_extract(link.value, '$.number') = 9002"
        )
        .await,
        [thread_id]
    );
    let snapshot = f
        .sql
        .run(|connection| get_shell_snapshot(connection, &ShellRowOptions::default()))
        .await
        .unwrap();
    let shells = snapshot["threads"].as_array().unwrap();
    let listed = shells.iter().find(|thread| thread["id"] == thread_id);
    assert_eq!(listed.unwrap()["historyOrigin"], "v1_import");
    assert_eq!(
        fields(&shell["messages"], "id"),
        ["message:legacy:3", "message:legacy:4"]
    );
    assert_eq!(
        texts_and_contexts(&shell),
        [
            ("Follow-up question", None),
            ("Partial answer", Some(&valid_context)),
        ]
    );

    let renamed_at = "2026-01-05T00:00:00.000Z";
    let mut renamed = thread.clone();
    renamed["title"] = json!("Renamed after shell import");
    renamed["runtimeMode"] = json!("approval-required");
    renamed["interactionMode"] = json!("plan");
    renamed["archivedAt"] = json!(renamed_at);
    renamed["settledOverride"] = json!("settled");
    renamed["settledAt"] = json!(renamed_at);
    renamed["updatedAt"] = json!(renamed_at);
    f.write(json!({
        "id": "event:legacy-import:metadata-after-shell",
        "type": "thread.metadata-updated",
        "threadId": thread_id,
        "providerInstanceId": thread["providerInstanceId"],
        "occurredAt": renamed_at,
        "payload": renamed,
    }))
    .await;

    let transcript_import = f.importer.import_pending_transcripts().await;
    assert_eq!(f.importer.pending_thread_count().await.unwrap(), 0);
    assert_eq!(transcript_import, imported(1, 2));
    let projection = f.projection(thread_id).await;
    let thread = &projection["thread"];
    assert_eq!(thread["title"], "Renamed after shell import");
    assert_eq!(thread["lastVisitedAt"], Value::Null);
    assert_eq!(thread["runtimeMode"], "approval-required");
    assert_eq!(thread["interactionMode"], "plan");
    assert_eq!(thread["archivedAt"], renamed_at);
    assert_eq!(thread["settledOverride"], "settled");
    assert_eq!(thread["settledAt"], renamed_at);
    assert_eq!(
        fields(&projection["messages"], "id"),
        [
            "message:legacy:1",
            "message:legacy:2",
            "message:legacy:3",
            "message:legacy:4"
        ]
    );
    assert_eq!(
        texts_and_contexts(&projection),
        [
            ("First question", Some(&valid_context)),
            ("First answer", None),
            ("Follow-up question", None),
            ("Partial answer", Some(&valid_context)),
        ]
    );
    assert_eq!(f.select(source).await, source_messages);
    let items: Vec<_> = projection["turnItems"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "user_message" || item["type"] == "assistant_message")
        .map(|item| {
            (
                item["messageId"].as_str().unwrap(),
                item["ordinal"].as_i64().unwrap(),
                item["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        items,
        [
            ("message:legacy:1", 1, "completed"),
            ("message:legacy:2", 2, "completed"),
            ("message:legacy:3", 3, "completed"),
            ("message:legacy:4", 4, "interrupted"),
        ]
    );

    let mut unpinned = thread.clone();
    unpinned["pinnedAt"] = Value::Null;
    unpinned["pinOrderKey"] = Value::Null;
    f.write(json!({
        "id": "event:legacy-import:explicit-unpin",
        "type": "thread.unpinned",
        "threadId": thread_id,
        "providerInstanceId": thread["providerInstanceId"],
        "occurredAt": renamed_at,
        "payload": unpinned,
    }))
    .await;
    f.execute(
        "UPDATE orchestration_v2_projection_threads
         SET payload_json = json_remove(
           payload_json,
           '$.snoozedUntil',
           '$.snoozedAt',
           '$.unsettledAt',
           '$.linkedPullRequest',
           '$.pullRequests'
         )
         WHERE thread_id = 'thread:legacy-import'",
    )
    .await;
    assert_eq!(f.importer.reconcile_shells().await.unwrap(), imported(1, 0));
    let repaired = f.projection(thread_id).await;
    let thread = &repaired["thread"];
    assert_eq!(thread["pinnedAt"], Value::Null);
    assert_eq!(thread["pinOrderKey"], Value::Null);
    assert_eq!(thread["snoozedUntil"], "2026-02-01T00:00:00.000Z");
    assert_eq!(thread["unsettledAt"], "2026-01-03T12:00:00.000Z");
    assert_eq!(thread["linkedPullRequest"]["number"], 9000);
    assert_eq!(numbers(&thread["pullRequests"]), [9002, 9003, 9000]);
    assert_eq!(thread["pullRequests"][0]["snapshot"]["title"], "Second PR");
    let before_retry = f.event_ids(thread_id).await;
    assert_eq!(f.importer.reconcile_shells().await.unwrap(), NOTHING);
    let again = f.importer.ensure_transcript(thread_id).await;
    assert_eq!(again.unwrap(), NOTHING);
    assert_eq!(f.event_ids(thread_id).await, before_retry);
}

// LegacyV1ThreadImporter.test.ts:722
#[tokio::test]
async fn repairs_newly_added_metadata_after_an_earlier_metadata_repair() {
    let f = fixture();
    let thread_id = "thread:legacy-metadata-upgrade";
    let previous_repair_id = format!("migration:v1:thread:{thread_id}:metadata-repair");
    f.execute(
        r#"INSERT INTO projection_projects (
             project_id, title, workspace_root, scripts_json, created_at, updated_at
           ) VALUES (
             'project:legacy-metadata-upgrade', 'Legacy project', '/tmp/legacy-metadata-upgrade',
             '[]', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
           );
           INSERT INTO projection_threads (
             thread_id, project_id, title, model_selection_json, runtime_mode,
             interaction_mode, created_at, updated_at, pinned_at, pin_order_key,
             linked_pull_request_json, branch_pull_request_json, active_order_key
           ) VALUES (
             'thread:legacy-metadata-upgrade', 'project:legacy-metadata-upgrade',
             'Original v1 title', '{"instanceId":"codex","model":"gpt-5.4"}',
             'full-access', 'default', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z',
             '2026-01-02T00:00:00.000Z', 'm',
             '{"projectId":"project:legacy-metadata-upgrade","repository":"pingdotgg/t3code","number":9000,"url":"https://github.com/pingdotgg/t3code/pull/9000"}',
             '{"projectId":"project:legacy-metadata-upgrade","repository":"pingdotgg/t3code","number":9001,"url":"https://github.com/pingdotgg/t3code/pull/9001"}',
             'az'
           )"#,
    )
    .await;
    f.importer.reconcile_shells().await.unwrap();
    f.rebuild().await;
    let shell = f.projection(thread_id).await;
    assert_eq!(numbers(&shell["thread"]["pullRequests"]), [9000]);
    let mut previous = shell["thread"].clone();
    previous["title"] = json!("Renamed in v2");
    previous["pinnedAt"] = Value::Null;
    previous["pinOrderKey"] = Value::Null;
    previous["linkedPullRequest"] = Value::Null;
    previous["pullRequests"] = json!([]);
    let fields = previous.as_object_mut().unwrap();
    fields.remove("branchPullRequest");
    fields.remove("activeOrderKey");
    f.write(json!({
        "id": previous_repair_id,
        "type": "thread.metadata-updated",
        "threadId": thread_id,
        "providerInstanceId": previous["providerInstanceId"],
        "occurredAt": "2026-01-03T00:00:00.000Z",
        "payload": previous,
    }))
    .await;

    assert_eq!(f.importer.reconcile_shells().await.unwrap(), imported(1, 0));
    let repaired = f.projection(thread_id).await;
    let thread = &repaired["thread"];
    assert_eq!(thread["title"], "Renamed in v2");
    assert_eq!(thread["pinnedAt"], Value::Null);
    assert_eq!(thread["pinOrderKey"], Value::Null);
    assert_eq!(thread["linkedPullRequest"], Value::Null);
    assert_eq!(thread["pullRequests"], json!([]));
    assert_eq!(thread["branchPullRequest"]["number"], 9001);
    assert_eq!(thread["activeOrderKey"], "az");

    let before_retry = f.event_ids(thread_id).await;
    assert_eq!(before_retry.len(), 4);
    assert!(before_retry.contains(&previous_repair_id));
    assert_eq!(f.importer.reconcile_shells().await.unwrap(), NOTHING);

    assert!(f.rebuild().await);
    assert_eq!(f.projection(thread_id).await["thread"], *thread);
    let restarted = importer_on(&f.sql, &f.sink);
    assert_eq!(restarted.reconcile_shells().await.unwrap(), NOTHING);
    assert_eq!(f.event_ids(thread_id).await, before_retry);
}

// No TypeScript case covers a transcript longer than one batch.
#[tokio::test]
async fn a_long_transcript_goes_on_after_the_batch_that_was_written() {
    let f = fixture();
    seed_legacy_threads(&f).await;
    let insert: String = (0..120)
        .map(|index| {
            format!(
                "INSERT INTO projection_thread_messages (
                   message_id, thread_id, role, text, is_streaming, created_at, updated_at
                 ) VALUES (
                   'long:{index:03}', 'thread:first', 'assistant', 'Part {index}', 0,
                   '2026-01-01T02:00:00.{index:03}Z', '2026-01-01T02:00:00.{index:03}Z'
                 );"
            )
        })
        .collect();
    f.execute(&insert).await;
    // Positions are unique in a thread, and the shell import gives the latest message its own.
    f.importer.reconcile_shells().await.unwrap();
    let shell = f.event_ids("thread:first").await.len();
    // The old message, 120 parts, then the latest one, which the shell import wrote already.
    {
        let mut import = std::pin::pin!(f.importer.ensure_transcript("thread:first"));
        // It waits for the first time once its first batch is committed.
        assert!(poll!(import.as_mut()).is_pending());
    }
    let first_batch = f.event_ids("thread:first").await.len();
    assert_eq!(first_batch, shell + 100);
    let imports = f.importer.ensure_transcript("thread:first").await.unwrap();
    assert_eq!(imports, imported(1, 121 - 50));
    assert_eq!(f.event_ids("thread:first").await.len(), shell + 2 * 121);
    let projection = f.projection("thread:first").await;
    let ids = fields(&projection["messages"], "id");
    assert_eq!(ids.len(), 122);
    assert_eq!(ids[0], "thread:first:old");
    assert_eq!(ids[1], "long:000");
    assert_eq!(ids[121], "thread:first:latest");
}

#[test]
fn text_that_is_no_time_takes_the_fallback() {
    assert_eq!(
        date_time_or(Some("2026-01-01 00:00:00"), 7),
        1_767_225_600_000
    );
    assert_eq!(date_time_or(Some("ngày 1 tháng 1"), 7), 7);
    assert_eq!(date_time_or(None, 7), 7);
    assert_eq!(nullable_date_time(None, 7), None);
    assert_eq!(
        nullable_date_time(Some("x"), 7).as_deref(),
        Some("1970-01-01T00:00:00.007Z")
    );
}
