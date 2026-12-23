use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "pin_order_key")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN pin_order_key TEXT
    ",
        )?;
    }
    Ok(())
}
