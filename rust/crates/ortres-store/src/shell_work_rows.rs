use rusqlite::Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellProviderThreadRow {
    pub thread_id: String,
    pub payload_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPendingTurnItemRow {
    pub thread_id: String,
    pub payload_json: String,
    pub owning_provider_instance_id: Option<String>,
}

const SHELL_SNAPSHOT_SEQUENCE: &str = r#"SELECT MAX(sequence) AS snapshot_sequence
FROM orchestration_events
WHERE application_event_version = 2
  AND aggregate_kind = 'thread'"#;

const SHELL_PROVIDER_THREAD_ROWS: &str = r#"SELECT thread_id, payload_json
FROM orchestration_v2_projection_provider_threads
WHERE thread_id IN (SELECT value FROM json_each(?))"#;

const SHELL_PENDING_TURN_ITEM_ROWS: &str = r#"SELECT i.thread_id, i.payload_json, p.provider_instance_id AS owning_provider_instance_id
FROM orchestration_v2_projection_turn_items i
  INDEXED BY orchestration_v2_projection_turn_items_shell_pending_idx
LEFT JOIN orchestration_v2_projection_provider_threads p
  ON p.provider_thread_id = i.provider_thread_id
LEFT JOIN orchestration_v2_projection_runs r
  ON r.run_id = i.run_id
WHERE i.type IN ('command_execution', 'dynamic_tool', 'subagent')
  AND i.status NOT IN ('completed', 'interrupted', 'failed', 'cancelled')
  AND (i.run_id IS NULL OR r.status <> 'rolled_back')
  AND i.thread_id IN (SELECT value FROM json_each(?))"#;

const SHELL_PENDING_TURN_ITEM_ROWS_ACTIVE: &str = r#"SELECT i.thread_id, i.payload_json, p.provider_instance_id AS owning_provider_instance_id
FROM orchestration_v2_projection_turn_items i
  INDEXED BY orchestration_v2_projection_turn_items_shell_pending_idx
LEFT JOIN orchestration_v2_projection_provider_threads p
  ON p.provider_thread_id = i.provider_thread_id
LEFT JOIN orchestration_v2_projection_runs r
  ON r.run_id = i.run_id
WHERE i.type IN ('command_execution', 'dynamic_tool', 'subagent')
  AND i.status NOT IN ('completed', 'interrupted', 'failed', 'cancelled')
  AND (i.run_id IS NULL OR r.status <> 'rolled_back')
  AND i.thread_id IN (SELECT value FROM json_each(?))
UNION ALL
SELECT i.thread_id, i.payload_json, NULL AS owning_provider_instance_id
FROM orchestration_v2_projection_turn_items i
WHERE i.run_id IN (SELECT value FROM json_each(?))
  AND i.type IN ('file_change', 'file_search', 'web_search', 'compaction')
  AND i.status IN ('running', 'waiting')"#;

pub fn select_shell_snapshot_sequence(connection: &Connection) -> Option<i64> {
    let mut stmt = connection.prepare(SHELL_SNAPSHOT_SEQUENCE).ok()?;
    let seq: Option<i64> = stmt
        .query_row([], |row| row.get::<_, Option<i64>>(0))
        .ok()?;
    Some(seq.unwrap_or(0))
}

pub fn select_shell_provider_thread_rows(
    connection: &Connection,
    thread_ids: &[String],
) -> Option<Vec<ShellProviderThreadRow>> {
    if thread_ids.is_empty() {
        return Some(vec![]);
    }
    let json = serde_json::to_string(thread_ids).ok()?;
    let mut stmt = connection.prepare(SHELL_PROVIDER_THREAD_ROWS).ok()?;
    let rows = stmt
        .query_map([json], |row| {
            Ok(ShellProviderThreadRow {
                thread_id: row.get::<_, String>("thread_id")?,
                payload_json: row.get::<_, String>("payload_json")?,
            })
        })
        .ok()?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.ok()?);
    }
    Some(out)
}

pub fn select_shell_pending_turn_item_rows(
    connection: &Connection,
    thread_ids: &[String],
    active_run_ids: &[String],
) -> Option<Vec<ShellPendingTurnItemRow>> {
    if thread_ids.is_empty() {
        return Some(vec![]);
    }
    let json_threads = serde_json::to_string(thread_ids).ok()?;
    let (sql, json_active) = if active_run_ids.is_empty() {
        (SHELL_PENDING_TURN_ITEM_ROWS.to_owned(), None)
    } else {
        let json_active = serde_json::to_string(active_run_ids).ok()?;
        (
            SHELL_PENDING_TURN_ITEM_ROWS_ACTIVE.to_owned(),
            Some(json_active),
        )
    };

    let mut stmt = connection.prepare(&sql).ok()?;
    let mut out = Vec::new();
    if let Some(active_json) = json_active {
        let rows = stmt
            .query_map([json_threads, active_json], |row| {
                Ok(ShellPendingTurnItemRow {
                    thread_id: row.get::<_, String>("thread_id")?,
                    payload_json: row.get::<_, String>("payload_json")?,
                    owning_provider_instance_id: row
                        .get::<_, Option<String>>("owning_provider_instance_id")?,
                })
            })
            .ok()?;
        for r in rows {
            out.push(r.ok()?);
        }
    } else {
        let rows = stmt
            .query_map([json_threads], |row| {
                Ok(ShellPendingTurnItemRow {
                    thread_id: row.get::<_, String>("thread_id")?,
                    payload_json: row.get::<_, String>("payload_json")?,
                    owning_provider_instance_id: row
                        .get::<_, Option<String>>("owning_provider_instance_id")?,
                })
            })
            .ok()?;
        for r in rows {
            out.push(r.ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_runs (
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
CREATE TABLE orchestration_v2_projection_run_attempts (
  attempt_id TEXT PRIMARY KEY,
  thread_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  attempt_ordinal INTEGER NOT NULL,
  root_node_id TEXT NOT NULL,
  provider TEXT NOT NULL,
  provider_thread_id TEXT NOT NULL,
  provider_turn_id TEXT,
  status TEXT NOT NULL,
  payload_json TEXT NOT NULL
, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_turn_item_counts (
  thread_id TEXT NOT NULL,
  run_key TEXT NOT NULL,
  item_count INTEGER NOT NULL,
  PRIMARY KEY (thread_id, run_key)
) WITHOUT ROWID
  ;
CREATE TABLE orchestration_v2_projection_thread_item_counts (
  thread_id TEXT PRIMARY KEY,
  item_count INTEGER NOT NULL
) WITHOUT ROWID
  ;
CREATE TABLE orchestration_events (
  sequence INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id TEXT NOT NULL UNIQUE,
  aggregate_kind TEXT NOT NULL,
  stream_id TEXT NOT NULL,
  stream_version INTEGER NOT NULL,
  event_type TEXT NOT NULL,
  occurred_at TEXT NOT NULL,
  command_id TEXT,
  causation_event_id TEXT,
  correlation_id TEXT,
  actor_kind TEXT NOT NULL,
  payload_json TEXT NOT NULL,
  metadata_json TEXT NOT NULL
, application_event_version INTEGER NOT NULL DEFAULT 1);
CREATE INDEX orchestration_v2_projection_runs_run_status_idx
  ON orchestration_v2_projection_runs(run_id, status)
;
CREATE INDEX orchestration_v2_projection_turn_items_queued_input_idx
  ON orchestration_v2_projection_turn_items(run_id)
  WHERE type = 'user_message'
    AND json_valid(payload_json)
    AND json_extract(payload_json, '$.inputIntent') = 'queued_turn'
;
CREATE INDEX orchestration_v2_projection_runs_hidden_items_idx
  ON orchestration_v2_projection_runs(thread_id, status, run_id)
  WHERE status IN ('rolled_back', 'queued', 'cancelled')
;
CREATE INDEX orchestration_v2_projection_turn_items_shell_pending_idx
  ON orchestration_v2_projection_turn_items(thread_id, run_id)
  WHERE type IN ('command_execution', 'dynamic_tool', 'subagent')
    AND status NOT IN ('completed', 'interrupted', 'failed', 'cancelled')
;",
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs (run_id, thread_id, ordinal, provider, status, requested_at, completed_at, payload_json, provider_instance_id) VALUES
 ('ra1','a',1,'codex','completed','2026-01-01T00:10:00.000Z','2026-01-01T00:20:00.000Z','{\"userMessageId\":\"ma1\",\"startedAt\":\"2026-01-01T00:11:00.000Z\",\"rootNodeId\":\"na1\"}','codex'),
 ('rb1','b',1,'codex','running','2026-01-01T01:10:00.000Z',NULL,'{\"userMessageId\":\"mb1\",\"startedAt\":\"2026-01-01T01:11:00.000Z\",\"workStartedAt\":\"2026-01-01T01:12:00.000Z\",\"rootNodeId\":\"nb1\"}','codex'),
 ('rc1','c',1,'codex','failed','2026-01-01T02:10:00.000Z','2026-01-01T02:20:00.000Z','{\"userMessageId\":\"mc1\",\"startedAt\":\"2026-01-01T02:11:00.000Z\",\"rootNodeId\":\"nc1\"}','codex'),
 ('rc2','c',2,'codex','queued','2026-01-01T02:30:00.000Z',NULL,'{\"userMessageId\":\"mc2\",\"startedAt\":null}','codex'),
 ('rd1','d',1,'codex','waiting','2026-01-01T03:10:00.000Z',NULL,'{\"userMessageId\":\"md1\",\"startedAt\":\"2026-01-01T03:11:00.000Z\",\"rootNodeId\":\"nd1\"}','codex'),
 ('re1','e',1,'codex','completed','2026-01-01T04:10:00.000Z','2026-01-01T04:20:00.000Z','{\"userMessageId\":\"me1\",\"startedAt\":\"2026-01-01T04:11:00.000Z\"}','codex'),
 ('re2','e',2,'codex','queued','2026-01-01T04:30:00.000Z',NULL,'{\"userMessageId\":\"me2\",\"queueHeld\":true,\"startedAt\":null}','codex'),
 ('rf1','f',1,'codex','rolled_back','2026-01-01T05:10:00.000Z','2026-01-01T05:20:00.000Z','{\"userMessageId\":\"mf1\",\"startedAt\":\"2026-01-01T05:11:00.000Z\"}','codex'),
 ('rf2','f',2,'codex','cancelled','2026-01-01T05:30:00.000Z','2026-01-01T05:31:00.000Z','{\"userMessageId\":\"mf2\",\"startedAt\":null}','codex');
INSERT INTO orchestration_v2_projection_run_attempts (attempt_id, thread_id, run_id, attempt_ordinal, root_node_id, provider, provider_thread_id, status, payload_json) VALUES
 ('at-f1','f','rf1',1,'nf1','codex','pt-f','cancelled','{}');
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, node_id, ordinal, type, status, updated_at, payload_json) VALUES
 ('ia1','a','ra1','na1',1,'user_message','completed','2026-01-01T00:10:00.000Z','{\"id\":\"ia1\"}'),
 ('ia2','a','ra1','na1',2,'assistant_message','completed','2026-01-01T00:15:00.000Z','{\"id\":\"ia2\"}'),
 ('ib1','b','rb1','nb1',1,'run_interrupt_request','completed','2026-01-01T01:20:00.000Z','{\"id\":\"ib1\"}'),
 ('ib2','b','rb1','nb1',2,'dynamic_tool','running','2026-01-01T01:21:00.000Z','{\"id\":\"ib2\",\"toolName\":\"t3_thread_wait\"}'),
 ('ic1','c','rc1','nc1',1,'error','failed','2026-01-01T02:19:00.000Z','{\"id\":\"ic1\",\"failure\":\"older\"}'),
 ('ic2','c','rc1','nc1',2,'error','failed','2026-01-01T02:20:00.000Z','{\"id\":\"ic2\",\"failure\":\"newer\"}'),
 ('ic3','c','rc1','other',3,'error','failed','2026-01-01T02:21:00.000Z','{\"id\":\"ic3\",\"failure\":\"not root\"}'),
 ('ic4','c','rc2',NULL,1,'user_message','pending','2026-01-01T02:30:00.000Z','{\"id\":\"ic4\",\"inputIntent\":\"queued_turn\"}'),
 ('id1','d','rd1','nd1',1,'secret_request','waiting','2026-01-01T03:15:00.000Z','{\"id\":\"id1\"}'),
 ('id2','d',NULL,'nd1',2,'link_request','waiting','2026-01-01T03:16:00.000Z','{\"id\":\"id2\"}'),
 ('id3','d','rd1','nd1',3,'command_execution','running','2026-01-01T03:17:00.000Z','{\"id\":\"id3\"}'),
 ('ie1','e','re1',NULL,1,'compaction','completed','2026-01-01T04:15:00.000Z','{\"id\":\"ie1\"}'),
 ('if1','f','rf1',NULL,1,'user_message','completed','2026-01-01T05:10:00.000Z','{\"id\":\"if1\"}'),
 ('if2','f','rf2',NULL,2,'user_message','pending','2026-01-01T05:30:00.000Z','{\"id\":\"if2\",\"inputIntent\":\"queued_turn\"}'),
 ('if3','f',NULL,NULL,3,'system_notice','completed','2026-01-01T05:40:00.000Z','{\"id\":\"if3\"}');
INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, thread_id, owner_node_id, provider, status, updated_at, payload_json, provider_instance_id) VALUES
 ('pt-a','a',NULL,'codex','idle','2026-01-01T00:20:00.000Z','{\"id\":\"pt-a\"}','codex'),
 ('pt-d','d',NULL,'claudeAgent','active','2026-01-01T03:20:00.000Z','{\"id\":\"pt-d\"}','claudeAgent'),
 ('pt-x',NULL,'nx','codex','idle','2026-01-01T03:20:00.000Z','{\"id\":\"pt-x\"}','codex');
INSERT INTO orchestration_events (sequence, event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json, application_event_version) VALUES
 (7,'e7','thread','a',0,'x','x','x','{}','{}',2),(8,'e8','project','p1',0,'x','x','x','{}','{}',2);
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, node_id, ordinal, type, status, updated_at, payload_json) VALUES ('ib3','b','rb1','nb1',3,'file_change','running','2026-01-01T01:22:00.000Z','{\"id\":\"ib3\"}'),('ib4','b','rb1','nb1',4,'web_search','completed','2026-01-01T01:23:00.000Z','{\"id\":\"ib4\"}'),('if4','f','rf1',NULL,4,'command_execution','running','2026-01-01T05:41:00.000Z','{\"id\":\"if4\"}'),('ia3','a',NULL,NULL,3,'subagent','pending','2026-01-01T00:30:00.000Z','{\"id\":\"ia3\"}');
UPDATE orchestration_v2_projection_turn_items SET provider_thread_id = 'pt-d' WHERE turn_item_id = 'id3';
INSERT INTO orchestration_v2_projection_turn_item_counts (thread_id, run_key, item_count) VALUES
 ('a','',1),
 ('a','ra1',2),
 ('b','rb1',4),
 ('c','rc1',3),
 ('c','rc2',1),
 ('d','',1),
 ('d','rd1',2),
 ('e','re1',1),
 ('f','',1),
 ('f','rf1',2),
 ('f','rf2',1);
INSERT INTO orchestration_v2_projection_thread_item_counts (thread_id, item_count) VALUES
 ('a',3),
 ('b',4),
 ('c',4),
 ('d',3),
 ('e',1),
 ('f',4);
",
        )
        .unwrap();
        conn
    }

    #[test]
    fn snapshot_sequence() {
        let conn = setup();
        assert_eq!(select_shell_snapshot_sequence(&conn), Some(7));
        conn.execute_batch("DELETE FROM orchestration_events;")
            .unwrap();
        assert_eq!(select_shell_snapshot_sequence(&conn), Some(0));
    }

    #[test]
    fn provider_thread_rows() {
        let conn = setup();
        let rows = select_shell_provider_thread_rows(
            &conn,
            &["a".to_owned(), "d".to_owned(), "zz".to_owned()],
        )
        .unwrap();
        let expected = vec![
            ShellProviderThreadRow {
                thread_id: "a".to_owned(),
                payload_json: r#"{"id":"pt-a"}"#.to_owned(),
            },
            ShellProviderThreadRow {
                thread_id: "d".to_owned(),
                payload_json: r#"{"id":"pt-d"}"#.to_owned(),
            },
        ];
        assert_eq!(rows, expected);
    }

    #[test]
    fn pending_turn_items() {
        let conn = setup();
        let rows = select_shell_pending_turn_item_rows(
            &conn,
            &[
                "a".to_owned(),
                "b".to_owned(),
                "d".to_owned(),
                "f".to_owned(),
            ],
            &[],
        )
        .unwrap();
        let expected = vec![
            ShellPendingTurnItemRow {
                thread_id: "a".to_owned(),
                payload_json: r#"{"id":"ia3"}"#.to_owned(),
                owning_provider_instance_id: None,
            },
            ShellPendingTurnItemRow {
                thread_id: "b".to_owned(),
                payload_json: r#"{"id":"ib2","toolName":"t3_thread_wait"}"#.to_owned(),
                owning_provider_instance_id: None,
            },
            ShellPendingTurnItemRow {
                thread_id: "d".to_owned(),
                payload_json: r#"{"id":"id3"}"#.to_owned(),
                owning_provider_instance_id: Some("claudeAgent".to_owned()),
            },
        ];
        assert_eq!(rows, expected);

        let rows2 = select_shell_pending_turn_item_rows(
            &conn,
            &[
                "a".to_owned(),
                "b".to_owned(),
                "d".to_owned(),
                "f".to_owned(),
            ],
            &["rb1".to_owned()],
        )
        .unwrap();
        let expected2 = vec![
            ShellPendingTurnItemRow {
                thread_id: "a".to_owned(),
                payload_json: r#"{"id":"ia3"}"#.to_owned(),
                owning_provider_instance_id: None,
            },
            ShellPendingTurnItemRow {
                thread_id: "b".to_owned(),
                payload_json: r#"{"id":"ib2","toolName":"t3_thread_wait"}"#.to_owned(),
                owning_provider_instance_id: None,
            },
            ShellPendingTurnItemRow {
                thread_id: "d".to_owned(),
                payload_json: r#"{"id":"id3"}"#.to_owned(),
                owning_provider_instance_id: Some("claudeAgent".to_owned()),
            },
            ShellPendingTurnItemRow {
                thread_id: "b".to_owned(),
                payload_json: r#"{"id":"ib3"}"#.to_owned(),
                owning_provider_instance_id: None,
            },
        ];
        assert_eq!(rows2, expected2);
    }

    #[test]
    fn empty_ids() {
        assert_eq!(
            select_shell_provider_thread_rows(&Connection::open_in_memory().unwrap(), &[]),
            Some(vec![])
        );
        assert_eq!(
            select_shell_pending_turn_item_rows(&Connection::open_in_memory().unwrap(), &[], &[]),
            Some(vec![])
        );
    }
}
