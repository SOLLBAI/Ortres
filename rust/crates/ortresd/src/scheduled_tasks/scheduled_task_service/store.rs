//! The statements of `ScheduledTaskService.ts` on `scheduled_tasks`.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Params, params};
use serde_json::{Map, Value, json};

use super::types::{
    ScheduledTask, ScheduledTaskError, WebhookEndpoint, scheduled_task_thread_mode,
};
use crate::scheduled_tasks::schedule::ScheduledTaskSchedule;

pub const WEBHOOK_ROUTE_PREFIX: &str = "/api/hooks";

const SELECT_ROWS: &str = "SELECT
        task_id,
        title,
        prompt,
        enabled,
        schedule_json,
        project_id,
        thread_id,
        thread_mode,
        workspace_strategy_json,
        model_selection_json,
        runtime_mode,
        interaction_mode,
        created_by,
        creation_source,
        created_at,
        updated_at,
        next_run_at,
        last_run_at,
        last_run_status,
        last_run_error,
        run_count,
        webhook_token,
        webhook_secret
      FROM scheduled_tasks";

/// One row as it is stored. The webhook credentials stay out of the other cells, so that nothing
/// that prints a row can show them.
pub struct Row {
    cells: Map<String, Value>,
    pub webhook_token: Option<String>,
    pub webhook_secret: Option<String>,
}

impl Row {
    pub(super) fn text(&self, column: &str) -> Option<&str> {
        self.cells.get(column)?.as_str()
    }

    pub fn task_id(&self) -> &str {
        self.text("task_id").unwrap_or_default()
    }

    pub fn is_running(&self) -> bool {
        self.text("last_run_status") == Some("running")
    }
}

fn cell(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => Value::from(number),
        ValueRef::Real(number) => Value::from(number),
        ValueRef::Text(text) => std::str::from_utf8(text).map_or(Value::Null, Value::from),
        // No column of the table holds a blob; one that does fails the row's decode.
        ValueRef::Blob(_) => Value::Array(Vec::new()),
    }
}

fn rows(connection: &Connection, sql: &str, params: impl Params) -> rusqlite::Result<Vec<Row>> {
    let mut statement = connection.prepare(sql)?;
    let columns: Vec<String> = statement
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut read = statement.query(params)?;
    let mut all = Vec::new();
    while let Some(row) = read.next()? {
        let mut cells = Map::new();
        let mut webhook_token = None;
        let mut webhook_secret = None;
        for (index, column) in columns.iter().enumerate() {
            let value = cell(row.get_ref(index)?);
            match column.as_str() {
                "webhook_token" => webhook_token = value.as_str().map(str::to_owned),
                "webhook_secret" => webhook_secret = value.as_str().map(str::to_owned),
                _ => {
                    cells.insert(column.clone(), value);
                }
            }
        }
        all.push(Row {
            cells,
            webhook_token,
            webhook_secret,
        });
    }
    Ok(all)
}

pub fn select_all_rows(connection: &Connection) -> rusqlite::Result<Vec<Row>> {
    // Not updated_at: toggles, runs and edits rewrite it, and clients render this order as-is, so
    // rows would move under the pointer.
    rows(
        connection,
        &format!("{SELECT_ROWS} ORDER BY created_at DESC, task_id ASC"),
        [],
    )
}

pub fn get_rows(connection: &Connection, id: &str) -> rusqlite::Result<Vec<Row>> {
    rows(
        connection,
        &format!("{SELECT_ROWS} WHERE task_id = ?1"),
        params![id],
    )
}

pub fn due_rows(connection: &Connection, now_iso: &str) -> rusqlite::Result<Vec<Row>> {
    rows(
        connection,
        &format!(
            "{SELECT_ROWS}
    WHERE enabled = 1 AND next_run_at IS NOT NULL
      AND next_run_at <= ?1 AND last_run_status <> 'running'
    ORDER BY next_run_at ASC, task_id ASC"
        ),
        params![now_iso],
    )
}

/// `encodeURIComponent`.
fn encode_uri_component(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `webhookEndpoint`.
fn webhook_endpoint(row: &Row, relay_hook_base_url: Option<&str>) -> Option<WebhookEndpoint> {
    let token = row.webhook_token.as_deref()?;
    let id = encode_uri_component(row.task_id());
    Some(WebhookEndpoint {
        path: format!("{WEBHOOK_ROUTE_PREFIX}/{id}/{token}"),
        url: relay_hook_base_url.map(|base| format!("{base}/{id}/{token}")),
        has_secret: row.webhook_secret.is_some(),
    })
}

fn decode(row: &Row, relay_hook_base_url: Option<&str>) -> Option<ScheduledTask> {
    let parsed = |column: &str| serde_json::from_str::<Value>(row.text(column)?).ok();
    let column = |name: &str| row.cells.get(name).cloned();
    let schedule = parsed("schedule_json")?;
    let task = json!({
        "id": column("task_id")?,
        "title": column("title")?,
        "prompt": column("prompt")?,
        "enabled": row.cells.get("enabled")?.as_i64() == Some(1),
        "schedule": schedule,
        "projectId": column("project_id")?,
        "threadId": column("thread_id")?,
        "threadMode": column("thread_mode")?,
        "workspaceStrategy": parsed("workspace_strategy_json")?,
        "modelSelection": parsed("model_selection_json")?,
        "runtimeMode": column("runtime_mode")?,
        "interactionMode": column("interaction_mode")?,
        "createdBy": column("created_by")?,
        "creationSource": column("creation_source")?,
        "createdAt": column("created_at")?,
        "updatedAt": column("updated_at")?,
        "nextRunAt": column("next_run_at")?,
        "lastRunAt": column("last_run_at")?,
        "lastRunStatus": column("last_run_status")?,
        "lastRunError": column("last_run_error")?,
        "runCount": column("run_count")?,
    });
    let mut decoded = ScheduledTask::from_value(&task)?;
    if matches!(decoded.schedule, ScheduledTaskSchedule::Webhook { .. }) {
        decoded.webhook = webhook_endpoint(row, relay_hook_base_url);
    }
    Some(decoded)
}

/// `decodeRow`.
pub fn decode_row(
    row: &Row,
    relay_hook_base_url: Option<&str>,
) -> Result<ScheduledTask, ScheduledTaskError> {
    decode(row, relay_hook_base_url).ok_or_else(|| {
        let error = ScheduledTaskError::new("Could not decode schedule task row.");
        match row.task_id().trim() {
            "" => error,
            id => error.task(id),
        }
    })
}

/// The webhook columns a save writes.
pub struct WebhookColumns {
    pub token: Option<String>,
    pub secret: Option<String>,
    pub secret_changed: bool,
}

/// `saveTask`'s statement. `false`: the row it had to find is gone.
pub fn save_task(
    connection: &Connection,
    task: &ScheduledTask,
    require_existing: bool,
    kept_schedule: Option<&ScheduledTaskSchedule>,
    unbound_thread_id: Option<&str>,
    webhook: &WebhookColumns,
) -> Result<bool, String> {
    let json = |value: serde_json::Result<String>| value.map_err(|error| error.to_string());
    let kept_json = kept_schedule
        .map(|schedule| json(serde_json::to_string(schedule)))
        .transpose()?;
    let mut statement = connection
        .prepare(SAVE_TASK)
        .map_err(|error| error.to_string())?;
    let mut saved = statement
        .query(params![
            task.id,
            task.title,
            task.prompt,
            i64::from(task.enabled),
            json(serde_json::to_string(&task.schedule))?,
            task.project_id,
            task.thread_id,
            scheduled_task_thread_mode(task).as_str(),
            json(serde_json::to_string(&task.workspace_strategy))?,
            json(serde_json::to_string(&task.model_selection))?,
            task.runtime_mode.as_str(),
            task.interaction_mode.as_str(),
            task.created_by,
            task.creation_source,
            task.created_at,
            task.updated_at,
            task.next_run_at,
            task.last_run_at,
            task.last_run_status.as_str(),
            task.last_run_error,
            task.run_count,
            webhook.token,
            webhook.secret,
            i64::from(!require_existing),
            unbound_thread_id,
            i64::from(kept_schedule.is_some()),
            kept_json,
            i64::from(webhook.secret_changed),
        ])
        .map_err(|error| error.to_string())?;
    let mut found = false;
    while saved.next().map_err(|error| error.to_string())?.is_some() {
        found = true;
    }
    Ok(found)
}

const SAVE_TASK: &str = "INSERT INTO scheduled_tasks (
          task_id,
          title,
          prompt,
          enabled,
          schedule_json,
          project_id,
          thread_id,
          thread_mode,
          workspace_strategy_json,
          model_selection_json,
          runtime_mode,
          interaction_mode,
          created_by,
          creation_source,
          created_at,
          updated_at,
          next_run_at,
          last_run_at,
          last_run_status,
          last_run_error,
          run_count,
          webhook_token,
          webhook_secret
        )
        SELECT
          ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
          ?20, ?21, ?22, ?23
        WHERE ?24 = 1
           OR EXISTS (SELECT 1 FROM scheduled_tasks WHERE task_id = ?1)
        ON CONFLICT (task_id)
        DO UPDATE SET
          title = excluded.title,
          prompt = excluded.prompt,
          enabled = excluded.enabled,
          schedule_json = excluded.schedule_json,
          project_id = excluded.project_id,
          -- A first run may bind the thread while this save is in flight, so a save
          -- without a thread keeps any thread but the one it unbinds.
          thread_id = CASE
            WHEN excluded.thread_mode = 'new_thread' THEN NULL
            WHEN excluded.project_id != scheduled_tasks.project_id THEN excluded.thread_id
            ELSE COALESCE(excluded.thread_id, NULLIF(scheduled_tasks.thread_id, ?25))
          END,
          thread_mode = excluded.thread_mode,
          workspace_strategy_json = excluded.workspace_strategy_json,
          model_selection_json = excluded.model_selection_json,
          runtime_mode = excluded.runtime_mode,
          interaction_mode = excluded.interaction_mode,
          creation_source = excluded.creation_source,
          updated_at = excluded.updated_at,
          -- Keep a next_run_at that a finishing run moved during this save, unless
          -- another edit changed the schedule or enabled state meanwhile.
          next_run_at = CASE
            WHEN ?26 = 1
              AND scheduled_tasks.schedule_json IN (
                excluded.schedule_json,
                ?27
              )
              AND scheduled_tasks.enabled = excluded.enabled
            THEN scheduled_tasks.next_run_at
            ELSE excluded.next_run_at
          END,
          -- Only rotate changes a live token, so a save racing a rotation
          -- cannot bring the old URL back.
          webhook_token = CASE
            WHEN excluded.webhook_token IS NULL THEN NULL
            ELSE COALESCE(scheduled_tasks.webhook_token, excluded.webhook_token)
          END,
          webhook_secret = CASE
            WHEN ?28 = 1 THEN excluded.webhook_secret
            ELSE scheduled_tasks.webhook_secret
          END
        RETURNING task_id";
