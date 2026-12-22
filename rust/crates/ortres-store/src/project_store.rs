#![allow(dead_code)]

//! `ProjectStoreV2.apply` (`apps/server/src/orchestration-v2/ProjectStore.ts`): the
//! `projection_projects` row each project event leaves.

use std::fmt;

use ortres_shared::js_json;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::project_event::{project_scripts, project_tracked_folders, stored_project_icon};
use crate::turn_item_payload::{D, model_selection};

#[derive(Debug)]
pub enum ProjectStoreCause {
    Sql(rusqlite::Error),
    Json(serde_json::Error),
    /// A stored column `ProjectDbRow` refuses.
    StoredColumn(&'static str),
}

impl From<rusqlite::Error> for ProjectStoreCause {
    fn from(cause: rusqlite::Error) -> Self {
        Self::Sql(cause)
    }
}

impl From<serde_json::Error> for ProjectStoreCause {
    fn from(cause: serde_json::Error) -> Self {
        Self::Json(cause)
    }
}

/// `ProjectStoreV2Error`.
#[derive(Debug)]
pub struct ProjectStoreV2Error {
    pub operation: &'static str,
    pub cause: ProjectStoreCause,
}

impl fmt::Display for ProjectStoreV2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Project store operation '{}' failed.",
            self.operation
        )
    }
}

impl std::error::Error for ProjectStoreV2Error {}

/// A `projection_projects` row as its columns hold it.
struct ProjectDbRow {
    project_id: String,
    title: String,
    has_custom_title: bool,
    workspace_root: String,
    default_model_selection_json: Option<String>,
    default_thread_env_mode: Option<String>,
    auto_pull: bool,
    favicon_path: Option<String>,
    project_icon_json: Option<String>,
    scripts_json: String,
    tracked_folders_json: String,
    pinned_at: Option<String>,
    archived_at: Option<String>,
    created_at: String,
    updated_at: String,
    deleted_at: Option<String>,
}

fn text(payload: &Value, key: &str) -> String {
    nullable_text(payload, key).unwrap_or_default()
}

fn nullable_text(payload: &Value, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn nullable_json(payload: &Value, key: &str) -> serde_json::Result<Option<String>> {
    payload
        .get(key)
        .filter(|value| !value.is_null())
        .map(js_json::stringify)
        .transpose()
}

/// A stored JSON column decoded and encoded again, as rewriting the row does.
fn rewritten(
    column: &'static str,
    stored: &str,
    codec: impl Fn(&Value) -> D,
) -> Result<String, ProjectStoreCause> {
    let invalid = || ProjectStoreCause::StoredColumn(column);
    let hidden = js_json::hide([stored]).ok_or_else(invalid)?;
    let [readable] = &hidden.texts;
    let value = codec(&serde_json::from_str(readable)?).map_err(|_| invalid())?;
    Ok(hidden.show(js_json::stringify(&value)?))
}

/// `get(projectId, { includeDeleted: true })`.
fn read_row(
    connection: &Connection,
    project_id: &str,
) -> Result<Option<ProjectDbRow>, ProjectStoreCause> {
    let row = connection
        .prepare_cached(
            "SELECT
               project_id,
               title,
               has_custom_title,
               workspace_root,
               default_model_selection_json,
               default_thread_env_mode,
               auto_pull,
               favicon_path,
               project_icon_json,
               scripts_json,
               tracked_folders_json,
               pinned_at,
               archived_at,
               created_at,
               updated_at,
               deleted_at
             FROM projection_projects
             WHERE project_id = ?1
             ORDER BY created_at ASC, project_id ASC",
        )?
        .query_row([project_id], |row| {
            Ok(ProjectDbRow {
                project_id: row.get(0)?,
                title: row.get(1)?,
                has_custom_title: row.get(2)?,
                workspace_root: row.get(3)?,
                default_model_selection_json: row.get(4)?,
                default_thread_env_mode: row.get(5)?,
                auto_pull: row.get(6)?,
                favicon_path: row.get(7)?,
                project_icon_json: row.get(8)?,
                scripts_json: row.get(9)?,
                tracked_folders_json: row.get(10)?,
                pinned_at: row.get(11)?,
                archived_at: row.get(12)?,
                created_at: row.get(13)?,
                updated_at: row.get(14)?,
                deleted_at: row.get(15)?,
            })
        })
        .optional()?;
    let Some(mut row) = row else {
        return Ok(None);
    };
    row.default_model_selection_json = row
        .default_model_selection_json
        .map(|stored| rewritten("default_model_selection_json", &stored, model_selection))
        .transpose()?;
    row.project_icon_json = row
        .project_icon_json
        .map(|stored| rewritten("project_icon_json", &stored, stored_project_icon))
        .transpose()?;
    row.scripts_json = rewritten("scripts_json", &row.scripts_json, project_scripts)?;
    row.tracked_folders_json = rewritten(
        "tracked_folders_json",
        &row.tracked_folders_json,
        project_tracked_folders,
    )?;
    if !matches!(
        row.default_thread_env_mode.as_deref(),
        None | Some("local" | "worktree")
    ) {
        return Err(ProjectStoreCause::StoredColumn("default_thread_env_mode"));
    }
    Ok(Some(row))
}

fn upsert_row(connection: &Connection, row: &ProjectDbRow) -> rusqlite::Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO projection_projects (
               project_id,
               title,
               has_custom_title,
               workspace_root,
               default_model_selection_json,
               default_thread_env_mode,
               auto_pull,
               favicon_path,
               project_icon_json,
               scripts_json,
               tracked_folders_json,
               pinned_at,
               archived_at,
               created_at,
               updated_at,
               deleted_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (project_id)
             DO UPDATE SET
               title = CASE
                 WHEN projection_projects.has_custom_title = 1 AND excluded.has_custom_title = 0
                   THEN projection_projects.title
                 ELSE excluded.title
               END,
               has_custom_title = MAX(
                 projection_projects.has_custom_title,
                 excluded.has_custom_title
               ),
               workspace_root = excluded.workspace_root,
               default_model_selection_json = excluded.default_model_selection_json,
               default_thread_env_mode = excluded.default_thread_env_mode,
               auto_pull = excluded.auto_pull,
               favicon_path = excluded.favicon_path,
               project_icon_json = excluded.project_icon_json,
               scripts_json = excluded.scripts_json,
               tracked_folders_json = excluded.tracked_folders_json,
               pinned_at = excluded.pinned_at,
               archived_at = excluded.archived_at,
               created_at = excluded.created_at,
               updated_at = excluded.updated_at,
               deleted_at = excluded.deleted_at",
        )?
        .execute(params![
            row.project_id,
            row.title,
            row.has_custom_title,
            row.workspace_root,
            row.default_model_selection_json,
            row.default_thread_env_mode,
            row.auto_pull,
            row.favicon_path,
            row.project_icon_json,
            row.scripts_json,
            row.tracked_folders_json,
            row.pinned_at,
            row.archived_at,
            row.created_at,
            row.updated_at,
            row.deleted_at,
        ])?;
    Ok(())
}

/// `apply`, inside the commit transaction. `event` is the event the store returned.
pub fn apply_project_event(
    connection: &Connection,
    event: &Value,
) -> Result<(), ProjectStoreV2Error> {
    let failed = |operation: &'static str| {
        move |cause: ProjectStoreCause| ProjectStoreV2Error { operation, cause }
    };
    let payload = &event["payload"];
    let event_type = event.get("type").and_then(Value::as_str);
    if event_type == Some("project.created") {
        return created_row(payload)
            .map_err(ProjectStoreCause::from)
            .and_then(|row| Ok(upsert_row(connection, &row)?))
            .map_err(failed("apply"));
    }
    let Some(mut row) = read_row(connection, &text(payload, "projectId")).map_err(failed("get"))?
    else {
        return Ok(());
    };
    if event_type == Some("project.deleted") {
        row.deleted_at = nullable_text(payload, "deletedAt");
        row.updated_at = text(payload, "deletedAt");
    } else {
        update_row(&mut row, payload).map_err(|cause| failed("apply")(cause.into()))?;
    }
    upsert_row(connection, &row).map_err(|cause| failed("apply")(cause.into()))
}

fn created_row(payload: &Value) -> serde_json::Result<ProjectDbRow> {
    Ok(ProjectDbRow {
        project_id: text(payload, "projectId"),
        title: text(payload, "title"),
        has_custom_title: false,
        workspace_root: text(payload, "workspaceRoot"),
        default_model_selection_json: nullable_json(payload, "defaultModelSelection")?,
        default_thread_env_mode: nullable_text(payload, "defaultThreadEnvMode"),
        auto_pull: false,
        favicon_path: nullable_text(payload, "faviconPath"),
        project_icon_json: nullable_json(payload, "projectIcon")?,
        scripts_json: js_json::stringify(&payload["scripts"])?,
        tracked_folders_json: js_json::stringify(
            payload.get("trackedFolders").unwrap_or(&json!([])),
        )?,
        pinned_at: None,
        archived_at: None,
        created_at: text(payload, "createdAt"),
        updated_at: text(payload, "updatedAt"),
        deleted_at: None,
    })
}

/// Fields the payload leaves out keep their stored value; `null` clears.
fn update_row(row: &mut ProjectDbRow, payload: &Value) -> serde_json::Result<()> {
    let has = |key: &str| payload.get(key).is_some();
    if has("title") {
        row.title = text(payload, "title");
        row.has_custom_title = true;
    }
    if has("workspaceRoot") {
        row.workspace_root = text(payload, "workspaceRoot");
    }
    if has("defaultModelSelection") {
        row.default_model_selection_json = nullable_json(payload, "defaultModelSelection")?;
    }
    if has("defaultThreadEnvMode") {
        row.default_thread_env_mode = nullable_text(payload, "defaultThreadEnvMode");
    }
    if let Some(auto_pull) = payload.get("autoPull").and_then(Value::as_bool) {
        row.auto_pull = auto_pull;
    }
    if has("faviconPath") {
        row.favicon_path = nullable_text(payload, "faviconPath");
    }
    if has("projectIcon") {
        row.project_icon_json = nullable_json(payload, "projectIcon")?;
    }
    if let Some(scripts) = payload.get("scripts") {
        row.scripts_json = js_json::stringify(scripts)?;
    }
    if let Some(tracked_folders) = payload.get("trackedFolders") {
        row.tracked_folders_json = js_json::stringify(tracked_folders)?;
    }
    if has("pinnedAt") {
        row.pinned_at = nullable_text(payload, "pinnedAt");
    }
    if has("archivedAt") {
        row.archived_at = nullable_text(payload, "archivedAt");
    }
    row.updated_at = text(payload, "updatedAt");
    Ok(())
}
