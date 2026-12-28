#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ProjectionStore.ts`: the errors of the store and what
//! its control reads share.

pub mod capture_context;
pub mod contexts;
pub mod rollback_context;
pub mod runtime_recovery;
pub mod single_records;
pub mod turn_start;

use std::error::Error;
use std::fmt;

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

pub use crate::projection_apply::ProjectionStoreApplyEventError;
use crate::projection_run_payloads::{ProjectionPayload, decode_half_emoji};
use crate::thread_payload::app_thread;
use crate::turn_item_payload::{Fail, TurnItemPayload};

const SAVEPOINT: &str = "ortres_control_read";

#[derive(Debug)]
pub struct ProjectionStoreSetupError {
    pub cause: Option<rusqlite::Error>,
}

impl fmt::Display for ProjectionStoreSetupError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Failed to initialize orchestration projection store.")
    }
}

impl Error for ProjectionStoreSetupError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionStoreThreadNotFoundError {
    pub thread_id: String,
}

impl fmt::Display for ProjectionStoreThreadNotFoundError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "No orchestration projection exists for thread {}.",
            self.thread_id
        )
    }
}

impl Error for ProjectionStoreThreadNotFoundError {}

#[derive(Debug)]
pub enum ReadCause {
    Sql(rusqlite::Error),
    /// A stored row Node's decode refuses.
    Rejected,
    /// A stored row, or an order of rows, that this port cannot read, though Node may.
    HandBack,
}

impl fmt::Display for ReadCause {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sql(cause) => cause.fmt(formatter),
            Self::Rejected => formatter.write_str("A stored payload is invalid."),
            Self::HandBack => formatter.write_str("A stored payload is not covered by this port."),
        }
    }
}

#[derive(Debug)]
pub struct ProjectionStoreReadError {
    pub thread_id: String,
    pub cause: ReadCause,
}

impl fmt::Display for ProjectionStoreReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to read orchestration projection for thread {}.",
            self.thread_id
        )
    }
}

impl Error for ProjectionStoreReadError {}

/// What a control read fails with.
#[derive(Debug)]
pub enum ControlReadError {
    ThreadNotFound(ProjectionStoreThreadNotFoundError),
    Read(ProjectionStoreReadError),
}

impl ControlReadError {
    pub fn thread_not_found(thread_id: &str) -> Self {
        Self::ThreadNotFound(ProjectionStoreThreadNotFoundError {
            thread_id: thread_id.to_owned(),
        })
    }

    pub fn read(thread_id: &str, cause: ReadCause) -> Self {
        Self::Read(ProjectionStoreReadError {
            thread_id: thread_id.to_owned(),
            cause,
        })
    }
}

impl fmt::Display for ControlReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ThreadNotFound(error) => error.fmt(formatter),
            Self::Read(error) => error.fmt(formatter),
        }
    }
}

impl Error for ControlReadError {}

#[derive(Debug)]
pub enum ProjectionStoreV2Error {
    Setup(ProjectionStoreSetupError),
    ApplyEvent(ProjectionStoreApplyEventError),
    ThreadNotFound(ProjectionStoreThreadNotFoundError),
    Read(ProjectionStoreReadError),
}

impl From<ControlReadError> for ProjectionStoreV2Error {
    fn from(error: ControlReadError) -> Self {
        match error {
            ControlReadError::ThreadNotFound(error) => Self::ThreadNotFound(error),
            ControlReadError::Read(error) => Self::Read(error),
        }
    }
}

impl fmt::Display for ProjectionStoreV2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Setup(error) => error.fmt(formatter),
            Self::ApplyEvent(error) => error.fmt(formatter),
            Self::ThreadNotFound(error) => error.fmt(formatter),
            Self::Read(error) => error.fmt(formatter),
        }
    }
}

impl Error for ProjectionStoreV2Error {}

/// `controlReadError`, for a failed statement.
pub fn control_read_error(thread_id: &str) -> impl Fn(rusqlite::Error) -> ControlReadError + '_ {
    move |cause| ControlReadError::read(thread_id, ReadCause::Sql(cause))
}

impl From<TurnItemPayload> for ProjectionPayload {
    fn from(payload: TurnItemPayload) -> Self {
        match payload {
            TurnItemPayload::Item(item) => Self::Row(item),
            TurnItemPayload::ByValue(item) => Self::ByValue(item),
            TurnItemPayload::Rejected => Self::Rejected,
            TurnItemPayload::HandBack => Self::HandBack,
        }
    }
}

/// `decodeThreadPayload`, as the other rows of a thread decode.
pub fn decode_thread_row(payload_json: &str) -> ProjectionPayload {
    match serde_json::from_str(payload_json) {
        Ok(parsed) => {
            app_thread(&parsed).map_or(ProjectionPayload::Rejected, ProjectionPayload::Row)
        }
        Err(_) => decode_half_emoji(payload_json, |parsed| {
            app_thread(parsed).ok_or(Fail::Reject)
        }),
    }
}

/// `decodeRows`. A caller of a control read decides by the values, so it takes rows by value. A
/// rejected row wins over one to hand back, since Node fails on it either way.
pub fn decode_rows<P: Into<ProjectionPayload>>(
    thread_id: &str,
    rows: &[impl AsRef<str>],
    decode: impl Fn(&str) -> P,
) -> Result<Vec<Value>, ControlReadError> {
    let mut decoded = Vec::with_capacity(rows.len());
    let mut handed_back = false;
    for row in rows {
        match decode(row.as_ref()).into() {
            ProjectionPayload::Row(value) | ProjectionPayload::ByValue(value) => {
                decoded.push(value);
            }
            ProjectionPayload::Rejected => {
                return Err(ControlReadError::read(thread_id, ReadCause::Rejected));
            }
            ProjectionPayload::HandBack => handed_back = true,
        }
    }
    if handed_back {
        return Err(ControlReadError::read(thread_id, ReadCause::HandBack));
    }
    Ok(decoded)
}

pub fn require_thread(connection: &Connection, thread_id: &str) -> Result<(), ControlReadError> {
    connection
        .prepare_cached(
            "SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id = ?1 LIMIT 1",
        )
        .and_then(|mut statement| statement.query_row([thread_id], |_| Ok(())).optional())
        .map_err(control_read_error(thread_id))?
        .ok_or_else(|| ControlReadError::thread_not_found(thread_id))
}

/// Ends the savepoint when the read unwinds too, so the connection stays usable.
pub(crate) struct ReadSavepoint<'a>(&'a Connection);

impl<'a> ReadSavepoint<'a> {
    pub(crate) fn open(connection: &'a Connection) -> rusqlite::Result<Self> {
        connection.execute_batch(&format!("SAVEPOINT {SAVEPOINT}"))?;
        Ok(Self(connection))
    }
}

impl Drop for ReadSavepoint<'_> {
    fn drop(&mut self) {
        // A read leaves nothing to commit, so a failed release loses nothing.
        let _ = self.0.execute_batch(&format!("RELEASE {SAVEPOINT}"));
    }
}

/// `sql.withTransaction` around a read of one thread: every statement sees the same database
/// state. It also nests inside a transaction the caller already holds.
pub fn in_read_transaction<T>(
    connection: &Connection,
    thread_id: &str,
    read: impl FnOnce(&Connection) -> Result<T, ControlReadError>,
) -> Result<T, ControlReadError> {
    let _savepoint = ReadSavepoint::open(connection).map_err(control_read_error(thread_id))?;
    read(connection)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::projection_run_payloads::decode_plan_payload;
    use crate::turn_item_payload::decode_turn_item_payload;

    const PLAN: &str = r#"{"id":"plan-1","threadId":"t","runId":null,"nodeId":"node-1","kind":"proposed_plan","status":"active","markdown":"Do it"}"#;

    fn open() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        create(&connection);
        connection
    }

    fn create(connection: &Connection) {
        connection
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY);
                 INSERT INTO orchestration_v2_projection_threads VALUES ('t');",
            )
            .unwrap();
    }

    fn count(connection: &Connection) -> i64 {
        connection
            .query_row(
                "SELECT count(*) FROM orchestration_v2_projection_threads",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn requires_a_stored_thread() {
        let connection = open();
        require_thread(&connection, "t").unwrap();
        let error = require_thread(&connection, "gone").unwrap_err();
        assert!(
            matches!(&error, ControlReadError::ThreadNotFound(error) if error.thread_id == "gone")
        );
        assert_eq!(
            error.to_string(),
            "No orchestration projection exists for thread gone."
        );
        assert!(matches!(
            ProjectionStoreV2Error::from(error),
            ProjectionStoreV2Error::ThreadNotFound(_)
        ));
        connection
            .execute_batch("DROP TABLE orchestration_v2_projection_threads")
            .unwrap();
        let error = require_thread(&connection, "t").unwrap_err();
        assert!(matches!(
            &error,
            ControlReadError::Read(error) if matches!(error.cause, ReadCause::Sql(_))
        ));
        assert_eq!(
            error.to_string(),
            "Failed to read orchestration projection for thread t."
        );
    }

    fn cause(result: Result<Vec<Value>, ControlReadError>) -> ReadCause {
        match result {
            Err(ControlReadError::Read(error)) => {
                assert_eq!(error.thread_id, "t");
                error.cause
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn decodes_good_rows_in_order() {
        let other = PLAN.replace("plan-1", "plan-2");
        let rows = decode_rows("t", &[PLAN, &other], decode_plan_payload).unwrap();
        let ids: Vec<_> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["plan-1", "plan-2"]);
        assert_eq!(
            decode_rows("t", &[] as &[&str], decode_plan_payload).unwrap(),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn fails_on_a_bad_json_row() {
        assert!(matches!(
            cause(decode_rows("t", &[PLAN, "{}"], decode_plan_payload)),
            ReadCause::Rejected
        ));
        assert!(matches!(
            cause(decode_rows("t", &[PLAN, "{"], decode_plan_payload)),
            ReadCause::HandBack
        ));
        assert!(matches!(
            cause(decode_rows("t", &["{", "{}"], decode_plan_payload)),
            ReadCause::Rejected
        ));
        assert!(matches!(
            cause(decode_rows("t", &["{}"], decode_turn_item_payload)),
            ReadCause::Rejected
        ));
        assert!(matches!(
            cause(decode_rows("t", &["{}"], decode_thread_row)),
            ReadCause::Rejected
        ));
        assert!(matches!(
            cause(decode_rows("t", &["{"], decode_thread_row)),
            ReadCause::HandBack
        ));
    }

    #[test]
    fn takes_what_serde_json_cannot_write_as_node_does() {
        let cut = PLAN.replace("Do it", r"Do \ud83d");
        let rows = decode_rows("t", &[&cut], decode_plan_payload).unwrap();
        assert_eq!(rows[0]["markdown"], "Do \u{fffd}");
        assert!(matches!(
            decode_plan_payload(&cut),
            ProjectionPayload::ByValue(_)
        ));
    }

    #[test]
    fn reads_one_database_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite");
        let reader = Connection::open(&path).unwrap();
        reader.pragma_update(None, "journal_mode", "WAL").unwrap();
        create(&reader);
        let writer = Connection::open(&path).unwrap();
        let counts = in_read_transaction(&reader, "t", |connection| {
            let before = count(connection);
            writer
                .execute(
                    "INSERT INTO orchestration_v2_projection_threads VALUES ('later')",
                    [],
                )
                .unwrap();
            Ok((before, count(connection)))
        })
        .unwrap();
        assert_eq!(counts, (1, 1));
        assert_eq!(count(&reader), 2);
    }

    #[test]
    fn a_failed_read_leaves_the_callers_transaction_open() {
        let connection = open();
        let transaction = connection.unchecked_transaction().unwrap();
        in_read_transaction(&connection, "gone", |connection| {
            require_thread(connection, "gone")
        })
        .unwrap_err();
        assert!(!connection.is_autocommit());
        transaction.commit().unwrap();
        in_read_transaction(&connection, "gone", |connection| {
            require_thread(connection, "gone")
        })
        .unwrap_err();
        assert!(connection.is_autocommit());
    }
}
