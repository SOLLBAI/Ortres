use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

/// Historical sessions cannot be mapped unambiguously to configured instances; leave the column nullable.
pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "provider_session_runtime", "provider_instance_id")? {
        execute(
            conn,
            r"
      ALTER TABLE provider_session_runtime
      ADD COLUMN provider_instance_id TEXT
    ",
        )?;
    }

    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_provider_session_runtime_instance
    ON provider_session_runtime(provider_instance_id)
  ",
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, names, rows};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn continues_when_provider_session_runtime_was_partially_migrated() {
        let conn = database_at(26);
        conn.execute_batch(
            r"
        ALTER TABLE provider_session_runtime
        ADD COLUMN provider_instance_id TEXT
      ",
        )
        .unwrap();
        migrate_to(&conn, 28);
        assert_eq!(
            rows(
                &conn,
                r"
        SELECT migration_id, name
        FROM effect_sql_migrations
        WHERE migration_id IN (27, 28)
        ORDER BY migration_id
      "
            ),
            [
                json!({ "migration_id": 27, "name": "ProviderSessionRuntimeInstanceId" }),
                json!({ "migration_id": 28, "name": "ProjectionThreadSessionInstanceId" }),
            ]
        );
        let column = "provider_instance_id".to_owned();
        assert!(
            names(
                &conn,
                r"
        PRAGMA table_info(provider_session_runtime)
      "
            )
            .contains(&column)
        );
        assert!(
            names(
                &conn,
                r"
        PRAGMA table_info(projection_thread_sessions)
      "
            )
            .contains(&column)
        );
        assert!(
            names(
                &conn,
                r"
        PRAGMA index_list(provider_session_runtime)
      "
            )
            .contains(&"idx_provider_session_runtime_instance".to_owned())
        );
        assert!(
            names(
                &conn,
                r"
        PRAGMA index_list(projection_thread_sessions)
      "
            )
            .contains(&"idx_projection_thread_sessions_instance".to_owned())
        );
    }
}
