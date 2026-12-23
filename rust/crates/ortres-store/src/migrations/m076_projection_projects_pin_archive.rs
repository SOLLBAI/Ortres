#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/076_ProjectionProjectsPinArchive.ts`.

use rusqlite::Connection;

/// Null means unpinned and not archived.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        "ALTER TABLE projection_projects ADD COLUMN pinned_at TEXT",
        "ALTER TABLE projection_projects ADD COLUMN archived_at TEXT",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
