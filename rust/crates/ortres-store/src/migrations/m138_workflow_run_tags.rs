#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/138_WorkflowRunTags.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // What a workflow tags its run with, as a JSON list, for filtering runs.
    conn.execute_batch("ALTER TABLE workflow_runs ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]'")
        .map_err(|error| error.to_string())
}
