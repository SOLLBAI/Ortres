use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    // Kept out of schedule_json so they never decode into the read model.
    execute(
        conn,
        "ALTER TABLE scheduled_tasks ADD COLUMN webhook_token TEXT",
    )?;
    execute(
        conn,
        "ALTER TABLE scheduled_tasks ADD COLUMN webhook_secret TEXT",
    )?;

    execute(
        conn,
        r"
    CREATE TABLE IF NOT EXISTS scheduled_task_webhook_deliveries (
      delivery_id TEXT PRIMARY KEY,
      task_id TEXT NOT NULL,
      received_at TEXT NOT NULL,
      method TEXT NOT NULL,
      query TEXT NOT NULL,
      headers_json TEXT NOT NULL,
      body TEXT NOT NULL,
      body_bytes INTEGER NOT NULL,
      body_truncated INTEGER NOT NULL,
      outcome TEXT NOT NULL,
      signature_verified INTEGER NOT NULL,
      missing_fields_json TEXT NOT NULL,
      rendered_prompt TEXT,
      error TEXT
    )
  ",
    )?;

    execute(
        conn,
        r"
    CREATE INDEX IF NOT EXISTS idx_scheduled_task_webhook_deliveries_task
    ON scheduled_task_webhook_deliveries(task_id, received_at)
  ",
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, rows};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn keeps_existing_scheduled_tasks_and_adds_webhook_storage() {
        let conn = database_at(56);
        conn.execute_batch(
            r#"
        INSERT INTO scheduled_tasks (
          task_id, title, prompt, enabled, schedule_json, project_id, thread_id,
          workspace_strategy_json, model_selection_json, runtime_mode, interaction_mode,
          created_by, creation_source, created_at, updated_at, next_run_at, last_run_at,
          last_run_status, last_run_error, run_count
        ) VALUES (
          'existing', 'task', 'Run', 1, '{"type":"interval","everyMs":60000}', 'project', NULL,
          '{"type":"root"}', '{"instanceId":"codex","model":"gpt-5"}', 'full-access', 'default',
          'user', 'web', '2026-10-01T00:00:00.000Z', '2026-10-01T00:00:00.000Z', NULL, NULL,
          'never', NULL, 0
        )
      "#,
        )
        .unwrap();
        migrate_to(&conn, 57);
        assert_eq!(
            rows(&conn, "SELECT task_id, webhook_token FROM scheduled_tasks"),
            [json!({ "task_id": "existing", "webhook_token": null })]
        );
        assert_eq!(
            rows(
                &conn,
                "SELECT COUNT(*) AS count FROM scheduled_task_webhook_deliveries"
            ),
            [json!({ "count": 0 })]
        );
    }
}
