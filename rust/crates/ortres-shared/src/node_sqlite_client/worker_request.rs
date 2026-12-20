#![allow(dead_code)]

//! Port of `packages/shared/src/nodeSqliteClient.ts` lines 315–640.

use std::time::Duration;

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerRequest {
    pub sql: String,
    pub params: Vec<Value>,
    pub cached: bool,
    pub values: bool,
    pub raw: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkerFailure {
    pub message: String,
    pub code: Option<Value>,
    pub errcode: Option<Value>,
    pub errstr: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum WorkerStartup {
    Ready,
    Unavailable(WorkerFailure),
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum WorkerReply {
    Rows {
        id: f64,
        rows: Vec<Value>,
        more: Option<bool>,
    },
    Error {
        id: f64,
        error: WorkerFailure,
        operation: String,
    },
}

pub const WORKER_FAILURE_MESSAGES: [(&str, &str); 3] = [
    ("open", "Failed to open database"),
    ("prepare", "Failed to prepare statement"),
    ("execute", "Failed to execute statement"),
];

fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn starts_with_word_ci(text: &str, word: &str) -> bool {
    let Some(candidate) = text.as_bytes().get(..word.len()) else {
        return false;
    };
    if !candidate.eq_ignore_ascii_case(word.as_bytes()) {
        return false;
    }
    match text.as_bytes().get(word.len()) {
        None => true,
        Some(byte) => !(byte.is_ascii_alphanumeric() || *byte == b'_'),
    }
}

// Read-transaction cleanup succeeds after worker exit because it can no longer change anything.
/// `endsReadTransaction`: `/^\s*ROLLBACK\b|^\s*COMMIT\b/i`.
pub fn ends_read_transaction(sql: &str) -> bool {
    let rest = sql.trim_start_matches(is_js_space);
    starts_with_word_ci(rest, "ROLLBACK") || starts_with_word_ci(rest, "COMMIT")
}

// WAL readers run concurrently; one worker serialized every read behind the slowest transaction.
pub const READER_POOL_SIZE: usize = 4;
pub const READER_STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
pub const READER_RETRY_DELAY: Duration = Duration::from_secs(1);
pub const READER_RETRY_MAX_DELAY: Duration = Duration::from_secs(60);
// Each worker holds its own V8 isolate (~14 MB); an idle reader stops and the next read restarts it.
pub const READER_IDLE_STOP_MS: u64 = 60_000;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_constants_match_the_ts() {
        assert_eq!(
            WORKER_FAILURE_MESSAGES,
            [
                ("open", "Failed to open database"),
                ("prepare", "Failed to prepare statement"),
                ("execute", "Failed to execute statement"),
            ]
        );
        assert_eq!(READER_POOL_SIZE, 4);
        assert_eq!(READER_STARTUP_TIMEOUT, Duration::from_secs(10));
        assert_eq!(READER_RETRY_DELAY, Duration::from_secs(1));
        assert_eq!(READER_RETRY_MAX_DELAY, Duration::from_secs(60));
        assert_eq!(READER_IDLE_STOP_MS, 60_000);
    }

    #[test]
    fn ends_read_transaction_matches_the_regex_branches() {
        for sql in [
            "ROLLBACK",
            "  rollback;",
            "\n\tCOMMIT",
            "commit",
            "\u{a0}ROLLBACK",
            "COMMIT;",
            "  RoLlBaCk ",
        ] {
            assert!(ends_read_transaction(sql), "{sql:?}");
        }
        for sql in [
            "BEGIN",
            "SELECT 1",
            "ROLLBACKX",
            "COMMITMENT",
            "COMMIT_",
            "/* x */ COMMIT",
            "COM",
            "SAVEPOINT effect_sql_1",
            "",
        ] {
            assert!(!ends_read_transaction(sql), "{sql:?}");
        }
    }

    #[test]
    fn worker_message_shapes_hold_the_ts_fields() {
        let request = WorkerRequest {
            sql: "SELECT 1".to_string(),
            params: vec![json!(1)],
            cached: true,
            values: false,
            raw: false,
        };
        assert_eq!(request.params.len(), 1);
        let failure = WorkerFailure {
            message: "boom".to_string(),
            code: Some(json!("ERR_SQLITE_NOT_WAL")),
            errcode: None,
            errstr: None,
        };
        assert_eq!(WorkerStartup::Ready, WorkerStartup::Ready);
        assert_eq!(
            WorkerStartup::Unavailable(failure.clone()),
            WorkerStartup::Unavailable(failure.clone())
        );
        let reply = WorkerReply::Error {
            id: 1.0,
            error: failure,
            operation: "execute".to_string(),
        };
        assert!(matches!(reply, WorkerReply::Error { .. }));
        let rows = WorkerReply::Rows {
            id: 2.0,
            rows: vec![json!([1])],
            more: Some(true),
        };
        assert!(matches!(
            rows,
            WorkerReply::Rows {
                more: Some(true),
                ..
            }
        ));
    }
}
