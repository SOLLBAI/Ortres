use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_projects", "project_icon_json")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_projects
      ADD COLUMN project_icon_json TEXT
    ",
        )?;
    }
    Ok(())
}
