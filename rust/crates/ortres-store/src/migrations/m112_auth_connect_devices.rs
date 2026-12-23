#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/112_AuthConnectDevices.ts`.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    if !conn.column_exists(None, "auth_pairing_links", "requires_connect_approval")? {
        conn.execute_batch(
            "
      ALTER TABLE auth_pairing_links
      ADD COLUMN requires_connect_approval INTEGER NOT NULL DEFAULT 0
    ",
        )?;
    }
    if !conn.column_exists(None, "auth_pairing_links", "requested_client_json")? {
        conn.execute_batch(
            "
      ALTER TABLE auth_pairing_links
      ADD COLUMN requested_client_json TEXT
    ",
        )?;
    }
    if !conn.column_exists(None, "auth_sessions", "proof_key_thumbprint")? {
        conn.execute_batch(
            "
      ALTER TABLE auth_sessions
      ADD COLUMN proof_key_thumbprint TEXT
    ",
        )?;
    }
    conn.execute_batch(
        "
    CREATE TABLE IF NOT EXISTS auth_connect_devices (
      proof_key_thumbprint TEXT PRIMARY KEY,
      client_json TEXT,
      approved_at TEXT NOT NULL
    )
  ",
    )?;
    Ok(())
}
