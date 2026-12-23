#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/134_SupersededRunAttemptIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Opening a thread's history looks up its few superseded attempts. Without this index that
    // reads every attempt row of the thread, which is slow on a long thread with a cold cache.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_run_attempts_superseded_idx
    ON orchestration_v2_projection_run_attempts(thread_id, run_id, root_node_id)
    WHERE status = 'superseded'
  ",
    )
    .map_err(|error| error.to_string())
}
