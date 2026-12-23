#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/137_WorkflowRunIndexes.ts`.

use rusqlite::Connection;

/// A webhook that skips most of what it brings leaves tens of thousands of runs. The runs list, its
/// badge counts and the sweep must not read every one of them on each look.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Nothing orders runs of one status by when they last changed; lists of one order by start.
        "DROP INDEX IF EXISTS workflow_runs_status",
        "
    CREATE INDEX IF NOT EXISTS workflow_runs_status_started ON workflow_runs (status, started_at)
  ",
        // Must say exactly what the runs list says, or SQLite does not see that it covers the list.
        "
    CREATE INDEX IF NOT EXISTS workflow_runs_listed ON workflow_runs (started_at)
    WHERE NOT (status = 'skipped' AND parent_run_id IS NULL)
  ",
        "
    CREATE INDEX IF NOT EXISTS workflow_runs_unfinished ON workflow_runs (workflow, version)
    WHERE ended_at IS NULL
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
