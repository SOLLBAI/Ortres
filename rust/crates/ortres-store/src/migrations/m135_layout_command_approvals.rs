#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/135_LayoutCommandApprovals.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // One approved text per project and command: approving a new text replaces the old one.
    conn.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS layout_command_approvals (
      project_id TEXT NOT NULL,
      kind TEXT NOT NULL,
      command_hash TEXT NOT NULL,
      approved_at TEXT NOT NULL,
      PRIMARY KEY (project_id, kind)
    )
  ",
    )
    .map_err(|error| error.to_string())
}
