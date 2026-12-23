use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "auth_sessions", "last_connected_at")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN last_connected_at TEXT
    ",
        )?;
    }
    Ok(())
}
