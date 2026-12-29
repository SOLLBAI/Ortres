//! What `ClusterWorkflowEngine` keeps of a run for `WorkflowEngine.ts`: the result of every activity
//! that worked, the value of every deferred, and when every clock wakes. The table is this server's
//! own: the Node server's journal is Effect's, and `cluster_rows` moves runs between the two.

use std::collections::HashMap;

use ortres_orchestration::sql_client::SqlClient;
use ortres_shared::js_json;
use rusqlite::params;
use serde_json::Value;

pub(super) const RUN: &str = "run";
pub(super) const ACTIVITY: &str = "activity";
/// An activity that failed, which only a resume runs again. An empty name is the body itself.
pub(super) const FAILED: &str = "failed";
pub(super) const DEFERRED: &str = "deferred";
pub(super) const CLOCK: &str = "clock";
pub(super) const DONE: &str = "done";

const DAMAGED: &str =
    "A saved result of this run cannot be read. Resuming the run does that step again.";

pub(super) type Entries = HashMap<(String, String), Value>;

#[derive(Clone)]
pub(super) struct Journal {
    sql: SqlClient,
}

impl Journal {
    pub(super) async fn open(sql: SqlClient) -> rusqlite::Result<Self> {
        sql.run(|connection| {
            connection.execute_batch(
                "
      CREATE TABLE IF NOT EXISTS workflow_engine_journal (
        run_id TEXT NOT NULL,
        kind TEXT NOT NULL,
        name TEXT NOT NULL,
        value_json TEXT NOT NULL,
        PRIMARY KEY (run_id, kind, name)
      )
    ",
            )
        })
        .await?;
        Ok(Self { sql })
    }

    /// The first value stays, unless it cannot be read.
    pub(super) async fn keep(
        &self,
        run_id: &str,
        kind: &str,
        name: &str,
        value: &Value,
    ) -> rusqlite::Result<()> {
        let value = js_json::stringify(value)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        self.sql
            .run(|connection| {
                connection.execute(
                    "
        INSERT INTO workflow_engine_journal (run_id, kind, name, value_json)
        VALUES (?, ?, ?, ?)
        ON CONFLICT DO UPDATE SET value_json = excluded.value_json WHERE NOT json_valid(value_json)
      ",
                    params![run_id, kind, name, value],
                )
            })
            .await?;
        Ok(())
    }

    pub(super) async fn forget(&self, run_id: &str, kind: &str) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| {
                connection.execute(
                    "DELETE FROM workflow_engine_journal WHERE run_id = ? AND kind = ?",
                    params![run_id, kind],
                )
            })
            .await?;
        Ok(())
    }

    pub(super) async fn clear(&self, run_id: &str) -> rusqlite::Result<()> {
        self.sql
            .run(|connection| {
                connection.execute(
                    "DELETE FROM workflow_engine_journal WHERE run_id = ?",
                    params![run_id],
                )
            })
            .await?;
        Ok(())
    }

    pub(super) async fn load(&self, run_id: &str) -> rusqlite::Result<Entries> {
        let rows: Vec<(String, String, String)> = self
            .sql
            .run(|connection| {
                connection
                    .prepare(
                        "SELECT kind, name, value_json FROM workflow_engine_journal WHERE run_id = ?",
                    )?
                    .query_map(params![run_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<rusqlite::Result<_>>()
            })
            .await?;
        // Doing a finished step again is for a person to decide, so a damaged one holds the run.
        Ok(rows
            .into_iter()
            .map(|(kind, name, value)| match js_json::parse(&value) {
                Some(value) => ((kind, name), value),
                None => ((FAILED.to_owned(), name), Value::from(DAMAGED)),
            })
            .collect())
    }

    async fn run_ids(&self, sql: &str) -> rusqlite::Result<Vec<String>> {
        self.sql
            .run(|connection| {
                connection
                    .prepare(sql)?
                    .query_map([], |row| row.get(0))?
                    .collect()
            })
            .await
    }

    /// Runs to go on with: not ended and not paused. A paused run goes on when it is resumed.
    pub(super) async fn to_go_on(&self) -> rusqlite::Result<Vec<String>> {
        self.run_ids(
            "
      SELECT r.run_id FROM workflow_engine_journal j
      JOIN workflow_runs r ON r.run_id = j.run_id
      WHERE j.kind = 'run' AND r.ended_at IS NULL AND r.status != 'paused'
      ORDER BY r.started_at
    ",
        )
        .await
    }

    /// Runs that go on by their row, are not journaled here and did no step.
    pub(super) async fn unstarted(&self) -> rusqlite::Result<Vec<String>> {
        self.run_ids(
            "
      SELECT r.run_id FROM workflow_runs r
      WHERE r.ended_at IS NULL AND r.status != 'paused'
        AND NOT EXISTS (SELECT 1 FROM workflow_steps s WHERE s.run_id = r.run_id)
        AND NOT EXISTS (
          SELECT 1 FROM workflow_engine_journal j WHERE j.run_id = r.run_id AND j.kind = 'run'
        )
      ORDER BY r.started_at
    ",
        )
        .await
    }

    /// Runs that did something which is not journaled here: another engine ran them.
    pub(super) async fn strays(&self) -> rusqlite::Result<Vec<String>> {
        self.run_ids(
            "
      SELECT r.run_id FROM workflow_runs r
      WHERE r.ended_at IS NULL
        AND EXISTS (SELECT 1 FROM workflow_steps s WHERE s.run_id = r.run_id)
        AND NOT EXISTS (
          SELECT 1 FROM workflow_engine_journal j WHERE j.run_id = r.run_id AND j.kind = 'run'
        )
    ",
        )
        .await
    }
}
