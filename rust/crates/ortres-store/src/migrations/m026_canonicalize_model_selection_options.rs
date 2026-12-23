use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    UPDATE projection_threads
    SET model_selection_json = json_set(
      model_selection_json,
      '$.options',
      json((
        SELECT json_group_array(
          json_object(
            'id', key,
            'value',
            CASE type
              WHEN 'true' THEN json('true')
              WHEN 'false' THEN json('false')
              ELSE atom
            END
          )
        )
        FROM json_each(json_extract(model_selection_json, '$.options'))
        WHERE (type = 'text' AND trim(coalesce(atom, '')) != '')
           OR type IN ('true', 'false')
      ))
    )
    WHERE model_selection_json IS NOT NULL
      AND json_type(model_selection_json, '$.options') = 'object'
  ",
    )?;

    execute(
        conn,
        r"
    UPDATE projection_projects
    SET default_model_selection_json = json_set(
      default_model_selection_json,
      '$.options',
      json((
        SELECT json_group_array(
          json_object(
            'id', key,
            'value',
            CASE type
              WHEN 'true' THEN json('true')
              WHEN 'false' THEN json('false')
              ELSE atom
            END
          )
        )
        FROM json_each(json_extract(default_model_selection_json, '$.options'))
        WHERE (type = 'text' AND trim(coalesce(atom, '')) != '')
           OR type IN ('true', 'false')
      ))
    )
    WHERE default_model_selection_json IS NOT NULL
      AND json_type(default_model_selection_json, '$.options') = 'object'
  ",
    )?;

    execute(
        conn,
        r"
    UPDATE orchestration_events
    SET payload_json = json_set(
      payload_json,
      '$.modelSelection.options',
      json((
        SELECT json_group_array(
          json_object(
            'id', key,
            'value',
            CASE type
              WHEN 'true' THEN json('true')
              WHEN 'false' THEN json('false')
              ELSE atom
            END
          )
        )
        FROM json_each(json_extract(payload_json, '$.modelSelection.options'))
        WHERE (type = 'text' AND trim(coalesce(atom, '')) != '')
           OR type IN ('true', 'false')
      ))
    )
    WHERE event_type IN (
      'thread.created',
      'thread.meta-updated',
      'thread.turn-start-requested'
    )
      AND json_type(payload_json, '$.modelSelection.options') = 'object'
  ",
    )?;

    execute(
        conn,
        r"
    UPDATE orchestration_events
    SET payload_json = json_set(
      payload_json,
      '$.defaultModelSelection.options',
      json((
        SELECT json_group_array(
          json_object(
            'id', key,
            'value',
            CASE type
              WHEN 'true' THEN json('true')
              WHEN 'false' THEN json('false')
              ELSE atom
            END
          )
        )
        FROM json_each(json_extract(payload_json, '$.defaultModelSelection.options'))
        WHERE (type = 'text' AND trim(coalesce(atom, '')) != '')
           OR type IN ('true', 'false')
      ))
    )
    WHERE event_type IN ('project.created', 'project.meta-updated')
      AND json_type(payload_json, '$.defaultModelSelection.options') = 'object'
  ",
    )?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, parsed, rows};
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    fn selections(rows: Vec<Value>, id: &str, selection: &str) -> Vec<(String, Value)> {
        rows.iter()
            .map(|row| {
                let stored = &row[selection];
                let value = if stored.is_null() {
                    Value::Null
                } else {
                    parsed(stored)
                };
                (row[id].as_str().unwrap().to_owned(), value)
            })
            .collect()
    }

    fn selection(provider: &str, model: &str, options: Value) -> Value {
        json!({ "provider": provider, "model": model, "options": options })
    }

    #[test]
    fn converts_legacy_object_shape_options_into_array_shape_on_projections_and_events() {
        let conn = database_at(25);
        conn.execute_batch(r#"
          INSERT INTO projection_projects (
            project_id,
            title,
            workspace_root,
            default_model_selection_json,
            scripts_json,
            created_at,
            updated_at,
            deleted_at
          )
          VALUES
            (
              'project-legacy',
              'Legacy options project',
              '/tmp/legacy',
              '{"provider":"claudeAgent","model":"claude-opus-4-6","options":{"effort":"max","fastMode":true}}',
              '[]',
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL
            ),
            (
              'project-no-options',
              'No options project',
              '/tmp/no-options',
              '{"provider":"codex","model":"gpt-5.4"}',
              '[]',
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL
            ),
            (
              'project-null-selection',
              'Null model selection project',
              '/tmp/null-selection',
              NULL,
              '[]',
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL
            ),
            (
              'project-already-array',
              'Already-canonical options project',
              '/tmp/already-array',
              '{"provider":"codex","model":"gpt-5.4","options":[{"id":"reasoningEffort","value":"high"}]}',
              '[]',
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL
            )
        "#).unwrap();
        conn.execute_batch(r#"
          INSERT INTO projection_threads (
            thread_id,
            project_id,
            title,
            model_selection_json,
            branch,
            worktree_path,
            latest_turn_id,
            created_at,
            updated_at,
            archived_at,
            latest_user_message_at,
            pending_approval_count,
            pending_user_input_count,
            has_actionable_proposed_plan,
            deleted_at,
            runtime_mode,
            interaction_mode
          )
          VALUES
            (
              'thread-legacy',
              'project-legacy',
              'Legacy thread',
              '{"provider":"claudeAgent","model":"claude-opus-4-6","options":{"effort":"max","thinking":false,"contextWindow":"1m"}}',
              NULL, NULL, NULL,
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL, NULL, 0, 0, 0, NULL,
              'full-access', 'default'
            ),
            (
              'thread-empty-options',
              'project-legacy',
              'Empty options thread',
              '{"provider":"codex","model":"gpt-5.4","options":{}}',
              NULL, NULL, NULL,
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL, NULL, 0, 0, 0, NULL,
              'full-access', 'default'
            ),
            (
              'thread-drop-garbage',
              'project-legacy',
              'Thread with non-scalar entries',
              '{"provider":"claudeAgent","model":"claude-opus-4-6","options":{"effort":"high","thinking":{"enabled":true,"budgetTokens":2000},"emptyStr":"   ","nullish":null}}',
              NULL, NULL, NULL,
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL, NULL, 0, 0, 0, NULL,
              'full-access', 'default'
            ),
            (
              'thread-no-options',
              'project-legacy',
              'No options thread',
              '{"provider":"codex","model":"gpt-5.4"}',
              NULL, NULL, NULL,
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL, NULL, 0, 0, 0, NULL,
              'full-access', 'default'
            ),
            (
              'thread-already-array',
              'project-legacy',
              'Already array thread',
              '{"provider":"codex","model":"gpt-5.4","options":[{"id":"fastMode","value":true}]}',
              NULL, NULL, NULL,
              '2026-01-01T00:00:00.000Z',
              '2026-01-01T00:00:00.000Z',
              NULL, NULL, 0, 0, 0, NULL,
              'full-access', 'default'
            )
        "#).unwrap();
        conn.execute_batch(r#"
          INSERT INTO orchestration_events (
            event_id,
            aggregate_kind,
            stream_id,
            stream_version,
            event_type,
            occurred_at,
            command_id,
            causation_event_id,
            correlation_id,
            actor_kind,
            payload_json,
            metadata_json
          )
          VALUES
            (
              'event-project-created',
              'project',
              'project-legacy',
              1,
              'project.created',
              '2026-01-01T00:00:00.000Z',
              'cmd-pc',
              NULL,
              'corr-pc',
              'user',
              '{"projectId":"project-legacy","title":"Project","workspaceRoot":"/tmp/legacy","defaultModelSelection":{"provider":"claudeAgent","model":"claude-opus-4-6","options":{"effort":"max","fastMode":true}},"scripts":[],"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-project-meta-updated',
              'project',
              'project-legacy',
              2,
              'project.meta-updated',
              '2026-01-01T00:00:00.000Z',
              'cmd-pmu',
              NULL,
              'corr-pmu',
              'user',
              '{"projectId":"project-legacy","defaultModelSelection":{"provider":"codex","model":"gpt-5.4","options":{"reasoningEffort":"low"}},"updatedAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-project-null-selection',
              'project',
              'project-legacy',
              3,
              'project.meta-updated',
              '2026-01-01T00:00:00.000Z',
              'cmd-null',
              NULL,
              'corr-null',
              'user',
              '{"projectId":"project-legacy","defaultModelSelection":null,"updatedAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-thread-created',
              'thread',
              'thread-legacy',
              1,
              'thread.created',
              '2026-01-01T00:00:00.000Z',
              'cmd-tc',
              NULL,
              'corr-tc',
              'user',
              '{"threadId":"thread-legacy","projectId":"project-legacy","title":"Thread","modelSelection":{"provider":"claudeAgent","model":"claude-opus-4-6","options":{"effort":"max","thinking":false}},"runtimeMode":"full-access","interactionMode":"default","branch":null,"worktreePath":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-thread-meta-updated',
              'thread',
              'thread-legacy',
              2,
              'thread.meta-updated',
              '2026-01-01T00:00:00.000Z',
              'cmd-tmu',
              NULL,
              'corr-tmu',
              'user',
              '{"threadId":"thread-legacy","modelSelection":{"provider":"codex","model":"gpt-5.4","options":{"fastMode":true}},"updatedAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-thread-turn-start',
              'thread',
              'thread-legacy',
              3,
              'thread.turn-start-requested',
              '2026-01-01T00:00:00.000Z',
              'cmd-tts',
              NULL,
              'corr-tts',
              'user',
              '{"threadId":"thread-legacy","messageId":"msg-1","modelSelection":{"provider":"claudeAgent","model":"claude-opus-4-6","options":{"effort":"high","contextWindow":"1m"}},"runtimeMode":"full-access","interactionMode":"default","createdAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-thread-already-array',
              'thread',
              'thread-legacy',
              4,
              'thread.created',
              '2026-01-01T00:00:00.000Z',
              'cmd-taa',
              NULL,
              'corr-taa',
              'user',
              '{"threadId":"thread-already-array","projectId":"project-legacy","title":"Already Array","modelSelection":{"provider":"codex","model":"gpt-5.4","options":[{"id":"reasoningEffort","value":"medium"}]},"runtimeMode":"full-access","interactionMode":"default","branch":null,"worktreePath":null,"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z"}',
              '{}'
            ),
            (
              'event-activity-append',
              'thread',
              'thread-legacy',
              5,
              'thread.activity-appended',
              '2026-01-01T00:00:00.000Z',
              'cmd-aa',
              NULL,
              'corr-aa',
              'user',
              '{"threadId":"thread-legacy","activity":{"id":"a","tone":"info","kind":"k","summary":"s","payload":null,"turnId":null,"createdAt":"2026-01-01T00:00:00.000Z"}}',
              '{}'
            )
        "#).unwrap();
        migrate_to(&conn, 26);

        let claude = |options| selection("claudeAgent", "claude-opus-4-6", options);
        let codex = |options| selection("codex", "gpt-5.4", options);
        let projects = rows(
            &conn,
            r#"
          SELECT
            project_id AS "projectId",
            default_model_selection_json AS "defaultModelSelection"
          FROM projection_projects
          ORDER BY project_id
        "#,
        );
        assert_eq!(
            selections(projects, "projectId", "defaultModelSelection"),
            [
                (
                    "project-already-array".to_owned(),
                    codex(json!([{ "id": "reasoningEffort", "value": "high" }]))
                ),
                (
                    "project-legacy".to_owned(),
                    claude(
                        json!([{ "id": "effort", "value": "max" }, { "id": "fastMode", "value": true }])
                    )
                ),
                (
                    "project-no-options".to_owned(),
                    json!({ "provider": "codex", "model": "gpt-5.4" })
                ),
                ("project-null-selection".to_owned(), Value::Null),
            ]
        );
        let threads = rows(
            &conn,
            r#"
          SELECT
            thread_id AS "threadId",
            model_selection_json AS "modelSelection"
          FROM projection_threads
          ORDER BY thread_id
        "#,
        );
        assert_eq!(
            selections(threads, "threadId", "modelSelection"),
            [
                (
                    "thread-already-array".to_owned(),
                    codex(json!([{ "id": "fastMode", "value": true }]))
                ),
                (
                    "thread-drop-garbage".to_owned(),
                    claude(json!([{ "id": "effort", "value": "high" }]))
                ),
                ("thread-empty-options".to_owned(), codex(json!([]))),
                (
                    "thread-legacy".to_owned(),
                    claude(json!([
                        { "id": "effort", "value": "max" },
                        { "id": "thinking", "value": false },
                        { "id": "contextWindow", "value": "1m" },
                    ]))
                ),
                (
                    "thread-no-options".to_owned(),
                    json!({ "provider": "codex", "model": "gpt-5.4" })
                ),
            ]
        );

        let events = rows(
            &conn,
            r#"
          SELECT event_id AS "eventId", payload_json AS "payloadJson"
          FROM orchestration_events
          ORDER BY event_id
        "#,
        );
        let payload = |id: &str| {
            let row = events.iter().find(|row| row["eventId"] == id).unwrap();
            parsed(&row["payloadJson"])
        };
        assert_eq!(
            payload("event-project-created")["defaultModelSelection"],
            claude(
                json!([{ "id": "effort", "value": "max" }, { "id": "fastMode", "value": true }])
            )
        );
        assert_eq!(
            payload("event-project-meta-updated")["defaultModelSelection"],
            codex(json!([{ "id": "reasoningEffort", "value": "low" }]))
        );
        assert_eq!(
            payload("event-project-null-selection").get("defaultModelSelection"),
            Some(&Value::Null)
        );
        assert_eq!(
            payload("event-thread-created")["modelSelection"],
            claude(
                json!([{ "id": "effort", "value": "max" }, { "id": "thinking", "value": false }])
            )
        );
        assert_eq!(
            payload("event-thread-meta-updated")["modelSelection"],
            codex(json!([{ "id": "fastMode", "value": true }]))
        );
        assert_eq!(
            payload("event-thread-turn-start")["modelSelection"],
            claude(
                json!([{ "id": "effort", "value": "high" }, { "id": "contextWindow", "value": "1m" }])
            )
        );
        assert_eq!(
            payload("event-thread-already-array")["modelSelection"],
            codex(json!([{ "id": "reasoningEffort", "value": "medium" }]))
        );
        let activity = payload("event-activity-append");
        assert_eq!(activity.get("modelSelection"), None);
        assert_eq!(activity.get("defaultModelSelection"), None);
    }
}
