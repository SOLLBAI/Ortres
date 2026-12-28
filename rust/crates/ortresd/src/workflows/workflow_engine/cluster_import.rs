//! Imports unfinished workflow runs the Node engine journaled in Effect's cluster rows into this
//! engine's journal when ortresd takes over the threads.

use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::js_json;
use rusqlite::params;
use serde_json::{Value, json};

use super::journal::{ACTIVITY, CLOCK, DEFERRED, FAILED, Journal, RUN};

fn parse(text: &str) -> Option<Value> {
    js_json::parse(text)
}

fn cause_text(cause: &Value) -> String {
    if let Some(text) = cause.as_str() {
        return text.to_owned();
    }
    let Some(items) = cause.as_array() else {
        return js_json::stringify(cause).unwrap_or_default();
    };
    for item in items {
        if let Some(text) = item
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .or_else(|| item.get("message").and_then(Value::as_str))
        {
            return text.to_owned();
        }
        if item.get("_tag").and_then(Value::as_str) == Some("Interrupt") {
            return "interrupted".to_owned();
        }
    }
    js_json::stringify(cause).unwrap_or_default()
}

fn wake_millis(value: &Value) -> Option<i64> {
    if let Some(millis) = value.as_i64() {
        return Some(millis);
    }
    let text = value.as_str()?;
    text.parse::<jiff::Timestamp>()
        .ok()
        .map(|at| at.as_millisecond())
}

fn rows_for(
    connection: &rusqlite::Connection,
    run_id: &str,
    engine_tag: &str,
    key: &str,
    input_json: Option<&str>,
) -> rusqlite::Result<Vec<(&'static str, String, Value)>> {
    let mut rows: Vec<(&'static str, String, Value)> = Vec::new();
    let input = input_json.and_then(parse).unwrap_or(Value::Null);
    rows.push((
        RUN,
        String::new(),
        json!({
            "engineTag": engine_tag,
            "idempotencyKey": key,
            "input": input,
        }),
    ));

    let activities: Vec<(String, String)> = connection
        .prepare(
            "
      SELECT m.payload, r.payload FROM cluster_messages m
      JOIN cluster_replies r ON r.id = m.last_reply_id
      WHERE m.entity_id = ? AND m.tag = 'activity' AND m.entity_type LIKE 'Workflow/%'
      ORDER BY m.id
    ",
        )?
        .query_map(params![run_id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (payload, reply) in activities {
        let Some(message) = parse(&payload) else {
            continue;
        };
        let Some(name) = message.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(exit) = parse(&reply)
            .and_then(|reply| reply.get("value").cloned())
            .and_then(|value| value.get("exit").cloned())
        else {
            continue;
        };
        if exit.get("_tag").and_then(Value::as_str) == Some("Success") {
            rows.push((ACTIVITY, name.to_owned(), exit["value"].clone()));
        } else if exit.get("_tag").and_then(Value::as_str) == Some("Failure") {
            let cause = exit.get("cause").unwrap_or(&Value::Null);
            rows.push((FAILED, name.to_owned(), json!(cause_text(cause))));
        }
    }

    let deferreds: Vec<String> = connection
        .prepare(
            "
      SELECT payload FROM cluster_messages
      WHERE entity_id = ? AND tag = 'deferred' AND entity_type LIKE 'Workflow/%'
      ORDER BY id
    ",
        )?
        .query_map(params![run_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for payload in deferreds {
        let Some(message) = parse(&payload) else {
            continue;
        };
        let Some(name) = message.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name.starts_with("DurableClock/") {
            continue;
        }
        let Some(exit) = message.get("exit") else {
            continue;
        };
        if exit.get("_tag").and_then(Value::as_str) == Some("Success") {
            rows.push((DEFERRED, name.to_owned(), exit["value"].clone()));
        }
    }

    let clocks: Vec<String> = connection
        .prepare(
            "
      SELECT payload FROM cluster_messages
      WHERE entity_id = ? AND entity_type = 'Workflow/-/DurableClock' AND tag = 'run'
      ORDER BY id
    ",
        )?
        .query_map(params![run_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for payload in clocks {
        let Some(message) = parse(&payload) else {
            continue;
        };
        let Some(name) = message.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(wakes) = message.get("wakeUp").and_then(wake_millis) else {
            continue;
        };
        let name = name.strip_prefix("DurableClock/").unwrap_or(name);
        rows.push((CLOCK, name.to_owned(), json!(wakes)));
    }

    Ok(rows)
}

/// Moves every unfinished run that has no journal here from Node's cluster tables into this
/// engine's journal.
pub(crate) async fn run(sql: &SqlClient) -> rusqlite::Result<()> {
    let journal = Journal::open(sql.clone()).await?;
    let runs: Vec<(String, String, String, Option<String>, bool)> = sql
        .run(|connection| {
            connection
                .prepare(
                    "
        SELECT r.run_id, r.engine_tag, r.idempotency_key, r.input_json,
          EXISTS(
            SELECT 1 FROM workflow_engine_journal j
            WHERE j.run_id = r.run_id AND j.kind = 'run'
          )
        FROM workflow_runs r
        WHERE r.ended_at IS NULL
        ORDER BY r.started_at
      ",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()
        })
        .await?;
    for (run_id, engine_tag, key, input_json, known) in runs {
        if known {
            continue;
        }
        let rows = sql
            .run(|connection| {
                rows_for(
                    connection,
                    &run_id,
                    &engine_tag,
                    &key,
                    input_json.as_deref(),
                )
            })
            .await?;
        for (kind, name, value) in rows {
            journal.keep(&run_id, kind, &name, &value).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn database() -> rusqlite::Connection {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "
      CREATE TABLE cluster_messages (
        id INTEGER PRIMARY KEY, message_id TEXT, shard_id TEXT NOT NULL,
        entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, kind INTEGER NOT NULL,
        tag TEXT, payload TEXT, headers TEXT, trace_id TEXT, span_id TEXT,
        sampled BOOLEAN, processed BOOLEAN NOT NULL DEFAULT FALSE,
        request_id INTEGER NOT NULL, reply_id INTEGER, last_reply_id INTEGER,
        last_read TEXT, deliver_at INTEGER
      );
      CREATE TABLE cluster_replies (
        id INTEGER PRIMARY KEY, kind INTEGER, request_id INTEGER NOT NULL,
        payload TEXT NOT NULL, sequence INTEGER, acked BOOLEAN NOT NULL DEFAULT FALSE
      );
    ",
            )
            .unwrap();
        connection
    }

    fn message(
        connection: &rusqlite::Connection,
        entity_type: &str,
        entity_id: &str,
        tag: &str,
        payload: &Value,
        request: i64,
    ) {
        connection
            .execute(
                "INSERT INTO cluster_messages (id, shard_id, entity_type, entity_id, kind, tag, payload, request_id, last_reply_id) VALUES (?, 's', ?, ?, 0, ?, ?, ?, ?)",
                params![request, entity_type, entity_id, tag, payload.to_string(), request, request],
            )
            .unwrap();
    }

    fn reply(connection: &rusqlite::Connection, request: i64, payload: &Value) {
        connection
            .execute(
                "INSERT INTO cluster_replies (id, kind, request_id, payload) VALUES (?, 0, ?, ?)",
                params![request, request, payload.to_string()],
            )
            .unwrap();
    }

    #[test]
    fn imports_activity_deferred_and_clock_rows_for_a_node_run() {
        let connection = database();
        let run_id = "run-1";
        message(
            &connection,
            "Workflow/flow@1",
            run_id,
            "activity",
            &json!({ "name": "step/start", "attempt": 1 }),
            10,
        );
        reply(
            &connection,
            10,
            &json!({ "_tag": "Success", "value": { "_tag": "Complete", "exit": { "_tag": "Success", "value": 4 } } }),
        );
        message(
            &connection,
            "Workflow/flow@1",
            run_id,
            "activity",
            &json!({ "name": "step/retry", "attempt": 1 }),
            11,
        );
        reply(
            &connection,
            11,
            &json!({ "_tag": "Success", "value": { "_tag": "Complete", "exit": { "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": { "message": "try again" } }] } } }),
        );
        message(
            &connection,
            "Workflow/flow@1",
            run_id,
            "deferred",
            &json!({ "name": "wait/approve", "exit": { "_tag": "Success", "value": { "expired": false, "value": { "choice": "Yes" } } } }),
            12,
        );
        message(
            &connection,
            "Workflow/flow@1",
            run_id,
            "deferred",
            &json!({ "name": "DurableClock/sleep/nap", "exit": { "_tag": "Success", "value": null } }),
            13,
        );
        message(
            &connection,
            "Workflow/-/DurableClock",
            run_id,
            "run",
            &json!({ "name": "DurableClock/sleep/nap", "workflowName": "flow", "wakeUp": 1700000000000_i64 }),
            14,
        );

        let rows = rows_for(
            &connection,
            run_id,
            "flow@1",
            "hook:key",
            Some("{\"body\":\"x\"}"),
        )
        .unwrap();
        assert!(rows.contains(&(
            RUN,
            String::new(),
            json!({
                "engineTag": "flow@1",
                "idempotencyKey": "hook:key",
                "input": { "body": "x" },
            })
        )));
        assert!(rows.contains(&(ACTIVITY, "step/start".into(), json!(4))));
        assert!(rows.contains(&(FAILED, "step/retry".into(), json!("try again"))));
        assert!(rows.contains(&(
            DEFERRED,
            "wait/approve".into(),
            json!({ "expired": false, "value": { "choice": "Yes" } })
        )));
        assert!(rows.contains(&(CLOCK, "sleep/nap".into(), json!(1700000000000_i64))));
        assert!(
            !rows
                .iter()
                .any(|(_, name, _)| name.starts_with("DurableClock/"))
        );
    }

    #[test]
    fn skips_suspended_activity_replies_and_clock_deferreds() {
        let connection = database();
        let run_id = "run-2";
        message(
            &connection,
            "Workflow/flow@1",
            run_id,
            "activity",
            &json!({ "name": "wait/approve/open", "attempt": 1 }),
            20,
        );
        reply(
            &connection,
            20,
            &json!({ "_tag": "Success", "value": { "_tag": "Suspended", "failed": false } }),
        );
        let rows = rows_for(&connection, run_id, "flow@1", "key", None).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, RUN);
    }
}
