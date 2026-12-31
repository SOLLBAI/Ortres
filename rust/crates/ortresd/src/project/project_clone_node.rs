//! What only Node can do around a clone or a publish, asked over `nodeRequests`: creating a
//! project and recording a finished checkout are orchestration writes, and Node keeps its own
//! repository identity and status caches.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::node_calls::NodeCalls;
use crate::project::project_clone_tracker::{
    CreateProjectInput, OnClonedInput, ProjectCloneCreateError, ProjectCloneHooks,
};

pub const CREATE: &str = "projectCloneCreate";
pub const DONE: &str = "projectCloneDone";
pub const PUBLISHED: &str = "sourceControlPublished";
/// Under the 40 seconds Node gives a handler.
const TIMEOUT: Duration = Duration::from_secs(35);

/// Re-reads a folder's repository identity and git status in ortresd.
pub type Refresh = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone)]
pub struct NodeProjectCloneHooks {
    node: Arc<NodeCalls>,
    refresh: Refresh,
}

impl NodeProjectCloneHooks {
    pub fn new(node: Arc<NodeCalls>, refresh: Refresh) -> Self {
        Self { node, refresh }
    }

    /// Refreshes both servers after a publish, which leaves a new remote even when its push fails.
    pub async fn published(&self, cwd: String) {
        let payload = json!({ "cwd": cwd });
        if self.node.call(PUBLISHED, payload, TIMEOUT).await.is_err() {
            eprintln!("ortresd: the server did not refresh a published repository");
        }
        (self.refresh)(cwd).await;
    }
}

fn create_failed() -> ProjectCloneCreateError {
    ProjectCloneCreateError::Other("Failed to create clone project.".to_owned())
}

fn created(answer: &Value) -> Result<(), ProjectCloneCreateError> {
    match answer["status"].as_str() {
        Some("created") => Ok(()),
        Some("conflict") => {
            Err(answer["conflictingProjectId"]
                .as_str()
                .map_or_else(create_failed, |id| ProjectCloneCreateError::Conflict {
                    conflicting_project_id: id.to_owned(),
                }))
        }
        _ => Err(create_failed()),
    }
}

impl ProjectCloneHooks for NodeProjectCloneHooks {
    fn create_project(
        &self,
        input: CreateProjectInput,
    ) -> BoxFuture<'static, Result<(), ProjectCloneCreateError>> {
        let node = Arc::clone(&self.node);
        Box::pin(async move {
            let payload = json!({
                "projectId": input.project_id,
                "title": input.title,
                "workspaceRoot": input.workspace_root,
            });
            let answer = node.call(CREATE, payload, TIMEOUT).await;
            created(&answer.map_err(|_| create_failed())?)
        })
    }

    fn on_cloned(&self, input: OnClonedInput) -> BoxFuture<'static, Result<(), String>> {
        let this = self.clone();
        Box::pin(async move {
            let payload = json!({
                "projectId": input.project_id,
                "workspaceRoot": input.workspace_root,
            });
            let recorded = this.node.call(DONE, payload, TIMEOUT).await;
            (this.refresh)(input.workspace_root).await;
            recorded.map(|_| ()).map_err(|_| {
                "The repository was cloned, but its project could not be updated. Retry to finish."
                    .to_owned()
            })
        })
    }
}

/// A Node server that answers `nodeRequests` from a closure and keeps what it was asked.
#[cfg(test)]
pub(crate) mod test_node {
    use crate::node_calls::test_link::FakeLink as _;
    use std::sync::{Arc, Mutex, PoisonError};

    use futures::StreamExt as _;
    use ortres_protocol::{CauseReason, Exit};
    use serde_json::{Value, json};

    use crate::node_calls::NodeCalls;

    pub(crate) struct FakeNode {
        pub node: Arc<NodeCalls>,
        log: Arc<Mutex<Vec<(String, Value)>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl FakeNode {
        /// Asked so far, as `(tag, payload)`.
        pub(crate) fn asked(&self) -> Vec<(String, Value)> {
            self.log
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    impl Drop for FakeNode {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    pub(crate) fn died() -> Exit {
        Exit::Failure(vec![CauseReason::Die(json!("failed"))])
    }

    pub(crate) fn start(answer: impl Fn(&str, &Value) -> Exit + Send + 'static) -> FakeNode {
        start_on(Arc::new(NodeCalls::default()), answer)
    }

    /// `start` on calls someone else holds, as `VcsState` does.
    pub(crate) fn start_on(
        node: Arc<NodeCalls>,
        answer: impl Fn(&str, &Value) -> Exit + Send + 'static,
    ) -> FakeNode {
        let mut requests = node.subscribe();
        let calls = Arc::clone(&node);
        let log = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&log);
        let task = tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                for request in batch {
                    let tag = request["tag"].as_str().unwrap_or_default().to_owned();
                    let payload = request["payload"].clone();
                    let exit = answer(&tag, &payload);
                    seen.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((tag, payload));
                    calls.answer(request["id"].as_u64().unwrap_or_default(), exit);
                }
            }
        });
        FakeNode { node, log, task }
    }
}

#[cfg(test)]
#[path = "project_clone_node_tests.rs"]
mod tests;
