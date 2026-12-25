#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `apps/server/src/project/ProjectService.ts` lines 1–465: the project service's inputs, errors
//! and service shape, folder sync, tracked-folder rules and command commits. The rest of `make`
//! (lines 466–923) is ported in sibling modules of this folder.
//!
//! `ProjectStoreV2` and `ProjectionStoreV2` are free functions over a database connection here, so
//! `make` takes the [`SqlClient`] they share. `commit` runs to line 484 because the TypeScript
//! function crosses the 465 split inside its body: a function cannot be left half written.

pub mod rejection;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::BoxFuture;
use ortres_orchestration::command_receipt_store::{CommandReceiptV2Status, ProjectCommandReceiptV2};
use ortres_orchestration::event_sink::sql_context::SqlEventSink;
use ortres_orchestration::event_sink::write_effect::{
    CommitProjectCommandInput, CommitRejectedProjectCommandInput,
};
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::legacy_legacy_v1_thread_importer::chunks::LegacyV1ThreadImporter;
use ortres_orchestration::project_commands::{
    self, ProjectCommand, ProjectCommandRejection, ProjectCommandState, ProjectIconOverride,
    ProjectMetaUpdateCommand, ProjectScript, ProjectTrackedFolder,
    decode_project_command_rejection, encode_project_command_rejection, plan_project_command,
};
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_orchestration::thread_command_executor::ThreadCommandExecutor;
use ortres_paths::is_wsl_share_path;
use ortres_provider::provider_core::server_id_allocator::{IdAllocatorV2, allocate};
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::project_store::{self, ProjectRow};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::known_workspaces::is_within_root;
use crate::project::project_enrichment_service::{ProjectEnrichment, ProjectEnrichmentService};
use crate::project::worktree_container::IsWorktreeContainer;
use crate::workspace::workspace_folders::{
    FolderFileSystem, ProjectFolders, discover_folders, merge_project_folders, project_folders,
    same_project_folders,
};
use crate::workspace_paths::{WorkspacePaths, path_is_absolute, path_resolve};

/// `PROJECT_TRACKED_FOLDERS_MAX` in `packages/contracts/src/project.ts`.
const PROJECT_TRACKED_FOLDERS_MAX: usize = 128;

/// `FOLDER_SYNC_INTERVAL_MS`.
pub const FOLDER_SYNC_INTERVAL_MS: i64 = 30_000;

fn deserialize_option_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `ProjectCreateInput`, over `ProjectCreatePayload`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCreateInput {
    pub command_id: String,
    pub project_id: String,
    pub title: String,
    pub workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_workspace_root_if_missing: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_selection: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripts: Option<Vec<ProjectScript>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
}

/// `ProjectUpdateInput`, over `ProjectUpdatePayload`. `None` leaves a field alone; `Some(None)`
/// clears it to null.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUpdateInput {
    pub command_id: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_workspace_root_if_missing: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_option_option"
    )]
    pub default_model_selection: Option<Option<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_pull: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_option_option"
    )]
    pub project_icon: Option<Option<ProjectIconOverride>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_option_option"
    )]
    pub favicon_path: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_option_option"
    )]
    pub default_thread_env_mode: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scripts: Option<Vec<ProjectScript>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_folders: Option<Vec<ProjectTrackedFolder>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrack_folders: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

/// `ProjectBootstrapInput extends ProjectCreateInput`.
pub type ProjectBootstrapInput = ProjectCreateInput;

/// `ProjectDeleteInput`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDeleteInput {
    pub command_id: String,
    pub project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
}

/// `ProjectNotFoundError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectNotFoundError {
    pub project_id: String,
}

impl ProjectNotFoundError {
    pub fn message(&self) -> String {
        format!("Project {} was not found.", self.project_id)
    }
}

impl std::fmt::Display for ProjectNotFoundError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectNotFoundError {}

/// `ProjectConflictError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConflictError {
    pub project_id: String,
    pub workspace_root: String,
    pub conflicting_project_id: String,
}

impl ProjectConflictError {
    pub fn message(&self) -> String {
        format!(
            "Workspace {} already belongs to project {}.",
            self.workspace_root, self.conflicting_project_id
        )
    }
}

impl std::fmt::Display for ProjectConflictError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectConflictError {}

/// `ProjectNotEmptyError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectNotEmptyError {
    pub project_id: String,
}

impl ProjectNotEmptyError {
    pub fn message(&self) -> String {
        format!("Project {} is not empty.", self.project_id)
    }
}

impl std::fmt::Display for ProjectNotEmptyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectNotEmptyError {}

/// `ProjectInvalidError`: a change the project's rules refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInvalidError {
    pub project_id: String,
    pub detail: String,
}

impl ProjectInvalidError {
    pub fn message(&self) -> String {
        self.detail.clone()
    }
}

impl std::fmt::Display for ProjectInvalidError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectInvalidError {}

/// `ProjectOperationError`. `operation` is one of the `Schema.Literals` values.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectOperationError {
    pub operation: String,
    pub project_id: Option<String>,
    pub workspace_root: Option<String>,
    pub cause: Value,
}

impl ProjectOperationError {
    pub fn message(&self) -> String {
        format!(
            "Project operation '{}' failed{}.",
            self.operation,
            match &self.project_id {
                None => String::new(),
                Some(project_id) => format!(" for {project_id}"),
            }
        )
    }
}

impl std::fmt::Display for ProjectOperationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectOperationError {}

/// `ProjectServiceError`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectServiceError {
    NotFound(ProjectNotFoundError),
    Conflict(ProjectConflictError),
    NotEmpty(ProjectNotEmptyError),
    Invalid(ProjectInvalidError),
    Operation(ProjectOperationError),
}

impl ProjectServiceError {
    pub fn message(&self) -> String {
        match self {
            Self::NotFound(error) => error.message(),
            Self::Conflict(error) => error.message(),
            Self::NotEmpty(error) => error.message(),
            Self::Invalid(error) => error.message(),
            Self::Operation(error) => error.message(),
        }
    }
}

impl std::fmt::Display for ProjectServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectServiceError {}

/// The services `make` yields in `ProjectService.ts`, passed in explicitly.
pub struct ProjectServiceDeps {
    /// The database `ProjectStoreV2`, `ProjectionStoreV2` and the event sink share.
    pub sql: SqlClient,
    pub project_enrichment: Arc<ProjectEnrichmentService>,
    pub workspace_paths: WorkspacePaths,
    pub event_sink: Arc<SqlEventSink>,
    pub legacy_importer: Arc<LegacyV1ThreadImporter>,
    pub thread_commands: ThreadCommandExecutor,
    pub file_system: Arc<dyn FolderFileSystem>,
    pub home_directory: String,
    pub is_managed_worktree_path: Box<dyn Fn(&str) -> bool + Send + Sync>,
    pub is_worktree_container: IsWorktreeContainer,
    /// `Clock.currentTimeMillis` and `DateTime.now`.
    pub now: Clock,
    pub id_allocator: IdAllocatorV2,
    /// `HostProcess.Platform === "win32"`.
    pub is_windows: bool,
}

/// `ProjectService`.
pub struct ProjectService {
    sql: SqlClient,
    project_enrichment: Arc<ProjectEnrichmentService>,
    workspace_paths: WorkspacePaths,
    event_sink: Arc<SqlEventSink>,
    legacy_importer: Arc<LegacyV1ThreadImporter>,
    thread_commands: ThreadCommandExecutor,
    file_system: Arc<dyn FolderFileSystem>,
    home_directory: String,
    is_managed_worktree_path: Box<dyn Fn(&str) -> bool + Send + Sync>,
    is_worktree_container: IsWorktreeContainer,
    /// `folderSyncDue`.
    folder_sync_due: Mutex<HashMap<String, i64>>,
    project_locks: KeyedLock<String>,
    workspace_locks: KeyedLock<String>,
    now: Clock,
    id_allocator: IdAllocatorV2,
    is_windows: bool,
}

type ProjectCommandRefine = Box<
    dyn FnOnce(Option<ProjectRow>) -> BoxFuture<'static, Result<Option<ProjectCommand>, ProjectServiceError>>
        + Send,
>;

enum CommitOutcome {
    NotCommitted,
    Refused(ProjectServiceError),
    Receipt(ProjectCommandReceiptV2),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn command_type(command: &ProjectCommand) -> &'static str {
    match command {
        ProjectCommand::Create(_) => "project.create",
        ProjectCommand::MetaUpdate(_) => "project.meta.update",
        ProjectCommand::Delete(_) => "project.delete",
    }
}

fn command_id(command: &ProjectCommand) -> &str {
    match command {
        ProjectCommand::Create(command) => &command.command_id,
        ProjectCommand::MetaUpdate(command) => &command.command_id,
        ProjectCommand::Delete(command) => &command.command_id,
    }
}

fn project_id_of(command: &ProjectCommand) -> &str {
    match command {
        ProjectCommand::Create(command) => &command.project_id,
        ProjectCommand::MetaUpdate(command) => &command.project_id,
        ProjectCommand::Delete(command) => &command.project_id,
    }
}

fn sink_cause(error: &EventSinkWriteError) -> Value {
    json!({
        "message": error.message(),
        "eventCount": error.event_count,
        "commandId": error.command_id.clone(),
        "cause": error.cause.clone(),
    })
}

fn operation_error(operation: &str, project_id: Option<&str>, cause: Value) -> ProjectServiceError {
    ProjectServiceError::Operation(ProjectOperationError {
        operation: operation.to_owned(),
        project_id: project_id.map(str::to_owned),
        workspace_root: None,
        cause,
    })
}

fn decode_row<T: DeserializeOwned>(project_id: &str, value: Value) -> Result<T, ProjectServiceError> {
    serde_json::from_value(value)
        .map_err(|cause| operation_error("read-project", Some(project_id), json!(cause.to_string())))
}

/// `make`.
pub fn make(deps: ProjectServiceDeps) -> Arc<ProjectService> {
    Arc::new(ProjectService {
        sql: deps.sql,
        project_enrichment: deps.project_enrichment,
        workspace_paths: deps.workspace_paths,
        event_sink: deps.event_sink,
        legacy_importer: deps.legacy_importer,
        thread_commands: deps.thread_commands,
        file_system: deps.file_system,
        home_directory: deps.home_directory,
        is_managed_worktree_path: deps.is_managed_worktree_path,
        is_worktree_container: deps.is_worktree_container,
        folder_sync_due: Mutex::new(HashMap::new()),
        project_locks: keyed_lock::make(),
        workspace_locks: keyed_lock::make(),
        now: deps.now,
        id_allocator: deps.id_allocator,
        is_windows: deps.is_windows,
    })
}

impl ProjectService {
    /// `toProject`.
    pub fn to_project(row: &ProjectRow, enrichment: Option<&ProjectEnrichment>) -> Value {
        json!({
            "id": row.project_id.clone(),
            "title": row.title.clone(),
            "workspaceRoot": row.workspace_root.clone(),
            "repositoryIdentity": enrichment.and_then(|enrichment| enrichment.repository_identity.clone()),
            "faviconPath": row
                .favicon_path
                .clone()
                .or_else(|| enrichment.and_then(|enrichment| enrichment.favicon_path.clone())),
            "defaultModelSelection": row.default_model_selection.clone(),
            "defaultThreadEnvMode": row.default_thread_env_mode.clone(),
            "autoPull": row.auto_pull,
            "projectIcon": row.project_icon.clone(),
            "scripts": row.scripts.clone(),
            "trackedFolders": row.tracked_folders.clone(),
            "pinnedAt": row.pinned_at.clone(),
            "archivedAt": row.archived_at.clone(),
            "createdAt": row.created_at.clone(),
            "updatedAt": row.updated_at.clone(),
            "deletedAt": row.deleted_at.clone(),
        })
    }

    /// `ProjectRow` as `planProjectCommand` reads it: the store keeps its JSON columns as values.
    fn to_command_row(&self, row: &ProjectRow) -> Result<project_commands::ProjectRow, ProjectServiceError> {
        let scripts: Vec<ProjectScript> = decode_row(&row.project_id, row.scripts.clone())?;
        let tracked_folders: Vec<ProjectTrackedFolder> =
            decode_row(&row.project_id, row.tracked_folders.clone())?;
        let project_icon: Option<ProjectIconOverride> = row
            .project_icon
            .clone()
            .map(|value| decode_row(&row.project_id, value))
            .transpose()?;
        Ok(project_commands::ProjectRow {
            project_id: row.project_id.clone(),
            title: row.title.clone(),
            has_custom_title: row.has_custom_title,
            workspace_root: row.workspace_root.clone(),
            default_model_selection: row.default_model_selection.clone(),
            default_thread_env_mode: row.default_thread_env_mode.clone(),
            auto_pull: row.auto_pull,
            favicon_path: row.favicon_path.clone(),
            project_icon,
            scripts,
            tracked_folders,
            pinned_at: row.pinned_at.clone(),
            archived_at: row.archived_at.clone(),
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
            deleted_at: row.deleted_at.clone(),
        })
    }

    /// `syncFolders`: brings `trackedFolders` in step with the disk, at most every
    /// [`FOLDER_SYNC_INTERVAL_MS`].
    pub async fn sync_folders(self: &Arc<Self>, row: ProjectRow) -> Result<(), ProjectServiceError> {
        let now = (self.now)();
        {
            let mut due = lock(&self.folder_sync_due);
            if due.get(&row.project_id).copied().unwrap_or(0) > now {
                return Ok(());
            }
            due.insert(row.project_id.clone(), now + FOLDER_SYNC_INTERVAL_MS);
        }
        let discovered =
            discover_folders(self.file_system.as_ref(), &self.home_directory, &row.workspace_root);
        let tracked: Vec<ProjectTrackedFolder> =
            decode_row(&row.project_id, row.tracked_folders.clone())?;
        if same_project_folders(&merge_project_folders(discovered.clone(), &tracked), &tracked) {
            return Ok(());
        }
        let command = ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
            command_id: format!("project-folders:{}:{}", row.project_id, now),
            project_id: row.project_id.clone(),
            ..ProjectMetaUpdateCommand::default()
        });
        let command_for_refine = command.clone();
        let row_workspace_root = row.workspace_root.clone();
        let row_project_id = row.project_id.clone();
        // `row` was read before the scan: an update since then may have added or removed a folder.
        let refine: ProjectCommandRefine = Box::new(move |current| {
            Box::pin(async move {
                let Some(current) = current else {
                    return Ok(None);
                };
                if current.deleted_at.is_some() || current.workspace_root != row_workspace_root {
                    return Ok(None);
                }
                let current_tracked: Vec<ProjectTrackedFolder> =
                    decode_row(&row_project_id, current.tracked_folders)?;
                let tracked_folders = merge_project_folders(discovered, &current_tracked);
                if same_project_folders(&tracked_folders, &current_tracked) {
                    return Ok(None);
                }
                let ProjectCommand::MetaUpdate(mut refined) = command_for_refine else {
                    return Ok(None);
                };
                refined.tracked_folders = Some(tracked_folders);
                Ok(Some(ProjectCommand::MetaUpdate(refined)))
            })
        });
        self.commit(command, Some(refine), None).await
    }

    /// `hydrate`.
    pub async fn hydrate(self: &Arc<Self>, row: &ProjectRow) -> Value {
        if row.deleted_at.is_none() {
            let service = Arc::clone(self);
            let synced_row = row.clone();
            tokio::spawn(async move {
                if let Err(error) = service.sync_folders(synced_row).await {
                    tracing::warn!("Project folder sync failed: {}", error.message());
                }
            });
        }
        let enrichment = if row.deleted_at.is_none() {
            self.project_enrichment.get_available(&row.workspace_root)
        } else {
            self.project_enrichment.peek(&row.workspace_root)
        };
        Self::to_project(row, Some(&enrichment))
    }

    /// `readRow`.
    pub async fn read_row(
        &self,
        project_id: &str,
        include_deleted: bool,
    ) -> Result<Option<ProjectRow>, ProjectServiceError> {
        self.sql
            .read(|connection| project_store::get_project(connection, project_id, include_deleted))
            .await
            .map_err(|cause| operation_error("read-project", Some(project_id), json!(cause.to_string())))
    }

    /// `normalizeWorkspaceRoot`.
    pub fn normalize_workspace_root(
        &self,
        project_id: Option<&str>,
        workspace_root: &str,
        create_if_missing: bool,
    ) -> Result<String, ProjectServiceError> {
        self.workspace_paths
            .normalize_workspace_root(workspace_root, create_if_missing)
            .map_err(|cause| {
                ProjectServiceError::Operation(ProjectOperationError {
                    operation: "normalize-workspace".to_owned(),
                    project_id: project_id.map(str::to_owned),
                    workspace_root: Some(workspace_root.to_owned()),
                    cause: json!(cause.message()),
                })
            })
    }

    /// `rejectWorktreeContainer`.
    pub async fn reject_worktree_container(
        &self,
        project_id: &str,
        workspace_root: &str,
    ) -> Result<(), ProjectServiceError> {
        if !self.is_worktree_container.is_worktree_container(workspace_root).await {
            return Ok(());
        }
        Err(ProjectServiceError::Invalid(ProjectInvalidError {
            project_id: project_id.to_owned(),
            detail: format!(
                "{workspace_root} holds a repository's worktrees but is not a checkout itself. Add one of its worktrees as the project instead."
            ),
        }))
    }

    /// `withDiscovered`: the repositories found in the project folder, then the added folders.
    pub fn with_discovered(
        &self,
        workspace_root: &str,
        added: &[ProjectTrackedFolder],
    ) -> Vec<ProjectTrackedFolder> {
        project_folders(
            self.file_system.as_ref(),
            &self.home_directory,
            &ProjectFolders {
                workspace_root: workspace_root.to_owned(),
                tracked_folders: added.to_vec(),
            },
        )
    }

    /// `normalizeTrackedFolders`.
    pub fn normalize_tracked_folders(
        &self,
        project_id: &str,
        workspace_root: &str,
        folders: &[ProjectTrackedFolder],
        known: &[ProjectTrackedFolder],
    ) -> Result<Vec<ProjectTrackedFolder>, ProjectServiceError> {
        let invalid = |detail: String| {
            ProjectServiceError::Invalid(ProjectInvalidError {
                project_id: project_id.to_owned(),
                detail,
            })
        };
        let mut normalized: Vec<ProjectTrackedFolder> = Vec::new();
        // The server finds the repositories inside the project folder itself; callers add the rest.
        for folder in folders
            .iter()
            .filter(|entry| entry.discovered != Some(true))
        {
            if !path_is_absolute(&folder.path) {
                return Err(invalid(format!(
                    "Tracked folder '{}' must be an absolute path.",
                    folder.path
                )));
            }
            let folder_path = path_resolve(&[&folder.path]);
            if is_within_root(&folder_path, workspace_root) {
                return Err(invalid(if folder_path == workspace_root {
                    "The project's own folder is always part of it; track other folders.".to_owned()
                } else {
                    format!("Tracked folder '{folder_path}' contains the project's own folder.")
                }));
            }
            if normalized
                .iter()
                .any(|existing| existing.path == folder_path)
            {
                return Err(invalid(format!(
                    "Tracked folder '{folder_path}' is listed twice."
                )));
            }
            normalized.push(ProjectTrackedFolder {
                path: folder_path,
                name: folder.name.clone(),
                discovered: None,
            });
        }
        if normalized.len() > PROJECT_TRACKED_FOLDERS_MAX {
            return Err(invalid(format!(
                "A project tracks at most {PROJECT_TRACKED_FOLDERS_MAX} added folders; {} were given.",
                normalized.len()
            )));
        }
        // Only a folder being added has to be there: one already tracked may have gone missing since.
        for folder in normalized
            .iter()
            .filter(|folder| !known.iter().any(|existing| existing.path == folder.path))
        {
            let is_folder = self
                .file_system
                .is_directory(&folder.path)
                .unwrap_or(false);
            if !is_folder {
                return Err(invalid(format!(
                    "'{}' is not a folder on this machine.",
                    folder.path
                )));
            }
        }
        Ok(self.with_discovered(workspace_root, &normalized))
    }

    /// `rejectWslSharePath`.
    pub fn reject_wsl_share_path(
        &self,
        project_id: &str,
        workspace_root: &str,
    ) -> Result<(), ProjectServiceError> {
        if !is_wsl_share_path(workspace_root) || !self.is_windows {
            return Ok(());
        }
        Err(ProjectServiceError::Invalid(ProjectInvalidError {
            project_id: project_id.to_owned(),
            detail: format!(
                "{} is inside WSL. Add it to the WSL backend instead of the Windows one.",
                js_trim(workspace_root)
            ),
        }))
    }

    /// `commit`: plans `initial` (or the command `refine` returns for the row under the project's
    /// lock) and commits the event or the rejection, returning the replay outcome of the receipt.
    pub async fn commit(
        &self,
        initial: ProjectCommand,
        refine: Option<ProjectCommandRefine>,
        on_committed: Option<BoxFuture<'static, Result<(), ProjectOperationError>>>,
    ) -> Result<(), ProjectServiceError> {
        let project_id = project_id_of(&initial).to_owned();
        let error_project_id = project_id.clone();
        let dispatch_error = move |cause: Value| {
            operation_error("dispatch-project-command", Some(&error_project_id), cause)
        };
        let workspace_root: Option<String> = match &initial {
            ProjectCommand::Delete(_) => None,
            ProjectCommand::Create(command) => Some(command.workspace_root.clone()),
            ProjectCommand::MetaUpdate(command) => command.workspace_root.clone(),
        };
        let outcome = self
            .project_locks
            .with_lock(project_id.clone(), async {
                let plan_and_commit = async {
                    let project = self.read_row(&project_id, true).await?;
                    let mut command = initial.clone();
                    if let Some(refine) = refine {
                        match refine(project.clone()).await {
                            Err(refused) => return Ok(CommitOutcome::Refused(refused)),
                            Ok(None) => return Ok(CommitOutcome::NotCommitted),
                            Ok(Some(refined)) => command = refined,
                        }
                    }
                    let workspace_owner = match &workspace_root {
                        None => None,
                        Some(root) => self
                            .sql
                            .read(|connection| {
                                project_store::find_active_project_by_workspace_root(
                                    connection, root,
                                )
                            })
                            .await
                            .map_err(|cause| dispatch_error(json!(cause.to_string())))?,
                    };
                    let now = format_iso_millis((self.now)());
                    let event_id = allocate::event(allocate::EventInput {
                        command_id: Some(command_id(&command)),
                        ..allocate::EventInput::default()
                    });
                    let command_type = command_type(&command);
                    let state = ProjectCommandState {
                        project: match &project {
                            Some(row) => Some(self.to_command_row(row)?),
                            None => None,
                        },
                        workspace_owner: match &workspace_owner {
                            Some(row) => Some(self.to_command_row(row)?),
                            None => None,
                        },
                    };
                    match plan_project_command(&command, &state, &event_id, &now) {
                        Ok(event) => {
                            let event = serde_json::to_value(&event)
                                .map_err(|cause| dispatch_error(json!(cause.to_string())))?;
                            let result = self
                                .event_sink
                                .commit_project_command(CommitProjectCommandInput {
                                    command_id: command_id(&command).to_owned(),
                                    project_id: project_id.clone(),
                                    command_type: command_type.to_owned(),
                                    accepted_at: now,
                                    event,
                                })
                                .await
                                .map_err(|cause| dispatch_error(sink_cause(&cause)))?;
                            if result.committed
                                && let Some(on_committed) = on_committed
                            {
                                on_committed
                                    .await
                                    .map_err(ProjectServiceError::Operation)?;
                            }
                            Ok(CommitOutcome::Receipt(result.receipt))
                        }
                        Err(rejection) => {
                            let receipt = self
                                .event_sink
                                .commit_rejected_project_command(CommitRejectedProjectCommandInput {
                                    command_id: command_id(&command).to_owned(),
                                    project_id: project_id.clone(),
                                    command_type: command_type.to_owned(),
                                    rejected_at: now,
                                    error: encode_project_command_rejection(&rejection),
                                })
                                .await
                                .map_err(|cause| dispatch_error(sink_cause(&cause)))?;
                            Ok(CommitOutcome::Receipt(receipt))
                        }
                    }
                };
                match workspace_root.as_deref() {
                    Some(root) => {
                        self.workspace_locks
                            .with_lock(root.to_owned(), plan_and_commit)
                            .await
                    }
                    None => plan_and_commit.await,
                }
            })
            .await?;
        let receipt = match outcome {
            CommitOutcome::NotCommitted => return Ok(()),
            CommitOutcome::Refused(refused) => return Err(refused),
            CommitOutcome::Receipt(receipt) => receipt,
        };
        if receipt.project_id != project_id || receipt.command_type != command_type(&initial) {
            return Err(dispatch_error(json!(format!(
                "Command {} was already used by {} for {}.",
                command_id(&initial),
                receipt.command_type,
                receipt.project_id
            ))));
        }
        // The tail of `commit` past line 465: retries re-plan against their own effects; the first
        // receipt determines the outcome.
        if receipt.status == CommandReceiptV2Status::Accepted {
            return Ok(());
        }
        let rejection = receipt
            .error
            .as_deref()
            .and_then(decode_project_command_rejection);
        match rejection {
            Some(ProjectCommandRejection::WorkspaceConflict(conflict)) => {
                Err(ProjectServiceError::Conflict(ProjectConflictError {
                    project_id,
                    workspace_root: conflict.workspace_root,
                    conflicting_project_id: conflict.conflicting_project_id,
                }))
            }
            Some(ProjectCommandRejection::MissingProject(_)) => {
                Err(ProjectServiceError::NotFound(ProjectNotFoundError {
                    project_id,
                }))
            }
            Some(ProjectCommandRejection::Invariant(invariant)) => {
                Err(ProjectServiceError::Invalid(ProjectInvalidError {
                    project_id,
                    detail: invariant.detail,
                }))
            }
            None => Err(dispatch_error(json!(receipt
                .error
                .clone()
                .unwrap_or_else(|| "The command was previously rejected.".to_owned())))),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use ortres_orchestration::event_sink::sql_context::{self, EventSinkOptions};
    use ortres_orchestration::legacy_legacy_v1_thread_importer::chunks;
    use ortres_orchestration::project_commands::{ProjectCreateCommand, ProjectDeleteCommand};
    use ortres_orchestration::thread_command_executor;
    use ortres_provider::provider_core::server_id_allocator;
    use ortres_store::payload_scalars::iso_millis;
    use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;

    use super::*;
    use crate::project::project_enrichment_service::{
        self, FaviconResolver, ProjectEnrichmentServiceOptions, RepositoryIdentity,
        RepositoryIdentityResolver,
    };
    use crate::project::project_favicon_resolver::ProjectFaviconResolutionError;
    use crate::project::worktree_container::make_is_worktree_container;
    use crate::workspace::workspace_folders::HostFolderFileSystem;
    use crate::workspace_paths;

    const NOW_ISO: &str = "2026-06-20T10:00:00.000Z";

    struct NoHosts;

    impl ChangeRequestHosts for NoHosts {
        fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
            None
        }

        fn canonical_repository_key(&self, key: &str) -> String {
            key.to_owned()
        }

        fn has_repository_key(&self, _key: &str) -> bool {
            false
        }
    }

    struct NoIdentity;

    impl RepositoryIdentityResolver for NoIdentity {
        fn resolve<'a>(
            &'a self,
            _workspace_root: &'a str,
            _refresh: bool,
        ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>> {
            Box::pin(async { Ok(None) })
        }
    }

    struct NoFavicon;

    impl FaviconResolver for NoFavicon {
        fn resolve_path<'a>(
            &'a self,
            _workspace_root: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>> {
            Box::pin(async { Ok(None) })
        }

        fn invalidate(&self, _workspace_root: &str) {}
    }

    /// The schema and rows Node's migrations leave behind.
    fn database() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        let schema: Value = serde_json::from_str(include_str!(
            "../../../../../fixtures/golden/orchestration_writes/schema.json"
        ))
        .unwrap();
        for statement in schema["statements"].as_array().unwrap() {
            connection
                .execute_batch(statement.as_str().unwrap())
                .unwrap();
        }
        for (table, rows) in schema["rows"].as_object().unwrap() {
            if table.starts_with("orchestration_v2_message_search") {
                continue;
            }
            for cells in rows.as_object().unwrap().values() {
                let cells: Vec<_> = cells
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|cell| cell.as_str().unwrap())
                    .collect();
                connection
                    .execute_batch(&format!(
                        "INSERT INTO \"{table}\" VALUES ({})",
                        cells.join(", ")
                    ))
                    .unwrap();
            }
        }
        connection
    }

    struct Fixture {
        service: Arc<ProjectService>,
        sql: SqlClient,
        now: Arc<AtomicI64>,
    }

    fn fixture_with(is_windows: bool) -> Fixture {
        let sql = SqlClient::new(database());
        let now = Arc::new(AtomicI64::new(iso_millis(NOW_ISO).unwrap()));
        let clock: Clock = {
            let now = Arc::clone(&now);
            Arc::new(move || now.load(Ordering::SeqCst))
        };
        let hosts: Arc<dyn ChangeRequestHosts + Send + Sync> = Arc::new(NoHosts);
        let event_sink = Arc::new(sql_context::layer(
            sql.clone(),
            EventSinkOptions {
                hosts: Arc::clone(&hosts),
                now: Arc::clone(&clock),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        ));
        let enrichment = project_enrichment_service::make(
            Arc::new(NoIdentity),
            Arc::new(NoFavicon),
            ProjectEnrichmentServiceOptions::default(),
        );
        let home_directory = std::env::temp_dir().to_string_lossy().into_owned();
        let importer = Arc::new(chunks::layer(
            sql.clone(),
            Arc::clone(&event_sink),
            hosts,
            Arc::clone(&clock),
        ));
        let service = make(ProjectServiceDeps {
            sql: sql.clone(),
            project_enrichment: Arc::new(enrichment),
            workspace_paths: workspace_paths::make(home_directory.clone()),
            event_sink,
            legacy_importer: importer,
            thread_commands: thread_command_executor::make(),
            file_system: Arc::new(HostFolderFileSystem),
            home_directory,
            is_managed_worktree_path: Box::new(|_: &str| false),
            is_worktree_container: make_is_worktree_container(),
            now: clock,
            id_allocator: server_id_allocator::IdAllocatorV2::default(),
            is_windows,
        });
        Fixture { service, sql, now }
    }

    fn fixture() -> Fixture {
        fixture_with(false)
    }

    fn real_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let work = ortres_fs::read_file::node_realpath(dir.path().to_str().unwrap()).unwrap();
        (dir, work)
    }

    fn create_command(
        command_id: &str,
        project_id: &str,
        title: &str,
        workspace_root: &str,
    ) -> ProjectCommand {
        ProjectCommand::Create(ProjectCreateCommand {
            command_id: command_id.to_owned(),
            project_id: project_id.to_owned(),
            title: title.to_owned(),
            workspace_root: workspace_root.to_owned(),
            scripts: None,
            tracked_folders: None,
        })
    }

    fn update_command(command_id: &str, project_id: &str) -> ProjectCommand {
        ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
            command_id: command_id.to_owned(),
            project_id: project_id.to_owned(),
            ..ProjectMetaUpdateCommand::default()
        })
    }

    fn delete_command(command_id: &str, project_id: &str) -> ProjectCommand {
        ProjectCommand::Delete(ProjectDeleteCommand {
            command_id: command_id.to_owned(),
            project_id: project_id.to_owned(),
        })
    }

    async fn event_types(sql: &SqlClient, project_id: &str) -> Vec<String> {
        sql.read(|connection| {
            let mut statement = connection
                .prepare(
                    "SELECT event_type FROM orchestration_events
                     WHERE stream_id = ?1 ORDER BY sequence ASC",
                )
                .unwrap();
            let rows = statement
                .query_map([project_id], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            rows
        })
        .await
    }

    #[test]
    fn error_messages_match_the_ts() {
        assert_eq!(
            ProjectNotFoundError {
                project_id: "project:1".to_owned(),
            }
            .message(),
            "Project project:1 was not found."
        );
        assert_eq!(
            ProjectConflictError {
                project_id: "project:1".to_owned(),
                workspace_root: "/work/conflict".to_owned(),
                conflicting_project_id: "project:2".to_owned(),
            }
            .message(),
            "Workspace /work/conflict already belongs to project project:2."
        );
        assert_eq!(
            ProjectNotEmptyError {
                project_id: "project:1".to_owned(),
            }
            .message(),
            "Project project:1 is not empty."
        );
        assert_eq!(
            ProjectInvalidError {
                project_id: "project:1".to_owned(),
                detail: "bad".to_owned(),
            }
            .message(),
            "bad"
        );
        assert_eq!(
            ProjectOperationError {
                operation: "read-project".to_owned(),
                project_id: None,
                workspace_root: None,
                cause: json!("boom"),
            }
            .message(),
            "Project operation 'read-project' failed."
        );
        assert_eq!(
            ProjectOperationError {
                operation: "dispatch-project-command".to_owned(),
                project_id: Some("project:1".to_owned()),
                workspace_root: None,
                cause: json!("boom"),
            }
            .message(),
            "Project operation 'dispatch-project-command' failed for project:1."
        );
    }

    #[test]
    fn to_project_maps_the_row_and_enrichment() {
        let row = ProjectRow {
            project_id: "project:1".to_owned(),
            title: "Project".to_owned(),
            has_custom_title: false,
            workspace_root: "/work/project".to_owned(),
            default_model_selection: None,
            default_thread_env_mode: Some("worktree".to_owned()),
            auto_pull: true,
            favicon_path: None,
            project_icon: None,
            scripts: json!([]),
            tracked_folders: json!([]),
            pinned_at: None,
            archived_at: None,
            created_at: NOW_ISO.to_owned(),
            updated_at: NOW_ISO.to_owned(),
            deleted_at: None,
        };
        let enrichment = ProjectEnrichment {
            repository_identity: Some(json!({ "canonicalKey": "github.com/t3tools/project" })),
            favicon_path: Some("/work/project/favicon.svg".to_owned()),
            repository_identity_resolved: true,
        };
        let project = ProjectService::to_project(&row, Some(&enrichment));
        assert_eq!(project["id"], json!("project:1"));
        assert_eq!(project["title"], json!("Project"));
        assert_eq!(project["workspaceRoot"], json!("/work/project"));
        assert_eq!(
            project["repositoryIdentity"],
            json!({ "canonicalKey": "github.com/t3tools/project" })
        );
        assert_eq!(project["faviconPath"], json!("/work/project/favicon.svg"));
        assert_eq!(project["defaultModelSelection"], Value::Null);
        assert_eq!(project["defaultThreadEnvMode"], json!("worktree"));
        assert_eq!(project["autoPull"], json!(true));
        assert_eq!(project["projectIcon"], Value::Null);
        assert_eq!(project["scripts"], json!([]));
        assert_eq!(project["trackedFolders"], json!([]));
        assert_eq!(project["pinnedAt"], Value::Null);
        assert_eq!(project["archivedAt"], Value::Null);
        assert_eq!(project["createdAt"], json!(NOW_ISO));
        assert_eq!(project["deletedAt"], Value::Null);

        // The row's own favicon wins over the one enrichment found.
        let mut with_icon = row.clone();
        with_icon.favicon_path = Some("/work/project/custom.svg".to_owned());
        assert_eq!(
            ProjectService::to_project(&with_icon, Some(&enrichment))["faviconPath"],
            json!("/work/project/custom.svg")
        );
        assert_eq!(
            ProjectService::to_project(&row, None)["repositoryIdentity"],
            Value::Null
        );
        assert_eq!(
            ProjectService::to_project(&row, None)["faviconPath"],
            Value::Null
        );
    }

    #[tokio::test]
    async fn keeps_a_valid_tracked_folder_list_and_refuses_the_others() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:tracked-folders";
        let (_dir, work) = real_dir();
        let app = path_resolve(&[&work, "app"]);
        let api = path_resolve(&[&work, "api"]);
        std::fs::create_dir_all(path_resolve(&[&work, "app", "packages", "web"])).unwrap();
        std::fs::create_dir_all(&api).unwrap();
        std::fs::write(path_resolve(&[&work, "notes.txt"]), "not a folder\n").unwrap();
        let folder = |folder_path: &str| ProjectTrackedFolder {
            path: folder_path.to_owned(),
            name: "Folder".to_owned(),
            discovered: None,
        };
        let too_many: Vec<_> = (0..129)
            .map(|index| folder(&format!("/work/other/{index}")))
            .collect();
        let invalid: Vec<(&str, Vec<ProjectTrackedFolder>, String)> = vec![
            (
                "relative",
                vec![folder("sibling")],
                "Tracked folder 'sibling' must be an absolute path.".to_owned(),
            ),
            (
                "own-folder",
                vec![folder(&format!("{app}/"))],
                "The project's own folder is always part of it; track other folders.".to_owned(),
            ),
            (
                "parent",
                vec![folder(&work)],
                format!("Tracked folder '{work}' contains the project's own folder."),
            ),
            (
                "duplicate",
                vec![folder(&api), folder(&format!("{api}/"))],
                format!("Tracked folder '{api}' is listed twice."),
            ),
            (
                "too-many",
                too_many,
                "A project tracks at most 128 added folders; 129 were given.".to_owned(),
            ),
            (
                "missing",
                vec![folder(&path_resolve(&[&work, "gone"]))],
                format!(
                    "'{}' is not a folder on this machine.",
                    path_resolve(&[&work, "gone"])
                ),
            ),
            (
                "file",
                vec![folder(&path_resolve(&[&work, "notes.txt"]))],
                format!(
                    "'{}' is not a folder on this machine.",
                    path_resolve(&[&work, "notes.txt"])
                ),
            ),
        ];
        for (key, folders, message) in &invalid {
            let error = service
                .normalize_tracked_folders(project_id, &app, folders, &[])
                .unwrap_err();
            assert!(
                matches!(&error, ProjectServiceError::Invalid(_)),
                "{key}: expected ProjectInvalidError, got {error:?}"
            );
            assert_eq!(&error.message(), message, "{key}");
        }
        let tracked = vec![
            folder(&api),
            folder(&path_resolve(&[&work, "app", "packages", "web"])),
        ];
        let created = service
            .normalize_tracked_folders(
                project_id,
                &app,
                &[folder(&format!("{api}/")), tracked[1].clone()],
                &[],
            )
            .unwrap();
        assert_eq!(created, tracked);

        // A folder already tracked may go missing; only one being added has to be there.
        std::fs::remove_dir_all(&api).unwrap();
        let kept = service
            .normalize_tracked_folders(project_id, &app, &tracked, &tracked)
            .unwrap();
        assert_eq!(kept, tracked);
        assert!(matches!(
            service.normalize_tracked_folders(project_id, &app, &tracked, &[]),
            Err(ProjectServiceError::Invalid(_))
        ));
        assert_eq!(
            service.normalize_tracked_folders(project_id, &app, &[], &tracked).unwrap(),
            Vec::<ProjectTrackedFolder>::new()
        );

        // A moved project lists the repositories of the folder it moved to, without being told.
        let (_moved_dir, moved) = real_dir();
        std::fs::create_dir_all(path_resolve(&[&moved, "web", ".git"])).unwrap();
        assert_eq!(
            service.with_discovered(&moved, &[]),
            vec![ProjectTrackedFolder {
                path: path_resolve(&[&moved, "web"]),
                name: "web".to_owned(),
                discovered: Some(true),
            }]
        );
    }

    #[tokio::test]
    async fn recreates_a_project_missing_folder_only_when_asked() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, base) = real_dir();
        let root = path_resolve(&[&base, "missing-folder"]);
        let error = service
            .normalize_workspace_root(Some("project:missing-folder"), &root, false)
            .unwrap_err();
        let ProjectServiceError::Operation(operation) = &error else {
            panic!("expected ProjectOperationError, got {error:?}");
        };
        assert_eq!(operation.operation, "normalize-workspace");
        assert_eq!(operation.project_id.as_deref(), Some("project:missing-folder"));
        assert_eq!(operation.workspace_root.as_deref(), Some(root.as_str()));
        assert!(!std::path::Path::new(&root).exists());

        let recreated = service
            .normalize_workspace_root(Some("project:missing-folder"), &root, true)
            .unwrap();
        assert_eq!(recreated, root);
        assert!(std::path::Path::new(&recreated).is_dir());
    }

    #[tokio::test]
    async fn commits_the_event_the_row_and_the_receipt_together_once_per_command_id() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:retry";
        let create = create_command("command:retry:create", project_id, "Retry", "/work/retry");
        service.commit(create.clone(), None, None).await.unwrap();
        service.commit(create, None, None).await.unwrap();
        let update = ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
            command_id: "command:retry:update".to_owned(),
            project_id: project_id.to_owned(),
            auto_pull: Some(true),
            ..ProjectMetaUpdateCommand::default()
        });
        service.commit(update.clone(), None, None).await.unwrap();
        service.commit(update, None, None).await.unwrap();

        let committed = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT events.sequence, events.event_type,
                           receipts.result_sequence AS receipt_sequence, receipts.status,
                           receipts.aggregate_kind
                         FROM orchestration_events AS events
                         JOIN orchestration_command_receipts AS receipts
                           ON receipts.command_id = events.command_id
                         WHERE events.stream_id = ?1
                         ORDER BY events.sequence",
                    )
                    .unwrap();
                let rows = statement
                    .query_map([project_id], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, String>(4)?,
                        ))
                    })
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                rows
            })
            .await;
        assert_eq!(
            committed
                .iter()
                .map(|(_, event_type, _, status, aggregate_kind)| {
                    (event_type.as_str(), status.as_str(), aggregate_kind.as_str())
                })
                .collect::<Vec<_>>(),
            vec![
                ("project.created", "accepted", "project"),
                ("project.meta-updated", "accepted", "project"),
            ]
        );
        for (sequence, _, receipt_sequence, _, _) in &committed {
            assert_eq!(receipt_sequence, sequence);
        }
        let row = service.read_row(project_id, false).await.unwrap().unwrap();
        assert!(row.auto_pull);
    }

    #[tokio::test]
    async fn replays_a_rejected_receipt_instead_of_re_planning_the_command() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:rejected";
        service
            .commit(
                create_command("command:rejected:create", project_id, "Rejected", "/work/rejected"),
                None,
                None,
            )
            .await
            .unwrap();
        let invalid_script = ProjectScript {
            id: "Not.Valid".to_owned(),
            name: "Invalid".to_owned(),
            command: "true".to_owned(),
            icon: "play".to_owned(),
            run_on_worktree_create: false,
            run_on_settle: None,
            stop_on_settle: None,
            r#async: None,
            preview_url: None,
            auto_open_preview: None,
        };
        let invalid = ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
            command_id: "command:rejected:script".to_owned(),
            project_id: project_id.to_owned(),
            scripts: Some(vec![invalid_script.clone()]),
            ..ProjectMetaUpdateCommand::default()
        });
        let first = service.commit(invalid.clone(), None, None).await.unwrap_err();
        assert!(
            matches!(&first, ProjectServiceError::Invalid(_)),
            "expected ProjectInvalidError, got {first:?}"
        );
        assert!(first.message().contains("Script IDs must be 1-24 lowercase letters"));
        let mut valid_script = invalid_script;
        valid_script.id = "valid".to_owned();
        let mut replayed_command = invalid.clone();
        if let ProjectCommand::MetaUpdate(ref mut command) = replayed_command {
            command.scripts = Some(vec![valid_script]);
        }
        let replayed = service.commit(replayed_command, None, None).await.unwrap_err();
        assert_eq!(replayed, first);
        let receipts = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT status, aggregate_id FROM orchestration_command_receipts
                         WHERE command_id = ?1",
                    )
                    .unwrap();
                let rows = statement
                    .query_map(["command:rejected:script"], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                rows
            })
            .await;
        assert_eq!(
            receipts,
            vec![("rejected".to_owned(), "project:rejected".to_owned())]
        );
        let events = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare("SELECT sequence FROM orchestration_events WHERE command_id = ?1")
                    .unwrap();
                let rows = statement
                    .query_map(["command:rejected:script"], |row| row.get::<_, i64>(0))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                rows
            })
            .await;
        assert!(events.is_empty());
        let row = service.read_row(project_id, false).await.unwrap().unwrap();
        assert_eq!(row.scripts, json!([]));
    }

    #[tokio::test]
    async fn rejects_a_workspace_another_active_project_holds() {
        let fixture = fixture();
        let service = &fixture.service;
        let other = "project:conflict:mover";
        service
            .commit(
                create_command("command:conflict:holder", "project:conflict:holder", "Holder", "/work/conflict"),
                None,
                None,
            )
            .await
            .unwrap();
        service
            .commit(
                create_command("command:conflict:mover", other, "Mover", "/work/conflict-mover"),
                None,
                None,
            )
            .await
            .unwrap();
        let mut move_command = update_command("command:conflict:move", other);
        if let ProjectCommand::MetaUpdate(ref mut command) = move_command {
            command.workspace_root = Some("/work/conflict".to_owned());
        }
        let moved = service.commit(move_command, None, None).await.unwrap_err();
        assert!(
            matches!(moved, ProjectServiceError::Conflict(_)),
            "expected ProjectConflictError, got {moved:?}"
        );
        let row = service.read_row(other, false).await.unwrap().unwrap();
        assert_eq!(row.workspace_root, "/work/conflict-mover");
    }

    #[tokio::test]
    async fn refuses_a_wsl_share_path_on_windows_and_allows_it_elsewhere() {
        let windows = fixture_with(true);
        let refused = windows
            .service
            .reject_wsl_share_path("project:wsl-share", "\\\\wsl$\\Ubuntu\\home\\ubuntu\\repo")
            .unwrap_err();
        assert!(
            matches!(&refused, ProjectServiceError::Invalid(_)),
            "expected ProjectInvalidError, got {refused:?}"
        );
        assert_eq!(
            refused.message(),
            "\\\\wsl$\\Ubuntu\\home\\ubuntu\\repo is inside WSL. Add it to the WSL backend instead of the Windows one."
        );
        let move_refused = windows
            .service
            .reject_wsl_share_path("project:wsl-share:mover", "\\\\wsl.localhost\\Ubuntu\\home\\ubuntu\\repo")
            .unwrap_err();
        assert!(matches!(move_refused, ProjectServiceError::Invalid(_)));
        assert!(
            windows
                .service
                .reject_wsl_share_path("project:wsl-share:plain", "C:\\work\\wsl-share-mover")
                .is_ok()
        );

        let linux = fixture_with(false);
        linux
            .service
            .reject_wsl_share_path("project:wsl-share:linux", "\\\\wsl.localhost\\Ubuntu\\home\\ubuntu\\repo")
            .unwrap();
    }

    #[tokio::test]
    async fn replays_a_workspace_conflict_after_the_workspace_frees_up() {
        let fixture = fixture();
        let service = &fixture.service;
        let holder = "project:freed:holder";
        service
            .commit(
                create_command("command:freed:holder", holder, "Holder", "/work/freed"),
                None,
                None,
            )
            .await
            .unwrap();
        let claim = create_command(
            "command:freed:claim",
            "project:freed:claim",
            "Claim",
            "/work/freed",
        );
        let first = service.commit(claim.clone(), None, None).await.unwrap_err();
        service
            .commit(delete_command("command:freed:delete", holder), None, None)
            .await
            .unwrap();
        let replayed = service.commit(claim, None, None).await.unwrap_err();
        assert_eq!(replayed, first);
        assert!(matches!(replayed, ProjectServiceError::Conflict(_)));
        assert!(
            service
                .read_row("project:freed:claim", true)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn returns_the_deleted_project_when_a_completed_delete_is_retried() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:delete-retry";
        service
            .commit(
                create_command("command:delete-retry:create", project_id, "Delete retry", "/work/delete-retry"),
                None,
                None,
            )
            .await
            .unwrap();
        service
            .commit(delete_command("command:delete-retry:delete", project_id), None, None)
            .await
            .unwrap();
        service
            .commit(delete_command("command:delete-retry:delete", project_id), None, None)
            .await
            .unwrap();
        let events = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT command_id FROM orchestration_events
                         WHERE stream_id = ?1 AND event_type = 'project.deleted'",
                    )
                    .unwrap();
                let rows = statement
                    .query_map([project_id], |row| row.get::<_, String>(0))
                    .unwrap()
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                rows
            })
            .await;
        assert_eq!(events, vec!["command:delete-retry:delete".to_owned()]);
    }

    #[tokio::test]
    async fn treats_a_deleted_project_as_missing_for_updates_and_new_deletes() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:deleted-target";
        service
            .commit(
                create_command("command:deleted-target:create", project_id, "Deleted target", "/work/deleted-target"),
                None,
                None,
            )
            .await
            .unwrap();
        service
            .commit(delete_command("command:deleted-target:delete", project_id), None, None)
            .await
            .unwrap();
        let again = service
            .commit(
                delete_command("command:deleted-target:delete-again", project_id),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(again, ProjectServiceError::NotFound(_)),
            "expected ProjectNotFoundError, got {again:?}"
        );
        assert_eq!(
            event_types(&fixture.sql, project_id).await,
            vec!["project.created".to_owned(), "project.deleted".to_owned()]
        );
    }

    #[tokio::test]
    async fn rolls_back_the_event_and_the_receipt_when_the_row_write_fails() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:atomic";
        fixture
            .sql
            .run(|connection| {
                connection
                    .execute_batch(
                        "CREATE TRIGGER fail_project_row BEFORE INSERT ON projection_projects
                         WHEN NEW.project_id = 'project:atomic'
                         BEGIN SELECT RAISE(ABORT, 'injected row failure'); END",
                    )
                    .unwrap();
            })
            .await;
        let input = create_command("command:atomic:create", project_id, "Atomic", "/work/atomic");
        let failure = service.commit(input.clone(), None, None).await.unwrap_err();
        assert!(
            matches!(failure, ProjectServiceError::Operation(_)),
            "expected ProjectOperationError, got {failure:?}"
        );
        let leftovers = fixture
            .sql
            .read(|connection| {
                connection
                    .query_row(
                        "SELECT
                           (SELECT COUNT(*) FROM orchestration_events WHERE command_id = ?1) +
                           (SELECT COUNT(*) FROM orchestration_command_receipts WHERE command_id = ?1) +
                           (SELECT COUNT(*) FROM projection_projects WHERE project_id = ?2) AS count",
                        rusqlite::params!["command:atomic:create", project_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap()
            })
            .await;
        assert_eq!(leftovers, 0);
        fixture
            .sql
            .run(|connection| {
                connection.execute_batch("DROP TRIGGER fail_project_row").unwrap();
            })
            .await;
        service.commit(input, None, None).await.unwrap();
        let row = service.read_row(project_id, false).await.unwrap().unwrap();
        assert_eq!(row.project_id, project_id);
    }

    #[tokio::test]
    async fn refuses_a_worktree_container_as_a_new_project_and_as_a_new_workspace_root() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, fixture_root) = real_dir();
        let source = path_resolve(&[&fixture_root, "source"]);
        let container = path_resolve(&[&fixture_root, "container"]);
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&container).unwrap();
        let git = |cwd: &str, args: &[&str]| {
            std::process::Command::new("git")
                .args(["-C", cwd, "-c", "user.email=t@t", "-c", "user.name=t"])
                .args(args)
                .output()
                .map(|output| output.status.success())
                .unwrap_or(false)
        };
        assert!(git(&source, &["init", "-b", "develop"]));
        std::fs::write(path_resolve(&[&source, "README.md"]), "readme\n").unwrap();
        assert!(git(&source, &["add", "README.md"]));
        assert!(git(&source, &["commit", "-m", "init"]));
        let bare = path_resolve(&[&container, ".bare"]);
        assert!(git(
            &fixture_root,
            &["clone", "--bare", source.as_str(), bare.as_str()]
        ));
        std::fs::write(path_resolve(&[&container, ".git"]), "gitdir: ./.bare\n").unwrap();
        assert!(git(&container, &["worktree", "add", "develop", "develop"]));

        // As cloned the container is bare; Initialize Git or a config edit clears core.bare.
        for core_bare in ["true", "false"] {
            assert!(git(&container, &["config", "core.bare", core_bare]));
            let rejected = service
                .reject_worktree_container("project:container", &container)
                .await
                .unwrap_err();
            assert!(
                matches!(&rejected, ProjectServiceError::Invalid(_)),
                "core.bare={core_bare}: expected ProjectInvalidError, got {rejected:?}"
            );
            assert!(rejected.message().contains("Add one of its worktrees"));
        }
        service
            .reject_worktree_container(
                "project:container:worktree",
                &path_resolve(&[&container, "develop"]),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn syncs_folders_found_on_disk_at_most_once_per_interval() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, root) = real_dir();
        let project_id = "project:folder-sync";
        service
            .commit(
                create_command("command:folder-sync:create", project_id, "Folder sync", &root),
                None,
                None,
            )
            .await
            .unwrap();
        let row = service.read_row(project_id, false).await.unwrap().unwrap();
        let api = path_resolve(&[&root, "api"]);
        std::fs::create_dir_all(path_resolve(&[&api, ".git"])).unwrap();
        service.sync_folders(row.clone()).await.unwrap();
        let synced = service.read_row(project_id, false).await.unwrap().unwrap();
        assert_eq!(
            synced.tracked_folders,
            json!([{ "path": api, "name": "api", "discovered": true }])
        );

        // Within the interval a new folder is not scanned.
        let web = path_resolve(&[&root, "web"]);
        std::fs::create_dir_all(path_resolve(&[&web, ".git"])).unwrap();
        service.sync_folders(synced.clone()).await.unwrap();
        let unchanged = service.read_row(project_id, false).await.unwrap().unwrap();
        assert_eq!(unchanged.tracked_folders, synced.tracked_folders);

        // After the interval the scan runs again and finds the new folder too.
        fixture
            .now
            .fetch_add(FOLDER_SYNC_INTERVAL_MS, Ordering::SeqCst);
        service.sync_folders(unchanged).await.unwrap();
        let rescanned = service.read_row(project_id, false).await.unwrap().unwrap();
        assert_eq!(
            rescanned.tracked_folders,
            json!([
                { "path": api, "name": "api", "discovered": true },
                { "path": web, "name": "web", "discovered": true },
            ])
        );
    }

    #[tokio::test]
    async fn hydrate_reads_enrichment_for_active_and_deleted_projects() {
        let fixture = fixture();
        let service = &fixture.service;
        let project_id = "project:hydrate";
        service
            .commit(
                create_command("command:hydrate:create", project_id, "Hydrate", "/work/hydrate"),
                None,
                None,
            )
            .await
            .unwrap();
        let row = service.read_row(project_id, false).await.unwrap().unwrap();
        let project = service.hydrate(&row).await;
        assert_eq!(project["id"], json!(project_id));
        assert_eq!(project["repositoryIdentity"], Value::Null);
        assert_eq!(project["faviconPath"], Value::Null);

        service
            .commit(delete_command("command:hydrate:delete", project_id), None, None)
            .await
            .unwrap();
        let deleted = service.read_row(project_id, true).await.unwrap().unwrap();
        let deleted_project = service.hydrate(&deleted).await;
        assert_eq!(deleted_project["id"], json!(project_id));
        assert_eq!(deleted_project["deletedAt"], json!(deleted.deleted_at));
    }
}
