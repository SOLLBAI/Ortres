#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/126_IssueTrackerAdditionalScopes.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
    ALTER TABLE issue_tracker_bindings ADD COLUMN additional_scopes TEXT NOT NULL DEFAULT '[]'
  ",
    )
    .map_err(|error| error.to_string())
}
