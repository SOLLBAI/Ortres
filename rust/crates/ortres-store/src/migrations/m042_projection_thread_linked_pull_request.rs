use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "linked_pull_request_json")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN linked_pull_request_json TEXT
    ",
        )?;
    }
    Ok(())
}
