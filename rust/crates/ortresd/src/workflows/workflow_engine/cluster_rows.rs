//! Unfinished runs of Effect's `ClusterWorkflowEngine` move into this engine's journal when ortresd
//! takes over the threads; Node takes them back in `apps/server/src/workflows/ortresdJournal.ts`.
//! The side that starts an engine always does the moving, as the other may have been killed. A run
//! moves in one transaction and is only ever in one of the two.
//! `apps/server/src/workflows/workflowJournalRows.test.ts` pins the format.

use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::js_json;
use rusqlite::{Connection, Params, params};
use serde_json::{Value, json};

use crate::workflows::workflow::{Cause, text};

use super::journal::{ACTIVITY, CLOCK, DEFERRED, FAILED, Journal, RUN};

const CLOCK_ENTITY: &str = "Workflow/-/DurableClock";
const CLOCK_DEFERRED: &str = "DurableClock/";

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
