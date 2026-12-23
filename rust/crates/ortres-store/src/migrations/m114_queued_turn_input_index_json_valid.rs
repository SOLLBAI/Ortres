#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/114_QueuedTurnInputIndexJsonValid.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // Databases that ran migration 86 before its json_valid guard reject malformed user messages.
        "DROP INDEX IF EXISTS orchestration_v2_projection_turn_items_queued_input_idx",
        "
    CREATE INDEX orchestration_v2_projection_turn_items_queued_input_idx
    ON orchestration_v2_projection_turn_items(run_id)
    WHERE type = 'user_message'
      AND json_valid(payload_json)
      AND json_extract(payload_json, '$.inputIntent') = 'queued_turn'
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
