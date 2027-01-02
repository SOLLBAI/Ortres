#![allow(dead_code)]

//! [`GitWorkflow`] and [`TaskFolderGit`] over this server's Git: the parts of
//! `GitWorkflowService.ts`, `GitManager.ts` and `GitVcsDriver.ts` that worktrees of threads and
//! task folders use.
//!
//! A driver function that leaves its request to Node is an error here: this work is no request.
//! A write waits for Node's lock, and goes on without it when Node does not give it. Stopped there,
//! a rollback would leave worktrees and branches behind; Git's own `config.lock` still keeps two
//! writers apart.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_fs::read_file::node_realpath;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_launch_service::CreateWorktreeProgress;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::{has_project_settings_overrides, resolve_project_settings};
use ortres_store::project_store::find_active_project_by_workspace_root;
use serde_json::{Value, json};

use crate::git::ended_on_drop;
use crate::git_command_error::plain_error;
use crate::git_execute::{GitFailure, GitRun, execute_git};
use crate::git_switch_ref::{parse_remote_names, parse_remote_ref_with_remote_names};
use crate::git_workflow_service::{GitWorkflow, RemoteTrackingCommit};
use crate::git_worktree_run::{
    ConfigLock, CreateWorktreeInput, CreateWorktreeOptions, CreationAttempt, abandon_worktree,
    create_worktree_locked, under_lock,
};
use crate::list_refs::trim_ascii;
use crate::node_calls::NodeCalls;
use crate::project::project_service::{ServerSettingsService, blocking};
use crate::source_control::server_source_control_host::git::{HostGit, resolve_repository};
use crate::vcs_branch::VcsState;
use crate::vcs_driver_registry::VcsDriverRegistry;
use crate::vcs_project_config::VcsProjectConfigResolveInput;
use crate::vcs_status::local;
use crate::vcs_write::{WriteLease, WriteLock, share_branch_base};
use crate::workspace::task_folders::TaskFolderGit;
use crate::worktree_checkout_cache::WorktreeCheckoutCache;
use crate::{git_branch_run, git_worktree_base_run, git_worktree_run};

#[cfg(test)]
#[path = "server_git_workflow_testkit.rs"]
pub mod testkit;
#[cfg(test)]
#[path = "server_git_workflow_tests.rs"]
mod tests;

pub struct ServerGitWorkflow {
    /// The status caches, and Node, whose locks and ref caches the writes share.
    pub vcs: Arc<VcsState>,
    pub registry: Arc<VcsDriverRegistry>,
    /// The Git executable.
    pub git: String,
    pub host: Arc<HostGit>,
    /// Where the project of a folder is read.
    pub sql: SqlClient,
    pub server_settings: Arc<dyn ServerSettingsService>,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
}

/// One of Node's locks, as far as Node gives it.
struct NodeLock<'a> {
    node: &'a Arc<NodeCalls>,
    cwd: &'a str,
    lock: WriteLock<'a>,
}

impl ConfigLock for NodeLock<'_> {
    type Guard = Option<WriteLease>;

    async fn hold(&self) -> Option<Self::Guard> {
        let lease = WriteLease::acquire(self.node, self.cwd, self.lock).await;
        if lease.is_none() {
            tracing::warn!(cwd = self.cwd, lock = ?self.lock, "Writing without Node's lock");
        }
        Some(lease)
    }

    async fn release(&self, lease: Self::Guard) {
        if let Some(lease) = lease {
            lease.release().await;
        }
    }
}

const HAND_BACK: &str = "Git could not be started, or the project's folder or t3.json is written in a way this server does not read.";
const STATUS_UNREAD: &str = "The Git status of the folder could not be read.";

/// Whether an error with this message is a read or a refusal that Node answers itself.
pub fn is_hand_back(message: &str) -> bool {
    message.ends_with(HAND_BACK) || message.ends_with(STATUS_UNREAD)
}

fn failed(failure: GitFailure, operation: &str, command: &str, cwd: &str) -> Value {
    match failure {
        GitFailure::Error(error) => error,
        GitFailure::Deferred => plain_error(operation, command, cwd, HAND_BACK),
    }
}

/// `GitManagerError`.
fn manager_error(operation: &str, cwd: &str, detail: &str, cause: Option<Value>) -> Value {
    let mut error = json!({
        "_tag": "GitManagerError",
        "operation": operation,
        "cwd": cwd,
        "detail": detail,
    });
    if let Some(cause) = cause {
        error["cause"] = cause;
    }
    error
}

/// What `GitManager.createWorktree` reads from the settings.
#[derive(Debug, Default, PartialEq, Eq)]
struct CreationSettings {
    worktrees_directory: String,
    /// `worktreeSubmodules` of the project at the repository's folder.
    submodules: Option<String>,
    /// `fastWorktreeCheckout`.
    fast_checkout: bool,
}

impl ServerGitWorkflow {
    /// `ensureGitCommand`.
    async fn ensure_git_command(&self, operation: &str, cwd: &str) -> Result<(), Value> {
        let resolved = resolve_repository(&self.registry, cwd).await;
        resolved.map_err(|cause| {
            let detail = "Failed to resolve the VCS driver for this Git command.";
            let mut error = plain_error(operation, "vcs-route", cwd, detail);
            error["cause"] = cause;
            error
        })
    }

    /// `registry.detect`: the root of the repository, `None` outside one.
    async fn detect(&self, operation: &str, cwd: &str) -> Result<Option<String>, Value> {
        let input = VcsProjectConfigResolveInput {
            cwd: cwd.to_owned(),
            requested_kind: None,
        };
        let detected = self.registry.detect(&input).await.map_err(|cause| {
            let detail = "Failed to detect a VCS repository for this Git workflow.";
            let cause = json!({ "_tag": cause.tag(), "message": cause.message() });
            manager_error(operation, cwd, detail, Some(cause))
        })?;
        Ok(detected
            .filter(|handle| handle.kind == "git")
            .map(|handle| handle.repository.root_path))
    }

    /// Runs a write to the refs of `cwd` under one of Node's locks. Giving the lock back makes Node
    /// forget what it knows of them, as `withListRefsInvalidation` does, and so does this server.
    async fn write<T>(
        &self,
        cwd: &str,
        lock: WriteLock<'_>,
        work: impl Future<Output = Result<T, GitFailure>>,
    ) -> Result<T, GitFailure> {
        let node = self.vcs.node();
        let written = under_lock(&NodeLock { node, cwd, lock }, work).await;
        self.vcs.status_caches().forget_refs(cwd);
        written
    }

    /// The defaults when the settings or the projects cannot be read.
    async fn creation_settings(&self, cwd: &str) -> CreationSettings {
        let Ok(Value::Object(mut settings)) = self.server_settings.get_settings().await else {
            return CreationSettings::default();
        };
        let overrides = settings.get("projectSettingsOverrides");
        if (overrides.and_then(Value::as_object)).is_some_and(has_project_settings_overrides) {
            let project = (self.sql)
                .read(|connection| find_active_project_by_workspace_root(connection, cwd))
                .await;
            let project_id = project.ok().flatten().map(|project| project.project_id);
            settings =
                resolve_project_settings(&settings, project_id.as_deref(), None, None).settings;
        }
        let text = |key: &str| settings.get(key).and_then(Value::as_str).map(str::to_owned);
        CreationSettings {
            worktrees_directory: text("worktreesDirectory").unwrap_or_default(),
            submodules: text("worktreeSubmodules"),
            fast_checkout: settings.get("fastWorktreeCheckout") == Some(&Value::Bool(true)),
        }
    }

    /// The clone cache, where `fastWorktreeCheckout` is on.
    pub async fn checkout_cache(&self, cwd: &str) -> Option<Arc<WorktreeCheckoutCache>> {
        let fast = self.creation_settings(cwd).await.fast_checkout;
        self.vcs.checkout_cache().filter(|_| fast).cloned()
    }

    /// `resolveWorktreeBaseRemote`: the remote and the branch on it.
    pub async fn resolve_worktree_base_remote(
        &self,
        cwd: &str,
        ref_name: &str,
    ) -> Result<Option<(String, String)>, Value> {
        const OPERATION: &str = "GitWorkflowService.resolveWorktreeBaseRemote";
        self.ensure_git_command(OPERATION, cwd).await?;
        let remote = git_worktree_base_run::resolve_worktree_base_remote(&self.git, cwd, ref_name);
        (remote.await).map_err(|cause| failed(cause, OPERATION, "git for-each-ref", cwd))
    }

    /// `fetchWorktreeBaseCommit` with a `remote`.
    pub async fn fetch_base_commit_of(
        &self,
        cwd: &str,
        remote_name: &str,
        branch_name: &str,
    ) -> Result<Option<RemoteTrackingCommit>, Value> {
        const OPERATION: &str = "GitWorkflowService.fetchWorktreeBaseCommit";
        self.ensure_git_command(OPERATION, cwd).await?;
        let work =
            git_worktree_base_run::fetch_base_commit_of(&self.git, cwd, remote_name, branch_name);
        let fetched = self.write(cwd, WriteLock::Repository, work).await;
        fetched.map_err(|cause| failed(cause, OPERATION, "git fetch", cwd))
    }

    /// Whether any ref ends in `ref_name`.
    pub async fn has_ref_named(&self, cwd: &str, ref_name: &str) -> Result<bool, Value> {
        const OPERATION: &str = "GitWorkflowService.hasRefNamed";
        // Pattern characters would widen the ref match.
        if ref_name.contains(['*', '?', '[', '\\']) {
            return Ok(false);
        }
        self.ensure_git_command(OPERATION, cwd).await?;
        let pattern = format!("refs/**/{ref_name}");
        let args = ["for-each-ref", "--count=1", "--format=%(refname)", &pattern];
        let run = GitRun::new(OPERATION, cwd, args.map(str::to_owned).to_vec());
        let found = execute_git(&self.git, &run).await;
        let found = found.map_err(|cause| failed(cause, OPERATION, "git for-each-ref", cwd))?;
        Ok(!js_trim(&found.stdout).is_empty())
    }

    /// `renameBranch` without `exactName`: answers the free name that the branch now has. It is
    /// picked under the lock that serializes the renames, as launches often want the same one.
    pub async fn rename_branch_freely(
        &self,
        cwd: &str,
        old_branch: &str,
        new_branch: &str,
    ) -> Result<String, Value> {
        const OPERATION: &str = "GitWorkflowService.renameBranch";
        if old_branch == new_branch {
            return Ok(new_branch.to_owned());
        }
        self.ensure_git_command(OPERATION, cwd).await?;
        let git = &self.git;
        let work = async {
            let name = git_worktree_base_run::available_branch_name(git, cwd, new_branch).await?;
            git_worktree_base_run::rename_branch_exactly(git, cwd, old_branch, &name).await?;
            Ok(name)
        };
        let renamed = self.write(cwd, WriteLock::SharedConfig, work).await;
        renamed.map_err(|cause| failed(cause, OPERATION, "git branch", cwd))
    }

    /// Cleans up after a dropped [`GitWorkflow::create_worktree_reporting`] that claimed nothing.
    pub async fn abandon_worktree(&self, cwd: &str, branch: &str, attempt: &CreationAttempt) {
        let node = self.vcs.node();
        let config = NodeLock {
            node,
            cwd,
            lock: WriteLock::SharedConfig,
        };
        let work = async {
            ended_on_drop(abandon_worktree(&self.git, cwd, branch, attempt, &config)).await;
            Ok(())
        };
        let _ = self.write(cwd, WriteLock::Repository, work).await;
    }

    /// `projectSubmodules` of `GitManager.ts`.
    pub async fn project_submodules(&self, cwd: &str) -> Option<String> {
        self.creation_settings(cwd).await.submodules
    }
}

impl GitWorkflow for ServerGitWorkflow {
    fn repository_root<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(self.detect("GitWorkflowService.repositoryRoot", cwd))
    }

    fn has_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        const OPERATION: &str = "GitWorkflowService.hasCommit";
        Box::pin(async move {
            self.ensure_git_command(OPERATION, cwd).await?;
            let args = ["rev-parse", "--verify", &format!("{ref_name}^{{commit}}")]
                .map(str::to_owned)
                .to_vec();
            let mut run = GitRun::new(OPERATION, cwd, args);
            run.allow_non_zero_exit = true;
            let result = execute_git(&self.git, &run).await;
            let result = result.map_err(|cause| failed(cause, OPERATION, "git rev-parse", cwd))?;
            Ok(result.exit_code == Some(0))
        })
    }

    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, Value>> {
        const OPERATION: &str = "GitWorkflowService.localStatus";
        Box::pin(async move {
            if self.detect(OPERATION, cwd).await?.is_none() {
                return Ok(local::non_repository());
            }
            // `GitManager` reads behind a link; the reader here refuses one.
            let folder = cwd.to_owned();
            let real = blocking(move || node_realpath(&folder).unwrap_or(folder)).await;
            let caches = self.vcs.status_caches();
            let status = local::read_local_status(caches, &self.git, &real, true).await;
            status.ok_or_else(|| manager_error(OPERATION, cwd, STATUS_UNREAD, None))
        })
    }

    /// Nothing to forget: [`GitWorkflow::local_status`] reads the checkout each time.
    fn invalidate_local_status<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn create_worktree<'a>(
        &'a self,
        input: CreateWorktreeInput<'a>,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        self.create_worktree_reporting(input, None, None)
    }

    fn create_worktree_reporting<'a>(
        &'a self,
        input: CreateWorktreeInput<'a>,
        progress: Option<&'a dyn CreateWorktreeProgress>,
        attempt: Option<&'a CreationAttempt>,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        const OPERATION: &str = "GitWorkflowService.createWorktree";
        Box::pin(async move {
            let cwd = input.cwd;
            self.ensure_git_command(OPERATION, cwd).await?;
            let settings = self.creation_settings(cwd).await;
            let options = CreateWorktreeOptions {
                worktrees_directory: &settings.worktrees_directory,
                default_worktrees_dir: &self.worktrees_dir,
                home: &self.home_directory,
                submodules: settings.submodules.as_deref(),
                checkout_cache: self.vcs.checkout_cache().filter(|_| settings.fast_checkout),
                on_checked_out: None,
                progress,
                attempt,
            };
            let node = self.vcs.node();
            let config = NodeLock {
                node,
                cwd,
                lock: WriteLock::SharedConfig,
            };
            let work = async {
                let work = create_worktree_locked(&self.git, input, options, &config);
                let created = ended_on_drop(work).await?;
                if let (Some(branch), Some(_)) = (input.new_ref_name, input.base_ref_name) {
                    share_branch_base(node, cwd, branch).await;
                }
                Ok(created)
            };
            let created = self.write(cwd, WriteLock::Repository, work).await;
            created.map_err(|cause| failed(cause, OPERATION, "git worktree add", cwd))
        })
    }

    fn list_local_branch_names<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, Value>> {
        Box::pin(async move {
            self.ensure_git_command("GitWorkflowService.listLocalBranchNames", cwd)
                .await?;
            self.host.list_local_branch_names(cwd).await
        })
    }

    fn resolve_primary_remote_name<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<String, Value>> {
        Box::pin(async move {
            self.ensure_git_command("GitWorkflowService.resolvePrimaryRemoteName", cwd)
                .await?;
            self.host.resolve_primary_remote_name(cwd).await
        })
    }

    fn resolve_remote_tracking_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        fallback_remote_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteTrackingCommit, Value>> {
        const OPERATION: &str = "GitVcsDriver.resolveRemoteTrackingCommit";
        Box::pin(async move {
            self.ensure_git_command("GitWorkflowService.resolveRemoteTrackingCommit", cwd)
                .await?;
            let run = |operation: &'static str, args: &[&str]| {
                let args = args.iter().map(|arg| (*arg).to_owned()).collect();
                let run = GitRun::new(operation, cwd, args);
                async move { execute_git(&self.git, &run).await }
            };
            let resolved = async {
                let remotes = run("GitVcsDriver.listRemoteNames", &["remote"]).await?;
                let names = parse_remote_names(&remotes.stdout);
                let remote_ref_name = match parse_remote_ref_with_remote_names(ref_name, &names) {
                    Some(_) => trim_ascii(ref_name).to_owned(),
                    None => format!("{fallback_remote_name}/{ref_name}"),
                };
                let commit = format!("refs/remotes/{remote_ref_name}^{{commit}}");
                let parsed = run(OPERATION, &["rev-parse", "--verify", &commit]).await?;
                Ok(RemoteTrackingCommit {
                    commit_sha: js_trim(&parsed.stdout).to_owned(),
                    remote_ref_name,
                })
            };
            let resolved: Result<_, GitFailure> = resolved.await;
            resolved.map_err(|cause| failed(cause, OPERATION, "git rev-parse", cwd))
        })
    }

    fn prune_worktrees<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<(), Value>> {
        const OPERATION: &str = "GitWorkflowService.pruneWorktrees";
        Box::pin(async move {
            self.ensure_git_command(OPERATION, cwd).await?;
            let work = git_branch_run::prune_worktrees(&self.git, cwd);
            let pruned = self.write(cwd, WriteLock::Repository, work).await;
            pruned.map_err(|cause| failed(cause, OPERATION, "git worktree prune", cwd))
        })
    }
}

impl TaskFolderGit for ServerGitWorkflow {
    fn current_branch<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>> {
        const OPERATION: &str = "GitWorkflowService.currentBranch";
        Box::pin(async move {
            if self.detect(OPERATION, cwd).await?.is_none() {
                return Ok(None);
            }
            let current = git_worktree_base_run::current_branch(&self.git, cwd).await;
            current.map_err(|cause| failed(cause, OPERATION, "git symbolic-ref", cwd))
        })
    }

    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        const OPERATION: &str = "GitVcsDriver.resolveDefaultBranchName";
        Box::pin(async move {
            let name =
                git_worktree_base_run::resolve_default_branch_name(&self.git, cwd, remote_name);
            (name.await).map_err(|cause| failed(cause, OPERATION, "git symbolic-ref", cwd))
        })
    }

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteTrackingCommit>, Value>> {
        const OPERATION: &str = "GitWorkflowService.fetchWorktreeBaseCommit";
        Box::pin(async move {
            self.ensure_git_command(OPERATION, cwd).await?;
            let work = git_worktree_base_run::fetch_worktree_base_commit(&self.git, cwd, ref_name);
            let fetched = self.write(cwd, WriteLock::Repository, work).await;
            fetched.map_err(|cause| failed(cause, OPERATION, "git fetch", cwd))
        })
    }

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
        force: bool,
    ) -> BoxFuture<'a, Result<(), Value>> {
        const OPERATION: &str = "GitWorkflowService.removeWorktree";
        Box::pin(async move {
            self.ensure_git_command(OPERATION, cwd).await?;
            let work = git_worktree_run::remove_worktree(&self.git, cwd, path, force);
            let removed = self.write(cwd, WriteLock::Repository, work).await;
            removed.map_err(|cause| failed(cause, OPERATION, "git worktree remove", cwd))
        })
    }

    fn delete_local_branch<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        const OPERATION: &str = "GitWorkflowService.deleteLocalBranch";
        Box::pin(async move {
            self.ensure_git_command(OPERATION, cwd).await?;
            let work = git_branch_run::delete_local_branch(&self.git, cwd, ref_name, true);
            let deleted = self.write(cwd, WriteLock::SharedConfig, work).await;
            deleted.map_err(|cause| failed(cause, OPERATION, "git branch", cwd))
        })
    }

    fn rename_branch<'a>(
        &'a self,
        cwd: &'a str,
        old_branch: &'a str,
        new_branch: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        const OPERATION: &str = "GitWorkflowService.renameBranch";
        Box::pin(async move {
            let resolved = resolve_repository(&self.registry, cwd).await;
            resolved.map_err(|cause| {
                let detail = "Failed to resolve the VCS driver for this Git workflow.";
                manager_error(OPERATION, cwd, detail, Some(cause))
            })?;
            let work = git_worktree_base_run::rename_branch_exactly(
                &self.git, cwd, old_branch, new_branch,
            );
            let renamed = self.write(cwd, WriteLock::SharedConfig, work).await;
            renamed.map_err(|cause| failed(cause, OPERATION, "git branch", cwd))
        })
    }
}
