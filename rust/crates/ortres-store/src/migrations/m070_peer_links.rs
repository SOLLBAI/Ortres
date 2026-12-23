#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/070_PeerLinks.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Other environments this one signed in to as an outside MCP agent. The
    // session token itself is kept in the server secret store under
    // `secret_name`, which is unique to each link, so a row always names its
    // own token even when two links to one environment race.
    conn.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS peer_environment_links (
      environment_id TEXT PRIMARY KEY,
      secret_name TEXT NOT NULL,
      label TEXT NOT NULL,
      urls_json TEXT NOT NULL,
      access TEXT NOT NULL,
      linked_at TEXT NOT NULL,
      expires_at TEXT NOT NULL,
      last_reached_at TEXT,
      last_error TEXT
    )
  ",
    )
    .map_err(|error| error.to_string())
}
