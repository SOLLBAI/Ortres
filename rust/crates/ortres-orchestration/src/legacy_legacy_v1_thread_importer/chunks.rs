#![allow(dead_code)]

//! `make` of `LegacyV1ThreadImporter.ts`: the importer over one database.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_store::errors::sqlite_error_cause;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_payload::decode_thread_payload;
use ortres_store::thread_pull_requests::{ChangeRequestHosts, thread_pull_requests_of};
use rusqlite::{Connection, Params, Row, params};
use serde_json::{Value, json};

use super::{
    IMPORT_EVENT_PREFIX, LegacyImportRow, LegacyMessageRow, LegacyRepairRow, LegacyThreadRow,
    LegacyV1ImportSummary, LegacyV1ThreadImportError, TRANSCRIPT_EVENT_BATCH_SIZE, imported_thread,
    message_event_id, message_events, turn_item_id,
};
use crate::event_sink::EventSinkWriteError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::sql_client::{Clock, SqlClient};

macro_rules! thread_columns {
    () => {
        "thread.thread_id,
        thread.project_id,
        thread.title,
        thread.model_selection_json,
        thread.runtime_mode,
        thread.interaction_mode,
        thread.branch,
        thread.worktree_path,
        thread.created_at,
        thread.updated_at,
        thread.archived_at,
        thread.settled_override,
        thread.settled_at,
        thread.unsettled_at,
        thread.snoozed_until,
        thread.snoozed_at,
        thread.pinned_at,
        thread.auto_settle_disabled_at,
        thread.pin_order_key,
        (SELECT json_group_array(json_object('host', pr.host, 'repository', pr.repository, 'number', pr.number, 'url', pr.url, 'source', pr.source, 'linkedAt', pr.linked_at, 'snapshot', json(pr.snapshot_json), 'stack', json(pr.stack_json))) FROM projection_thread_pull_requests pr WHERE pr.thread_id = thread.thread_id) AS pull_requests_json,
        thread.linked_pull_request_json,
        thread.branch_pull_request_json,
        thread.active_order_key,
        thread.deleted_at"
    };
}

/// V1 threads without a V2 `thread.created` event.
macro_rules! unimported_threads {
    () => {
        "FROM projection_threads AS thread
      WHERE NOT EXISTS (
        SELECT 1
        FROM orchestration_events AS event INDEXED BY orchestration_events_v2_created_threads_idx
        WHERE event.application_event_version = 2
          AND event.aggregate_kind = 'thread'
          AND event.stream_id = thread.thread_id
          AND event.event_type = 'thread.created'
      )"
    };
}

macro_rules! shell_message_columns {
    () => {
        "message.message_id,
          message.thread_id,
          message.role,
          message.text,
          message.attachments_json,
          message.context_json,
          message.is_streaming,
          message.created_at,
          message.updated_at,
          (
            SELECT COUNT(*)
            FROM projection_thread_messages AS earlier
            WHERE earlier.thread_id = message.thread_id
              AND earlier.role IN ('user', 'assistant')
              AND (
                earlier.created_at < message.created_at
                OR (
                  earlier.created_at = message.created_at
                  AND earlier.message_id <= message.message_id
                )
              )
          ) AS ordinal"
    };
}

const REPAIR_ROWS: &str = concat!(
    "SELECT ",
    thread_columns!(),
    ",
        projection.payload_json
      FROM orchestration_v2_legacy_imports AS legacy_import
      INNER JOIN projection_threads AS thread
        ON thread.thread_id = legacy_import.thread_id
      INNER JOIN orchestration_v2_projection_threads AS projection
        ON projection.thread_id = legacy_import.thread_id
      WHERE json_type(projection.payload_json, '$.pinnedAt') IS NULL
         OR json_type(projection.payload_json, '$.pinOrderKey') IS NULL
         OR json_type(projection.payload_json, '$.snoozedUntil') IS NULL
         OR json_type(projection.payload_json, '$.snoozedAt') IS NULL
         OR json_type(projection.payload_json, '$.unsettledAt') IS NULL
         OR json_type(projection.payload_json, '$.linkedPullRequest') IS NULL
         OR json_type(projection.payload_json, '$.pullRequests') IS NULL
         OR json_type(projection.payload_json, '$.branchPullRequest') IS NULL
         OR json_type(projection.payload_json, '$.activeOrderKey') IS NULL
      ORDER BY thread.created_at ASC, thread.thread_id ASC"
);

const THREAD_ROWS: &str = concat!(
    "SELECT ",
    thread_columns!(),
    " ",
    unimported_threads!(),
    " ORDER BY thread.created_at ASC, thread.thread_id ASC"
);

const PENDING_THREAD_COUNT: &str = concat!(
    "SELECT COUNT(*) AS count
    FROM (
      SELECT thread.thread_id ",
    unimported_threads!(),
    " UNION
      SELECT legacy_import.thread_id
      FROM orchestration_v2_legacy_imports AS legacy_import
      WHERE legacy_import.transcript_imported_at IS NULL
    )"
);

const LATEST_MESSAGE: &str = concat!(
    "SELECT ",
    shell_message_columns!(),
    "
        FROM projection_thread_messages AS message
        WHERE message.thread_id = ?1
          AND message.role IN ('user', 'assistant')
        ORDER BY message.created_at DESC, message.message_id DESC
        LIMIT 1"
);

const LATEST_USER_MESSAGE: &str = concat!(
    "SELECT ",
    shell_message_columns!(),
    "
        FROM projection_thread_messages AS message
        WHERE message.thread_id = ?1
          AND message.role = 'user'
        ORDER BY message.created_at DESC, message.message_id DESC
        LIMIT 1"
);

const MESSAGES: &str = "SELECT
        message_id,
        thread_id,
        role,
        text,
        attachments_json,
        context_json,
        is_streaming,
        created_at,
        updated_at,
        ROW_NUMBER() OVER (
          PARTITION BY thread_id
          ORDER BY created_at ASC, message_id ASC
        ) AS ordinal
      FROM projection_thread_messages
      WHERE thread_id = ?1
        AND role IN ('user', 'assistant')
      ORDER BY created_at ASC, message_id ASC";

/// The metadata a thread stored by an older build can lack, besides `pullRequests`.
const REPAIRED_FIELDS: [&str; 9] = [
    "pinnedAt",
    "autoSettleDisabledAt",
    "pinOrderKey",
    "snoozedUntil",
    "snoozedAt",
    "unsettledAt",
    "linkedPullRequest",
    "branchPullRequest",
    "activeOrderKey",
];

/// Why an import stopped, as the `cause` of [`LegacyV1ThreadImportError`].
struct ImportCause(Value);

impl From<rusqlite::Error> for ImportCause {
    fn from(error: rusqlite::Error) -> Self {
        Self(sqlite_error_cause(&error))
    }
}

impl From<EventSinkWriteError> for ImportCause {
    fn from(error: EventSinkWriteError) -> Self {
        let mut cause = json!({
            "_tag": "EventSinkWriteError",
            "eventCount": error.event_count,
            "message": error.message(),
        });
        if let Some(inner) = error.cause {
            cause["cause"] = inner;
        }
        Self(cause)
    }
}

fn rows<T>(
    connection: &Connection,
    query: &str,
    params: impl Params,
    read: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    connection
        .prepare(query)?
        .query_map(params, read)?
        .collect()
}

fn insert_positions(
    connection: &Connection,
    thread_id: &str,
    messages: &[LegacyMessageRow],
) -> rusqlite::Result<()> {
    let mut insert = connection.prepare_cached(
        "INSERT INTO orchestration_v2_turn_item_positions (
           thread_id,
           turn_item_id,
           ordinal
         )
         VALUES (?1, ?2, ?3)
         ON CONFLICT(thread_id, turn_item_id) DO NOTHING",
    )?;
    for message in messages {
        insert.execute(params![
            thread_id,
            turn_item_id(&message.message_id),
            message.ordinal
        ])?;
    }
    Ok(())
}

fn writes(events: Vec<Value>) -> WriteWithEffectsInput {
    WriteWithEffectsInput {
        events,
        ..Default::default()
    }
}

/// `repaired`: `current` with the metadata it lacks taken from the V1 row.
fn repaired_thread(current: &Value, legacy: &Value, hosts: &dyn ChangeRequestHosts) -> Value {
    let mut repaired = current.clone();
    if current.get("pullRequests").is_none() {
        let linked = current.get("linkedPullRequest");
        let legacy_links = legacy["pullRequests"]
            .as_array()
            .filter(|links| !links.is_empty());
        repaired["pullRequests"] = match (linked, legacy_links) {
            (Some(Value::Null), _) => json!([]),
            (_, Some(links)) => json!(links),
            (linked, None) => {
                let linked = linked.unwrap_or(&legacy["linkedPullRequest"]);
                json!(thread_pull_requests_of(
                    hosts,
                    &json!({ "linkedPullRequest": linked })
                ))
            }
        };
    }
    for field in REPAIRED_FIELDS {
        if current.get(field).is_none() {
            repaired[field] = legacy[field].clone();
        }
    }
    repaired
}

pub struct LegacyV1ThreadImporter {
    sql: SqlClient,
    event_sink: Arc<SqlEventSink>,
    hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    now: Clock,
    transcript_imports: KeyedLock<String>,
    /// Both results are final for this process: transcript_imported_at never resets, and only
    /// startup shell reconciliation creates legacy rows.
    confirmed_transcript_thread_ids: Mutex<HashSet<String>>,
}

/// `layer`. `event_sink` must write through `sql`: its events commit with the importer's rows.
pub fn layer(
    sql: SqlClient,
    event_sink: Arc<SqlEventSink>,
    hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    now: Clock,
) -> LegacyV1ThreadImporter {
    LegacyV1ThreadImporter {
        sql,
        event_sink,
        hosts,
        now,
        transcript_imports: keyed_lock::make(),
        confirmed_transcript_thread_ids: Mutex::default(),
    }
}

impl LegacyV1ThreadImporter {
    fn confirmed(&self) -> MutexGuard<'_, HashSet<String>> {
        self.confirmed_transcript_thread_ids
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn list_messages(&self, thread_id: &str) -> rusqlite::Result<Vec<LegacyMessageRow>> {
        self.sql
            .read(|connection| {
                rows(
                    connection,
                    MESSAGES,
                    [thread_id],
                    LegacyMessageRow::from_row,
                )
            })
            .await
    }

    /// The latest user message, then the latest message when it is another one.
    async fn list_shell_messages(
        &self,
        thread_id: &str,
    ) -> rusqlite::Result<Vec<LegacyMessageRow>> {
        let read = |query: &'static str| {
            self.sql.read(move |connection| {
                rows(connection, query, [thread_id], LegacyMessageRow::from_row)
            })
        };
        let latest = read(LATEST_MESSAGE).await?;
        let mut selected = read(LATEST_USER_MESSAGE).await?;
        for message in latest {
            if selected
                .iter()
                .all(|user| user.message_id != message.message_id)
            {
                selected.push(message);
            }
        }
        Ok(selected)
    }

    async fn repair_thread(&self, row: &LegacyRepairRow, now: i64) -> Result<bool, ImportCause> {
        let Some(current) = decode_thread_payload(&row.payload_json) else {
            return Ok(false);
        };
        let hosts = self.hosts.as_ref();
        let legacy = imported_thread(&row.thread, now, hosts);
        let repaired = repaired_thread(&current, &legacy, hosts);
        // Later schema additions can require another repair for the same thread.
        let repair_id = random_uuid_v4();
        let thread_id = &row.thread.thread_id;
        let event = json!({
            "id": format!("{IMPORT_EVENT_PREFIX}:thread:{thread_id}:metadata-repair:{repair_id}"),
            "type": "thread.metadata-updated",
            "threadId": repaired["id"],
            "providerInstanceId": repaired["providerInstanceId"],
            "occurredAt": format_iso_millis(now),
            "payload": repaired,
        });
        Box::pin(self.event_sink.write(writes(vec![event]))).await?;
        Ok(true)
    }

    /// Imports one thread with its previews; returns how many previews it has.
    async fn import_shell(&self, row: &LegacyThreadRow, now: i64) -> Result<usize, ImportCause> {
        let thread = imported_thread(row, now, self.hosts.as_ref());
        let thread_id = &row.thread_id;
        let previews = self.list_shell_messages(thread_id).await?;
        let thread_event = |id: &str, event_type: &str, occurred_at: &str| {
            json!({
                "id": format!("{IMPORT_EVENT_PREFIX}:thread:{thread_id}:{id}"),
                "type": event_type,
                "threadId": thread_id,
                "providerInstanceId": thread["providerInstanceId"],
                "occurredAt": thread[occurred_at],
                "payload": thread,
            })
        };
        let mut events = vec![thread_event("created", "thread.created", "createdAt")];
        events.extend(
            previews
                .iter()
                .flat_map(|message| message_events(message, now)),
        );
        events.push(thread_event(
            "shell",
            "thread.metadata-updated",
            "updatedAt",
        ));
        let write = async {
            self.sql
                .run(|connection| insert_positions(connection, thread_id, &previews))
                .await?;
            self.event_sink.write(writes(events)).await?;
            self.sql
                .run(|connection| {
                    connection.execute(
                        "INSERT INTO orchestration_v2_legacy_imports (
                           thread_id,
                           source_updated_at,
                           shell_imported_at,
                           transcript_imported_at,
                           imported_message_count,
                           last_error
                         )
                         VALUES (?1, ?2, ?3, NULL, ?4, NULL)
                         ON CONFLICT(thread_id) DO NOTHING",
                        params![
                            thread_id,
                            row.updated_at,
                            format_iso_millis(now),
                            previews.len() as i64
                        ],
                    )
                })
                .await?;
            Ok::<_, ImportCause>(())
        };
        Box::pin(self.sql.with_transaction(write)).await?;
        Ok(previews.len())
    }

    async fn reconcile_shells_base(&self) -> Result<LegacyV1ImportSummary, ImportCause> {
        let now = (self.now)();
        let repair_rows = self
            .sql
            .read(|connection| rows(connection, REPAIR_ROWS, [], LegacyRepairRow::from_row))
            .await?;
        let mut summary = LegacyV1ImportSummary::default();
        for row in &repair_rows {
            if self.repair_thread(row, now).await? {
                summary.imported_thread_count += 1;
            }
        }
        let thread_rows = self
            .sql
            .read(|connection| rows(connection, THREAD_ROWS, [], LegacyThreadRow::from_row))
            .await?;
        for row in &thread_rows {
            summary.imported_message_count += self.import_shell(row, now).await?;
            summary.imported_thread_count += 1;
        }
        Ok(summary)
    }

    /// `reconcileShells`.
    pub async fn reconcile_shells(
        &self,
    ) -> Result<LegacyV1ImportSummary, LegacyV1ThreadImportError> {
        let import = Box::pin(self.reconcile_shells_base());
        import
            .await
            .map_err(|ImportCause(cause)| LegacyV1ThreadImportError {
                operation: "import".to_owned(),
                thread_id: None,
                cause: Some(cause),
            })
    }

    /// `pendingThreadCount`.
    pub async fn pending_thread_count(&self) -> Result<i64, LegacyV1ThreadImportError> {
        let count = self.sql.read(|connection| {
            connection.query_row(PENDING_THREAD_COUNT, [], |row| row.get("count"))
        });
        count.await.map_err(|error| LegacyV1ThreadImportError {
            operation: "inspect pending".to_owned(),
            thread_id: None,
            cause: Some(sqlite_error_cause(&error)),
        })
    }

    async fn ensure_transcript_base(
        &self,
        thread_id: &str,
    ) -> Result<LegacyV1ImportSummary, ImportCause> {
        let imports = self
            .sql
            .read(|connection| {
                rows(
                    connection,
                    "SELECT thread_id, transcript_imported_at
                     FROM orchestration_v2_legacy_imports
                     WHERE thread_id = ?1
                     LIMIT 1",
                    [thread_id],
                    LegacyImportRow::from_row,
                )
            })
            .await?;
        if imports
            .first()
            .is_none_or(|imported| imported.transcript_imported_at.is_some())
        {
            self.confirmed().insert(thread_id.to_owned());
            return Ok(LegacyV1ImportSummary::default());
        }
        let imported_at = (self.now)();
        let messages = self.list_messages(thread_id).await?;
        let message_count = messages.len() as i64;
        // Hint the index to skip V1 events without scanning their payloads.
        let existing: HashSet<String> = self
            .sql
            .read(|connection| {
                rows(
                    connection,
                    "SELECT event_id
                     FROM orchestration_events INDEXED BY idx_orchestration_events_agent_stream_sequence
                     WHERE application_event_version = 2
                       AND aggregate_kind = 'thread'
                       AND stream_id = ?1
                       AND event_id LIKE ?2",
                    params![thread_id, message_event_id("%")],
                    |row| row.get("event_id"),
                )
            })
            .await?
            .into_iter()
            .collect();
        let missing: Vec<LegacyMessageRow> = messages
            .into_iter()
            .filter(|message| !existing.contains(&message_event_id(&message.message_id)))
            .collect();
        for batch in missing.chunks(TRANSCRIPT_EVENT_BATCH_SIZE / 2) {
            self.sql
                .run(|connection| insert_positions(connection, thread_id, batch))
                .await?;
            let events = batch
                .iter()
                .flat_map(|message| message_events(message, imported_at))
                .collect();
            Box::pin(self.event_sink.write(writes(events))).await?;
            tokio::task::yield_now().await;
        }
        let now = format_iso_millis((self.now)());
        self.sql
            .run(|connection| {
                connection.execute(
                    "UPDATE orchestration_v2_legacy_imports
                     SET
                       transcript_imported_at = ?1,
                       imported_message_count = ?2,
                       last_error = NULL
                     WHERE thread_id = ?3",
                    params![now, message_count, thread_id],
                )
            })
            .await?;
        self.confirmed().insert(thread_id.to_owned());
        Ok(LegacyV1ImportSummary {
            imported_thread_count: 1,
            imported_message_count: missing.len(),
        })
    }

    /// `ensureTranscript`.
    pub async fn ensure_transcript(
        &self,
        thread_id: &str,
    ) -> Result<LegacyV1ImportSummary, LegacyV1ThreadImportError> {
        if self.confirmed().contains(thread_id) {
            return Ok(LegacyV1ImportSummary::default());
        }
        let import = Box::pin(self.ensure_transcript_base(thread_id));
        self.transcript_imports
            .with_lock(thread_id.to_owned(), import)
            .await
            .map_err(|ImportCause(cause)| LegacyV1ThreadImportError {
                operation: "hydrate transcript for".to_owned(),
                thread_id: Some(thread_id.to_owned()),
                cause: Some(cause),
            })
    }

    /// `importPendingTranscripts`. Dropping it stops the import: a thread whose transcript was
    /// not finished stays pending.
    pub async fn import_pending_transcripts(&self) -> LegacyV1ImportSummary {
        let pending = self
            .sql
            .read(|connection| {
                rows(
                    connection,
                    "SELECT thread_id, transcript_imported_at
                     FROM orchestration_v2_legacy_imports
                     WHERE transcript_imported_at IS NULL
                     ORDER BY shell_imported_at ASC, thread_id ASC",
                    [],
                    LegacyImportRow::from_row,
                )
            })
            .await;
        let pending = match pending {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(cause = %error, "Legacy v1 transcript background import stopped");
                return LegacyV1ImportSummary::default();
            }
        };
        let mut summary = LegacyV1ImportSummary::default();
        for row in pending {
            match self.ensure_transcript(&row.thread_id).await {
                Ok(imported) => {
                    summary.imported_thread_count += imported.imported_thread_count;
                    summary.imported_message_count += imported.imported_message_count;
                }
                Err(error) => {
                    tracing::warn!(
                        thread_id = %row.thread_id,
                        cause = %error.cause.unwrap_or_default(),
                        "Failed to hydrate migrated v1 thread transcript"
                    );
                    self.mark_failed(&row.thread_id).await;
                }
            }
            tokio::task::yield_now().await;
        }
        summary
    }

    async fn mark_failed(&self, thread_id: &str) {
        let marked = self.sql.run(|connection| {
            connection.execute(
                "UPDATE orchestration_v2_legacy_imports
                 SET last_error = 'Transcript hydration failed; retry on next open.'
                 WHERE thread_id = ?1",
                [thread_id],
            )
        });
        // The thread stays pending without the marker.
        let _ = marked.await;
    }
}
