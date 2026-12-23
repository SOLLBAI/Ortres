use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        "ALTER TABLE projection_threads ADD COLUMN title_state_json TEXT",
    )?;
    Ok(())
}
