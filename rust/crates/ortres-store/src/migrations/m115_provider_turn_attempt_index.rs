#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/115_ProviderTurnAttemptIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
    CREATE INDEX orchestration_v2_projection_provider_turns_attempt_idx
    ON orchestration_v2_projection_provider_turns(run_attempt_id)
  ",
    )
    .map_err(|error| error.to_string())
}
