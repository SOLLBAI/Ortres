//! Unfinished runs move between this engine's journal and the rows of Effect's
//! `ClusterWorkflowEngine` when the owner of the threads changes. A run is in one of the two at a
//! time, moved in one transaction, so neither engine can start from an older state of it.
//! `apps/server/src/workflows/workflowJournalRows.test.ts` pins the format.

use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::js_json;
use rusqlite::{Connection, Params, params};
use serde_json::{Value, json};

use crate::workflows::workflow::{Cause, text};

use super::journal::{ACTIVITY, CLOCK, DEFERRED, Entries, FAILED, Journal, RUN};

const CLOCK_ENTITY: &str = "Workflow/-/DurableClock";
const CLOCK_DEFERRED: &str = "DurableClock/";

/// `0001_create_tables` of `SqlMessageStorage`: this server may never have run Effect's engine,
/// which makes them only when they are missing.
pub(super) const TABLES: &str = "
  CREATE TABLE IF NOT EXISTS cluster_messages (
    id INTEGER PRIMARY KEY,
    message_id TEXT,
    shard_id TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    kind INTEGER NOT NULL,
    tag TEXT,
    payload TEXT,
    headers TEXT,
    trace_id TEXT,
    span_id TEXT,
    sampled BOOLEAN,
    processed BOOLEAN NOT NULL DEFAULT FALSE,
    request_id INTEGER NOT NULL,
    reply_id INTEGER,
    last_reply_id INTEGER,
    last_read TEXT,
    deliver_at INTEGER,
    UNIQUE (message_id)
  );
  CREATE INDEX IF NOT EXISTS cluster_messages_shard_idx
  ON cluster_messages (shard_id, processed, last_read, deliver_at);
  CREATE INDEX IF NOT EXISTS cluster_messages_request_id_idx
  ON cluster_messages (request_id);
  CREATE TABLE IF NOT EXISTS cluster_replies (
    id INTEGER PRIMARY KEY,
    kind INTEGER,
    request_id INTEGER NOT NULL,
    payload TEXT NOT NULL,
    sequence INTEGER,
    acked BOOLEAN NOT NULL DEFAULT FALSE,
    UNIQUE (request_id, kind),
    UNIQUE (request_id, sequence)
  );
";

struct OpenRun {
    run_id: String,
    engine_tag: String,
}

/// The payload of a message and its last reply.
type Stored = (Value, Option<Value>);
type Rows = Vec<(&'static str, String, Value)>;

/// What Effect's engine has of a run.
#[derive(Debug, PartialEq)]
enum Found {
    Nothing,
    /// A row does not read back. Going on without it could do a finished step again.
    Damaged,
    Run(Rows),
}

fn has_table(connection: &Connection, name: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)";
    connection.query_row(sql, params![name], |row| row.get(0))
}

fn open_runs(connection: &Connection) -> rusqlite::Result<Vec<OpenRun>> {
    connection
        .prepare(
            "SELECT run_id, engine_tag FROM workflow_runs WHERE ended_at IS NULL ORDER BY started_at, rowid",
        )?
        .query_map([], |row| {
            Ok(OpenRun {
                run_id: row.get(0)?,
                engine_tag: row.get(1)?,
            })
        })?
        .collect()
}

/// `text(Cause.squash(cause))` of an encoded cause.
fn cause_text(cause: &Value) -> String {
    let reasons = cause.as_array().map(Vec::as_slice).unwrap_or_default();
    let reason = (reasons.iter())
        .find(|reason| reason["_tag"] != "Interrupt")
        .or_else(|| reasons.first());
    let Some(reason) = reason else {
        return "A step failed.".to_owned();
    };
    let error = reason.get("defect").or_else(|| reason.get("error"));
    match error {
        Some(failed) if failed["_tag"] == "StepFailed" => format!(
            "{}: {}",
            failed["step"].as_str().unwrap_or_default(),
            failed["reason"].as_str().unwrap_or_default()
        ),
        Some(error) => text(&Cause::Die(error.clone())),
        None => "A step failed.".to_owned(),
    }
}

/// The payload and the last reply of the messages with `tag` to one entity.
fn messages(
    connection: &Connection,
    entity_type: &str,
    run_id: &str,
    tag: &str,
) -> rusqlite::Result<Option<Vec<Stored>>> {
    let rows: Vec<(Option<String>, Option<String>)> = connection
        .prepare(
            "
      SELECT m.payload, r.payload FROM cluster_messages m
      LEFT JOIN cluster_replies r ON r.id = m.last_reply_id
      WHERE m.entity_type = ? AND m.entity_id = ? AND m.tag = ?
      ORDER BY m.id
    ",
        )?
        .query_map(params![entity_type, run_id, tag], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows
        .into_iter()
        .map(|(payload, reply)| {
            let payload = js_json::parse(&payload?)?;
            match reply {
                Some(reply) => Some((payload, Some(js_json::parse(&reply)?))),
                None => Some((payload, None)),
            }
        })
        .collect())
}

fn found(connection: &Connection, run: &OpenRun) -> rusqlite::Result<Found> {
    let entity_type = format!("Workflow/{}", run.engine_tag);
    let of = |entity_type: &str, tag: &str| messages(connection, entity_type, &run.run_id, tag);
    let (Some(executed), Some(activities), Some(deferreds), Some(clocks)) = (
        of(&entity_type, "run")?,
        of(&entity_type, "activity")?,
        of(&entity_type, "deferred")?,
        of(CLOCK_ENTITY, "run")?,
    ) else {
        return Ok(Found::Damaged);
    };
    let Some((payload, reply)) = executed.into_iter().next() else {
        return Ok(Found::Nothing);
    };
    let rows = rows_of(
        run,
        &payload,
        reply.as_ref(),
        &activities,
        &deferreds,
        &clocks,
    );
    Ok(rows.map_or(Found::Damaged, Found::Run))
}

fn rows_of(
    run: &OpenRun,
    payload: &Value,
    reply: Option<&Value>,
    activities: &[Stored],
    deferreds: &[Stored],
    clocks: &[Stored],
) -> Option<Rows> {
    let name_of = |payload: &Value| payload["name"].as_str().map(str::to_owned);
    let mut rows: Rows = vec![(
        RUN,
        String::new(),
        json!({
            "engineTag": run.engine_tag,
            "idempotencyKey": payload["idempotencyKey"].as_str()?,
            "input": payload.get("input")?,
        }),
    )];
    // A run that failed waits for its resume. A step's own failure is no row: the next pass,
    // which only that resume starts, does the step again.
    if let Some(reply) = reply
        && reply["value"]["failed"] == true
    {
        let cause = json!(cause_text(&reply["value"]["cause"]));
        rows.push((FAILED, String::new(), cause));
    }
    for (payload, reply) in activities {
        let name = name_of(payload)?;
        let Some(reply) = reply else {
            continue;
        };
        let exit = &reply["value"]["exit"];
        if reply["value"]["_tag"] == "Complete" && exit["_tag"] == "Success" {
            rows.push((ACTIVITY, name, exit["value"].clone()));
        } else if reply["_tag"] != "Success" || reply["value"]["_tag"] != "Suspended" {
            return None;
        }
    }
    for (payload, _) in deferreds {
        let name = name_of(payload)?;
        // A clock says by itself when it is over.
        if name.starts_with(CLOCK_DEFERRED) {
            continue;
        }
        if payload["exit"]["_tag"] != "Success" {
            return None;
        }
        rows.push((DEFERRED, name, payload["exit"]["value"].clone()));
    }
    for (payload, _) in clocks {
        let wakes = payload["wakeUp"].as_i64()?;
        rows.push((CLOCK, name_of(payload)?, json!(wakes)));
    }
    Some(rows)
}

fn forget_rows(
    connection: &Connection,
    runs: &str,
    params: impl Params + Copy,
) -> rusqlite::Result<()> {
    connection.execute(
        &format!(
            "DELETE FROM cluster_replies WHERE request_id IN (
               SELECT request_id FROM cluster_messages
               WHERE entity_type LIKE 'Workflow/%' AND entity_id IN ({runs}))"
        ),
        params,
    )?;
    connection.execute(
        &format!(
            "DELETE FROM cluster_messages
             WHERE entity_type LIKE 'Workflow/%' AND entity_id IN ({runs})"
        ),
        params,
    )?;
    Ok(())
}

const ENDED_RUNS: &str = "SELECT run_id FROM workflow_runs WHERE ended_at IS NOT NULL";

fn text_of(value: &Value) -> rusqlite::Result<String> {
    js_json::stringify(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn is_journaled(connection: &Connection, run_id: &str) -> rusqlite::Result<bool> {
    let sql = "SELECT EXISTS(SELECT 1 FROM workflow_engine_journal WHERE run_id = ? AND kind = ?)";
    connection.query_row(sql, params![run_id, RUN], |row| row.get(0))
}

fn take_run(connection: &Connection, run: &OpenRun) -> rusqlite::Result<()> {
    if is_journaled(connection, &run.run_id)? {
        return Ok(());
    }
    let rows = match found(connection, run)? {
        Found::Run(rows) => rows,
        Found::Nothing => return Ok(()),
        Found::Damaged => {
            // It stays there, and this engine pauses it as one it cannot read.
            tracing::warn!(
                run_id = run.run_id,
                "Could not read Node's rows of a workflow run"
            );
            return Ok(());
        }
    };
    // A step that outlived the last owner's end may have written its result here. It holds, unless
    // the step was done again since.
    connection.execute(
        "DELETE FROM workflow_engine_journal WHERE run_id = ? AND kind != ?",
        params![run.run_id, ACTIVITY],
    )?;
    for (kind, name, value) in rows {
        connection.execute(
            "
      INSERT OR REPLACE INTO workflow_engine_journal (run_id, kind, name, value_json)
      VALUES (?, ?, ?, ?)
    ",
            params![run.run_id, kind, name, text_of(&value)?],
        )?;
    }
    forget_rows(connection, "?", params![run.run_id])
}

/// Moves what Node's engine kept of the open runs into this engine's journal.
pub(crate) async fn take(sql: &SqlClient) -> rusqlite::Result<()> {
    Journal::open(sql.clone()).await?;
    let runs = sql.run(|connection| {
        if !has_table(connection, "cluster_messages")? {
            return Ok(Vec::new());
        }
        open_runs(connection)
    });
    for run in runs.await? {
        sql.run(|connection| in_transaction(connection, |open| take_run(open, &run)))
            .await?;
    }
    sql.run(|connection| {
        if !has_table(connection, "cluster_messages")? {
            return Ok(());
        }
        in_transaction(connection, |open| forget_rows(open, ENDED_RUNS, []))
    })
    .await
}

fn in_transaction<T>(
    connection: &Connection,
    work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let behavior = rusqlite::TransactionBehavior::Immediate;
    let open = rusqlite::Transaction::new_unchecked(connection, behavior)?;
    let done = work(&open)?;
    open.commit()?;
    Ok(done)
}

/// `Sharding.getShardId`, with the 300 shards of the default configuration.
fn shard_id(entity_id: &str) -> String {
    let units: Vec<u16> = entity_id.encode_utf16().collect();
    let hash = units.iter().rev().fold(5381_u32, |hash, unit| {
        hash.wrapping_mul(33) ^ u32::from(*unit)
    });
    let optimized = (hash & 0xbfff_ffff) | ((hash >> 1) & 0x4000_0000);
    let shard = (optimized.cast_signed() % 300).unsigned_abs() + 1;
    format!("default:{shard}")
}

struct Message<'a> {
    entity_type: &'a str,
    tag: &'a str,
    primary_key: String,
    payload: Value,
    deliver_at: Option<i64>,
    /// With one, the message is dealt with.
    reply: Option<Value>,
}

/// Writes one run's messages, with ids after every one there is: Effect's own grow with time.
struct Outbox<'a> {
    connection: &'a Connection,
    run_id: &'a str,
    shard: String,
    next_id: i64,
}

impl<'a> Outbox<'a> {
    fn open(connection: &'a Connection, run_id: &'a str) -> rusqlite::Result<Self> {
        let last: i64 = connection.query_row(
            "SELECT MAX(
               (SELECT COALESCE(MAX(id), 0) FROM cluster_messages),
               (SELECT COALESCE(MAX(id), 0) FROM cluster_replies))",
            [],
            |row| row.get(0),
        )?;
        Ok(Self {
            connection,
            run_id,
            shard: shard_id(run_id),
            next_id: last + 1,
        })
    }

    fn send(&mut self, message: Message) -> rusqlite::Result<()> {
        let id = self.next_id;
        let reply_id = message.reply.is_some().then_some(id + 1);
        self.next_id += 2;
        self.connection.execute(
            "
      INSERT INTO cluster_messages (
        id, message_id, shard_id, entity_type, entity_id, kind, tag, payload,
        headers, processed, request_id, last_reply_id, deliver_at
      ) VALUES (?, ?, ?, ?, ?, 0, ?, ?, '{}', ?, ?, ?, ?)
    ",
            params![
                id,
                format!(
                    "{}/{}/{}/{}",
                    message.entity_type, self.run_id, message.tag, message.primary_key
                ),
                self.shard,
                message.entity_type,
                self.run_id,
                message.tag,
                text_of(&message.payload)?,
                reply_id.is_some(),
                id,
                reply_id,
                message.deliver_at,
            ],
        )?;
        if let Some(reply) = message.reply {
            self.connection.execute(
                "INSERT INTO cluster_replies (id, kind, request_id, payload) VALUES (?, 0, ?, ?)",
                params![reply_id, id, text_of(&reply)?],
            )?;
        }
        Ok(())
    }
}

fn succeeded(value: Value) -> Value {
    json!({ "_tag": "Success", "value": value })
}

fn deferred<'a>(entity_type: &'a str, name: String, value: &Value) -> Message<'a> {
    let exit = succeeded(value.clone());
    Message {
        entity_type,
        tag: "deferred",
        payload: json!({ "name": name, "exit": exit }),
        primary_key: name,
        deliver_at: None,
        reply: Some(succeeded(exit)),
    }
}

fn give_run(
    connection: &Connection,
    run: &OpenRun,
    entries: &Entries,
    now: i64,
) -> rusqlite::Result<()> {
    let entity_type = format!("Workflow/{}", run.engine_tag);
    let get = |kind: &str| entries.get(&(kind.to_owned(), String::new()));
    let Some(executed) = get(RUN) else {
        return Ok(());
    };
    forget_rows(connection, "?", params![run.run_id])?;
    let mut outbox = Outbox::open(connection, &run.run_id)?;
    let failed = (entries.iter()).find(|((kind, _), _)| kind == FAILED);
    outbox.send(Message {
        entity_type: &entity_type,
        tag: "run",
        primary_key: String::new(),
        payload: json!({
            "idempotencyKey": executed["idempotencyKey"],
            "input": executed["input"],
        }),
        deliver_at: None,
        // Without a reply the engine goes over the body again, and takes what came meanwhile. A
        // failed run must not do that before someone resumes it.
        reply: failed.map(|(_, cause)| {
            let message = cause.as_str().unwrap_or_default();
            succeeded(json!({
                "_tag": "Suspended",
                "cause": [{ "_tag": "Die", "defect": { "name": "Error", "message": message } }],
                "failed": true,
            }))
        }),
    })?;
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_by_key(|(at, _)| *at);
    for ((kind, name), value) in sorted {
        let message = match kind.as_str() {
            ACTIVITY => Message {
                entity_type: &entity_type,
                tag: "activity",
                primary_key: format!("{name}/1"),
                payload: json!({ "name": name, "attempt": 1, "withTransaction": false }),
                deliver_at: None,
                reply: Some(succeeded(
                    json!({ "_tag": "Complete", "exit": succeeded(value.clone()) }),
                )),
            },
            DEFERRED => deferred(&entity_type, name.clone(), value),
            CLOCK => {
                let Some(wakes) = value.as_i64() else {
                    continue;
                };
                if wakes <= now {
                    let name = format!("{CLOCK_DEFERRED}{name}");
                    outbox.send(deferred(&entity_type, name, &Value::Null))?;
                    continue;
                }
                Message {
                    entity_type: CLOCK_ENTITY,
                    tag: "run",
                    primary_key: name.clone(),
                    payload: json!({
                        "name": name,
                        "workflowName": run.engine_tag,
                        "wakeUp": wakes,
                    }),
                    deliver_at: Some(wakes),
                    reply: None,
                }
            }
            _ => continue,
        };
        outbox.send(message)?;
    }
    connection.execute(
        "DELETE FROM workflow_engine_journal WHERE run_id = ?",
        params![run.run_id],
    )?;
    Ok(())
}

/// Moves this engine's journal of the open runs into the rows Node's engine goes on from.
pub(crate) async fn give(sql: &SqlClient, now: i64) -> rusqlite::Result<()> {
    let journaled = sql.run(|connection| has_table(connection, "workflow_engine_journal"));
    if !journaled.await? {
        return Ok(());
    }
    let journal = Journal::open(sql.clone()).await?;
    let runs = sql.run(|connection| {
        let mut kept = Vec::new();
        for run in open_runs(connection)? {
            if is_journaled(connection, &run.run_id)? {
                kept.push(run);
            }
        }
        if !kept.is_empty() {
            connection.execute_batch(TABLES)?;
        }
        Ok::<_, rusqlite::Error>(kept)
    });
    for run in runs.await? {
        let entries = journal.load(&run.run_id).await?;
        sql.run(|connection| {
            in_transaction(connection, |open| give_run(open, &run, &entries, now))
        })
        .await?;
    }
    let forget = format!("DELETE FROM workflow_engine_journal WHERE run_id IN ({ENDED_RUNS})");
    sql.run(|connection| connection.execute(&forget, []).map(drop))
        .await
}
