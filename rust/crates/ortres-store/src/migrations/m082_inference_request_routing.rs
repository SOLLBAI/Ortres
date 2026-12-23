#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/082_InferenceRequestRouting.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        "ALTER TABLE inference_requests ADD COLUMN parent_run_id TEXT",
        "ALTER TABLE inference_requests ADD COLUMN fallback_from TEXT",
        "ALTER TABLE inference_requests ADD COLUMN static_prefix_hash TEXT",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
