#![allow(clippy::panic)]

//! [`TaskFolderGit`] over the machine's Git.

use futures::future::BoxFuture;
use serde_json::Value;

use crate::git_execute::GitFailure;
use crate::git_workflow_service::RemoteTrackingCommit;
use crate::test_git_workflow::TestGitWorkflow;
use crate::workspace::task_folders::TaskFolderGit;
use crate::{git_branch_run, git_worktree_base_run, git_worktree_run};

fn answered<T>(method: &str, result: Result<T, GitFailure>) -> Result<T, Value> {
    result.map_err(|failure| match failure {
        GitFailure::Error(error) => error,
        GitFailure::Deferred => panic!("{method} handed back"),
    })
}

impl TaskFolderGit for TestGitWorkflow {
    fn current_branch<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(async move {
            let current = git_worktree_base_run::current_branch("git", cwd).await;
            answered("currentBranch", current)
        })
    }

    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(async move {
            let name =
                git_worktree_base_run::resolve_default_branch_name("git", cwd, remote_name).await;
            answered("resolveDefaultBranchName", name)
        })
    }

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteTrackingCommit>, Value>> {
        Box::pin(async move {
            let fetched =
                git_worktree_base_run::fetch_worktree_base_commit("git", cwd, ref_name).await;
            answered("fetchWorktreeBaseCommit", fetched)
        })
    }

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
        force: bool,
    ) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(async move {
            let removed = git_worktree_run::remove_worktree("git", cwd, path, force).await;
            answered("removeWorktree", removed)
        })
    }

    fn delete_local_branch<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(async move {
            let deleted = git_branch_run::delete_local_branch("git", cwd, ref_name, true).await;
            answered("deleteLocalBranch", deleted)
        })
    }

    fn rename_branch<'a>(
        &'a self,
        cwd: &'a str,
        old_branch: &'a str,
        new_branch: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(async move {
            let renamed =
                git_worktree_base_run::rename_branch_exactly("git", cwd, old_branch, new_branch)
                    .await;
            answered("renameBranch", renamed)
        })
    }
}
