#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/077_RepairBooleanSettledOverride.ts`.

use rusqlite::Connection;

/// Thread projections may hold a boolean settledOverride, which the thread schema rejects.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
    UPDATE orchestration_v2_projection_threads
    SET payload_json = json_set(payload_json, '$.settledOverride',
      IIF(json_type(payload_json, '$.settledOverride') = 'true', 'settled', NULL))
    WHERE json_valid(payload_json)
      AND json_type(payload_json, '$.settledOverride') IN ('true', 'false')
  ",
    )
    .map_err(|error| error.to_string())
}
