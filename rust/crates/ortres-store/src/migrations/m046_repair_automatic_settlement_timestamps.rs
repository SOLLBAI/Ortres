use rusqlite::Connection;

use super::sql_steps::execute;

/// Bootstrap uses projections and cursors, so repair projections only.
/// Matching settledAt and occurred_at identifies automatic settlements from the decider's shared clock read.
pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    WITH activity_timestamps AS (
      SELECT thread_id, created_at AS activity_at
      FROM projection_thread_messages
      WHERE role = 'user'
      UNION ALL
      SELECT thread_id, requested_at
      FROM projection_turns
      UNION ALL
      SELECT thread_id, started_at
      FROM projection_turns
      WHERE started_at IS NOT NULL
      UNION ALL
      SELECT thread_id, completed_at
      FROM projection_turns
      WHERE completed_at IS NOT NULL
    ),
    automatic_settlements AS (
      SELECT
        stream_id AS thread_id,
        occurred_at,
        json_extract(payload_json, '$.settledAt') AS settled_at
      FROM orchestration_events
      WHERE aggregate_kind = 'thread'
        AND event_type = 'thread.settled'
        AND actor_kind = 'server'
        AND command_id LIKE 'server:auto-settle:%'
        AND json_type(payload_json, '$.settledAt') = 'text'
        AND json_extract(payload_json, '$.settledAt') = occurred_at
    )
    UPDATE projection_threads AS thread
    SET settled_at = (
      SELECT COALESCE(
        (
          SELECT activity.activity_at
          FROM activity_timestamps AS activity
          WHERE activity.thread_id = thread.thread_id
            AND julianday(activity.activity_at) IS NOT NULL
            AND julianday(activity.activity_at) <= julianday(automatic.occurred_at)
          ORDER BY julianday(activity.activity_at) DESC
          LIMIT 1
        ),
        thread.created_at
      )
      FROM automatic_settlements AS automatic
      WHERE automatic.thread_id = thread.thread_id
        AND automatic.settled_at = thread.settled_at
      LIMIT 1
    )
    WHERE thread.settled_override = 'settled'
      AND EXISTS (
        SELECT 1
        FROM automatic_settlements AS automatic
        WHERE automatic.thread_id = thread.thread_id
          AND automatic.settled_at = thread.settled_at
      )
  ",
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, rows};
    use pretty_assertions::assert_eq;
    use rusqlite::params;
    use serde_json::json;

    const MODEL_SELECTION: &str = r#"{"instanceId":"codex","model":"gpt-5.6-sol"}"#;

    #[test]
    fn repairs_automatic_stamps_and_leaves_manual_settlement_alone() {
        let conn = database_at(45);
        conn.execute(
            r"
        INSERT INTO projection_threads (
          thread_id,
          project_id,
          title,
          model_selection_json,
          latest_turn_id,
          created_at,
          updated_at,
          latest_user_message_at,
          settled_override,
          settled_at,
          deleted_at
        )
        VALUES
          (
            'thread-auto', 'project-1', 'Automatic', ?1, 'turn-auto',
            '2026-05-01T00:00:00.000Z', '2026-09-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z',
            'settled', '2026-09-01T00:00:00.000Z', NULL
          ),
          (
            'thread-auto-no-activity', 'project-1', 'Automatic without activity', ?1, NULL,
            '2026-05-02T00:00:00.000Z', '2026-09-01T00:00:00.000Z', NULL,
            'settled', '2026-09-01T00:00:00.000Z', NULL
          ),
          (
            'thread-auto-later-activity', 'project-1', 'Automatic then active', ?1, NULL,
            '2026-05-03T00:00:00.000Z', '2026-09-03T00:00:00.000Z', '2026-09-03T00:00:00.000Z',
            'settled', '2026-09-01T00:00:00.000Z', NULL
          ),
          (
            'thread-manual', 'project-1', 'Manual', ?1, NULL,
            '2026-05-01T00:00:00.000Z', '2026-08-10T00:00:00.000Z', '2026-06-10T00:00:00.000Z',
            'settled', '2026-08-10T00:00:00.000Z', NULL
          ),
          (
            'thread-resettled', 'project-1', 'Manually re-settled', ?1, NULL,
            '2026-05-01T00:00:00.000Z', '2026-09-02T00:00:00.000Z', '2026-06-05T00:00:00.000Z',
            'settled', '2026-09-02T00:00:00.000Z', NULL
          )
      ",
            [MODEL_SELECTION],
        )
        .unwrap();
        conn.execute_batch(r"
        INSERT INTO projection_thread_messages (
          message_id, thread_id, turn_id, role, text, is_streaming, created_at, updated_at
        )
        VALUES
          ('message-auto', 'thread-auto', 'turn-auto', 'user', 'Prompt', 0, '2026-06-01T00:00:00.000Z', '2026-06-01T00:00:00.000Z'),
          ('message-later-old', 'thread-auto-later-activity', NULL, 'user', 'Prompt', 0, '2026-06-20T00:00:00.000Z', '2026-06-20T00:00:00.000Z'),
          ('message-later-new', 'thread-auto-later-activity', NULL, 'user', 'Prompt', 0, '2026-09-03T00:00:00.000Z', '2026-09-03T00:00:00.000Z'),
          ('message-manual', 'thread-manual', NULL, 'user', 'Prompt', 0, '2026-06-10T00:00:00.000Z', '2026-06-10T00:00:00.000Z'),
          ('message-resettled', 'thread-resettled', NULL, 'user', 'Prompt', 0, '2026-06-05T00:00:00.000Z', '2026-06-05T00:00:00.000Z')
      ").unwrap();
        conn.execute_batch(
            r"
        INSERT INTO projection_turns (
          thread_id, turn_id, state, requested_at, started_at, completed_at, checkpoint_files_json
        )
        VALUES (
          'thread-auto', 'turn-auto', 'completed',
          '2026-06-02T00:00:00.000Z', '2026-06-02T00:01:00.000Z', '2026-06-03T00:00:00.000Z', '[]'
        )
      ",
        )
        .unwrap();

        let settled_event = |event_id: &str,
                             thread_id: &str,
                             version: i64,
                             occurred_at: &str,
                             command_id: &str,
                             settled_at: &str| {
            let actor_kind = if command_id.starts_with("server:") {
                "server"
            } else {
                "client"
            };
            let payload =
                json!({ "threadId": thread_id, "settledAt": settled_at, "updatedAt": occurred_at });
            conn.execute(
                r"
          INSERT INTO orchestration_events (
            event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at,
            command_id, causation_event_id, correlation_id, actor_kind, payload_json, metadata_json
          )
          VALUES (?1, 'thread', ?2, ?3, 'thread.settled', ?4, ?5, NULL, ?5, ?6, ?7, '{}')
        ",
                params![
                    event_id,
                    thread_id,
                    version,
                    occurred_at,
                    command_id,
                    actor_kind,
                    payload.to_string()
                ],
            )
            .unwrap();
        };
        let automatic = |thread_id: &str| format!("server:auto-settle:{thread_id}:uuid");
        let swept_at = "2026-09-01T00:00:00.000Z";
        settled_event(
            "event-auto",
            "thread-auto",
            0,
            swept_at,
            &automatic("thread-auto"),
            swept_at,
        );
        settled_event(
            "event-auto-repeat",
            "thread-auto",
            1,
            "2026-09-01T00:00:05.000Z",
            "command-repeat",
            swept_at,
        );
        settled_event(
            "event-auto-no-activity",
            "thread-auto-no-activity",
            0,
            swept_at,
            &automatic("thread-auto-no-activity"),
            swept_at,
        );
        settled_event(
            "event-auto-later-activity",
            "thread-auto-later-activity",
            0,
            swept_at,
            &automatic("thread-auto-later-activity"),
            swept_at,
        );
        settled_event(
            "event-manual",
            "thread-manual",
            0,
            "2026-08-10T00:00:00.000Z",
            "command-manual",
            "2026-08-10T00:00:00.000Z",
        );
        settled_event(
            "event-resettled-auto",
            "thread-resettled",
            0,
            swept_at,
            &automatic("thread-resettled"),
            swept_at,
        );
        settled_event(
            "event-resettled-manual",
            "thread-resettled",
            1,
            "2026-09-02T00:00:00.000Z",
            "command-resettled-manual",
            "2026-09-02T00:00:00.000Z",
        );

        let events_before = rows(
            &conn,
            "SELECT payload_json FROM orchestration_events ORDER BY event_id",
        );
        migrate_to(&conn, 46);
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT
          thread_id AS "threadId",
          settled_at AS "settledAt",
          updated_at AS "updatedAt"
        FROM projection_threads
        ORDER BY thread_id
      "#
            ),
            [
                json!({ "threadId": "thread-auto", "settledAt": "2026-06-03T00:00:00.000Z", "updatedAt": "2026-09-01T00:00:00.000Z" }),
                json!({ "threadId": "thread-auto-later-activity", "settledAt": "2026-06-20T00:00:00.000Z", "updatedAt": "2026-09-03T00:00:00.000Z" }),
                json!({ "threadId": "thread-auto-no-activity", "settledAt": "2026-05-02T00:00:00.000Z", "updatedAt": "2026-09-01T00:00:00.000Z" }),
                json!({ "threadId": "thread-manual", "settledAt": "2026-08-10T00:00:00.000Z", "updatedAt": "2026-08-10T00:00:00.000Z" }),
                json!({ "threadId": "thread-resettled", "settledAt": "2026-09-02T00:00:00.000Z", "updatedAt": "2026-09-02T00:00:00.000Z" }),
            ]
        );
        assert_eq!(
            rows(
                &conn,
                "SELECT payload_json FROM orchestration_events ORDER BY event_id"
            ),
            events_before
        );
    }
}
