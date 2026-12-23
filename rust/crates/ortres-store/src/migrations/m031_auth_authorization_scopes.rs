use rusqlite::Connection;

use super::sql_steps::execute;

/// Role-bearing credentials and sessions cannot safely receive new capabilities implicitly.
pub fn run(conn: &Connection) -> Result<(), String> {
    execute(conn, "DROP TABLE IF EXISTS auth_pairing_links")?;
    execute(conn, "DROP TABLE IF EXISTS auth_sessions")?;

    execute(
        conn,
        r"
    CREATE TABLE auth_pairing_links (
      id TEXT PRIMARY KEY,
      credential TEXT NOT NULL UNIQUE,
      method TEXT NOT NULL,
      scopes TEXT NOT NULL,
      subject TEXT NOT NULL,
      label TEXT,
      created_at TEXT NOT NULL,
      expires_at TEXT NOT NULL,
      consumed_at TEXT,
      revoked_at TEXT
    )
  ",
    )?;

    execute(
        conn,
        r"
    CREATE INDEX idx_auth_pairing_links_active
    ON auth_pairing_links(revoked_at, consumed_at, expires_at)
  ",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE auth_sessions (
      session_id TEXT PRIMARY KEY,
      subject TEXT NOT NULL,
      scopes TEXT NOT NULL,
      method TEXT NOT NULL,
      client_label TEXT,
      client_ip_address TEXT,
      client_user_agent TEXT,
      client_device_type TEXT NOT NULL DEFAULT 'unknown',
      client_os TEXT,
      client_browser TEXT,
      issued_at TEXT NOT NULL,
      expires_at TEXT NOT NULL,
      last_connected_at TEXT,
      revoked_at TEXT
    )
  ",
    )?;

    execute(
        conn,
        r"
    CREATE INDEX idx_auth_sessions_active
    ON auth_sessions(revoked_at, expires_at, issued_at)
  ",
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, names, rows};
    use pretty_assertions::assert_eq;

    #[test]
    fn invalidates_role_based_auth_records_and_installs_scoped_auth_tables() {
        let conn = database_at(30);
        conn.execute_batch(
            r"
        INSERT INTO auth_pairing_links (
          id,
          credential,
          method,
          role,
          subject,
          created_at,
          expires_at
        )
        VALUES (
          'link-owner',
          'bootstrap-owner',
          'desktop-bootstrap',
          'owner',
          'desktop',
          '2026-05-29T00:00:00.000Z',
          '2026-05-29T01:00:00.000Z'
        )
      ",
        )
        .unwrap();
        conn.execute_batch(
            r"
        INSERT INTO auth_sessions (
          session_id,
          subject,
          role,
          method,
          issued_at,
          expires_at
        )
        VALUES (
          'session-owner',
          'desktop',
          'owner',
          'browser-session-cookie',
          '2026-05-29T00:00:00.000Z',
          '2026-05-29T01:00:00.000Z'
        )
      ",
        )
        .unwrap();
        migrate_to(&conn, 31);
        for columns in [
            names(
                &conn,
                r"
        PRAGMA table_info(auth_pairing_links)
      ",
            ),
            names(
                &conn,
                r"
        PRAGMA table_info(auth_sessions)
      ",
            ),
        ] {
            assert!(columns.contains(&"scopes".to_owned()));
            assert!(!columns.contains(&"role".to_owned()));
        }
        assert!(
            rows(
                &conn,
                r"
        SELECT id FROM auth_pairing_links
      "
            )
            .is_empty()
        );
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT session_id AS "sessionId" FROM auth_sessions
      "#
            )
            .len(),
            0
        );
    }
}
