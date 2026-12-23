use rusqlite::Connection;

use super::sql_steps::execute;

/// V2 never reads these copied V1 projections; pre-0.1.0 builds use state.sqlite, preserving rollback.
pub fn run(conn: &Connection) -> Result<(), String> {
    execute(conn, "DROP TABLE IF EXISTS projection_thread_activities")?;
    execute(conn, "DROP TABLE IF EXISTS projection_turns")?;
    execute(
        conn,
        "DROP TABLE IF EXISTS projection_thread_proposed_plans",
    )?;
    execute(conn, "DROP TABLE IF EXISTS projection_pending_approvals")?;
    execute(conn, "DROP TABLE IF EXISTS projection_state")?;
    execute(conn, "DROP TABLE IF EXISTS checkpoint_diff_blobs")?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, names, rows};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn drops_v1_projections_nothing_reads_and_keeps_the_transcript_import_sources() {
        let conn = database_at(62);
        conn.execute_batch(
            r"
        INSERT INTO projection_thread_messages
          (message_id, thread_id, role, text, is_streaming, created_at, updated_at)
        VALUES ('message-1', 'thread-1', 'user', 'hello', 0, '2026-01-01', '2026-01-01')
      ",
        )
        .unwrap();
        migrate_to(&conn, 63);
        let tables = names(
            &conn,
            r"
        SELECT name FROM sqlite_master WHERE type = 'table'
      ",
        );
        for dropped in [
            "projection_thread_activities",
            "projection_turns",
            "projection_thread_proposed_plans",
            "projection_pending_approvals",
            "projection_state",
            "checkpoint_diff_blobs",
        ] {
            assert!(!tables.iter().any(|table| table == dropped), "{dropped}");
        }
        for kept in [
            "projection_threads",
            "projection_thread_messages",
            "projection_thread_pull_requests",
        ] {
            assert!(tables.iter().any(|table| table == kept), "{kept}");
        }
        assert_eq!(
            rows(&conn, "SELECT message_id FROM projection_thread_messages"),
            [json!({ "message_id": "message-1" })]
        );
    }
}
