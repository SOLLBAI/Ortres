use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "auth_pairing_links", "proof_key_thumbprint")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_pairing_links
      ADD COLUMN proof_key_thumbprint TEXT
    ",
        )?;
    }
    Ok(())
}
