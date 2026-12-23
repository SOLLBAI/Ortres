#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/143_TeamWorkspaces.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // One document per project. The team graph is written whole so a browser
    // never half-updates members, edges and chat while another device reads it.
    conn.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS agent_team_workspaces (
      project_id TEXT PRIMARY KEY,
      state_json TEXT NOT NULL,
      updated_at TEXT NOT NULL
    )
  ",
    )
    .map_err(|error| error.to_string())
}
