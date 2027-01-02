#![allow(dead_code)]
//! Port of `apps/server/src/usage/CodexUsageHistory.ts`.
//!
//! The SQL client is passed in explicitly as a `rusqlite::Connection` (owned by
//! the service behind a mutex), matching the other usage readers.

use std::collections::HashMap;
use std::sync::Mutex;

use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value, json};

use crate::list_folders::is_js_space;
use crate::usage_pricing::UsageSpeed;

/// `CodexUsageHistoryReadError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexUsageHistoryReadError {
    pub requested_turn_count: usize,
    pub cause: String,
}

impl CodexUsageHistoryReadError {
    pub fn message(&self) -> &'static str {
        "Could not read historical Codex usage tiers."
    }
}

impl std::fmt::Display for CodexUsageHistoryReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for CodexUsageHistoryReadError {}

/// `CodexUsageHistoryRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CodexUsageHistoryRequest {
    pub session_id: String,
    pub native_turn_id: String,
    pub model: String,
}

const QUERY: &str = "
      WITH matched AS MATERIALIZED (
        SELECT
          attempt.thread_id AS thread_id,
          attempt.run_id AS run_id,
          attempt.attempt_id AS attempt_id,
          json_extract(attempt.payload_json, '$.nativeThreadId') AS native_thread_id,
          json_extract(turn.payload_json, '$.nativeTurnRef.nativeId') AS native_turn_id
        FROM orchestration_v2_projection_provider_turns AS turn
        LEFT JOIN orchestration_v2_projection_run_attempts AS attempt
          ON attempt.attempt_id = turn.run_attempt_id
          AND attempt.thread_id = turn.thread_id
          AND attempt.provider_thread_id = turn.provider_thread_id
        WHERE json_extract(turn.payload_json, '$.nativeTurnRef.driver') = 'codex'
          AND json_extract(turn.payload_json, '$.nativeTurnRef.nativeId') IN (
            SELECT value FROM json_each(?1)
          )
      ),
      matched_streams AS MATERIALIZED (
        SELECT DISTINCT thread_id
        FROM matched
        WHERE thread_id IS NOT NULL
      ),
      first_running_selections AS MATERIALIZED (
        SELECT
          thread_id,
          run_id,
          attempt_id,
          selection_json
        FROM (
          SELECT
            event.stream_id AS thread_id,
            json_extract(event.payload_json, '$.id') AS run_id,
            json_extract(event.payload_json, '$.activeAttemptId') AS attempt_id,
            json_extract(event.payload_json, '$.modelSelection') AS selection_json,
            ROW_NUMBER() OVER (
              PARTITION BY
                event.stream_id,
                json_extract(event.payload_json, '$.id'),
                json_extract(event.payload_json, '$.activeAttemptId')
              ORDER BY event.sequence ASC
            ) AS rn
          FROM matched_streams
          -- Force matched_streams outer so SQLite seeks each matched thread stream via its index.
          CROSS JOIN orchestration_events AS event
          WHERE event.aggregate_kind = 'thread'
            AND event.stream_id = matched_streams.thread_id
            AND event.application_event_version = 2
            AND event.event_type = 'run.updated'
            AND json_extract(event.payload_json, '$.status') = 'running'
            AND json_extract(event.payload_json, '$.activeAttemptId') IN (
              SELECT attempt_id FROM matched WHERE attempt_id IS NOT NULL
            )
        )
        WHERE rn = 1
      )
      SELECT
        matched.native_thread_id,
        matched.native_turn_id,
        first_running_selections.selection_json
      FROM matched
      LEFT JOIN first_running_selections
        ON first_running_selections.thread_id = matched.thread_id
        AND first_running_selections.run_id = matched.run_id
        AND first_running_selections.attempt_id = matched.attempt_id
    ";

struct Row {
    native_thread_id: SqlValue,
    native_turn_id: SqlValue,
    selection_json: SqlValue,
}

/// `encodeTurnIds`.
fn encode_turn_ids(turn_ids: &[String]) -> Result<String, String> {
    serde_json::to_string(turn_ids).map_err(|error| error.to_string())
}

/// `String.prototype.trim`.
fn trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `TrimmedNonEmptyString` decode.
fn trimmed_non_empty(value: &Value) -> Option<String> {
    let trimmed = trim(value.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `ProviderInstanceId`: a trimmed slug of at most 64 characters matching
/// `^[a-zA-Z][a-zA-Z0-9_-]*$`.
fn is_instance_id(value: &Value) -> bool {
    trimmed_non_empty(value).is_some_and(|id| {
        id.len() <= 64
            && id.starts_with(|character: char| character.is_ascii_alphabetic())
            && id.chars().all(|character| {
                character.is_ascii_alphanumeric() || character == '_' || character == '-'
            })
    })
}

/// `ProviderOptionSelections`: `Some(Some(selections))`, `Some(None)` when Node rejects it.
fn option_selections(value: &Value) -> Option<Option<Vec<Value>>> {
    match value {
        Value::Array(items) => {
            let mut selections = Vec::with_capacity(items.len());
            for item in items {
                let id = item.get("id").and_then(trimmed_non_empty);
                let selected = match item.get("value") {
                    Some(Value::Bool(flag)) => Some(json!(flag)),
                    Some(value) => trimmed_non_empty(value).map(Value::from),
                    None => None,
                };
                let (Some(id), Some(selected)) = (id.filter(|_| item.is_object()), selected) else {
                    return Some(None);
                };
                selections.push(json!({ "id": id, "value": selected }));
            }
            Some(Some(selections))
        }
        // `coerceLegacyOptionsObjectToArray`.
        Value::Object(record) => Some(Some(
            record
                .iter()
                .filter_map(|(key, value)| {
                    let id = trim(key);
                    if id.is_empty() {
                        return None;
                    }
                    match value {
                        Value::String(text) => {
                            let text = trim(text);
                            (!text.is_empty()).then(|| json!({ "id": id, "value": text }))
                        }
                        Value::Bool(flag) => Some(json!({ "id": id, "value": flag })),
                        _ => None,
                    }
                })
                .collect(),
        )),
        _ => Some(None),
    }
}

/// `decodeSelection`: `Schema.decodeUnknownOption(Schema.fromJsonString(ModelSelection))`.
fn decode_selection(selection_json: Option<&str>) -> Option<Value> {
    let text = selection_json?;
    let Some(Value::Object(raw)) = crate::usage_claude::parse_json_line(text)? else {
        return None;
    };
    // `ModelSelectionSource` then its decode into `ModelSelectionWire`.
    let instance_id = match raw.get("instanceId") {
        Some(id) => Some(id),
        None => raw.get("provider").filter(|provider| provider.is_string()),
    };
    let instance_id = instance_id.filter(|id| is_instance_id(id))?;
    let model = raw.get("model").and_then(trimmed_non_empty)?;
    let mut selection = Map::new();
    selection.insert(
        "instanceId".into(),
        Value::from(trim(instance_id.as_str()?)),
    );
    selection.insert("model".into(), Value::from(model));
    match raw.get("options") {
        None | Some(Value::Null) => {}
        Some(options) => {
            let options = option_selections(options)??;
            selection.insert("options".into(), Value::Array(options));
        }
    }
    Some(Value::Object(selection))
}

fn query(connection: &Connection, turn_ids_json: &str) -> Result<Vec<Row>, String> {
    let mut statement = connection
        .prepare(QUERY)
        .map_err(|error| error.to_string())?;
    let rows = statement
        .query_map([turn_ids_json], |row| {
            Ok(Row {
                native_thread_id: row.get(0)?,
                native_turn_id: row.get(1)?,
                selection_json: row.get(2)?,
            })
        })
        .map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|error| error.to_string())?);
    }
    Ok(out)
}

/// `CodexUsageHistory` service (`resolve`).
pub struct CodexUsageHistory {
    connection: Mutex<Connection>,
}

impl CodexUsageHistory {
    /// `CodexUsageHistory.resolve`.
    pub fn resolve(
        &self,
        requests: &[CodexUsageHistoryRequest],
    ) -> Result<HashMap<CodexUsageHistoryRequest, UsageSpeed>, CodexUsageHistoryReadError> {
        let mut resolved = HashMap::new();
        if requests.is_empty() {
            return Ok(resolved);
        }
        let mut turn_ids: Vec<String> = Vec::new();
        for request in requests {
            if !turn_ids.contains(&request.native_turn_id) {
                turn_ids.push(request.native_turn_id.clone());
            }
        }
        let turn_ids_json =
            encode_turn_ids(&turn_ids).map_err(|cause| CodexUsageHistoryReadError {
                requested_turn_count: requests.len(),
                cause,
            })?;
        let connection = self
            .connection
            .lock()
            .map_err(|error| CodexUsageHistoryReadError {
                requested_turn_count: requests.len(),
                cause: error.to_string(),
            })?;
        let rows =
            query(&connection, &turn_ids_json).map_err(|cause| CodexUsageHistoryReadError {
                requested_turn_count: requests.len(),
                cause,
            })?;

        // Keep duplicates ambiguous even when an attempt is missing or its destination differs.
        let mut by_turn: HashMap<&str, Option<usize>> = HashMap::new();
        for (index, row) in rows.iter().enumerate() {
            let SqlValue::Text(turn_id) = &row.native_turn_id else {
                continue;
            };
            let ambiguous = by_turn.contains_key(turn_id.as_str());
            by_turn.insert(turn_id.as_str(), (!ambiguous).then_some(index));
        }
        for request in requests {
            let Some(Some(index)) = by_turn.get(request.native_turn_id.as_str()) else {
                continue;
            };
            let row = &rows[*index];
            if !matches!(&row.native_thread_id, SqlValue::Text(thread) if *thread == request.session_id)
            {
                continue;
            }
            let selection_json = match &row.selection_json {
                SqlValue::Text(text) => Some(text.as_str()),
                _ => None,
            };
            let Some(selection) = decode_selection(selection_json) else {
                continue;
            };
            if selection.get("model").and_then(Value::as_str) != Some(request.model.as_str()) {
                continue;
            }
            let options = selection.get("options").and_then(Value::as_array);
            if options.is_some_and(|options| {
                options.iter().any(|option| {
                    option.get("id").and_then(Value::as_str) == Some("serviceTier")
                        && !option.get("value").is_some_and(Value::is_string)
                })
            }) {
                continue;
            }
            let tier =
                crate::codex_model_options::get_codex_service_tier_option_value(Some(&selection));
            let speed = match tier.as_deref() {
                Some("fast" | "priority") => Some(UsageSpeed::Fast),
                Some("ultrafast") => Some(UsageSpeed::Ultrafast),
                None | Some("default" | "standard") => Some(UsageSpeed::Standard),
                Some(_) => None,
            };
            if let Some(speed) = speed {
                resolved.insert(request.clone(), speed);
            }
        }
        Ok(resolved)
    }
}

/// `make`.
pub fn make(connection: Connection) -> CodexUsageHistory {
    CodexUsageHistory {
        connection: Mutex::new(connection),
    }
}

/// `layer`.
pub fn layer(connection: Connection) -> CodexUsageHistory {
    make(connection)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const SCHEMA: &str = "
      CREATE TABLE orchestration_events (
        sequence INTEGER PRIMARY KEY AUTOINCREMENT,
        aggregate_kind TEXT NOT NULL,
        stream_id TEXT NOT NULL,
        event_type TEXT NOT NULL,
        payload_json TEXT NOT NULL,
        application_event_version INTEGER NOT NULL
      );
      CREATE TABLE orchestration_v2_projection_run_attempts (
        attempt_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        provider_thread_id TEXT NOT NULL,
        run_id TEXT NOT NULL,
        payload_json TEXT NOT NULL
      );
      CREATE TABLE orchestration_v2_projection_provider_turns (
        thread_id TEXT NOT NULL,
        provider_thread_id TEXT NOT NULL,
        run_attempt_id TEXT,
        payload_json TEXT NOT NULL
      );
      CREATE INDEX idx_orch_events_stream_sequence
        ON orchestration_events(aggregate_kind, stream_id, sequence);
      CREATE INDEX idx_orchestration_events_agent_stream_sequence
        ON orchestration_events(stream_id, sequence)
        WHERE application_event_version = 2 AND aggregate_kind = 'thread';
    ";

    fn data_connection() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
    }

    fn add_attempt(
        connection: &Connection,
        attempt_id: &str,
        thread_id: &str,
        provider_thread_id: &str,
        run_id: &str,
        native_thread_id: Value,
    ) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_run_attempts
                   (attempt_id, thread_id, provider_thread_id, run_id, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    attempt_id,
                    thread_id,
                    provider_thread_id,
                    run_id,
                    json!({ "nativeThreadId": native_thread_id }).to_string(),
                ],
            )
            .unwrap();
    }

    fn add_turn(
        connection: &Connection,
        thread_id: &str,
        provider_thread_id: &str,
        attempt_id: &str,
        driver: &str,
        native_turn_id: &str,
    ) {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                   (thread_id, provider_thread_id, run_attempt_id, payload_json)
                 VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![
                    thread_id,
                    provider_thread_id,
                    attempt_id,
                    json!({
                        "nativeTurnRef": { "driver": driver, "nativeId": native_turn_id }
                    })
                    .to_string(),
                ],
            )
            .unwrap();
    }

    fn add_event(
        connection: &Connection,
        stream_id: &str,
        run_id: &str,
        attempt_id: &str,
        status: &str,
        model_selection: Option<Value>,
    ) {
        let mut payload = Map::new();
        payload.insert("id".into(), Value::from(run_id));
        payload.insert("activeAttemptId".into(), Value::from(attempt_id));
        payload.insert("status".into(), Value::from(status));
        if let Some(selection) = model_selection {
            payload.insert("modelSelection".into(), selection);
        }
        connection
            .execute(
                "INSERT INTO orchestration_events
                   (aggregate_kind, stream_id, event_type, payload_json, application_event_version)
                 VALUES ('thread', ?1, 'run.updated', ?2, 2)",
                rusqlite::params![stream_id, Value::Object(payload).to_string()],
            )
            .unwrap();
    }

    fn request(session_id: &str, turn_id: &str, model: &str) -> CodexUsageHistoryRequest {
        CodexUsageHistoryRequest {
            session_id: session_id.to_string(),
            native_turn_id: turn_id.to_string(),
            model: model.to_string(),
        }
    }

    fn selection(instance_id: &str, model: &str, options: Option<Value>) -> Value {
        let mut selection = Map::new();
        selection.insert("instanceId".into(), Value::from(instance_id));
        selection.insert("model".into(), Value::from(model));
        if let Some(options) = options {
            selection.insert("options".into(), options);
        }
        Value::Object(selection)
    }

    #[test]
    fn encodes_turn_ids_as_a_json_string_array() {
        assert_eq!(encode_turn_ids(&[]).unwrap(), "[]");
        assert_eq!(
            encode_turn_ids(&["t-0".to_string(), "t-1".to_string()]).unwrap(),
            r#"["t-0","t-1"]"#
        );
    }

    #[test]
    fn decode_selection_handles_wire_legacy_and_invalid_shapes() {
        let wire = selection(
            "codex",
            "gpt-fake",
            Some(json!([{ "id": "serviceTier", "value": " ultrafast " }])),
        );
        assert_eq!(
            decode_selection(Some(&wire.to_string())),
            Some(json!({
                "instanceId": "codex",
                "model": "gpt-fake",
                "options": [{ "id": "serviceTier", "value": "ultrafast" }]
            }))
        );
        assert_eq!(
            decode_selection(Some(
                r#"{"provider":"codex","model":" gpt-fake ","options":{" serviceTier ":" fast "}}"#
            )),
            Some(json!({
                "instanceId": "codex",
                "model": "gpt-fake",
                "options": [{ "id": "serviceTier", "value": "fast" }]
            }))
        );
        assert_eq!(decode_selection(None), None);
        assert_eq!(decode_selection(Some("not json")), None);
        assert_eq!(decode_selection(Some("[]")), None);
        assert_eq!(
            decode_selection(Some(r#"{"instanceId":"9codex","model":"gpt-fake"}"#)),
            None
        );
        assert_eq!(
            decode_selection(Some(r#"{"instanceId":"codex","model":"  "}"#)),
            None
        );
        assert_eq!(
            decode_selection(Some(
                r#"{"instanceId":"codex","model":"gpt-fake","options":"fast"}"#
            )),
            None
        );
        assert_eq!(
            decode_selection(Some(
                &json!({
                    "instanceId": "codex",
                    "model": "gpt-fake",
                    "options": [{ "id": "serviceTier", "value": "fast" }]
                })
                .to_string()
            )),
            Some(json!({
                "instanceId": "codex",
                "model": "gpt-fake",
                "options": [{ "id": "serviceTier", "value": "fast" }]
            }))
        );
        assert_eq!(
            decode_selection(Some(
                r#"{"instanceId":null,"provider":"codex","model":"gpt-fake"}"#
            )),
            None
        );
    }

    #[test]
    fn resolve_returns_an_empty_map_for_no_requests() {
        let service = make(Connection::open_in_memory().unwrap());
        assert_eq!(service.resolve(&[]).unwrap(), HashMap::new());
    }

    #[test]
    fn reports_query_failures_with_the_requested_turn_count() {
        let service = layer(Connection::open_in_memory().unwrap());
        let requests = vec![request("s", "t-1", "m"), request("s", "t-2", "m")];
        let error = service.resolve(&requests).unwrap_err();
        assert_eq!(error.requested_turn_count, 2);
        assert_eq!(
            error.message(),
            "Could not read historical Codex usage tiers."
        );
        assert_eq!(
            error.to_string(),
            "Could not read historical Codex usage tiers."
        );
        assert!(!error.cause.is_empty());
    }

    #[test]
    fn resolve_maps_codex_service_tiers_and_skips_mismatches() {
        let connection = data_connection();
        let wire = |options: Option<Value>| selection("codex", "m", options);
        let cases: Vec<(&str, Option<Value>)> = vec![
            (
                "t-priority",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "priority" }]),
                ))),
            ),
            (
                "t-fast",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "fast" }]),
                ))),
            ),
            (
                "t-ultrafast",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "ultrafast" }]),
                ))),
            ),
            (
                "t-default",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "default" }]),
                ))),
            ),
            (
                "t-standard",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "standard" }]),
                ))),
            ),
            ("t-none", Some(wire(None))),
            (
                "t-fast-mode",
                Some(wire(Some(json!([{ "id": "fastMode", "value": true }])))),
            ),
            (
                "t-fast-mode-off",
                Some(wire(Some(json!([{ "id": "fastMode", "value": false }])))),
            ),
            (
                "t-turbo",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "turbo" }]),
                ))),
            ),
            (
                "t-bool-tier",
                Some(wire(Some(json!([{ "id": "serviceTier", "value": true }])))),
            ),
            (
                "t-legacy",
                Some(wire(Some(json!({ " serviceTier ": " fast " })))),
            ),
            (
                "t-queued",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "fast" }]),
                ))),
            ),
            ("t-missing", Some(wire(None))),
            (
                "t-no-attempt",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "fast" }]),
                ))),
            ),
            (
                "t-claude",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "fast" }]),
                ))),
            ),
            (
                "t-int",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "fast" }]),
                ))),
            ),
            ("t-null", None),
            ("t-bad", Some(Value::from("not json"))),
            (
                "t-dup",
                Some(wire(Some(
                    json!([{ "id": "serviceTier", "value": "fast" }]),
                ))),
            ),
        ];
        for (index, (turn_id, model_selection)) in cases.iter().enumerate() {
            if matches!(*turn_id, "t-no-attempt" | "t-int" | "t-dup") {
                continue;
            }
            let thread = format!("th-{index}");
            let attempt = format!("att-{index}");
            let run = format!("run-{index}");
            let provider_thread = format!("pt-{index}");
            let session = format!("s-{index}");
            add_attempt(
                &connection,
                &attempt,
                &thread,
                &provider_thread,
                &run,
                json!(session),
            );
            let driver = if *turn_id == "t-claude" {
                "claudeAgent"
            } else {
                "codex"
            };
            add_turn(
                &connection,
                &thread,
                &provider_thread,
                &attempt,
                driver,
                turn_id,
            );
            if *turn_id == "t-missing" {
                add_event(&connection, &thread, &run, &attempt, "running", None);
                add_event(
                    &connection,
                    &thread,
                    &run,
                    &attempt,
                    "running",
                    Some(wire(Some(
                        json!([{ "id": "serviceTier", "value": "fast" }]),
                    ))),
                );
            } else if *turn_id == "t-queued" {
                add_event(
                    &connection,
                    &thread,
                    &run,
                    &attempt,
                    "queued",
                    Some(wire(Some(
                        json!([{ "id": "serviceTier", "value": "ultrafast" }]),
                    ))),
                );
                add_event(
                    &connection,
                    &thread,
                    &run,
                    &attempt,
                    "running",
                    model_selection.clone(),
                );
            } else {
                add_event(
                    &connection,
                    &thread,
                    &run,
                    &attempt,
                    "running",
                    model_selection.clone(),
                );
            }
        }
        // Missing attempt row.
        add_turn(
            &connection,
            "th-no-attempt",
            "pt-none",
            "att-does-not-exist",
            "codex",
            "t-no-attempt",
        );
        // Non-text nativeThreadId.
        add_attempt(
            &connection,
            "att-int",
            "th-int",
            "pt-int",
            "run-int",
            json!(42),
        );
        add_turn(&connection, "th-int", "pt-int", "att-int", "codex", "t-int");
        add_event(
            &connection,
            "th-int",
            "run-int",
            "att-int",
            "running",
            Some(wire(Some(
                json!([{ "id": "serviceTier", "value": "fast" }]),
            ))),
        );
        // Duplicate turn id is ambiguous.
        add_attempt(
            &connection,
            "att-dup-1",
            "th-dup-1",
            "pt-dup-1",
            "run-dup-1",
            json!("s-dup"),
        );
        add_turn(
            &connection,
            "th-dup-1",
            "pt-dup-1",
            "att-dup-1",
            "codex",
            "t-dup",
        );
        add_event(
            &connection,
            "th-dup-1",
            "run-dup-1",
            "att-dup-1",
            "running",
            Some(wire(Some(
                json!([{ "id": "serviceTier", "value": "fast" }]),
            ))),
        );
        add_attempt(
            &connection,
            "att-dup-2",
            "th-dup-2",
            "pt-dup-2",
            "run-dup-2",
            json!("s-dup"),
        );
        add_turn(
            &connection,
            "th-dup-2",
            "pt-dup-2",
            "att-dup-2",
            "codex",
            "t-dup",
        );
        add_event(
            &connection,
            "th-dup-2",
            "run-dup-2",
            "att-dup-2",
            "running",
            Some(wire(Some(
                json!([{ "id": "serviceTier", "value": "fast" }]),
            ))),
        );

        let service = make(connection);
        let expected_speed = |turn_id: &str| match turn_id {
            "t-priority" | "t-fast" | "t-fast-mode" | "t-legacy" | "t-queued" => {
                Some(UsageSpeed::Fast)
            }
            "t-ultrafast" => Some(UsageSpeed::Ultrafast),
            "t-default" | "t-standard" | "t-none" | "t-fast-mode-off" => Some(UsageSpeed::Standard),
            _ => None,
        };
        let mut requests = Vec::new();
        let mut expected = Vec::new();
        for (index, (turn_id, _)) in cases.iter().enumerate() {
            let session = if *turn_id == "t-dup" {
                "s-dup".to_string()
            } else {
                format!("s-{index}")
            };
            requests.push(request(&session, turn_id, "m"));
            expected.push(expected_speed(turn_id));
        }
        // Model mismatch and session mismatch stay unresolved.
        requests.push(request(
            &format!(
                "s-{}",
                cases
                    .iter()
                    .position(|(turn, _)| *turn == "t-fast")
                    .unwrap_or(0)
            ),
            "t-fast",
            "other-model",
        ));
        expected.push(None);
        requests.push(request(
            "wrong-session",
            &format!(
                "s-{}",
                cases
                    .iter()
                    .position(|(turn, _)| *turn == "t-fast")
                    .unwrap_or(0)
            ),
            "m",
        ));
        expected.push(None);
        let resolved = service.resolve(&requests).unwrap();
        for (request, expected) in requests.iter().zip(expected.iter()) {
            assert_eq!(
                resolved.get(request),
                expected.as_ref(),
                "{}",
                request.native_turn_id
            );
        }
        assert_eq!(resolved.len(), 10);
    }

    #[test]
    fn resolves_a_thread_with_many_turns_without_a_correlated_subquery() {
        let connection = data_connection();
        const TURNS: usize = 500;
        let fast = selection(
            "codex",
            "m",
            Some(json!([{ "id": "serviceTier", "value": "fast" }])),
        );
        for index in 0..TURNS {
            let turn = format!("t-many-{index}");
            let attempt = format!("att-many-{index}");
            let run = format!("run-many-{index}");
            add_attempt(
                &connection,
                &attempt,
                "th-many",
                "pt-many",
                &run,
                json!("s-many"),
            );
            add_turn(&connection, "th-many", "pt-many", &attempt, "codex", &turn);
            add_event(
                &connection,
                "th-many",
                &run,
                &attempt,
                "running",
                Some(fast.clone()),
            );
        }
        let params = encode_turn_ids(&["t-many-0".to_owned()]).unwrap();
        let plan: Vec<String> = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {QUERY}"))
            .unwrap()
            .query_map([params], |row| row.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let plan = plan.join("\n");
        assert!(!plan.contains("CORRELATED SCALAR SUBQUERY"), "{plan}");

        let requests: Vec<CodexUsageHistoryRequest> = (0..TURNS)
            .map(|index| request("s-many", &format!("t-many-{index}"), "m"))
            .collect();
        let resolved = make(connection).resolve(&requests).unwrap();
        assert_eq!(resolved.len(), TURNS);
        for request in &requests {
            assert_eq!(resolved.get(request), Some(&UsageSpeed::Fast));
        }
    }
}
