#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `apps/server/src/project/ProjectService.ts` lines 466–923: the service operations built on
//! the shared types and `commit` in `mod.rs`. `serverSettings` and the gateable `threadProjections`
//! service are not ported yet, so the settings writes they drive are left out (see `NOT DONE`).

use std::collections::HashSet;
use std::sync::Arc;

use ortres_orchestration::command_receipt_store::CommandReceiptV2Status;
use ortres_orchestration::effect_outbox::PendingOrchestrationEffectV2;
use ortres_orchestration::event_sink::write_effect::CommitCommandInput;
use ortres_orchestration::project_commands::{
    ProjectCommand, ProjectCreateCommand, ProjectDeleteCommand, ProjectMetaUpdateCommand,
    ProjectTrackedFolder,
};
use ortres_orchestration::thread_deletion::plan_thread_deletion;
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_store::payload_scalars::{format_iso_millis, iso_millis};
use ortres_store::project_store::{self, ProjectRow};
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_attachment_ids::{
    RenderAttachmentIds, RenderItem, get_thread_attachment_ids,
};
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use ortres_store::tool_output_attachments::thread_html_render_attachment_ids;
use serde_json::{Value, json};

use crate::workspace_paths::path_resolve;

use super::{
    ProjectBootstrapInput, ProjectCommandRefine, ProjectCreateInput, ProjectDeleteInput,
    ProjectNotEmptyError, ProjectNotFoundError, ProjectOperationError, ProjectService,
    ProjectServiceError, ProjectUpdateInput, decode_row, operation_error, sink_cause,
};

impl ProjectService {
    /// `readCommitted`.
    pub async fn read_committed(
        self: &Arc<Self>,
        project_id: &str,
    ) -> Result<Value, ProjectServiceError> {
        let Some(row) = self.read_row(project_id, true).await? else {
            return Err(ProjectServiceError::Operation(ProjectOperationError {
                operation: "read-project".to_owned(),
                project_id: Some(project_id.to_owned()),
                workspace_root: None,
                cause: json!("The accepted project command did not produce a project row."),
            }));
        };
        Ok(self.hydrate(&row).await)
    }

    /// `getById`.
    pub async fn get_by_id(
        self: &Arc<Self>,
        project_id: &str,
        include_deleted: Option<bool>,
    ) -> Result<Option<Value>, ProjectServiceError> {
        let row = self
            .read_row(project_id, include_deleted.unwrap_or(false))
            .await?;
        Ok(match row {
            Some(row) => Some(self.hydrate(&row).await),
            None => None,
        })
    }

    /// `workspaceScanDirectory`.
    pub async fn workspace_scan_directory(self: &Arc<Self>, cwd: &str) -> String {
        if self.file_system.exists(cwd) {
            return cwd.to_owned();
        }
        if !(self.is_managed_worktree_path)(cwd) {
            return cwd.to_owned();
        }
        let options = ShellRowOptions {
            worktree_path: Some(cwd.to_owned()),
            ..ShellRowOptions::default()
        };
        let snapshot = self
            .sql
            .read(|connection| get_shell_snapshot(connection, &options))
            .await;
        let Some(snapshot) = snapshot else {
            return cwd.to_owned();
        };
        let thread = ["threads", "archivedThreads"]
            .into_iter()
            .filter_map(|key| snapshot.get(key).and_then(Value::as_array))
            .flatten()
            .find(|candidate| {
                candidate
                    .get("branch")
                    .is_some_and(|branch| !branch.is_null())
            });
        let Some(thread) = thread else {
            return cwd.to_owned();
        };
        let Some(project_id) = thread.get("projectId").and_then(Value::as_str) else {
            return cwd.to_owned();
        };
        match self.read_row(project_id, false).await {
            Ok(Some(row)) => row.workspace_root,
            _ => cwd.to_owned(),
        }
    }

    /// `getByWorkspaceRoot`.
    pub async fn get_by_workspace_root(
        self: &Arc<Self>,
        workspace_root: &str,
        include_deleted: Option<bool>,
    ) -> Result<Option<Value>, ProjectServiceError> {
        let normalized = self.normalize_workspace_root(None, workspace_root, false)?;
        let list_error = |cause: Value| operation_error("list-projects", None, cause);
        let row = if include_deleted == Some(true) {
            let rows = self
                .sql
                .read(|connection| project_store::list_projects(connection, None, true))
                .await
                .map_err(|cause| list_error(json!(cause.to_string())))?;
            rows.into_iter()
                .find(|row| row.workspace_root == normalized)
        } else {
            self.sql
                .read(|connection| {
                    project_store::find_active_project_by_workspace_root(connection, &normalized)
                })
                .await
                .map_err(|cause| list_error(json!(cause.to_string())))?
        };
        Ok(match row {
            Some(row) => Some(self.hydrate(&row).await),
            None => None,
        })
    }

    /// `create`.
    pub async fn create(
        self: &Arc<Self>,
        input: ProjectCreateInput,
    ) -> Result<Value, ProjectServiceError> {
        self.reject_wsl_share_path(&input.project_id, &input.workspace_root)?;
        let workspace_root = self.normalize_workspace_root(
            Some(&input.project_id),
            &input.workspace_root,
            input.create_workspace_root_if_missing.unwrap_or(false),
        )?;
        self.reject_worktree_container(&input.project_id, &workspace_root)
            .await?;
        let tracked_folders = self.normalize_tracked_folders(
            &input.project_id,
            &workspace_root,
            input.tracked_folders.as_deref().unwrap_or(&[]),
            &[],
        )?;
        self.commit(
            ProjectCommand::Create(ProjectCreateCommand {
                command_id: input.command_id.clone(),
                project_id: input.project_id.clone(),
                title: input.title.clone(),
                workspace_root: workspace_root.clone(),
                scripts: input.scripts.clone(),
                tracked_folders: Some(tracked_folders),
            }),
            None,
            None,
        )
        .await?;
        self.project_enrichment.invalidate([workspace_root.as_str()]);
        self.read_committed(&input.project_id).await
    }

    /// `update`.
    pub async fn update(
        self: &Arc<Self>,
        input: ProjectUpdateInput,
    ) -> Result<Value, ProjectServiceError> {
        let Some(existing) = self.read_row(&input.project_id, false).await? else {
            return Err(ProjectServiceError::NotFound(ProjectNotFoundError {
                project_id: input.project_id.clone(),
            }));
        };
        let previous_root = existing.workspace_root.clone();
        if let Some(workspace_root) = input.workspace_root.as_deref()
            && workspace_root != previous_root.as_str()
        {
            self.reject_wsl_share_path(&input.project_id, workspace_root)?;
        }
        let workspace_root = match input.workspace_root.as_deref() {
            None => previous_root.clone(),
            Some(workspace_root) => self.normalize_workspace_root(
                Some(&input.project_id),
                workspace_root,
                input.create_workspace_root_if_missing.unwrap_or(false),
            )?,
        };
        if workspace_root != previous_root {
            self.reject_worktree_container(&input.project_id, &workspace_root)
                .await?;
        }
        let command = ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
            command_id: input.command_id.clone(),
            project_id: input.project_id.clone(),
            title: input.title.clone(),
            workspace_root: if workspace_root == previous_root {
                None
            } else {
                Some(workspace_root.clone())
            },
            default_model_selection: input.default_model_selection.clone(),
            default_thread_env_mode: input.default_thread_env_mode.clone(),
            auto_pull: input.auto_pull,
            favicon_path: input.favicon_path.clone(),
            project_icon: input.project_icon.clone(),
            scripts: input.scripts.clone(),
            tracked_folders: None,
            pinned: input.pinned,
            archived: input.archived,
        });
        let service = Arc::clone(self);
        let project_id = input.project_id.clone();
        let initial_for_refine = command.clone();
        let tracked_folders_input = input.tracked_folders.clone();
        let track_folders_input = input.track_folders.clone();
        let untrack_folders_input = input.untrack_folders.clone();
        let refine: ProjectCommandRefine = Box::new(move |current| {
            Box::pin(async move {
                let Some(current) = current else {
                    return Ok(Some(initial_for_refine));
                };
                if current.deleted_at.is_some() {
                    return Ok(Some(initial_for_refine));
                }
                let root = match &initial_for_refine {
                    ProjectCommand::MetaUpdate(command) => command
                        .workspace_root
                        .clone()
                        .unwrap_or_else(|| current.workspace_root.clone()),
                    _ => current.workspace_root.clone(),
                };
                let untracked: HashSet<String> = untrack_folders_input
                    .iter()
                    .flatten()
                    .map(|entry| path_resolve(&[entry.as_str()]))
                    .collect();
                let tracking = track_folders_input.clone().unwrap_or_default();
                if tracked_folders_input.is_none()
                    && untracked.is_empty()
                    && tracking.is_empty()
                    && root == current.workspace_root
                {
                    return Ok(Some(initial_for_refine));
                }
                let current_tracked: Vec<ProjectTrackedFolder> =
                    decode_row(&project_id, current.tracked_folders)?;
                let listed = tracked_folders_input
                    .clone()
                    .unwrap_or_else(|| current_tracked.clone());
                let kept: Vec<ProjectTrackedFolder> = listed
                    .into_iter()
                    .filter(|folder| {
                        folder.discovered != Some(true)
                            && !untracked.contains(&path_resolve(&[&folder.path]))
                    })
                    .collect();
                let added: Vec<ProjectTrackedFolder> = tracking
                    .into_iter()
                    .filter(|folder| {
                        let resolved = path_resolve(&[&folder.path]);
                        !kept
                            .iter()
                            .any(|entry| path_resolve(&[&entry.path]) == resolved)
                    })
                    .collect();
                let mut combined = kept;
                combined.extend(added);
                let tracked_folders = service.normalize_tracked_folders(
                    &project_id,
                    &root,
                    &combined,
                    &current_tracked,
                )?;
                let mut refined = initial_for_refine;
                if let ProjectCommand::MetaUpdate(ref mut command) = refined {
                    command.tracked_folders = Some(tracked_folders);
                }
                Ok(Some(refined))
            })
        });
        self.commit(command, Some(refine), None).await?;
        if workspace_root != previous_root || input.favicon_path.is_some() {
            self.project_enrichment
                .invalidate([previous_root.as_str(), workspace_root.as_str()]);
        }
        self.read_committed(&input.project_id).await
    }

    /// `bootstrap`.
    pub async fn bootstrap(
        self: &Arc<Self>,
        input: ProjectBootstrapInput,
    ) -> Result<Value, ProjectServiceError> {
        let existing = self
            .get_by_workspace_root(&input.workspace_root, None)
            .await?;
        if let Some(project) = existing {
            return Ok(json!({ "project": project, "created": false }));
        }
        let project = self.create(input).await?;
        Ok(json!({ "project": project, "created": true }))
    }

    /// `deleteChildThread`.
    async fn delete_child_thread(
        self: &Arc<Self>,
        input: &ProjectDeleteInput,
        thread_id: &str,
    ) -> Result<(), ProjectServiceError> {
        let delete_error = |cause: Value| {
            operation_error("delete-thread", Some(&input.project_id), cause)
        };
        self.legacy_importer
            .ensure_transcript(thread_id)
            .await
            .map_err(|cause| delete_error(json!(cause.message())))?;
        let projection = self
            .sql
            .read(|connection| read_thread_projection(connection, thread_id))
            .await
            .map_err(|cause| delete_error(json!(cause.to_string())))?;
        let projection = match projection {
            ThreadProjectionRead::Projection(projection) => projection,
            ThreadProjectionRead::ThreadNotFound(id) => {
                return Err(delete_error(json!({ "threadId": id })));
            }
            ThreadProjectionRead::ReadError(id) => {
                return Err(delete_error(json!({ "threadId": id })));
            }
            ThreadProjectionRead::HandBack => return Err(delete_error(json!({ "threadId": thread_id }))),
        };
        let thread = &projection["thread"];
        let deleted = match thread.get("deletedAt") {
            Some(value) if value.is_null() => false,
            _ => true,
        };
        if deleted
            || thread.get("projectId").and_then(Value::as_str)
                != Some(input.project_id.as_str())
        {
            return Ok(());
        }
        let command_id = format!("{}:delete-thread:{}", input.command_id, thread_id);
        let command = json!({
            "type": "thread.delete",
            "commandId": command_id,
            "threadId": thread_id,
        });
        let now = format_iso_millis((self.now)());
        let render_fn = |thread_id: &str, items: &[RenderItem]| {
            thread_html_render_attachment_ids(thread_id, items)
        };
        let render: RenderAttachmentIds<'_> = &render_fn;
        let attachment_ids = self
            .sql
            .read(|connection| {
                get_thread_attachment_ids(connection, thread_id, false, render)
            })
            .await
            .ok_or_else(|| delete_error(json!({ "threadId": thread_id })))?;
        let plan = plan_thread_deletion(
            &command,
            &projection,
            &attachment_ids,
            now.clone(),
            |thread_id, command_id| {
                Ok(allocate::event(allocate::EventInput {
                    thread_id: Some(thread_id),
                    command_id: Some(command_id),
                    provider_session_id: None,
                }))
            },
        )
        .map_err(|cause| delete_error(json!(cause)))?;
        let effects = plan
            .effects
            .into_iter()
            .map(serde_json::from_value::<PendingOrchestrationEffectV2>)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|cause| delete_error(json!(cause.to_string())))?;
        let committed = self
            .event_sink
            .commit_command(CommitCommandInput {
                command_id: command_id.clone(),
                thread_id: thread_id.to_owned(),
                command_type: "thread.delete".to_owned(),
                accepted_at: now,
                events: plan.events,
                effects,
                cancel_unsettled_effects: None,
                update_delegated_completion_only_run_id: None,
            })
            .await
            .map_err(|cause| delete_error(sink_cause(&cause)))?;
        if committed.receipt.thread_id != thread_id
            || committed.receipt.command_type != "thread.delete"
        {
            return Err(delete_error(json!(
                "The thread deletion command ID belongs to a different command."
            )));
        }
        if committed.receipt.status == CommandReceiptV2Status::Rejected {
            return Err(delete_error(json!(committed
                .receipt
                .error
                .clone()
                .unwrap_or_else(|| "Thread deletion was previously rejected.".to_owned()))));
        }
        Ok(())
    }

    /// `deleteChildThreads`.
    async fn delete_child_threads(
        self: &Arc<Self>,
        input: &ProjectDeleteInput,
    ) -> Result<(), ProjectServiceError> {
        let options = ShellRowOptions {
            project_id: Some(input.project_id.clone()),
            ..ShellRowOptions::default()
        };
        let snapshot = self
            .sql
            .read(|connection| get_shell_snapshot(connection, &options))
            .await
            .ok_or_else(|| {
                operation_error(
                    "list-threads",
                    Some(&input.project_id),
                    json!({ "projectId": input.project_id }),
                )
            })?;
        let mut project_threads: Vec<Value> = ["threads", "archivedThreads"]
            .into_iter()
            .filter_map(|key| snapshot.get(key).and_then(Value::as_array))
            .flatten()
            .cloned()
            .collect();
        project_threads.sort_by(|left, right| {
            let left_time = left
                .get("createdAt")
                .and_then(Value::as_str)
                .and_then(iso_millis)
                .unwrap_or(0);
            let right_time = right
                .get("createdAt")
                .and_then(Value::as_str)
                .and_then(iso_millis)
                .unwrap_or(0);
            right_time.cmp(&left_time)
        });
        if !project_threads.is_empty() && input.force != Some(true) {
            return Err(ProjectServiceError::NotEmpty(ProjectNotEmptyError {
                project_id: input.project_id.clone(),
            }));
        }
        for thread in project_threads {
            let Some(thread_id) = thread.get("id").and_then(Value::as_str).map(str::to_owned)
            else {
                continue;
            };
            let service = Arc::clone(self);
            let delete_input = input.clone();
            let delete_thread_id = thread_id.clone();
            let result = self
                .thread_commands
                .with_deletion_lock(self.thread_commands.with_lock(thread_id, async move {
                    service
                        .delete_child_thread(&delete_input, &delete_thread_id)
                        .await
                }))
                .await;
            result?;
        }
        Ok(())
    }

    /// `deleteProject`.
    pub async fn delete_project(
        self: &Arc<Self>,
        input: ProjectDeleteInput,
    ) -> Result<Value, ProjectServiceError> {
        let Some(existing) = self.read_row(&input.project_id, true).await? else {
            return Err(ProjectServiceError::NotFound(ProjectNotFoundError {
                project_id: input.project_id.clone(),
            }));
        };
        let is_first_delete = existing.deleted_at.is_none();
        if is_first_delete {
            self.delete_child_threads(&input).await?;
        }
        self.commit(
            ProjectCommand::Delete(ProjectDeleteCommand {
                command_id: input.command_id.clone(),
                project_id: input.project_id.clone(),
            }),
            None,
            None,
        )
        .await?;
        self.project_enrichment
            .invalidate([existing.workspace_root.as_str()]);
        self.read_committed(&input.project_id).await
    }

    /// `enrichShell`.
    fn enrich_shell(&self, mut shell: Value) -> Value {
        let workspace_root = shell
            .get("workspaceRoot")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let enrichment = self.project_enrichment.get_available(&workspace_root);
        if let Some(object) = shell.as_object_mut() {
            object.insert(
                "repositoryIdentity".to_owned(),
                json!(enrichment.repository_identity),
            );
        }
        shell
    }

    /// `getShell`.
    pub async fn get_shell(
        self: &Arc<Self>,
        project_id: &str,
    ) -> Result<Option<Value>, ProjectServiceError> {
        let shell = self
            .sql
            .read(|connection| project_store::get_project_shell(connection, project_id))
            .await
            .map_err(|cause| {
                operation_error("read-project", Some(project_id), json!(cause.to_string()))
            })?;
        Ok(shell.map(|shell| self.enrich_shell(shell)))
    }

    /// `listShells`.
    pub async fn list_shells(
        self: &Arc<Self>,
        project_ids: Option<&[String]>,
    ) -> Result<Vec<Value>, ProjectServiceError> {
        let shells = self
            .sql
            .read(|connection| project_store::list_project_shells(connection, project_ids))
            .await
            .map_err(|cause| operation_error("list-projects", None, json!(cause.to_string())))?;
        Ok(shells
            .into_iter()
            .map(|shell| self.enrich_shell(shell))
            .collect())
    }

    /// `listRows`.
    async fn list_rows(self: &Arc<Self>) -> Result<Vec<ProjectRow>, ProjectServiceError> {
        self.sql
            .read(|connection| project_store::list_projects(connection, None, false))
            .await
            .map_err(|cause| operation_error("list-projects", None, json!(cause.to_string())))
    }

    /// `snapshot`.
    pub async fn snapshot(self: &Arc<Self>) -> Result<Value, ProjectServiceError> {
        let rows = self.list_rows().await?;
        let mut projects = Vec::with_capacity(rows.len());
        for row in &rows {
            projects.push(self.hydrate(row).await);
        }
        let updated_at = format_iso_millis((self.now)());
        Ok(json!({ "projects": projects, "updatedAt": updated_at }))
    }

    /// `listPage`.
    pub async fn list_page(
        self: &Arc<Self>,
        cursor: usize,
        limit: usize,
    ) -> Result<Value, ProjectServiceError> {
        let rows: Vec<ProjectRow> = self
            .list_rows()
            .await?
            .into_iter()
            .filter(|project| project.deleted_at.is_none())
            .collect();
        let end = cursor.saturating_add(limit);
        let slice = if cursor >= rows.len() {
            &rows[..0]
        } else {
            &rows[cursor..end.min(rows.len())]
        };
        let mut projects = Vec::with_capacity(slice.len());
        for row in slice {
            let mut project = self.hydrate(row).await;
            if project
                .get("repositoryIdentity")
                .is_none_or(Value::is_null)
            {
                let repository_identity = self
                    .project_enrichment
                    .read_repository_identity(&row.workspace_root)
                    .await;
                if let Some(object) = project.as_object_mut() {
                    object.insert(
                        "repositoryIdentity".to_owned(),
                        json!(repository_identity),
                    );
                }
            }
            projects.push(project);
        }
        let next_cursor = if end < rows.len() {
            json!(end)
        } else {
            Value::Null
        };
        Ok(json!({ "projects": projects, "nextCursor": next_cursor }))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::Arc;

    use futures::future::BoxFuture;
    use ortres_orchestration::event_sink::sql_context::{self, EventSinkOptions};
    use ortres_orchestration::legacy_legacy_v1_thread_importer::chunks;
    use ortres_orchestration::project_commands::{ProjectIconOverride, ProjectTrackedFolder};
    use ortres_orchestration::sql_client::{Clock, SqlClient};
    use ortres_orchestration::thread_command_executor;
    use ortres_provider::provider_core::server_id_allocator;
    use ortres_store::payload_scalars::iso_millis;
    use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
    use pretty_assertions::assert_eq;
    use rusqlite::Connection;
    use serde_json::{Value, json};

    use crate::project::project_enrichment_service::{
        self, FaviconResolver, ProjectEnrichmentServiceOptions, RepositoryIdentity,
        RepositoryIdentityResolver,
    };
    use crate::project::project_favicon_resolver::ProjectFaviconResolutionError;
    use crate::project::project_service::{
        ProjectCreateInput, ProjectDeleteInput, ProjectOperationError, ProjectService,
        ProjectServiceDeps, ProjectServiceError, ProjectUpdateInput, make,
    };
    use crate::project::worktree_container::make_is_worktree_container;
    use crate::workspace::workspace_folders::HostFolderFileSystem;
    use crate::workspace_paths;
    use crate::workspace_paths::path_resolve;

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

    fn fixture_with(is_windows: bool, identity: Arc<dyn RepositoryIdentityResolver>) -> Fixture {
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
            identity,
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
        fixture_with(false, Arc::new(NoIdentity))
    }

    fn real_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let work = ortres_fs::read_file::node_realpath(dir.path().to_str().unwrap()).unwrap();
        (dir, work)
    }

    fn create_input(
        command_id: &str,
        project_id: &str,
        title: &str,
        workspace_root: &str,
    ) -> ProjectCreateInput {
        ProjectCreateInput {
            command_id: command_id.to_owned(),
            project_id: project_id.to_owned(),
            title: title.to_owned(),
            workspace_root: workspace_root.to_owned(),
            ..ProjectCreateInput::default()
        }
    }

    fn folder(path: &str) -> ProjectTrackedFolder {
        ProjectTrackedFolder {
            path: path.to_owned(),
            name: "Folder".to_owned(),
            discovered: None,
        }
    }

    #[tokio::test]
    async fn creates_updates_resolves_snapshots_and_soft_deletes_projects() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, base) = real_dir();
        let root = path_resolve(&[&base, "project"]);
        std::fs::create_dir_all(&root).unwrap();
        let project_id = "project:service-test";
        let created = service
            .create(ProjectCreateInput {
                command_id: "command:project:create".to_owned(),
                project_id: project_id.to_owned(),
                title: "Project".to_owned(),
                workspace_root: format!("{root}/"),
                default_model_selection: Some(json!({
                    "instanceId": "codex_custom",
                    "model": "gpt-5.1-codex",
                })),
                ..ProjectCreateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(created["workspaceRoot"], json!(root));
        assert_eq!(created["id"], json!(project_id));
        assert_eq!(created["repositoryIdentity"], Value::Null);
        assert_eq!(created["faviconPath"], Value::Null);
        let created_at = created["createdAt"].clone();
        let updated = service
            .update(ProjectUpdateInput {
                command_id: "command:project:update".to_owned(),
                project_id: project_id.to_owned(),
                title: Some("Renamed".to_owned()),
                auto_pull: Some(true),
                project_icon: Some(Some(ProjectIconOverride::Emoji {
                    emoji: "ðŸ¦Š".to_owned(),
                })),
                favicon_path: Some(Some("/work/project/custom.svg".to_owned())),
                default_thread_env_mode: Some(Some("worktree".to_owned())),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(updated["title"], json!("Renamed"));
        assert_eq!(updated["createdAt"], created_at);
        assert_eq!(updated["autoPull"], json!(true));
        assert_eq!(
            updated["projectIcon"],
            json!({"kind": "emoji", "emoji": "ðŸ¦Š"})
        );
        assert_eq!(updated["faviconPath"], json!("/work/project/custom.svg"));
        assert_eq!(updated["defaultThreadEnvMode"], json!("worktree"));
        let by_id = service.get_by_id(project_id, None).await.unwrap();
        let by_workspace = service
            .get_by_workspace_root(&format!("{root}/"), None)
            .await
            .unwrap();
        assert!(by_id.is_some());
        let by_workspace = by_workspace.unwrap();
        assert_eq!(by_workspace["id"], json!(project_id));
        let by_id = by_id.unwrap();
        assert_eq!(by_id["autoPull"], json!(true));
        assert_eq!(by_id["projectIcon"], updated["projectIcon"]);
        assert_eq!(by_id["faviconPath"], updated["faviconPath"]);
        assert_eq!(by_id["defaultThreadEnvMode"], json!("worktree"));
        let reset = service
            .update(ProjectUpdateInput {
                command_id: "command:project:reset-appearance".to_owned(),
                project_id: project_id.to_owned(),
                auto_pull: Some(false),
                project_icon: Some(None),
                favicon_path: Some(None),
                default_thread_env_mode: Some(None),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(reset["autoPull"], json!(false));
        assert_eq!(reset["projectIcon"], Value::Null);
        assert_eq!(reset["faviconPath"], Value::Null);
        assert_eq!(reset["defaultThreadEnvMode"], Value::Null);
        let snapshot = service.snapshot().await.unwrap();
        assert_eq!(
            snapshot["projects"]
                .as_array()
                .unwrap()
                .iter()
                .map(|project| project["id"].clone())
                .collect::<Vec<_>>(),
            vec![json!(project_id)]
        );
        let deleted = service
            .delete_project(ProjectDeleteInput {
                command_id: "command:project:delete".to_owned(),
                project_id: project_id.to_owned(),
                force: None,
            })
            .await
            .unwrap();
        assert!(!deleted["deletedAt"].is_null());
        assert!(service.get_by_id(project_id, None).await.unwrap().is_none());
        assert!(
            service
                .get_by_id(project_id, Some(true))
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(service.snapshot().await.unwrap()["projects"], json!([]));
        let changes = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT event_type FROM orchestration_events \
                         WHERE aggregate_kind = 'project' AND stream_id = ?1 \
                         ORDER BY sequence ASC",
                    )
                    .unwrap();
                let rows = statement
                    .query_map([project_id], |row| row.get::<_, String>(0))
                    .unwrap();
                rows.collect::<Result<Vec<_>, _>>().unwrap()
            })
            .await;
        assert_eq!(
            changes,
            vec![
                "project.created",
                "project.meta-updated",
                "project.meta-updated",
                "project.deleted"
            ]
        );
    }

    #[tokio::test]
    async fn keeps_a_valid_tracked_folder_list_and_refuses_the_others() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, work) = real_dir();
        let app = path_resolve(&[&work, "app"]);
        let web = path_resolve(&[&app, "packages", "web"]);
        let api = path_resolve(&[&app, "api"]);
        std::fs::create_dir_all(&web).unwrap();
        std::fs::create_dir_all(&api).unwrap();
        let notes = path_resolve(&[&app, "notes.txt"]);
        std::fs::write(&notes, "notes\n").unwrap();
        let project_id = "project:tracked-folders";
        let missing = path_resolve(&[&work, "gone"]);
        let invalid: Vec<(&str, Vec<ProjectTrackedFolder>, String)> = vec![
            (
                "relative",
                vec![folder("packages/web")],
                "Tracked folder 'packages/web' must be an absolute path.".to_owned(),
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
                (0..129)
                    .map(|index| folder(&path_resolve(&[&work, &format!("other-{index}")])))
                    .collect(),
                "A project tracks at most 128 added folders; 129 were given.".to_owned(),
            ),
            (
                "missing",
                vec![folder(&missing)],
                format!("'{missing}' is not a folder on this machine."),
            ),
            (
                "file",
                vec![folder(&notes)],
                format!("'{notes}' is not a folder on this machine."),
            ),
        ];
        for (key, folders, _) in &invalid {
            let error = service
                .create(ProjectCreateInput {
                    command_id: format!("command:tracked:create:{key}"),
                    project_id: project_id.to_owned(),
                    title: "Tracked folders".to_owned(),
                    workspace_root: app.clone(),
                    tracked_folders: Some(folders.clone()),
                    ..ProjectCreateInput::default()
                })
                .await
                .unwrap_err();
            assert!(
                matches!(&error, ProjectServiceError::Invalid(_)),
                "{key}: expected ProjectInvalidError, got {error:?}"
            );
        }
        let tracked = vec![folder(&api), folder(&web)];
        let created = service
            .create(ProjectCreateInput {
                command_id: "command:tracked:create:valid".to_owned(),
                project_id: project_id.to_owned(),
                title: "Tracked folders".to_owned(),
                workspace_root: app.clone(),
                tracked_folders: Some(tracked.clone()),
                ..ProjectCreateInput::default()
            })
            .await
            .unwrap();
        let created_tracked: Vec<ProjectTrackedFolder> =
            serde_json::from_value(created["trackedFolders"].clone()).unwrap();
        assert_eq!(created_tracked, tracked);
        for (key, folders, message) in &invalid {
            let error = service
                .update(ProjectUpdateInput {
                    command_id: format!("command:tracked:invalid:{key}"),
                    project_id: project_id.to_owned(),
                    tracked_folders: Some(folders.clone()),
                    ..ProjectUpdateInput::default()
                })
                .await
                .unwrap_err();
            assert!(
                matches!(&error, ProjectServiceError::Invalid(_)),
                "{key}: expected ProjectInvalidError, got {error:?}"
            );
            assert_eq!(&error.message(), message, "{key}");
        }
        let reordered = service
            .update(ProjectUpdateInput {
                command_id: "command:tracked:reorder".to_owned(),
                project_id: project_id.to_owned(),
                track_folders: Some(tracked.clone()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        let reordered_tracked: Vec<ProjectTrackedFolder> =
            serde_json::from_value(reordered["trackedFolders"].clone()).unwrap();
        assert_eq!(reordered_tracked, vec![folder(&web), folder(&api)]);
        let untracked = service
            .update(ProjectUpdateInput {
                command_id: "command:tracked:untrack".to_owned(),
                project_id: project_id.to_owned(),
                untrack_folders: Some(vec![format!("{api}/")]),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        let untracked_list: Vec<ProjectTrackedFolder> =
            serde_json::from_value(untracked["trackedFolders"].clone()).unwrap();
        assert_eq!(untracked_list, vec![folder(&web)]);
        let retracked = service
            .update(ProjectUpdateInput {
                command_id: "command:tracked:retrack".to_owned(),
                project_id: project_id.to_owned(),
                track_folders: Some(tracked.clone()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        let retracked_list: Vec<ProjectTrackedFolder> =
            serde_json::from_value(retracked["trackedFolders"].clone()).unwrap();
        assert_eq!(retracked_list, vec![folder(&web), folder(&api)]);
        std::fs::remove_dir_all(&api).unwrap();
        let known = service
            .update(ProjectUpdateInput {
                command_id: "command:tracked:known".to_owned(),
                project_id: project_id.to_owned(),
                tracked_folders: Some(tracked.clone()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        let known_list: Vec<ProjectTrackedFolder> =
            serde_json::from_value(known["trackedFolders"].clone()).unwrap();
        assert_eq!(known_list, tracked);
        let cleared = service
            .update(ProjectUpdateInput {
                command_id: "command:tracked:clear".to_owned(),
                project_id: project_id.to_owned(),
                tracked_folders: Some(vec![]),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(cleared["trackedFolders"], json!([]));
        let moved = path_resolve(&[&work, "moved"]);
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::create_dir_all(path_resolve(&[&moved, "web", ".git"])).unwrap();
        let moved_project = service
            .update(ProjectUpdateInput {
                command_id: "command:tracked:move".to_owned(),
                project_id: project_id.to_owned(),
                workspace_root: Some(moved.clone()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        let discovered: Vec<ProjectTrackedFolder> =
            serde_json::from_value(moved_project["trackedFolders"].clone()).unwrap();
        assert_eq!(
            discovered,
            vec![ProjectTrackedFolder {
                path: path_resolve(&[&moved, "web"]),
                name: "web".to_owned(),
                discovered: Some(true),
            }]
        );
    }

    #[tokio::test]
    async fn recreates_a_missing_project_folder_only_when_asked() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, base) = real_dir();
        let initial = path_resolve(&[&base, "initial"]);
        std::fs::create_dir_all(&initial).unwrap();
        let project_id = "project:missing-folder";
        service
            .create(create_input(
                "command:missing:create",
                project_id,
                "Missing",
                &initial,
            ))
            .await
            .unwrap();
        let root = path_resolve(&[&base, "missing-folder"]);
        let refused = service
            .update(ProjectUpdateInput {
                command_id: "command:missing:no-create".to_owned(),
                project_id: project_id.to_owned(),
                workspace_root: Some(root.clone()),
                create_workspace_root_if_missing: Some(false),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap_err();
        let ProjectServiceError::Operation(operation) = &refused else {
            panic!("expected ProjectOperationError, got {refused:?}");
        };
        assert_eq!(operation.operation, "normalize-workspace");
        assert_eq!(operation.project_id.as_deref(), Some(project_id));
        assert_eq!(operation.workspace_root.as_deref(), Some(root.as_str()));
        assert!(!Path::new(&root).exists());
        let recreated = service
            .update(ProjectUpdateInput {
                command_id: "command:missing:create".to_owned(),
                project_id: project_id.to_owned(),
                workspace_root: Some(root.clone()),
                create_workspace_root_if_missing: Some(true),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(recreated["workspaceRoot"], json!(root));
        assert!(Path::new(&root).is_dir());
    }

    #[tokio::test]
    async fn auto_bootstraps_a_workspace_exactly_once() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, root) = real_dir();
        let first = service
            .bootstrap(ProjectCreateInput {
                command_id: "command:bootstrap:first".to_owned(),
                project_id: "project:bootstrap:first".to_owned(),
                title: "Bootstrap".to_owned(),
                workspace_root: format!("{root}/"),
                ..ProjectCreateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(first["created"], json!(true));
        assert_eq!(first["project"]["id"], json!("project:bootstrap:first"));
        let second = service
            .bootstrap(ProjectCreateInput {
                command_id: "command:bootstrap:second".to_owned(),
                project_id: "project:bootstrap:unused".to_owned(),
                title: "Bootstrap".to_owned(),
                workspace_root: root.clone(),
                ..ProjectCreateInput::default()
            })
            .await
            .unwrap();
        assert_eq!(second["created"], json!(false));
        assert_eq!(second["project"]["id"], json!("project:bootstrap:first"));
        assert_eq!(second["project"], first["project"]);
    }

    #[tokio::test]
    async fn rejects_a_workspace_another_active_project_holds() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, base) = real_dir();
        let holder = path_resolve(&[&base, "holder"]);
        let mover = path_resolve(&[&base, "mover"]);
        std::fs::create_dir_all(&holder).unwrap();
        std::fs::create_dir_all(&mover).unwrap();
        service
            .create(create_input(
                "command:conflict:holder:create",
                "project:conflict:holder",
                "Holder",
                &holder,
            ))
            .await
            .unwrap();
        service
            .create(create_input(
                "command:conflict:mover:create",
                "project:conflict:mover",
                "Mover",
                &mover,
            ))
            .await
            .unwrap();
        let refused = service
            .update(ProjectUpdateInput {
                command_id: "command:conflict:move".to_owned(),
                project_id: "project:conflict:mover".to_owned(),
                workspace_root: Some(holder.clone()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(&refused, ProjectServiceError::Conflict(_)));
        let row = service
            .get_by_id("project:conflict:mover", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row["workspaceRoot"], json!(mover));
    }

    #[tokio::test]
    async fn replays_a_workspace_conflict_after_the_workspace_frees_up() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, root) = real_dir();
        service
            .create(create_input(
                "command:reclaim:holder:create",
                "project:reclaim:holder",
                "Holder",
                &root,
            ))
            .await
            .unwrap();
        let claim = create_input(
            "command:reclaim:claim",
            "project:reclaim:claim",
            "Claim",
            &root,
        );
        let first = service.create(claim.clone()).await.unwrap_err();
        assert!(matches!(&first, ProjectServiceError::Conflict(_)));
        service
            .delete_project(ProjectDeleteInput {
                command_id: "command:reclaim:holder:delete".to_owned(),
                project_id: "project:reclaim:holder".to_owned(),
                force: None,
            })
            .await
            .unwrap();
        let replayed = service.create(claim).await.unwrap_err();
        assert!(matches!(&replayed, ProjectServiceError::Conflict(_)));
        assert_eq!(replayed.message(), first.message());
        assert!(
            service
                .get_by_id("project:reclaim:claim", Some(true))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn returns_the_deleted_project_when_a_completed_delete_is_retried() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, root) = real_dir();
        service
            .create(create_input(
                "command:delete:create",
                "project:delete",
                "Delete",
                &root,
            ))
            .await
            .unwrap();
        let delete_input = ProjectDeleteInput {
            command_id: "command:delete".to_owned(),
            project_id: "project:delete".to_owned(),
            force: None,
        };
        let deleted = service.delete_project(delete_input.clone()).await.unwrap();
        let replayed = service.delete_project(delete_input.clone()).await.unwrap();
        assert_eq!(deleted["id"], json!("project:delete"));
        assert_eq!(deleted["deletedAt"], replayed["deletedAt"]);
        let command_ids = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT command_id FROM orchestration_events \
                         WHERE aggregate_kind = 'project' AND stream_id = ?1 \
                         AND event_type = 'project.deleted'",
                    )
                    .unwrap();
                let rows = statement
                    .query_map(["project:delete"], |row| row.get::<_, String>(0))
                    .unwrap();
                rows.collect::<Result<Vec<_>, _>>().unwrap()
            })
            .await;
        assert_eq!(command_ids, vec![delete_input.command_id.clone()]);
    }

    #[tokio::test]
    async fn treats_a_deleted_project_as_missing_for_updates_and_new_deletes() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, root) = real_dir();
        service
            .create(create_input(
                "command:deleted:create",
                "project:deleted",
                "Deleted",
                &root,
            ))
            .await
            .unwrap();
        service
            .delete_project(ProjectDeleteInput {
                command_id: "command:deleted:delete".to_owned(),
                project_id: "project:deleted".to_owned(),
                force: None,
            })
            .await
            .unwrap();
        let delete_error = service
            .delete_project(ProjectDeleteInput {
                command_id: "command:deleted:again".to_owned(),
                project_id: "project:deleted".to_owned(),
                force: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(&delete_error, ProjectServiceError::NotFound(_)));
        let update_error = service
            .update(ProjectUpdateInput {
                command_id: "command:deleted:update".to_owned(),
                project_id: "project:deleted".to_owned(),
                title: Some("Renamed".to_owned()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(update_error, ProjectServiceError::NotFound(_)));
        let changes = fixture
            .sql
            .read(|connection| {
                let mut statement = connection
                    .prepare(
                        "SELECT event_type FROM orchestration_events \
                         WHERE aggregate_kind = 'project' AND stream_id = ?1 \
                         ORDER BY sequence ASC",
                    )
                    .unwrap();
                let rows = statement
                    .query_map(["project:deleted"], |row| row.get::<_, String>(0))
                    .unwrap();
                rows.collect::<Result<Vec<_>, _>>().unwrap()
            })
            .await;
        assert_eq!(changes, vec!["project.created", "project.deleted"]);
    }

    #[tokio::test]
    async fn rolls_back_the_event_and_the_receipt_when_the_row_write_fails() {
        let fixture = fixture();
        let service = &fixture.service;
        let (_dir, root) = real_dir();
        fixture
            .sql
            .run(|connection| {
                connection
                    .execute_batch(
                        "CREATE TRIGGER fail_project_insert \
                         BEFORE INSERT ON projection_projects \
                         WHEN NEW.project_id = 'project:atomic' \
                         BEGIN SELECT RAISE(ABORT, 'project row write failed'); END;",
                    )
                    .unwrap();
            })
            .await;
        let input = create_input("command:atomic:create", "project:atomic", "Atomic", &root);
        let failure = service.create(input.clone()).await.unwrap_err();
        assert!(matches!(
            &failure,
            ProjectServiceError::Operation(ProjectOperationError { operation, .. })
                if operation.as_str() == "dispatch-project-command"
        ));
        let leftovers = fixture
            .sql
            .read(|connection| {
                let events: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM orchestration_events WHERE stream_id = ?1",
                        rusqlite::params!["project:atomic"],
                        |row| row.get(0),
                    )
                    .unwrap();
                let receipts: i64 = connection
                    .query_row(
                        "SELECT COUNT(*) FROM orchestration_command_receipts \
                         WHERE aggregate_id = ?1 AND command_id = ?2",
                        rusqlite::params!["project:atomic", "command:atomic:create"],
                        |row| row.get(0),
                    )
                    .unwrap();
                (events, receipts)
            })
            .await;
        assert_eq!(leftovers, (0, 0));
        fixture
            .sql
            .run(|connection| {
                connection
                    .execute_batch("DROP TRIGGER fail_project_insert")
                    .unwrap();
            })
            .await;
        let committed = service.create(input).await.unwrap();
        assert_eq!(committed["id"], json!("project:atomic"));
    }

    #[tokio::test]
    async fn refuses_a_wsl_share_path_on_windows_and_allows_it_elsewhere() {
        let windows = fixture_with(true, Arc::new(NoIdentity));
        let service = &windows.service;
        let refused = service
            .create(create_input(
                "command:wsl:create",
                "project:wsl-share",
                "WSL share",
                "\\\\wsl$\\Ubuntu\\home\\ubuntu\\repo",
            ))
            .await
            .unwrap_err();
        assert!(matches!(&refused, ProjectServiceError::Invalid(_)));
        assert!(
            service
                .get_by_id("project:wsl-share", None)
                .await
                .unwrap()
                .is_none()
        );
        let (_dir, root) = real_dir();
        service
            .create(create_input(
                "command:wsl:mover:create",
                "project:wsl-share:mover",
                "Mover",
                &root,
            ))
            .await
            .unwrap();
        let move_refused = service
            .update(ProjectUpdateInput {
                command_id: "command:wsl:move".to_owned(),
                project_id: "project:wsl-share:mover".to_owned(),
                workspace_root: Some("\\\\wsl.localhost\\Ubuntu\\home\\ubuntu\\repo".to_owned()),
                ..ProjectUpdateInput::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(move_refused, ProjectServiceError::Invalid(_)));
        let linux = fixture_with(false, Arc::new(NoIdentity));
        assert!(
            linux
                .service
                .reject_wsl_share_path(
                    "project:wsl-share:linux",
                    "\\\\wsl.localhost\\Ubuntu\\home\\ubuntu\\repo",
                )
                .is_ok()
        );
    }

    struct ExampleIdentity;

    impl RepositoryIdentityResolver for ExampleIdentity {
        fn resolve<'a>(
            &'a self,
            workspace_root: &'a str,
            _refresh: bool,
        ) -> BoxFuture<'a, Result<Option<RepositoryIdentity>, String>> {
            Box::pin(async move {
                Ok(Some(json!({
                    "canonicalKey": format!("example.test{workspace_root}"),
                    "locator": {
                        "source": "git-remote",
                        "remoteName": "origin",
                        "remoteUrl": format!("https://example.test{workspace_root}.git"),
                    },
                    "rootPath": workspace_root,
                })))
            })
        }
    }

    #[tokio::test]
    async fn resolves_only_the_requested_active_project_page_in_creation_order() {
        let fixture = fixture_with(false, Arc::new(ExampleIdentity));
        let service = &fixture.service;
        let (_dir, base) = real_dir();
        let mut roots = Vec::new();
        for index in 0..6 {
            let root = path_resolve(&[&base, &format!("page-{index}")]);
            std::fs::create_dir_all(&root).unwrap();
            service
                .create(create_input(
                    &format!("command:page:create:{index}"),
                    &format!("page:{index}"),
                    &format!("Project {index}"),
                    &root,
                ))
                .await
                .unwrap();
            roots.push(root);
        }
        service
            .delete_project(ProjectDeleteInput {
                command_id: "command:page:delete:1".to_owned(),
                project_id: "page:1".to_owned(),
                force: None,
            })
            .await
            .unwrap();
        let first = service.list_page(0, 2).await.unwrap();
        let first_ids: Vec<_> = first["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|project| project["id"].clone())
            .collect();
        assert_eq!(first_ids, vec![json!("page:0"), json!("page:2")]);
        assert_eq!(first["nextCursor"], json!(2));
        let first_identities: Vec<_> = first["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|project| project["repositoryIdentity"]["canonicalKey"].clone())
            .collect();
        assert_eq!(
            first_identities,
            vec![
                json!(format!("example.test{}", roots[0])),
                json!(format!("example.test{}", roots[2]))
            ]
        );
        let second = service.list_page(2, 2).await.unwrap();
        let second_ids: Vec<_> = second["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|project| project["id"].clone())
            .collect();
        assert_eq!(second_ids, vec![json!("page:3"), json!("page:4")]);
        assert_eq!(second["nextCursor"], json!(4));
        let last = service.list_page(4, 2).await.unwrap();
        let last_ids: Vec<_> = last["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|project| project["id"].clone())
            .collect();
        assert_eq!(last_ids, vec![json!("page:5")]);
        assert_eq!(last["nextCursor"], Value::Null);
        let empty = service.list_page(99, 2).await.unwrap();
        assert_eq!(empty, json!({"projects": [], "nextCursor": null}));
    }
}

