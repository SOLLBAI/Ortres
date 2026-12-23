#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/136_WorkflowSkippedRuns.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // The sweep keeps each workflow's latest skipped runs and deletes the rest, newest first.
        "
    CREATE INDEX IF NOT EXISTS workflow_runs_skipped
    ON workflow_runs (workflow, started_at)
    WHERE status = 'skipped' AND parent_run_id IS NULL
  ",
        // A skipped run ends without anything to clean up, so the payload it started with is not read
        // again. Webhook-driven servers kept hundreds of megabytes of these a day.
        "
    UPDATE workflow_runs SET input_json = NULL
    WHERE status = 'skipped' AND parent_run_id IS NULL AND input_json IS NOT NULL
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
