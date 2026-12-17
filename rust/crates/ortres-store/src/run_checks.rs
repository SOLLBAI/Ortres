use rusqlite::{Connection, OptionalExtension, params};

fn thread_exists(connection: &Connection, thread_id: &str) -> rusqlite::Result<bool> {
    let mut statement = connection.prepare(
        "SELECT thread_id FROM orchestration_v2_projection_threads WHERE thread_id = ? LIMIT 1",
    )?;
    let found = statement.query_row([thread_id], |_| Ok(())).optional()?;
    Ok(found.is_some())
}

fn row_exists(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> rusqlite::Result<bool> {
    let mut statement = connection.prepare(sql)?;
    let found = statement.query_row(params, |_| Ok(())).optional()?;
    Ok(found.is_some())
}

pub fn has_unpaired_run_interrupt_request(
    connection: &Connection,
    thread_id: &str,
    request_id: &str,
    result_id: &str,
) -> Option<bool> {
    let pending: i64 = connection
        .query_row(
            r#"SELECT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ? AND turn_item_id = ?
        ) AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ? AND turn_item_id = ?
        ) AS pending"#,
            params![thread_id, request_id, thread_id, result_id],
            |row| row.get(0),
        )
        .ok()?;
    Some(pending != 0)
}

/// `Some(None)` when the thread does not exist (Node's `ProjectionStoreThreadNotFoundError`).
pub fn has_run_interrupt_request(
    connection: &Connection,
    thread_id: &str,
    run_id: &str,
) -> Option<Option<bool>> {
    if !thread_exists(connection, thread_id).ok()? {
        return Some(None);
    }
    let found = row_exists(
        connection,
        r#"SELECT 1 AS found FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ? AND run_id = ? AND type = 'run_interrupt_request'
          LIMIT 1"#,
        params![thread_id, run_id],
    )
    .ok()?;
    Some(Some(found))
}

/// `Some(None)` when the thread does not exist.
pub fn can_start_queued_run(connection: &Connection, thread_id: &str) -> Option<Option<bool>> {
    if !thread_exists(connection, thread_id).ok()? {
        return Some(None);
    }
    let ready = row_exists(
        connection,
        r#"SELECT 1 AS ready FROM orchestration_v2_projection_threads AS thread
          WHERE thread.thread_id = ? AND thread.archived_at IS NULL AND thread.deleted_at IS NULL
            AND EXISTS (SELECT 1 FROM orchestration_v2_projection_runs
              WHERE thread_id = ? AND status = 'queued'
                AND json_extract(payload_json, '$.queueHeld') IS NOT 1)
            AND NOT EXISTS (SELECT 1 FROM orchestration_v2_projection_runs
              WHERE thread_id = ?
                AND status IN ('preparing', 'starting', 'running', 'waiting'))"#,
        params![thread_id, thread_id, thread_id],
    )
    .ok()?;
    Some(Some(ready))
}

pub fn has_pending_delegated_completion(
    connection: &Connection,
    child_thread_id: &str,
) -> Option<bool> {
    row_exists(
        connection,
        r#"SELECT 1 FROM orchestration_v2_projection_subagents AS task
        LEFT JOIN orchestration_v2_projection_runs AS owner ON owner.run_id = task.run_id
        WHERE task.child_thread_id = ? AND task.origin = 'app_owned'
          AND (json_extract(task.payload_json, '$.result') IS NULL
            OR (task.completion_delivery_state = 'claimed'
              AND json_extract(owner.payload_json, '$.delegatedCompletion.disposition') = 'open'
              AND json_type(owner.payload_json, '$.delegatedCompletion.delivery') = 'object'))
        LIMIT 1"#,
        params![child_thread_id],
    )
    .ok()
}

pub fn transcript_byte_floor(connection: &Connection, thread_id: &str, limit: i64) -> Option<i64> {
    connection
        .query_row(
            r#"WITH tool_rows AS (
          SELECT payload_json FROM orchestration_v2_projection_turn_items
          WHERE thread_id = ?
            AND type IN ('command_execution', 'dynamic_tool')
            AND (run_id IS NULL OR run_id NOT IN (
              SELECT run_id FROM orchestration_v2_projection_runs
              WHERE thread_id = ? AND status = 'rolled_back'
            ))
        )
        SELECT CASE
          WHEN (SELECT COALESCE(SUM(octet_length(payload_json)), 0) FROM tool_rows) <= ?
            THEN 0
          ELSE (
            SELECT COALESCE(SUM(CASE WHEN json_valid(payload_json) THEN (
              SELECT COALESCE(SUM(octet_length(leaf.value)), 0)
              FROM json_tree(tool_rows.payload_json, '$.output') AS leaf
              WHERE leaf.type = 'text'
            ) ELSE 0 END), 0)
            FROM tool_rows
          )
        END AS bytes"#,
            params![thread_id, thread_id, limit],
            |row| row.get(0),
        )
        .ok()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
CREATE TABLE orchestration_v2_projection_threads (
  thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
  default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
  active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_runs (
  run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL,
  provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT,
  payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_turn_items (
  turn_item_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT, provider_thread_id TEXT,
  provider_turn_id TEXT, parent_item_id TEXT, ordinal INTEGER NOT NULL, type TEXT NOT NULL, status TEXT NOT NULL,
  updated_at TEXT NOT NULL, payload_json TEXT NOT NULL, inline_work_output INTEGER NOT NULL DEFAULT 0);
CREATE TABLE orchestration_v2_projection_subagents (
  subagent_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, parent_node_id TEXT NOT NULL,
  provider TEXT NOT NULL, provider_thread_id TEXT, child_thread_id TEXT, origin TEXT NOT NULL,
  status TEXT NOT NULL, started_at TEXT, completed_at TEXT, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL,
  driver TEXT, provider_instance_id TEXT, completion_delivery_state TEXT);

INSERT INTO orchestration_v2_projection_threads
  (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode,
   created_at, updated_at, archived_at, payload_json)
VALUES
  ('th', 'x', 'x', 'x', 'x', 'x', 'x', 'x', NULL, '{}'),
  ('arch', 'x', 'x', 'x', 'x', 'x', 'x', 'x', '2026-01-01T00:00:00.000Z', '{}');

INSERT INTO orchestration_v2_projection_runs
  (run_id, thread_id, ordinal, provider, status, requested_at, payload_json)
VALUES
  ('r1', 'th', 1, 'x', 'completed', 'x', '{}'),
  ('r2', 'th', 2, 'x', 'rolled_back', 'x', '{}'),
  ('r3', 'th', 3, 'x', 'queued', 'x', '{"queueHeld":true}'),
  ('r4', 'th', 4, 'x', 'queued', 'x', '{}'),
  ('ro', 'owner', 1, 'x', 'completed', 'x', '{"delegatedCompletion":{"disposition":"open","delivery":{"at":"x"}}}'),
  ('ra', 'arch', 1, 'x', 'queued', 'x', '{}');

INSERT INTO orchestration_v2_projection_turn_items
  (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json)
VALUES
  ('c1', 'th', 'r1', 1, 'command_execution', 'completed', 'x', '{"output":{"text":"hello"}}'),
  ('c2', 'th', NULL, 2, 'dynamic_tool', 'completed', 'x', '{"output":{"content":[{"text":"héllo"},{"n":5}]}}'),
  ('c3', 'th', 'r2', 3, 'command_execution', 'completed', 'x', '{"output":{"text":"rolled back text"}}'),
  ('m1', 'th', 'r1', 4, 'assistant_message', 'completed', 'x', '{"text":"not a tool"}'),
  ('x1', 'th', 'r1', 5, 'run_interrupt_request', 'completed', 'x', '{}');

INSERT INTO orchestration_v2_projection_subagents
  (subagent_id, thread_id, run_id, parent_node_id, provider, child_thread_id, origin,
   status, updated_at, payload_json, completion_delivery_state)
VALUES
  ('sa1', 'owner', 'ro', 'x', 'x', 'c-open', 'app_owned', 'x', 'x', '{}', NULL),
  ('sa2', 'owner', 'ro', 'x', 'x', 'c-done', 'app_owned', 'x', 'x', '{"result":{"ok":true}}', NULL),
  ('sa3', 'owner', 'ro', 'x', 'x', 'c-claimed', 'app_owned', 'x', 'x', '{"result":{"ok":true}}', 'claimed'),
  ('sa4', 'owner', 'ro', 'x', 'x', 'c-native', 'provider_native', 'x', 'x', '{}', NULL);
"#;

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(FIXTURE).unwrap();
        connection
    }

    #[test]
    fn floors_the_transcript_at_the_tool_output_bytes() {
        let connection = fixture();
        assert_eq!(transcript_byte_floor(&connection, "th", 76), Some(11));
        assert_eq!(transcript_byte_floor(&connection, "th", 77), Some(0));
        assert_eq!(transcript_byte_floor(&connection, "th", 0), Some(11));
        assert_eq!(transcript_byte_floor(&connection, "nope", 0), Some(0));
    }

    #[test]
    fn finds_pending_delegated_completions() {
        let connection = fixture();
        assert_eq!(
            has_pending_delegated_completion(&connection, "c-open"),
            Some(true)
        );
        assert_eq!(
            has_pending_delegated_completion(&connection, "c-done"),
            Some(false)
        );
        assert_eq!(
            has_pending_delegated_completion(&connection, "c-claimed"),
            Some(true)
        );
        assert_eq!(
            has_pending_delegated_completion(&connection, "c-native"),
            Some(false)
        );
        assert_eq!(
            has_pending_delegated_completion(&connection, "none"),
            Some(false)
        );
    }

    #[test]
    fn reports_run_interrupt_requests_or_a_missing_thread() {
        let connection = fixture();
        assert_eq!(
            has_run_interrupt_request(&connection, "th", "r1"),
            Some(Some(true))
        );
        assert_eq!(
            has_run_interrupt_request(&connection, "th", "r4"),
            Some(Some(false))
        );
        assert_eq!(
            has_run_interrupt_request(&connection, "ghost", "r1"),
            Some(None)
        );
    }

    #[test]
    fn decides_when_a_queued_run_can_start() {
        let connection = fixture();
        assert_eq!(can_start_queued_run(&connection, "th"), Some(Some(true)));
        assert_eq!(can_start_queued_run(&connection, "arch"), Some(Some(false)));
        assert_eq!(can_start_queued_run(&connection, "ghost"), Some(None));
        connection
            .execute(
                "UPDATE orchestration_v2_projection_runs SET status = 'running' WHERE run_id = 'r1'",
                [],
            )
            .unwrap();
        assert_eq!(can_start_queued_run(&connection, "th"), Some(Some(false)));
    }

    #[test]
    fn detects_an_unpaired_run_interrupt_request() {
        let connection = fixture();
        assert_eq!(
            has_unpaired_run_interrupt_request(&connection, "th", "x1", "x1-result"),
            Some(true)
        );
        assert_eq!(
            has_unpaired_run_interrupt_request(&connection, "th", "x1", "c1"),
            Some(false)
        );
        assert_eq!(
            has_unpaired_run_interrupt_request(&connection, "th", "missing", "c1"),
            Some(false)
        );
    }

    #[test]
    fn returns_none_when_the_query_fails() {
        let connection = fixture();
        connection
            .execute_batch("DROP TABLE orchestration_v2_projection_turn_items")
            .unwrap();
        assert_eq!(transcript_byte_floor(&connection, "th", 0), None);
    }
}
