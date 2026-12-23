#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/109_ProjectionProjectsCustomTitle.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    // Earlier builds of this change shipped the column under another migration id.
    if !conn.column_exists(None, "projection_projects", "has_custom_title")? {
        conn.execute_batch(
            "
      ALTER TABLE projection_projects
      ADD COLUMN has_custom_title INTEGER NOT NULL DEFAULT 0
    ",
        )?;
    }
    conn.execute_batch(
        "
    UPDATE projection_projects
    SET has_custom_title = 1
    WHERE project_id IN (
      SELECT stream_id FROM orchestration_events
      WHERE aggregate_kind = 'project'
        AND event_type = 'project.meta-updated'
        AND json_type(payload_json, '$.title') = 'text'
    )
  ",
    )?;
    Ok(())
}
