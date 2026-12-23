use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if has_column(conn, "projection_threads", "archived_at")? {
        return Ok(());
    }

    execute(
        conn,
        r"
    ALTER TABLE projection_threads
    ADD COLUMN archived_at TEXT
  ",
    )?;
    Ok(())
}
