#![allow(dead_code)]

//! `apps/server/src/orchestration-v2/ProjectStore.ts`: the `projection_projects` row each project
//! event leaves, and the reads of those rows.

use std::fmt;

use ortres_shared::js_json;
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, Row, params, params_from_iter};
use serde_json::{Value, json};

use crate::project_event::{project_scripts, project_tracked_folders, stored_project_icon};
use crate::turn_item_payload::{D, model_selection, trimmed};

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

/// `Schema.BooleanFromBit`.
fn bit(column: &'static str, stored: i64) -> Result<bool, ProjectStoreCause> {
    match stored {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(ProjectStoreCause::StoredColumn(column)),
    }
}

fn read_db_row(row: &Row<'_>) -> Result<ProjectDbRow, ProjectStoreCause> {
    let project_id: String = row.get(0)?;
    let project_id = trimmed(&json!(project_id))
        .ok()
        .and_then(|id| id.as_str().map(str::to_owned))
        .ok_or(ProjectStoreCause::StoredColumn("project_id"))?;
    let default_thread_env_mode: Option<String> = row.get(5)?;
    if !matches!(
        default_thread_env_mode.as_deref(),
        None | Some("local" | "worktree")
    ) {
        return Err(ProjectStoreCause::StoredColumn("default_thread_env_mode"));
    }
    Ok(ProjectDbRow {
        project_id,
        title: row.get(1)?,
        has_custom_title: bit("has_custom_title", row.get(2)?)?,
        workspace_root: row.get(3)?,
        default_model_selection_json: row
            .get::<_, Option<String>>(4)?
            .map(|stored| rewritten("default_model_selection_json", &stored, model_selection))
            .transpose()?,
        default_thread_env_mode,
        auto_pull: bit("auto_pull", row.get(6)?)?,
        favicon_path: row.get(7)?,
        project_icon_json: row
            .get::<_, Option<String>>(8)?
            .map(|stored| rewritten("project_icon_json", &stored, stored_project_icon))
            .transpose()?,
        scripts_json: rewritten("scripts_json", &row.get::<_, String>(9)?, project_scripts)?,
        tracked_folders_json: rewritten(
            "tracked_folders_json",
            &row.get::<_, String>(10)?,
            project_tracked_folders,
        )?,
        pinned_at: row.get(11)?,
        archived_at: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        deleted_at: row.get(15)?,
    })
}

/// `selectRows`. One row that cannot be read fails the whole read.
fn select_rows(
    connection: &Connection,
    condition: &str,
    binding: Option<&str>,
    include_deleted: bool,
) -> Result<Vec<ProjectDbRow>, ProjectStoreCause> {
    let not_deleted = if include_deleted {
        ""
    } else {
        "AND deleted_at IS NULL"
    };
    let mut statement = connection.prepare_cached(&format!(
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
         WHERE {condition} {not_deleted}
         ORDER BY created_at ASC, project_id ASC"
    ))?;
    statement
        .query_and_then(
            params_from_iter(binding.map(|text| Sql::Text(text.to_owned()))),
            read_db_row,
        )?
        .collect()
}

/// `get(projectId, { includeDeleted: true })`.
fn read_row(
    connection: &Connection,
    project_id: &str,
) -> Result<Option<ProjectDbRow>, ProjectStoreCause> {
    Ok(
        select_rows(connection, "project_id = ?1", Some(project_id), true)?
            .into_iter()
            .next(),
    )
}

/// `ProjectRow`, with its JSON columns decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRow {
    pub project_id: String,
    pub title: String,
    pub has_custom_title: bool,
    pub workspace_root: String,
    pub default_model_selection: Option<Value>,
    pub default_thread_env_mode: Option<String>,
    pub auto_pull: bool,
    pub favicon_path: Option<String>,
    pub project_icon: Option<Value>,
    pub scripts: Value,
    pub tracked_folders: Value,
    pub pinned_at: Option<String>,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

impl ProjectRow {
    fn from_db(row: ProjectDbRow) -> Result<Self, ProjectStoreCause> {
        let decoded = |column: &'static str, text: &str| {
            js_json::parse(text).ok_or(ProjectStoreCause::StoredColumn(column))
        };
        let nullable = |column: &'static str, text: Option<&str>| {
            text.map(|text| decoded(column, text)).transpose()
        };
        Ok(Self {
            default_model_selection: nullable(
                "default_model_selection_json",
                row.default_model_selection_json.as_deref(),
            )?,
            project_icon: nullable("project_icon_json", row.project_icon_json.as_deref())?,
            scripts: decoded("scripts_json", &row.scripts_json)?,
            tracked_folders: decoded("tracked_folders_json", &row.tracked_folders_json)?,
            project_id: row.project_id,
            title: row.title,
            has_custom_title: row.has_custom_title,
            workspace_root: row.workspace_root,
            default_thread_env_mode: row.default_thread_env_mode,
            auto_pull: row.auto_pull,
            favicon_path: row.favicon_path,
            pinned_at: row.pinned_at,
            archived_at: row.archived_at,
            created_at: row.created_at,
            updated_at: row.updated_at,
            deleted_at: row.deleted_at,
        })
    }

    /// `toShell`: an `OrchestrationProjectShell`, whose repository identity the caller fills in.
    pub fn to_shell(&self) -> Value {
        json!({
            "id": self.project_id,
            "title": self.title,
            "hasCustomTitle": self.has_custom_title,
            "workspaceRoot": self.workspace_root,
            "repositoryIdentity": null,
            "defaultModelSelection": self.default_model_selection,
            "defaultThreadEnvMode": self.default_thread_env_mode,
            "autoPull": self.auto_pull,
            "faviconPath": self.favicon_path,
            "projectIcon": self.project_icon,
            "scripts": self.scripts,
            "trackedFolders": self.tracked_folders,
            "pinnedAt": self.pinned_at,
            "archivedAt": self.archived_at,
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }
}

fn read_projects(
    connection: &Connection,
    operation: &'static str,
    condition: &str,
    binding: Option<&str>,
    include_deleted: bool,
) -> Result<Vec<ProjectRow>, ProjectStoreV2Error> {
    select_rows(connection, condition, binding, include_deleted)
        .and_then(|rows| rows.into_iter().map(ProjectRow::from_db).collect())
        .map_err(|cause| ProjectStoreV2Error { operation, cause })
}

/// `get`.
pub fn get_project(
    connection: &Connection,
    project_id: &str,
    include_deleted: bool,
) -> Result<Option<ProjectRow>, ProjectStoreV2Error> {
    let rows = read_projects(
        connection,
        "get",
        "project_id = ?1",
        Some(project_id),
        include_deleted,
    )?;
    Ok(rows.into_iter().next())
}

/// `list`: every project, or those of `project_ids`, oldest first.
pub fn list_projects(
    connection: &Connection,
    project_ids: Option<&[String]>,
    include_deleted: bool,
) -> Result<Vec<ProjectRow>, ProjectStoreV2Error> {
    let Some(project_ids) = project_ids else {
        return read_projects(connection, "list", "TRUE", None, include_deleted);
    };
    read_projects(
        connection,
        "list",
        "project_id IN (SELECT value FROM json_each(?1))",
        Some(&json!(project_ids).to_string()),
        include_deleted,
    )
}

/// `findActiveByWorkspaceRoot`: roots match by exact string; callers normalize before asking.
pub fn find_active_project_by_workspace_root(
    connection: &Connection,
    workspace_root: &str,
) -> Result<Option<ProjectRow>, ProjectStoreV2Error> {
    let rows = read_projects(
        connection,
        "findActiveByWorkspaceRoot",
        "workspace_root = ?1",
        Some(workspace_root),
        false,
    )?;
    Ok(rows.into_iter().next())
}

/// `getShell`.
pub fn get_project_shell(
    connection: &Connection,
    project_id: &str,
) -> Result<Option<Value>, ProjectStoreV2Error> {
    Ok(get_project(connection, project_id, false)?.map(|row| row.to_shell()))
}

/// `listShells`.
pub fn list_project_shells(
    connection: &Connection,
    project_ids: Option<&[String]>,
) -> Result<Vec<Value>, ProjectStoreV2Error> {
    let rows = list_projects(connection, project_ids, false)?;
    Ok(rows.iter().map(ProjectRow::to_shell).collect())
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};

    const AT: &str = "2026-03-24T00:00:00.000Z";

    fn database() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        let options = RunMigrationsOptions {
            to_migration_inclusive: None,
        };
        run_migrations(&connection, options, &run_migration_module, &mut |_| {}).unwrap();
        connection
    }

    fn created(project_id: &str, title: &str, created_at: &str, model: Value) -> Value {
        json!({
            "type": "project.created",
            "payload": {
                "projectId": project_id,
                "title": title,
                "workspaceRoot": format!("/tmp/{project_id}"),
                "defaultModelSelection": model,
                "scripts": [],
                "createdAt": created_at,
                "updatedAt": created_at,
            },
        })
    }

    fn updated(payload: Value) -> Value {
        json!({ "type": "project.meta-updated", "payload": payload })
    }

    fn ids(rows: &[ProjectRow]) -> Vec<&str> {
        rows.iter().map(|row| row.project_id.as_str()).collect()
    }

    // apps/server/src/orchestration-v2/ProjectStore.test.ts:14
    #[test]
    fn stores_a_model_selection_without_options_as_json_without_an_options_key() {
        let connection = database();
        let id = "project-null-options";
        let selection = json!({ "instanceId": "codex", "model": "gpt-5.4" });
        apply_project_event(
            &connection,
            &created(id, "Null options project", AT, selection.clone()),
        )
        .unwrap();
        let stored: String = connection
            .query_row(
                "SELECT default_model_selection_json FROM projection_projects",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, r#"{"instanceId":"codex","model":"gpt-5.4"}"#);
        let project = get_project(&connection, id, false).unwrap().unwrap();
        assert_eq!(project.default_model_selection, Some(selection));
        assert_eq!(project.tracked_folders, json!([]));
    }

    // apps/server/src/orchestration-v2/ProjectStore.test.ts:55
    #[test]
    fn keeps_pin_and_archive_times_and_tracked_folders_across_later_updates() {
        let connection = database();
        let id = "project-organized";
        let folders = json!([{ "path": "/tmp/project-shared", "name": "Shared" }]);
        for event in [
            created(id, "Organized", AT, Value::Null),
            updated(json!({
                "projectId": id,
                "pinnedAt": AT,
                "archivedAt": AT,
                "trackedFolders": folders,
                "updatedAt": AT,
            })),
            updated(json!({ "projectId": id, "title": "Renamed", "updatedAt": AT })),
        ] {
            apply_project_event(&connection, &event).unwrap();
        }
        let project = get_project(&connection, id, false).unwrap().unwrap();
        assert_eq!(project.pinned_at.as_deref(), Some(AT));
        assert_eq!(project.archived_at.as_deref(), Some(AT));
        assert_eq!(project.tracked_folders, folders);
    }

    // apps/server/src/orchestration-v2/ProjectStore.test.ts:102
    #[test]
    fn marks_a_projects_title_as_custom_only_once_it_is_renamed() {
        let connection = database();
        let id = "project-renamed";
        let shell = || get_project_shell(&connection, id).unwrap().unwrap();
        let baseline = created(id, "repo", AT, Value::Null);
        apply_project_event(&connection, &baseline).unwrap();
        assert_eq!(shell()["hasCustomTitle"], json!(false));
        let renamed = updated(json!({
            "projectId": id,
            "title": "custom repo",
            "updatedAt": "2026-03-24T00:00:02.000Z",
        }));
        apply_project_event(&connection, &renamed).unwrap();
        assert_eq!(shell()["hasCustomTitle"], json!(true));
        apply_project_event(&connection, &baseline).unwrap();
        assert_eq!(shell()["hasCustomTitle"], json!(true));
        assert_eq!(shell()["title"], json!("custom repo"));
    }

    #[test]
    fn lists_projects_oldest_first_and_hides_deleted_ones() {
        let connection = database();
        for (id, at) in [("b", "3"), ("c", "1"), ("a", "3"), ("gone", "2")] {
            apply_project_event(&connection, &created(id, id, at, Value::Null)).unwrap();
        }
        let deleted = json!({ "type": "project.deleted", "payload": { "projectId": "gone", "deletedAt": AT }});
        apply_project_event(&connection, &deleted).unwrap();

        let list = |project_ids: Option<&[&str]>, include_deleted| {
            let project_ids: Option<Vec<String>> =
                project_ids.map(|ids| ids.iter().map(|id| (*id).to_owned()).collect());
            list_projects(&connection, project_ids.as_deref(), include_deleted).unwrap()
        };
        assert_eq!(ids(&list(None, false)), ["c", "a", "b"]);
        assert_eq!(ids(&list(None, true)), ["c", "gone", "a", "b"]);
        assert_eq!(
            ids(&list(Some(&["b", "gone", "c", "none"]), false)),
            ["c", "b"]
        );
        assert_eq!(ids(&list(Some(&["b", "gone"]), true)), ["gone", "b"]);
        assert_eq!(ids(&list(Some(&[]), true)), [""; 0]);
        assert_eq!(
            list_project_shells(&connection, Some(&["a".to_owned()])).unwrap(),
            [get_project_shell(&connection, "a").unwrap().unwrap()]
        );
        assert_eq!(
            list_project_shells(&connection, Some(&[])).unwrap(),
            Vec::<Value>::new()
        );

        assert_eq!(get_project(&connection, "gone", false).unwrap(), None);
        assert_eq!(get_project_shell(&connection, "gone").unwrap(), None);
        let gone = get_project(&connection, "gone", true).unwrap().unwrap();
        assert_eq!(gone.deleted_at.as_deref(), Some(AT));
        let by_root =
            |root: &str| find_active_project_by_workspace_root(&connection, root).unwrap();
        assert_eq!(by_root("/tmp/gone"), None);
        assert_eq!(by_root("/tmp/A"), None);
        assert_eq!(by_root("/tmp/a").unwrap().project_id, "a");
    }

    #[test]
    fn a_shell_has_every_field_of_the_contract() {
        let connection = database();
        apply_project_event(&connection, &created("p", "Project", AT, Value::Null)).unwrap();
        let icon = json!({ "kind": "lucide", "name": "code", "color": "sky" });
        let change = updated(json!({
            "projectId": "p",
            "autoPull": true,
            "defaultThreadEnvMode": "worktree",
            "faviconPath": "icon.svg",
            "projectIcon": icon,
            "updatedAt": "2026-03-25T00:00:00.000Z",
        }));
        apply_project_event(&connection, &change).unwrap();
        assert_eq!(
            get_project_shell(&connection, "p")
                .unwrap()
                .unwrap()
                .to_string(),
            json!({
                "id": "p",
                "title": "Project",
                "hasCustomTitle": false,
                "workspaceRoot": "/tmp/p",
                "repositoryIdentity": null,
                "defaultModelSelection": null,
                "defaultThreadEnvMode": "worktree",
                "autoPull": true,
                "faviconPath": "icon.svg",
                "projectIcon": icon,
                "scripts": [],
                "trackedFolders": [],
                "pinnedAt": null,
                "archivedAt": null,
                "createdAt": AT,
                "updatedAt": "2026-03-25T00:00:00.000Z",
            })
            .to_string()
        );
    }

    #[test]
    fn a_column_that_cannot_be_read_fails_the_read() {
        for (column, stored) in [
            ("default_model_selection_json", "'{'"),
            ("project_icon_json", "'{\"kind\":\"other\"}'"),
            ("scripts_json", "'{}'"),
            ("tracked_folders_json", "'not JSON'"),
            ("default_thread_env_mode", "'remote'"),
            ("has_custom_title", "2"),
            ("auto_pull", "2"),
        ] {
            let connection = database();
            for id in ["good", "bad"] {
                apply_project_event(&connection, &created(id, id, AT, Value::Null)).unwrap();
            }
            connection
                .execute(
                    &format!(
                        "UPDATE projection_projects SET {column} = {stored}
                         WHERE project_id = 'bad'"
                    ),
                    [],
                )
                .unwrap();
            let failed = |result: Result<(), ProjectStoreV2Error>| result.map_err(|e| e.operation);
            assert_eq!(
                failed(list_project_shells(&connection, None).map(drop)),
                Err("list"),
                "{column}"
            );
            assert_eq!(
                failed(get_project(&connection, "bad", false).map(drop)),
                Err("get")
            );
            assert_eq!(
                failed(find_active_project_by_workspace_root(&connection, "/tmp/bad").map(drop)),
                Err("findActiveByWorkspaceRoot")
            );
            assert_eq!(
                failed(get_project(&connection, "good", false).map(drop)),
                Ok(())
            );
        }
    }
}
