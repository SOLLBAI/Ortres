use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "title_regeneration_request_id")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN title_regeneration_request_id TEXT
    ",
        )?;
    }

    if !has_column(conn, "projection_threads", "title_regeneration_started_at")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN title_regeneration_started_at TEXT
    ",
        )?;
    }
    Ok(())
}
