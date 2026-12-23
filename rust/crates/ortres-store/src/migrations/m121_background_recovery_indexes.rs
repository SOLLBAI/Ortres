#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/121_BackgroundRecoveryIndexes.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Usage-limit recovery scans every thread's failures. The latest executed run lookup it
    // joins is already served by 084's orchestration_v2_projection_runs_last_executed_idx.
    // Keep this predicate identical to ProjectionStore's usage-limit recovery filter.
    // json_valid keeps a malformed payload writable, as the other payload indexes do.
    conn.execute_batch(
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_turn_items_usage_limit_idx
    ON orchestration_v2_projection_turn_items(thread_id)
    WHERE type = 'error' AND status = 'failed'
      AND CASE WHEN json_valid(payload_json) THEN
        json_extract(payload_json, '$.failure.class') = 'usage_limit'
        ELSE 0 END
  ",
    )
    .map_err(|error| error.to_string())
}
