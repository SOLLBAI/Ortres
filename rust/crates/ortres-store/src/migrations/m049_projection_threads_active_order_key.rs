use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_threads", "active_order_key")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_threads
      ADD COLUMN active_order_key TEXT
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
    fn migrates_old_threads_without_changing_their_timestamps_or_assigning_an_order() {
        let conn = database_at(48);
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
        migrate_to(&conn, 49);
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT active_order_key AS "activeOrderKey" FROM projection_threads WHERE thread_id = 'thread-1'
      "#
            ),
            [json!({ "activeOrderKey": null })]
        );
        conn.execute_batch(
            "UPDATE projection_threads SET active_order_key = 'gm' WHERE thread_id = 'thread-1'",
        )
        .unwrap();
        super::run(&conn).unwrap();
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT active_order_key AS "activeOrderKey", created_at AS "createdAt", updated_at AS "updatedAt"
        FROM projection_threads WHERE thread_id = 'thread-1'
      "#
            ),
            [json!({ "activeOrderKey": "gm", "createdAt": now, "updatedAt": now })]
        );
    }
}
