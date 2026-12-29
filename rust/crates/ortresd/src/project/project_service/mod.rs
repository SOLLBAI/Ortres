#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/project/ProjectService.ts`: the one place that creates, changes and
//! deletes projects. `mod.rs` holds the types, the checks on a folder and `commit`; `rejection.rs`
//! the operations built on them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_orchestration::command_receipt_store::ProjectCommandReceiptV2;
use ortres_orchestration::event_sink::EventSinkWriteError;
use ortres_orchestration::event_sink::sql_context::SqlEventSink;
use ortres_orchestration::event_sink::write_effect::{
    CommitCommandInput, CommitCommandResult, CommitProjectCommandInput, CommitProjectCommandResult,
    CommitRejectedProjectCommandInput,
};
use ortres_orchestration::legacy_legacy_v1_thread_importer::LegacyV1ThreadImportError;
use ortres_orchestration::legacy_legacy_v1_thread_importer::chunks::LegacyV1ThreadImporter;
use ortres_orchestration::project_commands::{
    ProjectCommand, ProjectCommandState, ProjectIconOverride, ProjectMetaUpdateCommand, ProjectRow,
    ProjectScript, ProjectTrackedFolder, encode_project_command_rejection, plan_project_command,
};
use ortres_orchestration::sql_client::{Clock, SqlClient};
use ortres_orchestration::thread_command_executor::ThreadCommandExecutor;
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_shared::js_text::js_trim;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_store::control_reads::ControlReadError;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::project_store::{self, ProjectStoreCause, ProjectStoreV2Error};
use rusqlite::Connection;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::task::JoinSet;

use super::project_enrichment_service::{ProjectEnrichment, ProjectEnrichmentService};
use super::worktree_container::{IsWorktreeContainer, make_is_worktree_container};
use crate::known_workspaces::is_within_root;
use crate::node_dispatch::NodeRefusal;
use crate::workspace::workspace_folders::{
    HostFolderFileSystem, PROJECT_TRACKED_FOLDERS_MAX, ProjectFolders, discover_folders,
    merge_project_folders, project_folders, same_project_folders,
};
use crate::workspace_paths::{WorkspacePathsError, path_is_absolute, path_resolve};
use crate::worktrees_directory::make_is_managed_worktree_path;

pub(crate) mod defect;
mod rejection;

#[cfg(test)]
#[path = "deletion_tests.rs"]
mod deletion_tests;
#[cfg(test)]
pub(crate) mod test_fixture;
#[cfg(test)]
mod tests;

/// `ProjectCreateInput`. The payload's `defaultModelSelection` is left out: `create` reads
/// nothing from it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectCreateInput {
    pub command_id: String,
    pub project_id: String,
    pub title: String,
    pub workspace_root: String,
    pub create_workspace_root_if_missing: Option<bool>,
    pub scripts: Option<Vec<ProjectScript>>,
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
}

/// `ProjectUpdateInput`. `Some(None)` is a `null`, which clears the value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectUpdateInput {
    pub command_id: String,
    pub project_id: String,
    pub title: Option<String>,
    pub workspace_root: Option<String>,
    pub default_model_selection: Option<Option<Value>>,
    pub auto_pull: Option<bool>,
    pub project_icon: Option<Option<ProjectIconOverride>>,
    pub favicon_path: Option<Option<String>>,
    pub default_thread_env_mode: Option<Option<String>>,
    pub scripts: Option<Vec<ProjectScript>>,
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    pub create_workspace_root_if_missing: Option<bool>,
    /// Added to, and removed by path from, the list the project has when the update commits.
    pub track_folders: Option<Vec<ProjectTrackedFolder>>,
    pub untrack_folders: Option<Vec<String>>,
}

pub type ProjectBootstrapInput = ProjectCreateInput;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectDeleteInput {
    pub command_id: String,
    pub project_id: String,
    pub force: Option<bool>,
}

/// `Project` of `packages/contracts/src/project.ts`, in its order: agents read it as text.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub title: String,
    pub workspace_root: String,
    pub repository_identity: Option<Value>,
    pub favicon_path: Option<String>,
    pub project_icon: Option<ProjectIconOverride>,
    pub default_model_selection: Option<Value>,
    pub default_thread_env_mode: Option<String>,
    pub auto_pull: bool,
    pub scripts: Vec<ProjectScript>,
    pub tracked_folders: Vec<ProjectTrackedFolder>,
    pub pinned_at: Option<String>,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

/// `ProjectSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSnapshot {
    pub projects: Vec<Project>,
    pub updated_at: String,
}

/// What `listPage` answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectPage {
    pub projects: Vec<Project>,
    pub next_cursor: Option<usize>,
}

/// What `bootstrap` answers.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectBootstrapResult {
    pub project: Project,
    pub created: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectNotFoundError {
    pub project_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConflictError {
    pub project_id: String,
    pub workspace_root: String,
    pub conflicting_project_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectNotEmptyError {
    pub project_id: String,
}

/// A change the project's rules refuse, such as an invalid script ID: the caller's input is wrong,
/// nothing failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectInvalidError {
    pub project_id: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectOperation {
    NormalizeWorkspace,
    ReadProject,
    ListProjects,
    ListThreads,
    DeleteThread,
    DispatchProjectCommand,
}

impl ProjectOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NormalizeWorkspace => "normalize-workspace",
            Self::ReadProject => "read-project",
            Self::ListProjects => "list-projects",
            Self::ListThreads => "list-threads",
            Self::DeleteThread => "delete-thread",
            Self::DispatchProjectCommand => "dispatch-project-command",
        }
    }
}

#[derive(Debug)]
pub enum ProjectOperationCause {
    Store(ProjectStoreV2Error),
    EventSink(EventSinkWriteError),
    WorkspacePaths(WorkspacePathsError),
    LegacyImport(LegacyV1ThreadImportError),
    Projection(ControlReadError),
    /// The error of [`ServerSettingsService`].
    Settings(Value),
    Project(Box<ProjectServiceError>),
    Message(String),
}

impl From<ProjectStoreV2Error> for ProjectOperationCause {
    fn from(cause: ProjectStoreV2Error) -> Self {
        Self::Store(cause)
    }
}

impl From<EventSinkWriteError> for ProjectOperationCause {
    fn from(cause: EventSinkWriteError) -> Self {
        Self::EventSink(cause)
    }
}

impl From<WorkspacePathsError> for ProjectOperationCause {
    fn from(cause: WorkspacePathsError) -> Self {
        Self::WorkspacePaths(cause)
    }
}

impl From<LegacyV1ThreadImportError> for ProjectOperationCause {
    fn from(cause: LegacyV1ThreadImportError) -> Self {
        Self::LegacyImport(cause)
    }
}

impl From<ControlReadError> for ProjectOperationCause {
    fn from(cause: ControlReadError) -> Self {
        Self::Projection(cause)
    }
}

impl From<ProjectServiceError> for ProjectOperationCause {
    fn from(cause: ProjectServiceError) -> Self {
        Self::Project(Box::new(cause))
    }
}

impl From<String> for ProjectOperationCause {
    fn from(cause: String) -> Self {
        Self::Message(cause)
    }
}

impl From<&str> for ProjectOperationCause {
    fn from(cause: &str) -> Self {
        Self::Message(cause.to_owned())
    }
}

#[derive(Debug)]
pub struct ProjectOperationError {
    pub operation: ProjectOperation,
    pub project_id: Option<String>,
    pub workspace_root: Option<String>,
    pub cause: ProjectOperationCause,
}

#[derive(Debug)]
pub enum ProjectServiceError {
    NotFound(ProjectNotFoundError),
    Conflict(ProjectConflictError),
    NotEmpty(ProjectNotEmptyError),
    Invalid(ProjectInvalidError),
    Operation(ProjectOperationError),
    /// What Node's project service failed with, when it ran the command.
    Node(NodeRefusal),
}

impl ProjectServiceError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "ProjectNotFoundError",
            Self::Conflict(_) => "ProjectConflictError",
            Self::NotEmpty(_) => "ProjectNotEmptyError",
            Self::Invalid(_) => "ProjectInvalidError",
            Self::Operation(_) | Self::Node(_) => "ProjectOperationError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::NotFound(error) => format!("Project {} was not found.", error.project_id),
            Self::Conflict(error) => format!(
                "Workspace {} already belongs to project {}.",
                error.workspace_root, error.conflicting_project_id
            ),
            Self::NotEmpty(error) => format!("Project {} is not empty.", error.project_id),
            Self::Invalid(error) => error.detail.clone(),
            Self::Node(refusal) => refusal.message.clone(),
            Self::Operation(error) => format!(
                "Project operation '{}' failed{}.",
                error.operation.as_str(),
                (error.project_id.as_ref())
                    .map(|project_id| format!(" for {project_id}"))
                    .unwrap_or_default()
            ),
        }
    }
}

impl std::fmt::Display for ProjectServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectServiceError {}

type Outcome<T> = Result<T, ProjectServiceError>;

/// The `EventSinkV2` methods a project command goes through.
pub trait ProjectEventSink: Send + Sync {
    fn commit_project_command(
        &self,
        input: CommitProjectCommandInput,
    ) -> BoxFuture<'_, Result<CommitProjectCommandResult, EventSinkWriteError>>;

    fn commit_rejected_project_command(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> BoxFuture<'_, Result<ProjectCommandReceiptV2, EventSinkWriteError>>;

    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<CommitCommandResult, EventSinkWriteError>>;
}

impl ProjectEventSink for SqlEventSink {
    fn commit_project_command(
        &self,
        input: CommitProjectCommandInput,
    ) -> BoxFuture<'_, Result<CommitProjectCommandResult, EventSinkWriteError>> {
        Box::pin(SqlEventSink::commit_project_command(self, input))
    }

    fn commit_rejected_project_command(
        &self,
        input: CommitRejectedProjectCommandInput,
    ) -> BoxFuture<'_, Result<ProjectCommandReceiptV2, EventSinkWriteError>> {
        Box::pin(SqlEventSink::commit_rejected_project_command(self, input))
    }

    fn commit_command(
        &self,
        input: CommitCommandInput,
    ) -> BoxFuture<'_, Result<CommitCommandResult, EventSinkWriteError>> {
        Box::pin(SqlEventSink::commit_command(self, input))
    }
}

/// The `ServerSettingsService` methods this service calls, over `ServerSettings` and
/// `ServerSettingsPatch` as JSON.
pub trait ServerSettingsService: Send + Sync {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>>;
    fn update_settings(&self, patch: Value) -> BoxFuture<'_, Result<Value, Value>>;
}

/// `WorkspacePaths.normalizeWorkspaceRoot(workspaceRoot, { createIfMissing })`.
pub type NormalizeWorkspaceRoot =
    Arc<dyn Fn(&str, bool) -> Result<String, WorkspacePathsError> + Send + Sync>;

/// What `make` takes from its context.
#[derive(Clone)]
pub struct ProjectServiceDeps {
    /// Where the project rows and thread projections are read.
    pub sql: SqlClient,
    /// Must write through `sql`'s database.
    pub event_sink: Arc<dyn ProjectEventSink>,
    pub legacy_importer: Arc<LegacyV1ThreadImporter>,
    pub thread_commands: Arc<ThreadCommandExecutor>,
    pub project_enrichment: Arc<ProjectEnrichmentService>,
    pub server_settings: Arc<dyn ServerSettingsService>,
    pub normalize_workspace_root: NormalizeWorkspaceRoot,
    /// `Clock.currentTimeMillis`.
    pub now: Clock,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
    /// `HostProcess.isWindows`.
    pub is_windows: bool,
}

const FOLDER_SYNC_INTERVAL_MS: i64 = 30_000;

struct Inner {
    deps: ProjectServiceDeps,
    is_worktree_container: IsWorktreeContainer,
    project_locks: KeyedLock<String>,
    workspace_locks: KeyedLock<String>,
    folder_sync_due: Mutex<HashMap<String, i64>>,
}

/// `ProjectService`. Dropping it stops the folder syncs it started.
pub struct ProjectService {
    inner: Arc<Inner>,
    folder_syncs: Mutex<JoinSet<()>>,
}

/// `make`. Its methods must run inside a tokio runtime.
pub fn make(deps: ProjectServiceDeps) -> ProjectService {
    ProjectService {
        inner: Arc::new(Inner {
            deps,
            is_worktree_container: make_is_worktree_container(),
            project_locks: keyed_lock::make(),
            workspace_locks: keyed_lock::make(),
            folder_sync_due: Mutex::default(),
        }),
        folder_syncs: Mutex::default(),
    }
}

/// Runs file system calls off the runtime's own thread.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => match error.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            // The runtime is shutting down, so nothing polls this again.
            Err(_) => std::future::pending().await,
        },
    }
}

/// `makeIsManagedWorktreePath` with the settings as they are now.
pub(crate) async fn is_managed_worktree_path(
    server_settings: &dyn ServerSettingsService,
    worktrees_dir: &str,
    home_directory: &str,
    worktree_path: &str,
) -> bool {
    let settings = server_settings.get_settings().await.ok();
    let snapshot = settings.map(|settings| {
        let directory = settings["worktreesDirectory"].as_str().unwrap_or_default();
        let previous = (settings["previousWorktreesDirectories"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|directory| directory.as_str().map(str::to_owned));
        (directory.to_owned(), previous.collect::<Vec<_>>())
    });
    let worktrees_dir = worktrees_dir.to_owned();
    let home = home_directory.to_owned();
    let worktree_path = worktree_path.to_owned();
    blocking(move || {
        make_is_managed_worktree_path(&worktrees_dir, &home, || snapshot.clone())(&worktree_path)
    })
    .await
}

/// The row with its JSON columns as the types the planner takes.
fn project_row(
    operation: &'static str,
    row: project_store::ProjectRow,
) -> Result<ProjectRow, ProjectStoreV2Error> {
    fn column<T: DeserializeOwned>(
        operation: &'static str,
        name: &'static str,
        value: Value,
    ) -> Result<T, ProjectStoreV2Error> {
        serde_json::from_value(value).map_err(|_| ProjectStoreV2Error {
            operation,
            cause: ProjectStoreCause::StoredColumn(name),
        })
    }
    Ok(ProjectRow {
        project_id: row.project_id,
        title: row.title,
        has_custom_title: row.has_custom_title,
        workspace_root: row.workspace_root,
        default_model_selection: row.default_model_selection,
        default_thread_env_mode: row.default_thread_env_mode,
        auto_pull: row.auto_pull,
        favicon_path: row.favicon_path,
        project_icon: (row.project_icon)
            .map(|icon| column(operation, "project_icon_json", icon))
            .transpose()?,
        scripts: column(operation, "scripts_json", row.scripts)?,
        tracked_folders: column(operation, "tracked_folders_json", row.tracked_folders)?,
        pinned_at: row.pinned_at,
        archived_at: row.archived_at,
        created_at: row.created_at,
        updated_at: row.updated_at,
        deleted_at: row.deleted_at,
    })
}

fn to_project(row: ProjectRow, enrichment: ProjectEnrichment) -> Project {
    Project {
        id: row.project_id,
        title: row.title,
        workspace_root: row.workspace_root,
        repository_identity: enrichment.repository_identity,
        favicon_path: row.favicon_path.or(enrichment.favicon_path),
        default_model_selection: row.default_model_selection,
        default_thread_env_mode: row.default_thread_env_mode,
        auto_pull: row.auto_pull,
        project_icon: row.project_icon,
        scripts: row.scripts,
        tracked_folders: row.tracked_folders,
        pinned_at: row.pinned_at,
        archived_at: row.archived_at,
        created_at: row.created_at,
        updated_at: row.updated_at,
        deleted_at: row.deleted_at,
    }
}

fn operation_error(
    operation: ProjectOperation,
    project_id: Option<&str>,
    cause: impl Into<ProjectOperationCause>,
) -> ProjectServiceError {
    ProjectServiceError::Operation(ProjectOperationError {
        operation,
        project_id: project_id.map(str::to_owned),
        workspace_root: None,
        cause: cause.into(),
    })
}

fn invalid(project_id: &str, detail: String) -> ProjectServiceError {
    ProjectServiceError::Invalid(ProjectInvalidError {
        project_id: project_id.to_owned(),
        detail,
    })
}

/// `normalizeTrackedFolders`. Reads the disk.
fn normalize_tracked_folders(
    home_directory: &str,
    project_id: &str,
    workspace_root: &str,
    folders: &[ProjectTrackedFolder],
    known: &[ProjectTrackedFolder],
) -> Outcome<Vec<ProjectTrackedFolder>> {
    let mut normalized: Vec<ProjectTrackedFolder> = Vec::new();
    // The server finds the repositories inside the project folder itself; callers add the rest.
    for folder in folders
        .iter()
        .filter(|entry| entry.discovered != Some(true))
    {
        if !path_is_absolute(&folder.path) {
            let detail = format!("Tracked folder '{}' must be an absolute path.", folder.path);
            return Err(invalid(project_id, detail));
        }
        let folder_path = path_resolve(&[&folder.path]);
        if is_within_root(workspace_root, &folder_path) {
            let detail = if folder_path == workspace_root {
                "The project's own folder is always part of it; track other folders.".to_owned()
            } else {
                format!("Tracked folder '{folder_path}' contains the project's own folder.")
            };
            return Err(invalid(project_id, detail));
        }
        if normalized
            .iter()
            .any(|existing| existing.path == folder_path)
        {
            let detail = format!("Tracked folder '{folder_path}' is listed twice.");
            return Err(invalid(project_id, detail));
        }
        normalized.push(ProjectTrackedFolder {
            path: folder_path,
            name: folder.name.clone(),
            discovered: None,
        });
    }
    if normalized.len() > PROJECT_TRACKED_FOLDERS_MAX {
        let detail = format!(
            "A project tracks at most {PROJECT_TRACKED_FOLDERS_MAX} added folders; {} were given.",
            normalized.len()
        );
        return Err(invalid(project_id, detail));
    }
    // Only a folder being added has to be there: one already tracked may have gone missing since.
    for folder in normalized
        .iter()
        .filter(|folder| !known.iter().any(|existing| existing.path == folder.path))
    {
        if !std::fs::metadata(&folder.path).is_ok_and(|info| info.is_dir()) {
            let detail = format!("'{}' is not a folder on this machine.", folder.path);
            return Err(invalid(project_id, detail));
        }
    }
    let project = ProjectFolders {
        workspace_root: workspace_root.to_owned(),
        tracked_folders: normalized,
    };
    Ok(project_folders(
        &HostFolderFileSystem,
        home_directory,
        &project,
    ))
}

type Refine<'a> = Box<
    dyn FnOnce(Option<ProjectRow>) -> BoxFuture<'a, Outcome<Option<ProjectCommand>>> + Send + 'a,
>;

/// What `planAndCommit` leaves with the locks held.
enum Planned {
    Receipt(ProjectCommandReceiptV2),
    /// `refine` refused, which `commit` answers as it is.
    Refused(ProjectServiceError),
    Nothing,
}

impl Inner {
    fn now_iso(&self) -> String {
        format_iso_millis((self.deps.now)())
    }

    async fn store<T>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T, ProjectStoreV2Error>,
    ) -> Result<T, ProjectStoreV2Error> {
        self.deps.sql.read(read).await
    }

    async fn read_row(
        &self,
        project_id: &str,
        include_deleted: bool,
    ) -> Outcome<Option<ProjectRow>> {
        self.store(|connection| {
            project_store::get_project(connection, project_id, include_deleted)?
                .map(|row| project_row("get", row))
                .transpose()
        })
        .await
        .map_err(|cause| operation_error(ProjectOperation::ReadProject, Some(project_id), cause))
    }

    async fn find_active_by_workspace_root(
        &self,
        workspace_root: &str,
    ) -> Result<Option<ProjectRow>, ProjectStoreV2Error> {
        self.store(|connection| {
            project_store::find_active_project_by_workspace_root(connection, workspace_root)?
                .map(|row| project_row("findActiveByWorkspaceRoot", row))
                .transpose()
        })
        .await
    }

    /// `syncFolders`. Clients read `trackedFolders` off the project, so the stored list is brought
    /// back in step with the disk when a project is read, at most every
    /// [`FOLDER_SYNC_INTERVAL_MS`]. Server work reads the disk itself.
    async fn sync_folders(&self, row: ProjectRow) -> Outcome<()> {
        let now = (self.deps.now)();
        {
            let mut due = (self.folder_sync_due.lock()).unwrap_or_else(PoisonError::into_inner);
            if due.get(&row.project_id).is_some_and(|due| *due > now) {
                return Ok(());
            }
            due.insert(row.project_id.clone(), now + FOLDER_SYNC_INTERVAL_MS);
        }
        let home = self.deps.home_directory.clone();
        let root = row.workspace_root.clone();
        let discovered =
            blocking(move || discover_folders(&HostFolderFileSystem, &home, &root)).await;
        let merged = merge_project_folders(discovered.clone(), &row.tracked_folders);
        if same_project_folders(&merged, &row.tracked_folders) {
            return Ok(());
        }
        let command = ProjectMetaUpdateCommand {
            command_id: format!("project-folders:{}:{now}", row.project_id),
            project_id: row.project_id.clone(),
            ..Default::default()
        };
        let initial = ProjectCommand::MetaUpdate(command.clone());
        // `row` was read before the scan: an update since then may have added or removed a folder.
        let refine: Refine<'_> = Box::new(move |current| {
            let refined = current
                .filter(|current| {
                    current.deleted_at.is_none() && current.workspace_root == row.workspace_root
                })
                .and_then(|current| {
                    let tracked = merge_project_folders(discovered, &current.tracked_folders);
                    (!same_project_folders(&tracked, &current.tracked_folders)).then(|| {
                        ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
                            tracked_folders: Some(tracked),
                            ..command
                        })
                    })
                });
            Box::pin(async move { Ok(refined) })
        });
        self.commit(initial, Some(refine), None).await
    }

    async fn normalize_workspace_root(
        &self,
        project_id: Option<&str>,
        workspace_root: &str,
        create_if_missing: bool,
    ) -> Outcome<String> {
        let normalize = Arc::clone(&self.deps.normalize_workspace_root);
        let root = workspace_root.to_owned();
        blocking(move || normalize(&root, create_if_missing))
            .await
            .map_err(|cause| {
                ProjectServiceError::Operation(ProjectOperationError {
                    operation: ProjectOperation::NormalizeWorkspace,
                    project_id: project_id.map(str::to_owned),
                    workspace_root: Some(workspace_root.to_owned()),
                    cause: cause.into(),
                })
            })
    }

    async fn reject_worktree_container(
        &self,
        project_id: &str,
        workspace_root: &str,
    ) -> Outcome<()> {
        let is_container = self
            .is_worktree_container
            .is_worktree_container(workspace_root);
        if !is_container.await {
            return Ok(());
        }
        Err(invalid(
            project_id,
            format!(
                "{workspace_root} holds a repository's worktrees but is not a checkout itself. Add one of its worktrees as the project instead."
            ),
        ))
    }

    async fn normalize_tracked_folders(
        &self,
        project_id: &str,
        workspace_root: &str,
        folders: Vec<ProjectTrackedFolder>,
        known: Vec<ProjectTrackedFolder>,
    ) -> Outcome<Vec<ProjectTrackedFolder>> {
        let home = self.deps.home_directory.clone();
        let project_id = project_id.to_owned();
        let root = workspace_root.to_owned();
        blocking(move || normalize_tracked_folders(&home, &project_id, &root, &folders, &known))
            .await
    }

    /// `rejectWslSharePath`. Git for Windows can't trust an index written inside the distro and
    /// rereads every file across the share, so git status can hit its timeout. Checked before
    /// normalizing, which already stats the share.
    fn reject_wsl_share_path(&self, project_id: &str, workspace_root: &str) -> Outcome<()> {
        if !ortres_paths::is_wsl_share_path(workspace_root) || !self.deps.is_windows {
            return Ok(());
        }
        Err(invalid(
            project_id,
            format!(
                "{} is inside WSL. Add it to the WSL backend instead of the Windows one.",
                js_trim(workspace_root)
            ),
        ))
    }

    /// `commit`. `refine` decides the command from the row as it is under the project's lock;
    /// `None` commits nothing. It must keep the command's type and workspace root, which pick the
    /// locks. `on_committed` runs under the same locks only when this call commits, so retries
    /// skip it and writes keep the commit order.
    async fn commit(
        &self,
        initial: ProjectCommand,
        refine: Option<Refine<'_>>,
        on_committed: Option<BoxFuture<'_, Outcome<()>>>,
    ) -> Outcome<()> {
        let project_id = initial.project_id().to_owned();
        let command_id = initial.command_id().to_owned();
        let command_type = initial.command_type();
        let workspace_root = match &initial {
            ProjectCommand::Create(command) => Some(command.workspace_root.clone()),
            ProjectCommand::MetaUpdate(command) => command.workspace_root.clone(),
            ProjectCommand::Delete(_) => None,
        };
        let plan_and_commit =
            self.plan_and_commit(initial, workspace_root.as_deref(), refine, on_committed);
        let locked = async {
            match &workspace_root {
                Some(root) => {
                    self.workspace_locks
                        .with_lock(root.clone(), plan_and_commit)
                        .await
                }
                None => plan_and_commit.await,
            }
        };
        let receipt = match self
            .project_locks
            .with_lock(project_id.clone(), locked)
            .await
            .map_err(|cause| dispatch_error(&project_id, cause))?
        {
            Planned::Nothing => return Ok(()),
            Planned::Refused(refused) => return Err(refused),
            Planned::Receipt(receipt) => receipt,
        };
        rejection::settle(&project_id, &command_id, command_type, receipt)
    }

    async fn plan_and_commit(
        &self,
        initial: ProjectCommand,
        workspace_root: Option<&str>,
        refine: Option<Refine<'_>>,
        on_committed: Option<BoxFuture<'_, Outcome<()>>>,
    ) -> Result<Planned, ProjectOperationCause> {
        let project_id = initial.project_id().to_owned();
        let project = self.read_row(&project_id, true).await?;
        let command = match refine {
            None => initial,
            Some(refine) => match refine(project.clone()).await {
                Err(refused) => return Ok(Planned::Refused(refused)),
                Ok(None) => return Ok(Planned::Nothing),
                Ok(Some(command)) => command,
            },
        };
        let workspace_owner = match workspace_root {
            None => None,
            Some(root) => self
                .find_active_by_workspace_root(root)
                .await
                .map_err(|cause| dispatch_error(&project_id, cause))?,
        };
        let now = self.now_iso();
        let event_id = allocate::event(allocate::EventInput {
            thread_id: None,
            command_id: Some(command.command_id()),
            provider_session_id: None,
        });
        let state = ProjectCommandState {
            project,
            workspace_owner,
        };
        let command_id = command.command_id().to_owned();
        let command_type = command.command_type().to_owned();
        let event = match plan_project_command(&command, &state, &event_id, &now) {
            Ok(event) => event,
            Err(refused) => {
                let input = CommitRejectedProjectCommandInput {
                    command_id,
                    project_id,
                    command_type,
                    rejected_at: now,
                    error: encode_project_command_rejection(&refused),
                };
                let receipt = self.deps.event_sink.commit_rejected_project_command(input);
                return Ok(Planned::Receipt(receipt.await?));
            }
        };
        let input = CommitProjectCommandInput {
            command_id,
            project_id,
            command_type,
            accepted_at: now,
            event: serde_json::to_value(event).map_err(|cause| cause.to_string())?,
        };
        let CommitProjectCommandResult { receipt, committed } =
            self.deps.event_sink.commit_project_command(input).await?;
        if let Some(on_committed) = on_committed.filter(|_| committed) {
            on_committed.await?;
        }
        Ok(Planned::Receipt(receipt))
    }
}

fn dispatch_error(
    project_id: &str,
    cause: impl Into<ProjectOperationCause>,
) -> ProjectServiceError {
    operation_error(
        ProjectOperation::DispatchProjectCommand,
        Some(project_id),
        cause,
    )
}

impl ProjectService {
    /// `hydrate`.
    fn hydrate(&self, row: ProjectRow) -> Project {
        let enrichment = &self.inner.deps.project_enrichment;
        let enrichment = if row.deleted_at.is_none() {
            self.fork_folder_sync(row.clone());
            enrichment.get_available(&row.workspace_root)
        } else {
            enrichment.peek(&row.workspace_root)
        };
        to_project(row, enrichment)
    }

    /// The sync that a read starts, for the reads of Node's own service.
    pub async fn sync_folders(&self, project_id: &str) -> Outcome<()> {
        match self.inner.read_row(project_id, false).await? {
            Some(row) => self.inner.sync_folders(row).await,
            None => Ok(()),
        }
    }

    fn fork_folder_sync(&self, row: ProjectRow) {
        let inner = Arc::clone(&self.inner);
        let mut syncs = (self.folder_syncs.lock()).unwrap_or_else(PoisonError::into_inner);
        while syncs.try_join_next().is_some() {}
        syncs.spawn(async move {
            let project_id = row.project_id.clone();
            if let Err(cause) = inner.sync_folders(row).await {
                tracing::warn!(project_id, ?cause, "Failed to sync a project's folders");
            }
        });
    }
}
