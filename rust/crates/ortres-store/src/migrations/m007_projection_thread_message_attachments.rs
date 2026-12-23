use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    ALTER TABLE projection_thread_messages
    ADD COLUMN attachments_json TEXT
  ",
    )?;
    Ok(())
}
