use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "settled_override")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN settled_override TEXT
    ",
        )?;
    }

    if !has_column(conn, "projection_threads", "settled_at")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN settled_at TEXT
    ",
        )?;
    }
    Ok(())
}
