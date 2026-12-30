//! `tasks.getDetail`, ported from `TaskService.detail` in
//! `apps/server/src/tasks/TaskService.ts`.
//!
//! Node decodes each row with the contracts `Task` schema and encodes the result
//! with `TaskDetailResult`. Rust answers only when every stored value already has
//! the canonical form that round trip keeps unchanged, and rebuilds each object
//! in the schema's key order. A missing task, a broken JSON column, a value the
//! schema would trim, drop or reject, or a fallback Node would substitute all go
//! to Node.

use crate::methods::is_untrimmed;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value, json};

/// `TASK_LIST_UPDATE_LIMIT` in packages/contracts/src/tasks.ts.
const UPDATE_LIMIT: usize = 50;
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
const STATUSES: &[&str] = &[
    "todo",
    "in_progress",
    "in_review",
    "blocked",
    "done",
    "cancelled",
    "failed",
];
const PRIORITIES: &[&str] = &["critical", "high", "medium", "low"];
const PHASES: &[&str] = &[
    "planning",
    "implementation",
    "testing",
    "review",
    "completion",
    "unscheduled",
];
const SCHEDULING_TYPES: &[&str] = &["unscheduled", "fixed_window", "all_day"];
const UPDATE_KINDS: &[&str] = &[
    "created",
    "status",
    "assignment",
    "progress",
    "note",
    "artifact",
    "blocker",
];
const ACTOR_TYPES: &[&str] = &["user", "agent", "system"];

/// The `tasks.getDetail` result, or `None` for Node to answer.
pub fn answer(connection: &Connection, id: &str) -> Option<Value> {
    let task = read_task(connection, id, true)??;
    let mut children = Vec::new();
    for child_id in child_ids(connection, id)? {
        children.push(read_task(connection, &child_id, false)??);
    }
    // A dependency that was deleted is dropped rather than failing the read.
    let mut dependencies = Vec::new();
    for dependency_id in dependency_ids(connection, id)? {
        if let Some(dependency) = read_task(connection, &dependency_id, false)? {
            dependencies.push(dependency);
        }
    }
    Some(json!({ "task": task, "children": children, "dependencies": dependencies }))
}

pub fn is_missing(connection: &Connection, id: &str) -> bool {
    let found = connection
        .prepare("SELECT 1 FROM agent_tasks WHERE task_id = ?1")
        .and_then(|mut statement| statement.exists([id]));
    matches!(found, Ok(false))
}

/// `requireTask`: `Some(None)` when no such task exists.
fn read_task(connection: &Connection, id: &str, full_history: bool) -> Option<Option<Value>> {
    let mut statement = connection
        .prepare("SELECT * FROM agent_tasks WHERE task_id = ?1")
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let Some(row) = rows.next().ok()? else {
        return Some(None);
    };
    let dependencies = dependency_ids(connection, id)?
        .into_iter()
        .map(|dependency| is_id(&dependency).then_some(Value::String(dependency)))
        .collect::<Option<Vec<_>>>()?;
    let mut updates = updates(connection, id)?;
    if !full_history && updates.len() > UPDATE_LIMIT {
        updates.drain(..updates.len() - UPDATE_LIMIT);
    }
    let rollup = rollup(connection, row)?;
    Some(Some(task_json(row, dependencies, updates, rollup)?))
}

fn child_ids(connection: &Connection, id: &str) -> Option<Vec<String>> {
    let mut statement = connection
        .prepare(
            "SELECT * FROM agent_tasks WHERE parent_task_id = ?1
             ORDER BY sort_index ASC, created_at ASC",
        )
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().ok()? {
        ids.push(text(row, "task_id")?);
    }
    Some(ids)
}

fn dependency_ids(connection: &Connection, id: &str) -> Option<Vec<String>> {
    let mut statement = connection
        .prepare("SELECT depends_on_task_id FROM agent_task_dependencies WHERE task_id = ?1")
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next().ok()? {
        ids.push(text(row, "depends_on_task_id")?);
    }
    Some(ids)
}

/// Every update, oldest first, each as `TaskUpdate` encodes it.
fn updates(connection: &Connection, id: &str) -> Option<Vec<Value>> {
    let mut statement = connection
        .prepare("SELECT * FROM agent_task_updates WHERE task_id = ?1 ORDER BY at ASC, rowid ASC")
        .ok()?;
    let mut rows = statement.query([id]).ok()?;
    let mut updates = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let mut update = Map::new();
        update.insert("id".into(), id_value(text(row, "update_id")?)?);
        update.insert("at".into(), Value::String(text(row, "at")?));
        update.insert("actor".into(), actor(&text(row, "actor_json")?)?);
        update.insert("kind".into(), literal(text(row, "kind")?, UPDATE_KINDS)?);
        update.insert("message".into(), trimmed(text(row, "message")?)?);
        if let Some(status) = optional_text(row, "status")? {
            update.insert("status".into(), literal(status, STATUSES)?);
        }
        if let Some(progress) = optional_int(row, "progress")? {
            update.insert("progress".into(), percent(progress)?);
        }
        updates.push(Value::Object(update));
    }
    Some(updates)
}

/// `readRollupOf`, without `partsCancelled`, which `requireTask` leaves out.
fn rollup(connection: &Connection, row: &Row) -> Option<Option<Value>> {
    let id = text(row, "task_id")?;
    let status = text(row, "status")?;
    let requires_confirmation = int(row, "requires_confirmation")? == 1;
    let confirmed = optional_text(row, "confirmed_at")?.is_some();
    let mut statement = connection
        .prepare(
            "SELECT
               COUNT(*) AS total,
               COALESCE(SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END), 0) AS done,
               COALESCE(SUM(CASE WHEN status = 'cancelled' THEN 1 ELSE 0 END), 0) AS cancelled,
               COALESCE(SUM(CASE WHEN needs_user = 1 AND status NOT IN ('done', 'cancelled', 'failed')
                 THEN 1 ELSE 0 END), 0) AS needs
             FROM agent_tasks WHERE parent_task_id = ?1",
        )
        .ok()?;
    let (total, done, cancelled, needs) = statement
        .query_row([&id], |counts| {
            Ok((
                counts.get::<_, i64>(0)?,
                counts.get::<_, i64>(1)?,
                counts.get::<_, i64>(2)?,
                counts.get::<_, i64>(3)?,
            ))
        })
        .ok()?;
    let awaiting = requires_confirmation && !confirmed && status != "done" && status != "cancelled";
    if total == 0 {
        if !requires_confirmation {
            return Some(None);
        }
        return Some(Some(json!({
            "partsTotal": 0,
            "partsDone": 0,
            "needsDecision": false,
            "awaitingConfirmation": awaiting,
        })));
    }
    Some(Some(json!({
        "partsTotal": total,
        "partsDone": done,
        "needsDecision": needs > 0,
        "awaitingConfirmation": awaiting && done + cancelled == total,
    })))
}

/// `decodeRow` and the `Task` encoding, in the schema's key order.
fn task_json(
    row: &Row,
    dependencies: Vec<Value>,
    updates: Vec<Value>,
    rollup: Option<Value>,
) -> Option<Value> {
    let mut task = Map::new();
    let mut put = |key: &str, value: Value| {
        task.insert(key.to_string(), value);
    };
    put("id", id_value(text(row, "task_id")?)?);
    put("projectId", id_value(text(row, "project_id")?)?);
    put("title", trimmed(text(row, "title")?)?);
    put("description", Value::String(text(row, "description")?));
    put("status", literal(text(row, "status")?, STATUSES)?);
    put("priority", literal(text(row, "priority")?, PRIORITIES)?);
    put("phase", literal(text(row, "phase")?, PHASES)?);
    let sort_index = int(row, "sort_index")?;
    if !(0..=MAX_SAFE_INTEGER).contains(&sort_index) {
        return None;
    }
    put("sortIndex", json!(sort_index));
    if let Some(parent) = optional_text(row, "parent_task_id")? {
        put("parentTaskId", id_value(parent)?);
    }
    if let Some(team) = optional_text(row, "team_id")? {
        put("teamId", trimmed(team)?);
    }
    if int(row, "requires_confirmation")? != 0 {
        put("requiresConfirmation", Value::Bool(true));
    }
    if let Some(confirmed_at) = optional_text(row, "confirmed_at")? {
        put("confirmedAt", Value::String(confirmed_at));
    }
    if int(row, "needs_user")? != 0 {
        put("needsUser", Value::Bool(true));
    }
    if let Some(rollup) = rollup {
        put("rollup", rollup);
    }
    if let Some(agent) = optional_text(row, "assigned_agent")? {
        put("assignedAgent", trimmed(agent)?);
    }
    if let Some(thread) = optional_text(row, "thread_id")? {
        put("threadId", id_value(thread)?);
    }
    put("dependencies", Value::Array(dependencies));
    put("artifacts", artifacts(&text(row, "artifacts_json")?)?);
    put("criteria", criteria(&text(row, "criteria_json")?)?);
    if let Some(expected) = optional_text(row, "expected_output")? {
        put("expectedOutput", trimmed(expected)?);
    }
    if let Some(reason) = optional_text(row, "blocked_reason")? {
        put("blockedReason", Value::String(reason));
    }
    if let Some(progress) = optional_int(row, "progress")? {
        put("progress", percent(progress)?);
    }
    for (key, column) in [
        ("dueAt", "due_at"),
        ("scheduledStart", "scheduled_start"),
        ("scheduledEnd", "scheduled_end"),
    ] {
        if let Some(value) = optional_text(row, column)? {
            put(key, Value::String(value));
        }
    }
    if let Some(timezone) = optional_text(row, "timezone")? {
        put("timezone", trimmed(timezone)?);
    }
    put(
        "schedulingType",
        literal(text(row, "scheduling_type")?, SCHEDULING_TYPES)?,
    );
    put("createdAt", Value::String(text(row, "created_at")?));
    if let Some(started_at) = optional_text(row, "started_at")? {
        put("startedAt", Value::String(started_at));
    }
    if let Some(completed_at) = optional_text(row, "completed_at")? {
        put("completedAt", Value::String(completed_at));
    }
    put("updatedAt", Value::String(text(row, "updated_at")?));
    put("createdBy", actor(&text(row, "created_by_json")?)?);
    put("updatedBy", actor(&text(row, "updated_by_json")?)?);
    put("updates", Value::Array(updates));
    Some(Value::Object(task))
}

/// A `TaskActor` column; an empty column is Node's `{ type: "user" }` fallback.
fn actor(raw: &str) -> Option<Value> {
    if raw.is_empty() {
        return Some(json!({ "type": "user" }));
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let object = parsed.as_object()?;
    let mut actor = Map::new();
    actor.insert(
        "type".into(),
        literal(object.get("type")?.as_str()?.to_string(), ACTOR_TYPES)?,
    );
    let mut known = 1;
    for key in ["id", "label"] {
        if let Some(value) = object.get(key) {
            actor.insert(key.into(), trimmed(value.as_str()?.to_string())?);
            known += 1;
        }
    }
    (object.len() == known).then_some(Value::Object(actor))
}

/// The `artifacts_json` column: an array of `TaskArtifact`.
fn artifacts(raw: &str) -> Option<Value> {
    json_array(raw, |object| {
        let mut artifact = Map::new();
        artifact.insert(
            "label".into(),
            trimmed(object.get("label")?.as_str()?.to_string())?,
        );
        let mut known = 1;
        for key in ["path", "url"] {
            if let Some(value) = object.get(key) {
                artifact.insert(key.into(), trimmed(value.as_str()?.to_string())?);
                known += 1;
            }
        }
        (object.len() == known).then_some(artifact)
    })
}

/// The `criteria_json` column: an array of `TaskCriterion`.
fn criteria(raw: &str) -> Option<Value> {
    json_array(raw, |object| {
        let label = trimmed(object.get("label")?.as_str()?.to_string())?;
        let satisfied = object.get("satisfied")?.as_bool()?;
        (object.len() == 2).then(|| {
            let mut criterion = Map::new();
            criterion.insert("label".into(), label);
            criterion.insert("satisfied".into(), Value::Bool(satisfied));
            criterion
        })
    })
}

/// A JSON array of objects, each rebuilt by `element`; an empty column is `[]`
/// in Node too. Anything else Node would decode differently or fall back on.
fn json_array(
    raw: &str,
    element: impl Fn(&Map<String, Value>) -> Option<Map<String, Value>>,
) -> Option<Value> {
    if raw.is_empty() {
        return Some(Value::Array(Vec::new()));
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    parsed
        .as_array()?
        .iter()
        .map(|value| element(value.as_object()?).map(Value::Object))
        .collect::<Option<Vec<_>>>()
        .map(Value::Array)
}

/// A string the `TrimmedNonEmptyString` round trip keeps as is.
fn trimmed(text: String) -> Option<Value> {
    (!text.is_empty() && is_untrimmed(&text)).then_some(Value::String(text))
}

fn is_id(text: &str) -> bool {
    !text.is_empty() && is_untrimmed(text)
}

fn id_value(text: String) -> Option<Value> {
    trimmed(text)
}

fn literal(text: String, allowed: &[&str]) -> Option<Value> {
    allowed
        .contains(&text.as_str())
        .then_some(Value::String(text))
}

fn percent(value: i64) -> Option<Value> {
    (0..=100).contains(&value).then(|| json!(value))
}

/// A TEXT value; any other storage class goes to Node.
fn text(row: &Row, column: &str) -> Option<String> {
    optional_text(row, column)?
}

fn optional_text(row: &Row, column: &str) -> Option<Option<String>> {
    match row.get_ref(column).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Text(bytes) => Some(Some(std::str::from_utf8(bytes).ok()?.to_string())),
        _ => None,
    }
}

/// An INTEGER value; any other storage class goes to Node.
fn int(row: &Row, column: &str) -> Option<i64> {
    optional_int(row, column)?
}

fn optional_int(row: &Row, column: &str) -> Option<Option<i64>> {
    match row.get_ref(column).ok()? {
        ValueRef::Null => Some(None),
        ValueRef::Integer(value) => Some(Some(value)),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Migrations 139, 140 and 142 in apps/server/src/persistence/Migrations.
    fn connection() -> Connection {
        let connection = Connection::open_in_memory().expect("open in-memory database");
        connection
            .execute_batch(
                "CREATE TABLE agent_tasks (
                   task_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
                   description TEXT NOT NULL, status TEXT NOT NULL, priority TEXT NOT NULL,
                   phase TEXT NOT NULL, sort_index INTEGER NOT NULL, parent_task_id TEXT,
                   assigned_agent TEXT, thread_id TEXT, dependencies_json TEXT NOT NULL,
                   artifacts_json TEXT NOT NULL, criteria_json TEXT NOT NULL, expected_output TEXT,
                   blocked_reason TEXT, progress INTEGER, due_at TEXT, created_at TEXT NOT NULL,
                   started_at TEXT, completed_at TEXT, updated_at TEXT NOT NULL,
                   created_by_json TEXT NOT NULL, updated_by_json TEXT NOT NULL
                 );
                 CREATE INDEX idx_agent_tasks_parent ON agent_tasks(parent_task_id, sort_index)
                   WHERE parent_task_id IS NOT NULL;
                 CREATE TABLE agent_task_dependencies (
                   task_id TEXT NOT NULL, depends_on_task_id TEXT NOT NULL,
                   PRIMARY KEY (task_id, depends_on_task_id)
                 );
                 CREATE TABLE agent_task_updates (
                   update_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, at TEXT NOT NULL,
                   actor_json TEXT NOT NULL, kind TEXT NOT NULL, message TEXT NOT NULL,
                   status TEXT, progress INTEGER
                 );
                 ALTER TABLE agent_tasks ADD COLUMN scheduled_start TEXT;
                 ALTER TABLE agent_tasks ADD COLUMN scheduled_end TEXT;
                 ALTER TABLE agent_tasks ADD COLUMN timezone TEXT;
                 ALTER TABLE agent_tasks ADD COLUMN scheduling_type TEXT NOT NULL DEFAULT 'unscheduled';
                 ALTER TABLE agent_tasks ADD COLUMN team_id TEXT;
                 ALTER TABLE agent_tasks ADD COLUMN requires_confirmation INTEGER NOT NULL DEFAULT 0;
                 ALTER TABLE agent_tasks ADD COLUMN confirmed_at TEXT;
                 ALTER TABLE agent_tasks ADD COLUMN needs_user INTEGER NOT NULL DEFAULT 0;",
            )
            .expect("create task tables");
        connection
    }

    fn insert(connection: &Connection, id: &str, parent: Option<&str>, status: &str, sort: i64) {
        connection
            .execute(
                "INSERT INTO agent_tasks (task_id, project_id, title, description, status, priority,
                   phase, sort_index, parent_task_id, dependencies_json, artifacts_json, criteria_json,
                   blocked_reason, created_at, updated_at, created_by_json, updated_by_json)
                 VALUES (?1, 'project-1', 'Title ' || ?1, '', ?2, 'medium', 'unscheduled', ?3, ?4,
                   '[]', '[]', '[]', '', '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z',
                   '{\"type\":\"user\"}', '{\"type\":\"agent\",\"id\":\"a-1\",\"label\":\"Coder\"}')",
                rusqlite::params![id, status, sort, parent],
            )
            .expect("insert task");
    }

    fn set(connection: &Connection, sql: &str) {
        connection.execute_batch(sql).expect("update tasks");
    }

    fn add_update(connection: &Connection, task: &str, n: usize) {
        connection
            .execute(
                "INSERT INTO agent_task_updates VALUES (?1, ?2, ?3, '{\"type\":\"user\"}', 'note', 'Did a thing', NULL, NULL)",
                rusqlite::params![
                    format!("task-update:{task}:{n:03}"),
                    task,
                    format!("2026-01-01T00:00:{:02}.{:03}Z", n / 1000, n % 1000)
                ],
            )
            .expect("insert update");
    }

    #[test]
    fn answers_a_plain_task_in_schema_key_order() {
        let connection = connection();
        insert(&connection, "task:a", None, "todo", 0);
        connection
            .execute(
                "INSERT INTO agent_task_updates VALUES ('task-update:1', 'task:a', '2026-01-01T00:00:00.000Z',
                   '{\"type\":\"user\"}', 'created', 'Title task:a', NULL, NULL)",
                [],
            )
            .expect("insert update");
        let answer = answer(&connection, "task:a").expect("answered");
        assert_eq!(
            serde_json::to_string(&answer).expect("encode"),
            concat!(
                r#"{"task":{"id":"task:a","projectId":"project-1","title":"Title task:a","description":"","#,
                r#""status":"todo","priority":"medium","phase":"unscheduled","sortIndex":0,"dependencies":[],"#,
                r#""artifacts":[],"criteria":[],"blockedReason":"","schedulingType":"unscheduled","#,
                r#""createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-02T00:00:00.000Z","#,
                r#""createdBy":{"type":"user"},"updatedBy":{"type":"agent","id":"a-1","label":"Coder"},"#,
                r#""updates":[{"id":"task-update:1","at":"2026-01-01T00:00:00.000Z","actor":{"type":"user"},"#,
                r#""kind":"created","message":"Title task:a"}]},"children":[],"dependencies":[]}"#
            )
        );
    }

    #[test]
    fn carries_children_dependencies_and_rollups() {
        let connection = connection();
        insert(&connection, "task:parent", None, "in_progress", 0);
        insert(&connection, "task:c2", Some("task:parent"), "done", 1);
        insert(&connection, "task:c1", Some("task:parent"), "todo", 0);
        insert(&connection, "task:dep", None, "done", 2);
        set(
            &connection,
            "UPDATE agent_tasks SET requires_confirmation = 1, team_id = 'team-1',
               artifacts_json = '[{\"label\":\"PR\",\"url\":\"https://x\"}]',
               criteria_json = '[{\"label\":\"Tests pass\",\"satisfied\":false}]', progress = 40
             WHERE task_id = 'task:parent';
             UPDATE agent_tasks SET needs_user = 1 WHERE task_id = 'task:c1';
             INSERT INTO agent_task_dependencies VALUES ('task:parent', 'task:dep');
             INSERT INTO agent_task_dependencies VALUES ('task:parent', 'task:gone');",
        );
        for n in 0..60 {
            add_update(&connection, "task:c1", n);
        }
        let answer = answer(&connection, "task:parent").expect("answered");
        let task = &answer["task"];
        let keys: Vec<&str> = task
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys[8..14],
            [
                "teamId",
                "requiresConfirmation",
                "rollup",
                "dependencies",
                "artifacts",
                "criteria"
            ]
        );
        assert_eq!(
            task["rollup"],
            json!({ "partsTotal": 2, "partsDone": 1, "needsDecision": true, "awaitingConfirmation": false })
        );
        assert_eq!(task["dependencies"], json!(["task:dep", "task:gone"]));
        assert_eq!(
            task["artifacts"],
            json!([{ "label": "PR", "url": "https://x" }])
        );
        let children = answer["children"].as_array().expect("children");
        assert_eq!(children[0]["id"], "task:c1");
        assert_eq!(children[1]["id"], "task:c2");
        let updates = children[0]["updates"].as_array().expect("updates");
        assert_eq!(updates.len(), UPDATE_LIMIT);
        assert_eq!(updates[0]["id"], "task-update:task:c1:010");
        let dependencies = answer["dependencies"].as_array().expect("dependencies");
        assert_eq!(dependencies.len(), 1);
        assert_eq!(dependencies[0]["id"], "task:dep");

        // The detail read carries the whole history.
        let full = super::answer(&connection, "task:c1").expect("answered");
        assert_eq!(full["task"]["updates"].as_array().map(Vec::len), Some(60));
    }

    #[test]
    fn a_confirmation_item_without_parts_reports_an_empty_rollup() {
        let connection = connection();
        insert(&connection, "task:item", None, "todo", 0);
        set(
            &connection,
            "UPDATE agent_tasks SET requires_confirmation = 1",
        );
        let answer = answer(&connection, "task:item").expect("answered");
        assert_eq!(
            answer["task"]["rollup"],
            json!({ "partsTotal": 0, "partsDone": 0, "needsDecision": false, "awaitingConfirmation": true })
        );
    }

    #[test]
    fn hands_back_what_node_would_rewrite_or_refuse() {
        let cases = [
            "UPDATE agent_tasks SET title = ' padded'",
            "UPDATE agent_tasks SET title = ''",
            "UPDATE agent_tasks SET status = 'backlog'",
            "UPDATE agent_tasks SET team_id = ''",
            "UPDATE agent_tasks SET progress = 101",
            "UPDATE agent_tasks SET progress = 2.5",
            "UPDATE agent_tasks SET sort_index = -1",
            "UPDATE agent_tasks SET artifacts_json = 'not json'",
            "UPDATE agent_tasks SET artifacts_json = '{}'",
            "UPDATE agent_tasks SET artifacts_json = '[{\"label\":\"\"}]'",
            "UPDATE agent_tasks SET artifacts_json = '[{\"label\":\"x\",\"extra\":1}]'",
            "UPDATE agent_tasks SET criteria_json = '[{\"label\":\"x\"}]'",
            "UPDATE agent_tasks SET created_by_json = '{\"type\":\"robot\"}'",
            "UPDATE agent_tasks SET created_by_json = '{\"type\":\"agent\",\"id\":null}'",
            "INSERT INTO agent_task_updates VALUES ('u', 'task:a', 'x', '{\"type\":\"user\"}', 'mystery', 'm', NULL, NULL)",
            "INSERT INTO agent_task_updates VALUES ('u', 'task:a', 'x', '{\"type\":\"user\"}', 'note', ' m', NULL, NULL)",
            "INSERT INTO agent_task_dependencies VALUES ('task:a', ' spaced')",
        ];
        for sql in cases {
            let connection = connection();
            insert(&connection, "task:a", None, "todo", 0);
            set(&connection, sql);
            assert!(answer(&connection, "task:a").is_none(), "{sql}");
        }
        let connection = connection();
        assert!(answer(&connection, "task:missing").is_none());
    }

    #[test]
    fn an_empty_json_column_is_nodes_fallback() {
        let connection = connection();
        insert(&connection, "task:a", None, "todo", 0);
        set(
            &connection,
            "UPDATE agent_tasks SET artifacts_json = '', created_by_json = ''",
        );
        let answer = answer(&connection, "task:a").expect("answered");
        assert_eq!(answer["task"]["artifacts"], json!([]));
        assert_eq!(answer["task"]["createdBy"], json!({ "type": "user" }));
    }
}
