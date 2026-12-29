#![allow(clippy::too_many_arguments)]

//! Imports unfinished workflow runs the Node engine journaled in Effect's cluster rows into this
//! engine's journal when ortresd takes over the threads.

use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::js_json;
use rusqlite::params;
use serde_json::{Value, json};

use super::journal::{ACTIVITY, CLOCK, DEFERRED, Entries, FAILED, Journal, RUN};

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

fn shard_id(entity_id: &str) -> String {
    let mut hash: u32 = 5381;
    for unit in entity_id
        .encode_utf16()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        hash = hash.wrapping_mul(33) ^ u32::from(unit);
    }
    let optimized = (hash & 0xbfff_ffff) | ((hash >> 1) & 0x4000_0000);
    let shard = (optimized as i32 % 300).unsigned_abs() + 1;
    format!("default:{shard}")
}

fn stringify(value: &Value) -> rusqlite::Result<String> {
    js_json::stringify(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn export_run(
    connection: &rusqlite::Connection,
    run_id: &str,
    engine_tag: &str,
    entries: &Entries,
    next_id: &mut i64,
) -> rusqlite::Result<()> {
    let entity_type = format!("Workflow/{engine_tag}");
    let clock_type = "Workflow/-/DurableClock";
    connection.execute(
        "DELETE FROM cluster_replies WHERE request_id IN (SELECT request_id FROM cluster_messages WHERE entity_id = ? AND entity_type IN (?, ?))",
        params![run_id, entity_type, clock_type],
    )?;
    connection.execute(
        "DELETE FROM cluster_messages WHERE entity_id = ? AND entity_type IN (?, ?)",
        params![run_id, entity_type, clock_type],
    )?;
    let shard = shard_id(run_id);

    let insert_message = |entity: &str,
                          tag: &str,
                          message_id: &str,
                          payload: &Value,
                          processed: bool,
                          deliver_at: Option<i64>,
                          reply: Option<&Value>,
                          next_id: &mut i64|
     -> rusqlite::Result<()> {
        let id = *next_id;
        *next_id += 1;
        let reply_id = reply.map(|_| {
            let reply_id = *next_id;
            *next_id += 1;
            reply_id
        });
        connection.execute(
            "
      INSERT INTO cluster_messages (
        id, message_id, shard_id, entity_type, entity_id, kind, tag, payload,
        headers, processed, request_id, last_reply_id, deliver_at
      ) VALUES (?, ?, ?, ?, ?, 0, ?, ?, '{}', ?, ?, ?, ?)
    ",
            params![
                id,
                message_id,
                shard,
                entity,
                run_id,
                tag,
                stringify(payload)?,
                processed,
                id,
                reply_id,
                deliver_at,
            ],
        )?;
        if let (Some(reply_id), Some(reply)) = (reply_id, reply) {
            connection.execute(
                "INSERT INTO cluster_replies (id, kind, request_id, payload, acked) VALUES (?, 0, ?, ?, 0)",
                params![reply_id, id, stringify(reply)?],
            )?;
        }
        Ok(())
    };

    let mut sorted: Vec<(&String, &String, &Value)> = entries
        .iter()
        .map(|((kind, name), value)| (kind, name, value))
        .collect();
    sorted.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (kind, name, value) in sorted {
        match kind.as_str() {
            RUN if name.is_empty() => {
                let payload = json!({
                    "idempotencyKey": value.get("idempotencyKey").cloned().unwrap_or(Value::Null),
                    "input": value.get("input").cloned().unwrap_or(Value::Null),
                });
                let message_id = format!("{entity_type}/{run_id}/run/");
                let reply = json!({
                    "_tag": "Success",
                    "value": { "_tag": "Suspended", "cause": null },
                });
                insert_message(
                    &entity_type,
                    "run",
                    &message_id,
                    &payload,
                    true,
                    None,
                    Some(&reply),
                    next_id,
                )?;
            }
            ACTIVITY | FAILED => {
                let payload = json!({
                    "name": name,
                    "attempt": 1,
                    "withTransaction": false,
                });
                let message_id = format!("{entity_type}/{run_id}/activity/{name}/1");
                let reply = if kind == ACTIVITY {
                    json!({
                        "_tag": "Success",
                        "value": {
                            "_tag": "Complete",
                            "exit": { "_tag": "Success", "value": value },
                        },
                    })
                } else {
                    json!({
                        "_tag": "Success",
                        "value": { "_tag": "Suspended", "failed": true },
                    })
                };
                insert_message(
                    &entity_type,
                    "activity",
                    &message_id,
                    &payload,
                    true,
                    None,
                    Some(&reply),
                    next_id,
                )?;
            }
            DEFERRED => {
                let payload = json!({
                    "name": name,
                    "exit": { "_tag": "Success", "value": value },
                });
                let reply = json!({
                    "_tag": "Success",
                    "value": { "_tag": "Success", "value": value },
                });
                let message_id = format!("{entity_type}/{run_id}/deferred/{name}");
                insert_message(
                    &entity_type,
                    "deferred",
                    &message_id,
                    &payload,
                    true,
                    None,
                    Some(&reply),
                    next_id,
                )?;
            }
            CLOCK => {
                let Some(wakes) = value.as_i64() else {
                    continue;
                };
                let Some(wake_up) = jiff::Timestamp::from_millisecond(wakes).ok() else {
                    continue;
                };
                let workflow_name = engine_tag.split('@').next().unwrap_or(engine_tag);
                let payload = json!({
                    "name": name,
                    "workflowName": workflow_name,
                    "wakeUp": wake_up.to_string(),
                });
                let message_id = format!("{clock_type}/{run_id}/run/{name}");
                insert_message(
                    clock_type,
                    "run",
                    &message_id,
                    &payload,
                    false,
                    Some(wakes),
                    None,
                    next_id,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// Moves unfinished runs this engine journaled back into Node's cluster tables before Node takes
/// the threads over.
pub(crate) async fn export(sql: &SqlClient) -> rusqlite::Result<()> {
    let journal = Journal::open(sql.clone()).await?;
    let runs: Vec<(String, String)> = sql
        .run(|connection| {
            connection
                .prepare(
                    "
        SELECT r.run_id, r.engine_tag FROM workflow_runs r
        WHERE r.ended_at IS NULL AND EXISTS(
          SELECT 1 FROM workflow_engine_journal j
          WHERE j.run_id = r.run_id AND j.kind = 'run'
        )
        ORDER BY r.started_at
      ",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()
        })
        .await?;
    for (run_id, engine_tag) in runs {
        let entries = journal.load(&run_id).await?;
        sql.run(|connection| {
            let messages: i64 = connection.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM cluster_messages",
                [],
                |row| row.get(0),
            )?;
            let replies: i64 = connection.query_row(
                "SELECT COALESCE(MAX(id), 0) FROM cluster_replies",
                [],
                |row| row.get(0),
            )?;
            let mut next_id = messages.max(replies) + 1;
            export_run(connection, &run_id, &engine_tag, &entries, &mut next_id)
        })
        .await?;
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

    #[test]
    fn shard_matches_effect_sharding_for_the_sample_run() {
        assert_eq!(shard_id("23abfdadfb3fb400ca83e81120050dcd"), "default:252");
        assert_eq!(shard_id("93daee54ba55d08228888d83068a028e"), "default:24");
    }

    #[test]
    fn exports_journal_rows_that_import_back() {
        let connection = database();
        let run_id = "23abfdadfb3fb400ca83e81120050dcd";
        let mut entries = Entries::new();
        entries.insert(
            (RUN.to_owned(), String::new()),
            json!({
                "engineTag": "flow@1",
                "idempotencyKey": "hook:key",
                "input": { "body": "x" },
            }),
        );
        entries.insert((ACTIVITY.to_owned(), "step/start".to_owned()), json!(4));
        entries.insert(
            (DEFERRED.to_owned(), "wait/approve".to_owned()),
            json!({ "expired": false, "value": { "choice": "Yes" } }),
        );
        entries.insert(
            (CLOCK.to_owned(), "sleep/nap".to_owned()),
            json!(1700000000000_i64),
        );
        let mut next_id = 1;
        export_run(&connection, run_id, "flow@1", &entries, &mut next_id).unwrap();
        let messages: i64 = connection
            .query_row("SELECT COUNT(*) FROM cluster_messages", [], |row| {
                row.get(0)
            })
            .unwrap();
        let replies: i64 = connection
            .query_row("SELECT COUNT(*) FROM cluster_replies", [], |row| row.get(0))
            .unwrap();
        assert_eq!(messages, 4);
        assert_eq!(replies, 3);

        let rows = rows_for(
            &connection,
            run_id,
            "flow@1",
            "hook:key",
            Some("{\"body\":\"x\"}"),
        )
        .unwrap();
        assert!(rows.contains(&(ACTIVITY, "step/start".into(), json!(4))));
        assert!(rows.contains(&(
            DEFERRED,
            "wait/approve".into(),
            json!({ "expired": false, "value": { "choice": "Yes" } })
        )));
        assert!(rows.contains(&(CLOCK, "sleep/nap".into(), json!(1700000000000_i64))));

        // Exporting again replaces the same rows instead of duplicating them.
        export_run(&connection, run_id, "flow@1", &entries, &mut next_id).unwrap();
        let messages: i64 = connection
            .query_row("SELECT COUNT(*) FROM cluster_messages", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(messages, 4);
    }
}
