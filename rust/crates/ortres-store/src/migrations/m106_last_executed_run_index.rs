#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/106_LastExecutedRunIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // The shell's last executed run lookup sorts every run of the thread. This index carries
    // that order and the same predicate the lookup filters on. A database that already has
    // the index keeps it, so a hand-applied one does not fail the migration.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_runs_last_executed_idx
    ON orchestration_v2_projection_runs(
      thread_id, (completed_at IS NULL) DESC, completed_at DESC, ordinal DESC, run_id DESC
    )
    WHERE status <> 'queued'
      AND NOT (status = 'cancelled' AND json_extract(payload_json, '$.startedAt') IS NULL)
  ",
    )
    .map_err(|error| error.to_string())
}
