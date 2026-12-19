#![allow(dead_code)]
//! Port of `apps/server/src/scheduledTasks/webhookDedupe.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::webhook_template::{WebhookRequest, render_webhook_prompt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledTaskError {
    pub message: String,
    pub cause: String,
}

pub fn dedupe_error(cause: &str) -> ScheduledTaskError {
    ScheduledTaskError {
        message: "Could not persist webhook dedupe state.".to_owned(),
        cause: cause.to_owned(),
    }
}

fn key(template: Option<&str>, request: &WebhookRequest) -> String {
    let Some(template) = template else {
        return String::new();
    };
    let rendered = render_webhook_prompt(template, request, "", true);
    if !rendered.missing.is_empty() || rendered.prompt.is_empty() {
        return String::new();
    }
    hex::encode(Sha256::digest(rendered.prompt.as_bytes()))
}

pub fn release_webhook_replay(conn: &Connection, delivery_id: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM scheduled_task_webhook_replay_keys WHERE delivery_id = ?1",
        params![delivery_id],
    )
    .map(|_| ())
    .map_err(|error| error.to_string())
}

fn has_replay_key(
    conn: &Connection,
    task_id: &str,
    replay_key: &str,
    now: i64,
) -> Result<bool, String> {
    if replay_key.is_empty() {
        return Ok(false);
    }
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM scheduled_task_webhook_replay_keys
    WHERE task_id = ?1 AND replay_key = ?2 AND expires_at > ?3",
            params![task_id, replay_key, now],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    Ok(found.is_some())
}

fn claim_replay_key(
    conn: &Connection,
    task_id: &str,
    replay_key: &str,
    delivery_id: &str,
    now: i64,
) -> Result<(), String> {
    if replay_key.is_empty() {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM scheduled_task_webhook_replay_keys WHERE expires_at <= ?1",
        params![now],
    )
    .map_err(|error| error.to_string())?;
    conn.execute(
        "INSERT INTO scheduled_task_webhook_replay_keys (task_id, replay_key, delivery_id, expires_at)
    VALUES (?1, ?2, ?3, ?4)",
        params![
            task_id,
            replay_key,
            delivery_id,
            now + 7 * 24 * 60 * 60 * 1000
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRequestJson {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body_text: String,
}

pub fn encode_pending_request(request: &PendingRequestJson) -> Result<String, String> {
    let mut headers = Map::new();
    for (name, value) in &request.headers {
        headers.insert(name.clone(), Value::String(value.clone()));
    }
    let mut object = Map::new();
    object.insert("method".to_owned(), Value::String(request.method.clone()));
    object.insert("path".to_owned(), Value::String(request.path.clone()));
    object.insert("query".to_owned(), Value::String(request.query.clone()));
    object.insert("headers".to_owned(), Value::Object(headers));
    object.insert(
        "bodyText".to_owned(),
        Value::String(request.body_text.clone()),
    );
    serde_json::to_string(&Value::Object(object)).map_err(|error| error.to_string())
}

pub fn decode_pending_request(text: &str) -> Result<PendingRequestJson, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "Expected pending request object".to_owned())?;
    let string = |key: &str| -> Result<String, String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("Missing or invalid {key}"))
    };
    let mut headers = Vec::new();
    let header_object = object
        .get("headers")
        .and_then(Value::as_object)
        .ok_or_else(|| "Missing or invalid headers".to_owned())?;
    for (name, value) in header_object {
        headers.push((
            name.clone(),
            value
                .as_str()
                .ok_or_else(|| "Invalid header value".to_owned())?
                .to_owned(),
        ));
    }
    Ok(PendingRequestJson {
        method: string("method")?,
        path: string("path")?,
        query: string("query")?,
        headers,
        body_text: string("bodyText")?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTaskJson(pub String);

pub fn encode_pending_task(task: &Value) -> Result<String, String> {
    serde_json::to_string(task).map_err(|error| error.to_string())
}

pub fn decode_pending_task(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|error| error.to_string())
}

fn task_id(task: &Value) -> Result<&str, String> {
    task.get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing scheduled task id".to_owned())
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn accept_webhook_dedupe(
    conn: &Connection,
    task: &Value,
    request: &WebhookRequest,
    delivery_id: &str,
    now: i64,
    reserve: Option<&mut dyn FnMut() -> Result<(), String>>,
    reserve_coalesced_log: Option<&mut dyn FnMut() -> Result<bool, String>>,
    check_capacity: Option<&mut dyn FnMut() -> Result<(), String>>,
    replace_delivery_request: Option<&mut dyn FnMut(&str) -> Result<(), String>>,
) -> Result<&'static str, String> {
    let task_id = task_id(task)?;
    let dedupe = if task
        .get("schedule")
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        == Some("webhook")
    {
        task.get("schedule").and_then(|s| s.get("dedupe"))
    } else {
        None
    };
    let Some(dedupe) = dedupe else {
        return Ok("run");
    };
    let replay_key = key(dedupe.get("replayKey").and_then(Value::as_str), request);
    if has_replay_key(conn, task_id, &replay_key, now)? {
        return Ok("duplicate");
    }
    let coalesce_key = key(dedupe.get("coalesceKey").and_then(Value::as_str), request);
    if coalesce_key.is_empty() {
        return Ok("run");
    }
    let pending_delivery: Option<String> = conn
        .query_row(
            "SELECT delivery_id FROM scheduled_task_webhook_pending
    WHERE task_id = ?1 AND coalesce_key = ?2 AND state = 'pending' AND due_at > ?3",
            params![task_id, coalesce_key, now],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?;
    let mut reserve = reserve;
    let mut reserve_coalesced_log = reserve_coalesced_log;
    let mut check_capacity = check_capacity;
    let mut replace_delivery_request = replace_delivery_request;
    let log_coalesced = if pending_delivery.is_some() {
        match reserve_coalesced_log.as_mut() {
            Some(function) => function()?,
            None => true,
        }
    } else {
        true
    };
    if pending_delivery.is_none() {
        if let Some(function) = check_capacity.as_mut() {
            function()?;
        }
        if let Some(function) = reserve.as_mut() {
            function()?;
        }
    }
    let owner = pending_delivery
        .clone()
        .unwrap_or_else(|| delivery_id.to_owned());
    claim_replay_key(conn, task_id, &replay_key, &owner, now)?;
    let request_json = encode_pending_request(&PendingRequestJson {
        method: request.method.clone(),
        path: request.path.clone(),
        query: request.query.clone(),
        headers: request.headers.clone(),
        body_text: request.body_text.clone(),
    })?;
    if let Some(pending_id) = pending_delivery {
        conn.execute(
            "UPDATE scheduled_task_webhook_pending SET request_json = ?1,
      delivery_ids_json = json_insert(delivery_ids_json, '$[#]', ?2) WHERE delivery_id = ?3",
            params![request_json, delivery_id, pending_id],
        )
        .map_err(|error| error.to_string())?;
        if let Some(function) = replace_delivery_request.as_mut() {
            function(&pending_id)?;
        }
        return Ok(if log_coalesced {
            "coalesced"
        } else {
            "coalesced_unlogged"
        });
    }
    conn.execute(
        "UPDATE scheduled_task_webhook_pending SET state = 'dispatching'
    WHERE task_id = ?1 AND coalesce_key = ?2 AND state = 'pending' AND due_at <= ?3",
        params![task_id, coalesce_key, now],
    )
    .map_err(|error| error.to_string())?;
    let window_seconds = dedupe
        .get("coalesceWindowSeconds")
        .and_then(Value::as_i64)
        .unwrap_or(120);
    let task_json = encode_pending_task(task)?;
    conn.execute(
        "INSERT INTO scheduled_task_webhook_pending (delivery_id, task_id, coalesce_key, due_at, task_json, request_json, delivery_ids_json)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, json_array(?7))",
        params![
            delivery_id,
            task_id,
            coalesce_key,
            now + window_seconds * 1000,
            task_json,
            request_json,
            delivery_id
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok("pending")
}

pub fn accept_immediate_webhook_dedupe(
    conn: &Connection,
    task: &Value,
    request: &WebhookRequest,
    delivery_id: &str,
    now: i64,
    reserve: Option<&mut dyn FnMut() -> Result<(), String>>,
) -> Result<&'static str, String> {
    let task_id = task_id(task)?;
    let replay_template = if task
        .get("schedule")
        .and_then(|s| s.get("type"))
        .and_then(Value::as_str)
        == Some("webhook")
    {
        task.get("schedule")
            .and_then(|s| s.get("dedupe"))
            .and_then(|d| d.get("replayKey"))
            .and_then(Value::as_str)
    } else {
        None
    };
    let replay_key = key(replay_template, request);
    if has_replay_key(conn, task_id, &replay_key, now)? {
        return Ok("duplicate");
    }
    if let Some(reserve) = reserve {
        reserve()?;
    }
    claim_replay_key(conn, task_id, &replay_key, delivery_id, now)?;
    Ok("run")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request(method: &str, path: &str) -> WebhookRequest {
        WebhookRequest {
            method: method.to_owned(),
            path: path.to_owned(),
            query: "a=1".to_owned(),
            headers: vec![("x-id".to_owned(), "42".to_owned())],
            body_text: "{}".to_owned(),
        }
    }

    fn memory_db() -> Connection {
        let conn = Connection::open_in_memory().expect("memory db");
        conn.execute_batch(
            "CREATE TABLE scheduled_task_webhook_replay_keys (task_id TEXT, replay_key TEXT, delivery_id TEXT, expires_at INTEGER);
             CREATE TABLE scheduled_task_webhook_pending (delivery_id TEXT, task_id TEXT, coalesce_key TEXT, due_at INTEGER, task_json TEXT, request_json TEXT, delivery_ids_json TEXT, state TEXT DEFAULT 'pending');",
        )
        .expect("schema");
        conn
    }

    #[test]
    fn key_returns_empty_without_template_or_with_missing_or_empty_prompt() {
        let req = request("POST", "/hook");
        assert_eq!(key(None, &req), "");
        assert_eq!(key(Some("{{body.missing}}"), &req), "");
        assert_eq!(key(Some(""), &req), "");
        let mut body = req.clone();
        body.body_text = "{\"id\":\"abc\"}".to_owned();
        let rendered = render_webhook_prompt("{{body}}", &body, "", true);
        assert_eq!(
            key(Some("{{body}}"), &body),
            hex::encode(Sha256::digest(rendered.prompt.as_bytes()))
        );
        assert_eq!(key(Some("{{body}}"), &body).len(), 64);
    }

    #[test]
    fn pending_request_round_trips_preserving_header_order() {
        let request_json = PendingRequestJson {
            method: "POST".to_owned(),
            path: "/hook".to_owned(),
            query: "a=1".to_owned(),
            headers: vec![
                ("x-first".to_owned(), "1".to_owned()),
                ("x-second".to_owned(), "2".to_owned()),
            ],
            body_text: "{\"ok\":true}".to_owned(),
        };
        let encoded = encode_pending_request(&request_json).expect("encode");
        assert_eq!(
            encoded,
            r#"{"method":"POST","path":"/hook","query":"a=1","headers":{"x-first":"1","x-second":"2"},"bodyText":"{\"ok\":true}"}"#
        );
        assert_eq!(
            decode_pending_request(&encoded).expect("decode"),
            request_json
        );
        assert!(decode_pending_request("not json").is_err());
    }

    #[test]
    fn pending_task_round_trips_json() {
        let task = json!({"id": "task-1", "schedule": {"type": "webhook"}});
        let encoded = encode_pending_task(&task).expect("encode");
        assert_eq!(decode_pending_task(&encoded).expect("decode"), task);
        assert!(decode_pending_task("{").is_err());
    }

    #[test]
    fn dedupe_error_uses_the_typescript_message() {
        let error = dedupe_error("disk full");
        assert_eq!(error.message, "Could not persist webhook dedupe state.");
        assert_eq!(error.cause, "disk full");
    }

    #[test]
    fn replay_keys_claim_check_and_release() {
        let conn = memory_db();
        assert!(!has_replay_key(&conn, "task-1", "rk", 100).expect("check"));
        claim_replay_key(&conn, "task-1", "rk", "delivery-1", 100).expect("claim");
        assert!(has_replay_key(&conn, "task-1", "rk", 100).expect("check"));
        assert!(
            !has_replay_key(&conn, "task-1", "rk", 100 + 7 * 24 * 60 * 60 * 1000).expect("expired")
        );
        release_webhook_replay(&conn, "delivery-1").expect("release");
        assert!(!has_replay_key(&conn, "task-1", "rk", 100).expect("released"));
        claim_replay_key(&conn, "task-1", "", "delivery-2", 100).expect("empty noop");
        assert!(!has_replay_key(&conn, "task-1", "", 100).expect("empty check"));
    }

    #[test]
    fn accept_webhook_dedupe_without_dedupe_runs() {
        let conn = memory_db();
        let task = json!({"id": "task-1", "schedule": {"type": "webhook"}});
        assert_eq!(
            accept_webhook_dedupe(
                &conn,
                &task,
                &request("POST", "/hook"),
                "delivery-1",
                100,
                None,
                None,
                None,
                None
            )
            .expect("run"),
            "run"
        );
    }

    #[test]
    fn accept_webhook_dedupe_pends_then_coalesces_and_deduplicates() {
        let conn = memory_db();
        let task = json!({"id": "task-1", "prompt": "Run {{body.id}}", "schedule": {"type": "webhook", "dedupe": {"replayKey": "{{body.id}}", "coalesceKey": "{{body.id}}", "coalesceWindowSeconds": 60}}});
        let mut body = request("POST", "/hook");
        body.body_text = "{\"id\":\"abc\"}".to_owned();
        let reserved = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reserved_for = std::sync::Arc::clone(&reserved);
        let mut reserve = move || {
            reserved_for.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };
        let capacity = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let capacity_for = std::sync::Arc::clone(&capacity);
        let mut check_capacity = move || {
            capacity_for.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };
        let first = accept_webhook_dedupe(
            &conn,
            &task,
            &body,
            "delivery-1",
            1_000,
            Some(&mut reserve),
            None,
            Some(&mut check_capacity),
            None,
        )
        .expect("pending");
        assert_eq!(first, "pending");
        assert_eq!(
            (
                reserved.load(std::sync::atomic::Ordering::SeqCst),
                capacity.load(std::sync::atomic::Ordering::SeqCst),
            ),
            (1, 1)
        );
        assert_eq!(
            accept_webhook_dedupe(
                &conn,
                &task,
                &body,
                "delivery-2",
                1_001,
                Some(&mut reserve),
                None,
                None,
                None
            )
            .expect("duplicate"),
            "duplicate"
        );
        let mut replaced: Option<String> = None;
        let mut replace = |owner: &str| {
            replaced = Some(owner.to_owned());
            Ok(())
        };
        let mut log = || Ok(true);
        let other_body = WebhookRequest {
            body_text: "{\"id\":\"abc\"}".to_owned(),
            method: "PUT".to_owned(),
            ..body.clone()
        };
        let _ = other_body;
        // Same coalesce key and replay key already claimed: a fresh replay key requires a template that changes.
        let task2 = json!({"id": "task-1", "prompt": "Run {{body.id}}", "schedule": {"type": "webhook", "dedupe": {"coalesceKey": "{{body.id}}", "coalesceWindowSeconds": 60}}});
        let second = accept_webhook_dedupe(
            &conn,
            &task2,
            &body,
            "delivery-2",
            1_002,
            Some(&mut reserve),
            Some(&mut log),
            None,
            Some(&mut replace),
        )
        .expect("coalesced");
        assert_eq!(second, "coalesced");
        assert_eq!(replaced.as_deref(), Some("delivery-1"));
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM scheduled_task_webhook_pending",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn accept_immediate_dedupe_claims_then_detects_duplicate() {
        let conn = memory_db();
        let task = json!({"id": "task-1", "schedule": {"type": "webhook", "dedupe": {"replayKey": "{{body.id}}"}}});
        let mut body = request("POST", "/hook");
        body.body_text = "{\"id\":\"abc\"}".to_owned();
        let reserved = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reserved_for = std::sync::Arc::clone(&reserved);
        let mut reserve = move || {
            reserved_for.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        };
        assert_eq!(
            accept_immediate_webhook_dedupe(
                &conn,
                &task,
                &body,
                "delivery-1",
                100,
                Some(&mut reserve)
            )
            .expect("run"),
            "run"
        );
        assert_eq!(reserved.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            accept_immediate_webhook_dedupe(
                &conn,
                &task,
                &body,
                "delivery-2",
                101,
                Some(&mut reserve)
            )
            .expect("duplicate"),
            "duplicate"
        );
        assert_eq!(reserved.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
