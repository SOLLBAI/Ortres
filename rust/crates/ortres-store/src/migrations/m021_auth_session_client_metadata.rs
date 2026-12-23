use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "auth_pairing_links", "label")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_pairing_links
      ADD COLUMN label TEXT
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_label")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_label TEXT
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_ip_address")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_ip_address TEXT
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_user_agent")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_user_agent TEXT
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_device_type")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_device_type TEXT NOT NULL DEFAULT 'unknown'
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_os")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_os TEXT
    ",
        )?;
    }

    if !has_column(conn, "auth_sessions", "client_browser")? {
        execute(
            conn,
            r"
      ALTER TABLE auth_sessions
      ADD COLUMN client_browser TEXT
    ",
        )?;
    }
    Ok(())
}
