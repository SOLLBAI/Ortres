#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ProjectionMaintenance.ts`.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use ortres_store::shell_snapshot::ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION;

pub const EVENT_LOG_PRUNED_THROUGH: &str = "event-log-pruned-through";
pub const EVENT_LOG_PRUNE_MARK: &str = "event-log-prune-mark";
pub const LEGACY_RECEIPTS_THROUGH: &str = "legacy-receipts-through";
pub const RETAINED_EVENT_HISTORY_MS: i64 = 24 * 60 * 60 * 1_000;
pub const PAGE_SIZE: i64 = 50;
pub const REFERENCE_SCAN_WINDOW: i64 = 1_000;

fn format_iso(epoch_millis: i64) -> String {
    let Some(nanos) = epoch_millis.checked_mul(1_000_000) else {
        return String::new();
    };
    let Ok(datetime) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(nanos)) else {
        return String::new();
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        datetime.year(),
        u8::from(datetime.month()),
        datetime.day(),
        datetime.hour(),
        datetime.minute(),
        datetime.second(),
        datetime.millisecond()
    )
}

fn parse_iso_millis(value: &str) -> Option<i64> {
    let datetime =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()?;
    i64::try_from(datetime.unix_timestamp_nanos() / 1_000_000).ok()
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionMaintenanceError {
    pub operation: String,
    pub cause: Option<String>,
}

impl ProjectionMaintenanceError {
    fn new(operation: &str, cause: impl ToString) -> Self {
        Self {
            operation: operation.to_owned(),
            cause: Some(cause.to_string()),
        }
    }
}

impl std::fmt::Display for ProjectionMaintenanceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.cause {
            Some(cause) => write!(formatter, "{}: {cause}", self.operation),
            None => formatter.write_str(&self.operation),
        }
    }
}

impl std::error::Error for ProjectionMaintenanceError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneEventStoreResult {
    pub deleted_event_count: i64,
    pub deleted_receipt_count: i64,
    pub reclaimable_bytes: i64,
}

/// `ProjectionMaintenanceV2Shape`.
pub trait ProjectionMaintenanceV2Shape {
    fn prune_event_store(
        &self,
        between_pages: &mut dyn FnMut(),
    ) -> Result<PruneEventStoreResult, ProjectionMaintenanceError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataRow {
    pub projection_name: String,
    pub last_sequence: i64,
    pub updated_at: String,
}

/// `ProjectionMaintenanceV2` bound to a SQL connection.
pub struct ProjectionMaintenanceV2<'a> {
    connection: &'a Connection,
}

fn write_metadata(
    connection: &Connection,
    name: &str,
    sequence: i64,
    at_millis: i64,
) -> rusqlite::Result<()> {
    connection.execute(
        "INSERT INTO orchestration_v2_projection_metadata (
           projection_name, schema_version, last_sequence, updated_at
         )
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(projection_name) DO UPDATE SET
           last_sequence = excluded.last_sequence,
           updated_at = excluded.updated_at",
        params![
            name,
            ORCHESTRATION_V2_PROJECTION_SCHEMA_VERSION,
            sequence,
            format_iso(at_millis)
        ],
    )?;
    Ok(())
}

/// Reads `$.promptSequence` only when the payload is valid JSON; a malformed payload aborts the
/// whole statement in SQLite.
fn prompt_sequence(column: &str) -> String {
    format!(
        "CASE WHEN json_valid({column}) THEN
           CASE WHEN json_type({column}, '$.promptSequence') = 'integer'
             THEN json_extract({column}, '$.promptSequence') END
         END"
    )
}

/// `readPromptReferences`.
fn read_prompt_references(
    connection: &Connection,
    after_sequence: i64,
    through_sequence: i64,
    between_pages: &mut dyn FnMut(),
) -> rusqlite::Result<HashSet<i64>> {
    let mut referenced = HashSet::new();
    let mut cursor = after_sequence;
    let prompt_sequence_sql = prompt_sequence("payload_json");
    while cursor < through_sequence {
        let window_end = (cursor + REFERENCE_SCAN_WINDOW).min(through_sequence);
        let mut statement = connection.prepare(&format!(
            "SELECT sequence, prompt_sequence, damaged FROM (
               SELECT sequence,
                 {prompt_sequence_sql} AS prompt_sequence,
                 NOT json_valid(payload_json) AS damaged
               FROM orchestration_events
               WHERE sequence > ?1
                 AND sequence <= ?2
                 AND event_type IN ('subagent.updated', 'turn-item.updated')
             )
             WHERE prompt_sequence IS NOT NULL OR damaged = 1",
        ))?;
        let rows = statement.query_map(params![cursor, window_end], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (sequence, prompt_sequence, damaged) = row?;
            if damaged == 1 {
                tracing::warn!(sequence, "Skipping an event with an invalid JSON payload");
            } else if let Some(prompt_sequence) = prompt_sequence {
                referenced.insert(prompt_sequence);
            }
        }
        cursor = window_end;
        between_pages();
    }
    Ok(referenced)
}

#[derive(Debug, Clone, Copy)]
struct PruneRow {
    sequence: i64,
    prunable: i64,
    damaged: i64,
}

/// `pruneEvents`.
fn prune_events(
    connection: &Connection,
    through_sequence: i64,
    head: i64,
    between_pages: &mut dyn FnMut(),
) -> rusqlite::Result<i64> {
    let mut referenced = read_prompt_references(connection, through_sequence, head, between_pages)?;
    {
        let prompt_sequence_sql = prompt_sequence("event.payload_json");
        let mut statement = connection.prepare(&format!(
            "SELECT {prompt_sequence_sql} AS prompt_sequence
             FROM (
               SELECT MAX(sequence) AS sequence FROM orchestration_events
               GROUP BY aggregate_kind, stream_id
             ) AS heads
             JOIN orchestration_events AS event ON event.sequence = heads.sequence
             WHERE heads.sequence <= ?1
               AND event.event_type IN ('subagent.updated', 'turn-item.updated')
               AND {prompt_sequence_sql} IS NOT NULL",
        ))?;
        let rows = statement.query_map(params![through_sequence], |row| row.get::<_, i64>(0))?;
        for row in rows {
            referenced.insert(row?);
        }
    }
    between_pages();
    let mut references_through = head;
    let mut deleted = 0i64;
    let mut cursor = 0i64;
    while cursor < through_sequence {
        let rows: Vec<PruneRow> = {
            let mut statement = connection.prepare(
                "SELECT
                   event.sequence,
                   CASE
                     WHEN event.application_event_version = 1 THEN 0
                     WHEN NOT json_valid(event.payload_json) THEN 0
                     WHEN event.event_type = 'thread.created' THEN 0
                     WHEN event.event_type = 'run.updated'
                       AND (CASE WHEN json_valid(event.payload_json)
                         THEN json_extract(event.payload_json, '$.status') END) = 'running' THEN 0
                     WHEN event.sequence = (
                       SELECT MAX(newer.sequence) FROM orchestration_events AS newer
                       WHERE newer.aggregate_kind = event.aggregate_kind
                         AND newer.stream_id = event.stream_id
                     ) THEN 0
                     ELSE 1
                   END AS prunable,
                   NOT json_valid(event.payload_json) AS damaged
                 FROM orchestration_events AS event
                 WHERE event.sequence > ?1
                   AND event.sequence <= ?2
                 ORDER BY event.sequence ASC
                 LIMIT ?3",
            )?;
            let mapped =
                statement.query_map(params![cursor, through_sequence, PAGE_SIZE], |row| {
                    Ok(PruneRow {
                        sequence: row.get(0)?,
                        prunable: row.get(1)?,
                        damaged: row.get(2)?,
                    })
                })?;
            let mut collected = Vec::new();
            for row in mapped {
                collected.push(row?);
            }
            collected
        };
        for row in rows.iter().filter(|row| row.damaged == 1) {
            tracing::warn!(
                sequence = row.sequence,
                "Skipping an event with an invalid JSON payload"
            );
        }
        let candidates: Vec<i64> = rows
            .iter()
            .filter(|row| row.prunable == 1)
            .map(|row| row.sequence)
            .collect();
        if !candidates.is_empty() {
            // It reads before it writes, and another process may write in between.
            let transaction =
                Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
            let prompt_sequence_sql = prompt_sequence("payload_json");
            let appended: Vec<(i64, Option<i64>)> = {
                let mut statement = transaction.prepare(&format!(
                    "SELECT
                       sequence,
                       CASE
                         WHEN event_type IN ('subagent.updated', 'turn-item.updated')
                         THEN {prompt_sequence_sql}
                       END AS prompt_sequence
                     FROM orchestration_events
                     WHERE sequence > ?1",
                ))?;
                let mapped = statement.query_map(params![references_through], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?))
                })?;
                let mut collected = Vec::new();
                for row in mapped {
                    collected.push(row?);
                }
                collected
            };
            for (sequence, prompt_sequence) in appended {
                if let Some(prompt_sequence) = prompt_sequence {
                    referenced.insert(prompt_sequence);
                }
                references_through = references_through.max(sequence);
            }
            let obsolete: Vec<i64> = candidates
                .iter()
                .copied()
                .filter(|sequence| !referenced.contains(sequence))
                .collect();
            let mut deleted_in_transaction = 0i64;
            if !obsolete.is_empty() {
                let placeholders = vec!["?"; obsolete.len()].join(", ");
                let sql =
                    format!("DELETE FROM orchestration_events WHERE sequence IN ({placeholders})");
                transaction.execute(&sql, rusqlite::params_from_iter(obsolete.iter()))?;
                deleted_in_transaction = obsolete.len() as i64;
            }
            transaction.commit()?;
            deleted += deleted_in_transaction;
        }
        between_pages();
        if (rows.len() as i64) < PAGE_SIZE {
            break;
        }
        cursor = rows
            .last()
            .map(|row| row.sequence)
            .unwrap_or(through_sequence);
    }
    Ok(deleted)
}

/// `pruneImportedLegacyHistory`.
fn prune_imported_legacy_history(
    connection: &Connection,
    through_sequence: i64,
    through_receipt_row_id: i64,
    between_pages: &mut dyn FnMut(),
) -> rusqlite::Result<(i64, i64, i64)> {
    let mut deleted_event_count = 0i64;
    let mut deleted_receipt_count = 0i64;
    let mut cursor = 0i64;
    loop {
        let rows: Vec<(i64, i64)> = {
            let mut statement = connection.prepare(
                "SELECT
                   event.sequence,
                   event.aggregate_kind = 'thread' AND EXISTS (
                     SELECT 1 FROM orchestration_v2_legacy_imports AS legacy_import
                     WHERE legacy_import.thread_id = event.stream_id
                       AND legacy_import.transcript_imported_at IS NOT NULL
                   ) AS imported
                 FROM orchestration_events AS event
                   INDEXED BY idx_orchestration_events_application_sequence
                 WHERE event.application_event_version = 1
                   AND event.sequence > ?1
                   AND event.sequence <= ?2
                 ORDER BY event.sequence ASC
                 LIMIT ?3",
            )?;
            let mapped = statement
                .query_map(params![cursor, through_sequence, PAGE_SIZE], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })?;
            let mut collected = Vec::new();
            for row in mapped {
                collected.push(row?);
            }
            collected
        };
        let obsolete: Vec<i64> = rows
            .iter()
            .filter(|(_, imported)| *imported == 1)
            .map(|(sequence, _)| *sequence)
            .collect();
        if !obsolete.is_empty() {
            let placeholders = vec!["?"; obsolete.len()].join(", ");
            let sql =
                format!("DELETE FROM orchestration_events WHERE sequence IN ({placeholders})");
            connection.execute(&sql, rusqlite::params_from_iter(obsolete.iter()))?;
            deleted_event_count += obsolete.len() as i64;
        }
        between_pages();
        if (rows.len() as i64) < PAGE_SIZE {
            break;
        }
        cursor = rows.last().map(|(sequence, _)| *sequence).unwrap_or(cursor);
    }
    // Only the v2 migration made legacy receipts, so every later receipt has a higher rowid.
    let mut legacy_receipts_through = 0i64;
    let mut cursor = 0i64;
    loop {
        let rows: Vec<(i64, String, i64, i64)> = {
            let mut statement = connection.prepare(
                "SELECT
                   receipt.rowid AS row_id,
                   receipt.command_id,
                   receipt.command_type = 'legacy' AND receipt.aggregate_kind = 'thread' AS legacy,
                   receipt.command_type = 'legacy' AND receipt.aggregate_kind = 'thread' AND EXISTS (
                     SELECT 1 FROM orchestration_v2_legacy_imports AS legacy_import
                     WHERE legacy_import.thread_id = receipt.aggregate_id
                       AND legacy_import.transcript_imported_at IS NOT NULL
                   ) AS imported
                 FROM orchestration_command_receipts AS receipt
                 WHERE receipt.rowid > ?1 AND receipt.rowid <= ?2
                 ORDER BY receipt.rowid ASC
                 LIMIT ?3",
            )?;
            let mapped =
                statement.query_map(params![cursor, through_receipt_row_id, PAGE_SIZE], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })?;
            let mut collected = Vec::new();
            for row in mapped {
                collected.push(row?);
            }
            collected
        };
        let obsolete: Vec<String> = rows
            .iter()
            .filter(|(_, _, _, imported)| *imported == 1)
            .map(|(_, command_id, _, _)| command_id.clone())
            .collect();
        for (row_id, _, legacy, imported) in &rows {
            if *legacy == 1 && *imported == 0 {
                legacy_receipts_through = *row_id;
            }
        }
        if !obsolete.is_empty() {
            let placeholders = vec!["?"; obsolete.len()].join(", ");
            let sql = format!(
                "DELETE FROM orchestration_command_receipts WHERE command_id IN ({placeholders})"
            );
            connection.execute(&sql, rusqlite::params_from_iter(obsolete.iter()))?;
            deleted_receipt_count += obsolete.len() as i64;
        }
        between_pages();
        if (rows.len() as i64) < PAGE_SIZE {
            break;
        }
        cursor = rows
            .last()
            .map(|(row_id, _, _, _)| *row_id)
            .unwrap_or(cursor);
    }
    Ok((
        deleted_event_count,
        deleted_receipt_count,
        legacy_receipts_through,
    ))
}

/// `layer` binds the maintenance service to the SQL connection.
pub fn layer(connection: &Connection) -> ProjectionMaintenanceV2<'_> {
    ProjectionMaintenanceV2::new(connection)
}

impl<'a> ProjectionMaintenanceV2<'a> {
    pub fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }

    /// `pruneEventStore`.
    pub fn prune_event_store(
        &self,
        between_pages: &mut dyn FnMut(),
    ) -> Result<PruneEventStoreResult, ProjectionMaintenanceError> {
        let operation = "prune event store";
        let mut inner = || -> rusqlite::Result<PruneEventStoreResult> {
            let connection = self.connection;
            let now = now_millis();
            let metadata: Vec<MetadataRow> = {
                let mut statement = connection.prepare(
                    "SELECT projection_name, last_sequence, updated_at
                     FROM orchestration_v2_projection_metadata
                     WHERE projection_name IN (
                       'thread-projections', ?1, ?2, ?3
                     )",
                )?;
                let mapped = statement.query_map(
                    params![
                        EVENT_LOG_PRUNE_MARK,
                        EVENT_LOG_PRUNED_THROUGH,
                        LEGACY_RECEIPTS_THROUGH
                    ],
                    |row| {
                        Ok(MetadataRow {
                            projection_name: row.get(0)?,
                            last_sequence: row.get(1)?,
                            updated_at: row.get(2)?,
                        })
                    },
                )?;
                let mut collected = Vec::new();
                for row in mapped {
                    collected.push(row?);
                }
                collected
            };
            let read = |name: &str| -> Option<&MetadataRow> {
                metadata.iter().find(|row| row.projection_name == name)
            };
            let projected = read("thread-projections")
                .map(|row| row.last_sequence)
                .unwrap_or(0);
            let mark = read(EVENT_LOG_PRUNE_MARK);
            let pruned_through = read(EVENT_LOG_PRUNED_THROUGH)
                .map(|row| row.last_sequence)
                .unwrap_or(0);
            let (head, through_receipt_row_id): (i64, i64) = connection.query_row(
                "SELECT
                   COALESCE((SELECT MAX(sequence) FROM orchestration_events), 0) AS sequence,
                   COALESCE((SELECT MAX(rowid) FROM orchestration_command_receipts), 0) AS receipt_row_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;

            let mut deleted_event_count = 0i64;
            let mark_is_due = mark.is_some_and(|mark| {
                parse_iso_millis(&mark.updated_at)
                    .is_some_and(|updated| now - updated >= RETAINED_EVENT_HISTORY_MS)
            });
            if let Some(mark) = mark
                && mark_is_due
            {
                let through_sequence = mark.last_sequence.min(projected).max(pruned_through);
                if through_sequence > pruned_through {
                    write_metadata(connection, EVENT_LOG_PRUNED_THROUGH, through_sequence, now)?;
                }
                deleted_event_count +=
                    prune_events(connection, through_sequence, head, between_pages)?;
            }
            if mark.is_none() || mark_is_due {
                write_metadata(connection, EVENT_LOG_PRUNE_MARK, head, now)?;
            }

            let legacy_receipts_through =
                read(LEGACY_RECEIPTS_THROUGH).map(|row| row.last_sequence);
            let receipt_bound = match legacy_receipts_through {
                Some(mark) => through_receipt_row_id.min(mark),
                None => through_receipt_row_id,
            };
            let (legacy_events, legacy_receipts, scanned_legacy_through) =
                prune_imported_legacy_history(connection, head, receipt_bound, between_pages)?;
            deleted_event_count += legacy_events;
            if legacy_receipts_through != Some(scanned_legacy_through) {
                write_metadata(
                    connection,
                    LEGACY_RECEIPTS_THROUGH,
                    scanned_legacy_through,
                    now,
                )?;
            }

            let freelist_count: i64 =
                connection.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
            let page_size: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
            Ok(PruneEventStoreResult {
                deleted_event_count,
                deleted_receipt_count: legacy_receipts,
                reclaimable_bytes: freelist_count * page_size,
            })
        };
        inner().map_err(|cause| ProjectionMaintenanceError::new(operation, cause))
    }
}

impl<'a> ProjectionMaintenanceV2Shape for ProjectionMaintenanceV2<'a> {
    fn prune_event_store(
        &self,
        between_pages: &mut dyn FnMut(),
    ) -> Result<PruneEventStoreResult, ProjectionMaintenanceError> {
        ProjectionMaintenanceV2::prune_event_store(self, between_pages)
    }
}

/// Insert/update helper used by tests and callers to keep the metadata key set
/// (`writeMetadata` is module-private in TS).
pub fn set_projection_metadata(
    connection: &Connection,
    name: &str,
    sequence: i64,
    at_millis: i64,
) -> Result<(), ProjectionMaintenanceError> {
    write_metadata(connection, name, sequence, at_millis)
        .map_err(|cause| ProjectionMaintenanceError::new("write metadata", cause))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE orchestration_events (
                   sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                   event_id TEXT NOT NULL,
                   aggregate_kind TEXT NOT NULL,
                   stream_id TEXT NOT NULL,
                   stream_version INTEGER NOT NULL,
                   event_type TEXT NOT NULL,
                   occurred_at TEXT NOT NULL,
                   actor_kind TEXT NOT NULL,
                   payload_json TEXT NOT NULL,
                   metadata_json TEXT NOT NULL,
                   application_event_version INTEGER NOT NULL
                 );
                 CREATE INDEX idx_orchestration_events_application_sequence
                   ON orchestration_events (application_event_version, sequence);
                 CREATE TABLE orchestration_command_receipts (
                   command_id TEXT PRIMARY KEY,
                   command_type TEXT NOT NULL,
                   aggregate_kind TEXT NOT NULL,
                   aggregate_id TEXT NOT NULL
                 );
                 CREATE TABLE orchestration_v2_projection_metadata (
                   projection_name TEXT PRIMARY KEY,
                   schema_version INTEGER NOT NULL,
                   last_sequence INTEGER NOT NULL,
                   updated_at TEXT NOT NULL
                 );
                 CREATE TABLE orchestration_v2_legacy_imports (
                   thread_id TEXT PRIMARY KEY,
                   transcript_imported_at TEXT
                 );",
            )
            .unwrap();
        connection
    }

    fn insert_event(
        connection: &Connection,
        event_id: &str,
        stream_id: &str,
        event_type: &str,
        payload: &str,
        application_event_version: i64,
    ) {
        let version: i64 = connection
            .query_row(
                "SELECT COALESCE(MAX(stream_version), 0) + 1 FROM orchestration_events WHERE stream_id = ?1",
                params![stream_id],
                |row| row.get(0),
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO orchestration_events (
                   event_id, aggregate_kind, stream_id, stream_version, event_type,
                   occurred_at, actor_kind, payload_json, metadata_json, application_event_version
                 ) VALUES (?1, 'thread', ?2, ?3, ?4, '2026-11-01T00:00:00.000Z', 'server', ?5, '{}', ?6)",
                params![
                    event_id,
                    stream_id,
                    version,
                    event_type,
                    payload,
                    application_event_version
                ],
            )
            .unwrap();
    }

    fn remaining_ids(connection: &Connection, stream_id: &str) -> Vec<String> {
        let mut statement = connection
            .prepare(
                "SELECT event_id FROM orchestration_events WHERE stream_id = ?1 ORDER BY sequence",
            )
            .unwrap();
        let rows = statement
            .query_map(params![stream_id], |row| row.get::<_, String>(0))
            .unwrap();
        rows.map(|row| row.unwrap()).collect()
    }

    fn age_mark(connection: &Connection) {
        connection
            .execute(
                "UPDATE orchestration_v2_projection_metadata SET updated_at = '2020-01-01T00:00:00.000Z' WHERE projection_name = ?1",
                params![EVENT_LOG_PRUNE_MARK],
            )
            .unwrap();
    }

    #[test]
    fn prunes_events_the_projections_cover_once_the_retained_day_has_passed() {
        let connection = connection();
        insert_event(&connection, "event:thread", "t1", "thread.created", "{}", 2);
        insert_event(
            &connection,
            "event:anchor",
            "t1",
            "subagent.updated",
            "{}",
            2,
        );
        insert_event(
            &connection,
            "event:item:0",
            "t1",
            "turn-item.updated",
            "{}",
            2,
        );
        insert_event(
            &connection,
            "event:item:1",
            "t1",
            "turn-item.updated",
            "{}",
            2,
        );
        insert_event(
            &connection,
            "event:run-running",
            "t1",
            "run.updated",
            "{\"status\":\"running\"}",
            2,
        );
        let head: i64 = connection
            .query_row(
                "SELECT MAX(sequence) FROM orchestration_events",
                [],
                |row| row.get(0),
            )
            .unwrap();
        set_projection_metadata(&connection, "thread-projections", head, 0).unwrap();
        let maintenance = layer(&connection);
        let mut noop = || {};
        let first = maintenance.prune_event_store(&mut noop).unwrap();
        assert_eq!(first.deleted_event_count, 0);
        let marked_through: i64 = connection
            .query_row(
                "SELECT last_sequence FROM orchestration_v2_projection_metadata WHERE projection_name = ?1",
                params![EVENT_LOG_PRUNE_MARK],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marked_through, head);

        age_mark(&connection);
        let anchor_sequence: i64 = connection
            .query_row(
                "SELECT sequence FROM orchestration_events WHERE event_id = 'event:anchor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        insert_event(
            &connection,
            "event:borrower",
            "t1",
            "turn-item.updated",
            &format!("{{\"promptSequence\":{anchor_sequence}}}"),
            2,
        );
        insert_event(
            &connection,
            "event:item:2",
            "t1",
            "turn-item.updated",
            "{}",
            2,
        );
        let second = maintenance.prune_event_store(&mut noop).unwrap();
        assert_eq!(second.deleted_event_count, 2);
        assert_eq!(
            remaining_ids(&connection, "t1"),
            vec![
                "event:thread",
                "event:anchor",
                "event:run-running",
                "event:borrower",
                "event:item:2"
            ]
        );
        let pruned_through: i64 = connection
            .query_row(
                "SELECT last_sequence FROM orchestration_v2_projection_metadata WHERE projection_name = ?1",
                params![EVENT_LOG_PRUNED_THROUGH],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pruned_through, head);
    }

    #[test]
    fn keeps_a_damaged_event_and_prunes_the_rest() {
        for (recent, damaged_type) in [
            (false, "turn-item.updated"),
            (true, "turn-item.updated"),
            (true, "subagent.updated"),
            (true, "run.updated"),
        ] {
            let label = format!("recent={recent} {damaged_type}");
            let connection = connection();
            insert_event(&connection, "event:thread", "t1", "thread.created", "{}", 2);
            insert_event(
                &connection,
                "event:anchor",
                "t1",
                "subagent.updated",
                "{}",
                2,
            );
            insert_event(
                &connection,
                "event:item:0",
                "t1",
                "turn-item.updated",
                "{}",
                2,
            );
            if !recent {
                insert_event(&connection, "event:damaged", "t1", damaged_type, "", 2);
            }
            insert_event(
                &connection,
                "event:item:1",
                "t1",
                "turn-item.updated",
                "{}",
                2,
            );
            insert_event(
                &connection,
                "event:run-running",
                "t1",
                "run.updated",
                "{\"status\":\"running\"}",
                2,
            );
            let head: i64 = connection
                .query_row(
                    "SELECT MAX(sequence) FROM orchestration_events",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            set_projection_metadata(&connection, "thread-projections", head, 0).unwrap();
            let maintenance = layer(&connection);
            let mut noop = || {};
            let first = maintenance.prune_event_store(&mut noop).unwrap();
            assert_eq!(first.deleted_event_count, 0, "{label}");

            age_mark(&connection);
            let anchor_sequence: i64 = connection
                .query_row(
                    "SELECT sequence FROM orchestration_events WHERE event_id = 'event:anchor'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            if recent {
                insert_event(&connection, "event:damaged", "t1", damaged_type, "", 2);
            }
            insert_event(
                &connection,
                "event:borrower",
                "t1",
                "turn-item.updated",
                &format!("{{\"promptSequence\":{anchor_sequence}}}"),
                2,
            );
            insert_event(
                &connection,
                "event:item:2",
                "t1",
                "turn-item.updated",
                "{}",
                2,
            );

            let second = maintenance.prune_event_store(&mut noop).unwrap();
            assert_eq!(second.deleted_event_count, 2, "{label}");
            let mut expected = vec!["event:thread", "event:anchor"];
            if !recent {
                expected.push("event:damaged");
            }
            expected.push("event:run-running");
            if recent {
                expected.push("event:damaged");
            }
            expected.extend(["event:borrower", "event:item:2"]);
            assert_eq!(remaining_ids(&connection, "t1"), expected, "{label}");
        }
    }

    #[test]
    fn keeps_the_anchor_a_retained_stream_head_borrows_from() {
        let connection = connection();
        insert_event(&connection, "event:thread", "t2", "thread.created", "{}", 2);
        insert_event(
            &connection,
            "event:anchor",
            "t2",
            "subagent.updated",
            "{}",
            2,
        );
        let anchor_sequence: i64 = connection
            .query_row(
                "SELECT sequence FROM orchestration_events WHERE event_id = 'event:anchor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        insert_event(
            &connection,
            "event:borrower",
            "t2",
            "turn-item.updated",
            &format!("{{\"promptSequence\":{anchor_sequence}}}"),
            2,
        );
        let head: i64 = connection
            .query_row(
                "SELECT MAX(sequence) FROM orchestration_events",
                [],
                |row| row.get(0),
            )
            .unwrap();
        set_projection_metadata(&connection, "thread-projections", head, 0).unwrap();
        let maintenance = layer(&connection);
        let mut noop = || {};
        maintenance.prune_event_store(&mut noop).unwrap();
        age_mark(&connection);
        let result = maintenance.prune_event_store(&mut noop).unwrap();
        assert_eq!(result.deleted_event_count, 0);
        let remaining = remaining_ids(&connection, "t2");
        assert!(remaining.contains(&"event:anchor".to_owned()));
        assert!(remaining.contains(&"event:borrower".to_owned()));
    }

    #[test]
    fn keeps_an_anchor_a_row_appended_during_the_pass_borrows_from() {
        let connection = connection();
        insert_event(&connection, "event:thread", "t3", "thread.created", "{}", 2);
        insert_event(
            &connection,
            "event:anchor",
            "t3",
            "subagent.updated",
            "{}",
            2,
        );
        insert_event(
            &connection,
            "event:old-item",
            "t3",
            "turn-item.updated",
            "{}",
            2,
        );
        let anchor_sequence: i64 = connection
            .query_row(
                "SELECT sequence FROM orchestration_events WHERE event_id = 'event:anchor'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let head: i64 = connection
            .query_row(
                "SELECT MAX(sequence) FROM orchestration_events",
                [],
                |row| row.get(0),
            )
            .unwrap();
        set_projection_metadata(&connection, "thread-projections", head, 0).unwrap();
        let maintenance = layer(&connection);
        let mut noop = || {};
        maintenance.prune_event_store(&mut noop).unwrap();
        age_mark(&connection);
        let mut appended = false;
        let mut between = || {
            if !appended {
                appended = true;
                insert_event(
                    &connection,
                    "event:late",
                    "t3",
                    "turn-item.updated",
                    &format!("{{\"promptSequence\":{anchor_sequence}}}"),
                    2,
                );
            }
        };
        let result = maintenance.prune_event_store(&mut between).unwrap();
        assert_eq!(result.deleted_event_count, 1);
        let remaining = remaining_ids(&connection, "t3");
        assert!(remaining.contains(&"event:anchor".to_owned()));
        assert!(remaining.contains(&"event:late".to_owned()));
        assert!(!remaining.contains(&"event:old-item".to_owned()));
    }
    #[test]
    fn prunes_imported_legacy_history_and_keeps_unimported_rows() {
        let connection = connection();
        connection
            .execute(
                "INSERT INTO orchestration_v2_legacy_imports (thread_id, transcript_imported_at) VALUES ('legacy-1', '2026-01-01T00:00:00.000Z'), ('legacy-2', NULL)",
                [],
            )
            .unwrap();
        for (stream_id, application_event_version) in [("legacy-1", 1), ("legacy-2", 1), ("v2", 2)]
        {
            insert_event(
                &connection,
                &format!("event:{stream_id}"),
                stream_id,
                "thread.created",
                "{}",
                application_event_version,
            );
        }
        connection
            .execute(
                "INSERT INTO orchestration_command_receipts (command_id, command_type, aggregate_kind, aggregate_id) VALUES ('cmd-1', 'legacy', 'thread', 'legacy-1'), ('cmd-2', 'legacy', 'thread', 'legacy-2')",
                [],
            )
            .unwrap();
        set_projection_metadata(&connection, "thread-projections", 0, 0).unwrap();
        let maintenance = layer(&connection);
        let mut noop = || {};
        let result = maintenance.prune_event_store(&mut noop).unwrap();
        assert_eq!(result.deleted_event_count, 1);
        assert_eq!(result.deleted_receipt_count, 1);
        assert!(!remaining_ids(&connection, "legacy-1").contains(&"event:legacy-1".to_owned()));
        assert!(remaining_ids(&connection, "legacy-2").contains(&"event:legacy-2".to_owned()));
    }

    #[test]
    fn does_not_reread_receipts_an_earlier_pass_found_nothing_to_prune_in() {
        let connection = connection();
        for index in 1..=120 {
            connection
                .execute(
                    "INSERT INTO orchestration_command_receipts (
                       command_id, command_type, aggregate_kind, aggregate_id
                     ) VALUES (?1, 'thread.turn.start', 'thread', 'thread')",
                    params![format!("command-{index}")],
                )
                .unwrap();
        }
        set_projection_metadata(&connection, "thread-projections", 0, 0).unwrap();
        let maintenance = layer(&connection);
        let mut first_pages = 0;
        maintenance
            .prune_event_store(&mut || first_pages += 1)
            .unwrap();
        // One of them belongs to the pass over the events.
        assert_eq!(first_pages, 4);
        let mut second_pages = 0;
        maintenance
            .prune_event_store(&mut || second_pages += 1)
            .unwrap();
        assert_eq!(second_pages, 2);
        let receipt_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM orchestration_command_receipts",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(receipt_count, 120);
    }

    #[test]
    fn prunes_a_legacy_receipt_when_its_thread_is_imported_after_an_earlier_pass() {
        let connection = connection();
        connection
            .execute(
                "INSERT INTO orchestration_v2_legacy_imports (thread_id, transcript_imported_at) VALUES ('legacy-1', NULL)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO orchestration_command_receipts (
                   command_id, command_type, aggregate_kind, aggregate_id
                 ) VALUES ('command:legacy', 'legacy', 'thread', 'legacy-1')",
                [],
            )
            .unwrap();
        set_projection_metadata(&connection, "thread-projections", 0, 0).unwrap();
        let maintenance = layer(&connection);
        let mut noop = || {};
        let first = maintenance.prune_event_store(&mut noop).unwrap();
        assert_eq!(first.deleted_receipt_count, 0);

        connection
            .execute(
                "INSERT INTO orchestration_command_receipts (
                   command_id, command_type, aggregate_kind, aggregate_id
                 ) VALUES ('command:later', 'thread.turn.start', 'thread', 'thread')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE orchestration_v2_legacy_imports SET transcript_imported_at = '2026-01-01T00:00:00.000Z' WHERE thread_id = 'legacy-1'",
                [],
            )
            .unwrap();
        let second = maintenance.prune_event_store(&mut noop).unwrap();
        assert_eq!(second.deleted_receipt_count, 1);
        let remaining: Vec<String> = {
            let mut statement = connection
                .prepare("SELECT command_id FROM orchestration_command_receipts ORDER BY rowid")
                .unwrap();
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        assert_eq!(remaining, vec!["command:later".to_owned()]);
    }
}
