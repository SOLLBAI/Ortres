//! The writes and the list subscription of `TaskService`
//! (apps/server/src/tasks/TaskService.ts), over the tables [`OwnedTables`] writes.
//!
//! Each write reads what it checks inside its one immediate transaction, so no other write can
//! come between a check and what it allows, and a refused or failed write leaves nothing.

use crate::methods::{HandBack, hand_back_because};
use crate::owned_tables::{Caller, OwnedTables, Written};
use crate::task_input::{
    Actor, AddUpdate, Assign, Claim, Confirm, Create, Delete, SetStatus, TaskWrite, Update,
};
use crate::task_row::{
    PartCounts, ReadError, TaskListInput, TaskRow, artifacts_from_json, count_parts,
    criteria_from_json, find_row, read_list, read_task,
};
use futures::{StreamExt, stream};
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_protocol::server::ChunkStream;
use rusqlite::{Connection, named_params, params};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::sync::Arc;

/// `MAX_TASK_DEPTH` in packages/contracts/src/tasks.ts.
const MAX_TASK_DEPTH: usize = 8;
pub const GONE: &str = "That task no longer exists.";
const OTHER_TEAM: &str = "That backlog item already belongs to another team.";
const PARTS_LEFT: &str = "Every part has to be done or cancelled first.";
const TOO_DEEP: &str = "That would nest the subtasks too deeply.";

/// A `TaskError`.
fn refusal(message: impl Into<String>, task_id: &str) -> Failure {
    Failure::Fail(json!({
        "_tag": "TaskError",
        "message": message.into(),
        "taskId": task_id,
    }))
}

/// Database failures and unreadable rows are defects, as `Effect.orDie` makes them.
fn die(error: impl std::fmt::Display) -> Failure {
    Failure::Die(error_defect("Error", &error.to_string()))
}

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        die(error)
    }
}

type Task = Written<Value>;

/// Runs one write for `caller`.
pub async fn write(
    tables: &OwnedTables,
    caller: Caller,
    write: TaskWrite,
) -> Result<Value, Failure> {
    tables
        .write(caller, die, move |connection| {
            run(connection, &write, &crate::owned_tables::now_iso())
        })
        .await
}

fn run(connection: &Connection, write: &TaskWrite, now: &str) -> Result<Task, Failure> {
    match write {
        TaskWrite::Create(input) => create(connection, input, now),
        TaskWrite::Update(input) => update(connection, input, now),
        TaskWrite::SetStatus(input) => set_status(connection, input, now),
        TaskWrite::Claim(input) => claim(connection, input, now),
        TaskWrite::Confirm(input) => confirm(connection, input, now),
        TaskWrite::Assign(input) => assign(connection, input, now),
        TaskWrite::AddUpdate(input) => add_update(connection, input, now),
        TaskWrite::Delete(input) => delete(connection, input),
    }
}

fn require_row(connection: &Connection, id: &str) -> Result<TaskRow, Failure> {
    find_row(connection, id)
        .map_err(die)?
        .ok_or_else(|| refusal(GONE, id))
}

/// `requireTask`, as a `TaskMutationResult`.
fn mutation(connection: &Connection, id: &str) -> Result<Value, Failure> {
    let task = read_task(connection, id, false)?.ok_or_else(|| refusal(GONE, id))?;
    Ok(json!({ "task": task }))
}

/// The result of a write that changed `id`, with the project to notify.
fn changed(connection: &Connection, id: &str) -> Result<Task, Failure> {
    let value = mutation(connection, id)?;
    let changed_project = value
        .pointer("/task/projectId")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(Written {
        value,
        changed_project,
    })
}

struct Entry<'a> {
    kind: &'a str,
    message: &'a str,
    actor: &'a Actor,
    status: Option<&'a str>,
    progress: Option<i64>,
}

/// `recordUpdate`.
fn record(connection: &Connection, id: &str, entry: Entry, now: &str) -> Result<(), Failure> {
    connection
        .prepare_cached(
            "INSERT INTO agent_task_updates (update_id, task_id, at, actor_json, kind, message, status, progress)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .and_then(|mut statement| {
            statement.execute(params![
                format!("task-update:{}", uuid::Uuid::new_v4()),
                id,
                now,
                entry.actor.json,
                entry.kind,
                entry.message,
                entry.status,
                entry.progress,
            ])
        })
        .map(|_| ())
        .map_err(die)
}

/// `depthBelow`.
fn depth_below(connection: &Connection, row: &TaskRow) -> Result<usize, Failure> {
    let mut depth = 0;
    let mut parent_id = row.parent_task_id.clone();
    let mut seen = HashSet::from([row.task_id.clone()]);
    while let Some(id) = parent_id.filter(|_| depth < MAX_TASK_DEPTH) {
        // A cycle would otherwise walk forever; stop so the caller refuses.
        let Some(parent) = find_row(connection, &id)
            .map_err(die)?
            .filter(|parent| seen.insert(parent.task_id.clone()))
        else {
            return Ok(MAX_TASK_DEPTH);
        };
        depth += 1;
        parent_id = parent.parent_task_id;
    }
    Ok(depth)
}

#[derive(Default)]
struct StatusContext<'a> {
    blocked_reason: Option<&'a str>,
    requires_confirmation: bool,
    confirmed: bool,
    parts: PartCounts,
}

/// `checkStatusEntry`.
fn check_status_entry(
    id: &str,
    status: &str,
    actor: &Actor,
    context: &StatusContext,
) -> Result<(), Failure> {
    // `MANUAL_STATUSES` is every status but this one.
    if actor.kind == "user" && status == "failed" {
        return Err(refusal(
            "Only the agent working the task can move it to failed.",
            id,
        ));
    }
    if status == "blocked" && context.blocked_reason.unwrap_or_default().is_empty() {
        return Err(refusal("A blocked task needs a reason.", id));
    }
    if status == "done" {
        if context.parts.done + context.parts.cancelled < context.parts.total {
            return Err(refusal(PARTS_LEFT, id));
        }
        if context.requires_confirmation && !context.confirmed {
            return Err(refusal(
                "This task is waiting for the user to confirm it.",
                id,
            ));
        }
    }
    Ok(())
}

/// The columns a status change writes.
struct StatusChange {
    blocked_reason: Option<String>,
    progress: Option<i64>,
    started_at: Option<String>,
    completed_at: Option<String>,
    confirmed_at: Option<String>,
}

/// `statusChangeFor`.
fn status_change(
    connection: &Connection,
    row: &TaskRow,
    status: &str,
    actor: &Actor,
    blocked_reason: Option<&str>,
    progress: Option<i64>,
    now: &str,
) -> Result<StatusChange, Failure> {
    let parts = if status == "done" {
        count_parts(connection, &row.task_id).map_err(die)?
    } else {
        PartCounts::default()
    };
    let blocked_reason = blocked_reason.or(row.blocked_reason.as_deref());
    check_status_entry(
        &row.task_id,
        status,
        actor,
        &StatusContext {
            blocked_reason,
            requires_confirmation: row.requires_confirmation == 1,
            confirmed: row.confirmed_at.is_some(),
            parts,
        },
    )?;
    let started = status == "in_progress" && row.started_at.is_none();
    let ended = matches!(status, "done" | "cancelled");
    let reopened = row.status == "done" && status != "done";
    Ok(StatusChange {
        blocked_reason: (status == "blocked")
            .then(|| blocked_reason.map(str::to_string))
            .flatten(),
        progress: if status == "done" {
            Some(100)
        } else {
            progress.or(row.progress)
        },
        started_at: if started {
            Some(now.to_string())
        } else {
            row.started_at.clone()
        },
        completed_at: ended.then(|| now.to_string()),
        // Leaving Done reopens the decision: the user has to confirm the finished work again.
        confirmed_at: row.confirmed_at.clone().filter(|_| !reopened),
    })
}

fn write_status(
    connection: &Connection,
    id: &str,
    status: &str,
    change: &StatusChange,
    actor: &Actor,
    now: &str,
) -> Result<(), Failure> {
    connection
        .execute(
            "UPDATE agent_tasks SET status = ?2, blocked_reason = ?3, progress = ?4,
               started_at = ?5, completed_at = ?6, confirmed_at = ?7,
               updated_at = ?8, updated_by_json = ?9
             WHERE task_id = ?1",
            params![
                id,
                status,
                change.blocked_reason,
                change.progress,
                change.started_at,
                change.completed_at,
                change.confirmed_at,
                now,
                actor.json,
            ],
        )
        .map(|_| ())
        .map_err(die)
}

fn set_status(connection: &Connection, input: &SetStatus, now: &str) -> Result<Task, Failure> {
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("user"));
    let row = require_row(connection, &input.id)?;
    let change = status_change(
        connection,
        &row,
        &input.status,
        &actor,
        input.blocked_reason.as_deref(),
        input.progress,
        now,
    )?;
    write_status(connection, &input.id, &input.status, &change, &actor, now)?;
    let message = format!("Status is now {}.", input.status.replace('_', " "));
    record(
        connection,
        &input.id,
        Entry {
            kind: "status",
            message: &message,
            actor: &actor,
            status: Some(&input.status),
            progress: input.progress,
        },
        now,
    )?;
    changed(connection, &input.id)
}

/// One team takes a backlog item; a second team cannot start on the same work.
fn claim(connection: &Connection, input: &Claim, now: &str) -> Result<Task, Failure> {
    let row = require_row(connection, &input.id)?;
    if row.parent_task_id.is_some() {
        return Err(refusal(
            "Only a backlog item can be claimed by a team.",
            &input.id,
        ));
    }
    if let Some(team_id) = &row.team_id {
        if *team_id == input.team_id {
            return mutation(connection, &input.id).map(Written::unchanged);
        }
        return Err(refusal(OTHER_TEAM, &input.id));
    }
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("user"));
    connection
        .execute(
            "UPDATE agent_tasks SET team_id = ?2, updated_at = ?3, updated_by_json = ?4
             WHERE task_id = ?1",
            params![input.id, input.team_id, now, actor.json],
        )
        .map_err(die)?;
    let message = format!("Claimed by team {}.", input.team_id);
    record(
        connection,
        &input.id,
        Entry {
            kind: "assignment",
            message: &message,
            actor: &actor,
            status: None,
            progress: None,
        },
        now,
    )?;
    changed(connection, &input.id)
}

/// The user closes a backlog item whose parts are done or cancelled, or which has no parts.
fn confirm(connection: &Connection, input: &Confirm, now: &str) -> Result<Task, Failure> {
    let row = require_row(connection, &input.id)?;
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("user"));
    if actor.kind == "agent" {
        return Err(refusal(
            "Only the user can confirm a backlog item.",
            &input.id,
        ));
    }
    if row.requires_confirmation != 1 {
        return Err(refusal(
            "This task does not wait for confirmation.",
            &input.id,
        ));
    }
    let parts = count_parts(connection, &input.id).map_err(die)?;
    if parts.done + parts.cancelled < parts.total {
        return Err(refusal(PARTS_LEFT, &input.id));
    }
    if row.status == "done" && row.confirmed_at.is_some() {
        return mutation(connection, &input.id).map(Written::unchanged);
    }
    connection
        .execute(
            "UPDATE agent_tasks SET status = 'done', confirmed_at = ?2, completed_at = ?2,
               progress = 100, updated_at = ?2, updated_by_json = ?3
             WHERE task_id = ?1",
            params![input.id, now, actor.json],
        )
        .map_err(die)?;
    record(
        connection,
        &input.id,
        Entry {
            kind: "status",
            message: "Confirmed and marked done.",
            actor: &actor,
            status: Some("done"),
            progress: None,
        },
        now,
    )?;
    changed(connection, &input.id)
}

fn add_dependencies(connection: &Connection, id: &str, ids: &[String]) -> Result<(), Failure> {
    for dependency_id in ids {
        connection
            .execute(
                "INSERT OR IGNORE INTO agent_task_dependencies (task_id, depends_on_task_id)
                 VALUES (?1, ?2)",
                [id, dependency_id],
            )
            .map_err(die)?;
    }
    Ok(())
}

fn create(connection: &Connection, input: &Create, now: &str) -> Result<Task, Failure> {
    let id = input
        .id
        .clone()
        .unwrap_or_else(|| format!("task:{}", uuid::Uuid::new_v4()));
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("user"));
    let status = input.status.as_deref().unwrap_or("todo");
    if let Some(parent_id) = &input.parent_task_id {
        let parent = find_row(connection, parent_id)
            .map_err(die)?
            .ok_or_else(|| refusal("That parent task no longer exists.", parent_id))?;
        if parent.project_id != input.project_id {
            return Err(refusal(
                "That parent task belongs to another project.",
                parent_id,
            ));
        }
        if depth_below(connection, &parent)? + 1 >= MAX_TASK_DEPTH {
            return Err(refusal(TOO_DEEP, parent_id));
        }
    }
    let requires_confirmation = input.requires_confirmation == Some(true);
    check_status_entry(
        &id,
        status,
        &actor,
        &StatusContext {
            requires_confirmation,
            ..StatusContext::default()
        },
    )?;
    let criteria = input
        .criteria
        .as_ref()
        .map_or("[]".into(), Value::to_string);
    connection
        .execute(
            "INSERT INTO agent_tasks (
               task_id, project_id, title, description, status, priority, phase, sort_index,
               parent_task_id, team_id, requires_confirmation, confirmed_at, needs_user,
               assigned_agent, thread_id, dependencies_json, artifacts_json, criteria_json,
               expected_output, blocked_reason, progress, due_at, scheduled_start, scheduled_end,
               timezone, scheduling_type, created_at, started_at, completed_at,
               updated_at, created_by_json, updated_by_json
             ) VALUES (
               :id, :project_id, :title, :description, :status, :priority, :phase, :sort_index,
               :parent_task_id, :team_id, :requires_confirmation, NULL, :needs_user,
               :assigned_agent, :thread_id, '[]', '[]', :criteria,
               :expected_output, '', :progress, :due_at, :scheduled_start, :scheduled_end,
               :timezone, :scheduling_type, :now, :started_at, :completed_at,
               :now, :actor, :actor
             )",
            named_params! {
                ":id": id,
                ":project_id": input.project_id,
                ":title": input.title,
                ":description": input.description.as_deref().unwrap_or_default(),
                ":status": status,
                ":priority": input.priority.as_deref().unwrap_or("medium"),
                ":phase": input.phase.as_deref().unwrap_or("unscheduled"),
                ":sort_index": input.sort_index.unwrap_or(0),
                ":parent_task_id": input.parent_task_id,
                ":team_id": input.team_id,
                ":requires_confirmation": i64::from(requires_confirmation),
                ":needs_user": i64::from(input.needs_user == Some(true)),
                ":assigned_agent": input.assigned_agent,
                ":thread_id": input.thread_id,
                ":criteria": criteria,
                ":expected_output": input.expected_output,
                ":progress": (status == "done").then_some(100),
                ":due_at": input.due_at,
                ":scheduled_start": input.scheduled_start,
                ":scheduled_end": input.scheduled_end,
                ":timezone": input.timezone,
                ":scheduling_type": input.scheduling_type.as_deref().unwrap_or("unscheduled"),
                ":now": now,
                ":started_at": (status == "in_progress").then_some(now),
                ":completed_at": matches!(status, "done" | "cancelled").then_some(now),
                ":actor": actor.json,
            },
        )
        .map_err(die)?;
    add_dependencies(
        connection,
        &id,
        input.dependencies.as_deref().unwrap_or_default(),
    )?;
    record(
        connection,
        &id,
        Entry {
            kind: "created",
            message: &input.title,
            actor: &actor,
            status: None,
            progress: None,
        },
        now,
    )?;
    changed(connection, &id)
}

fn objects(members: Vec<Map<String, Value>>) -> String {
    Value::Array(members.into_iter().map(Value::Object).collect()).to_string()
}

fn update(connection: &Connection, input: &Update, now: &str) -> Result<Task, Failure> {
    let id = input.id.as_str();
    let row = require_row(connection, id)?;
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("user"));
    // Ownership only moves through claim, so an edit cannot quietly take
    // work another team already started.
    if let (Some(Some(requested)), Some(owner)) = (&input.team_id, &row.team_id)
        && requested != owner
    {
        return Err(refusal(OTHER_TEAM, id));
    }
    let parent_task_id = input
        .parent_task_id
        .as_ref()
        .or(row.parent_task_id.as_ref());
    if let Some(parent_id) = parent_task_id {
        let parent = find_row(connection, parent_id)
            .map_err(die)?
            .ok_or_else(|| refusal("That parent task no longer exists.", id))?;
        if parent.parent_task_id.as_deref() == Some(id) {
            return Err(refusal("That would make the subtasks a loop.", id));
        }
        if depth_below(connection, &parent)? + 1 >= MAX_TASK_DEPTH {
            return Err(refusal(TOO_DEEP, id));
        }
    }
    fn kept<'a>(input: &'a Option<Option<String>>, stored: &'a Option<String>) -> Option<&'a str> {
        input.as_ref().unwrap_or(stored).as_deref()
    }
    let artifacts = objects(
        input
            .artifacts
            .clone()
            .unwrap_or_else(|| artifacts_from_json(&row.artifacts_json)),
    );
    let criteria = input.criteria.as_ref().map_or_else(
        || objects(criteria_from_json(&row.criteria_json)),
        Value::to_string,
    );
    connection
        .execute(
            "UPDATE agent_tasks SET
               title = :title, description = :description, priority = :priority, phase = :phase,
               sort_index = :sort_index, parent_task_id = :parent_task_id, team_id = :team_id,
               requires_confirmation = :requires_confirmation, needs_user = :needs_user,
               assigned_agent = :assigned_agent, thread_id = :thread_id,
               expected_output = :expected_output, due_at = :due_at,
               scheduled_start = :scheduled_start, scheduled_end = :scheduled_end,
               timezone = :timezone, scheduling_type = :scheduling_type,
               artifacts_json = :artifacts, criteria_json = :criteria,
               updated_at = :now, updated_by_json = :actor
             WHERE task_id = :id",
            named_params! {
                ":id": id,
                ":title": input.title.as_ref().unwrap_or(&row.title),
                ":description": input.description.as_ref().unwrap_or(&row.description),
                ":priority": input.priority.as_ref().unwrap_or(&row.priority),
                ":phase": input.phase.as_ref().unwrap_or(&row.phase),
                ":sort_index": input.sort_index.unwrap_or(row.sort_index),
                ":parent_task_id": parent_task_id,
                ":team_id": kept(&input.team_id, &row.team_id),
                ":requires_confirmation": input
                    .requires_confirmation
                    .map_or(row.requires_confirmation, i64::from),
                ":needs_user": input.needs_user.map_or(row.needs_user, i64::from),
                ":assigned_agent": kept(&input.assigned_agent, &row.assigned_agent),
                ":thread_id": input.thread_id.as_ref().or(row.thread_id.as_ref()),
                ":expected_output": kept(&input.expected_output, &row.expected_output),
                ":due_at": kept(&input.due_at, &row.due_at),
                ":scheduled_start": kept(&input.scheduled_start, &row.scheduled_start),
                ":scheduled_end": kept(&input.scheduled_end, &row.scheduled_end),
                ":timezone": kept(&input.timezone, &row.timezone),
                ":scheduling_type": input.scheduling_type.as_ref().unwrap_or(&row.scheduling_type),
                ":artifacts": artifacts,
                ":criteria": criteria,
                ":now": now,
                ":actor": actor.json,
            },
        )
        .map_err(die)?;
    if let Some(dependencies) = &input.dependencies {
        connection
            .execute(
                "DELETE FROM agent_task_dependencies WHERE task_id = ?1",
                [id],
            )
            .map_err(die)?;
        add_dependencies(connection, id, dependencies)?;
    }
    record(
        connection,
        id,
        Entry {
            kind: "note",
            message: "Task details updated.",
            actor: &actor,
            status: None,
            progress: None,
        },
        now,
    )?;
    changed(connection, id)
}

fn assign(connection: &Connection, input: &Assign, now: &str) -> Result<Task, Failure> {
    require_row(connection, &input.id)?;
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("user"));
    connection
        .execute(
            "UPDATE agent_tasks SET assigned_agent = ?2, updated_at = ?3, updated_by_json = ?4
             WHERE task_id = ?1",
            params![input.id, input.assigned_agent, now, actor.json],
        )
        .map_err(die)?;
    let message = match &input.assigned_agent {
        Some(agent) => format!("Assigned to {agent}."),
        None => "Task unassigned.".to_string(),
    };
    record(
        connection,
        &input.id,
        Entry {
            kind: "assignment",
            message: &message,
            actor: &actor,
            status: None,
            progress: None,
        },
        now,
    )?;
    changed(connection, &input.id)
}

fn add_update(connection: &Connection, input: &AddUpdate, now: &str) -> Result<Task, Failure> {
    let id = input.id.as_str();
    let row = require_row(connection, id)?;
    let actor = input.actor.clone().unwrap_or_else(|| Actor::of("agent"));
    let change = input
        .status
        .as_deref()
        .map(|status| {
            // A blocker's message doubles as its reason when none is stored yet.
            let reason = row
                .blocked_reason
                .as_deref()
                .filter(|reason| !reason.is_empty())
                .unwrap_or(&input.message);
            status_change(
                connection,
                &row,
                status,
                &actor,
                (status == "blocked").then_some(reason),
                input.progress,
                now,
            )
        })
        .transpose()?;
    if input.needs_user.is_some()
        || input.artifact.is_some()
        || input.progress.is_some()
        || change.is_some()
    {
        let artifacts = match &input.artifact {
            None => row.artifacts_json.clone(),
            Some(artifact) => {
                let mut artifacts = artifacts_from_json(&row.artifacts_json);
                artifacts.push(artifact.clone());
                objects(artifacts)
            }
        };
        connection
            .execute(
                "UPDATE agent_tasks SET needs_user = ?2, artifacts_json = ?3, progress = ?4,
                   updated_at = ?5, updated_by_json = ?6
                 WHERE task_id = ?1",
                params![
                    id,
                    input.needs_user.map_or(row.needs_user, i64::from),
                    artifacts,
                    input.progress.or(row.progress),
                    now,
                    actor.json,
                ],
            )
            .map_err(die)?;
    }
    if let (Some(status), Some(change)) = (&input.status, &change) {
        write_status(connection, id, status, change, &actor, now)?;
    }
    record(
        connection,
        id,
        Entry {
            kind: &input.kind,
            message: &input.message,
            actor: &actor,
            status: input.status.as_deref(),
            progress: input.progress,
        },
        now,
    )?;
    changed(connection, id)
}

fn delete(connection: &Connection, input: &Delete) -> Result<Task, Failure> {
    let row = require_row(connection, &input.id)?;
    let execute = |sql: &str, id: &str| connection.execute(sql, [id]).map_err(die);
    let remove = |id: &str| {
        execute("DELETE FROM agent_task_dependencies WHERE task_id = ?1", id)?;
        execute("DELETE FROM agent_task_updates WHERE task_id = ?1", id)?;
        execute("DELETE FROM agent_tasks WHERE task_id = ?1", id)
    };
    let removed = if input.cascade {
        // UNION, where Node has UNION ALL: links that form a loop would never end there.
        let subtree: Vec<String> = connection
            .prepare(
                "WITH RECURSIVE subtree(task_id) AS (
                   SELECT task_id FROM agent_tasks WHERE task_id = ?1
                   UNION
                   SELECT t.task_id FROM agent_tasks t JOIN subtree s ON t.parent_task_id = s.task_id
                 )
                 SELECT task_id FROM subtree",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([&input.id], |row| row.get(0))?
                    .collect()
            })
            .map_err(die)?;
        for id in &subtree {
            remove(id)?;
        }
        subtree.len()
    } else {
        // Without a cascade the children are reparented, not orphaned.
        connection
            .execute(
                "UPDATE agent_tasks SET parent_task_id = ?2 WHERE parent_task_id = ?1",
                params![input.id, row.parent_task_id],
            )
            .map_err(die)?;
        remove(&input.id)?;
        1
    };
    // Anything waiting on a removed task can no longer be blocked by it.
    execute(
        "DELETE FROM agent_task_dependencies WHERE depends_on_task_id = ?1",
        &input.id,
    )?;
    Ok(Written {
        value: json!({ "id": input.id, "removed": removed }),
        changed_project: Some(row.project_id),
    })
}

/// `list`, or `None` while the database cannot be read here.
async fn list(
    store: Arc<crate::db::Store>,
    input: TaskListInput,
) -> Result<Option<Value>, Failure> {
    tokio::task::spawn_blocking(move || {
        store
            .read(|connection| Some(read_list(connection, &input)))
            .transpose()
    })
    .await
    .map_err(die)?
    .map_err(Failure::from)
}

/// `subscribeList`: the list now and after each write to its project. It subscribes before the
/// first read, so a write during it is not lost. Handed to Node only before the first list.
pub fn subscribe_list(
    tables: Arc<OwnedTables>,
    store: Arc<crate::db::Store>,
    input: TaskListInput,
) -> ChunkStream {
    let changes = tables.subscribe();
    let first = (changes, true, false);
    stream::unfold(first, move |(mut changes, first, ended)| {
        let (tables, store, input) = (tables.clone(), store.clone(), input.clone());
        async move {
            if ended {
                return None;
            }
            let read = async {
                if first {
                    tables.ensure_owned(Caller::Client).await?;
                }
                list(store, input.clone()).await?.ok_or_else(|| {
                    if first {
                        hand_back_because(HandBack::Db)
                    } else {
                        die("The tasks could not be read.")
                    }
                })
            };
            if !first && !changes.next(&input.project_id).await {
                return None;
            }
            let chunk = read.await.map(|list| vec![list]);
            let failed = chunk.is_err();
            Some((chunk, (changes, false, failed)))
        }
    })
    .boxed()
}

/// `internal.tasks.streamChanges`: one `null` once subscribed, then one after each write to
/// `project_id`, for Node to read the list again.
pub fn stream_changes(tables: Arc<OwnedTables>, project_id: String) -> ChunkStream {
    enum Next {
        Owned,
        Change,
        End,
    }
    let changes = tables.subscribe();
    stream::unfold((changes, Next::Owned), move |(mut changes, next)| {
        let (tables, project_id) = (tables.clone(), project_id.clone());
        async move {
            let ready = match next {
                Next::Owned => tables.ensure_owned(Caller::Node).await,
                Next::Change if changes.next(&project_id).await => Ok(()),
                Next::Change | Next::End => return None,
            };
            let next = if ready.is_ok() {
                Next::Change
            } else {
                Next::End
            };
            Some((ready.map(|()| vec![Value::Null]), (changes, next)))
        }
    })
    .boxed()
}

#[cfg(test)]
#[path = "task_service_tests.rs"]
mod tests;
