use rusqlite::{Connection, Row};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRunRow {
    pub thread_id: String,
    pub run_id: String,
    pub ordinal: i64,
    pub rolled_back_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellRunItemCountRow {
    pub thread_id: String,
    pub run_id: String,
    pub item_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellItemCountRow {
    pub thread_id: String,
    pub item_count: i64,
    pub runless_item_count: i64,
}

const SHELL_RUN_ROWS_SQL: &str = r#"SELECT thread_id, run_id, ordinal,
  CASE WHEN status = 'rolled_back' THEN completed_at END AS rolled_back_at
FROM orchestration_v2_projection_runs
WHERE thread_id IN (SELECT value FROM json_each(?))"#;

const SHELL_RUN_ITEM_COUNTS_SQL: &str = r#"SELECT per_run.thread_id, per_run.run_key AS run_id,
  per_run.item_count - CASE
    WHEN EXISTS (
      SELECT 1
      FROM orchestration_v2_projection_runs AS run
        INDEXED BY orchestration_v2_projection_runs_run_status_idx
      WHERE run.run_id = per_run.run_key
        AND (
          run.status IN ('queued', 'cancelled')
          OR (
            run.status = 'rolled_back'
            AND EXISTS (
              SELECT 1
              FROM orchestration_v2_projection_run_attempts AS attempt
              WHERE attempt.run_id = run.run_id
                AND attempt.status = 'cancelled'
            )
          )
        )
    ) THEN (
      SELECT COUNT(*)
      FROM orchestration_v2_projection_turn_items AS held
        INDEXED BY orchestration_v2_projection_turn_items_queued_input_idx
      WHERE held.run_id = per_run.run_key
        AND held.type = 'user_message'
        AND json_valid(held.payload_json)
        AND json_extract(held.payload_json, '$.inputIntent') = 'queued_turn'
        -- A started run delivered its queued input; only held rows load the run's payload.
        AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_runs AS started
          WHERE started.run_id = held.run_id
            AND started.status <> 'queued'
            AND json_extract(started.payload_json, '$.startedAt') IS NOT NULL
        )
    )
    ELSE 0
  END AS item_count
FROM orchestration_v2_projection_turn_item_counts AS per_run
WHERE per_run.run_key <> '' AND per_run.thread_id IN (SELECT value FROM json_each(?))"#;

const SHELL_ITEM_COUNTS_SQL: &str = r#"-- Only the thread's hidden runs are visited, so settled history costs nothing here.
SELECT totals.thread_id,
  totals.item_count - COALESCE((
    SELECT SUM(CASE WHEN r.status = 'rolled_back' THEN counts.item_count ELSE (
      SELECT COUNT(*)
      FROM orchestration_v2_projection_turn_items held
      INDEXED BY orchestration_v2_projection_turn_items_queued_input_idx
      WHERE held.run_id = counts.run_key
        AND held.type = 'user_message'
        AND json_valid(held.payload_json)
        AND json_extract(held.payload_json, '$.inputIntent') = 'queued_turn'
        -- A started run delivered its queued input; only held rows load the run's payload.
        AND NOT EXISTS (
          SELECT 1 FROM orchestration_v2_projection_runs AS started
          WHERE started.run_id = held.run_id
            AND started.status <> 'queued'
            AND json_extract(started.payload_json, '$.startedAt') IS NOT NULL
        )
    ) END)
    FROM orchestration_v2_projection_runs r
      INDEXED BY orchestration_v2_projection_runs_hidden_items_idx
    JOIN orchestration_v2_projection_turn_item_counts counts
      ON counts.thread_id = r.thread_id AND counts.run_key = r.run_id
    WHERE r.thread_id = totals.thread_id
      AND r.status IN ('rolled_back', 'queued', 'cancelled')
  ), 0) AS item_count,
  COALESCE((
    SELECT runless.item_count
    FROM orchestration_v2_projection_turn_item_counts runless
    WHERE runless.thread_id = totals.thread_id AND runless.run_key = ''
  ), 0) AS runless_item_count
FROM orchestration_v2_projection_thread_item_counts totals
WHERE totals.thread_id IN (SELECT value FROM json_each(?))"#;

fn query_rows<T>(
    connection: &Connection,
    sql: &str,
    thread_ids: &[String],
    read: fn(&Row<'_>) -> Option<T>,
) -> Option<Vec<T>> {
    if thread_ids.is_empty() {
        return Some(Vec::new());
    }
    let encoded = serde_json::to_string(thread_ids).ok()?;
    let mut statement = connection.prepare(sql).ok()?;
    let mut rows = statement.query([encoded.as_str()]).ok()?;
    let mut out = Vec::new();
    loop {
        match rows.next() {
            Ok(Some(row)) => out.push(read(row)?),
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    Some(out)
}

fn read_run_row(row: &Row<'_>) -> Option<ShellRunRow> {
    Some(ShellRunRow {
        thread_id: row.get("thread_id").ok()?,
        run_id: row.get("run_id").ok()?,
        ordinal: row.get("ordinal").ok()?,
        rolled_back_at: row.get::<_, Option<String>>("rolled_back_at").ok()?,
    })
}

fn read_run_item_count_row(row: &Row<'_>) -> Option<ShellRunItemCountRow> {
    Some(ShellRunItemCountRow {
        thread_id: row.get("thread_id").ok()?,
        run_id: row.get("run_id").ok()?,
        item_count: row.get("item_count").ok()?,
    })
}

fn read_item_count_row(row: &Row<'_>) -> Option<ShellItemCountRow> {
    Some(ShellItemCountRow {
        thread_id: row.get("thread_id").ok()?,
        item_count: row.get("item_count").ok()?,
        runless_item_count: row.get("runless_item_count").ok()?,
    })
}

/// Each: `Some(vec![])` for an empty `thread_ids` without running SQL; `None` when SQLite fails.
pub fn select_shell_run_rows(
    connection: &Connection,
    thread_ids: &[String],
) -> Option<Vec<ShellRunRow>> {
    query_rows(connection, SHELL_RUN_ROWS_SQL, thread_ids, read_run_row)
}

pub fn select_shell_run_item_counts(
    connection: &Connection,
    thread_ids: &[String],
) -> Option<Vec<ShellRunItemCountRow>> {
    query_rows(
        connection,
        SHELL_RUN_ITEM_COUNTS_SQL,
        thread_ids,
        read_run_item_count_row,
    )
}

pub fn select_shell_item_counts(
    connection: &Connection,
    thread_ids: &[String],
) -> Option<Vec<ShellItemCountRow>> {
    query_rows(
        connection,
        SHELL_ITEM_COUNTS_SQL,
        thread_ids,
        read_item_count_row,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                r#"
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
;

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
INSERT INTO orchestration_v2_projection_run_attempts (attempt_id, thread_id, run_id, attempt_ordinal, root_node_id, provider, provider_thread_id, status, payload_json) VALUES
 ('at-f1','f','rf1',1,'nf1','codex','pt-f','cancelled','{}');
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
INSERT INTO orchestration_v2_projection_provider_threads (provider_thread_id, thread_id, owner_node_id, provider, status, updated_at, payload_json, provider_instance_id) VALUES
 ('pt-a','a',NULL,'codex','idle','2026-01-01T00:20:00.000Z','{"id":"pt-a"}','codex'),
 ('pt-d','d',NULL,'claudeAgent','active','2026-01-01T03:20:00.000Z','{"id":"pt-d"}','claudeAgent'),
 ('pt-x',NULL,'nx','codex','idle','2026-01-01T03:20:00.000Z','{"id":"pt-x"}','codex');
INSERT INTO orchestration_events (sequence, event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, actor_kind, payload_json, metadata_json, application_event_version) VALUES
 (7,'e7','thread','a',0,'x','x','x','{}','{}',2),(8,'e8','project','p1',0,'x','x','x','{}','{}',2);
INSERT INTO orchestration_v2_projection_turn_items (turn_item_id, thread_id, run_id, node_id, ordinal, type, status, updated_at, payload_json) VALUES ('ib3','b','rb1','nb1',3,'file_change','running','2026-01-01T01:22:00.000Z','{"id":"ib3"}'),('ib4','b','rb1','nb1',4,'web_search','completed','2026-01-01T01:23:00.000Z','{"id":"ib4"}'),('if4','f','rf1',NULL,4,'command_execution','running','2026-01-01T05:41:00.000Z','{"id":"if4"}'),('ia3','a',NULL,NULL,3,'subagent','pending','2026-01-01T00:30:00.000Z','{"id":"ia3"}');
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
"#,
            )
            .unwrap();
        connection
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn run(thread: &str, run: &str, ordinal: i64, rolled_back_at: Option<&str>) -> ShellRunRow {
        ShellRunRow {
            thread_id: thread.to_owned(),
            run_id: run.to_owned(),
            ordinal,
            rolled_back_at: rolled_back_at.map(str::to_owned),
        }
    }

    fn run_count(thread: &str, run_id: &str, item_count: i64) -> ShellRunItemCountRow {
        ShellRunItemCountRow {
            thread_id: thread.to_owned(),
            run_id: run_id.to_owned(),
            item_count,
        }
    }

    fn item_count(thread: &str, item_count: i64, runless_item_count: i64) -> ShellItemCountRow {
        ShellItemCountRow {
            thread_id: thread.to_owned(),
            item_count,
            runless_item_count,
        }
    }

    #[test]
    fn selects_run_rows() {
        let connection = fixture();
        assert_eq!(
            select_shell_run_rows(&connection, &ids(&["a", "f"])),
            Some(vec![
                run("a", "ra1", 1, None),
                run("f", "rf1", 1, Some("2026-01-01T05:20:00.000Z")),
                run("f", "rf2", 2, None),
            ])
        );
    }

    #[test]
    fn selects_run_item_counts() {
        let connection = fixture();
        assert_eq!(
            select_shell_run_item_counts(&connection, &ids(&["a", "c", "f"])),
            Some(vec![
                run_count("a", "ra1", 2),
                run_count("c", "rc1", 3),
                run_count("c", "rc2", 0),
                run_count("f", "rf1", 2),
                run_count("f", "rf2", 0),
            ])
        );
    }

    #[test]
    fn selects_item_counts() {
        let connection = fixture();
        assert_eq!(
            select_shell_item_counts(&connection, &ids(&["a", "b", "c", "d", "e", "f", "zz"])),
            Some(vec![
                item_count("a", 3, 1),
                item_count("b", 4, 0),
                item_count("c", 3, 0),
                item_count("d", 3, 1),
                item_count("e", 1, 0),
                item_count("f", 1, 1),
            ])
        );
    }

    #[test]
    fn returns_empty_rows_without_sql_for_empty_ids() {
        let connection = fixture();
        assert_eq!(select_shell_run_rows(&connection, &[]), Some(vec![]));
        assert_eq!(select_shell_run_item_counts(&connection, &[]), Some(vec![]));
        assert_eq!(select_shell_item_counts(&connection, &[]), Some(vec![]));
    }

    #[test]
    fn returns_none_when_the_query_cannot_be_prepared() {
        let connection = fixture();
        connection
            .execute_batch("DROP INDEX orchestration_v2_projection_runs_hidden_items_idx")
            .unwrap();
        assert_eq!(select_shell_item_counts(&connection, &ids(&["a"])), None);
    }
}
