#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/113_AuthConnectDeniedRequests.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    if !conn.column_exists(None, "auth_pairing_links", "connect_denied")? {
        conn.execute_batch(
            "
      ALTER TABLE auth_pairing_links
      ADD COLUMN connect_denied INTEGER NOT NULL DEFAULT 0
    ",
        )?;
    }
    Ok(())
}
