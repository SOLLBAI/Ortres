use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "snoozed_until")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN snoozed_until TEXT
    ",
        )?;
    }

    if !has_column(conn, "projection_threads", "snoozed_at")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN snoozed_at TEXT
    ",
        )?;
    }
    Ok(())
}
