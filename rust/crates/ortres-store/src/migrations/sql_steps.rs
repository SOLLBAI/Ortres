//! What the `NNN_*.ts` migrations share: one statement at a time, and `PRAGMA table_info` checks.

use rusqlite::Connection;

pub(crate) fn text(error: rusqlite::Error) -> String {
    error.to_string()
}

pub(crate) fn execute(conn: &Connection, sql: &str) -> Result<(), String> {
    conn.execute_batch(sql).map_err(text)
}

/// `columns.some((column) => column.name === name)` over `PRAGMA table_info(table)`.
pub(crate) fn has_column(conn: &Connection, table: &str, name: &str) -> Result<bool, String> {
    let mut statement = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(text)?;
    let names = statement
        .query_map([], |row| row.get::<_, String>("name"))
        .map_err(text)?;
    for column in names {
        if column.map_err(text)? == name {
            return Ok(true);
        }
    }
    Ok(false)
}
