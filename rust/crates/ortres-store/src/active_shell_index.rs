#![allow(dead_code)]
use crate::active_threads::{Lineage, lineage};
use rusqlite::{Connection, Row, types::ValueRef};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellIndexEntry {
    pub id: String,
    pub project_id: String,
    pub lineage: Lineage,
    pub settled_override: Option<String>,
    pub settled_at: Option<String>,
    pub pinned_at: Option<String>,
    pub pin_order_key: Option<String>,
    pub snoozed_until: Option<String>,
    pub archived_at: Option<String>,
    pub tags: Vec<String>,
    pub may_be_live: bool,
    pub has_remote_tasks: bool,
}

fn stored_tags_of(tags_json: Option<&str>) -> Vec<String> {
    let Some(text) = tags_json else {
        return vec![];
    };
    let parsed: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return vec![],
    };
    if let Value::Array(arr) = parsed {
        arr.into_iter()
            .filter_map(|v| {
                if let Value::String(s) = v {
                    Some(s)
                } else {
                    None
                }
            })
            .collect()
    } else {
        vec![]
    }
}

fn text_ref(row: &Row<'_>, idx: usize) -> Option<Option<String>> {
    match row.get_ref(idx).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Text(bytes) => Some(Some(std::str::from_utf8(bytes).ok()?.to_owned())),
        _ => None,
    }
}

fn read_row(row: &Row<'_>) -> Option<ShellIndexEntry> {
    let id = row.get::<_, Option<String>>(0).ok()??;
    let project_id = row.get::<_, Option<String>>(1).ok()??;
    let relationship_to_parent = row.get::<_, Option<String>>(2).ok()?;
    let parent_thread_id = row.get::<_, Option<String>>(3).ok()?;
    let root_thread_id = row.get::<_, Option<String>>(4).ok()??;
    let side_chat = row.get::<_, Option<i64>>(5).ok()?;
    let workflow_step = row.get::<_, Option<i64>>(6).ok()?;

    let tags = match row.get_ref(7).ok()? {
        ValueRef::Text(bytes) => {
            let s = std::str::from_utf8(bytes).ok()?;
            stored_tags_of(Some(s))
        }
        ValueRef::Null => stored_tags_of(None),
        _ => vec![],
    };

    let archived_at = row.get::<_, Option<String>>(8).ok()?;
    let settled_override_raw = row.get::<_, Option<String>>(9).ok()?;
    let settled_override = match settled_override_raw.as_deref() {
        Some("settled") => Some("settled".to_owned()),
        Some("active") => Some("active".to_owned()),
        _ => None,
    };
    let settled_at = row.get::<_, Option<String>>(10).ok()?;
    let pinned_at = row.get::<_, Option<String>>(11).ok()?;
    let pin_order_key = row.get::<_, Option<String>>(12).ok()?;
    let snoozed_until = row.get::<_, Option<String>>(13).ok()?;

    let may_be_live = row.get::<_, Option<i64>>(14).ok()?? == 1;
    let has_remote_tasks = row.get::<_, Option<i64>>(15).ok()?? == 1;

    Some(ShellIndexEntry {
        id,
        project_id,
        lineage: lineage(
            relationship_to_parent.as_deref(),
            parent_thread_id,
            root_thread_id,
            side_chat,
            workflow_step,
        ),
        settled_override,
        settled_at,
        pinned_at,
        pin_order_key,
        snoozed_until,
        archived_at,
        tags,
        may_be_live,
        has_remote_tasks,
    })
}

pub fn list(connection: &Connection) -> Option<Vec<ShellIndexEntry>> {
    let sql = r#"
        SELECT
          t.thread_id,
          t.project_id,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.relationshipToParent') END AS relationship_to_parent,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.parentThreadId') END AS parent_thread_id,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.rootThreadId') END AS root_thread_id,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.sideChat') END AS side_chat,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.lineage.workflowStep') END AS workflow_step,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.tags') END AS tags_json,
          t.archived_at AS archived_at,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.settledOverride') END AS settled_override,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.settledAt') END AS settled_at,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.pinnedAt') END AS pinned_at,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.pinOrderKey') END AS pin_order_key,
          CASE WHEN json_valid(t.payload_json) THEN json_extract(t.payload_json, '$.snoozedUntil') END AS snoozed_until,
          (
            t.thread_id IN (
              SELECT r.thread_id FROM orchestration_v2_projection_runs r
              WHERE r.status IN ('queued', 'preparing', 'starting', 'running', 'waiting')
            )
            OR t.thread_id IN (
              SELECT request.thread_id FROM orchestration_v2_projection_runtime_requests request
              WHERE request.status = 'pending'
            )
            OR t.thread_id IN (
              SELECT item.thread_id
              FROM orchestration_v2_projection_turn_items item INDEXED BY orchestration_v2_projection_turn_items_shell_pending_idx
              WHERE item.type IN ('command_execution', 'dynamic_tool', 'subagent')
                AND item.status NOT IN ('completed', 'interrupted', 'failed', 'cancelled')
            )
            OR t.thread_id IN (
              SELECT link_request.thread_id FROM orchestration_v2_projection_turn_items link_request
              WHERE link_request.type = 'link_request' AND link_request.status = 'waiting'
            )
            OR t.thread_id IN (
              SELECT provider_thread.thread_id
              FROM orchestration_v2_projection_provider_threads provider_thread
              WHERE CASE WHEN json_valid(provider_thread.payload_json)
                THEN json_array_length(provider_thread.payload_json, '$.pendingBackgroundTasks') > 0
                ELSE 0 END
            )
            OR CASE WHEN CASE WHEN json_valid(t.payload_json) THEN json_type(t.payload_json, '$.pullRequests[0]') END IS NOT NULL
              THEN EXISTS (
                SELECT 1 FROM json_each(t.payload_json, '$.pullRequests') link
                WHERE json_type(link.value, '$.watch') IS NOT NULL
              )
              ELSE 0 END
          ) AS may_be_live,
          t.thread_id IN (
            SELECT subagent.thread_id FROM orchestration_v2_projection_subagents subagent
            WHERE subagent.origin = 'app_owned'
              AND subagent.child_thread_id IS NULL
              AND json_type(subagent.payload_json, '$.remoteChild') = 'object'
          ) AS has_remote_tasks
        FROM orchestration_v2_projection_threads t
        WHERE t.deleted_at IS NULL
          AND t.archived_at IS NULL
        ORDER BY t.updated_at ASC, t.thread_id ASC
    "#;

    let mut stmt = connection.prepare(sql).ok()?;
    let mut rows = stmt.query([]).ok()?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let entry = read_row(row)?;
        out.push(entry);
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use serde_json::json;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_threads (
  thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
  default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL,
  active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_runs (
  run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL,
  provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT,
  payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_runtime_requests (
  runtime_request_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, node_id TEXT NOT NULL, provider_turn_id TEXT,
  kind TEXT NOT NULL, status TEXT NOT NULL, created_at TEXT NOT NULL, resolved_at TEXT, payload_json TEXT NOT NULL);
CREATE TABLE orchestration_v2_projection_turn_items (
  turn_item_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT, provider_thread_id TEXT,
  provider_turn_id TEXT, parent_item_id TEXT, ordinal INTEGER NOT NULL, type TEXT NOT NULL, status TEXT NOT NULL,
  updated_at TEXT NOT NULL, payload_json TEXT NOT NULL, inline_work_output INTEGER NOT NULL DEFAULT 0);
CREATE INDEX orchestration_v2_projection_turn_items_shell_pending_idx
    ON orchestration_v2_projection_turn_items(thread_id, run_id)
    WHERE type IN ('command_execution', 'dynamic_tool', 'subagent')
      AND status NOT IN ('completed', 'interrupted', 'failed', 'cancelled');
CREATE TABLE orchestration_v2_projection_provider_threads (
  provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, owner_node_id TEXT, provider TEXT NOT NULL,
  provider_session_id TEXT, status TEXT NOT NULL, first_run_ordinal INTEGER, last_run_ordinal INTEGER,
  updated_at TEXT NOT NULL, payload_json TEXT NOT NULL, driver TEXT, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_subagents (
  subagent_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, parent_node_id TEXT NOT NULL,
  provider TEXT NOT NULL, provider_thread_id TEXT, child_thread_id TEXT, origin TEXT NOT NULL,
  status TEXT NOT NULL, started_at TEXT, completed_at TEXT, updated_at TEXT NOT NULL, payload_json TEXT NOT NULL,
  driver TEXT, provider_instance_id TEXT, completion_delivery_state TEXT);",
        )
        .unwrap();

        let threads = vec![
            (
                "s1",
                "p1",
                "2026-01-01T00:00:03.000Z",
                None::<&str>,
                None::<&str>,
                json!({"lineage":{"parentThreadId":null,"relationshipToParent":null,"rootThreadId":"s1"},"settledOverride":"settled","settledAt":"2026-01-02T00:00:00.000Z","pinnedAt":"2026-01-03T00:00:00.000Z","pinOrderKey":"a0","tags":["x",1,"y"]}),
            ),
            (
                "s2",
                "p1",
                "2026-01-01T00:00:01.000Z",
                None,
                None,
                json!({"lineage":{"parentThreadId":"s1","relationshipToParent":"subagent","rootThreadId":"s1","sideChat":false},"snoozedUntil":"2026-02-01T00:00:00.000Z"}),
            ),
            (
                "s3",
                "p2",
                "2026-01-01T00:00:02.000Z",
                None,
                None,
                json!({"lineage":{"parentThreadId":"s1","relationshipToParent":"fork","rootThreadId":"s1","sideChat":true,"workflowStep":true},"settledOverride":"weird","pullRequests":[{"number":1,"watch":{}}]}),
            ),
            (
                "s4",
                "p1",
                "2026-01-01T00:00:04.000Z",
                Some("2026-01-05T00:00:00.000Z"),
                None,
                json!({"lineage":{"rootThreadId":"s4"}}),
            ),
            (
                "s5",
                "p1",
                "2026-01-01T00:00:05.000Z",
                None,
                Some("2026-01-05T00:00:00.000Z"),
                json!({"lineage":{"rootThreadId":"s5"}}),
            ),
            (
                "s6",
                "p2",
                "2026-01-01T00:00:06.000Z",
                None,
                None,
                json!({"lineage":{"rootThreadId":"s6","relationshipToParent":"other"},"pullRequests":[{"number":2}]}),
            ),
            (
                "s7",
                "p2",
                "2026-01-01T00:00:07.000Z",
                None,
                None,
                json!({"lineage":{"rootThreadId":"s7"}}),
            ),
            (
                "s8",
                "p2",
                "2026-01-01T00:00:08.000Z",
                None,
                None,
                json!({"lineage":{"rootThreadId":"s8"}}),
            ),
            (
                "s9",
                "p2",
                "2026-01-01T00:00:09.000Z",
                None,
                None,
                json!({"lineage":{"rootThreadId":"s9"}}),
            ),
        ];
        for (tid, pid, updated, archived, deleted, payload) in threads {
            Connection::execute(
                &conn,
                "INSERT INTO orchestration_v2_projection_threads (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, created_at, updated_at, archived_at, deleted_at, payload_json) VALUES (?1,?2,'t','x','x','x','x',?3,?4,?5,?6)",
                rusqlite::params![tid, pid, updated, archived, deleted, payload.to_string()],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r1','s1',1,'x','running','x','{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, payload_json) VALUES ('r2','s6',1,'x','completed','x','{}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests (runtime_request_id, thread_id, node_id, kind, status, created_at, payload_json) VALUES ('q1','s2','n','x','pending','x','{}')",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, ordinal, type, status, updated_at, payload_json) VALUES ('i1','s7',1,'command_execution','running','x','{}'), ('i2','s8',1,'command_execution','completed','x','{}'), ('i3','s8',2,'link_request','waiting','x','{}')",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, thread_id, provider, status, updated_at, payload_json) VALUES ('pt1','s9','x','x','x','{\"pendingBackgroundTasks\":[{\"id\":\"b\"}]}')",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO orchestration_v2_projection_subagents (subagent_id, thread_id, parent_node_id, provider, origin, status, updated_at, payload_json) VALUES ('sa1','s6','x','x','app_owned','x','x','{\"remoteChild\":{\"environmentId\":\"e\"}}'), ('sa2','s7','x','x','provider_native','x','x','{\"remoteChild\":{\"environmentId\":\"e\"}}')",
        )
        .unwrap();
        conn
    }

    #[test]
    fn list_checks() {
        let conn = setup();
        let entries = list(&conn).unwrap();
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["s2", "s3", "s1", "s6", "s7", "s8", "s9"]);

        let s2 = entries.iter().find(|e| e.id == "s2").unwrap();
        assert_eq!(s2.project_id, "p1");
        assert_eq!(s2.lineage.parent_thread_id, Some("s1".to_owned()));
        assert_eq!(
            s2.lineage.relationship_to_parent,
            Some("subagent".to_owned())
        );
        assert_eq!(s2.lineage.root_thread_id, "s1");
        assert_eq!(s2.lineage.side_chat, Some(false));
        assert!(!s2.lineage.workflow_step);
        assert_eq!(s2.settled_override, None);
        assert_eq!(
            s2.snoozed_until.as_deref(),
            Some("2026-02-01T00:00:00.000Z")
        );
        assert_eq!(s2.tags, Vec::<String>::new());
        assert!(s2.may_be_live);
        assert!(!s2.has_remote_tasks);

        let s3 = entries.iter().find(|e| e.id == "s3").unwrap();
        assert_eq!(s3.lineage.side_chat, Some(true));
        assert!(s3.lineage.workflow_step);
        assert!(s3.may_be_live);

        let s1 = entries.iter().find(|e| e.id == "s1").unwrap();
        assert_eq!(s1.settled_override.as_deref(), Some("settled"));
        assert_eq!(s1.settled_at.as_deref(), Some("2026-01-02T00:00:00.000Z"));
        assert_eq!(s1.pinned_at.as_deref(), Some("2026-01-03T00:00:00.000Z"));
        assert_eq!(s1.pin_order_key.as_deref(), Some("a0"));
        assert_eq!(s1.tags, vec!["x", "y"]);
        assert!(s1.may_be_live);

        let s6 = entries.iter().find(|e| e.id == "s6").unwrap();
        assert!(s6.has_remote_tasks);
        assert!(!s6.may_be_live);
    }

    #[test]
    fn tags_number() {
        let conn = setup();
        conn.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json = '{\"lineage\":{\"rootThreadId\":\"s7\"},\"tags\":5}' WHERE thread_id = 's7'",
            [],
        )
        .unwrap();
        let entries = list(&conn).unwrap();
        let s7 = entries.iter().find(|e| e.id == "s7").unwrap();
        assert_eq!(s7.tags, Vec::<String>::new());
    }

    #[test]
    fn dropped_index() {
        let conn = setup();
        conn.execute_batch("DROP INDEX orchestration_v2_projection_turn_items_shell_pending_idx")
            .unwrap();
        assert_eq!(list(&conn), None);
    }
}
