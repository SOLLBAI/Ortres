//! What `WorktreeMcpService` calls, and the server's own services behind it.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_launch_service::{
    CreateWorktreeError, CreateWorktreeInput, CreateWorktreeProgress, CreatedWorktree, LaunchGit,
};
use ortres_orchestration::thread_management_service::{ThreadManagement, ThreadManagementFailure};
use ortres_store::thread_records::ProjectionRecordFilter;
use serde_json::{Value, json};

use crate::git_command_error::message_of;
use crate::git_workflow_service::{GitWorkflow, RemoteTrackingCommit};
use crate::layout_command_approvals::TaskFolderError;
use crate::project::project_service::{Project, ProjectService};
use crate::project::project_setup_script_runner::{
    ProjectSetupScriptRunner, ProjectSetupScriptRunnerInput, ProjectSetupScriptRunnerResult,
};
use crate::server_git_workflow::ServerGitWorkflow;
use crate::vcs_write::refresh_status_after;
use crate::workspace::task_folders::TaskFolderGit;
use crate::workspace::task_folders::{
    CreateTaskFolder, CreatedTaskFolder, ProjectCommandsNow, RemoveTaskFolder, TaskFolderPlan,
    TaskFolderService,
};

/// The methods of `ThreadManagementService` that a handoff calls.
pub trait WorktreeThreads: Send + Sync {
    /// The thread of `getThreadRecords(threadId, [])`.
    fn get_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, OrchestratorError>>;

    /// `dispatch`.
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>;
}

impl WorktreeThreads for ThreadManagement {
    fn get_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, OrchestratorError>> {
        async move {
            let filter = ProjectionRecordFilter::default();
            let records = self.get_thread_records(thread_id, &[], filter).await?;
            Ok(records.thread)
        }
        .boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        ThreadManagement::dispatch(self, command).boxed()
    }
}

pub trait WorktreeProjects: Send + Sync {
    /// `ProjectService.getById`; the error is its message.
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, String>>;
}

impl WorktreeProjects for ProjectService {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, String>> {
        async move {
            let project = ProjectService::get_by_id(self, project_id, false).await;
            project.map_err(|error| error.to_string())
        }
        .boxed()
    }
}

/// The methods of `GitWorkflowService` and `VcsStatusBroadcaster` that this service calls. Errors
/// are their messages.
pub trait WorktreeGit: Send + Sync {
    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, String>>;

    fn list_local_branch_names<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, String>>;

    /// Where the local branch `branch` is checked out, as `listRefs` says it. `None` when only
    /// Node can say.
    fn checkout_of<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Option<Option<String>>>;

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteTrackingCommit>, String>>;

    /// `createWorktree` with `path: null`. Dropping it ends Git and removes what it made.
    fn create_worktree<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        new_ref_name: &'a str,
        base_ref_name: &'a str,
    ) -> BoxFuture<'a, Result<CreatedWorktree, String>>;

    /// `removeWorktree` with `force`.
    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// `deleteLocalBranch` with `force`.
    fn delete_local_branch<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// `listRefs`. `None` when only Node can answer.
    fn list_refs(&self, payload: Value) -> BoxFuture<'_, Option<Result<Value, String>>>;

    /// `refreshStatus`, not waited for.
    fn refresh_status(&self, cwd: &str);
}

/// Nobody watches the checkout of a handoff.
struct Unwatched;

impl CreateWorktreeProgress for Unwatched {
    fn on_worktree_claimed(&self, _path: &str) {}
    fn on_checkout_progress(&self, _percent: i64) {}
    fn on_submodules_started(&self) {}
    fn on_submodules_disabled(&self, _source: &str) {}
    fn on_submodule_line(&self, _line: &str) {}
    fn on_submodules_finished(&self, _ok: bool, _detail: Option<&str>) {}
    fn on_task_folder_claimed(&self, _root: &str, _project_path: &str, _branch: &str) {}
    fn on_repository(&self, _name: &str, _done: usize, _total: usize) {}
}

fn message(error: Value) -> String {
    let message = error["message"].as_str().map(str::to_owned);
    message.unwrap_or_else(|| message_of(&error))
}

pub struct ServerWorktreeGit {
    pub git: Arc<ServerGitWorkflow>,
    /// The launches' Git, whose creation ends and cleans up when it is dropped.
    pub creations: Arc<dyn LaunchGit>,
}

impl WorktreeGit for ServerWorktreeGit {
    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, String>> {
        async move { self.git.local_status(cwd).await.map_err(message) }.boxed()
    }

    fn list_local_branch_names<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, String>> {
        async move {
            let names = self.git.list_local_branch_names(cwd).await;
            names.map_err(message)
        }
        .boxed()
    }

    fn checkout_of<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Option<Option<String>>> {
        async move {
            let payload = json!({ "cwd": cwd, "query": branch, "refKind": "local" });
            let listed = crate::list_refs::answer(&self.git.git, &payload)
                .await?
                .ok()?;
            let found = listed["refs"]
                .as_array()?
                .iter()
                .find(|listed| listed["name"] == branch && listed["isRemote"] != true);
            Some(found.and_then(|found| found["worktreePath"].as_str().map(str::to_owned)))
        }
        .boxed()
    }

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteTrackingCommit>, String>> {
        async move {
            let base = self.git.fetch_worktree_base_commit(cwd, ref_name).await;
            base.map_err(message)
        }
        .boxed()
    }

    fn create_worktree<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        new_ref_name: &'a str,
        base_ref_name: &'a str,
    ) -> BoxFuture<'a, Result<CreatedWorktree, String>> {
        let input = CreateWorktreeInput {
            cwd: cwd.to_owned(),
            ref_name: ref_name.to_owned(),
            new_ref_name: new_ref_name.to_owned(),
            base_ref_name: base_ref_name.to_owned(),
        };
        async move {
            let created = self.creations.create_worktree(input, Arc::new(Unwatched));
            created.await.map_err(|error| match error {
                CreateWorktreeError::RefNotFound(cause) | CreateWorktreeError::Other(cause) => {
                    cause.to_string()
                }
            })
        }
        .boxed()
    }

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        async move {
            let removed = self.creations.remove_worktree(cwd, path).await;
            removed.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn delete_local_branch<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        async move {
            let deleted = self.git.delete_local_branch(cwd, ref_name).await;
            deleted.map_err(message)
        }
        .boxed()
    }

    fn list_refs(&self, payload: Value) -> BoxFuture<'_, Option<Result<Value, String>>> {
        async move {
            let listed = crate::list_refs::answer(&self.git.git, &payload).await?;
            // A ref name that Rust may sort unlike Node goes to Node.
            listed.ok().map(Ok)
        }
        .boxed()
    }

    fn refresh_status(&self, cwd: &str) {
        refresh_status_after(&self.git.vcs, cwd);
    }
}

pub trait WorktreeSetupScripts: Send + Sync {
    /// `runForThread`; the error is its message.
    fn run_for_thread(
        &self,
        input: ProjectSetupScriptRunnerInput,
    ) -> BoxFuture<'_, Result<ProjectSetupScriptRunnerResult, String>>;
}

impl WorktreeSetupScripts for ProjectSetupScriptRunner {
    fn run_for_thread(
        &self,
        input: ProjectSetupScriptRunnerInput,
    ) -> BoxFuture<'_, Result<ProjectSetupScriptRunnerResult, String>> {
        async move {
            let ran = ProjectSetupScriptRunner::run_for_thread(self, input).await;
            ran.map_err(|error| error.message())
        }
        .boxed()
    }
}

/// The methods of `TaskFolders` that a handoff calls.
pub trait WorktreeTaskFolders: Send + Sync {
    fn plan<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TaskFolderPlan>, TaskFolderError>>;

    fn create(
        &self,
        input: CreateTaskFolder,
    ) -> BoxFuture<'_, Result<CreatedTaskFolder, TaskFolderError>>;

    /// `remove` with `force` and `forget`.
    fn remove<'a>(
        &'a self,
        root: &'a str,
        delete_branch: &'a str,
        project_commands: ProjectCommandsNow,
    ) -> BoxFuture<'a, Result<(), TaskFolderError>>;
}

impl WorktreeTaskFolders for Arc<TaskFolderService> {
    fn plan<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TaskFolderPlan>, TaskFolderError>> {
        async move { TaskFolderService::plan(self, project_id, None).await }.boxed()
    }

    fn create(
        &self,
        input: CreateTaskFolder,
    ) -> BoxFuture<'_, Result<CreatedTaskFolder, TaskFolderError>> {
        TaskFolderService::create(self, input).boxed()
    }

    fn remove<'a>(
        &'a self,
        root: &'a str,
        delete_branch: &'a str,
        project_commands: ProjectCommandsNow,
    ) -> BoxFuture<'a, Result<(), TaskFolderError>> {
        async move {
            let removal = RemoveTaskFolder {
                force: true,
                forget: true,
                project_commands,
                delete_branch: Some(delete_branch),
                inspect: None,
            };
            TaskFolderService::remove(self, root, removal).await?;
            Ok(())
        }
        .boxed()
    }
}
