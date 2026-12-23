use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "auto_settle_disabled_at")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN auto_settle_disabled_at TEXT
    ",
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, rows};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn adds_the_column_with_auto_settle_left_on_for_existing_threads() {
        let conn = database_at(53);
        let now = "2026-01-01T00:00:00.000Z";
        conn.execute(
            r#"
        INSERT INTO projection_threads (
          thread_id, project_id, title, model_selection_json, runtime_mode,
          created_at, updated_at
        ) VALUES (
          'thread-1', 'project-1', 'Existing thread',
          '{"instanceId":"codex","model":"gpt-5.4"}', 'full-access', ?1, ?1
        )
      "#,
            [now],
        )
        .unwrap();
        migrate_to(&conn, 54);
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT auto_settle_disabled_at AS "autoSettleDisabledAt" FROM projection_threads WHERE thread_id = 'thread-1'
      "#
            ),
            [json!({ "autoSettleDisabledAt": null })]
        );
        conn.execute("UPDATE projection_threads SET auto_settle_disabled_at = ?1 WHERE thread_id = 'thread-1'", [now]).unwrap();
        super::run(&conn).unwrap();
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT auto_settle_disabled_at AS "autoSettleDisabledAt" FROM projection_threads WHERE thread_id = 'thread-1'
      "#
            ),
            [json!({ "autoSettleDisabledAt": now })]
        );
    }
}
