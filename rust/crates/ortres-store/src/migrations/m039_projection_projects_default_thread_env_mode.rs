use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_projects", "default_thread_env_mode")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_projects
      ADD COLUMN default_thread_env_mode TEXT
    ",
        )?;
    }
    Ok(())
}
