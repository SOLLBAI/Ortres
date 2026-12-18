//! `CodexUsageHistory.resolve` (apps/server/src/usage/CodexUsageHistory.ts), which
//! `codexUsageReader.resolveServiceTiers` uses: the service tier a Codex request was billed at,
//! for a rollout that never said it (`unresolvedServiceTierTurnId`), from the model selection of
//! the run attempt that ran the turn in the Ortres database.
//!
//! The query is Node's, run on the same SQLite. A failed query resolves nothing, as Node's
//! `CodexUsageHistoryReadError` does. `None` hands back where Rust cannot tell what Node decodes:
//! a column SQLite returns as text that is not UTF-8, a selection with a `\uD800`-`\uDFFF` escape
//! or a number `serde_json` cannot hold, and an `options` array with an entry
//! `ProviderOptionSelection` rejects (Node then tries the legacy object form on the array).
#![allow(dead_code)]

use std::collections::HashMap;

use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use serde_json::{Map, Value, json};

use crate::list_folders::is_js_space;
use crate::usage_pricing::UsageSpeed;

/// `CodexUsageHistoryRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexUsageHistoryRequest {
    pub session_id: String,
    pub native_turn_id: String,
    pub model: String,
}

const QUERY: &str = "
      SELECT json_extract(attempt.payload_json, '$.nativeThreadId') AS native_thread_id,
        json_extract(turn.payload_json, '$.nativeTurnRef.nativeId') AS native_turn_id,
        (
          SELECT json_extract(event.payload_json, '$.modelSelection')
          FROM orchestration_events AS event
          WHERE event.aggregate_kind = 'thread'
            AND event.application_event_version = 2
            AND event.stream_id = attempt.thread_id
            AND event.event_type = 'run.updated'
            AND json_extract(event.payload_json, '$.id') = attempt.run_id
            AND json_extract(event.payload_json, '$.activeAttemptId') = attempt.attempt_id
            AND json_extract(event.payload_json, '$.status') = 'running'
          ORDER BY event.sequence
          LIMIT 1
        ) AS selection_json
      FROM orchestration_v2_projection_provider_turns AS turn
      LEFT JOIN orchestration_v2_projection_run_attempts AS attempt
        ON attempt.attempt_id = turn.run_attempt_id
        AND attempt.thread_id = turn.thread_id
        AND attempt.provider_thread_id = turn.provider_thread_id
      WHERE json_extract(turn.payload_json, '$.nativeTurnRef.driver') = 'codex'
        AND json_extract(turn.payload_json, '$.nativeTurnRef.nativeId') IN (
          SELECT value FROM json_each(?1)
        )
    ";

struct Row {
    native_thread_id: SqlValue,
    native_turn_id: SqlValue,
    selection_json: SqlValue,
}

/// The query's rows; `Some(None)` when it fails (Node's read error), `None` to hand back.
fn query(connection: &Connection, turn_ids_json: &str) -> Option<Option<Vec<Row>>> {
    let Ok(mut statement) = connection.prepare(QUERY) else {
        return Some(None);
    };
    let Ok(rows) = statement.query_map([turn_ids_json], |row| {
        Ok(Row {
            native_thread_id: row.get(0)?,
            native_turn_id: row.get(1)?,
            selection_json: row.get(2)?,
        })
    }) else {
        return Some(None);
    };
    let mut out = Vec::new();
    for row in rows {
        match row {
            Ok(row) => out.push(row),
            // A text column that is not UTF-8: Node decodes it with replacements.
            Err(rusqlite::Error::FromSqlConversionFailure(..) | rusqlite::Error::Utf8Error(..)) => {
                return None;
            }
            Err(_) => return Some(None),
        }
    }
    Some(Some(out))
}

/// `String.prototype.trim`.
fn trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// `TrimmedNonEmptyString`'s decode: the trimmed string, or `None` when it is not a string or
/// is blank.
fn trimmed_non_empty(value: &Value) -> Option<String> {
    let trimmed = trim(value.as_str()?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `ProviderInstanceId`: a trimmed slug of at most 64 characters matching
/// `^[a-zA-Z][a-zA-Z0-9_-]*$`.
fn is_instance_id(value: &Value) -> bool {
    trimmed_non_empty(value).is_some_and(|id| {
        id.len() <= 64
            && id.starts_with(|c: char| c.is_ascii_alphabetic())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

/// `ProviderOptionSelections`: `Some(Some(selections))`, `Some(None)` when Node rejects it, `None`
/// to hand back.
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
                    return None;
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

/// `Schema.decodeUnknownOption(Schema.fromJsonString(ModelSelection))` of `selection_json`:
/// `Some(Some(selection))` in its decoded form, `Some(None)` for Node's `None`, `None` to hand
/// back.
fn decode_selection(selection_json: &SqlValue) -> Option<Option<Value>> {
    let SqlValue::Text(text) = selection_json else {
        return Some(None);
    };
    let Some(Value::Object(raw)) = crate::usage_claude::parse_json_line(text)? else {
        return Some(None);
    };
    // `ModelSelectionSource` then its decode into `ModelSelectionWire`.
    let instance_id = match raw.get("instanceId") {
        Some(id) => Some(id),
        None => raw.get("provider").filter(|provider| provider.is_string()),
    };
    let Some(instance_id) = instance_id.filter(|id| is_instance_id(id)) else {
        return Some(None);
    };
    let Some(model) = raw.get("model").and_then(trimmed_non_empty) else {
        return Some(None);
    };
    let mut selection = Map::new();
    selection.insert(
        "instanceId".into(),
        Value::from(trim(instance_id.as_str()?)),
    );
    selection.insert("model".into(), Value::from(model));
    match raw.get("options") {
        None | Some(Value::Null) => {}
        Some(options) => match option_selections(options)? {
            Some(options) => {
                selection.insert("options".into(), Value::Array(options));
            }
            None => return Some(None),
        },
    }
    Some(Some(Value::Object(selection)))
}

/// `CodexUsageHistory.resolve`: each request's speed, in order, or `None` where history does not
/// settle it. The outer `None` hands back to Node.
pub fn resolve_codex_service_tiers(
    connection: &Connection,
    requests: &[CodexUsageHistoryRequest],
) -> Option<Vec<Option<UsageSpeed>>> {
    let mut resolved = vec![None; requests.len()];
    if requests.is_empty() {
        return Some(resolved);
    }
    let mut turn_ids: Vec<&str> = Vec::new();
    for request in requests {
        if !turn_ids.contains(&request.native_turn_id.as_str()) {
            turn_ids.push(&request.native_turn_id);
        }
    }
    let turn_ids_json = serde_json::to_string(&turn_ids).ok()?;
    let Some(rows) = query(connection, &turn_ids_json)? else {
        return Some(resolved);
    };

    // Keep duplicates ambiguous even when an attempt is missing or its destination differs.
    // Rows only match text turn ids, since the ids compared against are strings.
    let mut by_turn: HashMap<&str, Option<&Row>> = HashMap::new();
    for row in &rows {
        let SqlValue::Text(turn_id) = &row.native_turn_id else {
            continue;
        };
        let ambiguous = by_turn.contains_key(turn_id.as_str());
        by_turn.insert(turn_id, (!ambiguous).then_some(row));
    }
    for (request, speed) in requests.iter().zip(resolved.iter_mut()) {
        let Some(Some(row)) = by_turn.get(request.native_turn_id.as_str()) else {
            continue;
        };
        if !matches!(&row.native_thread_id, SqlValue::Text(thread) if *thread == request.session_id)
        {
            continue;
        }
        let Some(selection) = decode_selection(&row.selection_json)? else {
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
        *speed = match tier.as_deref() {
            Some("fast" | "priority") => Some(UsageSpeed::Fast),
            Some("ultrafast") => Some(UsageSpeed::Ultrafast),
            None | Some("default" | "standard") => Some(UsageSpeed::Standard),
            Some(_) => None,
        };
    }
    Some(resolved)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const GOLDEN: &str = include_str!("../../../fixtures/golden/usage.codexHistory/node.ndjson");

    fn sql_value(value: &Value) -> SqlValue {
        match value {
            Value::Null => SqlValue::Null,
            Value::Number(number) => number.as_i64().map_or_else(
                || SqlValue::Real(number.as_f64().unwrap()),
                SqlValue::Integer,
            ),
            Value::String(text) => SqlValue::Text(text.clone()),
            other => panic!("unexpected column value {other}"),
        }
    }

    /// `rust/fixtures/golden/usage.codexHistory`: the rows Node's recording wrote, replayed into
    /// the same tables, resolve as Node's real `CodexUsageHistory.resolve` did.
    #[test]
    fn resolve_matches_node() {
        let lines: Vec<Value> = GOLDEN
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let db = &lines[0];
        let connection = Connection::open_in_memory().unwrap();
        for create in db["schema"].as_array().unwrap() {
            connection.execute_batch(create.as_str().unwrap()).unwrap();
        }
        for (table, rows) in db["rows"].as_object().unwrap() {
            for row in rows.as_array().unwrap() {
                let row = row.as_object().unwrap();
                let names: Vec<&str> = row.keys().map(String::as_str).collect();
                let marks = vec!["?"; names.len()].join(", ");
                let values: Vec<SqlValue> = row.values().map(sql_value).collect();
                connection
                    .execute(
                        &format!(
                            "INSERT INTO {table} ({}) VALUES ({marks})",
                            names.join(", ")
                        ),
                        rusqlite::params_from_iter(values),
                    )
                    .unwrap();
            }
        }
        let cases = &lines[1..];
        let requests: Vec<CodexUsageHistoryRequest> = cases
            .iter()
            .map(|case| CodexUsageHistoryRequest {
                session_id: case["request"]["sessionId"].as_str().unwrap().into(),
                native_turn_id: case["request"]["nativeTurnId"].as_str().unwrap().into(),
                model: case["request"]["model"].as_str().unwrap().into(),
            })
            .collect();
        let resolved = resolve_codex_service_tiers(&connection, &requests).expect("answered");
        for (case, speed) in cases.iter().zip(resolved) {
            let speed = speed.map(|speed| match speed {
                UsageSpeed::Standard => "standard",
                UsageSpeed::Fast => "fast",
                UsageSpeed::Ultrafast => "ultrafast",
            });
            assert_eq!(json!(speed), case["speed"], "{}", case["name"]);
        }
        assert_eq!(cases.len(), 39);
    }

    #[test]
    fn a_failed_query_resolves_nothing() {
        let connection = Connection::open_in_memory().unwrap();
        let request = CodexUsageHistoryRequest {
            session_id: "s".into(),
            native_turn_id: "t".into(),
            model: "m".into(),
        };
        assert_eq!(
            resolve_codex_service_tiers(&connection, &[request]),
            Some(vec![None])
        );
        assert_eq!(resolve_codex_service_tiers(&connection, &[]), Some(vec![]));
    }

    #[test]
    fn hands_back_options_node_would_retry_as_an_object() {
        let selection = SqlValue::Text(
            r#"{"instanceId":"codex","model":"m","options":[{"id":"serviceTier","value":""}]}"#
                .into(),
        );
        assert_eq!(decode_selection(&selection), None);
    }
}
