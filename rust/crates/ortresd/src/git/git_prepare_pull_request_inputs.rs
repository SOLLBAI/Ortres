//! [`PreparePullRequestInputs`] over Node: its checkout guard, its locks, its status fetch and
//! caches, the worktree settings and the setup script.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_protocol::Failure;
use serde_json::{Value, json};

use crate::git_prepare_pull_request_thread::{
    Lease, PreparePullRequestInputs, PullRequestWorktreePlan,
};
use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::source_control::server_source_control_host::git::LeaseCheck;
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner::{FETCH_FOR_STATUS, INVALIDATE_STATUS};
use crate::vcs_write::{
    CHECKOUT_IDLE, CREATE_WORKTREE_PLAN, WorktreePlan, WriteLease, WriteLock, refresh_status_after,
};

/// The operation of the orchestration bridge that runs a thread's setup script.
const SETUP_SCRIPT: &str = "projectSetupScript";
/// The limit of `statusDetails`' own fetch of the upstream.
const STATUS_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// Past Node's 30 s wait for a lock (`ACQUIRE_TIMEOUT`).
const ASK_TIMEOUT: Duration = Duration::from_secs(35);

pub struct NodePullRequestInputs {
    pub vcs: Arc<VcsState>,
}

impl Lease for WriteLease {
    fn check(&self) -> LeaseCheck {
        WriteLease::check(self)
    }

    fn release(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(WriteLease::release(*self))
    }
}

impl NodePullRequestInputs {
    fn node(&self) -> &Arc<NodeCalls> {
        self.vcs.node()
    }

    async fn lease(&self, cwd: &str, lock: WriteLock<'_>) -> Result<Box<dyn Lease>, Failure> {
        let lease = WriteLease::acquire(self.node(), cwd, lock).await;
        let lease = lease.ok_or_else(|| hand_back_because(HandBack::Lease))?;
        Ok(Box::new(lease))
    }
}

impl PreparePullRequestInputs for NodePullRequestInputs {
    fn answers_here(&self) -> bool {
        self.vcs.node().answers_here()
    }

    fn assert_checkout_idle<'a>(
        &'a self,
        operation: &'a str,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<(), Failure>> {
        Box::pin(async move {
            let payload = json!({ "operation": operation, "cwd": cwd });
            match self.node().call(CHECKOUT_IDLE, payload, ASK_TIMEOUT).await {
                Ok(Value::Bool(true)) => Ok(()),
                // Without Node a busy checkout is refused here.
                Ok(mut answer) if answer.get("error").is_some() => {
                    Err(Failure::Fail(answer["error"].take()))
                }
                // Node refuses a busy checkout in its own words.
                _ => Err(hand_back_because(HandBack::NodeCall)),
            }
        })
    }

    fn with_checkout_lease<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>> {
        Box::pin(self.lease(cwd, WriteLock::Checkout))
    }

    fn with_ref_writes<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>> {
        Box::pin(self.lease(cwd, WriteLock::Repository))
    }

    fn refresh_status_upstream<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let payload = json!({ "cwd": cwd });
            let fetched = self
                .node()
                .call(FETCH_FOR_STATUS, payload, STATUS_FETCH_TIMEOUT)
                .await;
            if fetched.is_err() {
                tracing::warn!(cwd, "the upstream was not refreshed before reading status");
            }
        })
    }

    fn worktree_creation_options<'a>(
        &'a self,
        cwd: &'a str,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<PullRequestWorktreePlan, Failure>> {
        Box::pin(async move {
            if thread_id.is_some() {
                crate::node_dispatch::ready_for_git(self.node()).await?;
            }
            // Node decodes a `VcsCreateWorktreeInput`; the ref plays no part in the settings.
            let mut payload = json!({ "cwd": cwd, "refName": "HEAD", "path": null });
            if let Some(thread_id) = thread_id {
                payload["threadId"] = json!(thread_id);
            }
            let plan = self
                .node()
                .call(CREATE_WORKTREE_PLAN, payload, ASK_TIMEOUT)
                .await
                .map_err(|_| hand_back_because(HandBack::NodeCall))?;
            // Null where the project's worktrees are task folders.
            WorktreePlan::parse(&plan).ok_or_else(|| hand_back_because(HandBack::Unsupported))
        })
    }

    fn run_for_thread<'a>(
        &'a self,
        thread_id: &'a str,
        project_cwd: &'a str,
        worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let input = json!({
                "threadId": thread_id,
                "projectCwd": project_cwd,
                "worktreePath": worktree_path,
            });
            crate::node_dispatch::dispatch(self.node(), SETUP_SCRIPT, input)
                .await
                .map(|_| ())
                .map_err(|refusal| refusal.message)
        })
    }

    fn invalidate_status(&self, cwd: &str) {
        self.vcs.status_caches().forget_refs(cwd);
        let node = Arc::clone(self.node());
        let payload = json!({ "cwd": cwd });
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = node.call(INVALIDATE_STATUS, payload, ASK_TIMEOUT).await;
            });
        }
    }

    fn refresh_git_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move { refresh_status_after(&self.vcs, cwd) })
    }
}
