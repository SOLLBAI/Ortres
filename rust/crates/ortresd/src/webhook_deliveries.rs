//! `scheduledTasks.listWebhookDeliveries` and `scheduledTasks.getWebhookDelivery`,
//! ported from `ScheduledTaskService` in
//! `apps/server/src/scheduledTasks/ScheduledTaskService.ts`.
//!
//! Node reads the rows, builds each delivery and encodes it with
//! `ScheduledTaskWebhookDeliverySummary` / `ScheduledTaskWebhookDelivery`. Rust
//! answers only rows whose every value it can check and rebuild in the schema's
//! key order; anything Node would rewrite or fail to encode goes to Node.

use crate::methods::is_untrimmed;
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use serde_json::{Map, Value, json};

const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
/// `LEGACY_DELIVERY_OUTCOMES`: the outcomes clients without `acceptAnyOutcome` decode.
const LEGACY_OUTCOMES: &[&str] = &[
    "accepted",
    "dispatch_failed",
    "rejected_signature",
    "disabled",
    "rate_limited",
    "expired",
];

const COLUMNS: &str = "d.delivery_id, d.task_id, d.received_at, d.method, d.query, d.headers_json,
    d.body, d.body_bytes, d.body_truncated, d.outcome, d.signature_verified,
    d.missing_fields_json, d.rendered_prompt, d.error,
    EXISTS (SELECT 1 FROM scheduled_task_webhook_pending p
      WHERE p.delivery_id = d.delivery_id AND p.state IN ('pending', 'dispatching')) AS pending_window";

/// `ScheduledTaskListWebhookDeliveriesInput`; anything it would reject or rewrite goes to Node.
pub fn is_valid_list(payload: &Value) -> bool {
    id(payload, "id") && accept_any_outcome(payload)
}

/// `ScheduledTaskGetWebhookDeliveryInput`, same rules.
pub fn is_valid_get(payload: &Value) -> bool {
    id(payload, "id") && id(payload, "deliveryId") && accept_any_outcome(payload)
}

fn id(payload: &Value, key: &str) -> bool {
    payload
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(is_entity_id)
}

fn accept_any_outcome(payload: &Value) -> bool {
    payload
        .get("acceptAnyOutcome")
        .is_none_or(Value::is_boolean)
}

/// A string `TrimmedNonEmptyString` decodes and encodes unchanged.
fn is_entity_id(text: &str) -> bool {
    !text.is_empty() && is_untrimmed(text)
}

/// The `listWebhookDeliveries` result, or `None` for Node to answer.
pub fn list(connection: &Connection, task_id: &str, accept_any: bool) -> Option<Value> {
    let sql = format!(
        "SELECT {COLUMNS} FROM scheduled_task_webhook_deliveries d WHERE task_id = ?1
         ORDER BY received_at DESC, rowid DESC"
    );
    let rows = query(connection, &sql, &[task_id])?;
    let mut deliveries = Vec::new();
    for row in rows {
        if accept_any || LEGACY_OUTCOMES.contains(&outcome(&row)?) {
            deliveries.push(Value::Object(summary(&row)?));
        }
    }
    Some(json!({ "deliveries": deliveries }))
}

/// The `getWebhookDelivery` result, `Err` with Node's `ScheduledTaskError` when
/// there is no such delivery, or `None` for Node to answer.
pub fn get(
    connection: &Connection,
    task_id: &str,
    delivery_id: &str,
    accept_any: bool,
) -> Option<Result<Value, Value>> {
    let sql = format!(
        "SELECT {COLUMNS} FROM scheduled_task_webhook_deliveries d
         WHERE task_id = ?1 AND delivery_id = ?2"
    );
    let rows = query(connection, &sql, &[task_id, delivery_id])?;
    let Some(row) = rows.first() else {
        return Some(Err(not_found(task_id)));
    };
    if !accept_any && !LEGACY_OUTCOMES.contains(&outcome(row)?) {
        return Some(Err(not_found(task_id)));
    }
    let mut delivery = summary(row)?;
    delivery.insert("query".into(), Value::String(text(row.get(4)?)?.into()));
    delivery.insert("headers".into(), Value::Object(headers(row)?));
    delivery.insert("body".into(), Value::String(text(row.get(6)?)?.into()));
    delivery.insert("bodyTruncated".into(), Value::Bool(flag(row.get(8)?)?));
    delivery.insert("renderedPrompt".into(), nullable_text(row.get(12)?)?);
    Some(Ok(json!({ "delivery": delivery })))
}

fn not_found(task_id: &str) -> Value {
    json!({
        "_tag": "ScheduledTaskError",
        "message": "Webhook delivery not found.",
        "taskId": task_id,
    })
}

fn query(connection: &Connection, sql: &str, params: &[&str]) -> Option<Vec<Vec<Sql>>> {
    let mut statement = connection.prepare(sql).ok()?;
    let width = statement.column_count();
    let mut rows = statement
        .query(rusqlite::params_from_iter(params.iter()))
        .ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let mut values = Vec::with_capacity(width);
        for index in 0..width {
            values.push(row.get::<_, Sql>(index).ok()?);
        }
        out.push(values);
    }
    Some(out)
}

fn outcome(row: &[Sql]) -> Option<&str> {
    text(row.get(9)?)
}

/// `decodeDeliverySummary`, in `ScheduledTaskWebhookDeliverySummary`'s key order.
fn summary(row: &[Sql]) -> Option<Map<String, Value>> {
    let id = text(row.first()?).filter(|id| is_entity_id(id))?;
    let task_id = text(row.get(1)?).filter(|id| is_entity_id(id))?;
    let method = text(row.get(3)?).filter(|method| is_entity_id(method))?;
    let body_bytes = match row.get(7)? {
        &Sql::Integer(bytes) if (0..=MAX_SAFE_INTEGER).contains(&bytes) => bytes,
        _ => return None,
    };
    let outcome = outcome(row)?;
    let pending_window = outcome == "accepted" && flag(row.get(14)?)?;
    let headers = headers(row)?;
    let content_type = headers.get("content-type").cloned().unwrap_or(Value::Null);
    let mut summary = Map::new();
    summary.insert("id".into(), Value::String(id.into()));
    summary.insert("taskId".into(), Value::String(task_id.into()));
    summary.insert(
        "receivedAt".into(),
        Value::String(text(row.get(2)?)?.into()),
    );
    summary.insert("method".into(), Value::String(method.into()));
    summary.insert("contentType".into(), content_type);
    summary.insert("bodyBytes".into(), json!(body_bytes));
    summary.insert("outcome".into(), Value::String(outcome.into()));
    summary.insert("signatureVerified".into(), Value::Bool(flag(row.get(10)?)?));
    summary.insert("pendingWindow".into(), Value::Bool(pending_window));
    summary.insert("missingFields".into(), missing_fields(text(row.get(11)?)?)?);
    summary.insert("error".into(), nullable_text(row.get(13)?)?);
    Some(summary)
}

fn text(value: &Sql) -> Option<&str> {
    match value {
        Sql::Text(text) => Some(text),
        _ => None,
    }
}

fn nullable_text(value: &Sql) -> Option<Value> {
    match value {
        Sql::Null => Some(Value::Null),
        Sql::Text(text) => Some(Value::String(text.clone())),
        _ => None,
    }
}

/// Node's `=== 1` on an integer column.
fn flag(value: &Sql) -> Option<bool> {
    match value {
        Sql::Integer(number) => Some(*number == 1),
        _ => None,
    }
}

/// `HeadersJson`, falling back to `{}` as `deliveryHeaders` does. Only JSON
/// objects are taken: their keys must keep JSON.parse's order, so integer-like
/// keys (which JavaScript moves first) and `__proto__` go to Node.
fn headers(row: &[Sql]) -> Option<Map<String, Value>> {
    let Value::Object(headers) = serde_json::from_str::<Value>(text(row.get(5)?)?).ok()? else {
        return None;
    };
    if headers.keys().any(|key| {
        key == "__proto__" || (!key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()))
    }) {
        return None;
    }
    if headers.values().all(Value::is_string) {
        Some(headers)
    } else {
        Some(Map::new())
    }
}

/// `MissingFieldsJson`, falling back to `[]`. Text serde rejects (which
/// JSON.parse may accept, e.g. lone surrogates) goes to Node.
fn missing_fields(json: &str) -> Option<Value> {
    match serde_json::from_str::<Value>(json).ok()? {
        Value::Array(fields) if fields.iter().all(Value::is_string) => Some(Value::Array(fields)),
        _ => Some(json!([])),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Migrations 057 and 067.
    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE scheduled_task_webhook_deliveries (
                   delivery_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, received_at TEXT NOT NULL,
                   method TEXT NOT NULL, query TEXT NOT NULL, headers_json TEXT NOT NULL,
                   body TEXT NOT NULL, body_bytes INTEGER NOT NULL, body_truncated INTEGER NOT NULL,
                   outcome TEXT NOT NULL, signature_verified INTEGER NOT NULL,
                   missing_fields_json TEXT NOT NULL, rendered_prompt TEXT, error TEXT
                 );
                 CREATE TABLE scheduled_task_webhook_pending (
                   delivery_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, coalesce_key TEXT NOT NULL,
                   due_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
                   task_json TEXT NOT NULL, request_json TEXT NOT NULL, delivery_ids_json TEXT NOT NULL
                 );",
            )
            .expect("create webhook tables");
        connection
    }

    fn insert(connection: &Connection, id: &str, received_at: &str, outcome: &str, headers: &str) {
        connection
            .execute(
                "INSERT INTO scheduled_task_webhook_deliveries VALUES
                 (?1, 'task-1', ?2, 'POST', 'a=1', ?3, '{\"x\":1}', 7, 0, ?4, 1, '[\"x\"]', 'prompt', NULL)",
                rusqlite::params![id, received_at, headers, outcome],
            )
            .expect("insert delivery");
    }

    fn pending(connection: &Connection, id: &str, state: &str) {
        connection
            .execute(
                "INSERT INTO scheduled_task_webhook_pending VALUES (?1, 'task-1', 'k', 1, ?2, '{}', '{}', '[]')",
                rusqlite::params![id, state],
            )
            .expect("insert pending");
    }

    #[test]
    fn list_orders_newest_first_and_filters_new_outcomes() {
        let connection = connection();
        let headers = r#"{"content-type":"application/json","x-b":"1"}"#;
        insert(
            &connection,
            "d-1",
            "2026-01-01T00:00:00.000Z",
            "accepted",
            headers,
        );
        insert(
            &connection,
            "d-2",
            "2026-01-02T00:00:00.000Z",
            "filtered",
            headers,
        );
        insert(
            &connection,
            "d-3",
            "2026-01-02T00:00:00.000Z",
            "accepted",
            "{}",
        );
        pending(&connection, "d-1", "pending");
        pending(&connection, "d-3", "running");

        let legacy = list(&connection, "task-1", false).expect("list");
        let ids: Vec<_> = legacy["deliveries"]
            .as_array()
            .expect("array")
            .iter()
            .map(|delivery| delivery["id"].clone())
            .collect();
        assert_eq!(ids, vec![json!("d-3"), json!("d-1")]);
        assert_eq!(
            serde_json::to_string(&legacy["deliveries"][1]).expect("encode"),
            r#"{"id":"d-1","taskId":"task-1","receivedAt":"2026-01-01T00:00:00.000Z","method":"POST","contentType":"application/json","bodyBytes":7,"outcome":"accepted","signatureVerified":true,"pendingWindow":true,"missingFields":["x"],"error":null}"#
        );
        assert_eq!(legacy["deliveries"][0]["pendingWindow"], json!(false));
        assert_eq!(legacy["deliveries"][0]["contentType"], Value::Null);

        let any = list(&connection, "task-1", true).expect("list");
        assert_eq!(any["deliveries"].as_array().map(Vec::len), Some(3));
        assert_eq!(any["deliveries"][0]["id"], json!("d-3"));
        assert_eq!(any["deliveries"][1]["id"], json!("d-2"));
        assert_eq!(
            list(&connection, "other", true),
            Some(json!({ "deliveries": [] }))
        );
    }

    #[test]
    fn get_returns_detail_or_not_found() {
        let connection = connection();
        insert(
            &connection,
            "d-1",
            "2026-01-01T00:00:00.000Z",
            "accepted",
            r#"{"b":"2","a":"1"}"#,
        );
        insert(
            &connection,
            "d-2",
            "2026-01-01T00:00:00.000Z",
            "coalesced",
            "{}",
        );
        let detail = get(&connection, "task-1", "d-1", false)
            .expect("answer")
            .expect("found");
        assert_eq!(
            serde_json::to_string(&detail).expect("encode"),
            r#"{"delivery":{"id":"d-1","taskId":"task-1","receivedAt":"2026-01-01T00:00:00.000Z","method":"POST","contentType":null,"bodyBytes":7,"outcome":"accepted","signatureVerified":true,"pendingWindow":false,"missingFields":["x"],"error":null,"query":"a=1","headers":{"b":"2","a":"1"},"body":"{\"x\":1}","bodyTruncated":false,"renderedPrompt":"prompt"}}"#
        );
        let missing = json!({ "_tag": "ScheduledTaskError", "message": "Webhook delivery not found.", "taskId": "task-1" });
        assert_eq!(
            get(&connection, "task-1", "nope", false),
            Some(Err(missing.clone()))
        );
        assert_eq!(get(&connection, "task-1", "d-2", false), Some(Err(missing)));
        assert!(matches!(
            get(&connection, "task-1", "d-2", true),
            Some(Ok(_))
        ));
    }

    #[test]
    fn unreadable_headers_and_fields_fall_back_or_hand_back() {
        let connection = connection();
        insert(&connection, "d-1", "t", "accepted", r#"{"a":1}"#);
        let detail = get(&connection, "task-1", "d-1", false)
            .expect("answer")
            .expect("found");
        assert_eq!(detail["delivery"]["headers"], json!({}));
        for headers in [r#"{"1":"x"}"#, r#"{"__proto__":"x"}"#, "[]", "nope"] {
            connection
                .execute(
                    "UPDATE scheduled_task_webhook_deliveries SET headers_json = ?1",
                    [headers],
                )
                .expect("update");
            assert_eq!(get(&connection, "task-1", "d-1", false), None, "{headers}");
        }
        connection
            .execute(
                "UPDATE scheduled_task_webhook_deliveries SET headers_json = '{}', missing_fields_json = '[1]'",
                [],
            )
            .expect("update");
        let detail = get(&connection, "task-1", "d-1", false)
            .expect("answer")
            .expect("found");
        assert_eq!(detail["delivery"]["missingFields"], json!([]));
        for update in [
            "method = ' POST'",
            "body_bytes = -1",
            "body_bytes = 1.5",
            "signature_verified = 'yes'",
        ] {
            connection
                .execute(
                    &format!("UPDATE scheduled_task_webhook_deliveries SET {update}"),
                    [],
                )
                .expect("update");
            assert_eq!(list(&connection, "task-1", true), None, "{update}");
            connection
                .execute(
                    "UPDATE scheduled_task_webhook_deliveries SET method = 'POST', body_bytes = 7, signature_verified = 1",
                    [],
                )
                .expect("reset");
        }
    }

    #[test]
    fn inputs_node_would_rewrite_go_to_node() {
        assert!(is_valid_list(&json!({ "id": "t" })));
        assert!(is_valid_list(
            &json!({ "id": "t", "acceptAnyOutcome": true })
        ));
        assert!(!is_valid_list(&json!({ "id": " t" })));
        assert!(!is_valid_list(&json!({ "id": "" })));
        assert!(!is_valid_list(
            &json!({ "id": "t", "acceptAnyOutcome": null })
        ));
        assert!(!is_valid_list(&json!({})));
        assert!(is_valid_get(&json!({ "id": "t", "deliveryId": "d" })));
        assert!(!is_valid_get(&json!({ "id": "t" })));
        assert!(!is_valid_get(&json!({ "id": "t", "deliveryId": "d\n" })));
    }
}
