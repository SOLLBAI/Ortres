#![allow(dead_code)]

//! The methods of `apps/server/src/git/GitWorkflowService.ts` that the ported code around it
//! calls. The product's is [`crate::server_git_workflow::ServerGitWorkflow`].
//!
//! An error is the `GitCommandError` or `GitManagerError` as JSON, with its `cause`.

use futures::future::BoxFuture;
use ortres_orchestration::thread_launch_service::CreateWorktreeProgress;
use serde_json::Value;

use crate::git_worktree_run::{CreateWorktreeInput, CreationAttempt};

/// What `resolveRemoteTrackingCommit` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTrackingCommit {
    pub commit_sha: String,
    pub remote_ref_name: String,
}

pub trait GitWorkflow: Send + Sync {
    /// The root of the Git repository `cwd` is in; `None` outside one.
    fn repository_root<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>>;

    fn has_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>>;

    /// `VcsStatusLocalResult`.
    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, Value>>;

    fn invalidate_local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()>;

    /// `VcsCreateWorktreeResult`. Dropping the future must end the git it started.
    fn create_worktree<'a>(
        &'a self,
        input: CreateWorktreeInput<'a>,
    ) -> BoxFuture<'a, Result<Value, Value>>;

    /// [`Self::create_worktree`] that reports on its way. A Git of tests reports nothing.
    fn create_worktree_reporting<'a>(
        &'a self,
        input: CreateWorktreeInput<'a>,
        _progress: Option<&'a dyn CreateWorktreeProgress>,
        _attempt: Option<&'a CreationAttempt>,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        self.create_worktree(input)
    }

    fn list_local_branch_names<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, Value>>;

    fn resolve_primary_remote_name<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<String, Value>>;

    fn resolve_remote_tracking_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        fallback_remote_name: &'a str,
    ) -> BoxFuture<'a, Result<RemoteTrackingCommit, Value>>;

    fn prune_worktrees<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<(), Value>>;
}
