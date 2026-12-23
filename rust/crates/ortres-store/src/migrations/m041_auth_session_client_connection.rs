use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "auth_sessions", "client_surface")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_surface TEXT
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_app_version")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_app_version TEXT
    ",
        )?;
    }
    Ok(())
}
