//! The reads of `WorkflowStore.ts` that change nothing.

use rusqlite::ToSql;

use super::rows::{SUMMARY_COLUMNS, WAIT_COLUMNS};
use super::{
    LatestThread, ReferenceRow, RunRow, RunSummaryRow, RunToEnd, RunningThread, StepRow,
    WAKE_REDONE_AFTER, WaitRow, WorkflowCounts, WorkflowRunReference, WorkflowStore, json_value,
    rows,
};
use crate::workflows::workflows::{SignalAddress, UnfinishedRun, WrittenText};

/// `runsWhere`'s filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunsWhere {
    pub workflow: Option<String>,
    pub status: Option<String>,
    pub key_prefix: Option<String>,
    /// Runs with an open question of this kind.
    pub kind: Option<String>,
    /// Runs tagged with this.
    pub tag: Option<String>,
    /// Only runs listed after this run, by id.
    pub before: Option<String>,
    /// At most this many. Defaults to 500.
    pub limit: Option<i64>,
}

impl WorkflowStore {
    async fn select<T>(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
        read: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>> {
        self.sql
            .run(|connection| rows(connection, sql, params, read))
            .await
    }

    /// Waits claimed a while ago whose runs are still not past them: their wake is redone.
    pub async fn waits_to_wake(&self) -> rusqlite::Result<Vec<WaitRow>> {
        // Before 1970 there is no text for it, and the empty text is before every claim too.
        let before = crate::iso::format(((self.clock)() - WAKE_REDONE_AFTER) as f64);
        let before = before.unwrap_or_default();
        self.select(
            &format!(
                "
        SELECT {WAIT_COLUMNS} FROM workflow_waits
        WHERE woke_json IS NOT NULL AND signalled_at <= ?
          AND run_id IN (SELECT run_id FROM workflow_runs WHERE ended_at IS NULL)
      "
            ),
            bind![before],
            WaitRow::read,
        )
        .await
    }

    /// The run's waits that were claimed and are still open, whose wakes a resume sends.
    pub async fn waits_claimed(&self, run_id: &str) -> rusqlite::Result<Vec<WaitRow>> {
        self.select(
            &format!(
                "
        SELECT {WAIT_COLUMNS} FROM workflow_waits WHERE run_id = ? AND woke_json IS NOT NULL
      "
            ),
            bind![run_id],
            WaitRow::read,
        )
        .await
    }

    /// Runs that were not ended while the run that invoked them was cancelled.
    pub async fn orphans(&self) -> rusqlite::Result<Vec<RunRow>> {
        self.select(
            "
      SELECT c.* FROM workflow_runs c
      JOIN workflow_runs p ON p.run_id = c.parent_run_id
      WHERE c.ended_at IS NULL AND p.status = 'cancelled'
    ",
            &[],
            RunRow::read,
        )
        .await
    }

    /// Runs ended before `before`, with no step still going, whose engine journal is still kept:
    /// each run's id and engine tag.
    pub async fn prunable(
        &self,
        before: &str,
        limit: i64,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        self.select(
            "
        SELECT run_id, engine_tag FROM workflow_runs r
        WHERE ended_at IS NOT NULL AND ended_at < ? AND engine_pruned_at IS NULL
          AND NOT EXISTS (
            SELECT 1 FROM workflow_steps s WHERE s.run_id = r.run_id AND s.status = 'running'
          )
        ORDER BY ended_at LIMIT ?
      ",
            bind![before, limit],
            |row| Ok((row.get("run_id")?, row.get("engine_tag")?)),
        )
        .await
    }

    /// Every run in this state (`running`, `waiting` or `paused`), however many: the sweep must
    /// not miss old ones past a page.
    pub async fn every_run(&self, status: &str) -> rusqlite::Result<Vec<RunRow>> {
        self.select(
            "SELECT * FROM workflow_runs WHERE status = ?",
            bind![status],
            RunRow::read,
        )
        .await
    }

    /// What each run that has not ended is a run of, with no limit.
    pub async fn unfinished(&self) -> rusqlite::Result<Vec<UnfinishedRun>> {
        self.select(
            "
      SELECT workflow, version FROM workflow_runs WHERE ended_at IS NULL
    ",
            &[],
            |row| {
                Ok(UnfinishedRun {
                    workflow: row.get("workflow")?,
                    version: row.get("version")?,
                })
            },
        )
        .await
    }

    /// Whether a signal with this id already woke a wait.
    pub async fn signal_seen(&self, signal_id: &str) -> rusqlite::Result<bool> {
        let seen = self
            .select(
                "
        SELECT 1 FROM workflow_signals WHERE signal_id = ?
      ",
                bind![signal_id],
                |_| Ok(()),
            )
            .await?;
        Ok(!seen.is_empty())
    }

    /// The runs this one invoked that have not ended.
    pub async fn children(&self, run_id: &str) -> rusqlite::Result<Vec<RunRow>> {
        self.select(
            "
        SELECT * FROM workflow_runs WHERE parent_run_id = ? AND ended_at IS NULL
      ",
            bind![run_id],
            RunRow::read,
        )
        .await
    }

    /// Cancelled runs whose `onEnd`, the step `step`, has not completed and may still be tried,
    /// with its tries.
    pub async fn runs_to_end(&self, step: &str, tries: i64) -> rusqlite::Result<Vec<RunToEnd>> {
        self.select(
            "
        SELECT r.*, s.attempts AS end_attempts, s.ended_at AS end_ended_at
        FROM workflow_runs r
        LEFT JOIN workflow_steps s ON s.run_id = r.run_id AND s.name = ?
        WHERE r.status = 'cancelled'
          AND (s.status IS NULL OR (s.status != 'completed' AND s.attempts < ?))
      ",
            bind![step, tries],
            RunToEnd::read,
        )
        .await
    }

    /// Cancelled runs with a step other than `except` still going: their cancel was cut short.
    pub async fn cancels_cut_short(&self, except: &str) -> rusqlite::Result<Vec<RunRow>> {
        self.select(
            "
        SELECT r.* FROM workflow_runs r
        WHERE r.status = 'cancelled' AND EXISTS (
          SELECT 1 FROM workflow_steps s
          WHERE s.run_id = r.run_id AND s.status = 'running' AND s.name != ?
        )
      ",
            bind![except],
            RunRow::read,
        )
        .await
    }

    /// Ended runs whose parent still waits to hear of it.
    pub async fn untold(&self) -> rusqlite::Result<Vec<RunRow>> {
        // CROSS JOIN keeps the few open waits outside: SQLite would otherwise read every run.
        self.select(
            "
      SELECT c.* FROM workflow_waits w
      CROSS JOIN workflow_runs c ON c.parent_run_id = w.run_id AND c.parent_wait = w.name
      WHERE w.signalled_at IS NULL AND c.ended_at IS NOT NULL
    ",
            &[],
            RunRow::read,
        )
        .await
    }

    /// The threads of agent steps still running in this run, with each step's own turn.
    pub async fn running_threads(&self, run_id: &str) -> rusqlite::Result<Vec<RunningThread>> {
        self.select(
            "
        SELECT name, thread_id, environment_id, turn_id FROM workflow_steps
        WHERE run_id = ? AND status = 'running' AND thread_id IS NOT NULL
      ",
            bind![run_id],
            |row| {
                Ok(RunningThread {
                    name: row.get("name")?,
                    thread_id: row.get("thread_id")?,
                    environment: row.get("environment_id")?,
                    turn_id: row.get("turn_id")?,
                })
            },
        )
        .await
    }

    pub async fn wait_at(&self, address: &SignalAddress) -> rusqlite::Result<Option<WaitRow>> {
        let found = match address {
            SignalAddress::Run { run_id, wait } => {
                self.select(
                    &format!(
                        "
              SELECT {WAIT_COLUMNS} FROM workflow_waits
              WHERE run_id = ? AND name = ? AND signalled_at IS NULL
            "
                    ),
                    bind![run_id, wait],
                    WaitRow::read,
                )
                .await?
            }
            SignalAddress::Workflow { workflow, channel } => {
                self.select(
                    &format!(
                        "
              SELECT {WAIT_COLUMNS} FROM workflow_waits
              WHERE workflow = ? AND key = ? AND signalled_at IS NULL
              ORDER BY opened_at LIMIT 1
            "
                    ),
                    bind![workflow, channel],
                    WaitRow::read,
                )
                .await?
            }
        };
        Ok(found.into_iter().next())
    }

    /// Every open wait on `key`, in one workflow or in all of them.
    pub async fn waits_on(
        &self,
        key: &WrittenText,
        workflow: Option<&str>,
    ) -> rusqlite::Result<Vec<WaitRow>> {
        self.select(
            &format!(
                "
        SELECT {WAIT_COLUMNS} FROM workflow_waits
        WHERE key = ? AND signalled_at IS NULL
          AND (? IS NULL OR workflow = ?)
        ORDER BY opened_at
      "
            ),
            bind![key, workflow, workflow],
            WaitRow::read,
        )
        .await
    }

    pub async fn waits_past_deadline(&self) -> rusqlite::Result<Vec<WaitRow>> {
        let at = self.now()?;
        self.select(
            &format!(
                "
        SELECT {WAIT_COLUMNS} FROM workflow_waits
        WHERE deadline IS NOT NULL AND deadline <= ? AND signalled_at IS NULL
      "
            ),
            bind![at],
            WaitRow::read,
        )
        .await
    }

    pub async fn requests(&self) -> rusqlite::Result<Vec<WaitRow>> {
        self.select(
            &format!(
                "
      SELECT {WAIT_COLUMNS} FROM workflow_waits
      WHERE request_json IS NOT NULL AND signalled_at IS NULL ORDER BY opened_at
    "
            ),
            &[],
            WaitRow::read,
        )
        .await
    }

    /// Open waits the engine ends by looking at something.
    pub async fn watches(&self) -> rusqlite::Result<Vec<WaitRow>> {
        self.select(
            &format!(
                "
      SELECT {WAIT_COLUMNS} FROM workflow_waits
      WHERE watch_json IS NOT NULL AND signalled_at IS NULL ORDER BY opened_at
    "
            ),
            &[],
            WaitRow::read,
        )
        .await
    }

    /// The thread of the run's latest agent step, if it has had one.
    pub async fn latest_thread(&self, run_id: &str) -> rusqlite::Result<Option<LatestThread>> {
        let latest = self
            .select(
                "
        SELECT thread_id, environment_id FROM workflow_steps
        WHERE run_id = ? AND thread_id IS NOT NULL
        ORDER BY started_at DESC, rowid DESC LIMIT 1
      ",
                bind![run_id],
                |row| {
                    Ok(LatestThread {
                        thread_id: row.get("thread_id")?,
                        environment_id: row.get("environment_id")?,
                    })
                },
            )
            .await?;
        Ok(latest.into_iter().next())
    }

    pub async fn counts(&self) -> rusqlite::Result<WorkflowCounts> {
        let counts = self
            .select(
                "
      SELECT
        (SELECT COUNT(*) FROM workflow_waits
          WHERE request_json IS NOT NULL AND signalled_at IS NULL) AS questions,
        (SELECT COUNT(*) FROM workflow_runs WHERE status = 'paused') AS paused,
        (SELECT COUNT(*) FROM workflow_runs WHERE ended_at IS NULL) AS active,
        (SELECT COUNT(*) FROM workflow_runs) AS total
    ",
                &[],
                |row| {
                    let (questions, paused): (i64, i64) =
                        (row.get("questions")?, row.get("paused")?);
                    Ok(WorkflowCounts {
                        needs_you: questions + paused,
                        active: row.get("active")?,
                        total: row.get("total")?,
                    })
                },
            )
            .await?;
        Ok(counts.into_iter().next().unwrap_or(WorkflowCounts {
            needs_you: 0,
            active: 0,
            total: 0,
        }))
    }

    pub async fn run(&self, run_id: &str) -> rusqlite::Result<Option<RunRow>> {
        let found = self
            .select(
                "SELECT * FROM workflow_runs WHERE run_id = ?",
                bind![run_id],
                RunRow::read,
            )
            .await?;
        Ok(found.into_iter().next())
    }

    /// The run a workflow was started as under `key`, of whichever version.
    pub async fn run_by_key(&self, workflow: &str, key: &str) -> rusqlite::Result<Option<RunRow>> {
        let found = self
            .select(
                "
        SELECT * FROM workflow_runs WHERE workflow = ? AND idempotency_key = ?
        ORDER BY started_at LIMIT 1
      ",
                bind![workflow, key],
                RunRow::read,
            )
            .await?;
        Ok(found.into_iter().next())
    }

    /// Runs by what they are a run of and what they were started as, newest first.
    pub async fn runs_where(&self, filter: &RunsWhere) -> rusqlite::Result<Vec<RunSummaryRow>> {
        let after_prefix = filter
            .key_prefix
            .as_ref()
            .map(|prefix| format!("{prefix}\u{10FFFF}"));
        // Only the filters given, so SQLite can use an index for them.
        let mut clauses: Vec<&str> = Vec::new();
        let mut given: Vec<&(dyn ToSql + Sync)> = Vec::new();
        if let Some(workflow) = &filter.workflow {
            clauses.push("workflow = ?");
            given.push(workflow);
        }
        if let Some(status) = &filter.status {
            clauses.push("status = ?");
            given.push(status);
        }
        // A range, not LIKE, which would read `%` and `_` in a key as patterns.
        if let (Some(prefix), Some(after)) = (&filter.key_prefix, &after_prefix) {
            clauses.push("idempotency_key >= ? AND idempotency_key < ?");
            given.push(prefix);
            given.push(after);
        }
        if let Some(tag) = &filter.tag {
            clauses.push("EXISTS (SELECT 1 FROM json_each(r.tags_json) WHERE json_each.value = ?)");
            given.push(tag);
        }
        if let Some(kind) = &filter.kind {
            clauses.push(
                "EXISTS (
                SELECT 1 FROM workflow_waits w
                WHERE w.run_id = r.run_id AND w.signalled_at IS NULL AND w.request_json IS NOT NULL
                  AND json_extract(w.request_json, '$.kind') = ?
              )",
            );
            given.push(kind);
        }
        if let Some(before) = &filter.before {
            clauses.push(
                "(r.started_at, r.rowid) < (
                  SELECT b.started_at, b.rowid FROM workflow_runs b WHERE b.run_id = ?
                )",
            );
            given.push(before);
        }
        let where_clause = match clauses.as_slice() {
            [] => "1=1".to_owned(),
            [clause] => (*clause).to_owned(),
            several => format!("({})", several.join(" AND ")),
        };
        let limit = filter.limit.unwrap_or(500).clamp(1, 500);
        if filter.status.is_none() && filter.tag.is_some() && filter.limit.is_none() {
            // Skipped runs are counted apart, as in the unfiltered list, so a trigger that skips
            // most of what it brings cannot push the runs that did something out of a tag's list.
            return self
                .select(
                    &format!(
                        "
        WITH matching AS (
          SELECT {SUMMARY_COLUMNS}, r.rowid AS _rowid FROM workflow_runs r
          WHERE {where_clause}
        )
        SELECT {SUMMARY_COLUMNS} FROM (
          SELECT {SUMMARY_COLUMNS} FROM matching
          WHERE NOT (status = 'skipped' AND parent_run_id IS NULL)
          ORDER BY started_at DESC, _rowid DESC LIMIT 500
        )
        UNION ALL
        SELECT {SUMMARY_COLUMNS} FROM (
          SELECT {SUMMARY_COLUMNS} FROM matching
          WHERE status = 'skipped' AND parent_run_id IS NULL
          ORDER BY started_at DESC, _rowid DESC LIMIT 500
        )
        ORDER BY started_at DESC
      "
                    ),
                    &given,
                    RunSummaryRow::read,
                )
                .await;
        }
        self.select(
            &format!(
                "
        SELECT {SUMMARY_COLUMNS} FROM workflow_runs r
        WHERE {where_clause}
        ORDER BY started_at DESC, rowid DESC LIMIT {limit}
      "
            ),
            &given,
            RunSummaryRow::read,
        )
        .await
    }

    /// Unfinished runs are always listed, however many newer runs there are.
    async fn unfinished_where(&self, status: Option<&str>) -> rusqlite::Result<Vec<RunSummaryRow>> {
        match status {
            None => {
                self.select(
                    &format!(
                        "
          SELECT {SUMMARY_COLUMNS} FROM workflow_runs
          WHERE ended_at IS NULL AND NOT (status = 'skipped' AND parent_run_id IS NULL)
          ORDER BY started_at DESC, rowid DESC
        "
                    ),
                    &[],
                    RunSummaryRow::read,
                )
                .await
            }
            Some(status) => {
                self.select(
                    &format!(
                        "
          SELECT {SUMMARY_COLUMNS} FROM workflow_runs
          WHERE ended_at IS NULL AND status = ?
          ORDER BY started_at DESC, rowid DESC
        "
                    ),
                    bind![status],
                    RunSummaryRow::read,
                )
                .await
            }
        }
    }

    async fn recent_ended(&self, status: Option<&str>) -> rusqlite::Result<Vec<RunSummaryRow>> {
        match status {
            None => {
                self.select(
                    &format!(
                        "
          SELECT {SUMMARY_COLUMNS} FROM workflow_runs
          WHERE ended_at IS NOT NULL AND NOT (status = 'skipped' AND parent_run_id IS NULL)
          ORDER BY started_at DESC, rowid DESC LIMIT 500
        "
                    ),
                    &[],
                    RunSummaryRow::read,
                )
                .await
            }
            Some(status) => {
                self.select(
                    &format!(
                        "
          SELECT {SUMMARY_COLUMNS} FROM workflow_runs
          WHERE ended_at IS NOT NULL AND status = ?
          ORDER BY started_at DESC, rowid DESC LIMIT 500
        "
                    ),
                    bind![status],
                    RunSummaryRow::read,
                )
                .await
            }
        }
    }

    pub async fn runs(&self, status: Option<&str>) -> rusqlite::Result<Vec<RunSummaryRow>> {
        match status {
            // Skipped runs are counted apart, so a trigger that skips most of what it brings does
            // not push the runs that did something out of the list.
            None => {
                let mut listed = self.unfinished_where(None).await?;
                listed.extend(self.recent_ended(None).await?);
                listed.sort_by(|a, b| b.started_at.cmp(&a.started_at));
                let skipped = self
                    .select(
                        &format!(
                            "
              SELECT {SUMMARY_COLUMNS} FROM workflow_runs
              WHERE status = 'skipped' AND parent_run_id IS NULL
              ORDER BY started_at DESC, rowid DESC LIMIT 500
            "
                        ),
                        &[],
                        RunSummaryRow::read,
                    )
                    .await?;
                listed.extend(skipped);
                listed.sort_by(|a, b| b.started_at.cmp(&a.started_at));
                Ok(listed)
            }
            Some(status) => {
                let mut listed = self.unfinished_where(Some(status)).await?;
                listed.extend(self.recent_ended(Some(status)).await?);
                listed.sort_by(|a, b| b.started_at.cmp(&a.started_at));
                Ok(listed)
            }
        }
    }

    pub async fn trigger_next(&self, trigger_id: &str) -> rusqlite::Result<Option<String>> {
        let next = self
            .select(
                "
        SELECT next_at FROM workflow_triggers WHERE trigger_id = ?
      ",
                bind![trigger_id],
                |row| row.get("next_at"),
            )
            .await?;
        Ok(next.into_iter().next())
    }

    pub async fn steps(&self, run_id: &str) -> rusqlite::Result<Vec<StepRow>> {
        self.select(
            "
        SELECT name, kind, status, attempts, detail, thread_id, environment_id, result_json,
               said, started_at, ended_at
        FROM workflow_steps WHERE run_id = ? ORDER BY started_at, rowid
      ",
            bind![run_id],
            StepRow::read,
        )
        .await
    }

    /// What the run touched, in the order it first did.
    pub async fn references(&self, run_id: &str) -> rusqlite::Result<Vec<WorkflowRunReference>> {
        let kept = self
            .select(
                "
        SELECT kind, key, address_json, title, url, state, steps_json, origin
        FROM workflow_run_references WHERE run_id = ? ORDER BY rowid
      ",
                bind![run_id],
                ReferenceRow::read,
            )
            .await?;
        kept.into_iter()
            .map(|row| {
                Ok(WorkflowRunReference {
                    address: json_value(&row.address_json)?,
                    steps: row.steps()?,
                    kind: row.kind,
                    key: row.key,
                    title: row.title,
                    url: row.url,
                    state: row.state,
                    origin: row.origin,
                })
            })
            .collect()
    }
}
