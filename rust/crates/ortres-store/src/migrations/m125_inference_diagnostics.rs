#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/125_InferenceDiagnostics.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        "ALTER TABLE inference_requests ADD COLUMN failure_cause TEXT",
        "ALTER TABLE inference_requests ADD COLUMN upstream_http_status INTEGER",
        "ALTER TABLE inference_requests ADD COLUMN reasoning_tokens INTEGER",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
