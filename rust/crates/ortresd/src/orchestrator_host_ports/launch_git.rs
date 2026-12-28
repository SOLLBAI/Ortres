#![allow(dead_code)]

//! The Git of a thread launch (`GitWorkflowService`), over the server's own.

use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use ortres_orchestration::thread_launch_service::{
    Answer, CreateWorktreeError, CreateWorktreeInput, CreateWorktreeProgress, CreatedWorktree,
    LaunchGit, RenameBranchInput, WorktreeBaseCommit, WorktreeBaseRemote,
};
use serde_json::Value;
use tokio::sync::watch;

use super::launch::{Creations, cause_of};
use crate::git_workflow_service::GitWorkflow;
use crate::git_worktree_run::{CreateWorktreeInput as WorktreeInput, CreationAttempt};
use crate::project::project_service::blocking;
use crate::server_git_workflow::ServerGitWorkflow;
use crate::workspace::task_folders::TaskFolderGit;
use crate::workspace::workspace_lease::ENDING;

pub struct LaunchedGit {
    git: Arc<ServerGitWorkflow>,
    creations: Creations,
}

fn refused(error: Value) -> CreateWorktreeError {
    let missing = error["reason"] == "ref_not_found";
    let cause = cause_of(error);
    if missing {
        CreateWorktreeError::RefNotFound(cause)
    } else {
        CreateWorktreeError::Other(cause)
    }
}

fn unfinished(message: &str) -> CreateWorktreeError {
    CreateWorktreeError::Other(message.into())
}

impl LaunchedGit {
    pub fn new(git: Arc<ServerGitWorkflow>) -> Self {
        Self {
            git,
            creations: Creations::default(),
        }
    }

    /// In a task of its own, which a dropped caller leaves to end Git and to clean up.
    async fn create(
        &self,
        input: CreateWorktreeInput,
        progress: Arc<dyn CreateWorktreeProgress>,
    ) -> Result<CreatedWorktree, CreateWorktreeError> {
        let claimed = Arc::<OnceLock<String>>::default();
        let running = self.creations.begin(Arc::clone(&claimed));
        let attempt = Arc::new(CreationAttempt::claiming(claimed));
        // Dropped with this future, which the task sees.
        let (_caller, mut gone) = watch::channel(());
        let mut stopping = ENDING.stopping();
        let git = Arc::clone(&self.git);
        let creation = ENDING.outlive(async move {
            let _running = running;
            let (cwd, branch) = (input.cwd.clone(), input.new_ref_name.clone());
            let mut work = Box::pin({
                let (git, attempt) = (Arc::clone(&git), Arc::clone(&attempt));
                async move {
                    let input = WorktreeInput {
                        cwd: &input.cwd,
                        ref_name: &input.ref_name,
                        new_ref_name: Some(&input.new_ref_name),
                        base_ref_name: Some(&input.base_ref_name),
                        path: None,
                    };
                    git.create_worktree_reporting(input, Some(progress.as_ref()), Some(&attempt))
                        .await
                }
            });
            tokio::select! {
                biased;
                created = &mut work => return Some(created),
                _ = gone.changed() => {}
                _ = stopping.wait_for(|stopping| *stopping) => {}
            }
            // Blocks until Git has ended, and the runtime has one thread.
            blocking(move || drop(work)).await;
            git.abandon_worktree(&cwd, &branch, &attempt).await;
            None
        });
        let created = match creation.await {
            Ok(Some(created)) => created.map_err(refused)?,
            Ok(None) => return Err(unfinished("The server stopped the checkout.")),
            Err(error) => return Err(CreateWorktreeError::Other(error.into())),
        };
        let worktree = &created["worktree"];
        match (worktree["path"].as_str(), worktree["refName"].as_str()) {
            (Some(path), Some(ref_name)) => Ok(CreatedWorktree {
                path: path.to_owned(),
                ref_name: ref_name.to_owned(),
            }),
            _ => Err(unfinished("The new worktree has no path.")),
        }
    }
}

impl LaunchGit for LaunchedGit {
    fn repository_root<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        Box::pin(async move { self.git.repository_root(cwd).await.map_err(cause_of) })
    }

    fn has_commit<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, bool> {
        Box::pin(async move { self.git.has_commit(cwd, ref_name).await.map_err(cause_of) })
    }

    fn has_ref_named<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, bool> {
        Box::pin(async move {
            let found = self.git.has_ref_named(cwd, ref_name).await;
            found.map_err(cause_of)
        })
    }

    fn list_local_branch_names<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>> {
        Box::pin(async move {
            let names = self.git.list_local_branch_names(cwd).await;
            names.map_err(cause_of)
        })
    }

    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        Box::pin(async move { self.git.current_branch(cwd).await.map_err(cause_of) })
    }

    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String> {
        Box::pin(async move {
            let name = self.git.resolve_primary_remote_name(cwd).await;
            name.map_err(cause_of)
        })
    }

    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>> {
        Box::pin(async move {
            let name = self.git.resolve_default_branch_name(cwd, remote_name).await;
            name.map_err(cause_of)
        })
    }

    fn resolve_worktree_base_remote<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> Answer<'a, Option<WorktreeBaseRemote>> {
        Box::pin(async move {
            let remote = self.git.resolve_worktree_base_remote(cwd, ref_name).await;
            let remote = remote.map_err(cause_of)?;
            Ok(remote.map(|(remote_name, branch_name)| WorktreeBaseRemote {
                remote_name,
                branch_name,
            }))
        })
    }

    /// `ref_name` is what `remote` was resolved from.
    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        _ref_name: &'a str,
        remote: &'a WorktreeBaseRemote,
    ) -> Answer<'a, Option<WorktreeBaseCommit>> {
        Box::pin(async move {
            let (name, branch) = (&remote.remote_name, &remote.branch_name);
            let base = self.git.fetch_base_commit_of(cwd, name, branch).await;
            Ok(base.map_err(cause_of)?.map(|base| WorktreeBaseCommit {
                commit_sha: base.commit_sha,
                remote_ref_name: base.remote_ref_name,
            }))
        })
    }

    fn create_worktree<'a>(
        &'a self,
        input: CreateWorktreeInput,
        progress: Arc<dyn CreateWorktreeProgress>,
    ) -> BoxFuture<'a, Result<CreatedWorktree, CreateWorktreeError>> {
        Box::pin(self.create(input, progress))
    }

    fn remove_worktree<'a>(&'a self, cwd: &'a str, path: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            self.creations.ended(path).await;
            let removed = self.git.remove_worktree(cwd, path, true).await;
            removed.map_err(cause_of)
        })
    }

    fn delete_local_branch<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, ()> {
        Box::pin(async move {
            let deleted = self.git.delete_local_branch(cwd, ref_name).await;
            deleted.map_err(cause_of)
        })
    }

    fn rename_branch(&self, input: RenameBranchInput) -> Answer<'_, String> {
        Box::pin(async move {
            let (cwd, old, new) = (&input.cwd, &input.old_branch, &input.new_branch);
            if !input.exact_name {
                let renamed = self.git.rename_branch_freely(cwd, old, new).await;
                return renamed.map_err(cause_of);
            }
            let renamed = self.git.rename_branch(cwd, old, new).await;
            renamed.map_err(cause_of)?;
            Ok(input.new_branch)
        })
    }
}

#[cfg(test)]
#[path = "launch_git_tests.rs"]
mod tests;
