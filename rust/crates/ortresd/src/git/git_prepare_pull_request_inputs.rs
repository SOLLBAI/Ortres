//! [`PreparePullRequestInputs`] over Node: its checkout guard, its locks, its status fetch and
//! caches, the worktree settings and the setup script.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_protocol::{CauseReason, Failure};
use serde_json::{Value, json};

use crate::git_prepare_pull_request_thread::{
    Lease, PreparePullRequestInputs, PullRequestWorktreePlan,
};
use crate::git_without_node::refusals::BUSY;
use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::{NodeCallError, NodeCalls};
use crate::source_control::server_source_control_host::git::LeaseCheck;
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner::{FETCH_FOR_STATUS, INVALIDATE_STATUS};
use crate::vcs_write::{
    CHECKOUT_IDLE, CREATE_WORKTREE_PLAN, NotGiven, WorktreePlan, WriteLease, WriteLock,
    refresh_status_after,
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
        match WriteLease::ask(self.node(), cwd, lock).await {
            Ok(lease) => Ok(Box::new(lease)),
            Err(NotGiven::Busy) => Err(manager_failure(cwd, BUSY)),
            Err(NotGiven::Refused) => Err(self.unanswered(cwd, None, HandBack::Lease)),
        }
    }

    /// `left` is for Node. Without one, the reason that this process gave itself.
    fn unanswered(&self, cwd: &str, error: Option<&NodeCallError>, left: HandBack) -> Failure {
        if !self.node().answers_here() {
            return hand_back_because(left);
        }
        let reason = match error {
            Some(NodeCallError::Failed(reasons)) => {
                reasons.iter().find_map(|reason| match reason {
                    CauseReason::Die(Value::String(message)) => Some(message.as_str()),
                    _ => None,
                })
            }
            _ => None,
        };
        let unknown = "The state of this repository could not be read.";
        manager_failure(cwd, reason.unwrap_or(unknown))
    }
}

fn manager_failure(cwd: &str, detail: &str) -> Failure {
    Failure::Fail(json!({
        "_tag": "GitManagerError",
        "operation": "preparePullRequestThread",
        "cwd": cwd,
        "detail": detail,
    }))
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
                answer => Err(self.unanswered(cwd, answer.err().as_ref(), HandBack::NodeCall)),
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
                .map_err(|error| self.unanswered(cwd, Some(&error), HandBack::NodeCall))?;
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

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::vcs_write::{LOCK_TIMED_OUT, WRITE_LEASE};

    /// Without Node, where `tag` fails for `reason`.
    fn failing(tag: &'static str, reason: String) -> NodePullRequestInputs {
        let vcs = Arc::new(VcsState::default());
        vcs.node().answer_here(Box::new(move |asked, _| {
            let failed = vec![CauseReason::Die(json!(reason))];
            let answer = if asked == tag {
                Err(failed)
            } else {
                Ok(Value::Null)
            };
            Some(Box::pin(std::future::ready(answer)))
        }));
        NodePullRequestInputs { vcs }
    }

    #[tokio::test]
    async fn says_without_node_what_keeps_the_thread_from_its_checkout() {
        let busy = failing(WRITE_LEASE, format!("Write lease a {LOCK_TIMED_OUT}"));
        let refused = busy.with_checkout_lease("/a").await.err();
        assert_eq!(refused, Some(manager_failure("/a", BUSY)));

        let gone = failing(WRITE_LEASE, "made up".to_owned());
        let refused = gone.with_checkout_lease("/a").await.err();
        let unknown = "The state of this repository could not be read.";
        assert_eq!(refused, Some(manager_failure("/a", unknown)));

        let reason = "The task folders could not be read from the server's database.";
        let unread = failing(CREATE_WORKTREE_PLAN, reason.to_owned());
        let refused = unread.worktree_creation_options("/a", None).await.err();
        assert_eq!(refused, Some(manager_failure("/a", reason)));
    }

    #[tokio::test]
    async fn leaves_what_node_did_not_answer_to_node() {
        let inputs = NodePullRequestInputs {
            vcs: Arc::new(VcsState::default()),
        };
        let refused = inputs.with_checkout_lease("/a").await.err();
        assert_eq!(refused, Some(hand_back_because(HandBack::Lease)));
        let refused = inputs.worktree_creation_options("/a", None).await.err();
        assert_eq!(refused, Some(hand_back_because(HandBack::NodeCall)));
    }
}
