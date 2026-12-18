#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/TurnItemPositionStore.ts`: turn item positions in the
//! `orchestration_v2_turn_item_positions` table, allocated once per `(thread_id, turn_item_id)`.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnItemPositionStoreError {
    pub thread_id: String,
    pub turn_item_id: String,
    pub cause: Option<String>,
}

impl fmt::Display for TurnItemPositionStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TurnItemPositionStoreError")
    }
}

impl std::error::Error for TurnItemPositionStoreError {}

/// `Schema.is(TurnItemPositionStoreError)`: a typed guard in Rust.
pub fn is_turn_item_position_store_error(_error: &TurnItemPositionStoreError) -> bool {
    true
}

fn store_error(
    thread_id: &str,
    turn_item_id: &str,
    cause: impl ToString,
) -> TurnItemPositionStoreError {
    TurnItemPositionStoreError {
        thread_id: thread_id.to_owned(),
        turn_item_id: turn_item_id.to_owned(),
        cause: Some(cause.to_string()),
    }
}

/// `TurnItemPositionStoreV2Shape`.
pub trait TurnItemPositionStoreV2Shape {
    /// A `placement` of `Some("run_start")` takes the run's unused first slot; `None` appends.
    fn allocate(
        &self,
        thread_id: &str,
        turn_item_id: &str,
        run_id: Option<&str>,
        run_ordinal: Option<i64>,
        placement: Option<&str>,
        keep_existing: bool,
    ) -> Result<i64, TurnItemPositionStoreError>;

    fn normalize(
        &self,
        item: &Value,
        run_ordinal: Option<i64>,
    ) -> Result<Value, TurnItemPositionStoreError>;
}

/// `TurnItemPositionStoreV2` (a `Context.Service` in TypeScript, passed in explicitly here).
#[derive(Clone)]
pub struct TurnItemPositionStoreV2 {
    connection: Arc<Mutex<Connection>>,
}

fn lock_connection(connection: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    match connection.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn existing_ordinal(
    connection: &Connection,
    thread_id: &str,
    turn_item_id: &str,
) -> Result<Option<i64>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT ordinal
             FROM orchestration_v2_turn_item_positions
             WHERE thread_id = ?1 AND turn_item_id = ?2
             LIMIT 1",
            params![thread_id, turn_item_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()
}

fn run_ordinal_for(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
) -> Result<Option<i64>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT ordinal
             FROM orchestration_v2_projection_runs
             WHERE thread_id = ?1 AND run_id = ?2
             LIMIT 1",
            params![thread_id, run_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()
}

fn allocate_on(
    connection: &Connection,
    thread_id: &str,
    turn_item_id: &str,
    run_id: Option<&str>,
    supplied_run_ordinal: Option<i64>,
    placement: Option<&str>,
    keep_existing: bool,
) -> Result<Option<i64>, rusqlite::Error> {
    let existing = existing_ordinal(connection, thread_id, turn_item_id)?;
    let run_rows = match (run_id, supplied_run_ordinal) {
        (Some(run_id), None) => run_ordinal_for(connection, thread_id, run_id)?,
        _ => None,
    };
    let run_ordinal = match supplied_run_ordinal {
        Some(ordinal) => Some(ordinal),
        None => run_rows,
    };
    let lower_bound = match run_ordinal {
        Some(ordinal) => ordinal.saturating_mul(1_000_000),
        None => 0,
    };
    let upper_bound = match run_ordinal {
        Some(_) => lower_bound.saturating_add(999_999),
        None => 999_999,
    };
    if let Some(current) = existing {
        // A steer that missed its turn starts the next run; it moves into that run's range.
        if keep_existing
            || run_ordinal.is_none()
            || (current >= lower_bound && current <= upper_bound)
        {
            return Ok(Some(current));
        }
        connection.execute(
            "UPDATE orchestration_v2_turn_item_positions
             SET ordinal = (
               SELECT COALESCE(MAX(ordinal), ?3) + 1
               FROM orchestration_v2_turn_item_positions
               WHERE thread_id = ?1
                 AND ordinal >= ?3
                 AND ordinal <= ?4
             )
             WHERE thread_id = ?1 AND turn_item_id = ?2",
            params![thread_id, turn_item_id, lower_bound, upper_bound],
        )?;
    } else if placement == Some("run_start") {
        connection.execute(
            "INSERT INTO orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal)
             SELECT
               ?1,
               ?2,
               CASE WHEN COALESCE(MIN(ordinal), ?4) > ?3 THEN ?3 ELSE MAX(ordinal) + 1 END
             FROM orchestration_v2_turn_item_positions
             WHERE thread_id = ?1
               AND ordinal >= ?3
               AND ordinal <= ?4
             ON CONFLICT(thread_id, turn_item_id) DO NOTHING",
            params![thread_id, turn_item_id, lower_bound, upper_bound],
        )?;
    } else {
        connection.execute(
            "INSERT INTO orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal)
             SELECT
               ?1,
               ?2,
               COALESCE(MAX(ordinal), ?3) + 1
             FROM orchestration_v2_turn_item_positions
             WHERE thread_id = ?1
               AND ordinal >= ?3
               AND ordinal <= ?4
             ON CONFLICT(thread_id, turn_item_id) DO NOTHING",
            params![thread_id, turn_item_id, lower_bound, upper_bound],
        )?;
    }
    existing_ordinal(connection, thread_id, turn_item_id)
}

impl TurnItemPositionStoreV2Shape for TurnItemPositionStoreV2 {
    fn allocate(
        &self,
        thread_id: &str,
        turn_item_id: &str,
        run_id: Option<&str>,
        run_ordinal: Option<i64>,
        placement: Option<&str>,
        keep_existing: bool,
    ) -> Result<i64, TurnItemPositionStoreError> {
        let connection = lock_connection(&self.connection);
        let ordinal = allocate_on(
            &connection,
            thread_id,
            turn_item_id,
            run_id,
            run_ordinal,
            placement,
            keep_existing,
        )
        .map_err(|error| store_error(thread_id, turn_item_id, error))?;
        match ordinal {
            Some(ordinal) => Ok(ordinal),
            None => Err(TurnItemPositionStoreError {
                thread_id: thread_id.to_owned(),
                turn_item_id: turn_item_id.to_owned(),
                cause: Some("Position allocation returned no row.".to_owned()),
            }),
        }
    }

    fn normalize(
        &self,
        item: &Value,
        run_ordinal: Option<i64>,
    ) -> Result<Value, TurnItemPositionStoreError> {
        let thread_id = item.get("threadId").and_then(Value::as_str).unwrap_or("");
        let turn_item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
        let run_id = match item.get("runId") {
            Some(Value::String(run_id)) => Some(run_id.as_str()),
            _ => None,
        };
        // Queued steers keep their submission order until their run starts (see Orchestrator).
        let keep_existing = item.get("status").and_then(Value::as_str) == Some("pending");
        let ordinal = self
            .allocate(
                thread_id,
                turn_item_id,
                run_id,
                run_ordinal,
                None,
                keep_existing,
            )
            .map_err(|error| match is_turn_item_position_store_error(&error) {
                true => error,
                false => store_error(thread_id, turn_item_id, error),
            })?;
        if item.get("ordinal").and_then(Value::as_i64) == Some(ordinal) {
            return Ok(item.clone());
        }
        let mut object = match item.as_object() {
            Some(object) => object.clone(),
            None => Map::new(),
        };
        object.insert("ordinal".to_owned(), Value::from(ordinal));
        Ok(Value::Object(object))
    }
}

/// `layer`: builds the store over an existing connection handle.
pub fn layer(connection: Arc<Mutex<Connection>>) -> TurnItemPositionStoreV2 {
    TurnItemPositionStoreV2 { connection }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const SCHEMA: &str = "
        CREATE TABLE orchestration_v2_turn_item_positions (
          thread_id TEXT NOT NULL,
          turn_item_id TEXT NOT NULL,
          ordinal INTEGER NOT NULL,
          PRIMARY KEY (thread_id, turn_item_id)
        );
        CREATE TABLE orchestration_v2_projection_runs (
          thread_id TEXT NOT NULL,
          run_id TEXT NOT NULL,
          ordinal INTEGER NOT NULL
        );
    ";

    type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

    fn store() -> Result<(TurnItemPositionStoreV2, Arc<Mutex<Connection>>), rusqlite::Error> {
        let connection = Arc::new(Mutex::new(Connection::open_in_memory()?));
        {
            let locked = lock_connection(&connection);
            locked.execute_batch(SCHEMA)?;
        }
        Ok((layer(Arc::clone(&connection)), connection))
    }

    #[test]
    fn reuses_an_items_position_without_attempting_another_allocation_insert() -> TestResult {
        let (positions, connection) = store()?;
        let first = positions.allocate(
            "thread:position-reuse",
            "item:streaming",
            None,
            None,
            None,
            false,
        )?;
        assert_eq!(first, 1);

        // BEFORE INSERT runs even when ON CONFLICT would discard the allocation.
        {
            let locked = lock_connection(&connection);
            locked.execute_batch(
                "CREATE TEMP TRIGGER reject_redundant_position_insert
                 BEFORE INSERT ON orchestration_v2_turn_item_positions
                 WHEN EXISTS (
                   SELECT 1 FROM orchestration_v2_turn_item_positions
                   WHERE thread_id = NEW.thread_id AND turn_item_id = NEW.turn_item_id
                 )
                 BEGIN
                   SELECT RAISE(ABORT, 'Existing item positions must be reused');
                 END",
            )?;
        }

        let next = positions.allocate(
            "thread:position-reuse",
            "item:next",
            None,
            None,
            None,
            false,
        )?;
        assert_eq!(next, first + 1);
        assert_eq!(
            positions.allocate(
                "thread:position-reuse",
                "item:streaming",
                None,
                None,
                None,
                false
            )?,
            first
        );
        assert_eq!(
            positions.allocate(
                "thread:position-reuse",
                "item:streaming",
                Some("run:moved"),
                Some(2),
                None,
                false
            )?,
            2_000_001
        );
        assert_eq!(
            positions.allocate("thread:other", "item:streaming", None, None, None, false)?,
            1
        );
        Ok(())
    }

    #[test]
    fn places_a_run_start_item_ahead_of_the_runs_items_then_appends_once_taken() -> TestResult {
        let (positions, _connection) = store()?;
        let thread_id = "thread:run-start";
        let allocate = |id: &str, placement: Option<&str>| {
            positions.allocate(thread_id, id, Some("run:2"), Some(2), placement, false)
        };
        let message = allocate("item:message", None)?;
        let recovery = allocate("item:recovery", Some("run_start"))?;
        assert!(recovery < message);
        assert!(recovery > 1_999_999);
        assert_eq!(
            allocate("item:retry-recovery", Some("run_start"))?,
            message + 1
        );
        assert_eq!(allocate("item:reply", None)?, message + 2);
        Ok(())
    }
}
