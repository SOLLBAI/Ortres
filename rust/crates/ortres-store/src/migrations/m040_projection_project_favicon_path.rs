use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_projects", "favicon_path")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_projects
      ADD COLUMN favicon_path TEXT
    ",
        )?;
    }
    Ok(())
}
