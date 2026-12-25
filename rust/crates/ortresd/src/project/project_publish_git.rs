//! The git publishing needs, under Node's shared-config lock: `ensureRemote`, the
//! `pushCurrentBranch` path with a named remote, and `invalidateRefs`.
#![allow(dead_code)]

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::Value;

use crate::git_command_error::context_error;
use crate::git_execute::{GitFailure, GitRun, execute_git};
use crate::node_calls::NodeCalls;
use crate::project::project_clone_git::{InvalidateRefs, PublishGit};
use crate::source_control::server_source_control_host::git::HostGit;
use crate::vcs_write::{WriteLease, WriteLock};

const PUSH: &str = "GitVcsDriver.pushCurrentBranch.pushWithRequestedRemote";

/// Drops ortresd's own cached refs of a folder.
pub type ForgetRefs = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
pub struct HostPublishGit {
    git: String,
    host: Arc<HostGit>,
    node: Arc<NodeCalls>,
}

impl HostPublishGit {
    /// `host` writes through the same executable as `git`.
    pub fn new(git: String, host: Arc<HostGit>, node: Arc<NodeCalls>) -> Self {
        Self { git, host, node }
    }

    async fn config_lease(&self, operation: &str, cwd: &str) -> Result<WriteLease, Value> {
        WriteLease::acquire(&self.node, cwd, WriteLock::SharedConfig)
            .await
            .ok_or_else(|| {
                context_error(
                    operation,
                    cwd,
                    &[],
                    "The server did not lend its git config lock.",
                )
            })
    }

    /// The checked-out branch; `None` on a detached HEAD.
    async fn branch(&self, operation: &str, cwd: &str) -> Result<Option<String>, Value> {
        let args = ["symbolic-ref", "--quiet", "--short", "HEAD"].map(str::to_owned);
        let mut run = GitRun::new(operation, cwd, args.to_vec());
        run.allow_non_zero_exit = true;
        let result = execute_git(&self.git, &run)
            .await
            .map_err(|failure| error_of(failure, operation, cwd))?;
        let branch = result.stdout.trim();
        Ok((result.exit_code == Some(0) && !branch.is_empty()).then(|| branch.to_owned()))
    }

    /// `recordPushedUpstream`: what `push -u` sets. The push stands when this fails.
    async fn record_upstream(
        &self,
        cwd: &str,
        branch: &str,
        remote: &str,
        published: &str,
    ) -> Result<(), Value> {
        let lease = self
            .config_lease("GitVcsDriver.writeConfigValue", cwd)
            .await?;
        let written = async {
            let merge = format!("refs/heads/{published}");
            let host = &self.host;
            host.write_config_value(cwd, &format!("branch.{branch}.merge"), &merge)
                .await?;
            host.write_config_value(cwd, &format!("branch.{branch}.remote"), remote)
                .await?;
            let rebase = host
                .read_config_value(cwd, "branch.autoSetupRebase")
                .await?;
            if matches!(rebase.as_deref(), Some("always" | "remote")) {
                host.write_config_value(cwd, &format!("branch.{branch}.rebase"), "true")
                    .await?;
            }
            Ok(())
        }
        .await;
        lease.release().await;
        written
    }

    async fn push(&self, cwd: &str, remote: &str) -> Result<String, Value> {
        let Some(branch) = self.branch(PUSH, cwd).await? else {
            return Err(context_error(
                "GitVcsDriver.pushCurrentBranch",
                cwd,
                &["push".to_owned()],
                "Cannot push from detached HEAD.",
            ));
        };
        // `resolvePublishBranchName`.
        let published = branch
            .strip_prefix(remote)
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|rest| !rest.is_empty())
            .unwrap_or(&branch);
        let target = format!("HEAD:refs/heads/{published}");
        let args = ["push", "--", remote, &target].map(str::to_owned);
        let mut run = GitRun::new(PUSH, cwd, args.to_vec());
        run.env = vec![("LANGUAGE".to_owned(), "C".to_owned())];
        run.timeout = None;
        execute_git(&self.git, &run)
            .await
            .map_err(|failure| error_of(failure, PUSH, cwd))?;
        if self
            .record_upstream(cwd, &branch, remote, published)
            .await
            .is_err()
        {
            eprintln!("ortresd: pushed, but could not record the branch upstream");
        }
        Ok(branch)
    }
}

fn error_of(failure: GitFailure, operation: &str, cwd: &str) -> Value {
    match failure {
        GitFailure::Error(error) => error,
        GitFailure::HandBack => context_error(operation, cwd, &[], "Failed to spawn Git process."),
    }
}

impl PublishGit for HostPublishGit {
    fn ensure_remote(
        &self,
        cwd: String,
        preferred_name: String,
        url: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        let this = self.clone();
        Box::pin(async move {
            let lease = this
                .config_lease("GitVcsDriver.ensureRemote.add", &cwd)
                .await?;
            let remote = this.host.ensure_remote(&cwd, &preferred_name, &url).await;
            lease.release().await;
            remote
        })
    }

    fn push_current_branch(
        &self,
        cwd: String,
        remote_name: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        let this = self.clone();
        Box::pin(async move { this.push(&cwd, &remote_name).await })
    }

    fn status_branch(&self, cwd: String) -> BoxFuture<'static, Result<Option<String>, Value>> {
        let this = self.clone();
        Box::pin(async move { this.branch("GitVcsDriver.statusDetails", &cwd).await })
    }
}

/// `GitVcsDriver.invalidateRefs`: Node drops its ref caches as it takes a lease back, then
/// ortresd drops its own.
pub fn invalidate_refs(node: Arc<NodeCalls>, forget: ForgetRefs) -> InvalidateRefs {
    Arc::new(move |cwd| {
        let (node, forget) = (Arc::clone(&node), Arc::clone(&forget));
        Box::pin(async move {
            match WriteLease::acquire(&node, &cwd, WriteLock::Repository).await {
                Some(lease) => lease.release().await,
                None => eprintln!("ortresd: the server kept its cached refs of a written folder"),
            }
            forget(&cwd);
        })
    })
}

#[cfg(test)]
#[path = "project_publish_git_tests.rs"]
mod tests;
