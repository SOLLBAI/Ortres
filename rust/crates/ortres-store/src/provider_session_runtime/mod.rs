#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/persistence/ProviderSessionRuntime.ts`.

use ortres_shared::js_text::js_trim;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::errors::{
    PersistenceDecodeError, PersistenceErrorCorrelation, PersistenceSqlError,
    ProviderSessionRuntimeRepositoryError, to_persistence_sql_error,
};

const RUNTIME_MODES: [&str; 4] = [
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];
const PROVIDER_SESSION_RUNTIME_STATUSES: [&str; 4] = ["starting", "running", "stopped", "error"];

/// `ProviderSessionRuntime`. `resumeCursor` and `runtimePayload` are any JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSessionRuntime {
    pub thread_id: String,
    pub provider_name: String,
    pub provider_instance_id: Option<String>,
    pub adapter_key: String,
    pub runtime_mode: String,
    pub status: String,
    pub last_seen_at: String,
    pub resume_cursor: Option<Value>,
    pub runtime_payload: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetProviderSessionRuntimeInput {
    pub thread_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteProviderSessionRuntimeInput {
    pub thread_id: String,
}

/// `AgentSessionImportSource`; an `inode` is a decimal string, or a number in older records.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionImportSource {
    pub provider: String,
    pub provider_instance_id: String,
    pub provider_session_id: String,
    pub file_path: String,
    pub size: u64,
    pub mtime_ms: Option<f64>,
    pub device: f64,
    pub inode: Option<Value>,
    pub birthtime_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordImportedTranscriptInput {
    pub thread_id: String,
    pub source: AgentSessionImportSource,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OnConflict {
    #[default]
    Update,
    Ignore,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderSessionRuntimeUpsertOptions {
    pub on_conflict: OnConflict,
}

/// A row `list` leaves out because it does not decode
/// (the `provider.session.runtime.row-skipped` warning).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRuntimeRow {
    pub thread_id: String,
    pub error: String,
}

fn issue(tag: &str) -> Value {
    json!({ "_tag": tag })
}

fn wrapped(tag: &str, inner: Value) -> Value {
    json!({ "_tag": tag, "issue": inner })
}

/// The schema error of one struct field.
fn field_error(field: &str, inner: Value) -> Value {
    json!({ "issue": {
        "_tag": "Composite",
        "issues": [{ "_tag": "Pointer", "path": [field], "issue": inner }],
    } })
}

fn any_of(issues: Vec<Value>) -> Value {
    json!({ "_tag": "AnyOf", "issues": issues })
}

fn failed_check() -> Value {
    json!({ "_tag": "Composite", "issues": [wrapped("Filter", issue("InvalidValue"))] })
}

/// A decoded `TrimmedNonEmptyString`.
fn trimmed(value: &str) -> Result<String, Value> {
    match js_trim(value) {
        "" => Err(failed_check()),
        text => Ok(text.to_owned()),
    }
}

/// An encoded `TrimmedNonEmptyString`.
fn encode_trimmed(value: &str) -> Result<String, Value> {
    trimmed(value).map_err(|inner| wrapped("Encoding", inner))
}

/// An encoded `ProviderInstanceId`: the checks see it before it is trimmed.
fn encode_provider_instance_id(value: &str) -> Result<String, Value> {
    provider_instance_id(value)
        .and_then(|id| {
            if id == value {
                Ok(id)
            } else {
                Err(failed_check())
            }
        })
        .map_err(|inner| wrapped("Encoding", inner))
}

/// A decoded `ProviderInstanceId`.
fn provider_instance_id(value: &str) -> Result<String, Value> {
    let text = trimmed(value)?;
    let mut characters = text.chars();
    let matches = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && characters
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'));
    if matches && text.len() <= 64 {
        Ok(text)
    } else {
        Err(failed_check())
    }
}

fn correlation(thread_id: &str) -> Option<PersistenceErrorCorrelation> {
    Some(PersistenceErrorCorrelation {
        session_id: None,
        current_session_id: None,
        pairing_link_id: None,
        thread_id: Some(thread_id.to_owned()),
    })
}

fn sql_error(
    operation: &str,
    correlation: Option<PersistenceErrorCorrelation>,
    cause: &rusqlite::Error,
) -> PersistenceSqlError {
    let cause = match cause {
        rusqlite::Error::SqliteFailure(error, message) => json!({
            "message": message,
            "errcode": error.extended_code.get(),
            "errstr": rusqlite::ffi::code_to_str(error.extended_code.get()),
        }),
        other => json!({ "message": other.to_string() }),
    };
    PersistenceSqlError {
        detail: None,
        correlation,
        ..to_persistence_sql_error(operation)(cause)
    }
}

/// A raw row; a column that is not text fails its schema when the row is decoded.
struct RuntimeDbRow {
    thread_id: String,
    provider_name: Value,
    provider_instance_id: Value,
    adapter_key: Value,
    runtime_mode: Value,
    status: Value,
    last_seen_at: Value,
    resume_cursor: Value,
    runtime_payload: Value,
}

fn column(row: &Row<'_>, index: usize) -> rusqlite::Result<Value> {
    Ok(match row.get_ref(index)? {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(value) => value.into(),
        ValueRef::Real(value) => value.into(),
        ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned().into(),
        // Node reads a blob as bytes, which no column schema accepts.
        ValueRef::Blob(_) => json!({}),
    })
}

fn raw_row(row: &Row<'_>) -> rusqlite::Result<RuntimeDbRow> {
    Ok(RuntimeDbRow {
        thread_id: row.get(0)?,
        provider_name: column(row, 1)?,
        provider_instance_id: column(row, 2)?,
        adapter_key: column(row, 3)?,
        runtime_mode: column(row, 4)?,
        status: column(row, 5)?,
        last_seen_at: column(row, 6)?,
        resume_cursor: column(row, 7)?,
        runtime_payload: column(row, 8)?,
    })
}

fn string_field(field: &str, value: &Value) -> Result<String, Value> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| field_error(field, issue("InvalidType")))
}

fn literal_field(field: &str, value: &Value, literals: &[&str]) -> Result<String, Value> {
    value
        .as_str()
        .filter(|value| literals.contains(value))
        .map(str::to_owned)
        .ok_or_else(|| field_error(field, any_of(Vec::new())))
}

fn json_field(field: &str, value: &Value) -> Result<Option<Value>, Value> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => match serde_json::from_str(text) {
            Ok(Value::Null) => Ok(None),
            Ok(value) => Ok(Some(value)),
            Err(_) => Err(field_error(
                field,
                any_of(vec![wrapped("Encoding", issue("InvalidValue"))]),
            )),
        },
        _ => Err(field_error(field, any_of(Vec::new()))),
    }
}

/// `decodeRuntimeRow`.
fn decode_runtime_row(row: &RuntimeDbRow) -> Result<ProviderSessionRuntime, Value> {
    Ok(ProviderSessionRuntime {
        thread_id: trimmed(&row.thread_id).map_err(|inner| field_error("threadId", inner))?,
        provider_name: string_field("providerName", &row.provider_name)?,
        provider_instance_id: match &row.provider_instance_id {
            Value::Null => None,
            Value::String(id) => Some(
                provider_instance_id(id)
                    .map_err(|inner| field_error("providerInstanceId", any_of(vec![inner])))?,
            ),
            _ => return Err(field_error("providerInstanceId", any_of(Vec::new()))),
        },
        adapter_key: string_field("adapterKey", &row.adapter_key)?,
        runtime_mode: literal_field("runtimeMode", &row.runtime_mode, &RUNTIME_MODES)?,
        status: literal_field("status", &row.status, &PROVIDER_SESSION_RUNTIME_STATUSES)?,
        last_seen_at: string_field("lastSeenAt", &row.last_seen_at)?,
        resume_cursor: json_field("resumeCursor", &row.resume_cursor)?,
        runtime_payload: json_field("runtimePayload", &row.runtime_payload)?,
    })
}

/// `NullOr(fromJsonString(Unknown))` encodes null as the JSON text `null`, not as SQL NULL.
fn json_text(value: &Option<Value>) -> String {
    value
        .as_ref()
        .map_or_else(|| "null".to_owned(), Value::to_string)
}

/// The runtime as its request schema encodes it, with the two JSON columns as text.
fn encode_runtime(
    runtime: &ProviderSessionRuntime,
) -> Result<(ProviderSessionRuntime, String, String), Value> {
    let literal = |field: &str, value: &str, literals: &[&str]| {
        if literals.contains(&value) {
            Ok(())
        } else {
            Err(field_error(field, any_of(Vec::new())))
        }
    };
    let mut encoded = runtime.clone();
    encoded.thread_id =
        encode_trimmed(&runtime.thread_id).map_err(|inner| field_error("threadId", inner))?;
    encoded.provider_instance_id = runtime
        .provider_instance_id
        .as_deref()
        .map(encode_provider_instance_id)
        .transpose()
        .map_err(|inner| field_error("providerInstanceId", any_of(vec![inner])))?;
    literal("runtimeMode", &runtime.runtime_mode, &RUNTIME_MODES)?;
    literal(
        "status",
        &runtime.status,
        &PROVIDER_SESSION_RUNTIME_STATUSES,
    )?;
    let resume_cursor = json_text(&runtime.resume_cursor);
    let runtime_payload = json_text(&runtime.runtime_payload);
    Ok((encoded, resume_cursor, runtime_payload))
}

fn encode_source(source: &AgentSessionImportSource) -> Result<String, Value> {
    let nested = |field: &str, inner: Value| {
        field_error(
            "source",
            wrapped(
                "Encoding",
                json!({
                    "_tag": "Composite",
                    "issues": [{ "_tag": "Pointer", "path": [field], "issue": inner }],
                }),
            ),
        )
    };
    let mut encoded = source.clone();
    if !["claudeAgent", "codex", "pi"].contains(&source.provider.as_str()) {
        return Err(nested("provider", any_of(Vec::new())));
    }
    encoded.provider_instance_id = encode_provider_instance_id(&source.provider_instance_id)
        .map_err(|inner| nested("providerInstanceId", inner))?;
    encoded.provider_session_id = encode_trimmed(&source.provider_session_id)
        .map_err(|inner| nested("providerSessionId", inner))?;
    encoded.file_path =
        encode_trimmed(&source.file_path).map_err(|inner| nested("filePath", inner))?;
    if !matches!(
        source.inode,
        None | Some(Value::Null | Value::String(_) | Value::Number(_))
    ) {
        return Err(nested("inode", any_of(Vec::new())));
    }
    serde_json::to_string(&encoded).map_err(|_| nested("source", issue("InvalidValue")))
}

const INSERT_RUNTIME_ROW: &str = "
    INSERT INTO provider_session_runtime (
      thread_id,
      provider_name,
      provider_instance_id,
      adapter_key,
      runtime_mode,
      status,
      last_seen_at,
      resume_cursor_json,
      runtime_payload_json
    )
    VALUES (
      ?1,
      ?2,
      ?3,
      ?4,
      ?5,
      ?6,
      ?7,
      ?8,
      CASE
        WHEN json_type(?9) = 'object'
        THEN json_remove(?9, '$.importedTranscripts')
        ELSE ?9
      END
    )
";

const ON_CONFLICT_UPDATE: &str = "
    ON CONFLICT (thread_id)
    DO UPDATE SET
      provider_name = excluded.provider_name,
      provider_instance_id = excluded.provider_instance_id,
      adapter_key = excluded.adapter_key,
      runtime_mode = excluded.runtime_mode,
      status = excluded.status,
      last_seen_at = excluded.last_seen_at,
      resume_cursor_json = excluded.resume_cursor_json,
      runtime_payload_json = CASE
        WHEN json_type(
          CASE
            WHEN json_valid(provider_session_runtime.runtime_payload_json)
            THEN provider_session_runtime.runtime_payload_json
            ELSE '{}'
          END,
          '$.importedTranscripts'
        ) IS NOT NULL
        THEN json_set(
          CASE
            WHEN json_type(excluded.runtime_payload_json) = 'object'
            THEN excluded.runtime_payload_json
            ELSE '{}'
          END,
          '$.importedTranscripts',
          json_extract(provider_session_runtime.runtime_payload_json, '$.importedTranscripts')
        )
        ELSE excluded.runtime_payload_json
      END
";

const ON_CONFLICT_DO_NOTHING: &str = "ON CONFLICT (thread_id) DO NOTHING";

const RECORD_IMPORTED_TRANSCRIPT_ROW: &str = "
    WITH current_runtime AS (
      SELECT CASE
        WHEN json_valid(runtime_payload_json) THEN CASE
          WHEN json_type(runtime_payload_json) = 'object' THEN runtime_payload_json
          ELSE '{}'
        END
        ELSE '{}'
      END AS payload
      FROM provider_session_runtime
      WHERE thread_id = ?1
    )
    UPDATE provider_session_runtime
    SET runtime_payload_json = (
      SELECT json_set(
        payload,
        '$.importedTranscripts',
        json((
          SELECT json_group_array(json(value))
          FROM (
            SELECT value
            FROM json_each(CASE
              WHEN json_type(payload, '$.importedTranscripts') = 'array'
              THEN json_extract(payload, '$.importedTranscripts')
              ELSE '[]'
            END)
            WHERE CASE
              WHEN type = 'object' THEN
                json_extract(value, '$.providerInstanceId')
                  IS NOT json_extract(?2, '$.providerInstanceId')
                OR json_extract(value, '$.filePath') IS NOT json_extract(?2, '$.filePath')
              ELSE 0
            END
            UNION ALL
            SELECT ?2 AS value
          )
        ))
      )
      FROM current_runtime
    )
    WHERE thread_id = ?1
";

const SELECT_RUNTIME_ROWS: &str = r#"
    SELECT
      thread_id AS "threadId",
      provider_name AS "providerName",
      provider_instance_id AS "providerInstanceId",
      adapter_key AS "adapterKey",
      runtime_mode AS "runtimeMode",
      status,
      last_seen_at AS "lastSeenAt",
      resume_cursor_json AS "resumeCursor",
      runtime_payload_json AS "runtimePayload"
    FROM provider_session_runtime
"#;

/// `ProviderSessionRuntimeRepository`: the Effect `SqlClient` service is the connection.
pub struct ProviderSessionRuntimeRepository<'a> {
    connection: &'a Connection,
}

/// `make`.
pub fn make(connection: &Connection) -> ProviderSessionRuntimeRepository<'_> {
    ProviderSessionRuntimeRepository { connection }
}

impl ProviderSessionRuntimeRepository<'_> {
    // Runtime payloads may be stale; only record_imported_transcript can change source records.
    pub fn upsert(
        &self,
        runtime: &ProviderSessionRuntime,
        options: ProviderSessionRuntimeUpsertOptions,
    ) -> Result<(), ProviderSessionRuntimeRepositoryError> {
        let (encoded, resume_cursor, runtime_payload) =
            encode_runtime(runtime).map_err(|cause| {
                PersistenceDecodeError::from_schema_error(
                    "ProviderSessionRuntimeRepository.upsert:encodeRequest",
                    cause,
                    correlation(&runtime.thread_id),
                )
            })?;
        let on_conflict = match options.on_conflict {
            OnConflict::Update => ON_CONFLICT_UPDATE,
            OnConflict::Ignore => ON_CONFLICT_DO_NOTHING,
        };
        self.connection
            .execute(
                &format!("{INSERT_RUNTIME_ROW}{on_conflict}"),
                params![
                    encoded.thread_id,
                    encoded.provider_name,
                    encoded.provider_instance_id,
                    encoded.adapter_key,
                    encoded.runtime_mode,
                    encoded.status,
                    encoded.last_seen_at,
                    resume_cursor,
                    runtime_payload,
                ],
            )
            .map_err(|cause| {
                sql_error(
                    "ProviderSessionRuntimeRepository.upsert:query",
                    correlation(&runtime.thread_id),
                    &cause,
                )
            })?;
        Ok(())
    }

    pub fn record_imported_transcript(
        &self,
        input: &RecordImportedTranscriptInput,
    ) -> Result<(), ProviderSessionRuntimeRepositoryError> {
        let encoded = encode_trimmed(&input.thread_id)
            .map_err(|inner| field_error("threadId", inner))
            .and_then(|thread_id| Ok((thread_id, encode_source(&input.source)?)));
        let (thread_id, source) = encoded.map_err(|cause| {
            PersistenceDecodeError::from_schema_error(
                "ProviderSessionRuntimeRepository.recordImportedTranscript:encodeRequest",
                cause,
                correlation(&input.thread_id),
            )
        })?;
        self.connection
            .execute(RECORD_IMPORTED_TRANSCRIPT_ROW, params![thread_id, source])
            .map_err(|cause| {
                sql_error(
                    "ProviderSessionRuntimeRepository.recordImportedTranscript:query",
                    correlation(&input.thread_id),
                    &cause,
                )
            })?;
        Ok(())
    }

    pub fn get_by_thread_id(
        &self,
        input: &GetProviderSessionRuntimeInput,
    ) -> Result<Option<ProviderSessionRuntime>, ProviderSessionRuntimeRepositoryError> {
        let decode_error = |cause: Value| {
            PersistenceDecodeError::from_schema_error(
                "ProviderSessionRuntimeRepository.getByThreadId:decodeRow",
                cause,
                correlation(&input.thread_id),
            )
        };
        let thread_id = encode_trimmed(&input.thread_id)
            .map_err(|inner| decode_error(field_error("threadId", inner)))?;
        let row = self
            .connection
            .query_row(
                &format!("{SELECT_RUNTIME_ROWS} WHERE thread_id = ?1"),
                [thread_id],
                raw_row,
            )
            .optional()
            .map_err(|cause| {
                sql_error(
                    "ProviderSessionRuntimeRepository.getByThreadId:query",
                    correlation(&input.thread_id),
                    &cause,
                )
            })?;
        Ok(row
            .map(|row| decode_runtime_row(&row).map_err(decode_error))
            .transpose()?)
    }

    /// Rows that do not decode are left out, each reported to `on_skipped`.
    pub fn list(
        &self,
        exclude_stopped: bool,
        mut on_skipped: impl FnMut(SkippedRuntimeRow),
    ) -> Result<Vec<ProviderSessionRuntime>, ProviderSessionRuntimeRepositoryError> {
        let filter = if exclude_stopped {
            "WHERE status != 'stopped'"
        } else {
            ""
        };
        let read = || -> rusqlite::Result<Vec<RuntimeDbRow>> {
            self.connection
                .prepare(&format!(
                    "{SELECT_RUNTIME_ROWS} {filter} ORDER BY last_seen_at ASC, thread_id ASC"
                ))?
                .query_map([], raw_row)?
                .collect()
        };
        let rows = read().map_err(|cause| {
            sql_error("ProviderSessionRuntimeRepository.list:query", None, &cause)
        })?;
        let mut runtimes = Vec::with_capacity(rows.len());
        for row in rows {
            match decode_runtime_row(&row) {
                Ok(runtime) => runtimes.push(runtime),
                Err(cause) => on_skipped(SkippedRuntimeRow {
                    error: PersistenceDecodeError::from_schema_error(
                        "ProviderSessionRuntimeRepository.list:decodeRows",
                        cause,
                        correlation(&row.thread_id),
                    )
                    .message(),
                    thread_id: row.thread_id,
                }),
            }
        }
        Ok(runtimes)
    }

    pub fn delete_by_thread_id(
        &self,
        input: &DeleteProviderSessionRuntimeInput,
    ) -> Result<(), ProviderSessionRuntimeRepositoryError> {
        let operation = "ProviderSessionRuntimeRepository.deleteByThreadId:query";
        // An unusable thread id is this operation's SQL error in TypeScript too.
        let thread_id = encode_trimmed(&input.thread_id).map_err(|inner| PersistenceSqlError {
            operation: operation.to_owned(),
            detail: None,
            correlation: correlation(&input.thread_id),
            cause: Some(field_error("threadId", inner)),
        })?;
        self.connection
            .execute(
                "DELETE FROM provider_session_runtime WHERE thread_id = ?1",
                [thread_id],
            )
            .map_err(|cause| sql_error(operation, correlation(&input.thread_id), &cause))?;
        Ok(())
    }
}

/// `layer`.
pub fn layer(connection: &Connection) -> ProviderSessionRuntimeRepository<'_> {
    make(connection)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn database() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE provider_session_runtime (
                  thread_id TEXT PRIMARY KEY,
                  provider_name TEXT NOT NULL,
                  adapter_key TEXT NOT NULL,
                  runtime_mode TEXT NOT NULL DEFAULT 'full-access',
                  status TEXT NOT NULL,
                  last_seen_at TEXT NOT NULL,
                  resume_cursor_json TEXT,
                  runtime_payload_json TEXT,
                  provider_instance_id TEXT
                )",
            )
            .unwrap();
        connection
    }

    fn runtime(thread_id: &str) -> ProviderSessionRuntime {
        ProviderSessionRuntime {
            thread_id: thread_id.to_owned(),
            provider_name: "codex".to_owned(),
            provider_instance_id: None,
            adapter_key: "codex".to_owned(),
            runtime_mode: "full-access".to_owned(),
            status: "running".to_owned(),
            last_seen_at: "2026-06-20T00:00:00.000Z".to_owned(),
            resume_cursor: None,
            runtime_payload: None,
        }
    }

    fn source(file_path: &str, size: u64) -> AgentSessionImportSource {
        AgentSessionImportSource {
            provider: "codex".to_owned(),
            provider_instance_id: "codex".to_owned(),
            provider_session_id: "session".to_owned(),
            file_path: file_path.to_owned(),
            size,
            mtime_ms: None,
            device: 1.0,
            inode: Some(json!("9007199254740993")),
            birthtime_ms: None,
        }
    }

    fn get(
        repository: &ProviderSessionRuntimeRepository<'_>,
        thread_id: &str,
    ) -> Option<ProviderSessionRuntime> {
        repository
            .get_by_thread_id(&GetProviderSessionRuntimeInput {
                thread_id: thread_id.to_owned(),
            })
            .unwrap()
    }

    // RepositoryErrorCorrelation.test.ts
    #[test]
    fn skips_undecodable_rows_and_correlates_sql_failures_by_thread() {
        let connection = database();
        let secret = "runtime-payload-secret-sentinel";
        connection
            .execute(
                "INSERT INTO provider_session_runtime (thread_id, provider_name, adapter_key,
                   runtime_mode, status, last_seen_at, runtime_payload_json)
                 VALUES ('thread-correlation', 'codex', 'codex', 'invalid-runtime-mode', 'running',
                   '2026-06-20T00:00:00.000Z', ?1)",
                [format!("{{\"secret\":\"{secret}\"}}")],
            )
            .unwrap();
        let repository = layer(&connection);
        repository
            .upsert(&runtime("thread-valid"), Default::default())
            .unwrap();
        let mut skipped = Vec::new();
        let listed = repository.list(false, |row| skipped.push(row)).unwrap();
        assert_eq!(listed, [runtime("thread-valid")]);
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].thread_id, "thread-correlation");
        assert!(
            skipped[0]
                .error
                .starts_with("Decode error in ProviderSessionRuntimeRepository.list:decodeRows: ")
        );
        assert!(!skipped[0].error.contains(secret));

        let decode_error = repository
            .get_by_thread_id(&GetProviderSessionRuntimeInput {
                thread_id: "thread-correlation".to_owned(),
            })
            .unwrap_err();
        let decode_error = decode_error
            .downcast_ref::<PersistenceDecodeError>()
            .unwrap();
        assert_eq!(decode_error.correlation, correlation("thread-correlation"));
        assert_eq!(decode_error.issue, "Composite(Pointer(AnyOf()))");

        connection
            .execute_batch("DROP TABLE provider_session_runtime")
            .unwrap();
        let mut failing = runtime("thread-correlation");
        failing.runtime_payload = Some(json!({ "secret": secret }));
        let failure = repository.upsert(&failing, Default::default()).unwrap_err();
        let failure = failure.downcast_ref::<PersistenceSqlError>().unwrap();
        assert_eq!(failure.correlation, correlation("thread-correlation"));
        assert_eq!(
            failure.message(),
            "SQL error in ProviderSessionRuntimeRepository.upsert:query"
        );
    }

    #[test]
    fn upsert_updates_or_ignores_an_existing_row() {
        let connection = database();
        let repository = make(&connection);
        let mut first = runtime("thread");
        first.provider_instance_id = Some("codex_work".to_owned());
        first.resume_cursor = Some(json!({ "threadId": "native" }));
        first.runtime_payload = Some(json!({ "cwd": "/a", "importedTranscripts": [1] }));
        repository.upsert(&first, Default::default()).unwrap();
        // Import records never come in through a runtime payload.
        first.runtime_payload = Some(json!({ "cwd": "/a" }));
        assert_eq!(get(&repository, "thread"), Some(first.clone()));

        let mut second = first.clone();
        second.status = "stopped".to_owned();
        repository
            .upsert(
                &second,
                ProviderSessionRuntimeUpsertOptions {
                    on_conflict: OnConflict::Ignore,
                },
            )
            .unwrap();
        assert_eq!(get(&repository, "thread"), Some(first));
        repository.upsert(&second, Default::default()).unwrap();
        assert_eq!(get(&repository, " thread "), Some(second));
        let cursor: String = connection
            .query_row(
                "SELECT resume_cursor_json FROM provider_session_runtime",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cursor, r#"{"threadId":"native"}"#);
        assert_eq!(repository.list(true, |_| {}).unwrap(), []);
        assert_eq!(repository.list(false, |_| {}).unwrap().len(), 1);

        let delete = DeleteProviderSessionRuntimeInput {
            thread_id: "thread".to_owned(),
        };
        repository.delete_by_thread_id(&delete).unwrap();
        assert_eq!(get(&repository, "thread"), None);
    }

    #[test]
    fn stores_null_json_columns_as_json_text() {
        let connection = database();
        make(&connection)
            .upsert(&runtime("thread"), Default::default())
            .unwrap();
        let columns: (String, String) = connection
            .query_row(
                "SELECT resume_cursor_json, runtime_payload_json FROM provider_session_runtime",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(columns, ("null".to_owned(), "null".to_owned()));
    }

    #[test]
    fn lists_by_last_seen_then_thread() {
        let connection = database();
        let repository = make(&connection);
        for (thread_id, day) in [("b", "21"), ("c", "20"), ("a", "21")] {
            let mut row = runtime(thread_id);
            row.last_seen_at = format!("2026-06-{day}T00:00:00.000Z");
            repository.upsert(&row, Default::default()).unwrap();
        }
        let order: Vec<String> = repository
            .list(false, |_| {})
            .unwrap()
            .into_iter()
            .map(|row| row.thread_id)
            .collect();
        assert_eq!(order, ["c", "a", "b"]);
    }

    #[test]
    fn imported_transcripts_replace_by_instance_and_file_and_survive_upserts() {
        let connection = database();
        let repository = make(&connection);
        repository
            .upsert(&runtime("thread"), Default::default())
            .unwrap();
        for (file_path, size) in [("/a.jsonl", 1), ("/b.jsonl", 2), ("/a.jsonl", 3)] {
            repository
                .record_imported_transcript(&RecordImportedTranscriptInput {
                    thread_id: "thread".to_owned(),
                    source: source(file_path, size),
                })
                .unwrap();
        }
        let expected = json!([source("/b.jsonl", 2), source("/a.jsonl", 3)]);
        let stored = get(&repository, "thread").unwrap().runtime_payload.unwrap();
        assert_eq!(stored["importedTranscripts"], expected);

        let mut stale = runtime("thread");
        stale.runtime_payload = Some(json!({ "cwd": "/b", "importedTranscripts": [] }));
        repository.upsert(&stale, Default::default()).unwrap();
        assert_eq!(
            get(&repository, "thread").unwrap().runtime_payload,
            Some(json!({ "cwd": "/b", "importedTranscripts": expected }))
        );
        stale.runtime_payload = None;
        repository.upsert(&stale, Default::default()).unwrap();
        assert_eq!(
            get(&repository, "thread").unwrap().runtime_payload,
            Some(json!({ "importedTranscripts": expected }))
        );
    }

    #[test]
    fn rejects_values_the_request_schema_does_not_encode() {
        let connection = database();
        let repository = make(&connection);
        for change in [
            |row: &mut ProviderSessionRuntime| row.thread_id = "  ".to_owned(),
            |row: &mut ProviderSessionRuntime| row.runtime_mode = "yolo".to_owned(),
            |row: &mut ProviderSessionRuntime| row.status = "gone".to_owned(),
            |row: &mut ProviderSessionRuntime| {
                row.provider_instance_id = Some("1codex".to_owned());
            },
        ] {
            let mut row = runtime("thread");
            change(&mut row);
            let error = repository.upsert(&row, Default::default()).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<PersistenceDecodeError>()
                    .unwrap()
                    .operation,
                "ProviderSessionRuntimeRepository.upsert:encodeRequest"
            );
        }
        assert!(repository.list(false, |_| {}).unwrap().is_empty());
    }
}
