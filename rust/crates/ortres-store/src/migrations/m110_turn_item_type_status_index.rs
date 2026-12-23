#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/110_TurnItemTypeStatusIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Typed reads of tool items (Stop's active-item read) otherwise walk every item of the thread.
    // Status keeps an active-item read from fetching every settled row to reject it.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_turn_items_thread_type_idx
    ON orchestration_v2_projection_turn_items(thread_id, type, status)
  ",
    )
    .map_err(|error| error.to_string())
}
