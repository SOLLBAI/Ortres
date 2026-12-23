#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/072_WaitingLinkRequestIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Keep this predicate aligned with ProjectionStore's waiting link card query.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_turn_items_waiting_link_idx
    ON orchestration_v2_projection_turn_items(thread_id, updated_at DESC, turn_item_id DESC)
    WHERE type = 'link_request' AND status = 'waiting'
  ",
    )
    .map_err(|error| error.to_string())
}
