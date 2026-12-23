#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/127_ProjectionProjectsTrackedFolders.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    // Earlier builds of this change shipped the column under another migration id.
    if !conn.column_exists(None, "projection_projects", "tracked_folders_json")? {
        conn.execute_batch(
            "
    ALTER TABLE projection_projects
    ADD COLUMN tracked_folders_json TEXT NOT NULL DEFAULT '[]'
  ",
        )?;
    }
    Ok(())
}
