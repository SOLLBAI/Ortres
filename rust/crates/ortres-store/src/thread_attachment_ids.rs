use std::collections::HashSet;

use ortres_shared::js_json;
use rusqlite::{Connection, params};
use serde_json::Value;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const MCP_APP_OUTPUT_KEY: &str = "t3McpApp";

const LAST_RUNS_SHOWN_BY_LIVE_FORKS: &str = r#"
        WITH RECURSIVE showing(thread_id, deleted_at, through) AS (
          SELECT fork.thread_id, fork.deleted_at, fork_run.ordinal
          FROM orchestration_v2_projection_context_transfers AS transfer
          JOIN orchestration_v2_projection_threads AS fork
            ON fork.thread_id = transfer.target_thread_id
          JOIN orchestration_v2_projection_runs AS fork_run
            ON fork_run.run_id = json_extract(fork.payload_json, '$.forkedFrom.runId')
          WHERE transfer.source_thread_id = ?
            AND transfer.type = 'fork'
            AND fork_run.thread_id = ?
            AND json_extract(fork.payload_json, '$.forkedFrom.type') = 'run'
            AND json_extract(fork.payload_json, '$.forkedFrom.threadId') = ?
            AND json_extract(fork.payload_json, '$.lineage.sideChat') IS NOT 1
          UNION
          SELECT child.thread_id, child.deleted_at, showing.through
          FROM showing
          JOIN orchestration_v2_projection_context_transfers AS transfer
            ON transfer.source_thread_id = showing.thread_id AND transfer.type = 'fork'
          JOIN orchestration_v2_projection_threads AS child
            ON child.thread_id = transfer.target_thread_id
          WHERE json_extract(child.payload_json, '$.forkedFrom.type') = 'run'
            AND json_extract(child.payload_json, '$.forkedFrom.threadId') = showing.thread_id
            AND json_extract(child.payload_json, '$.lineage.sideChat') IS NOT 1
        )
        SELECT
          MAX(through) AS with_fork,
          MAX(CASE WHEN thread_id <> ? THEN through END) AS without_fork
        FROM showing
        WHERE deleted_at IS NULL
"#;

const RUN_MESSAGE_ATTACHMENT_IDS: &str = r#"
      SELECT DISTINCT json_extract(attachment.value, '$.id') AS id
      FROM orchestration_v2_projection_messages AS message,
        json_each(message.payload_json, '$.attachments') AS attachment
      WHERE message.thread_id = ?
        AND COALESCE((
          SELECT run.ordinal FROM orchestration_v2_projection_runs AS run
          WHERE run.run_id = message.run_id
        ), -1) BETWEEN ? AND ?
"#;

const RUN_ANSWER_ATTACHMENT_IDS: &str = r#"
      SELECT DISTINCT json_extract(attachment.value, '$.id') AS id
      FROM orchestration_v2_projection_turn_items AS item,
        json_each(item.payload_json, '$.questionAnswer.attachmentsByQuestionId') AS question,
        json_each(question.value) AS attachment
      WHERE item.thread_id = ?
        AND item.type = 'user_input_request'
        AND COALESCE((
          SELECT run.ordinal FROM orchestration_v2_projection_runs AS run
          WHERE run.run_id = item.run_id
        ), -1) BETWEEN ? AND ?
"#;

const RUN_RENDER_ITEMS: &str = r#"
      SELECT item.payload_json
      FROM orchestration_v2_projection_turn_items AS item
      WHERE item.thread_id = ?
        AND item.type = 'dynamic_tool'
        AND (item.payload_json LIKE '%htmlRender%'
          OR item.payload_json LIKE ?
          OR item.payload_json LIKE '%preview_recording_stop%')
        AND COALESCE((
          SELECT run.ordinal FROM orchestration_v2_projection_runs AS run
          WHERE run.run_id = item.run_id
        ), -1) BETWEEN ? AND ?
"#;

const DELETED_FORK_SOURCES: &str = r#"
          WITH RECURSIVE source(thread_id) AS (
            SELECT json_extract(thread.payload_json, '$.forkedFrom.threadId')
            FROM orchestration_v2_projection_threads AS thread
            WHERE thread.thread_id = ?
              AND json_extract(thread.payload_json, '$.forkedFrom.type') = 'run'
              AND json_extract(thread.payload_json, '$.lineage.sideChat') IS NOT 1
            UNION
            SELECT json_extract(thread.payload_json, '$.forkedFrom.threadId')
            FROM orchestration_v2_projection_threads AS thread
            JOIN source USING (thread_id)
            WHERE thread.deleted_at IS NOT NULL
              AND json_extract(thread.payload_json, '$.forkedFrom.type') = 'run'
              AND json_extract(thread.payload_json, '$.lineage.sideChat') IS NOT 1
          )
          SELECT thread.thread_id
          FROM source
          JOIN orchestration_v2_projection_threads AS thread USING (thread_id)
          WHERE thread.deleted_at IS NOT NULL
"#;

const PENDING_GUEST_ATTACHMENT_IDS: &str = r#"
          SELECT DISTINCT json_extract(attachment.value, '$.id') AS id
          FROM orchestration_v2_projection_threads AS thread,
            json_each(thread.payload_json, '$.guestShare.messages') AS message,
            json_each(message.value, '$.attachments') AS attachment
          WHERE thread.thread_id = ?
            AND json_extract(message.value, '$.status') = 'pending'
"#;

#[derive(Debug, Clone, PartialEq)]
pub struct RenderItem {
    /// `toolName` when it is a string, else `None`.
    pub tool_name: Option<String>,
    /// `output`, or `None` when the key is missing.
    pub output: Option<Value>,
}

/// `threadHtmlRenderAttachmentIds(threadId, items)`. O43 (#1281) will provide the real one.
pub type RenderAttachmentIds<'a> = &'a dyn Fn(&str, &[RenderItem]) -> Vec<String>;

fn last_runs_shown_by_live_forks(
    connection: &Connection,
    thread_id: &str,
    leaving_fork_id: &str,
) -> Option<(Option<i64>, Option<i64>)> {
    connection
        .query_row(
            LAST_RUNS_SHOWN_BY_LIVE_FORKS,
            params![thread_id, thread_id, thread_id, leaving_fork_id],
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?)),
        )
        .ok()
}

fn id_rows(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Option<Vec<String>> {
    let mut statement = connection.prepare(sql).ok()?;
    let rows = statement
        .query_map(params, |row| row.get::<_, Option<String>>(0))
        .ok()?;
    let mut ids = Vec::new();
    for row in rows {
        if let Some(id) = row.ok()? {
            ids.push(id);
        }
    }
    Some(ids)
}

fn run_attachment_ids(
    connection: &Connection,
    thread_id: &str,
    from: i64,
    through: i64,
    render_attachment_ids: RenderAttachmentIds<'_>,
) -> Option<Vec<String>> {
    let mut ids = id_rows(
        connection,
        RUN_MESSAGE_ATTACHMENT_IDS,
        params![thread_id, from, through],
    )?;
    ids.extend(id_rows(
        connection,
        RUN_ANSWER_ATTACHMENT_IDS,
        params![thread_id, from, through],
    )?);

    let mut statement = connection.prepare(RUN_RENDER_ITEMS).ok()?;
    let rows = statement
        .query_map(
            params![thread_id, format!("%{MCP_APP_OUTPUT_KEY}%"), from, through],
            |row| row.get::<_, String>(0),
        )
        .ok()?;
    let mut items = Vec::new();
    for row in rows {
        let payload_json = row.ok()?;
        let parsed = js_json::parse(&payload_json)?;
        let item = match &parsed {
            Value::Object(map) => RenderItem {
                tool_name: map
                    .get("toolName")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                output: map.get("output").cloned(),
            },
            _ => RenderItem {
                tool_name: None,
                output: None,
            },
        };
        items.push(item);
    }
    ids.extend(render_attachment_ids(thread_id, &items));
    Some(ids)
}

fn unshown_run_attachment_ids(
    connection: &Connection,
    thread_id: &str,
    from: i64,
    through: i64,
    render_attachment_ids: RenderAttachmentIds<'_>,
) -> Option<Vec<String>> {
    let candidates =
        run_attachment_ids(connection, thread_id, from, through, render_attachment_ids)?;
    if from <= -1 || candidates.is_empty() {
        return Some(candidates);
    }
    let retained: HashSet<String> =
        run_attachment_ids(connection, thread_id, -1, from - 1, render_attachment_ids)?
            .into_iter()
            .collect();
    Some(
        candidates
            .into_iter()
            .filter(|id| !retained.contains(id))
            .collect(),
    )
}

fn after_run(ordinal: Option<i64>) -> i64 {
    ordinal.map_or(-1, |ordinal| ordinal + 1)
}

/// `getThreadAttachmentIds(threadId, { includeShownByLiveFork })`. `None` when SQLite fails or a
/// render item's `payload_json` is not JSON.
pub fn get_thread_attachment_ids(
    connection: &Connection,
    thread_id: &str,
    include_shown_by_live_fork: bool,
    render_attachment_ids: RenderAttachmentIds<'_>,
) -> Option<Vec<String>> {
    let deleted_sources = id_rows(connection, DELETED_FORK_SOURCES, params![thread_id])?;
    let own = last_runs_shown_by_live_forks(connection, thread_id, thread_id)?;

    let mut released: Vec<String> = Vec::new();
    if !include_shown_by_live_fork {
        for source in &deleted_sources {
            let shown = last_runs_shown_by_live_forks(connection, source, thread_id)?;
            if shown.0.is_none() {
                continue;
            }
            released.extend(unshown_run_attachment_ids(
                connection,
                source,
                after_run(shown.1),
                shown.0.unwrap_or(-1),
                render_attachment_ids,
            )?);
        }
    }

    let mut ids = unshown_run_attachment_ids(
        connection,
        thread_id,
        if include_shown_by_live_fork {
            -1
        } else {
            after_run(own.0)
        },
        MAX_SAFE_INTEGER,
        render_attachment_ids,
    )?;
    // A guest's waiting files are pending uploads that no message row holds yet.
    ids.extend(id_rows(
        connection,
        PENDING_GUEST_ATTACHMENT_IDS,
        params![thread_id],
    )?);
    ids.extend(released);

    let mut seen = HashSet::new();
    Some(
        ids.into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect(),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const T: &str = "t-0123abcd-4567-89ab-cdef-0123456789ab";

    const FIXTURE: &str = r#"
CREATE TABLE orchestration_v2_projection_threads (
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
CREATE TABLE orchestration_v2_projection_context_transfers (
  context_transfer_id TEXT PRIMARY KEY,
  source_thread_id TEXT NOT NULL,
  target_thread_id TEXT NOT NULL,
  target_run_id TEXT,
  type TEXT NOT NULL,
  status TEXT NOT NULL,
  source_provider TEXT,
  target_provider TEXT,
  updated_at TEXT NOT NULL,
  payload_json TEXT NOT NULL
, source_provider_instance_id TEXT, target_provider_instance_id TEXT);

INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json) VALUES
 ('t','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{"guestShare":{"messages":[{"id":"gm1","status":"pending","attachments":[{"id":"g1"},{"id":"a1"}]},{"id":"gm2","status":"sent","attachments":[{"id":"g2"}]}]}}'),
 ('f1','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{"forkedFrom":{"type":"run","threadId":"t","runId":"r1"}}'),
 ('f2','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,'2026-01-02T00:00:00.000Z','{"forkedFrom":{"type":"run","threadId":"t","runId":"r2"}}'),
 ('side','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{"forkedFrom":{"type":"run","threadId":"t","runId":"r3"},"lineage":{"sideChat":true}}'),
 ('d','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,'2026-01-02T00:00:00.000Z','{}'),
 ('g','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{"forkedFrom":{"type":"run","threadId":"d","runId":"d1"}}'),
 ('g2','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{"forkedFrom":{"type":"run","threadId":"d","runId":"d2"}}'),
 ('gg','p1','x','x','x','x','2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{"forkedFrom":{"type":"run","threadId":"g","runId":"gr1"}}');
INSERT INTO orchestration_v2_projection_context_transfers (context_transfer_id, source_thread_id, target_thread_id, type, status, updated_at, payload_json) VALUES
 ('x1','t','f1','fork','completed','x','{}'),('x2','t','f2','fork','completed','x','{}'),('x3','t','side','fork','completed','x','{}'),
 ('x4','d','g','fork','completed','x','{}'),('x5','d','g2','fork','completed','x','{}'),('x6','g','gg','fork','completed','x','{}');
INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES
 ('r1','t',1,'x','completed','x','{}'),('r2','t',2,'x','completed','x','{}'),('r3','t',3,'x','completed','x','{}'),
 ('d1','d',1,'x','completed','x','{}'),('d2','d',2,'x','completed','x','{}'),('d3','d',3,'x','completed','x','{}'),
 ('gr1','g',1,'x','completed','x','{}');
INSERT INTO orchestration_v2_projection_messages (message_id, thread_id, run_id, role, streaming, created_at, updated_at, payload_json) VALUES
 ('m0','t',NULL,'user',0,'x','x','{"attachments":[{"id":"a0"}]}'),
 ('m1','t','r1','user',0,'x','x','{"attachments":[{"id":"a1"}]}'),
 ('m2','t','r2','user',0,'x','x','{"attachments":[{"id":"a2"},{"id":"a1"}]}'),
 ('m3','t','r3','user',0,'x','x','{"attachments":[{"id":"a3"}]}'),
 ('m4','t','r3','assistant',0,'x','x','{"text":"no files"}'),
 ('md1','d','d1','user',0,'x','x','{"attachments":[{"id":"dA"}]}'),
 ('md2','d','d2','user',0,'x','x','{"attachments":[{"id":"dB"}]}'),
 ('md3','d','d3','user',0,'x','x','{"attachments":[{"id":"dC"}]}'),
 ('mg1','g','gr1','user',0,'x','x','{"attachments":[{"id":"gA"}]}');
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json) VALUES
 ('q1','t','r2',1,'user_input_request','completed','x','{"questionAnswer":{"attachmentsByQuestionId":{"qa":[{"id":"ans1"}],"qb":[{"id":"ans2"},{"id":"a2"}]}}}'),
 ('q2','t','r3',2,'user_input_request','completed','x','{"questionAnswer":null}');
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, ordinal, type, status, updated_at, payload_json) VALUES
 ('h1','t','r3',3,'dynamic_tool','completed','x','{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"t-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}'),
 ('h2','t','r3',4,'dynamic_tool','completed','x','{"toolName":"html_render","output":{"htmlRender":{"attachmentId":"other-0123abcd-4567-89ab-cdef-0123456789ab","title":"Page","height":100}}}');
"#;

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(FIXTURE).unwrap();
        connection
    }

    fn render_attachment_ids(thread_id: &str, items: &[RenderItem]) -> Vec<String> {
        let expected = crate::attachment_segment::to_safe_thread_attachment_segment(thread_id);
        let mut ids = Vec::new();
        for item in items {
            let Some(id) = item
                .output
                .as_ref()
                .and_then(|output| output.get("htmlRender"))
                .and_then(|render| render.get("attachmentId"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let parsed = crate::attachment_segment::parse_thread_segment_from_attachment_id(id);
            if parsed.is_some() && parsed == expected {
                ids.push(id.to_owned());
            }
        }
        ids
    }

    fn ids(connection: &Connection, thread_id: &str, include_shown: bool) -> Option<Vec<String>> {
        get_thread_attachment_ids(connection, thread_id, include_shown, &render_attachment_ids)
    }

    fn expected(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn lists_the_attachment_files_a_thread_owns() {
        let connection = fixture();
        let t_false = expected(&["a2", "a3", "ans1", "ans2", T, "g1", "a1"]);
        let t_true = expected(&["a0", "a1", "a2", "a3", "ans1", "ans2", T, "g1"]);
        assert_eq!(ids(&connection, "t", false), Some(t_false));
        assert_eq!(ids(&connection, "t", true), Some(t_true));
        for thread in ["f1", "gg", "zz"] {
            assert_eq!(
                ids(&connection, thread, false),
                Some(Vec::new()),
                "{thread}"
            );
            assert_eq!(ids(&connection, thread, true), Some(Vec::new()), "{thread}");
        }
        assert_eq!(ids(&connection, "g", false), Some(Vec::new()));
        assert_eq!(ids(&connection, "g", true), Some(expected(&["gA"])));
        assert_eq!(ids(&connection, "g2", false), Some(expected(&["dB"])));
        assert_eq!(ids(&connection, "g2", true), Some(Vec::new()));
        assert_eq!(ids(&connection, "d", false), Some(expected(&["dC"])));
        assert_eq!(
            ids(&connection, "d", true),
            Some(expected(&["dA", "dB", "dC"]))
        );
    }

    #[test]
    fn returns_none_for_an_unparseable_render_item() {
        let connection = fixture();
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_turn_items SET payload_json = 'not json, htmlRender' WHERE turn_item_id = 'h1'",
            )
            .unwrap();
        assert_eq!(ids(&connection, "t", false), None);
    }

    #[test]
    fn reads_a_render_item_with_half_an_emoji() {
        let connection = fixture();
        let before = ids(&connection, "t", false);
        connection
            .execute_batch(
                r#"UPDATE orchestration_v2_projection_turn_items
                   SET payload_json = replace(payload_json, '{"', '{"cut":"\ud83d","')
                   WHERE turn_item_id = 'h1'"#,
            )
            .unwrap();
        assert_eq!(ids(&connection, "t", false), before);
    }
}
