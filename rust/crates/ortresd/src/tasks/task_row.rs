//! Reads tasks as `TaskService` (apps/server/src/tasks/TaskService.ts) does: `decodeRow`,
//! `decodeUpdateRow`, `requireTask`, `readRollupOf` and `readProjectPage`. `detail` is `task_detail`.
//!
//! Node decodes each row with the contracts `Task` schema and encodes the result with it, so
//! text is trimmed, unreadable list members are dropped, a broken JSON column falls back, and a
//! row the schema rejects is a defect. Objects here are built in the schema's key order.

use crate::task_rollup::{RollupSource, TaskRollup, build_task_rollups};
use ortres_shared::js_json;
use ortres_shared::js_text::js_trim;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params_from_iter};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// `TASK_LIST_UPDATE_LIMIT` in packages/contracts/src/tasks.ts.
pub const TASK_LIST_UPDATE_LIMIT: usize = 50;
/// `TASK_LIST_MAX_LIMIT` in packages/contracts/src/tasks.ts.
pub const TASK_LIST_MAX_LIMIT: usize = 500;
pub const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;
pub const STATUSES: &[&str] = &[
    "todo",
    "in_progress",
    "in_review",
    "blocked",
    "done",
    "cancelled",
    "failed",
];
pub const PRIORITIES: &[&str] = &["critical", "high", "medium", "low"];
pub const PHASES: &[&str] = &[
    "planning",
    "implementation",
    "testing",
    "review",
    "completion",
    "unscheduled",
];
pub const SCHEDULING_TYPES: &[&str] = &["unscheduled", "fixed_window", "all_day"];
pub const UPDATE_KINDS: &[&str] = &[
    "created",
    "status",
    "assignment",
    "progress",
    "note",
    "artifact",
    "blocker",
];
pub const ACTOR_TYPES: &[&str] = &["user", "agent", "system"];

/// Why a read has no answer: Node dies on both.
#[derive(Debug)]
pub enum ReadError {
    Sql(rusqlite::Error),
    /// The stored value at this key is not what the schema allows.
    Row(&'static str),
}

impl From<rusqlite::Error> for ReadError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sql(error) => error.fmt(f),
            Self::Row(key) => {
                write!(
                    f,
                    "The stored task does not match its schema at [\"{key}\"]"
                )
            }
        }
    }
}

/// `TaskRow`.
#[derive(Clone, Debug)]
pub struct TaskRow {
    pub task_id: String,
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub status: String,
    pub priority: String,
    pub phase: String,
    pub sort_index: i64,
    pub parent_task_id: Option<String>,
    pub team_id: Option<String>,
    pub requires_confirmation: i64,
    pub confirmed_at: Option<String>,
    pub needs_user: i64,
    pub assigned_agent: Option<String>,
    pub thread_id: Option<String>,
    pub artifacts_json: String,
    pub criteria_json: String,
    pub expected_output: Option<String>,
    pub blocked_reason: Option<String>,
    pub progress: Option<i64>,
    pub due_at: Option<String>,
    pub scheduled_start: Option<String>,
    pub scheduled_end: Option<String>,
    pub timezone: Option<String>,
    pub scheduling_type: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub updated_at: String,
    pub created_by_json: String,
    pub updated_by_json: String,
}

impl TaskRow {
    fn read(row: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            task_id: row.get("task_id")?,
            project_id: row.get("project_id")?,
            title: row.get("title")?,
            description: row.get("description")?,
            status: row.get("status")?,
            priority: row.get("priority")?,
            phase: row.get("phase")?,
            sort_index: row.get("sort_index")?,
            parent_task_id: row.get("parent_task_id")?,
            team_id: row.get("team_id")?,
            requires_confirmation: row.get("requires_confirmation")?,
            confirmed_at: row.get("confirmed_at")?,
            needs_user: row.get("needs_user")?,
            assigned_agent: row.get("assigned_agent")?,
            thread_id: row.get("thread_id")?,
            artifacts_json: row.get("artifacts_json")?,
            criteria_json: row.get("criteria_json")?,
            expected_output: row.get("expected_output")?,
            blocked_reason: row.get("blocked_reason")?,
            progress: row.get("progress")?,
            due_at: row.get("due_at")?,
            scheduled_start: row.get("scheduled_start")?,
            scheduled_end: row.get("scheduled_end")?,
            timezone: row.get("timezone")?,
            scheduling_type: row.get("scheduling_type")?,
            created_at: row.get("created_at")?,
            started_at: row.get("started_at")?,
            completed_at: row.get("completed_at")?,
            updated_at: row.get("updated_at")?,
            created_by_json: row.get("created_by_json")?,
            updated_by_json: row.get("updated_by_json")?,
        })
    }
}

/// `findRow`.
pub fn find_row(connection: &Connection, id: &str) -> rusqlite::Result<Option<TaskRow>> {
    connection
        .prepare_cached("SELECT * FROM agent_tasks WHERE task_id = ?1")?
        .query_row([id], TaskRow::read)
        .optional()
}

/// A `TrimmedNonEmptyString` as it decodes; `None` when blank.
fn trimmed(text: &str) -> Option<Value> {
    let text = js_trim(text);
    (!text.is_empty()).then(|| Value::String(text.to_string()))
}

fn literal(text: &str, allowed: &[&str]) -> Option<Value> {
    allowed.contains(&text).then(|| Value::String(text.into()))
}

/// The members of `object` a loose `Struct` of strings keeps: `label`-like required keys and
/// optional ones, in schema order. `None` when one has another type.
fn string_fields(
    object: &Map<String, Value>,
    required: &str,
    optional: &[&str],
) -> Option<Map<String, Value>> {
    let mut fields = Map::new();
    fields.insert(
        required.into(),
        Value::String(object.get(required)?.as_str()?.into()),
    );
    for key in optional {
        if let Some(value) = object.get(*key) {
            fields.insert((*key).into(), Value::String(value.as_str()?.into()));
        }
    }
    Some(fields)
}

/// `fromJson(decodeActorJson, raw, UserActor)`.
fn actor_from_json(raw: &str) -> Map<String, Value> {
    let read = || {
        let parsed = js_json::parse(raw)?;
        let fields = string_fields(parsed.as_object()?, "type", &["id", "label"])?;
        literal(fields.get("type")?.as_str()?, ACTOR_TYPES)?;
        Some(fields)
    };
    read().unwrap_or_else(|| {
        let mut user = Map::new();
        user.insert("type".into(), json!("user"));
        user
    })
}

/// Trims every string member, as the strict schema does; `None` when one is blank.
fn trim_members(fields: Map<String, Value>) -> Option<Value> {
    fields
        .into_iter()
        .map(|(key, value)| {
            let value = match &value {
                Value::String(text) => trimmed(text)?,
                _ => value,
            };
            Some((key, value))
        })
        .collect::<Option<Map<_, _>>>()
        .map(Value::Object)
}

fn actor(raw: &str) -> Option<Value> {
    trim_members(actor_from_json(raw))
}

fn list_from_json(
    raw: &str,
    element: impl Fn(&Map<String, Value>) -> Option<Map<String, Value>>,
) -> Vec<Map<String, Value>> {
    let read = || {
        let parsed = js_json::parse(raw)?;
        parsed
            .as_array()?
            .iter()
            .map(|value| element(value.as_object()?))
            .collect::<Option<Vec<_>>>()
    };
    read().unwrap_or_default()
}

/// `fromJson(decodeArtifactsJson, raw, [])`.
pub fn artifacts_from_json(raw: &str) -> Vec<Map<String, Value>> {
    list_from_json(raw, |object| {
        string_fields(object, "label", &["path", "url"])
    })
}

/// `fromJson(decodeCriteriaJson, raw, [])`.
pub fn criteria_from_json(raw: &str) -> Vec<Map<String, Value>> {
    list_from_json(raw, |object| {
        let mut fields = string_fields(object, "label", &[])?;
        fields.insert(
            "satisfied".into(),
            Value::Bool(object.get("satisfied")?.as_bool()?),
        );
        Some(fields)
    })
}

/// `ForwardCompatibleArray`: members the strict schema rejects are dropped.
fn readable(members: Vec<Map<String, Value>>) -> Value {
    Value::Array(members.into_iter().filter_map(trim_members).collect())
}

/// `decodeUpdateRow` and then the `TaskUpdate` schema; `None` when the task's list drops it.
fn update_json(row: &Row) -> Result<Option<Value>, ReadError> {
    let id: String = row.get("update_id")?;
    let at: String = row.get("at")?;
    let kind: String = row.get("kind")?;
    let message: String = row.get("message")?;
    let status: Option<String> = row.get("status")?;
    // `TaskId.make` throws on a blank id.
    let id = trimmed(&id).ok_or(ReadError::Row("updates"))?;
    let progress = match row.get::<_, Sql>("progress")? {
        Sql::Null => Ok(None),
        Sql::Integer(progress) if progress.abs() <= MAX_SAFE_INTEGER => Ok(Some(progress)),
        _ => Err(()),
    };
    let mut update = Map::new();
    update.insert("id".into(), id);
    update.insert("at".into(), Value::String(at));
    let Ok(progress) = progress else {
        update.insert("actor".into(), json!({ "type": "user" }));
        update.insert("kind".into(), json!("note"));
        return Ok(trimmed(&message).map(|message| {
            update.insert("message".into(), message);
            Value::Object(update)
        }));
    };
    let actor = actor(&row.get::<_, String>("actor_json")?);
    let read = || {
        update.insert("actor".into(), actor?);
        update.insert("kind".into(), literal(&kind, UPDATE_KINDS)?);
        update.insert("message".into(), trimmed(&message)?);
        if let Some(status) = status {
            update.insert("status".into(), literal(&status, STATUSES)?);
        }
        if let Some(progress) = progress {
            if !(0..=100).contains(&progress) {
                return None;
            }
            update.insert("progress".into(), json!(progress));
        }
        Some(Value::Object(update))
    };
    Ok(read())
}

/// `decodeRow` and the `Task` encoding.
fn task_json(
    row: &TaskRow,
    dependencies: &[String],
    updates: Vec<Value>,
    rollup: Option<Value>,
) -> Result<Value, ReadError> {
    let mut task = Map::new();
    let mut put = |key: &'static str, value: Option<Value>| {
        let value = value.ok_or(ReadError::Row(key))?;
        task.insert(key.into(), value);
        Ok::<_, ReadError>(())
    };
    let plain = |text: &str| Some(Value::String(text.into()));
    put("id", trimmed(&row.task_id))?;
    put("projectId", trimmed(&row.project_id))?;
    put("title", trimmed(&row.title))?;
    put("description", plain(&row.description))?;
    put("status", literal(&row.status, STATUSES))?;
    put("priority", literal(&row.priority, PRIORITIES))?;
    put("phase", literal(&row.phase, PHASES))?;
    put(
        "sortIndex",
        (0..=MAX_SAFE_INTEGER)
            .contains(&row.sort_index)
            .then(|| json!(row.sort_index)),
    )?;
    if let Some(parent) = &row.parent_task_id {
        put("parentTaskId", trimmed(parent))?;
    }
    if let Some(team) = &row.team_id {
        put("teamId", trimmed(team))?;
    }
    if row.requires_confirmation != 0 {
        put("requiresConfirmation", Some(Value::Bool(true)))?;
    }
    if let Some(confirmed_at) = &row.confirmed_at {
        put("confirmedAt", plain(confirmed_at))?;
    }
    if row.needs_user != 0 {
        put("needsUser", Some(Value::Bool(true)))?;
    }
    if rollup.is_some() {
        put("rollup", rollup)?;
    }
    if let Some(agent) = &row.assigned_agent {
        put("assignedAgent", trimmed(agent))?;
    }
    if let Some(thread) = &row.thread_id {
        put("threadId", trimmed(thread))?;
    }
    // `TaskId.make` throws on a blank id before the list could drop it.
    put(
        "dependencies",
        dependencies
            .iter()
            .map(|id| trimmed(id))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
    )?;
    put(
        "artifacts",
        Some(readable(artifacts_from_json(&row.artifacts_json))),
    )?;
    put(
        "criteria",
        Some(readable(criteria_from_json(&row.criteria_json))),
    )?;
    if let Some(expected) = &row.expected_output {
        put("expectedOutput", trimmed(expected))?;
    }
    if let Some(reason) = &row.blocked_reason {
        put("blockedReason", plain(reason))?;
    }
    if let Some(progress) = row.progress {
        put(
            "progress",
            (0..=100).contains(&progress).then(|| json!(progress)),
        )?;
    }
    if let Some(due_at) = &row.due_at {
        put("dueAt", plain(due_at))?;
    }
    if let Some(start) = &row.scheduled_start {
        put("scheduledStart", plain(start))?;
    }
    if let Some(end) = &row.scheduled_end {
        put("scheduledEnd", plain(end))?;
    }
    if let Some(timezone) = &row.timezone {
        put("timezone", trimmed(timezone))?;
    }
    put(
        "schedulingType",
        literal(&row.scheduling_type, SCHEDULING_TYPES),
    )?;
    put("createdAt", plain(&row.created_at))?;
    if let Some(started_at) = &row.started_at {
        put("startedAt", plain(started_at))?;
    }
    if let Some(completed_at) = &row.completed_at {
        put("completedAt", plain(completed_at))?;
    }
    put("updatedAt", plain(&row.updated_at))?;
    put("createdBy", actor(&row.created_by_json))?;
    put("updatedBy", actor(&row.updated_by_json))?;
    put("updates", Some(Value::Array(updates)))?;
    Ok(Value::Object(task))
}

/// What `readRollupOf` reports, `partsCancelled` included.
#[derive(Clone, Copy, Debug, Default)]
pub struct PartCounts {
    pub total: i64,
    pub done: i64,
    pub cancelled: i64,
    needs: i64,
}

/// `readRollupOf`'s counts. A task without parts counts none.
pub fn count_parts(connection: &Connection, id: &str) -> rusqlite::Result<PartCounts> {
    connection
        .prepare_cached(
            "SELECT
               COUNT(*) AS total,
               COALESCE(SUM(CASE WHEN status = 'done' THEN 1 ELSE 0 END), 0) AS done,
               COALESCE(SUM(CASE WHEN status = 'cancelled' THEN 1 ELSE 0 END), 0) AS cancelled,
               COALESCE(SUM(CASE WHEN needs_user = 1 AND status NOT IN ('done', 'cancelled', 'failed')
                 THEN 1 ELSE 0 END), 0) AS needs
             FROM agent_tasks WHERE parent_task_id = ?1",
        )?
        .query_row([id], |row| {
            Ok(PartCounts {
                total: row.get(0)?,
                done: row.get(1)?,
                cancelled: row.get(2)?,
                needs: row.get(3)?,
            })
        })
}

fn rollup_of(row: &TaskRow, parts: PartCounts) -> Option<Value> {
    if parts.total == 0 && row.requires_confirmation != 1 {
        return None;
    }
    let awaiting = row.requires_confirmation == 1
        && row.confirmed_at.is_none()
        && row.status != "done"
        && row.status != "cancelled";
    Some(json!({
        "partsTotal": parts.total,
        "partsDone": parts.done,
        "needsDecision": parts.needs > 0,
        "awaitingConfirmation": awaiting && parts.done + parts.cancelled == parts.total,
    }))
}

fn dependency_ids(connection: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare_cached(
            "SELECT depends_on_task_id FROM agent_task_dependencies WHERE task_id = ?1",
        )?
        .query_map([id], |row| row.get(0))?
        .collect()
}

/// `requireTask`: the task as a write returns it, or `None` when it does not exist.
/// `full_history` carries every update; otherwise the newest `TASK_LIST_UPDATE_LIMIT`.
pub fn read_task(
    connection: &Connection,
    id: &str,
    full_history: bool,
) -> Result<Option<Value>, ReadError> {
    let Some(row) = find_row(connection, id)? else {
        return Ok(None);
    };
    let dependencies = dependency_ids(connection, id)?;
    let mut statement = connection.prepare_cached(
        "SELECT * FROM agent_task_updates WHERE task_id = ?1 ORDER BY at ASC, rowid ASC",
    )?;
    let mut rows = statement.query([id])?;
    let mut updates = Vec::new();
    while let Some(row) = rows.next()? {
        updates.push(update_json(row)?);
    }
    // Counted before unreadable updates drop out, as Node slices its rows.
    if !full_history && updates.len() > TASK_LIST_UPDATE_LIMIT {
        updates.drain(..updates.len() - TASK_LIST_UPDATE_LIMIT);
    }
    let rollup = rollup_of(&row, count_parts(connection, id)?);
    let updates = updates.into_iter().flatten().collect();
    task_json(&row, &dependencies, updates, rollup).map(Some)
}

/// `TaskListInput`, already valid.
#[derive(Clone, Debug, Default)]
pub struct TaskListInput {
    pub project_id: String,
    pub assigned_agent: Option<String>,
    pub statuses: Vec<String>,
    pub parent_task_id: Option<String>,
    pub team_id: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub updates_per_task: Option<usize>,
}

/// `decodeCursor`: the last page's position, or `None` for text that is not one.
fn decode_cursor(cursor: &str) -> Option<(f64, String, String)> {
    let parsed: Value = serde_json::from_str(cursor).ok()?;
    Some((
        parsed.get(0)?.as_f64()?,
        parsed.get(1)?.as_str()?.to_string(),
        parsed.get(2)?.as_str()?.to_string(),
    ))
}

fn encode_cursor(row: &TaskRow) -> String {
    json!([row.sort_index, row.created_at, row.task_id]).to_string()
}

/// `list` over `readProjectPage`: a `TaskListResult`.
pub fn read_list(connection: &Connection, input: &TaskListInput) -> Result<Value, ReadError> {
    let limit = input
        .limit
        .unwrap_or(TASK_LIST_MAX_LIMIT)
        .min(TASK_LIST_MAX_LIMIT);
    let updates_per_task = input
        .updates_per_task
        .unwrap_or(TASK_LIST_UPDATE_LIMIT)
        .min(TASK_LIST_UPDATE_LIMIT);
    let mut sql = String::from("SELECT * FROM agent_tasks WHERE project_id = ?");
    let mut parameters = vec![Sql::Text(input.project_id.clone())];
    for (column, value) in [
        ("assigned_agent", &input.assigned_agent),
        ("parent_task_id", &input.parent_task_id),
        ("team_id", &input.team_id),
    ] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND {column} = ?"));
            parameters.push(Sql::Text(value.clone()));
        }
    }
    if !input.statuses.is_empty() {
        let marks = vec!["?"; input.statuses.len()].join(", ");
        sql.push_str(&format!(" AND status IN ({marks})"));
        parameters.extend(input.statuses.iter().cloned().map(Sql::Text));
    }
    if let Some((sort_index, created_at, task_id)) = input.cursor.as_deref().and_then(decode_cursor)
    {
        sql.push_str(
            " AND (sort_index > ? OR (sort_index = ? AND (created_at > ? OR (created_at = ? AND task_id > ?))))",
        );
        parameters.extend([
            Sql::Real(sort_index),
            Sql::Real(sort_index),
            Sql::Text(created_at.clone()),
            Sql::Text(created_at),
            Sql::Text(task_id),
        ]);
    }
    sql.push_str(" ORDER BY sort_index ASC, created_at ASC, task_id ASC LIMIT ?");
    parameters.push(Sql::Integer(limit as i64 + 1));
    let mut rows: Vec<TaskRow> = connection
        .prepare_cached(&sql)?
        .query_map(params_from_iter(parameters), TaskRow::read)?
        .collect::<rusqlite::Result<_>>()?;
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    if rows.is_empty() {
        return Ok(json!({ "tasks": [] }));
    }
    let next_cursor = has_more.then(|| rows.last().map(encode_cursor)).flatten();

    let mut dependencies: HashMap<String, Vec<String>> = HashMap::new();
    let mut statement = connection.prepare_cached(
        "SELECT d.task_id AS task_id, d.depends_on_task_id AS depends_on_task_id
         FROM agent_task_dependencies d
         JOIN agent_tasks t ON t.task_id = d.task_id
         WHERE t.project_id = ?1",
    )?;
    let mut dependency_rows = statement.query([&input.project_id])?;
    while let Some(row) = dependency_rows.next()? {
        dependencies
            .entry(row.get(0)?)
            .or_default()
            .push(row.get(1)?);
    }

    let mut updates: HashMap<String, Vec<Value>> = HashMap::new();
    if updates_per_task > 0 {
        let mut statement = connection.prepare_cached(
            "SELECT * FROM (
               SELECT u.*, u.rowid AS rid,
                      ROW_NUMBER() OVER (PARTITION BY u.task_id ORDER BY u.at DESC, u.rowid DESC) AS rn
               FROM agent_task_updates u
               JOIN agent_tasks t ON t.task_id = u.task_id
               WHERE t.project_id = ?1
             ) WHERE rn <= ?2
             ORDER BY at ASC, rid ASC",
        )?;
        let mut update_rows =
            statement.query(rusqlite::params![input.project_id, updates_per_task as i64])?;
        while let Some(row) = update_rows.next()? {
            if let Some(update) = update_json(row)? {
                updates.entry(row.get("task_id")?).or_default().push(update);
            }
        }
    }

    let sources: Vec<RollupSource> = connection
        .prepare_cached(
            "SELECT task_id, parent_task_id, status, needs_user, requires_confirmation, confirmed_at
             FROM agent_tasks WHERE project_id = ?1",
        )?
        .query_map([&input.project_id], |row| {
            Ok(RollupSource {
                id: row.get(0)?,
                parent_task_id: row.get(1)?,
                status: row.get(2)?,
                needs_user: (row.get::<_, i64>(3)? != 0).then_some(true),
                requires_confirmation: (row.get::<_, i64>(4)? != 0).then_some(true),
                confirmed_at: row.get(5)?,
                rollup: None,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let rollups = build_task_rollups(&sources);

    let tasks = rows
        .iter()
        .map(|row| {
            task_json(
                row,
                dependencies
                    .get(&row.task_id)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                updates.remove(&row.task_id).unwrap_or_default(),
                rollups.get(&row.task_id).map(rollup_json),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut result = Map::new();
    result.insert("tasks".into(), Value::Array(tasks));
    if let Some(next_cursor) = next_cursor {
        result.insert("nextCursor".into(), Value::String(next_cursor));
    }
    Ok(Value::Object(result))
}

fn rollup_json(rollup: &TaskRollup) -> Value {
    json!({
        "partsTotal": rollup.parts_total,
        "partsDone": rollup.parts_done,
        "needsDecision": rollup.needs_decision,
        "awaitingConfirmation": rollup.awaiting_confirmation,
    })
}
