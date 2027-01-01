#![allow(dead_code)]
//! `getCheckpointContext` from `ProjectionStoreV2` in
//! apps/server/src/orchestration-v2/ProjectionStore.ts. `Some(None)` means the
//! thread row is missing; any SQLite error or row Node would reject or trim is
//! `None`, for Node to answer.

use std::collections::BTreeMap;

use crate::control_reads::{ControlReadError, ReadCause, control_read_error, in_read_transaction};
use crate::payload_scalars::is_untrimmed;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};

const RUN_STATUSES: &[&str] = &[
    "preparing",
    "queued",
    "starting",
    "running",
    "waiting",
    "completed",
    "interrupted",
    "failed",
    "cancelled",
    "rolled_back",
];
const SCOPE_KINDS: &[&str] = &["root_run", "subagent", "tool", "provider_thread", "manual"];
const CHECKPOINT_STATUSES: &[&str] = &["ready", "missing", "error", "stale"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRun {
    pub id: String,
    pub ordinal: i64,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextScope {
    pub id: String,
    pub run_id: Option<String>,
    pub kind: String,
    pub cwd: String,
    pub label: Option<String>,
    pub repository_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCheckpoint {
    pub scope_id: String,
    pub run_id: Option<String>,
    pub ordinal_within_scope: i64,
    pub app_run_ordinal: Option<i64>,
    pub status: String,
    pub checkpoint_ref: String,
}

/// `ProjectionCheckpointContext`, each list in SQL order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointContext {
    pub runs: Vec<ContextRun>,
    pub checkpoint_scopes: Vec<ContextScope>,
    pub checkpoints: Vec<ContextCheckpoint>,
}

/// `getCheckpointContext`. `Some(None)`: no such thread. `None`: Rust cannot copy Node's answer
/// exactly (SQLite error, or a row Node would reject or rewrite); Claude then hands the request to Node.
pub fn read_checkpoint_context(
    connection: &Connection,
    thread_id: &str,
) -> Option<Option<CheckpointContext>> {
    let mut threads = connection
        .prepare(
            "SELECT thread_id FROM orchestration_v2_projection_threads
             WHERE thread_id = ?1 LIMIT 1",
        )
        .ok()?;
    let mut thread_rows = threads.query([thread_id]).ok()?;
    if thread_rows.next().ok()?.is_none() {
        return Some(None);
    }

    let runs = read_runs(connection, thread_id)?;
    let checkpoint_scopes = read_scopes(connection, thread_id)?;
    let checkpoints = read_checkpoints(connection, thread_id)?;
    Some(Some(CheckpointContext {
        runs,
        checkpoint_scopes,
        checkpoints,
    }))
}

/// `getCheckpointContext` as the control reads of the store fail.
pub fn get_checkpoint_context(
    connection: &Connection,
    thread_id: &str,
) -> Result<CheckpointContext, ControlReadError> {
    in_read_transaction(
        connection,
        thread_id,
        |connection| match read_checkpoint_context(connection, thread_id) {
            Some(Some(context)) => Ok(context),
            Some(None) => Err(ControlReadError::thread_not_found(thread_id)),
            None => Err(ControlReadError::read(thread_id, ReadCause::HandBack)),
        },
    )
}

/// Paths one thread can write in, for narrowing the restore isolation check before loading any
/// thread one by one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RestoreIsolationPaths {
    pub thread_id: String,
    pub paths: Vec<String>,
}

/// `getRestoreIsolationPaths` over the database: worktree paths, checkpoint scope folders and the
/// folders of non-stopped, non-shared provider sessions, in one read transaction.
pub fn get_restore_isolation_paths(
    connection: &Connection,
) -> Result<Vec<RestoreIsolationPaths>, ControlReadError> {
    const READ: &str = "restore-isolation-paths";
    in_read_transaction(connection, READ, |connection| {
        let mut statement = connection
            .prepare(
                "SELECT thread_id, path FROM (
                   SELECT thread_id,
                     CASE WHEN json_valid(payload_json)
                       THEN json_extract(payload_json, '$.worktreePath') END AS path
                   FROM orchestration_v2_projection_threads
                   WHERE deleted_at IS NULL AND json_valid(payload_json)
                   UNION ALL
                   SELECT thread_id,
                     CASE WHEN json_valid(payload_json)
                       THEN json_extract(payload_json, '$.cwd') END AS path
                   FROM orchestration_v2_projection_checkpoint_scopes
                   WHERE json_valid(payload_json)
                   UNION ALL
                   SELECT binding.thread_id AS thread_id,
                     CASE WHEN json_valid(session.payload_json)
                       THEN json_extract(session.payload_json, '$.cwd') END AS path
                   FROM orchestration_v2_projection_provider_sessions AS session
                   JOIN orchestration_v2_projection_provider_session_bindings AS binding
                     ON binding.provider_session_id = session.provider_session_id
                   WHERE session.status != 'stopped'
                     AND json_valid(session.payload_json)
                     AND (CASE WHEN json_valid(session.payload_json)
                       THEN json_extract(session.payload_json, '$.capabilities.sessions.supportsMultipleProviderThreadsPerSession') END) IS NOT 1
                 )
                 WHERE path IS NOT NULL AND path != ''
                 ORDER BY thread_id",
            )
            .map_err(control_read_error(READ))?;
        let mut rows = statement.query([]).map_err(control_read_error(READ))?;
        let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
        while let Some(row) = rows.next().map_err(control_read_error(READ))? {
            let thread_id: String = row.get(0).map_err(control_read_error(READ))?;
            let path: String = row.get(1).map_err(control_read_error(READ))?;
            grouped.entry(thread_id).or_default().push(path);
        }
        Ok(grouped
            .into_iter()
            .map(|(thread_id, paths)| RestoreIsolationPaths { thread_id, paths })
            .collect())
    })
}

fn read_runs(connection: &Connection, thread_id: &str) -> Option<Vec<ContextRun>> {
    let mut statement = connection
        .prepare(
            "SELECT run_id AS id, ordinal, status
             FROM orchestration_v2_projection_runs
             WHERE thread_id = ?1
             ORDER BY ordinal ASC",
        )
        .ok()?;
    let mut rows = statement.query([thread_id]).ok()?;
    let mut runs = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let id = trimmed_id(row, "id")?;
        let ordinal = integer(row, "ordinal")?;
        if ordinal < 1 {
            return None;
        }
        let status = text(row, "status")?;
        if !RUN_STATUSES.contains(&status.as_str()) {
            return None;
        }
        runs.push(ContextRun {
            id,
            ordinal,
            status,
        });
    }
    Some(runs)
}

fn read_scopes(connection: &Connection, thread_id: &str) -> Option<Vec<ContextScope>> {
    let mut statement = connection
        .prepare(
            "SELECT scope_id AS id, run_id AS \"runId\", kind,
               json_extract(payload_json, '$.cwd') AS cwd,
               json_extract(payload_json, '$.label') AS label,
               json_extract(payload_json, '$.repositoryPath') AS \"repositoryPath\"
             FROM orchestration_v2_projection_checkpoint_scopes
             WHERE thread_id = ?1
             ORDER BY ordinal_within_parent ASC, scope_id ASC",
        )
        .ok()?;
    let mut rows = statement.query([thread_id]).ok()?;
    let mut scopes = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let id = trimmed_id(row, "id")?;
        let run_id = nullable_trimmed_id(row, "runId")?;
        let kind = text(row, "kind")?;
        if !SCOPE_KINDS.contains(&kind.as_str()) {
            return None;
        }
        let cwd = trimmed_id(row, "cwd")?;
        let label = nullable_text(row, "label")?;
        let repository_path = nullable_text(row, "repositoryPath")?;
        scopes.push(ContextScope {
            id,
            run_id,
            kind,
            cwd,
            label,
            repository_path,
        });
    }
    Some(scopes)
}

fn read_checkpoints(connection: &Connection, thread_id: &str) -> Option<Vec<ContextCheckpoint>> {
    let mut statement = connection
        .prepare(
            "SELECT scope_id AS \"scopeId\", run_id AS \"runId\",
               ordinal_within_scope AS \"ordinalWithinScope\",
               app_run_ordinal AS \"appRunOrdinal\", status,
               json_extract(payload_json, '$.ref') AS ref
             FROM orchestration_v2_projection_checkpoints
             WHERE thread_id = ?1
             ORDER BY scope_id ASC, ordinal_within_scope ASC",
        )
        .ok()?;
    let mut rows = statement.query([thread_id]).ok()?;
    let mut checkpoints = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let scope_id = trimmed_id(row, "scopeId")?;
        let run_id = nullable_trimmed_id(row, "runId")?;
        let ordinal_within_scope = integer(row, "ordinalWithinScope")?;
        if ordinal_within_scope < 0 {
            return None;
        }
        let app_run_ordinal = nullable_integer(row, "appRunOrdinal")?;
        if app_run_ordinal.is_some_and(|ordinal| ordinal < 1) {
            return None;
        }
        let status = text(row, "status")?;
        if !CHECKPOINT_STATUSES.contains(&status.as_str()) {
            return None;
        }
        let checkpoint_ref = trimmed_id(row, "ref")?;
        checkpoints.push(ContextCheckpoint {
            scope_id,
            run_id,
            ordinal_within_scope,
            app_run_ordinal,
            status,
            checkpoint_ref,
        });
    }
    Some(checkpoints)
}

fn text(row: &Row, column: &str) -> Option<String> {
    match row.get_ref(column).ok()? {
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
        _ => None,
    }
}

fn nullable_text(row: &Row, column: &str) -> Option<Option<String>> {
    match row.get_ref(column).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Text(bytes) => Some(Some(String::from_utf8_lossy(bytes).into_owned())),
        _ => None,
    }
}

fn trimmed_id(row: &Row, column: &str) -> Option<String> {
    let value = text(row, column)?;
    if value.is_empty() || !is_untrimmed(&value) {
        return None;
    }
    Some(value)
}

fn nullable_trimmed_id(row: &Row, column: &str) -> Option<Option<String>> {
    match nullable_text(row, column)? {
        None => Some(None),
        Some(value) if !value.is_empty() && is_untrimmed(&value) => Some(Some(value)),
        Some(_) => None,
    }
}

fn integer(row: &Row, column: &str) -> Option<i64> {
    match row.get_ref(column).ok()? {
        ValueRef::Integer(value) => Some(value),
        _ => None,
    }
}

fn nullable_integer(row: &Row, column: &str) -> Option<Option<i64>> {
    match row.get_ref(column).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Integer(value) => Some(Some(value)),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                r#"CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL, default_provider TEXT NOT NULL, runtime_mode TEXT NOT NULL, interaction_mode TEXT NOT NULL, active_provider_thread_id TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL, archived_at TEXT, deleted_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_runs (run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, provider TEXT NOT NULL, provider_thread_id TEXT, status TEXT NOT NULL, requested_at TEXT NOT NULL, completed_at TEXT, payload_json TEXT NOT NULL, provider_instance_id TEXT);
CREATE TABLE orchestration_v2_projection_checkpoint_scopes (scope_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT, node_id TEXT NOT NULL, parent_scope_id TEXT, provider_thread_id TEXT, kind TEXT NOT NULL, ordinal_within_parent INTEGER NOT NULL, advances_app_run_count INTEGER NOT NULL, created_at TEXT NOT NULL, payload_json TEXT NOT NULL);
CREATE TABLE orchestration_v2_projection_checkpoints (checkpoint_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, scope_id TEXT NOT NULL, run_id TEXT, node_id TEXT NOT NULL, parent_checkpoint_id TEXT, ordinal_within_scope INTEGER NOT NULL, app_run_ordinal INTEGER, status TEXT NOT NULL, captured_at TEXT NOT NULL, payload_json TEXT NOT NULL);
INSERT INTO orchestration_v2_projection_threads VALUES ('t1','p1','T','codex','full-access','default',NULL,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{}',NULL);
INSERT INTO orchestration_v2_projection_threads VALUES ('t2','p1','T','codex','full-access','default',NULL,'2026-01-01T00:00:00.000Z','2026-01-01T00:00:00.000Z',NULL,NULL,'{}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('r2','t1',2,'codex',NULL,'running','2026-01-01T00:00:00.000Z',NULL,'{}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('r1','t1',1,'codex',NULL,'completed','2026-01-01T00:00:00.000Z',NULL,'{}',NULL);
INSERT INTO orchestration_v2_projection_runs VALUES ('rx','t2',1,'codex',NULL,'completed','2026-01-01T00:00:00.000Z',NULL,'{}',NULL);
INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES ('s-repo','t1',NULL,'n1',NULL,NULL,'manual',1,0,'2026-01-01T00:00:00.000Z','{"cwd":"/w/app/api","label":"api","repositoryPath":"/w/app/api"}');
INSERT INTO orchestration_v2_projection_checkpoint_scopes VALUES ('s-root','t1','r1','n1',NULL,NULL,'root_run',0,1,'2026-01-01T00:00:00.000Z','{"cwd":"/w/app"}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c3','t1','s-root','r2','n1',NULL,2,2,'missing','2026-01-01T00:00:00.000Z','{"ref":"refs/t3/x/2"}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c1','t1','s-root',NULL,'n1',NULL,0,NULL,'ready','2026-01-01T00:00:00.000Z','{"ref":"refs/t3/x/0"}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c2','t1','s-root','r1','n1',NULL,1,1,'ready','2026-01-01T00:00:00.000Z','{"ref":"refs/t3/x/1"}');
INSERT INTO orchestration_v2_projection_checkpoints VALUES ('c4','t1','s-repo','r1','n1',NULL,1,1,'ready','2026-01-01T00:00:00.000Z','{"ref":"refs/t3/y/1"}');"#,
            )
            .expect("create projection tables and fixture");
        connection
    }

    fn run(id: &str, ordinal: i64, status: &str) -> ContextRun {
        ContextRun {
            id: id.to_string(),
            ordinal,
            status: status.to_string(),
        }
    }

    #[test]
    fn full_context_for_t1() {
        let connection = fixture();
        assert_eq!(
            read_checkpoint_context(&connection, "t1"),
            Some(Some(CheckpointContext {
                runs: vec![run("r1", 1, "completed"), run("r2", 2, "running")],
                checkpoint_scopes: vec![
                    ContextScope {
                        id: "s-root".to_string(),
                        run_id: Some("r1".to_string()),
                        kind: "root_run".to_string(),
                        cwd: "/w/app".to_string(),
                        label: None,
                        repository_path: None,
                    },
                    ContextScope {
                        id: "s-repo".to_string(),
                        run_id: None,
                        kind: "manual".to_string(),
                        cwd: "/w/app/api".to_string(),
                        label: Some("api".to_string()),
                        repository_path: Some("/w/app/api".to_string()),
                    },
                ],
                checkpoints: vec![
                    ContextCheckpoint {
                        scope_id: "s-repo".to_string(),
                        run_id: Some("r1".to_string()),
                        ordinal_within_scope: 1,
                        app_run_ordinal: Some(1),
                        status: "ready".to_string(),
                        checkpoint_ref: "refs/t3/y/1".to_string(),
                    },
                    ContextCheckpoint {
                        scope_id: "s-root".to_string(),
                        run_id: None,
                        ordinal_within_scope: 0,
                        app_run_ordinal: None,
                        status: "ready".to_string(),
                        checkpoint_ref: "refs/t3/x/0".to_string(),
                    },
                    ContextCheckpoint {
                        scope_id: "s-root".to_string(),
                        run_id: Some("r1".to_string()),
                        ordinal_within_scope: 1,
                        app_run_ordinal: Some(1),
                        status: "ready".to_string(),
                        checkpoint_ref: "refs/t3/x/1".to_string(),
                    },
                    ContextCheckpoint {
                        scope_id: "s-root".to_string(),
                        run_id: Some("r2".to_string()),
                        ordinal_within_scope: 2,
                        app_run_ordinal: Some(2),
                        status: "missing".to_string(),
                        checkpoint_ref: "refs/t3/x/2".to_string(),
                    },
                ],
            }))
        );
    }

    #[test]
    fn t2_has_one_run_and_no_scopes_or_checkpoints() {
        let connection = fixture();
        assert_eq!(
            read_checkpoint_context(&connection, "t2"),
            Some(Some(CheckpointContext {
                runs: vec![run("rx", 1, "completed")],
                checkpoint_scopes: Vec::new(),
                checkpoints: Vec::new(),
            }))
        );
    }

    #[test]
    fn missing_thread_is_some_none() {
        let connection = fixture();
        assert_eq!(read_checkpoint_context(&connection, "nope"), Some(None));
    }

    #[test]
    fn empty_label_is_kept_and_missing_repository_path_is_none() {
        let connection = fixture();
        connection
            .execute_batch(
                r#"UPDATE orchestration_v2_projection_checkpoint_scopes
                   SET payload_json='{"cwd":"/w/app/api","label":""}' WHERE scope_id='s-repo'"#,
            )
            .expect("update scope payload");
        let context = read_checkpoint_context(&connection, "t1")
            .expect("answer")
            .expect("thread");
        let scope = context
            .checkpoint_scopes
            .iter()
            .find(|scope| scope.id == "s-repo")
            .expect("s-repo scope");
        assert_eq!(scope.label, Some(String::new()));
        assert_eq!(scope.repository_path, None);
    }

    #[test]
    fn rows_node_would_reject_or_trim_are_none() {
        let cases = [
            "UPDATE orchestration_v2_projection_runs SET status='bogus' WHERE run_id='r1'",
            "UPDATE orchestration_v2_projection_runs SET ordinal=0 WHERE run_id='r1'",
            "UPDATE orchestration_v2_projection_checkpoints SET status='bogus' WHERE checkpoint_id='c1'",
            "UPDATE orchestration_v2_projection_checkpoints SET app_run_ordinal=0 WHERE checkpoint_id='c2'",
            "UPDATE orchestration_v2_projection_checkpoints SET ordinal_within_scope=-1 WHERE checkpoint_id='c1'",
            "UPDATE orchestration_v2_projection_checkpoints SET ordinal_within_scope=1.5 WHERE checkpoint_id='c1'",
            r#"UPDATE orchestration_v2_projection_checkpoints SET payload_json='{}' WHERE checkpoint_id='c2'"#,
            "UPDATE orchestration_v2_projection_checkpoint_scopes SET kind='bogus' WHERE scope_id='s-root'",
            r#"UPDATE orchestration_v2_projection_checkpoint_scopes SET payload_json='{}' WHERE scope_id='s-root'"#,
            r#"UPDATE orchestration_v2_projection_checkpoint_scopes SET payload_json='{"cwd":"/w/app/api","label":5}' WHERE scope_id='s-repo'"#,
            r#"UPDATE orchestration_v2_projection_checkpoint_scopes SET payload_json='{' WHERE scope_id='s-root'"#,
            r#"UPDATE orchestration_v2_projection_checkpoint_scopes SET payload_json='{"cwd":" /w/app"}' WHERE scope_id='s-root'"#,
            r#"UPDATE orchestration_v2_projection_checkpoints SET payload_json='{"ref":" r"}' WHERE checkpoint_id='c2'"#,
        ];
        for sql in cases {
            let connection = fixture();
            connection.execute_batch(sql).expect("apply mutation");
            assert_eq!(read_checkpoint_context(&connection, "t1"), None, "{sql}");
        }
    }

    #[test]
    fn fails_as_the_other_control_reads_do() {
        let connection = fixture();
        assert_eq!(
            get_checkpoint_context(&connection, "t2")
                .unwrap()
                .runs
                .len(),
            1
        );
        assert!(matches!(
            get_checkpoint_context(&connection, "nope"),
            Err(ControlReadError::ThreadNotFound(error)) if error.thread_id == "nope"
        ));
        connection
            .execute_batch("UPDATE orchestration_v2_projection_runs SET status='bogus'")
            .unwrap();
        assert!(matches!(
            get_checkpoint_context(&connection, "t1"),
            Err(ControlReadError::Read(error)) if matches!(error.cause, ReadCause::HandBack)
        ));
    }

    #[test]
    fn database_without_tables_is_none() {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        assert_eq!(read_checkpoint_context(&connection, "t1"), None);
    }

    #[test]
    fn a_label_with_half_an_emoji_is_read() {
        let connection = fixture();
        connection
            .execute_batch(
                r#"UPDATE orchestration_v2_projection_checkpoint_scopes
                   SET payload_json='{"cwd":"/w/app/api","label":"cut \ud83d"}'
                   WHERE scope_id='s-repo'"#,
            )
            .unwrap();
        let context = get_checkpoint_context(&connection, "t1").unwrap();
        let label = context.checkpoint_scopes[1].label.as_deref();
        assert_eq!(label, Some("cut \u{fffd}\u{fffd}\u{fffd}"));
    }
}
