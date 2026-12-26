//! What a receipt decides, and the operations of `ProjectService` built on `commit`.

use std::collections::HashSet;

use futures::{StreamExt, stream};
use ortres_orchestration::command_receipt_store::CommandReceiptV2Status;
use ortres_orchestration::effect_outbox::PendingOrchestrationEffectV2;
use ortres_orchestration::project_commands::{
    ProjectCommandRejection, ProjectCreateCommand, ProjectDeleteCommand,
    decode_project_command_rejection,
};
use ortres_orchestration::thread_deletion::plan_thread_deletion;
use ortres_store::payload_scalars::iso_millis;
use ortres_store::shell_snapshot::get_shell_snapshot;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_attachment_ids::get_thread_attachment_ids;
use ortres_store::thread_records::deletion::get_deletion_records;
use ortres_store::tool_output_attachments::thread_html_render_attachment_ids;
use serde_json::json;

use super::*;
use crate::provider::project_settings_override_sweep::deleted_project_override_patch;

/// The end of `commit`. Retries re-plan against their own effects; the first receipt determines
/// the outcome.
pub(super) fn settle(
    project_id: &str,
    command_id: &str,
    command_type: &str,
    receipt: ProjectCommandReceiptV2,
) -> Outcome<()> {
    if receipt.project_id != project_id || receipt.command_type != command_type {
        let cause = format!(
            "Command {command_id} was already used by {} for {}.",
            receipt.command_type, receipt.project_id
        );
        return Err(dispatch_error(project_id, cause));
    }
    if receipt.status == CommandReceiptV2Status::Accepted {
        return Ok(());
    }
    let rejection = (receipt.error.as_deref()).and_then(decode_project_command_rejection);
    let project_id = project_id.to_owned();
    Err(match rejection {
        Some(ProjectCommandRejection::WorkspaceConflict(rejection)) => {
            ProjectServiceError::Conflict(ProjectConflictError {
                project_id,
                workspace_root: rejection.workspace_root,
                conflicting_project_id: rejection.conflicting_project_id,
            })
        }
        Some(ProjectCommandRejection::MissingProject(_)) => {
            ProjectServiceError::NotFound(ProjectNotFoundError { project_id })
        }
        Some(ProjectCommandRejection::Invariant(rejection)) => {
            ProjectServiceError::Invalid(ProjectInvalidError {
                project_id,
                detail: rejection.detail,
            })
        }
        None => dispatch_error(
            &project_id,
            (receipt.error).unwrap_or_else(|| "The command was previously rejected.".to_owned()),
        ),
    })
}

/// The project defaults `saveProjectSettings` writes; `Some(None)` is a cleared one.
#[derive(Default)]
struct ProjectSettingsInput<'a> {
    scripts: Option<&'a [ProjectScript]>,
    default_model_selection: Option<&'a Option<Value>>,
    default_thread_env_mode: Option<&'a Option<String>>,
    auto_pull: Option<bool>,
}

fn overrides_entry<'a>(settings: &'a Value, project_id: &str) -> Option<&'a Value> {
    settings.get("projectSettingsOverrides")?.get(project_id)
}

fn resolved_path(folder: &ProjectTrackedFolder) -> String {
    path_resolve(&[&folder.path])
}

impl Inner {
    /// `saveProjectSettings`. Once project settings are folded, project defaults resolve from
    /// Settings only, where the app's editor saves them.
    async fn save_project_settings(
        &self,
        project_id: &str,
        input: ProjectSettingsInput<'_>,
    ) -> Outcome<()> {
        if input.scripts.is_none()
            && input.default_model_selection.is_none()
            && input.default_thread_env_mode.is_none()
            && input.auto_pull.is_none()
        {
            return Ok(());
        }
        let failed = |cause| dispatch_error(project_id, ProjectOperationCause::Settings(cause));
        let settings = &self.deps.server_settings;
        let current = settings.get_settings().await.map_err(failed)?;
        // A patch replaces the project's whole entry, so its other overrides are carried over.
        let mut entry = overrides_entry(&current, project_id)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(scripts) = input.scripts {
            entry.insert("defaultProjectScripts".to_owned(), json!(scripts));
        }
        // A cleared project default inherits the machine's setting again.
        let mut nullable = |key: &str, value: Option<Option<Value>>| match value {
            None => {}
            Some(None) => {
                entry.shift_remove(key);
            }
            Some(Some(value)) => {
                entry.insert(key.to_owned(), value);
            }
        };
        nullable(
            "defaultModelSelection",
            input.default_model_selection.cloned(),
        );
        nullable(
            "defaultThreadEnvMode",
            (input.default_thread_env_mode).map(|mode| mode.as_ref().map(|mode| json!(mode))),
        );
        if let Some(auto_pull) = input.auto_pull {
            entry.insert("defaultAutoPull".to_owned(), json!(auto_pull));
        }
        let patch = json!({ "projectSettingsOverrides": { project_id: entry } });
        settings.update_settings(patch).await.map_err(failed)?;
        Ok(())
    }

    /// `clearProjectSettingsOverrides`. Best-effort cleanup releases disabled instances kept alive
    /// by overrides; crashes have no replay to revisit deletion.
    async fn clear_project_settings_overrides(&self, project_id: &str) {
        let settings = &self.deps.server_settings;
        let cleared = async {
            let current = settings.get_settings().await?;
            let entry = deleted_project_override_patch(overrides_entry(&current, project_id));
            // `null` removes the entry; a patch without the key would leave it.
            let patch = json!({ "projectSettingsOverrides": { project_id: entry } });
            settings.update_settings(patch).await
        };
        if let Err(cause) = cleared.await {
            tracing::warn!(
                %cause,
                "Failed to clear settings overrides for deleted project {project_id}."
            );
        }
    }

    async fn list_rows(&self, include_deleted: bool) -> Outcome<Vec<ProjectRow>> {
        self.store(|connection| {
            project_store::list_projects(connection, None, include_deleted)?
                .into_iter()
                .map(|row| project_row("list", row))
                .collect()
        })
        .await
        .map_err(|cause| operation_error(ProjectOperation::ListProjects, None, cause))
    }

    /// The project folder of the thread whose removed worktree `cwd` was; `None` for `cwd` itself.
    async fn removed_worktree_project_root(&self, cwd: &str) -> Option<String> {
        let missing = tokio::fs::metadata(cwd)
            .await
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        let deps = &self.deps;
        let is_managed = is_managed_worktree_path(
            deps.server_settings.as_ref(),
            &deps.worktrees_dir,
            &deps.home_directory,
            cwd,
        );
        if !missing || !is_managed.await {
            return None;
        }
        let options = ShellRowOptions {
            worktree_path: Some(cwd.to_owned()),
            ..Default::default()
        };
        let snapshot = self
            .deps
            .sql
            .read(|connection| get_shell_snapshot(connection, &options));
        let threads = shell_threads(snapshot.await?);
        let thread = threads.iter().find(|thread| !thread["branch"].is_null())?;
        let project = self.read_row(thread["projectId"].as_str()?, false).await;
        Some(project.ok()??.workspace_root)
    }

    /// `deleteChildThread`.
    async fn delete_child_thread(
        &self,
        input: &ProjectDeleteInput,
        thread_id: &str,
    ) -> Result<(), ProjectOperationCause> {
        self.deps
            .legacy_importer
            .ensure_transcript(thread_id)
            .await?;
        let sql = &self.deps.sql;
        let projection = sql
            .read(|connection| get_deletion_records(connection, thread_id))
            .await?;
        let thread = &projection["thread"];
        if !thread["deletedAt"].is_null()
            || thread["projectId"].as_str() != Some(input.project_id.as_str())
        {
            return Ok(());
        }
        const COMMAND_TYPE: &str = "thread.delete";
        let command_id = format!("{}:delete-thread:{thread_id}", input.command_id);
        let command = json!({
            "type": COMMAND_TYPE,
            "commandId": command_id,
            "threadId": thread_id,
        });
        let now = self.now_iso();
        let attachment_ids = sql
            .read(|connection| {
                let render_ids = &thread_html_render_attachment_ids;
                get_thread_attachment_ids(connection, thread_id, false, render_ids)
            })
            .await
            .ok_or("The thread's attachments could not be read.")?;
        let plan = plan_thread_deletion(
            &command,
            &projection,
            &attachment_ids,
            now.as_str(),
            |thread_id, command_id| {
                Ok(allocate::event(allocate::EventInput {
                    thread_id: Some(thread_id),
                    command_id: Some(command_id),
                    provider_session_id: None,
                }))
            },
        )?;
        let effects = (plan.effects.into_iter())
            .map(serde_json::from_value)
            .collect::<Result<Vec<PendingOrchestrationEffectV2>, _>>()
            .map_err(|cause| cause.to_string())?;
        let committed = self.deps.event_sink.commit_command(CommitCommandInput {
            command_id,
            thread_id: thread_id.to_owned(),
            command_type: COMMAND_TYPE.to_owned(),
            accepted_at: now,
            events: plan.events,
            effects,
            cancel_unsettled_effects: None,
            update_delegated_completion_only_run_id: None,
        });
        let receipt = committed.await?.receipt;
        if receipt.thread_id != thread_id || receipt.command_type != COMMAND_TYPE {
            return Err("The thread deletion command ID belongs to a different command.".into());
        }
        if receipt.status == CommandReceiptV2Status::Rejected {
            return Err((receipt.error)
                .unwrap_or_else(|| "Thread deletion was previously rejected.".to_owned())
                .into());
        }
        Ok(())
    }

    /// `deleteChildThreads`.
    async fn delete_child_threads(&self, input: &ProjectDeleteInput) -> Outcome<()> {
        let project_id = input.project_id.as_str();
        let options = ShellRowOptions {
            project_id: Some(project_id.to_owned()),
            ..Default::default()
        };
        let snapshot = self
            .deps
            .sql
            .read(|connection| get_shell_snapshot(connection, &options))
            .await
            .ok_or_else(|| {
                let cause = "The project's threads could not be read.";
                operation_error(ProjectOperation::ListThreads, Some(project_id), cause)
            })?;
        // Newest first: a source deleted while its fork lives keeps the pages that fork shows.
        let mut project_threads = shell_threads(snapshot);
        project_threads.sort_by_key(|thread| {
            std::cmp::Reverse(thread["createdAt"].as_str().and_then(iso_millis))
        });
        if !project_threads.is_empty() && input.force != Some(true) {
            return Err(ProjectServiceError::NotEmpty(ProjectNotEmptyError {
                project_id: project_id.to_owned(),
            }));
        }
        // Delete children durably before the project so a failed cascade can be retried.
        let thread_commands = &self.deps.thread_commands;
        for thread in &project_threads {
            let thread_id = thread["id"].as_str().unwrap_or_default();
            let deletion = self.delete_child_thread(input, thread_id);
            thread_commands
                .with_deletion_lock(thread_commands.with_lock(thread_id.to_owned(), deletion))
                .await
                .map_err(|cause| {
                    operation_error(ProjectOperation::DeleteThread, Some(project_id), cause)
                })?;
        }
        Ok(())
    }

    /// What `update` commits, checked against the row under the lock: an update that ran meanwhile
    /// may have moved the project's folder or changed what it tracks.
    async fn refine_update(
        &self,
        input: &ProjectUpdateInput,
        command: ProjectMetaUpdateCommand,
        current: Option<ProjectRow>,
    ) -> Outcome<ProjectMetaUpdateCommand> {
        let Some(current) = current.filter(|current| current.deleted_at.is_none()) else {
            return Ok(command);
        };
        let root = (command.workspace_root.as_ref()).unwrap_or(&current.workspace_root);
        let untracked: HashSet<String> = (input.untrack_folders.iter().flatten())
            .map(|entry| path_resolve(&[entry]))
            .collect();
        let tracking = input.track_folders.as_deref().unwrap_or_default();
        // Moving the project's folder re-checks the folders it keeps tracking.
        if input.tracked_folders.is_none()
            && untracked.is_empty()
            && tracking.is_empty()
            && *root == current.workspace_root
        {
            return Ok(command);
        }
        let listed = (input.tracked_folders.as_ref()).unwrap_or(&current.tracked_folders);
        let mut folders: Vec<ProjectTrackedFolder> = listed
            .iter()
            .filter(|folder| {
                folder.discovered != Some(true) && !untracked.contains(&resolved_path(folder))
            })
            .cloned()
            .collect();
        let kept: HashSet<String> = folders.iter().map(resolved_path).collect();
        folders.extend(
            (tracking.iter())
                .filter(|folder| !kept.contains(&resolved_path(folder)))
                .cloned(),
        );
        let tracked_folders = self
            .normalize_tracked_folders(&input.project_id, root, folders, current.tracked_folders)
            .await?;
        Ok(ProjectMetaUpdateCommand {
            tracked_folders: Some(tracked_folders),
            ..command
        })
    }
}

/// `[...snapshot.threads, ...snapshot.archivedThreads]`.
fn shell_threads(mut snapshot: Value) -> Vec<Value> {
    let mut threads = Vec::new();
    for key in ["threads", "archivedThreads"] {
        if let Some(Value::Array(listed)) = snapshot.get_mut(key).map(Value::take) {
            threads.extend(listed);
        }
    }
    threads
}

impl ProjectService {
    async fn read_committed(&self, project_id: &str) -> Outcome<Project> {
        let Some(row) = self.inner.read_row(project_id, true).await? else {
            return Err(operation_error(
                ProjectOperation::ReadProject,
                Some(project_id),
                "The accepted project command did not produce a project row.",
            ));
        };
        Ok(self.hydrate(row))
    }

    pub async fn get_by_id(
        &self,
        project_id: &str,
        include_deleted: bool,
    ) -> Outcome<Option<Project>> {
        let row = self.inner.read_row(project_id, include_deleted).await?;
        Ok(row.map(|row| self.hydrate(row)))
    }

    /// Where to scan `cwd`'s workspace inventory. A thread's removed managed worktree scans its
    /// project, which turn start recreates the worktree from; anything else, or a failure, is
    /// `cwd`.
    pub async fn workspace_scan_directory(&self, cwd: &str) -> String {
        (self.inner.removed_worktree_project_root(cwd).await).unwrap_or_else(|| cwd.to_owned())
    }

    pub async fn get_by_workspace_root(
        &self,
        workspace_root: &str,
        include_deleted: bool,
    ) -> Outcome<Option<Project>> {
        let normalized = self
            .inner
            .normalize_workspace_root(None, workspace_root, false)
            .await?;
        let row = if include_deleted {
            let rows = self.inner.list_rows(true).await?;
            (rows.into_iter()).find(|row| row.workspace_root == normalized)
        } else {
            self.inner
                .find_active_by_workspace_root(&normalized)
                .await
                .map_err(|cause| operation_error(ProjectOperation::ListProjects, None, cause))?
        };
        Ok(row.map(|row| self.hydrate(row)))
    }

    pub async fn create(&self, input: ProjectCreateInput) -> Outcome<Project> {
        let inner = &self.inner;
        let project_id = input.project_id.as_str();
        inner.reject_wsl_share_path(project_id, &input.workspace_root)?;
        let workspace_root = inner
            .normalize_workspace_root(
                Some(project_id),
                &input.workspace_root,
                input.create_workspace_root_if_missing.unwrap_or(false),
            )
            .await?;
        inner
            .reject_worktree_container(project_id, &workspace_root)
            .await?;
        let tracked_folders = inner
            .normalize_tracked_folders(
                project_id,
                &workspace_root,
                input.tracked_folders.unwrap_or_default(),
                Vec::new(),
            )
            .await?;
        let settings = ProjectSettingsInput {
            scripts: input.scripts.as_deref(),
            ..Default::default()
        };
        let command = ProjectCommand::Create(ProjectCreateCommand {
            command_id: input.command_id,
            project_id: input.project_id.clone(),
            title: input.title,
            workspace_root: workspace_root.clone(),
            scripts: input.scripts.clone(),
            tracked_folders: Some(tracked_folders),
        });
        let save = Box::pin(inner.save_project_settings(project_id, settings));
        inner.commit(command, None, Some(save)).await?;
        inner
            .deps
            .project_enrichment
            .invalidate([workspace_root.as_str()]);
        self.read_committed(project_id).await
    }

    pub async fn update(&self, input: ProjectUpdateInput) -> Outcome<Project> {
        let inner = &self.inner;
        let project_id = input.project_id.as_str();
        let Some(existing) = inner.read_row(project_id, false).await? else {
            return Err(ProjectServiceError::NotFound(ProjectNotFoundError {
                project_id: input.project_id.clone(),
            }));
        };
        let previous_root = existing.workspace_root;
        let workspace_root = match &input.workspace_root {
            None => previous_root.clone(),
            Some(requested) => {
                if *requested != previous_root {
                    inner.reject_wsl_share_path(project_id, requested)?;
                }
                let create = input.create_workspace_root_if_missing.unwrap_or(false);
                inner
                    .normalize_workspace_root(Some(project_id), requested, create)
                    .await?
            }
        };
        let moved = workspace_root != previous_root;
        if moved {
            inner
                .reject_worktree_container(project_id, &workspace_root)
                .await?;
        }
        let command = ProjectMetaUpdateCommand {
            command_id: input.command_id.clone(),
            project_id: input.project_id.clone(),
            title: input.title.clone(),
            workspace_root: moved.then(|| workspace_root.clone()),
            default_model_selection: input.default_model_selection.clone(),
            default_thread_env_mode: input.default_thread_env_mode.clone(),
            auto_pull: input.auto_pull,
            favicon_path: input.favicon_path.clone(),
            project_icon: input.project_icon.clone(),
            scripts: input.scripts.clone(),
            tracked_folders: None,
            pinned: input.pinned,
            archived: input.archived,
        };
        let initial = ProjectCommand::MetaUpdate(command.clone());
        let refine: Refine<'_> = Box::new(|current| {
            Box::pin(async {
                let refined = inner.refine_update(&input, command, current).await?;
                Ok(Some(ProjectCommand::MetaUpdate(refined)))
            })
        });
        let settings = ProjectSettingsInput {
            scripts: input.scripts.as_deref(),
            default_model_selection: input.default_model_selection.as_ref(),
            default_thread_env_mode: input.default_thread_env_mode.as_ref(),
            auto_pull: input.auto_pull,
        };
        let save = Box::pin(inner.save_project_settings(project_id, settings));
        inner.commit(initial, Some(refine), Some(save)).await?;
        if moved || input.favicon_path.is_some() {
            let roots = [previous_root.as_str(), workspace_root.as_str()];
            inner.deps.project_enrichment.invalidate(roots);
        }
        self.read_committed(project_id).await
    }

    pub async fn bootstrap(&self, input: ProjectBootstrapInput) -> Outcome<ProjectBootstrapResult> {
        let existing = self.get_by_workspace_root(&input.workspace_root, false);
        if let Some(project) = existing.await? {
            return Ok(ProjectBootstrapResult {
                project,
                created: false,
            });
        }
        Ok(ProjectBootstrapResult {
            project: self.create(input).await?,
            created: true,
        })
    }

    pub async fn delete(&self, input: ProjectDeleteInput) -> Outcome<Project> {
        let inner = &self.inner;
        let project_id = input.project_id.as_str();
        // Read deleted rows so retries replay receipts and other command ids fail as not found.
        let Some(existing) = inner.read_row(project_id, true).await? else {
            return Err(ProjectServiceError::NotFound(ProjectNotFoundError {
                project_id: input.project_id.clone(),
            }));
        };
        let is_first_delete = existing.deleted_at.is_none();
        if is_first_delete {
            inner.delete_child_threads(&input).await?;
        }
        let command = ProjectCommand::Delete(ProjectDeleteCommand {
            command_id: input.command_id.clone(),
            project_id: input.project_id.clone(),
        });
        inner.commit(command, None, None).await?;
        if is_first_delete {
            inner.clear_project_settings_overrides(project_id).await;
        }
        let roots = [existing.workspace_root.as_str()];
        inner.deps.project_enrichment.invalidate(roots);
        self.read_committed(project_id).await
    }

    fn enrich_shell(&self, mut shell: Value) -> Value {
        let root = shell["workspaceRoot"].as_str().unwrap_or_default();
        let enrichment = self.inner.deps.project_enrichment.get_available(root);
        shell["repositoryIdentity"] = json!(enrichment.repository_identity);
        shell
    }

    /// An `OrchestrationProjectShell`.
    pub async fn get_shell(&self, project_id: &str) -> Outcome<Option<Value>> {
        let shell = self
            .inner
            .store(|connection| project_store::get_project_shell(connection, project_id))
            .await
            .map_err(|cause| {
                operation_error(ProjectOperation::ReadProject, Some(project_id), cause)
            })?;
        Ok(shell.map(|shell| self.enrich_shell(shell)))
    }

    /// `OrchestrationProjectShell`s, of `project_ids` only when given.
    pub async fn list_shells(&self, project_ids: Option<&[String]>) -> Outcome<Vec<Value>> {
        let shells = self
            .inner
            .store(|connection| project_store::list_project_shells(connection, project_ids))
            .await
            .map_err(|cause| operation_error(ProjectOperation::ListProjects, None, cause))?;
        Ok((shells.into_iter())
            .map(|shell| self.enrich_shell(shell))
            .collect())
    }

    pub async fn snapshot(&self) -> Outcome<ProjectSnapshot> {
        let rows = self.inner.list_rows(false).await?;
        Ok(ProjectSnapshot {
            projects: rows.into_iter().map(|row| self.hydrate(row)).collect(),
            updated_at: self.inner.now_iso(),
        })
    }

    /// `listPage`: a page of active projects in creation order, each with its repository identity
    /// resolved, so a caller can match projects by repository.
    pub async fn list_page(&self, cursor: usize, limit: usize) -> Outcome<ProjectPage> {
        let rows = self.inner.list_rows(false).await?;
        let end = cursor.saturating_add(limit);
        let next_cursor = (end < rows.len()).then_some(end);
        let page = rows.into_iter().skip(cursor).take(limit);
        let projects = stream::iter(page)
            .map(|row| async move {
                let mut project = self.hydrate(row);
                if project.repository_identity.is_none() {
                    let enrichment = &self.inner.deps.project_enrichment;
                    let identity = enrichment.read_repository_identity(&project.workspace_root);
                    project.repository_identity = identity.await;
                }
                project
            })
            .buffered(8)
            .collect()
            .await;
        Ok(ProjectPage {
            projects,
            next_cursor,
        })
    }
}
