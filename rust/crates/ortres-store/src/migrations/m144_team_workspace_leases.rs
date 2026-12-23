#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/144_TeamWorkspaceLeases.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // One lease per group request. Only its holder may dispatch or settle the request, so two
        // clients showing the same team cannot run the same turn twice.
        "
    CREATE TABLE IF NOT EXISTS agent_team_request_claims (
      project_id TEXT NOT NULL,
      request_id TEXT NOT NULL,
      owner_id TEXT NOT NULL,
      lease_expires_at INTEGER NOT NULL,
      settled_at INTEGER,
      PRIMARY KEY (project_id, request_id)
    )
  ",
        "
    CREATE INDEX IF NOT EXISTS agent_team_request_claims_expiry
    ON agent_team_request_claims (lease_expires_at)
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
