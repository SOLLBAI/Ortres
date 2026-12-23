#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/071_PeerLinkFence.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    // Whether the link's session was issued as a link, which the peer fences.
    // Links stored before it are not, and must be made again.
    if !conn.column_exists(None, "peer_environment_links", "fenced")? {
        conn.execute_batch(
            "
      ALTER TABLE peer_environment_links ADD COLUMN fenced INTEGER NOT NULL DEFAULT 0
    ",
        )?;
    }
    Ok(())
}
