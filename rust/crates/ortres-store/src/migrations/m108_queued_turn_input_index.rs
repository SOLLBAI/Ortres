#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/108_QueuedTurnInputIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Shell counts subtract held input without reading a run's tool history or item payloads.
    conn.execute_batch(
        "
    CREATE INDEX orchestration_v2_projection_turn_items_queued_input_idx
    ON orchestration_v2_projection_turn_items(run_id)
    WHERE type = 'user_message'
      AND json_valid(payload_json)
      AND json_extract(payload_json, '$.inputIntent') = 'queued_turn'
  ",
    )
    .map_err(|error| error.to_string())
}
