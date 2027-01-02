#![allow(dead_code)]

//! Port of `apps/server/src/workflows/WorkflowStore.ts`: what people and clients look at of a
//! workflow run, its open waits, and the signals kept for waits that are not open yet.
//!
//! A write here is bookkeeping for a run the engine already journaled. The TypeScript turns a
//! database error into a defect of the process, so callers treat an `Err` as one, not as a failure
//! of the step they are in.

/// `rusqlite::params!` for a statement that first waits for its turn on the connection: a future
/// that holds `&dyn ToSql` cannot move between threads.
macro_rules! bind {
    ($($param:expr),* $(,)?) => {
        &[$(&$param as &(dyn rusqlite::ToSql + Sync)),*] as &[&(dyn rusqlite::ToSql + Sync)]
    };
}

mod reads;
mod rows;
pub mod waits;

use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_shared::js_json;
use rusqlite::{Connection, Row, ToSql, params_from_iter};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::run_references::{ReferenceInput, WorkflowStoreReferenceNoted};
use super::workflows::RunParent;
use crate::milestones::milestone_hub::MilestoneHub;

pub use reads::RunsWhere;
pub use rows::{
    LatestThread, ReferenceRow, RunRow, RunSummaryRow, RunToEnd, RunningThread, StepRow, WaitRow,
    WorkflowCounts, WorkflowRunReference,
};
pub use waits::{MailDeliverOutcome, WaitOpened};

#[cfg(test)]
pub(super) mod tests;

/// A wake is one write away from its claim. A claim this old without its run moving had none.
const WAKE_REDONE_AFTER: i64 = 30_000;
/// Enough to read what a step said; the page that shows it is not a place for a whole report.
const STEP_RESULT_KEPT: usize = 8_000;
const DETAIL_KEPT: usize = 2_000;
const TITLE_KEPT: usize = 200;
/// Long enough for a sender's retries, short enough that the table stays small.
const SIGNAL_IDS_KEPT: i64 = 7 * 24 * 60 * 60 * 1_000;
const REFERENCE_TITLE_KEPT: usize = 300;

/// `jsonText`.
pub fn json_text(value: &Value) -> rusqlite::Result<String> {
    js_json::stringify(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// `jsonValue`.
pub fn json_value(text: &str) -> rusqlite::Result<Value> {
    js_json::parse(text).ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            "a stored value is not JSON".into(),
        )
    })
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The start of `text`, at most `kept` UTF-16 units, without half a surrogate pair.
fn cut(text: &str, kept: usize) -> &str {
    let mut units = 0;
    for (at, character) in text.char_indices() {
        units += character.len_utf16();
        if units > kept {
            return &text[..at];
        }
    }
    text
}

fn step_result_cut(text: &str) -> String {
    format!("{}…", cut(text, STEP_RESULT_KEPT))
}

/// `detailCut`.
pub fn detail_cut(text: &str) -> &str {
    cut(text, DETAIL_KEPT)
}

pub(super) fn format_iso(millis: i64) -> rusqlite::Result<String> {
    crate::iso::format(millis as f64).ok_or_else(|| {
        rusqlite::Error::ToSqlConversionFailure("the clock gives no date the store can keep".into())
    })
}

fn rows<T>(
    connection: &Connection,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    #[cfg(test)]
    tests::explain(connection, sql, params)?;
    connection
        .prepare(sql)?
        .query_map(params_from_iter(params), read)?
        .collect()
}

fn execute(
    connection: &Connection,
    sql: &str,
    params: &[&(dyn ToSql + Sync)],
) -> rusqlite::Result<usize> {
    #[cfg(test)]
    tests::explain(connection, sql, params)?;
    connection.execute(sql, params_from_iter(params))
}

/// How a transaction ends that takes back what it wrote.
enum Undone {
    /// On purpose, for the caller to answer.
    Refused,
    Sql(rusqlite::Error),
}

impl From<rusqlite::Error> for Undone {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// `changes`: an unbounded `PubSub` of the ids of runs that changed.
#[derive(Clone, Default)]
struct Changes(Arc<Mutex<Vec<UnboundedSender<String>>>>);

impl Changes {
    fn subscribe(&self) -> UnboundedReceiver<String> {
        let (sender, receiver) = unbounded_channel();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(sender);
        receiver
    }

    fn publish(&self, run_id: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|subscriber| subscriber.send(run_id.to_owned()).is_ok());
    }
}

/// Tells watchers of the last run a prune deleted, however the prune ends.
struct TellOfDeleted<'a> {
    changes: &'a Changes,
    last: Option<String>,
}

impl Drop for TellOfDeleted<'_> {
    fn drop(&mut self) {
        if let Some(last) = &self.last {
            self.changes.publish(last);
        }
    }
}

/// `runStarted`'s argument.
#[derive(Clone)]
pub struct RunStarted {
    pub run_id: String,
    pub workflow: String,
    pub version: f64,
    pub engine_tag: String,
    pub idempotency_key: String,
    pub input: Value,
    pub parent: Option<RunParent>,
}

/// `runUnpaused`'s `current`: the pause the caller worked its answer out from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentPause {
    pub pauses: i64,
    pub updated_at: String,
}

#[derive(Clone)]
pub struct WorkflowStore {
    sql: SqlClient,
    clock: Clock,
    hub: Option<MilestoneHub>,
    changes: Changes,
}

/// `make`. Without a `hub` nobody is told of milestones.
pub fn make(sql: SqlClient, clock: Clock, hub: Option<MilestoneHub>) -> WorkflowStore {
    WorkflowStore {
        sql,
        clock,
        hub,
        changes: Changes::default(),
    }
}

impl WorkflowStore {
    /// `PubSub.subscribe(changes)`: the id of every run that changes from now on.
    pub fn changes(&self) -> UnboundedReceiver<String> {
        self.changes.subscribe()
    }

    /// Says that another process, the writer of the runs, changed one.
    pub fn tell_changed(&self, run_id: &str) {
        self.changes.publish(run_id);
    }

    fn now(&self) -> rusqlite::Result<String> {
        format_iso((self.clock)())
    }

    async fn write(
        &self,
        run_id: &str,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| execute(connection, sql, params))
            .await?;
        self.changes.publish(run_id);
        Ok(())
    }

    /// Tells the milestone hub of a transition this store just wrote, under an id stable for it.
    async fn tell(&self, run_id: &str, key: &str, at: &str, news: Value) -> rusqlite::Result<()> {
        let Some(hub) = &self.hub else {
            return Ok(());
        };
        let run = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
      SELECT workflow, title, parent_run_id FROM workflow_runs WHERE run_id = ?
    ",
                    bind![run_id],
                    |row| {
                        Ok((
                            row.get::<_, String>("workflow")?,
                            row.get::<_, String>("title")?,
                            row.get::<_, Option<String>>("parent_run_id")?,
                        ))
                    },
                )
            })
            .await?;
        let Some((workflow, title, parent_run_id)) = run.into_iter().next() else {
            return Ok(());
        };
        let kind = news["type"].as_str().unwrap_or_default();
        let mut event = json!({
            "id": format!("{kind}:{key}"),
            "occurredAt": at,
            "projectId": null,
            "threadId": null,
            "parentThreadId": null,
            "actor": { "type": "system" },
            "isSubagentChild": parent_run_id.is_some(),
            "workflowRunId": run_id,
            "workflow": workflow,
            "runTitle": title,
            "parentWorkflowRunId": parent_run_id,
        });
        if let (Some(event), Value::Object(news)) = (event.as_object_mut(), news) {
            event.extend(news);
        }
        hub.publish(event);
        Ok(())
    }

    pub async fn run_started(&self, run: &RunStarted) -> rusqlite::Result<()> {
        let at = self.now()?;
        let input = json_text(&run.input)?;
        let title = format!("{} {}", run.workflow, run.idempotency_key);
        let parent = run.parent.as_ref();
        // A start under a key that already has its run changes nothing, and tells nobody.
        let inserted = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
          INSERT INTO workflow_runs (
            run_id, workflow, version, engine_tag, idempotency_key, title, status, input_json,
            parent_run_id, parent_wait, started_at, updated_at
          ) VALUES (
            ?, ?, ?, ?,
            ?, ?, 'running',
            ?, ?, ?,
            ?, ?
          )
          ON CONFLICT DO NOTHING
          RETURNING run_id
        ",
                    bind![
                        run.run_id,
                        run.workflow,
                        run.version,
                        run.engine_tag,
                        run.idempotency_key,
                        title,
                        input,
                        parent.map(|parent| &parent.run_id),
                        parent.map(|parent| &parent.wait),
                        at,
                        at,
                    ],
                    |_| Ok(()),
                )
            })
            .await?;
        if inserted.is_empty() {
            return Ok(());
        }
        self.changes.publish(&run.run_id);
        self.tell(
            &run.run_id,
            &run.run_id,
            &at,
            json!({ "type": "workflow.run_started" }),
        )
        .await
    }

    /// `status` is `running` or `waiting`.
    pub async fn run_status(
        &self,
        run_id: &str,
        status: &str,
        detail: Option<&str>,
    ) -> rusqlite::Result<()> {
        let at = self.now()?;
        self.write(
            run_id,
            "
          UPDATE workflow_runs
          SET status = ?, detail = ?, updated_at = ?
          WHERE run_id = ? AND ended_at IS NULL AND status != 'paused'
        ",
            bind![status, detail, at, run_id],
        )
        .await
    }

    /// A wait or an agent of the run is over. The run is running again, unless another it started
    /// side by side is still out, which it then waits on.
    pub async fn run_resumed(&self, run_id: &str) -> rusqlite::Result<()> {
        let at = self.now()?;
        // One statement, so two of them ending at once cannot leave the run on one that has ended.
        self.write(
            run_id,
            "
          WITH out AS (
            SELECT CASE WHEN kind IN ('agent', 'sleep') THEN kind || ' ' || name ELSE name END
              AS detail
            FROM workflow_steps
            WHERE run_id = ? AND status = 'running'
              AND kind IN ('wait', 'ask', 'agent', 'sleep')
            ORDER BY started_at, rowid LIMIT 1
          )
          UPDATE workflow_runs
          SET status = CASE WHEN EXISTS (SELECT 1 FROM out) THEN 'waiting' ELSE 'running' END,
              detail = (SELECT detail FROM out), updated_at = ?
          WHERE run_id = ? AND ended_at IS NULL AND status != 'paused'
        ",
            bind![run_id, at, run_id],
        )
        .await
    }

    /// `held` unsaid keeps what the run had: a run put back to paused is still held.
    pub async fn run_paused(
        &self,
        run_id: &str,
        detail: &str,
        held: Option<bool>,
    ) -> rusqlite::Result<()> {
        let at = self.now()?;
        let reason = detail_cut(detail);
        let held = held.map(i64::from);
        let (kept, params): (&str, Vec<&(dyn ToSql + Sync)>) = match &held {
            None => ("held", vec![&reason, &at, &run_id]),
            Some(held) => ("?", vec![&reason, held, &at, &run_id]),
        };
        let sql = format!(
            "
        UPDATE workflow_runs
        SET status = 'paused', detail = ?, pauses = pauses + 1,
          held = {kept}, updated_at = ?
        WHERE run_id = ? AND ended_at IS NULL AND status != 'paused'
        RETURNING run_id
      "
        );
        let paused = self
            .sql
            .run(|connection| rows(connection, &sql, &params, |_| Ok(())))
            .await?;
        self.changes.publish(run_id);
        if paused.is_empty() {
            return Ok(());
        }
        self.tell(
            run_id,
            &format!("{run_id}:{at}"),
            &at,
            json!({ "type": "workflow.run_paused", "reason": reason }),
        )
        .await
    }

    /// A paused run is running again. With `current`, only while that is still the pause: the
    /// sweep's deadline was worked out from it. False when the run was not changed.
    pub async fn run_unpaused(
        &self,
        run_id: &str,
        current: Option<&CurrentPause>,
    ) -> rusqlite::Result<bool> {
        let at = self.now()?;
        let resumed = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
        UPDATE workflow_runs SET status = 'running', detail = NULL, updated_at = ?
        WHERE run_id = ? AND ended_at IS NULL AND status = 'paused'
          AND (? = 1
            OR (pauses = ? AND updated_at = ?))
        RETURNING run_id
      ",
                    bind![
                        at,
                        run_id,
                        i64::from(current.is_none()),
                        current.map_or(0, |current| current.pauses),
                        current.map_or("", |current| &current.updated_at),
                    ],
                    |_| Ok(()),
                )
            })
            .await?;
        self.changes.publish(run_id);
        if resumed.is_empty() {
            return Ok(false);
        }
        self.tell(
            run_id,
            &format!("{run_id}:{at}"),
            &at,
            json!({ "type": "workflow.run_resumed" }),
        )
        .await?;
        Ok(true)
    }

    /// The person's resume has reached the engine, so the run no longer waits for one.
    pub async fn run_unheld(&self, run_id: &str) -> rusqlite::Result<()> {
        // A pause since then set its own `held`.
        self.write(
            run_id,
            "UPDATE workflow_runs SET held = 0 WHERE run_id = ? AND status != 'paused'",
            bind![run_id],
        )
        .await
    }

    /// `status` is `completed`, `stopped`, `skipped` or `cancelled`. False when another outcome
    /// was recorded first: the run ended some other way.
    pub async fn run_ended(
        &self,
        run_id: &str,
        status: &str,
        detail: Option<&str>,
        result: &Value,
    ) -> rusqlite::Result<bool> {
        let at = self.now()?;
        let result_json = json_text(result)?;
        let (ended, closed) = self
            .sql
            .with_transaction(self.sql.run(|connection| {
                let ended = rows(
                    connection,
                    "
              UPDATE workflow_runs
              SET status = ?, detail = ?, result_json = ?,
                  pauses = 0, updated_at = ?, ended_at = ?,
                  -- Only a cancelled run's cleanup reads it again; a skipped one has nothing to undo.
                  input_json = CASE
                    WHEN ? = 'skipped' AND parent_run_id IS NULL THEN NULL
                    ELSE input_json
                  END
              WHERE run_id = ? AND ended_at IS NULL
              RETURNING run_id
            ",
                    bind![status, detail, result_json, at, at, status, run_id],
                    |_| Ok(()),
                )?;
                let closed = rows(
                    connection,
                    "
              DELETE FROM workflow_waits WHERE run_id = ?
              RETURNING name, request_json, opened_at
            ",
                    bind![run_id],
                    |row| {
                        Ok((
                            row.get::<_, String>("name")?,
                            row.get::<_, Option<String>>("request_json")?.is_some(),
                            row.get::<_, String>("opened_at")?,
                        ))
                    },
                )?;
                Ok::<_, rusqlite::Error>((!ended.is_empty(), closed))
            }))
            .await?;
        self.changes.publish(run_id);
        if !ended {
            return Ok(false);
        }
        for (name, asked, opened_at) in closed {
            if !asked {
                continue;
            }
            self.tell(
                run_id,
                &format!("{run_id}:{name}:{opened_at}"),
                &at,
                json!({
                    "type": "workflow.input_resolved",
                    "step": name,
                    "resolution": "cancelled",
                }),
            )
            .await?;
        }
        self.tell(
            run_id,
            run_id,
            &at,
            json!({ "type": "workflow.run_ended", "outcome": status, "detail": detail }),
        )
        .await?;
        Ok(true)
    }

    pub async fn run_title(&self, run_id: &str, title: &str) -> rusqlite::Result<()> {
        self.write(
            run_id,
            "UPDATE workflow_runs SET title = ? WHERE run_id = ?",
            bind![cut(title, TITLE_KEPT), run_id],
        )
        .await
    }

    /// The run's tags from now on, in place of any it had.
    pub async fn run_tags(&self, run_id: &str, tags: &[String]) -> rusqlite::Result<()> {
        self.write(
            run_id,
            "UPDATE workflow_runs SET tags_json = ? WHERE run_id = ?",
            bind![json_text(&json!(tags))?, run_id],
        )
        .await
    }

    /// Marks the step running and returns how many times it has now been started. `kind` is
    /// `step`, `wait`, `agent`, `ask` or `sleep`.
    pub async fn step_started(
        &self,
        run_id: &str,
        name: &str,
        kind: &str,
    ) -> rusqlite::Result<i64> {
        let at = self.now()?;
        let attempts = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
        INSERT INTO workflow_steps (run_id, name, kind, status, attempts, started_at)
        VALUES (?, ?, ?, 'running', 1, ?)
        ON CONFLICT (run_id, name) DO UPDATE
        SET status = 'running', attempts = attempts + 1, detail = NULL, ended_at = NULL,
            started_at = excluded.started_at
        RETURNING attempts
      ",
                    bind![run_id, name, kind, at],
                    |row| row.get("attempts"),
                )
            })
            .await?;
        self.changes.publish(run_id);
        Ok(attempts.first().copied().unwrap_or(1))
    }

    /// `status` is `completed` or `failed`.
    pub async fn step_ended(
        &self,
        run_id: &str,
        name: &str,
        status: &str,
        detail: Option<&str>,
    ) -> rusqlite::Result<()> {
        let at = self.now()?;
        self.sql
            .with_transaction(self.sql.run(|connection| {
                execute(
                    connection,
                    "
              UPDATE workflow_steps
              SET status = ?, detail = ?, ended_at = ?
              WHERE run_id = ? AND name = ?
            ",
                    bind![status, detail.map(detail_cut), at, run_id, name],
                )?;
                // A step that finished is progress: the next pause is the first in a row again.
                if status == "completed" {
                    // Not while paused: a step beside the one that failed is no progress past it.
                    execute(
                        connection,
                        "
                  UPDATE workflow_runs SET pauses = 0
                  WHERE run_id = ? AND ended_at IS NULL AND status != 'paused'
                ",
                        bind![run_id],
                    )?;
                }
                Ok::<_, rusqlite::Error>(())
            }))
            .await?;
        self.changes.publish(run_id);
        Ok(())
    }

    /// Keep what a step produced for a person to read. A large value is kept as its start. `said`
    /// is what an agent said in closing, when its result is data and not that reply.
    pub async fn step_result(
        &self,
        run_id: &str,
        name: &str,
        value: &Value,
        said: Option<&str>,
    ) -> rusqlite::Result<()> {
        let full = json_text(value)?;
        let kept = if utf16_len(&full) <= STEP_RESULT_KEPT {
            full
        } else {
            json_text(&Value::String(step_result_cut(&full)))?
        };
        let words = ortres_shared::js_text::js_trim(said.unwrap_or_default());
        let kept_said = if words.is_empty() {
            None
        } else if utf16_len(words) <= STEP_RESULT_KEPT {
            Some(words.to_owned())
        } else {
            Some(step_result_cut(words))
        };
        self.sql
            .run(|connection| {
                execute(
                    connection,
                    "
        UPDATE workflow_steps SET result_json = ?, said = ?
        WHERE run_id = ? AND name = ?
      ",
                    bind![kept, kept_said, run_id, name],
                )
            })
            .await?;
        Ok(())
    }

    /// Say something about a step that is under way, such as when its sleep ends.
    pub async fn step_detail(
        &self,
        run_id: &str,
        name: &str,
        detail: &str,
    ) -> rusqlite::Result<()> {
        self.write(
            run_id,
            "UPDATE workflow_steps SET detail = ? WHERE run_id = ? AND name = ?",
            bind![detail, run_id, name],
        )
        .await
    }

    pub async fn step_thread(
        &self,
        run_id: &str,
        name: &str,
        thread_id: &str,
        environment: Option<&str>,
        turn_id: &str,
    ) -> rusqlite::Result<()> {
        self.write(
            run_id,
            "
          UPDATE workflow_steps
          SET thread_id = ?, environment_id = ?, turn_id = ?
          WHERE run_id = ? AND name = ?
        ",
            bind![thread_id, environment, turn_id, run_id, name],
        )
        .await
    }

    /// Closes steps with no agent turn, and agent steps whose turn the other side confirmed
    /// stopped. A step whose stop failed stays running so the sweep retries it.
    pub async fn steps_cancelled(
        &self,
        run_id: &str,
        except: &str,
        stopped: &[String],
    ) -> rusqlite::Result<()> {
        let at = self.now()?;
        self.write(
            run_id,
            "
          UPDATE workflow_steps SET status = 'failed', detail = 'cancelled', ended_at = ?
          WHERE run_id = ? AND status = 'running' AND name != ? AND thread_id IS NULL
        ",
            bind![at, run_id, except],
        )
        .await?;
        for name in stopped {
            self.write(
                run_id,
                "
              UPDATE workflow_steps SET status = 'failed', detail = 'cancelled', ended_at = ?
              WHERE run_id = ? AND status = 'running' AND name = ?
            ",
                bind![at, run_id, name],
            )
            .await?;
        }
        Ok(())
    }

    /// Counts one more arrival at `name` in this run and returns the count.
    pub async fn mark(&self, run_id: &str, name: &str) -> rusqlite::Result<i64> {
        let count = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
        INSERT INTO workflow_marks (run_id, name, count) VALUES (?, ?, 1)
        ON CONFLICT (run_id, name) DO UPDATE SET count = count + 1
        RETURNING count
      ",
                    bind![run_id, name],
                    |row| row.get("count"),
                )
            })
            .await?;
        Ok(count.first().copied().unwrap_or(1))
    }

    /// Whether a run for `key` started before, even when that run was pruned since.
    pub async fn opened_run_seen(&self, workflow: &str, key: &str) -> rusqlite::Result<bool> {
        let seen = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
        SELECT 1 FROM workflow_runs WHERE workflow = ? AND idempotency_key = ?
        UNION ALL
        SELECT 1 FROM workflow_opened_run_receipts
        WHERE workflow = ? AND idempotency_key = ?
        LIMIT 1
      ",
                    bind![workflow, key, workflow, key],
                    |_| Ok(()),
                )
            })
            .await?;
        Ok(!seen.is_empty())
    }

    pub async fn engine_pruned(&self, run_id: &str) -> rusqlite::Result<()> {
        let at = self.now()?;
        self.sql
            .run(|connection| {
                execute(
                    connection,
                    "
        UPDATE workflow_runs SET engine_pruned_at = ? WHERE run_id = ?
      ",
                    bind![at, run_id],
                )
            })
            .await?;
        Ok(())
    }

    /// Deletes up to `limit` skipped top-level runs per call past each workflow's latest `kept`,
    /// once their engine journal is gone, with their steps. A run that invoked others is kept.
    pub async fn prune_skipped(&self, kept: i64, limit: i64) -> rusqlite::Result<i64> {
        // Named, or SQLite picks the status index and reads every skipped run's row.
        let workflows: Vec<String> = self
            .sql
            .run(|connection| {
                rows(
                    connection,
                    "
        SELECT DISTINCT workflow FROM workflow_runs INDEXED BY workflow_runs_skipped
        WHERE status = 'skipped' AND parent_run_id IS NULL
      ",
                    &[],
                    |row| row.get("workflow"),
                )
            })
            .await?;
        let mut deleted = 0;
        // Each batch commits on its own, so a later failure must not hide the earlier deletions.
        let mut told = TellOfDeleted {
            changes: &self.changes,
            last: None,
        };
        for workflow in workflows {
            if deleted >= limit {
                break;
            }
            let ids = self
                .sql
                .run(|connection| skipped_past(connection, &workflow, kept, limit - deleted))
                .await?;
            let Some(last) = ids.last() else {
                continue;
            };
            self.sql
                .with_transaction(
                    self.sql
                        .run(|connection| delete_pruned_skipped(connection, &workflow, &ids)),
                )
                .await?;
            deleted += i64::try_from(ids.len()).unwrap_or(i64::MAX);
            told.last = Some(last.clone());
        }
        Ok(deleted)
    }

    pub async fn trigger_set(&self, trigger_id: &str, next_at: &str) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| {
                execute(
                    connection,
                    "
        INSERT INTO workflow_triggers (trigger_id, next_at) VALUES (?, ?)
        ON CONFLICT (trigger_id) DO UPDATE SET next_at = excluded.next_at
      ",
                    bind![trigger_id, next_at],
                )
            })
            .await?;
        Ok(())
    }

    /// Every trigger id saved with its next time.
    pub async fn trigger_ids(&self) -> rusqlite::Result<Vec<String>> {
        self.sql
            .run(|connection| {
                rows(
                    connection,
                    "SELECT trigger_id FROM workflow_triggers ORDER BY trigger_id",
                    &[],
                    |row| row.get("trigger_id"),
                )
            })
            .await
    }

    /// Forgets every trigger but these, so one that comes back starts over.
    pub async fn triggers_keep(&self, trigger_ids: &[String]) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| {
                let kept: Vec<String> = rows(
                    connection,
                    "SELECT trigger_id FROM workflow_triggers",
                    &[],
                    |row| row.get("trigger_id"),
                )?;
                for trigger_id in kept {
                    if trigger_ids.contains(&trigger_id) {
                        continue;
                    }
                    execute(
                        connection,
                        "DELETE FROM workflow_triggers WHERE trigger_id = ?",
                        bind![trigger_id],
                    )?;
                }
                Ok(())
            })
            .await
    }

    /// The hook's token: the one kept for it, or `fresh` from now on.
    pub async fn hook_token(&self, hook_id: &str, fresh: &str) -> rusqlite::Result<String> {
        let kept = self
            .sql
            .run(|connection| {
                execute(
                    connection,
                    "
        INSERT INTO workflow_hooks (hook_id, token) VALUES (?, ?)
        ON CONFLICT (hook_id) DO NOTHING
      ",
                    bind![hook_id, fresh],
                )?;
                rows(
                    connection,
                    "
        SELECT token FROM workflow_hooks WHERE hook_id = ?
      ",
                    bind![hook_id],
                    |row| row.get("token"),
                )
            })
            .await?;
        Ok(kept.into_iter().next().unwrap_or_else(|| fresh.to_owned()))
    }

    /// Keep that the run touched something: from a step, or with no step from what started it. A
    /// later touch of the same thing keeps what it knows that is new and adds its step.
    pub async fn reference_noted(
        &self,
        run_id: &str,
        step: Option<&str>,
        reference: &ReferenceInput,
    ) -> rusqlite::Result<()> {
        let at = self.now()?;
        let changed = self
            .sql
            .with_transaction(
                self.sql
                    .run(|connection| keep_reference(connection, run_id, step, reference, &at)),
            )
            .await?;
        if changed {
            self.changes.publish(run_id);
        }
        Ok(())
    }
}

impl WorkflowStoreReferenceNoted for WorkflowStore {
    fn reference_noted<'a>(
        &'a self,
        run_id: &'a str,
        step: Option<&'a str>,
        reference: &'a ReferenceInput,
    ) -> BoxFuture<'a, Result<(), String>> {
        async move {
            self.reference_noted(run_id, step, reference)
                .await
                .map_err(|error| error.to_string())
        }
        .boxed()
    }
}

/// The skipped runs of `workflow` that `pruneSkipped` may delete now, oldest first.
fn skipped_past(
    connection: &Connection,
    workflow: &str,
    kept: i64,
    limit: i64,
) -> rusqlite::Result<Vec<String>> {
    // rowid breaks ties: a burst of runs can share one started_at across the boundary.
    let newest = if kept == 0 {
        vec![("\u{10FFFF}".to_owned(), 0)]
    } else {
        rows(
            connection,
            "
                  SELECT started_at, rowid AS id FROM workflow_runs
                  INDEXED BY workflow_runs_skipped
                  WHERE workflow = ? AND status = 'skipped' AND parent_run_id IS NULL
                  ORDER BY started_at DESC, rowid DESC LIMIT 1 OFFSET ?
                ",
            bind![workflow, kept - 1],
            |row| {
                Ok((
                    row.get::<_, String>("started_at")?,
                    row.get::<_, i64>("id")?,
                ))
            },
        )?
    };
    let Some((started_at, id)) = newest.into_iter().next() else {
        return Ok(Vec::new());
    };
    rows(
        connection,
        "
            SELECT run_id FROM workflow_runs r INDEXED BY workflow_runs_skipped
            WHERE workflow = ? AND status = 'skipped' AND parent_run_id IS NULL
              AND (started_at, rowid) < (?, ?)
              AND ended_at IS NOT NULL AND engine_pruned_at IS NOT NULL
              AND NOT EXISTS (SELECT 1 FROM workflow_runs c WHERE c.parent_run_id = r.run_id)
            ORDER BY started_at, rowid LIMIT ?
          ",
        bind![workflow, started_at, id, limit],
        |row| row.get("run_id"),
    )
}

/// Keeps the opened-trigger keys of the runs being pruned, so their items start no second run.
fn delete_pruned_skipped(
    connection: &Connection,
    workflow: &str,
    ids: &[String],
) -> rusqlite::Result<()> {
    let prefixes = [
        format!("trigger:{workflow}/[\"issues\","),
        format!("trigger:{workflow}/[\"pullRequests\","),
    ];
    for id in ids {
        let keys: Vec<String> = rows(
            connection,
            "SELECT idempotency_key FROM workflow_runs WHERE run_id = ?",
            bind![id],
            |row| row.get("idempotency_key"),
        )?;
        for key in keys {
            if prefixes.iter().any(|prefix| key.starts_with(prefix)) {
                execute(
                    connection,
                    "INSERT INTO workflow_opened_run_receipts (workflow, idempotency_key)
                     VALUES (?, ?) ON CONFLICT DO NOTHING",
                    bind![workflow, key],
                )?;
            }
        }
    }
    delete_runs(connection, ids)
}

fn delete_runs(connection: &Connection, ids: &[String]) -> rusqlite::Result<()> {
    let places = vec!["?"; ids.len()].join(",");
    let ids: Vec<&(dyn ToSql + Sync)> = ids.iter().map(|id| id as &(dyn ToSql + Sync)).collect();
    for table in [
        "workflow_steps",
        "workflow_marks",
        "workflow_run_references",
        "workflow_runs",
    ] {
        execute(
            connection,
            &format!("DELETE FROM {table} WHERE run_id IN ({places})"),
            &ids,
        )?;
    }
    Ok(())
}

/// Whether anything about the reference is new. A touch that says nothing new is no change, so a
/// look every minute costs no list.
fn keep_reference(
    connection: &Connection,
    run_id: &str,
    step: Option<&str>,
    reference: &ReferenceInput,
    at: &str,
) -> rusqlite::Result<bool> {
    let address_json = json_text(&reference.address)?;
    // As `slice` does, this can cut a surrogate pair, whose half is stored as U+FFFD.
    let title: Vec<u16> = reference
        .title
        .encode_utf16()
        .take(REFERENCE_TITLE_KEPT)
        .collect();
    let title = String::from_utf16_lossy(&title);
    let found = rows(
        connection,
        "
              SELECT kind, key, address_json, title, url, state, steps_json, origin
              FROM workflow_run_references
              WHERE run_id = ? AND kind = ? AND key = ?
            ",
        bind![run_id, reference.kind, reference.key],
        ReferenceRow::read,
    )?;
    let Some(row) = found.into_iter().next() else {
        let steps: Vec<&str> = step.into_iter().collect();
        execute(
            connection,
            "
                INSERT INTO workflow_run_references (
                  run_id, kind, key, address_json, title, url, state, steps_json, origin, noted_at
                ) VALUES (
                  ?, ?, ?, ?, ?,
                  ?, ?,
                  ?, ?,
                  ?
                )
              ",
            bind![
                run_id,
                reference.kind,
                reference.key,
                address_json,
                title,
                reference.url,
                reference.state,
                json_text(&json!(steps))?,
                if step.is_none() { "trigger" } else { "step" },
                at,
            ],
        )?;
        return Ok(true);
    };
    let mut steps = row.steps()?;
    let mut next = row.clone();
    next.address_json = address_json;
    if !title.is_empty() {
        next.title = title;
    }
    next.url = reference.url.clone().or(next.url);
    next.state = reference.state.clone().or(next.state);
    if let Some(step) = step
        && !steps.iter().any(|kept| kept == step)
    {
        steps.push(step.to_owned());
        next.steps_json = json_text(&json!(steps))?;
    }
    if next == row {
        return Ok(false);
    }
    execute(
        connection,
        "
              UPDATE workflow_run_references
              SET address_json = ?, title = ?, url = ?,
                  state = ?, steps_json = ?
              WHERE run_id = ? AND kind = ? AND key = ?
            ",
        bind![
            next.address_json,
            next.title,
            next.url,
            next.state,
            next.steps_json,
            run_id,
            reference.kind,
            reference.key,
        ],
    )?;
    Ok(true)
}
