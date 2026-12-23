use rusqlite::Connection;

use super::sql_steps::{execute, text};

const DEFAULT_RUNTIME_MODE: &str = "full-access";

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
      ALTER TABLE projection_thread_sessions
      ADD COLUMN runtime_mode TEXT NOT NULL DEFAULT 'full-access'
    ",
    )?;
    conn.execute(
        r"
    UPDATE projection_thread_sessions
    SET runtime_mode = ?1
    WHERE runtime_mode IS NULL
  ",
        [DEFAULT_RUNTIME_MODE],
    )
    .map_err(text)?;
    Ok(())
}
