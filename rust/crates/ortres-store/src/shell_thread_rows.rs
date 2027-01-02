use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};

use crate::node_text::NodeText;

const IDLE_COMPACTION_TEXT: &str = "/compact";

const SELECT_SHELL_THREAD_ROWS: &str = r#"SELECT
  t.thread_id,
  t.payload_json,
  CASE
    WHEN json_extract(t.payload_json, '$.forkedFrom.type') = 'run'
      AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1
      THEN json_extract(t.payload_json, '$.forkedFrom.threadId')
    ELSE NULL
  END AS forked_from_run_source_thread_id,
  json_extract(t.payload_json, '$.worktreePath') AS worktree_path,
  presented.run_id AS latest_run_id,
  presented.status AS latest_run_status,
  presented.requested_at AS latest_run_requested_at,
  json_extract(presented.payload_json, '$.startedAt') AS latest_run_started_at,
  presented.completed_at AS latest_run_completed_at,
  EXISTS (
    SELECT 1 FROM orchestration_v2_projection_turn_items stop_request
    WHERE stop_request.thread_id = t.thread_id AND stop_request.run_id = presented.run_id
      AND stop_request.type = 'run_interrupt_request'
  ) AS latest_run_stop_requested,
  EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages wake
        WHERE wake.message_id = json_extract(presented.payload_json, '$.userMessageId')
          AND json_extract(wake.payload_json, '$.notification.source.kind')
IN ('background_task', 'background_command', 'command', 'monitor')
          AND json_extract(wake.payload_json, '$.notification.source.work') IS NULL
          AND json_extract(wake.payload_json, '$.notification.outcome') = 'updated'
          AND json_extract(wake.payload_json, '$.delegatedCompletion') IS NULL
      ) AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages steer
        WHERE steer.run_id = presented.run_id
          AND json_extract(steer.payload_json, '$.createdBy') = 'user'
      ) AS latest_run_background_wake,
  active.run_id AS active_run_id,
  active.status AS active_run_status,
  (
    SELECT r.status
    -- Read active runs by status. Walking the ordinal index to skip this sort
    -- reads every run of a thread with none active.
    FROM orchestration_v2_projection_runs r
      INDEXED BY orchestration_v2_projection_runs_thread_status_idx
    WHERE r.thread_id = t.thread_id
      AND r.status IN ('preparing', 'starting', 'running', 'waiting')
      AND NOT (
        r.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract(r.payload_json, '$.userMessageId')
AND (
        prompt.role = 'user'
        AND lower(trim(json_extract(prompt.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(prompt.payload_json, '$.createdBy') = 'agent'
AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
          )
        )
      )
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = r.thread_id AND compaction.run_id = r.run_id
AND compaction.type = 'compaction'
AND compaction.status = 'failed'
        )
      )
    ORDER BY r.ordinal DESC, r.run_id DESC
    LIMIT 1
  ) AS activity_run_status,
  (
    -- Mirrors orchestrationV2RunWorkStartedAt.
    SELECT COALESCE(
      json_extract(r.payload_json, '$.workStartedAt'),
      json_extract(r.payload_json, '$.startedAt'),
      r.requested_at
    )
    FROM orchestration_v2_projection_runs r
      INDEXED BY orchestration_v2_projection_runs_thread_status_idx
    WHERE r.thread_id = t.thread_id
      AND r.status IN ('preparing', 'starting', 'running', 'waiting')
      AND NOT (
        r.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract(r.payload_json, '$.userMessageId')
AND (
        prompt.role = 'user'
        AND lower(trim(json_extract(prompt.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(prompt.payload_json, '$.createdBy') = 'agent'
AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
          )
        )
      )
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = r.thread_id AND compaction.run_id = r.run_id
AND compaction.type = 'compaction'
AND compaction.status = 'failed'
        )
      )
    ORDER BY r.ordinal DESC, r.run_id DESC
    LIMIT 1
  ) AS activity_run_started_at,
  (
    SELECT json_extract(session.payload_json, '$.lastError')
    -- Keep bindings outermost: one provider instance can hold every session.
    FROM orchestration_v2_projection_provider_session_bindings binding
    CROSS JOIN orchestration_v2_projection_provider_sessions session
      ON session.provider_session_id = binding.provider_session_id
    WHERE binding.thread_id = t.thread_id
      AND session.provider_instance_id = t.provider_instance_id
    ORDER BY session.updated_at DESC, session.provider_session_id DESC
    LIMIT 1
  ) AS last_error,
  (
    SELECT item.payload_json
    FROM orchestration_v2_projection_turn_items item
    WHERE presented.status = 'failed'
      AND item.thread_id = t.thread_id
      AND item.run_id = presented.run_id
      AND item.type = 'error' AND item.status = 'failed'
      AND item.node_id IS json_extract(presented.payload_json, '$.rootNodeId')
    ORDER BY item.updated_at DESC, item.ordinal DESC, item.turn_item_id DESC
    LIMIT 1
  ) AS terminal_failure_payload_json,
  blocked.run_id AS blocking_run_id,
  blocked.requested_at AS blocking_run_requested_at,
  json_extract(blocked.payload_json, '$.startedAt') AS blocking_run_started_at,
  blocked.completed_at AS blocking_run_completed_at,
  EXISTS (
    SELECT 1 FROM orchestration_v2_projection_turn_items stop_request
    WHERE stop_request.thread_id = t.thread_id AND stop_request.run_id = blocked.run_id
      AND stop_request.type = 'run_interrupt_request'
  ) AS blocking_run_stop_requested,
  EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages wake
        WHERE wake.message_id = json_extract(blocked.payload_json, '$.userMessageId')
          AND json_extract(wake.payload_json, '$.notification.source.kind')
IN ('background_task', 'background_command', 'command', 'monitor')
          AND json_extract(wake.payload_json, '$.notification.source.work') IS NULL
          AND json_extract(wake.payload_json, '$.notification.outcome') = 'updated'
          AND json_extract(wake.payload_json, '$.delegatedCompletion') IS NULL
      ) AND NOT EXISTS (
        SELECT 1 FROM orchestration_v2_projection_messages steer
        WHERE steer.run_id = blocked.run_id
          AND json_extract(steer.payload_json, '$.createdBy') = 'user'
      ) AS blocking_run_background_wake,
  (
    SELECT item.payload_json
    FROM orchestration_v2_projection_turn_items item
    WHERE item.thread_id = t.thread_id
      AND item.run_id = blocked.run_id
      AND item.type = 'error' AND item.status = 'failed'
      AND item.node_id IS json_extract(blocked.payload_json, '$.rootNodeId')
    ORDER BY item.updated_at DESC, item.ordinal DESC, item.turn_item_id DESC
    LIMIT 1
  ) AS blocking_failure_payload_json,
  (
    SELECT request.payload_json
    FROM orchestration_v2_projection_runtime_requests request
    WHERE request.thread_id = t.thread_id
      AND request.status = 'pending'
    ORDER BY (request.kind = 'user_input') ASC,
      request.created_at DESC, request.runtime_request_id DESC
    LIMIT 1
  ) AS pending_request_payload_json,
  (
    SELECT secret.payload_json
    -- Keep runs outermost so completed history is never scanned for a pending secret.
    FROM orchestration_v2_projection_runs r
      INDEXED BY orchestration_v2_projection_runs_thread_status_idx
    CROSS JOIN orchestration_v2_projection_turn_items secret
      INDEXED BY orchestration_v2_projection_turn_items_thread_run_idx
    WHERE r.thread_id = t.thread_id
      AND r.status IN ('preparing', 'starting', 'running', 'waiting')
      AND secret.thread_id = t.thread_id AND secret.run_id = r.run_id
      AND secret.type = 'secret_request' AND secret.status = 'waiting'
    ORDER BY secret.updated_at DESC, secret.turn_item_id DESC
    LIMIT 1
  ) AS pending_secret_request_payload_json,
  (
    SELECT link.payload_json
    FROM orchestration_v2_projection_turn_items link
      INDEXED BY orchestration_v2_projection_turn_items_waiting_link_idx
    WHERE link.thread_id = t.thread_id
      AND link.type = 'link_request' AND link.status = 'waiting'
    ORDER BY link.updated_at DESC, link.turn_item_id DESC
    LIMIT 1
  ) AS pending_link_request_payload_json,
  (
    SELECT message.updated_at
    FROM orchestration_v2_projection_messages message
    WHERE message.thread_id = t.thread_id
      AND message.role = 'user'
      AND NOT (
        message.role = 'user'
        AND lower(trim(json_extract(message.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(message.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(message.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(message.payload_json, '$.createdBy') = 'agent'
AND json_extract(message.payload_json, '$.creationSource') = 'server'
          )
        )
      )
    ORDER BY message.updated_at DESC, message.message_id DESC
    LIMIT 1
  ) AS latest_user_message_at,
  (
    SELECT message.updated_at
    FROM orchestration_v2_projection_messages message
    WHERE message.thread_id = t.thread_id
      AND message.role = 'user'
      AND json_extract(message.payload_json, '$.createdBy') = 'user'
      AND NOT (
        message.role = 'user'
        AND lower(trim(json_extract(message.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(message.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(message.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(message.payload_json, '$.createdBy') = 'agent'
AND json_extract(message.payload_json, '$.creationSource') = 'server'
          )
        )
      )
    ORDER BY message.updated_at DESC, message.message_id DESC
    LIMIT 1
  ) AS latest_user_authored_message_at,
  EXISTS (
    SELECT 1
    FROM orchestration_v2_projection_plans plan
    WHERE plan.thread_id = t.thread_id
      AND plan.kind = 'proposed_plan'
      AND plan.status = 'active'
  ) AS has_actionable_proposed_plan
FROM orchestration_v2_projection_threads t
LEFT JOIN orchestration_v2_projection_runs active ON active.run_id = (
  SELECT r.run_id
  FROM orchestration_v2_projection_runs r
    INDEXED BY orchestration_v2_projection_runs_thread_status_idx
  WHERE r.thread_id = t.thread_id
    AND r.status IN ('preparing', 'starting', 'running')
    AND NOT (
        r.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract(r.payload_json, '$.userMessageId')
AND (
        prompt.role = 'user'
        AND lower(trim(json_extract(prompt.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(prompt.payload_json, '$.createdBy') = 'agent'
AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
          )
        )
      )
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = r.thread_id AND compaction.run_id = r.run_id
AND compaction.type = 'compaction'
AND compaction.status = 'failed'
        )
      )
  ORDER BY r.ordinal DESC, r.run_id DESC
  LIMIT 1
)
LEFT JOIN orchestration_v2_projection_runs presented
  ON presented.run_id = (
      SELECT candidate.run_id
      FROM orchestration_v2_projection_runs candidate
      WHERE candidate.thread_id = t.thread_id
        AND NOT (
          candidate.status = 'queued'
          AND json_extract(candidate.payload_json, '$.queueHeld') IS 1
        )
        AND NOT (
          candidate.status = 'cancelled'
          AND json_extract(candidate.payload_json, '$.startedAt') IS NULL
          AND candidate.completed_at IS NOT NULL
          AND EXISTS (
SELECT 1 FROM orchestration_v2_projection_runs earlier
WHERE earlier.thread_id = candidate.thread_id
  AND earlier.ordinal < candidate.ordinal
  AND earlier.status <> 'queued'
  AND NOT (
        earlier.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract(earlier.payload_json, '$.userMessageId')
AND (
        prompt.role = 'user'
        AND lower(trim(json_extract(prompt.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(prompt.payload_json, '$.createdBy') = 'agent'
AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
          )
        )
      )
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = earlier.thread_id AND compaction.run_id = earlier.run_id
AND compaction.type = 'compaction'
AND compaction.status = 'failed'
        )
      )
  AND (
    earlier.completed_at IS NULL
    OR julianday(earlier.completed_at) >= julianday(candidate.completed_at)
  )
          )
        )
        AND NOT (
        candidate.status <> 'failed'
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_messages prompt
          WHERE prompt.message_id = json_extract(candidate.payload_json, '$.userMessageId')
AND (
        prompt.role = 'user'
        AND lower(trim(json_extract(prompt.payload_json, '$.text'),
          char(9, 10, 11, 12, 13, 32, 160, 5760, 8192, 8193, 8194, 8195,
8196, 8197, 8198, 8199, 8200, 8201, 8202, 8232, 8233, 8239, 8287, 12288, 65279)
        )) = ?
        AND coalesce(json_array_length(prompt.payload_json, '$.attachments'), 0) = 0
        AND (
          json_extract(prompt.payload_json, '$.idleCompaction') IS NOT NULL
          OR (
json_extract(prompt.payload_json, '$.createdBy') = 'agent'
AND json_extract(prompt.payload_json, '$.creationSource') = 'server'
          )
        )
      )
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items compaction
          WHERE compaction.thread_id = candidate.thread_id AND compaction.run_id = candidate.run_id
AND compaction.type = 'compaction'
AND compaction.status = 'failed'
        )
      )
      ORDER BY candidate.ordinal DESC, candidate.run_id DESC
      LIMIT 1
    )
LEFT JOIN orchestration_v2_projection_runs blocked ON blocked.run_id = (
  SELECT candidate.run_id
  FROM orchestration_v2_projection_runs candidate
  WHERE candidate.thread_id = t.thread_id
    AND candidate.status <> 'queued'
    AND NOT (
      candidate.status = 'cancelled'
      AND json_extract(candidate.payload_json, '$.startedAt') IS NULL
    )
  -- latestExecutedRun: the run that ended last (runRanAfter).
  ORDER BY candidate.completed_at IS NULL DESC, candidate.completed_at DESC,
    candidate.ordinal DESC, candidate.run_id DESC
  LIMIT 1
) AND blocked.status = 'failed'"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellLocation {
    Active,
    Archive,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellRowOptions {
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
    pub location: Option<ShellLocation>,
    pub unsettled_only: bool,
    pub family_of: Option<String>,
    pub worktree_path: Option<String>,
    pub thread_ids: Option<Vec<String>>,
    pub listed_only: bool,
    pub include_deleted: bool,
}

/// One field per column, same names, in column order. Text columns are `Option<String>`
/// (`thread_id` and `payload_json` are `String`); the five flag columns are `i64`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellThreadRow {
    pub thread_id: String,
    pub payload_json: String,
    pub forked_from_run_source_thread_id: Option<String>,
    pub worktree_path: Option<String>,
    pub latest_run_id: Option<String>,
    pub latest_run_status: Option<String>,
    pub latest_run_requested_at: Option<String>,
    pub latest_run_started_at: Option<String>,
    pub latest_run_completed_at: Option<String>,
    pub latest_run_stop_requested: i64,
    pub latest_run_background_wake: i64,
    pub active_run_id: Option<String>,
    pub active_run_status: Option<String>,
    pub activity_run_status: Option<String>,
    pub activity_run_started_at: Option<String>,
    pub last_error: Option<String>,
    pub terminal_failure_payload_json: Option<String>,
    pub blocking_run_id: Option<String>,
    pub blocking_run_requested_at: Option<String>,
    pub blocking_run_started_at: Option<String>,
    pub blocking_run_completed_at: Option<String>,
    pub blocking_run_stop_requested: i64,
    pub blocking_run_background_wake: i64,
    pub blocking_failure_payload_json: Option<String>,
    pub pending_request_payload_json: Option<String>,
    pub pending_secret_request_payload_json: Option<String>,
    pub pending_link_request_payload_json: Option<String>,
    pub latest_user_message_at: Option<String>,
    pub latest_user_authored_message_at: Option<String>,
    pub has_actionable_proposed_plan: i64,
}

fn build_query(options: &ShellRowOptions) -> Option<(String, Vec<Value>)> {
    let mut query = String::from(SELECT_SHELL_THREAD_ROWS);
    let mut params = vec![Value::Text(IDLE_COMPACTION_TEXT.to_string()); 7];

    if options.include_deleted {
        query.push_str("\nWHERE 1 = 1");
    } else {
        query.push_str("\nWHERE t.deleted_at IS NULL");
    }
    if options.listed_only {
        query.push_str(
            r#"
  AND json_extract(t.payload_json, '$.lineage.relationshipToParent') IS NOT 'subagent'
  AND json_extract(t.payload_json, '$.lineage.sideChat') IS NOT 1"#,
        );
    }
    if let Some(thread_id) = &options.thread_id {
        query.push_str("\n  AND t.thread_id = ?");
        params.push(Value::Text(thread_id.clone()));
    }
    if let Some(project_id) = &options.project_id {
        query.push_str("\n  AND t.project_id = ?");
        params.push(Value::Text(project_id.clone()));
    }
    match options.location {
        Some(ShellLocation::Active) => query.push_str("\n  AND t.archived_at IS NULL"),
        Some(ShellLocation::Archive) => query.push_str("\n  AND t.archived_at IS NOT NULL"),
        None => {}
    }
    if options.unsettled_only {
        query.push_str(
            r#"
  AND json_extract(t.payload_json, '$.settledAt') IS NULL
  AND json_extract(t.payload_json, '$.settledOverride') IS NOT 'settled'"#,
        );
    }
    if let Some(family_of) = &options.family_of {
        query.push_str(
            r#"
  AND CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END = (SELECT json_extract(member.payload_json, '$.lineage.rootThreadId') FROM orchestration_v2_projection_threads member WHERE member.thread_id = ?)"#,
        );
        params.push(Value::Text(family_of.clone()));
    }
    if let Some(worktree_path) = &options.worktree_path {
        query.push_str(
            r#"
  AND CASE WHEN json_valid(t.payload_json) THEN lower(rtrim(replace(trim(json_extract(t.payload_json, '$.worktreePath')), '\', '/'), '/')) END = lower(rtrim(replace(trim(?), '\', '/'), '/'))"#,
        );
        params.push(Value::Text(worktree_path.clone()));
    }
    if let Some(thread_ids) = &options.thread_ids {
        query.push_str("\n  AND t.thread_id IN (SELECT value FROM json_each(?))");
        let ids = serde_json::to_string(thread_ids).ok()?;
        params.push(Value::Text(ids));
    }
    query.push_str("\n ORDER BY t.updated_at ASC, t.thread_id ASC");
    Some((query, params))
}

fn read_row(row: &rusqlite::Row<'_>) -> Option<ShellThreadRow> {
    Some(ShellThreadRow {
        thread_id: row.get("thread_id").ok()?,
        payload_json: row.get("payload_json").ok()?,
        forked_from_run_source_thread_id: row.get("forked_from_run_source_thread_id").ok()?,
        worktree_path: row.get("worktree_path").ok()?,
        latest_run_id: row.get("latest_run_id").ok()?,
        latest_run_status: row.get("latest_run_status").ok()?,
        latest_run_requested_at: row.get("latest_run_requested_at").ok()?,
        latest_run_started_at: row.get("latest_run_started_at").ok()?,
        latest_run_completed_at: row.get("latest_run_completed_at").ok()?,
        latest_run_stop_requested: row.get("latest_run_stop_requested").ok()?,
        latest_run_background_wake: row.get("latest_run_background_wake").ok()?,
        active_run_id: row.get("active_run_id").ok()?,
        active_run_status: row.get("active_run_status").ok()?,
        activity_run_status: row.get("activity_run_status").ok()?,
        activity_run_started_at: row.get("activity_run_started_at").ok()?,
        last_error: (row.get::<_, Option<NodeText>>("last_error").ok()?).map(|text| text.0),
        terminal_failure_payload_json: row.get("terminal_failure_payload_json").ok()?,
        blocking_run_id: row.get("blocking_run_id").ok()?,
        blocking_run_requested_at: row.get("blocking_run_requested_at").ok()?,
        blocking_run_started_at: row.get("blocking_run_started_at").ok()?,
        blocking_run_completed_at: row.get("blocking_run_completed_at").ok()?,
        blocking_run_stop_requested: row.get("blocking_run_stop_requested").ok()?,
        blocking_run_background_wake: row.get("blocking_run_background_wake").ok()?,
        blocking_failure_payload_json: row.get("blocking_failure_payload_json").ok()?,
        pending_request_payload_json: row.get("pending_request_payload_json").ok()?,
        pending_secret_request_payload_json: row.get("pending_secret_request_payload_json").ok()?,
        pending_link_request_payload_json: row.get("pending_link_request_payload_json").ok()?,
        latest_user_message_at: row.get("latest_user_message_at").ok()?,
        latest_user_authored_message_at: row.get("latest_user_authored_message_at").ok()?,
        has_actionable_proposed_plan: row.get("has_actionable_proposed_plan").ok()?,
    })
}

/// `selectShellThreadRows`. `None` when SQLite fails or a column has an unexpected type.
/// The threads the worktree cleanup sweep reads: active and archived threads with a worktree path
/// and other members of their lineage, limited to the fields the sweep uses.
pub fn get_worktree_cleanup_threads(connection: &Connection) -> Option<Vec<serde_json::Value>> {
    let mut statement = connection
        .prepare(
            r#"
  WITH valid AS (
    SELECT thread_id, payload_json
    FROM orchestration_v2_projection_threads
    WHERE deleted_at IS NULL AND json_valid(payload_json)
  ),
  worktree_roots(root) AS (
    SELECT DISTINCT json_extract(payload_json, '$.lineage.rootThreadId')
    FROM valid
    WHERE json_extract(payload_json, '$.worktreePath') IS NOT NULL
  )
  SELECT json_object(
    'id', json_extract(t.payload_json, '$.id'),
    'projectId', json_extract(t.payload_json, '$.projectId'),
    'title', json_extract(t.payload_json, '$.title'),
    'branch', json_extract(t.payload_json, '$.branch'),
    'worktreePath', json_extract(t.payload_json, '$.worktreePath'),
    'status', json_extract(t.payload_json, '$.status'),
    'activeRunId', json_extract(t.payload_json, '$.activeRunId'),
    'pendingBackgroundTasks', json_extract(t.payload_json, '$.pendingBackgroundTasks'),
    'pendingRuntimeRequest', json_extract(t.payload_json, '$.pendingRuntimeRequest'),
    'usageLimitResetAt', json_extract(t.payload_json, '$.usageLimitResetAt'),
    'lastErrorClass', json_extract(t.payload_json, '$.lastErrorClass'),
    'archivedAt', json_extract(t.payload_json, '$.archivedAt'),
    'settledOverride', json_extract(t.payload_json, '$.settledOverride'),
    'settledAt', json_extract(t.payload_json, '$.settledAt'),
    'updatedAt', json_extract(t.payload_json, '$.updatedAt'),
    'latestRunId', json_extract(t.payload_json, '$.latestRunId'),
    'latestRunCompletedAt', json_extract(t.payload_json, '$.latestRunCompletedAt'),
    'limitRecovery', json_extract(t.payload_json, '$.limitRecovery'),
    'createdAt', json_extract(t.payload_json, '$.createdAt'),
    'latestUserMessageAt', json_extract(t.payload_json, '$.latestUserMessageAt'),
    'latestRunRequestedAt', json_extract(t.payload_json, '$.latestRunRequestedAt'),
    'latestRunStartedAt', json_extract(t.payload_json, '$.latestRunStartedAt'),
    'lineage', json_extract(t.payload_json, '$.lineage'),
    'pinnedAt', json_extract(t.payload_json, '$.pinnedAt')
  )
  FROM valid t
  WHERE json_extract(t.payload_json, '$.worktreePath') IS NOT NULL
    OR json_extract(t.payload_json, '$.lineage.rootThreadId') IN (
      SELECT root FROM worktree_roots WHERE root IS NOT NULL
    )
"#,
        )
        .ok()?;
    let mut rows = statement.query([]).ok()?;
    let mut threads = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let json: String = row.get(0).ok()?;
        threads.push(serde_json::from_str(&json).ok()?);
    }
    Some(threads)
}

pub fn select_shell_thread_rows(
    connection: &Connection,
    options: &ShellRowOptions,
) -> Option<Vec<ShellThreadRow>> {
    let (query, params) = build_query(options)?;
    let mut statement = connection.prepare(&query).ok()?;
    let mut rows = statement.query(params_from_iter(params)).ok()?;
    let mut result = Vec::new();
    while let Some(row) = rows.next().ok()? {
        result.push(read_row(row)?);
    }
    Some(result)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::Value;

    const SCHEMA_SQL: &str = r###"CREATE TABLE orchestration_v2_projection_threads (
  thread_id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL,
  title TEXT NOT NULL,
  default_provider TEXT NOT NULL,
  runtime_mode TEXT NOT NULL,
  interaction_mode TEXT NOT NULL,
  active_provider_thread_id TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  archived_at TEXT,
  deleted_at TEXT,
  payload_json TEXT NOT NULL
, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_runs (
  run_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  ordinal INTEGER NOT NULL,
  provider TEXT NOT NULL,
  provider_thread_id TEXT,
  status TEXT NOT NULL,
  requested_at TEXT NOT NULL,
  completed_at TEXT,
  payload_json TEXT NOT NULL
, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_messages (
  message_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  run_id TEXT,
  node_id TEXT,
  role TEXT NOT NULL,
  streaming INTEGER NOT NULL,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
, search_text TEXT);
CREATE TABLE orchestration_v2_projection_turn_items (
  turn_item_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  run_id TEXT,
  node_id TEXT,
  provider_thread_id TEXT,
  provider_turn_id TEXT,
  parent_item_id TEXT,
  ordinal INTEGER NOT NULL,
  type TEXT NOT NULL,
  status TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
, inline_work_output INTEGER NOT NULL DEFAULT 0);
CREATE TABLE orchestration_v2_projection_runtime_requests (
  runtime_request_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  node_id TEXT NOT NULL,
  provider_turn_id TEXT,
  kind TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL,
  resolved_at TEXT,
  payload_json TEXT NOT NULL
);
CREATE TABLE orchestration_v2_projection_plans (
  plan_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  run_id TEXT,
  node_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  status TEXT NOT NULL,
  payload_json TEXT NOT NULL
);
CREATE TABLE orchestration_v2_projection_provider_sessions (
  provider_session_id TEXT PRIMARY KEY,
  thread_id TEXT,
  provider TEXT NOT NULL,
  status TEXT NOT NULL,
  model TEXT,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
, driver TEXT, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_provider_session_bindings (
  provider_session_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  PRIMARY KEY (provider_session_id, thread_id)
);
CREATE TABLE orchestration_v2_projection_provider_threads (
  provider_thread_id TEXT PRIMARY KEY,
  thread_id TEXT,
  owner_node_id TEXT,
  provider TEXT NOT NULL,
  provider_session_id TEXT,
  status TEXT NOT NULL,
  first_run_ordinal INTEGER,
  last_run_ordinal INTEGER,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
, driver TEXT, provider_instance_id TEXT);
CREATE INDEX orchestration_v2_projection_runs_thread_status_idx ON orchestration_v2_projection_runs(thread_id, status);
CREATE INDEX orchestration_v2_projection_turn_items_thread_run_idx
  ON orchestration_v2_projection_turn_items(thread_id, run_id)
;
CREATE INDEX orchestration_v2_projection_turn_items_waiting_link_idx
  ON orchestration_v2_projection_turn_items(thread_id, updated_at DESC, turn_item_id DESC)
  WHERE type = 'link_request' AND status = 'waiting'
;"###;
    const ROWS_SQL: &str = r###"INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json, provider_instance_id) VALUES
 ('a','p1','A','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T01:00:00.000Z',NULL,NULL,'{"lineage":{"rootThreadId":"a"},"worktreePath":"C:\\Work\\Repo\\"}','codex'),
 ('b','p1','B','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T02:00:00.000Z',NULL,NULL,'{"lineage":{"rootThreadId":"a","parentThreadId":"a","relationshipToParent":"subagent"}}','codex'),
 ('c','p2','C','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T03:00:00.000Z',NULL,NULL,'{"lineage":{"rootThreadId":"c"}}','codex'),
 ('d','p1','D','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T04:00:00.000Z',NULL,NULL,'{"lineage":{"rootThreadId":"a","parentThreadId":"a","relationshipToParent":"fork"},"forkedFrom":{"type":"run","threadId":"a","runId":"ra1"},"worktreePath":" c:/work/repo "}','codex'),
 ('e','p2','E','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T05:00:00.000Z',NULL,NULL,'{"lineage":{"rootThreadId":"e","sideChat":true},"forkedFrom":{"type":"run","threadId":"c","runId":"rc1"},"settledOverride":"settled","settledAt":"2026-01-02T00:00:00.000Z"}','codex'),
 ('f','p1','F','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T06:00:00.000Z','2026-01-03T00:00:00.000Z',NULL,'{"lineage":{"rootThreadId":"f"}}','codex'),
 ('g','p1','G','codex','full-access','default','2026-01-01T00:00:00.000Z','2026-01-01T07:00:00.000Z',NULL,'2026-01-04T00:00:00.000Z','{"lineage":{"rootThreadId":"a"},"forkedFrom":{"type":"run","threadId":"c","runId":"rc1"}}','codex');
INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, completed_at, payload_json, provider_instance_id) VALUES
 ('ra1','a',1,'codex','completed','2026-01-01T00:10:00.000Z','2026-01-01T00:20:00.000Z','{"userMessageId":"ma1","startedAt":"2026-01-01T00:11:00.000Z","rootNodeId":"na1"}','codex'),
 ('rb1','b',1,'codex','running','2026-01-01T01:10:00.000Z',NULL,'{"userMessageId":"mb1","startedAt":"2026-01-01T01:11:00.000Z","workStartedAt":"2026-01-01T01:12:00.000Z","rootNodeId":"nb1"}','codex'),
 ('rc1','c',1,'codex','failed','2026-01-01T02:10:00.000Z','2026-01-01T02:20:00.000Z','{"userMessageId":"mc1","startedAt":"2026-01-01T02:11:00.000Z","rootNodeId":"nc1"}','codex'),
 ('rc2','c',2,'codex','queued','2026-01-01T02:30:00.000Z',NULL,'{"userMessageId":"mc2","startedAt":null}','codex'),
 ('rd1','d',1,'codex','waiting','2026-01-01T03:10:00.000Z',NULL,'{"userMessageId":"md1","startedAt":"2026-01-01T03:11:00.000Z","rootNodeId":"nd1"}','codex'),
 ('re1','e',1,'codex','completed','2026-01-01T04:10:00.000Z','2026-01-01T04:20:00.000Z','{"userMessageId":"me1","startedAt":"2026-01-01T04:11:00.000Z"}','codex'),
 ('re2','e',2,'codex','queued','2026-01-01T04:30:00.000Z',NULL,'{"userMessageId":"me2","queueHeld":true,"startedAt":null}','codex'),
 ('rf1','f',1,'codex','rolled_back','2026-01-01T05:10:00.000Z','2026-01-01T05:20:00.000Z','{"userMessageId":"mf1","startedAt":"2026-01-01T05:11:00.000Z"}','codex'),
 ('rf2','f',2,'codex','cancelled','2026-01-01T05:30:00.000Z','2026-01-01T05:31:00.000Z','{"userMessageId":"mf2","startedAt":null}','codex');
INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, run_id, role, streaming, created_at, updated_at, payload_json) VALUES
 ('ma1','a','ra1','user',0,'2026-01-01T00:10:00.000Z','2026-01-01T00:10:00.000Z','{"createdBy":"user","text":"Fix it"}'),
 ('ma2','a','ra1','assistant',0,'2026-01-01T00:15:00.000Z','2026-01-01T00:15:00.000Z','{"createdBy":"agent","text":"Done"}'),
 ('mb1','b','rb1','user',0,'2026-01-01T01:10:00.000Z','2026-01-01T01:10:00.000Z','{"createdBy":"agent","creationSource":"mcp","text":"Review"}'),
 ('mc1','c','rc1','user',0,'2026-01-01T02:10:00.000Z','2026-01-01T02:10:00.000Z','{"createdBy":"user","text":"Go"}'),
 ('mc2','c','rc2','user',0,'2026-01-01T02:30:00.000Z','2026-01-01T02:30:00.000Z','{"createdBy":"user","text":"Again"}'),
 ('md1','d','rd1','user',0,'2026-01-01T03:10:00.000Z','2026-01-01T03:10:00.000Z','{"createdBy":"system","text":"Command finished","notification":{"source":{"kind":"command"},"outcome":"updated"}}'),
 ('me1','e','re1','user',0,'2026-01-01T04:10:00.000Z','2026-01-01T04:10:00.000Z','{"createdBy":"agent","creationSource":"server","text":" /Compact "}'),
 ('me2','e','re2','user',0,'2026-01-01T04:30:00.000Z','2026-01-01T04:30:00.000Z','{"createdBy":"user","text":"Later"}');
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, node_id, ordinal, type, status, updated_at, payload_json) VALUES
 ('ia1','a','ra1','na1',1,'user_message','completed','2026-01-01T00:10:00.000Z','{"id":"ia1"}'),
 ('ia2','a','ra1','na1',2,'assistant_message','completed','2026-01-01T00:15:00.000Z','{"id":"ia2"}'),
 ('ib1','b','rb1','nb1',1,'run_interrupt_request','completed','2026-01-01T01:20:00.000Z','{"id":"ib1"}'),
 ('ib2','b','rb1','nb1',2,'dynamic_tool','running','2026-01-01T01:21:00.000Z','{"id":"ib2","toolName":"t3_thread_wait"}'),
 ('ic1','c','rc1','nc1',1,'error','failed','2026-01-01T02:19:00.000Z','{"id":"ic1","failure":"older"}'),
 ('ic2','c','rc1','nc1',2,'error','failed','2026-01-01T02:20:00.000Z','{"id":"ic2","failure":"newer"}'),
 ('ic3','c','rc1','other',3,'error','failed','2026-01-01T02:21:00.000Z','{"id":"ic3","failure":"not root"}'),
 ('ic4','c','rc2',NULL,1,'user_message','pending','2026-01-01T02:30:00.000Z','{"id":"ic4","inputIntent":"queued_turn"}'),
 ('id1','d','rd1','nd1',1,'secret_request','waiting','2026-01-01T03:15:00.000Z','{"id":"id1"}'),
 ('id2','d',NULL,'nd1',2,'link_request','waiting','2026-01-01T03:16:00.000Z','{"id":"id2"}'),
 ('id3','d','rd1','nd1',3,'command_execution','running','2026-01-01T03:17:00.000Z','{"id":"id3"}'),
 ('ie1','e','re1',NULL,1,'compaction','completed','2026-01-01T04:15:00.000Z','{"id":"ie1"}'),
 ('if1','f','rf1',NULL,1,'user_message','completed','2026-01-01T05:10:00.000Z','{"id":"if1"}'),
 ('if2','f','rf2',NULL,2,'user_message','pending','2026-01-01T05:30:00.000Z','{"id":"if2","inputIntent":"queued_turn"}'),
 ('if3','f',NULL,NULL,3,'system_notice','completed','2026-01-01T05:40:00.000Z','{"id":"if3"}');
INSERT INTO orchestration_v2_projection_runtime_requests (runtime_request_id, thread_id, node_id, kind, status, created_at, payload_json) VALUES
 ('qb1','b','nb1','user_input','pending','2026-01-01T01:30:00.000Z','{"id":"qb1"}'),
 ('qb2','b','nb1','command','pending','2026-01-01T01:25:00.000Z','{"id":"qb2"}'),
 ('qb3','b','nb1','command','resolved','2026-01-01T01:40:00.000Z','{"id":"qb3"}');
INSERT INTO orchestration_v2_projection_plans (plan_id, thread_id, run_id, node_id, kind, status, payload_json) VALUES
 ('pa1','a','ra1','na1','proposed_plan','active','{}'),
 ('pc1','c','rc1','nc1','proposed_plan','superseded','{}');
INSERT INTO orchestration_v2_projection_provider_sessions (provider_session_id, thread_id, provider, status, updated_at, payload_json, provider_instance_id) VALUES
 ('ps-c1','c','codex','error','2026-01-01T02:20:00.000Z','{"lastError":"Rate limited"}','codex'),
 ('ps-c0','c','codex','stopped','2026-01-01T02:00:00.000Z','{"lastError":"old"}','codex'),
 ('ps-c2','c','claudeAgent','error','2026-01-01T02:25:00.000Z','{"lastError":"other instance"}','claudeAgent');
INSERT INTO orchestration_v2_projection_provider_session_bindings (provider_session_id, thread_id) VALUES ('ps-c1','c'),('ps-c0','c'),('ps-c2','c');
INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, thread_id, owner_node_id, provider, status, updated_at, payload_json, provider_instance_id) VALUES
 ('pt-a','a',NULL,'codex','idle','2026-01-01T00:20:00.000Z','{"id":"pt-a"}','codex'),
 ('pt-d','d',NULL,'claudeAgent','active','2026-01-01T03:20:00.000Z','{"id":"pt-d"}','claudeAgent'),
 ('pt-x',NULL,'nx','codex','idle','2026-01-01T03:20:00.000Z','{"id":"pt-x"}','codex');"###;
    const EXPECTED_ROWS_JSON: &str = r###"{"thread_id":"a","payload_json":"{\"lineage\":{\"rootThreadId\":\"a\"},\"worktreePath\":\"C:\\\\Work\\\\Repo\\\\\"}","forked_from_run_source_thread_id":null,"worktree_path":"C:\\Work\\Repo\\","latest_run_id":"ra1","latest_run_status":"completed","latest_run_requested_at":"2026-01-01T00:10:00.000Z","latest_run_started_at":"2026-01-01T00:11:00.000Z","latest_run_completed_at":"2026-01-01T00:20:00.000Z","latest_run_stop_requested":0,"latest_run_background_wake":0,"active_run_id":null,"active_run_status":null,"activity_run_status":null,"activity_run_started_at":null,"last_error":null,"terminal_failure_payload_json":null,"blocking_run_id":null,"blocking_run_requested_at":null,"blocking_run_started_at":null,"blocking_run_completed_at":null,"blocking_run_stop_requested":0,"blocking_run_background_wake":0,"blocking_failure_payload_json":null,"pending_request_payload_json":null,"pending_secret_request_payload_json":null,"pending_link_request_payload_json":null,"latest_user_message_at":"2026-01-01T00:10:00.000Z","latest_user_authored_message_at":"2026-01-01T00:10:00.000Z","has_actionable_proposed_plan":1}
{"thread_id":"b","payload_json":"{\"lineage\":{\"rootThreadId\":\"a\",\"parentThreadId\":\"a\",\"relationshipToParent\":\"subagent\"}}","forked_from_run_source_thread_id":null,"worktree_path":null,"latest_run_id":"rb1","latest_run_status":"running","latest_run_requested_at":"2026-01-01T01:10:00.000Z","latest_run_started_at":"2026-01-01T01:11:00.000Z","latest_run_completed_at":null,"latest_run_stop_requested":1,"latest_run_background_wake":0,"active_run_id":"rb1","active_run_status":"running","activity_run_status":"running","activity_run_started_at":"2026-01-01T01:12:00.000Z","last_error":null,"terminal_failure_payload_json":null,"blocking_run_id":null,"blocking_run_requested_at":null,"blocking_run_started_at":null,"blocking_run_completed_at":null,"blocking_run_stop_requested":0,"blocking_run_background_wake":0,"blocking_failure_payload_json":null,"pending_request_payload_json":"{\"id\":\"qb2\"}","pending_secret_request_payload_json":null,"pending_link_request_payload_json":null,"latest_user_message_at":"2026-01-01T01:10:00.000Z","latest_user_authored_message_at":null,"has_actionable_proposed_plan":0}
{"thread_id":"c","payload_json":"{\"lineage\":{\"rootThreadId\":\"c\"}}","forked_from_run_source_thread_id":null,"worktree_path":null,"latest_run_id":"rc2","latest_run_status":"queued","latest_run_requested_at":"2026-01-01T02:30:00.000Z","latest_run_started_at":null,"latest_run_completed_at":null,"latest_run_stop_requested":0,"latest_run_background_wake":0,"active_run_id":null,"active_run_status":null,"activity_run_status":null,"activity_run_started_at":null,"last_error":"Rate limited","terminal_failure_payload_json":null,"blocking_run_id":"rc1","blocking_run_requested_at":"2026-01-01T02:10:00.000Z","blocking_run_started_at":"2026-01-01T02:11:00.000Z","blocking_run_completed_at":"2026-01-01T02:20:00.000Z","blocking_run_stop_requested":0,"blocking_run_background_wake":0,"blocking_failure_payload_json":"{\"id\":\"ic2\",\"failure\":\"newer\"}","pending_request_payload_json":null,"pending_secret_request_payload_json":null,"pending_link_request_payload_json":null,"latest_user_message_at":"2026-01-01T02:30:00.000Z","latest_user_authored_message_at":"2026-01-01T02:30:00.000Z","has_actionable_proposed_plan":0}
{"thread_id":"d","payload_json":"{\"lineage\":{\"rootThreadId\":\"a\",\"parentThreadId\":\"a\",\"relationshipToParent\":\"fork\"},\"forkedFrom\":{\"type\":\"run\",\"threadId\":\"a\",\"runId\":\"ra1\"},\"worktreePath\":\" c:/work/repo \"}","forked_from_run_source_thread_id":"a","worktree_path":" c:/work/repo ","latest_run_id":"rd1","latest_run_status":"waiting","latest_run_requested_at":"2026-01-01T03:10:00.000Z","latest_run_started_at":"2026-01-01T03:11:00.000Z","latest_run_completed_at":null,"latest_run_stop_requested":0,"latest_run_background_wake":1,"active_run_id":null,"active_run_status":null,"activity_run_status":"waiting","activity_run_started_at":"2026-01-01T03:11:00.000Z","last_error":null,"terminal_failure_payload_json":null,"blocking_run_id":null,"blocking_run_requested_at":null,"blocking_run_started_at":null,"blocking_run_completed_at":null,"blocking_run_stop_requested":0,"blocking_run_background_wake":0,"blocking_failure_payload_json":null,"pending_request_payload_json":null,"pending_secret_request_payload_json":"{\"id\":\"id1\"}","pending_link_request_payload_json":"{\"id\":\"id2\"}","latest_user_message_at":"2026-01-01T03:10:00.000Z","latest_user_authored_message_at":null,"has_actionable_proposed_plan":0}
{"thread_id":"e","payload_json":"{\"lineage\":{\"rootThreadId\":\"e\",\"sideChat\":true},\"forkedFrom\":{\"type\":\"run\",\"threadId\":\"c\",\"runId\":\"rc1\"},\"settledOverride\":\"settled\",\"settledAt\":\"2026-01-02T00:00:00.000Z\"}","forked_from_run_source_thread_id":null,"worktree_path":null,"latest_run_id":null,"latest_run_status":null,"latest_run_requested_at":null,"latest_run_started_at":null,"latest_run_completed_at":null,"latest_run_stop_requested":0,"latest_run_background_wake":0,"active_run_id":null,"active_run_status":null,"activity_run_status":null,"activity_run_started_at":null,"last_error":null,"terminal_failure_payload_json":null,"blocking_run_id":null,"blocking_run_requested_at":null,"blocking_run_started_at":null,"blocking_run_completed_at":null,"blocking_run_stop_requested":0,"blocking_run_background_wake":0,"blocking_failure_payload_json":null,"pending_request_payload_json":null,"pending_secret_request_payload_json":null,"pending_link_request_payload_json":null,"latest_user_message_at":"2026-01-01T04:30:00.000Z","latest_user_authored_message_at":"2026-01-01T04:30:00.000Z","has_actionable_proposed_plan":0}
{"thread_id":"f","payload_json":"{\"lineage\":{\"rootThreadId\":\"f\"}}","forked_from_run_source_thread_id":null,"worktree_path":null,"latest_run_id":"rf2","latest_run_status":"cancelled","latest_run_requested_at":"2026-01-01T05:30:00.000Z","latest_run_started_at":null,"latest_run_completed_at":"2026-01-01T05:31:00.000Z","latest_run_stop_requested":0,"latest_run_background_wake":0,"active_run_id":null,"active_run_status":null,"activity_run_status":null,"activity_run_started_at":null,"last_error":null,"terminal_failure_payload_json":null,"blocking_run_id":null,"blocking_run_requested_at":null,"blocking_run_started_at":null,"blocking_run_completed_at":null,"blocking_run_stop_requested":0,"blocking_run_background_wake":0,"blocking_failure_payload_json":null,"pending_request_payload_json":null,"pending_secret_request_payload_json":null,"pending_link_request_payload_json":null,"latest_user_message_at":null,"latest_user_authored_message_at":null,"has_actionable_proposed_plan":0}"###;

    fn database() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(SCHEMA_SQL).unwrap();
        connection.execute_batch(ROWS_SQL).unwrap();
        connection
    }

    fn text(row: &Value, key: &str) -> String {
        row.get(key)
            .and_then(Value::as_str)
            .expect("string column")
            .to_string()
    }

    fn optional_text(row: &Value, key: &str) -> Option<String> {
        row.get(key).and_then(Value::as_str).map(str::to_string)
    }

    fn flag(row: &Value, key: &str) -> i64 {
        row.get(key)
            .and_then(Value::as_i64)
            .expect("integer flag column")
    }

    fn expected_rows() -> Vec<ShellThreadRow> {
        EXPECTED_ROWS_JSON
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let value: Value = serde_json::from_str(line).expect("expected row JSON");
                ShellThreadRow {
                    thread_id: text(&value, "thread_id"),
                    payload_json: text(&value, "payload_json"),
                    forked_from_run_source_thread_id: optional_text(
                        &value,
                        "forked_from_run_source_thread_id",
                    ),
                    worktree_path: optional_text(&value, "worktree_path"),
                    latest_run_id: optional_text(&value, "latest_run_id"),
                    latest_run_status: optional_text(&value, "latest_run_status"),
                    latest_run_requested_at: optional_text(&value, "latest_run_requested_at"),
                    latest_run_started_at: optional_text(&value, "latest_run_started_at"),
                    latest_run_completed_at: optional_text(&value, "latest_run_completed_at"),
                    latest_run_stop_requested: flag(&value, "latest_run_stop_requested"),
                    latest_run_background_wake: flag(&value, "latest_run_background_wake"),
                    active_run_id: optional_text(&value, "active_run_id"),
                    active_run_status: optional_text(&value, "active_run_status"),
                    activity_run_status: optional_text(&value, "activity_run_status"),
                    activity_run_started_at: optional_text(&value, "activity_run_started_at"),
                    last_error: optional_text(&value, "last_error"),
                    terminal_failure_payload_json: optional_text(
                        &value,
                        "terminal_failure_payload_json",
                    ),
                    blocking_run_id: optional_text(&value, "blocking_run_id"),
                    blocking_run_requested_at: optional_text(&value, "blocking_run_requested_at"),
                    blocking_run_started_at: optional_text(&value, "blocking_run_started_at"),
                    blocking_run_completed_at: optional_text(&value, "blocking_run_completed_at"),
                    blocking_run_stop_requested: flag(&value, "blocking_run_stop_requested"),
                    blocking_run_background_wake: flag(&value, "blocking_run_background_wake"),
                    blocking_failure_payload_json: optional_text(
                        &value,
                        "blocking_failure_payload_json",
                    ),
                    pending_request_payload_json: optional_text(
                        &value,
                        "pending_request_payload_json",
                    ),
                    pending_secret_request_payload_json: optional_text(
                        &value,
                        "pending_secret_request_payload_json",
                    ),
                    pending_link_request_payload_json: optional_text(
                        &value,
                        "pending_link_request_payload_json",
                    ),
                    latest_user_message_at: optional_text(&value, "latest_user_message_at"),
                    latest_user_authored_message_at: optional_text(
                        &value,
                        "latest_user_authored_message_at",
                    ),
                    has_actionable_proposed_plan: flag(&value, "has_actionable_proposed_plan"),
                }
            })
            .collect()
    }

    fn ids(connection: &Connection, options: &ShellRowOptions) -> Vec<String> {
        select_shell_thread_rows(connection, options)
            .unwrap()
            .into_iter()
            .map(|row| row.thread_id)
            .collect()
    }

    #[test]
    fn default_options_return_all_six_rows_in_order_with_every_column() {
        let connection = database();
        let rows = select_shell_thread_rows(&connection, &ShellRowOptions::default()).unwrap();
        assert_eq!(rows, expected_rows());
    }

    #[test]
    fn filters_return_expected_thread_ids() {
        let connection = database();
        let options = |update: &dyn Fn(&mut ShellRowOptions)| {
            let mut options = ShellRowOptions::default();
            update(&mut options);
            options
        };

        assert_eq!(
            ids(&connection, &options(&|_| {})),
            ["a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.location = Some(ShellLocation::Active))
            ),
            ["a", "b", "c", "d", "e"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.location = Some(ShellLocation::Archive))
            ),
            ["f"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.project_id = Some("p2".to_string()))
            ),
            ["c", "e"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.unsettled_only = true)
            ),
            ["a", "b", "c", "d", "f"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.family_of = Some("b".to_string()))
            ),
            ["a", "b", "d"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.family_of = Some("ghost".to_string()))
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.worktree_path = Some("c:\\work\\REPO".to_string()))
            ),
            ["a", "d"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.thread_ids =
                    Some(vec!["c".to_string(), "a".to_string(), "zz".to_string()]))
            ),
            ["a", "c"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.thread_ids = Some(Vec::new()))
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            ids(&connection, &options(&|options| options.listed_only = true)),
            ["a", "c", "d", "f"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| {
                    options.thread_id = Some("g".to_string());
                    options.include_deleted = true;
                })
            ),
            ["g"]
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| options.thread_id = Some("g".to_string()))
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            ids(
                &connection,
                &options(&|options| {
                    options.location = Some(ShellLocation::Active);
                    options.project_id = Some("p1".to_string());
                    options.unsettled_only = true;
                })
            ),
            ["a", "b", "d"]
        );
    }

    #[test]
    fn missing_status_index_returns_none() {
        let connection = database();
        connection
            .execute_batch("DROP INDEX orchestration_v2_projection_runs_thread_status_idx;")
            .unwrap();
        assert_eq!(
            select_shell_thread_rows(&connection, &ShellRowOptions::default()),
            None
        );
    }

    #[test]
    fn worktree_cleanup_query_reads_only_worktree_families_and_skips_unreadable_payloads() {
        let connection = database();
        connection
            .execute_batch(
                r#"
          INSERT INTO orchestration_v2_projection_threads (
            thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
            created_at, updated_at, archived_at, deleted_at, payload_json, provider_instance_id
          ) VALUES (
            'bad', 'p1', 'Bad', 'codex', 'full-access', 'default',
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z',
            '2026-01-02T00:00:00.000Z', NULL, 'not json', 'codex'
          )
        "#,
            )
            .unwrap();
        let threads = get_worktree_cleanup_threads(&connection).unwrap();
        let mut ids: Vec<&str> = threads
            .iter()
            .filter_map(|thread| thread["id"].as_str())
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["a", "b", "d"]);
        assert_eq!(threads[0]["worktreePath"], "C:\\Work\\Repo\\");
        let keys: Vec<&str> = threads[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(keys.contains(&"lineage"));
        assert!(!keys.contains(&"forkedFrom"));
        assert!(!keys.contains(&"pullRequests"));
    }
}
