#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! [`GitWorkflow`] over the machine's Git, from the driver functions that have a Rust version.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::git_command_error::context_error;
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::git_workflow_service::{GitWorkflow, RemoteTrackingCommit};
use crate::git_worktree_run::{CreateWorktreeInput, CreateWorktreeOptions, create_worktree};
use crate::source_control::server_source_control_host::git::HostGit;
use crate::vcs_driver_registry::{self as registry, VcsDriverRegistry, VcsError, VcsProcessRun};
use crate::vcs_project_config::VcsProjectConfigResolveInput;

/// What Node's spawner reports for a program that is not there.
pub fn missing_program(command: &str) -> Value {
    json!({
        "_tag": "PlatformError",
        "reason": {
            "_tag": "NotFound",
            "module": "ChildProcess",
            "method": "spawn",
            "syscall": format!("spawn {command}"),
        },
    })
}

/// `GitVcsDriver.execute`, for the Git at `git`.
pub async fn execute(git: &str, run: GitRun<'_>) -> Result<GitResult, Value> {
    execute_git(git, &run)
        .await
        .map_err(|failure| match failure {
            GitFailure::Error(error) => error,
            GitFailure::HandBack => {
                let detail = "Failed to spawn Git process.";
                let mut error = context_error(run.operation, run.cwd, &run.args, detail);
                error["cause"] = missing_program("git");
                error
            }
        })
}

fn vcs_error(error: &VcsError) -> Value {
    let mut told = json!({ "_tag": error.tag(), "message": error.message() });
    if let VcsError::ProcessSpawn {
        not_found: true, ..
    } = error
    {
        told["cause"] = missing_program("git");
    }
    told
}

/// Runs before `createWorktree` in the folder it is asked for, and may fail it.
pub type BeforeCreate = Box<dyn Fn(String) -> BoxFuture<'static, Result<(), Value>> + Send + Sync>;

/// Runs at some point of a test's work.
pub type Hook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub struct TestGitWorkflow {
    registry: VcsDriverRegistry,
    git: HostGit,
    default_worktrees_dir: String,
    pub before_create: Option<BeforeCreate>,
    /// Runs after each `listLocalBranchNames`.
    pub on_branch_listing: Mutex<Option<Hook>>,
    /// The methods called, in order.
    pub calls: Mutex<Vec<&'static str>>,
}

impl TestGitWorkflow {
    pub fn new(default_worktrees_dir: &str) -> Self {
        Self::over(registry::vcs_process(), default_worktrees_dir)
    }

    pub fn over(run: VcsProcessRun, default_worktrees_dir: &str) -> Self {
        let definitions = built_in_source_control_definitions().unwrap();
        Self {
            registry: registry::make(run, Arc::new(|_| "auto".to_owned())),
            git: HostGit::new("git".to_owned(), Arc::new(definitions)),
            default_worktrees_dir: default_worktrees_dir.to_owned(),
            before_create: None,
            on_branch_listing: Mutex::default(),
            calls: Mutex::default(),
        }
    }

    fn called(&self, method: &'static str) {
        self.calls.lock().unwrap().push(method);
    }

    async fn rev_parse(&self, cwd: &str, args: &[&str]) -> Option<String> {
        let args = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut run = GitRun::new("TestGitWorkflow", cwd, args);
        run.allow_non_zero_exit = true;
        let result = execute("git", run).await.unwrap();
        (result.exit_code == Some(0)).then(|| result.stdout.trim().to_owned())
    }
}

impl GitWorkflow for TestGitWorkflow {
    fn repository_root<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>> {
        self.called("repositoryRoot");
        Box::pin(async move {
            let input = VcsProjectConfigResolveInput {
                cwd: cwd.to_owned(),
                requested_kind: None,
            };
            match self.registry.detect(&input).await {
                Ok(handle) => Ok(handle
                    .filter(|handle| handle.kind == "git")
                    .map(|handle| handle.repository.root_path)),
                Err(cause) => Err(json!({
                    "_tag": "GitManagerError",
                    "operation": "GitWorkflowService.repositoryRoot",
                    "cwd": cwd,
                    "detail": "Failed to detect a VCS repository for this Git workflow.",
                    "cause": vcs_error(&cause),
                })),
            }
        })
    }

    fn has_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        self.called("hasCommit");
        Box::pin(async move {
            let commit = format!("{ref_name}^{{commit}}");
            let args = ["rev-parse", "--verify", &commit];
            Ok(self.rev_parse(cwd, &args).await.is_some())
        })
    }

    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, Value>> {
        self.called("localStatus");
        Box::pin(async move {
            let args = ["symbolic-ref", "--quiet", "--short", "HEAD"];
            let branch = self.rev_parse(cwd, &args).await;
            Ok(json!({ "isRepo": true, "refName": branch }))
        })
    }

    fn invalidate_local_status<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, ()> {
        self.called("invalidateLocalStatus");
        Box::pin(async {})
    }

    fn create_worktree<'a>(
        &'a self,
        input: CreateWorktreeInput<'a>,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        self.called("createWorktree");
        Box::pin(async move {
            if let Some(before_create) = &self.before_create {
                before_create(input.path.unwrap().to_owned()).await?;
            }
            let options = CreateWorktreeOptions {
                worktrees_directory: "",
                default_worktrees_dir: &self.default_worktrees_dir,
                home: "/nonexistent",
                submodules: None,
                checkout_cache: None,
                on_checked_out: None,
                progress: None,
                attempt: None,
            };
            match create_worktree("git", input, options).await {
                Ok(created) => Ok(created),
                Err(GitFailure::Error(error)) => Err(error),
                Err(GitFailure::HandBack) => panic!("createWorktree handed back"),
            }
        })
    }

    fn list_local_branch_names<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, Value>> {
        self.called("listLocalBranchNames");
        Box::pin(async move {
            let names = self.git.list_local_branch_names(cwd).await;
            let hook = self.on_branch_listing.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook().await;
            }
            names
        })
    }

    fn resolve_primary_remote_name<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<String, Value>> {
        self.called("resolvePrimaryRemoteName");
        Box::pin(self.git.resolve_primary_remote_name(cwd))
    }

    fn resolve_remote_tracking_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        fallback_remote_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteTrackingCommit, Value>> {
        self.called("resolveRemoteTrackingCommit");
        Box::pin(async move {
            let remote_ref_name = format!("{fallback_remote_name}/{ref_name}");
            let remote_ref = format!("refs/remotes/{remote_ref_name}");
            let commit_sha = self.git.resolve_commit(cwd, &remote_ref).await?;
            Ok(RemoteTrackingCommit {
                commit_sha,
                remote_ref_name,
            })
        })
    }

    fn prune_worktrees<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<(), Value>> {
        self.called("pruneWorktrees");
        Box::pin(async move {
            let pruned = crate::git_branch_run::prune_worktrees("git", cwd).await;
            pruned.map_err(|failure| match failure {
                GitFailure::Error(error) => error,
                GitFailure::HandBack => panic!("pruneWorktrees handed back"),
            })
        })
    }
}
