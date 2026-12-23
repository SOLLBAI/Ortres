use rusqlite::Connection;

/// Recorded so its id stays taken; it changes nothing.
pub fn run(_conn: &Connection) -> Result<(), String> {
    Ok(())
}
