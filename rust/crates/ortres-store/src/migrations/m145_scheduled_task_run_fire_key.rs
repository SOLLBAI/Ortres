#![allow(dead_code)]

//! Remembers the fire key of a running scheduled task so a restart can retry its delivery.

use rusqlite::Connection;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    conn.execute_batch("ALTER TABLE scheduled_tasks ADD COLUMN last_run_fire_key TEXT")
        .map_err(|error| error.to_string())
}
