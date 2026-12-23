#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/078_DropOrchestrationEventCorrelationIndex.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // No query filters events by correlation_id, so this index only adds write
    // and storage cost. The column and its values stay.
    conn.execute_batch("DROP INDEX IF EXISTS idx_orch_events_correlation_id")
        .map_err(|error| error.to_string())
}
