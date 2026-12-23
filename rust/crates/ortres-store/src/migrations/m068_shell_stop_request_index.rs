#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/068_ShellStopRequestIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
    CREATE INDEX orchestration_v2_projection_turn_items_stop_request_idx
    ON orchestration_v2_projection_turn_items(thread_id, run_id)
    WHERE type = 'run_interrupt_request'
  ",
    )
    .map_err(|error| error.to_string())
}
