#![allow(dead_code)]
//! `workflows.get` for a run that has ended, ported from `get`, `toRun` and
//! `toRunAt` in `apps/server/src/workflows/WorkflowEngine.ts` and the queries in
//! `WorkflowStore.ts`. `retired` and `resumesAt` need the live engine only for
//! runs that have not ended or are paused, so this answers only rows with
//! `ended_at` set and a status other than `paused`; everything else goes to Node.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value};

/// Integers a JavaScript number holds exactly.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const RUN_STATUSES: &[&str] = &[
    "running",
    "waiting",
    "paused",
    "completed",
    "stopped",
    "skipped",
    "cancelled",
];
const STEP_KINDS: &[&str] = &["step", "wait", "agent", "ask", "sleep"];
const STEP_STATUSES: &[&str] = &["running", "completed", "failed"];
const REFERENCE_ORIGINS: &[&str] = &["trigger", "step"];

/// The `workflows.get` result for `run_id`, or `None` for Node to answer.
pub fn answer(connection: &Connection, run_id: &str) -> Option<Value> {
    let run = run_json(connection, run_id)?;
    let steps = steps_json(connection, run_id)?;
    let references = references_json(connection, run_id)?;
    let mut detail = Map::new();
    detail.insert("run".into(), run);
    detail.insert("steps".into(), Value::Array(steps));
    detail.insert("references".into(), Value::Array(references));
    Some(Value::Object(detail))
}

fn run_json(connection: &Connection, run_id: &str) -> Option<Value> {
    let mut statement = connection
        .prepare("SELECT * FROM workflow_runs WHERE run_id = ?1")
        .ok()?;
    let mut rows = statement.query([run_id]).ok()?;
    let row = rows.next().ok()??;
    let id = text(row, "run_id")?;
    let workflow = text(row, "workflow")?;
    let version = integer(row, "version")?;
    let title = text(row, "title")?;
    let status = text(row, "status")?;
    if status == "paused" || !RUN_STATUSES.contains(&status.as_str()) {
        return None;
    }
    let detail = nullable_text(row, "detail")?;
    let result = match nullable_text(row, "result_json")? {
        None => Value::Null,
        Some(text) => json_value(&text)?,
    };
    let pauses = integer(row, "pauses")?;
    let parent_run_id = nullable_text(row, "parent_run_id")?;
    let parent_step = nullable_text(row, "parent_wait")?;
    let tags_text = text(row, "tags_json")?;
    let tags = if tags_text == "[]" {
        None
    } else {
        let tags: Vec<String> = serde_json::from_str(&tags_text).ok()?;
        Some(Value::Array(tags.into_iter().map(Value::String).collect()))
    };
    let started_at = text(row, "started_at")?;
    let updated_at = text(row, "updated_at")?;
    let ended_at = nullable_text(row, "ended_at")??;

    let mut run = Map::new();
    run.insert("runId".into(), Value::String(id));
    run.insert("workflow".into(), Value::String(workflow));
    run.insert("version".into(), Value::from(version));
    run.insert("title".into(), Value::String(title));
    run.insert("status".into(), Value::String(status));
    run.insert("detail".into(), string_or_null(detail));
    run.insert("result".into(), result);
    run.insert("pauses".into(), Value::from(pauses));
    run.insert("retired".into(), Value::Bool(false));
    run.insert("resumesAt".into(), Value::Null);
    run.insert("parentRunId".into(), string_or_null(parent_run_id));
    run.insert("parentStep".into(), string_or_null(parent_step));
    if let Some(tags) = tags {
        run.insert("tags".into(), tags);
    }
    run.insert("startedAt".into(), Value::String(started_at));
    run.insert("updatedAt".into(), Value::String(updated_at));
    run.insert("endedAt".into(), Value::String(ended_at));
    Some(Value::Object(run))
}

fn steps_json(connection: &Connection, run_id: &str) -> Option<Vec<Value>> {
    let mut statement = connection
        .prepare(
            "SELECT name, kind, status, attempts, detail, thread_id, environment_id, result_json,
                    said, started_at, ended_at
             FROM workflow_steps WHERE run_id = ?1 ORDER BY started_at, rowid",
        )
        .ok()?;
    let mut rows = statement.query([run_id]).ok()?;
    let mut steps = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let name = text(row, "name")?;
        let kind = text(row, "kind")?;
        if !STEP_KINDS.contains(&kind.as_str()) {
            return None;
        }
        let status = text(row, "status")?;
        if !STEP_STATUSES.contains(&status.as_str()) {
            return None;
        }
        let attempts = integer(row, "attempts")?;
        let detail = nullable_text(row, "detail")?;
        let thread_id = nullable_text(row, "thread_id")?;
        let environment_id = nullable_text(row, "environment_id")?;
        let result = match nullable_text(row, "result_json")? {
            None => Value::Null,
            Some(text) => json_value(&text)?,
        };
        let said = nullable_text(row, "said")?;
        let started_at = text(row, "started_at")?;
        let ended_at = nullable_text(row, "ended_at")?;

        let mut step = Map::new();
        step.insert("name".into(), Value::String(name));
        step.insert("kind".into(), Value::String(kind));
        step.insert("status".into(), Value::String(status));
        step.insert("attempts".into(), Value::from(attempts));
        step.insert("detail".into(), string_or_null(detail));
        step.insert("threadId".into(), string_or_null(thread_id));
        step.insert("environmentId".into(), string_or_null(environment_id));
        step.insert("result".into(), result);
        step.insert("said".into(), string_or_null(said));
        step.insert("startedAt".into(), Value::String(started_at));
        step.insert("endedAt".into(), string_or_null(ended_at));
        steps.push(Value::Object(step));
    }
    Some(steps)
}

fn references_json(connection: &Connection, run_id: &str) -> Option<Vec<Value>> {
    let mut statement = connection
        .prepare(
            "SELECT kind, key, address_json, title, url, state, steps_json, origin
             FROM workflow_run_references WHERE run_id = ?1 ORDER BY rowid",
        )
        .ok()?;
    let mut rows = statement.query([run_id]).ok()?;
    let mut references = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let kind = text(row, "kind")?;
        let key = text(row, "key")?;
        let address = json_value(&text(row, "address_json")?)?;
        let title = text(row, "title")?;
        let url = nullable_text(row, "url")?;
        let state = nullable_text(row, "state")?;
        let steps: Vec<String> = serde_json::from_str(&text(row, "steps_json")?).ok()?;
        let origin = text(row, "origin")?;
        if !REFERENCE_ORIGINS.contains(&origin.as_str()) {
            return None;
        }

        let mut reference = Map::new();
        reference.insert("kind".into(), Value::String(kind));
        reference.insert("key".into(), Value::String(key));
        reference.insert("address".into(), address);
        reference.insert("title".into(), Value::String(title));
        reference.insert("url".into(), string_or_null(url));
        reference.insert("state".into(), string_or_null(state));
        reference.insert(
            "steps".into(),
            Value::Array(steps.into_iter().map(Value::String).collect()),
        );
        reference.insert("origin".into(), Value::String(origin));
        references.push(Value::Object(reference));
    }
    Some(references)
}

/// JSON written by Node's `JSON.stringify`: serde keeps key order, and any
/// number Node would rewrite (non-integer or beyond the safe integer range)
/// goes back to Node.
fn json_value(text: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    numbers_safe(&value).then_some(value)
}

fn numbers_safe(value: &Value) -> bool {
    match value {
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value)
            } else if let Some(value) = number.as_u64() {
                value <= MAX_SAFE_INTEGER as u64
            } else {
                false
            }
        }
        Value::Array(items) => items.iter().all(numbers_safe),
        Value::Object(map) => map.values().all(numbers_safe),
        _ => true,
    }
}

fn string_or_null(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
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
        ValueRef::Text(bytes) => Some(Some(std::str::from_utf8(bytes).ok()?.to_string())),
        _ => None,
    }
}

fn integer(row: &Row, column: &str) -> Option<i64> {
    match row.get_ref(column).ok()? {
        ValueRef::Integer(value) => Some(value),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    /// Migrations 133 to 138 in apps/server/src/persistence/Migrations.
    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE workflow_runs (
                  run_id TEXT PRIMARY KEY, workflow TEXT NOT NULL, version INTEGER NOT NULL, engine_tag TEXT NOT NULL,
                  idempotency_key TEXT NOT NULL, title TEXT NOT NULL, status TEXT NOT NULL, detail TEXT, result_json TEXT,
                  pauses INTEGER NOT NULL DEFAULT 0, started_at TEXT NOT NULL, updated_at TEXT NOT NULL, ended_at TEXT,
                  input_json TEXT, parent_run_id TEXT, parent_wait TEXT, held INTEGER NOT NULL DEFAULT 0,
                  engine_pruned_at TEXT, tags_json TEXT NOT NULL DEFAULT '[]');
                CREATE TABLE workflow_steps (
                  run_id TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL, status TEXT NOT NULL,
                  attempts INTEGER NOT NULL DEFAULT 0, detail TEXT, thread_id TEXT, started_at TEXT NOT NULL, ended_at TEXT,
                  environment_id TEXT, result_json TEXT, said TEXT, turn_id TEXT, PRIMARY KEY (run_id, name));
                CREATE TABLE workflow_run_references (
                  run_id TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, address_json TEXT NOT NULL, title TEXT NOT NULL,
                  url TEXT, state TEXT, steps_json TEXT NOT NULL, origin TEXT NOT NULL, noted_at TEXT NOT NULL,
                  PRIMARY KEY (run_id, kind, key));
                INSERT INTO workflow_runs (run_id, workflow, version, engine_tag, idempotency_key, title, status, detail,
                  result_json, pauses, started_at, updated_at, ended_at, parent_run_id, parent_wait, held, tags_json)
                VALUES
                  ('run-1', 'triage', 3, 'triage@3', 'run-1', 'Triage #12', 'completed', NULL,
                   '{\"labels\":[\"bug\"],\"count\":2}', 1, '2026-03-01T10:00:00.000Z',
                   '2026-03-01T10:05:00.000Z', '2026-03-01T10:05:00.000Z', NULL, NULL, 0, '[]'),
                  ('run-2', 'triage', 3, 'triage@3', 'run-2', 'Triage', 'running', NULL,
                   NULL, 0, '2026-03-01T11:00:00.000Z', '2026-03-01T11:00:00.000Z', NULL,
                   NULL, NULL, 0, '[]'),
                  ('run-3', 'deploy', 1, 'deploy@1', 'run-3', 'Deploy', 'cancelled', 'Cancelled by you',
                   NULL, 0, '2026-03-02T09:00:00.000Z', '2026-03-02T09:01:00.000Z',
                   '2026-03-02T09:01:00.000Z', 'run-1', 'ship', 0, '[\"nightly\",\"prod\"]'),
                  ('run-4', 'triage', 3, 'triage@3', 'run-4', 'Paused', 'paused', 'Step failed',
                   NULL, 2, '2026-03-03T09:00:00.000Z', '2026-03-03T09:01:00.000Z',
                   '2026-03-03T09:01:00.000Z', NULL, NULL, 0, '[]'),
                  ('run-5', 'triage', 3, 'triage@3', 'run-5', 'Triage', 'completed', NULL,
                   '{\"score\":1.5}', 0, '2026-03-04T09:00:00.000Z', '2026-03-04T09:01:00.000Z',
                   '2026-03-04T09:01:00.000Z', NULL, NULL, 0, '[]'),
                  ('run-6', 'triage', 3, 'triage@3', 'run-6', 'Triage', 'exploded', NULL,
                   NULL, 0, '2026-03-05T09:00:00.000Z', '2026-03-05T09:01:00.000Z',
                   '2026-03-05T09:01:00.000Z', NULL, NULL, 0, '[]');
                INSERT INTO workflow_steps (run_id, name, kind, status, attempts, detail, thread_id, started_at, ended_at,
                  environment_id, result_json, said)
                VALUES
                  ('run-1', 'fetch', 'step', 'completed', 1, NULL, NULL, '2026-03-01T10:01:00.000Z',
                   '2026-03-01T10:02:00.000Z', NULL, '{\"ok\":true}', NULL),
                  ('run-1', 'agent', 'agent', 'completed', 2, 'done', 'thr-1', '2026-03-01T10:00:30.000Z',
                   '2026-03-01T10:04:00.000Z', 'env-2', NULL, 'All good');
                INSERT INTO workflow_run_references (run_id, kind, key, address_json, title, url, state, steps_json,
                  origin, noted_at)
                VALUES
                  ('run-1', 'issue', 'o/r#12', '{\"owner\":\"o\",\"repo\":\"r\",\"number\":12}', 'Bug in login',
                   'https://example.test/o/r/issues/12', 'open', '[\"fetch\",\"agent\"]', 'trigger',
                   '2026-03-01T10:00:00.000Z'),
                  ('run-1', 'pullRequest', 'o/r#40', '{\"owner\":\"o\",\"repo\":\"r\",\"number\":40}', '', NULL, NULL,
                   '[]', 'step', '2026-03-01T10:03:00.000Z');",
            )
            .expect("create workflow tables and fixture");
        connection
    }

    fn encoded(connection: &Connection, run_id: &str) -> String {
        serde_json::to_string(&answer(connection, run_id).expect("answer")).expect("encode answer")
    }

    #[test]
    fn ended_run_with_steps_and_references() {
        let connection = fixture();
        assert_eq!(
            encoded(&connection, "run-1"),
            r#"{"run":{"runId":"run-1","workflow":"triage","version":3,"title":"Triage #12","status":"completed","detail":null,"result":{"labels":["bug"],"count":2},"pauses":1,"retired":false,"resumesAt":null,"parentRunId":null,"parentStep":null,"startedAt":"2026-03-01T10:00:00.000Z","updatedAt":"2026-03-01T10:05:00.000Z","endedAt":"2026-03-01T10:05:00.000Z"},"steps":[{"name":"agent","kind":"agent","status":"completed","attempts":2,"detail":"done","threadId":"thr-1","environmentId":"env-2","result":null,"said":"All good","startedAt":"2026-03-01T10:00:30.000Z","endedAt":"2026-03-01T10:04:00.000Z"},{"name":"fetch","kind":"step","status":"completed","attempts":1,"detail":null,"threadId":null,"environmentId":null,"result":{"ok":true},"said":null,"startedAt":"2026-03-01T10:01:00.000Z","endedAt":"2026-03-01T10:02:00.000Z"}],"references":[{"kind":"issue","key":"o/r#12","address":{"owner":"o","repo":"r","number":12},"title":"Bug in login","url":"https://example.test/o/r/issues/12","state":"open","steps":["fetch","agent"],"origin":"trigger"},{"kind":"pullRequest","key":"o/r#40","address":{"owner":"o","repo":"r","number":40},"title":"","url":null,"state":null,"steps":[],"origin":"step"}]}"#
        );
    }

    #[test]
    fn cancelled_run_with_parent_and_tags() {
        let connection = fixture();
        assert_eq!(
            encoded(&connection, "run-3"),
            r#"{"run":{"runId":"run-3","workflow":"deploy","version":1,"title":"Deploy","status":"cancelled","detail":"Cancelled by you","result":null,"pauses":0,"retired":false,"resumesAt":null,"parentRunId":"run-1","parentStep":"ship","tags":["nightly","prod"],"startedAt":"2026-03-02T09:00:00.000Z","updatedAt":"2026-03-02T09:01:00.000Z","endedAt":"2026-03-02T09:01:00.000Z"},"steps":[],"references":[]}"#
        );
    }

    #[test]
    fn runs_that_need_node_answer_none() {
        let connection = fixture();
        for run_id in ["run-2", "run-4", "run-5", "run-6", "missing"] {
            assert_eq!(answer(&connection, run_id), None, "{run_id}");
        }
    }

    #[test]
    fn unknown_step_kind_goes_to_node() {
        let connection = fixture();
        connection
            .execute_batch("UPDATE workflow_steps SET kind = 'teleport' WHERE name = 'fetch'")
            .expect("update step kind");
        assert_eq!(answer(&connection, "run-1"), None);
    }

    #[test]
    fn non_canonical_empty_tags_are_written() {
        let connection = fixture();
        connection
            .execute_batch("UPDATE workflow_runs SET tags_json = '[ ]' WHERE run_id = 'run-1'")
            .expect("update tags");
        assert_eq!(
            encoded(&connection, "run-1"),
            r#"{"run":{"runId":"run-1","workflow":"triage","version":3,"title":"Triage #12","status":"completed","detail":null,"result":{"labels":["bug"],"count":2},"pauses":1,"retired":false,"resumesAt":null,"parentRunId":null,"parentStep":null,"tags":[],"startedAt":"2026-03-01T10:00:00.000Z","updatedAt":"2026-03-01T10:05:00.000Z","endedAt":"2026-03-01T10:05:00.000Z"},"steps":[{"name":"agent","kind":"agent","status":"completed","attempts":2,"detail":"done","threadId":"thr-1","environmentId":"env-2","result":null,"said":"All good","startedAt":"2026-03-01T10:00:30.000Z","endedAt":"2026-03-01T10:04:00.000Z"},{"name":"fetch","kind":"step","status":"completed","attempts":1,"detail":null,"threadId":null,"environmentId":null,"result":{"ok":true},"said":null,"startedAt":"2026-03-01T10:01:00.000Z","endedAt":"2026-03-01T10:02:00.000Z"}],"references":[{"kind":"issue","key":"o/r#12","address":{"owner":"o","repo":"r","number":12},"title":"Bug in login","url":"https://example.test/o/r/issues/12","state":"open","steps":["fetch","agent"],"origin":"trigger"},{"kind":"pullRequest","key":"o/r#40","address":{"owner":"o","repo":"r","number":40},"title":"","url":null,"state":null,"steps":[],"origin":"step"}]}"#
        );
    }

    #[test]
    fn missing_steps_table_goes_to_node() {
        let connection = fixture();
        connection
            .execute_batch("DROP TABLE workflow_steps")
            .expect("drop steps table");
        assert_eq!(answer(&connection, "run-1"), None);
    }
}
