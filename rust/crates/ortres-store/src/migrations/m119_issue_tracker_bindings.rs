#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/119_IssueTrackerBindings.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // One row per project bound to a standalone issue tracker (Linear, Jira): which tracker and
    // which of its scopes (a team or project key). Unbinding deletes the row; a project with no row
    // reads only its git host's issues. The credential itself lives in the secret store.
    conn.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS issue_tracker_bindings (
      project_id TEXT PRIMARY KEY,
      tracker TEXT NOT NULL,
      scope TEXT NOT NULL,
      updated_at TEXT NOT NULL
    ) WITHOUT ROWID
  ",
    )
    .map_err(|error| error.to_string())
}
