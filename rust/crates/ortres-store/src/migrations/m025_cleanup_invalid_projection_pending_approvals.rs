use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    DELETE FROM projection_pending_approvals
    WHERE NOT EXISTS (
      SELECT 1
      FROM projection_thread_activities AS activity
      WHERE activity.kind = 'approval.requested'
        AND json_extract(activity.payload_json, '$.requestId')
          = projection_pending_approvals.request_id
    )
  ",
    )?;

    execute(
        conn,
        r"
    UPDATE projection_threads
    SET pending_approval_count = COALESCE((
      SELECT COUNT(*)
      FROM projection_pending_approvals
      WHERE projection_pending_approvals.thread_id = projection_threads.thread_id
        AND projection_pending_approvals.status = 'pending'
    ), 0)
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
    fn removes_pending_approval_rows_that_do_not_come_from_approval_requests() {
        let conn = database_at(24);
        conn.execute_batch(
            r#"
        INSERT INTO projection_threads (
          thread_id,
          project_id,
          title,
          model_selection_json,
          runtime_mode,
          interaction_mode,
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
          deleted_at
        )
        VALUES
          (
            'thread-valid',
            'project-1',
            'Valid thread',
            '{"provider":"codex","model":"gpt-5-codex"}',
            'approval-required',
            'default',
            NULL,
            NULL,
            'turn-valid',
            '2026-04-13T00:00:00.000Z',
            '2026-04-13T00:00:00.000Z',
            NULL,
            NULL,
            2,
            0,
            0,
            NULL
          ),
          (
            'thread-invalid',
            'project-1',
            'Invalid thread',
            '{"provider":"codex","model":"gpt-5-codex"}',
            'approval-required',
            'default',
            NULL,
            NULL,
            'turn-invalid',
            '2026-04-13T00:00:00.000Z',
            '2026-04-13T00:00:00.000Z',
            NULL,
            NULL,
            1,
            0,
            0,
            NULL
          )
      "#,
        )
        .unwrap();
        conn.execute_batch(r#"
        INSERT INTO projection_thread_activities (
          activity_id,
          thread_id,
          turn_id,
          tone,
          kind,
          summary,
          payload_json,
          sequence,
          created_at
        )
        VALUES
          (
            'activity-approval-requested',
            'thread-valid',
            'turn-valid',
            'approval',
            'approval.requested',
            'Command approval requested',
            '{"requestId":"approval-valid","requestKind":"command"}',
            NULL,
            '2026-04-13T00:01:00.000Z'
          ),
          (
            'activity-user-input-requested',
            'thread-invalid',
            'turn-invalid',
            'info',
            'user-input.requested',
            'User input requested',
            '{"requestId":"input-invalid","questions":[{"id":"scope","header":"Scope","question":"What should I inspect?","options":[{"label":"Server","description":"Inspect server code."}]}]}',
            NULL,
            '2026-04-13T00:02:00.000Z'
          )
      "#).unwrap();
        conn.execute_batch(
            r"
        INSERT INTO projection_pending_approvals (
          request_id,
          thread_id,
          turn_id,
          status,
          decision,
          created_at,
          resolved_at
        )
        VALUES
          (
            'approval-valid',
            'thread-valid',
            'turn-valid',
            'pending',
            NULL,
            '2026-04-13T00:01:00.000Z',
            NULL
          ),
          (
            'input-invalid',
            'thread-invalid',
            'turn-invalid',
            'pending',
            NULL,
            '2026-04-13T00:02:00.000Z',
            NULL
          ),
          (
            'input-invalid-resolved',
            'thread-valid',
            'turn-valid',
            'resolved',
            NULL,
            '2026-04-13T00:03:00.000Z',
            '2026-04-13T00:04:00.000Z'
          )
      ",
        )
        .unwrap();
        migrate_to(&conn, 25);
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT
          request_id AS "requestId",
          status
        FROM projection_pending_approvals
        ORDER BY request_id ASC
      "#
            ),
            [json!({ "requestId": "approval-valid", "status": "pending" })]
        );
        assert_eq!(
            rows(
                &conn,
                r#"
        SELECT
          thread_id AS "threadId",
          pending_approval_count AS "pendingApprovalCount"
        FROM projection_threads
        ORDER BY thread_id ASC
      "#
            ),
            [
                json!({ "threadId": "thread-invalid", "pendingApprovalCount": 0 }),
                json!({ "threadId": "thread-valid", "pendingApprovalCount": 1 }),
            ]
        );
    }
}
