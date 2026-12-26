#![allow(dead_code)]

//! Port of `apps/server/src/git/refreshPushedPullRequests.ts`.

use futures::future::BoxFuture;
use serde_json::Value;

use crate::pull_request::pull_request_service::pull_request_merge_event::{
    ProjectShells, PullRequestService,
};

/// `OrchestratorV2`, which has no Rust version yet.
pub trait PushedThreads: Send + Sync {
    /// The `OrchestrationV2ThreadShell` as JSON.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, Value>>;
}

/// The part of `PullRequestService` a push needs.
pub trait PushedPullRequests: Send + Sync {
    fn refresh_after_turn<'a>(&'a self, project_id: &'a str, pushed: bool) -> BoxFuture<'a, ()>;
}

impl PushedPullRequests for PullRequestService {
    fn refresh_after_turn<'a>(&'a self, project_id: &'a str, pushed: bool) -> BoxFuture<'a, ()> {
        Box::pin(PullRequestService::refresh_after_turn(
            self, project_id, pushed,
        ))
    }
}

pub struct PushedPullRequestServices<'a> {
    pub threads: &'a dyn PushedThreads,
    pub projects: &'a dyn ProjectShells,
    pub pull_requests: &'a dyn PushedPullRequests,
}

/// The fields of `GitRunStackedActionInput` this reads.
#[derive(Debug, Clone, Copy)]
pub struct PushedFrom<'a> {
    pub cwd: &'a str,
    pub thread_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
}

/// `push_status` is the action result's `push.status`. A failed read is logged, not returned.
pub async fn refresh_pushed_pull_requests(
    services: PushedPullRequestServices<'_>,
    input: PushedFrom<'_>,
    push_status: &str,
) {
    if push_status != "pushed" {
        return;
    }
    if let Err(error) = refresh(services, input).await {
        tracing::warn!(
            tag = error["_tag"].as_str(),
            "could not refresh the pull requests of a push"
        );
    }
}

async fn refresh(
    services: PushedPullRequestServices<'_>,
    input: PushedFrom<'_>,
) -> Result<(), Value> {
    let pull_requests = services.pull_requests;
    if let Some(thread_id) = input.thread_id
        && let Some(thread) = services.threads.get_thread_shell(thread_id).await?
    {
        if let Some(project_id) = thread["projectId"].as_str() {
            pull_requests.refresh_after_turn(project_id, true).await;
        }
        return Ok(());
    }
    if let Some(project_id) = input.project_id {
        pull_requests.refresh_after_turn(project_id, true).await;
        return Ok(());
    }
    for project in services.projects.list_shells(None).await? {
        if project["workspaceRoot"].as_str() == Some(input.cwd)
            && let Some(project_id) = project["id"].as_str()
        {
            pull_requests.refresh_after_turn(project_id, true).await;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const PROJECT_ID: &str = "project-1";
    const THREAD_ID: &str = "thread-1";
    const WORKSPACE_ROOT: &str = "/workspace/project";

    struct Fakes {
        thread: Result<Option<Value>, Value>,
        projects: Result<Vec<Value>, Value>,
        refreshed: Mutex<Vec<(String, bool)>>,
    }

    impl Default for Fakes {
        fn default() -> Self {
            Self {
                thread: Ok(Some(json!({ "id": THREAD_ID, "projectId": PROJECT_ID }))),
                projects: Ok(vec![
                    json!({ "id": PROJECT_ID, "workspaceRoot": WORKSPACE_ROOT }),
                ]),
                refreshed: Mutex::default(),
            }
        }
    }

    impl PushedThreads for Fakes {
        fn get_thread_shell<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Option<Value>, Value>> {
            Box::pin(std::future::ready(self.thread.clone()))
        }
    }

    impl ProjectShells for Fakes {
        fn list_shells(
            &self,
            _: Option<Vec<String>>,
        ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
            Box::pin(std::future::ready(self.projects.clone()))
        }

        fn get_shell(&self, _: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
            panic!("not asked")
        }
    }

    impl PushedPullRequests for Fakes {
        fn refresh_after_turn<'a>(
            &'a self,
            project_id: &'a str,
            pushed: bool,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                let refreshed = (project_id.to_owned(), pushed);
                self.refreshed.lock().unwrap().push(refreshed);
            })
        }
    }

    impl Fakes {
        async fn push(
            &self,
            cwd: &str,
            thread_id: Option<&str>,
            project_id: Option<&str>,
            status: &str,
        ) -> Vec<(String, bool)> {
            let services = PushedPullRequestServices {
                threads: self,
                projects: self,
                pull_requests: self,
            };
            let input = PushedFrom {
                cwd,
                thread_id,
                project_id,
            };
            refresh_pushed_pull_requests(services, input, status).await;
            std::mem::take(&mut *self.refreshed.lock().unwrap())
        }
    }

    fn once() -> Vec<(String, bool)> {
        vec![(PROJECT_ID.to_owned(), true)]
    }

    #[tokio::test]
    async fn refreshes_pr_readers_after_a_push_from_a_thread_or_project_but_not_a_local_commit() {
        let fakes = Fakes::default();
        let thread = Some(THREAD_ID);
        assert_eq!(
            fakes.push("/worktree", thread, None, "pushed").await,
            once()
        );
        assert_eq!(
            fakes.push(WORKSPACE_ROOT, None, None, "pushed").await,
            once()
        );
        assert_eq!(fakes.push("/unrelated", None, None, "pushed").await, []);
        let skipped = "skipped_not_requested";
        assert_eq!(fakes.push(WORKSPACE_ROOT, thread, None, skipped).await, []);
        assert_eq!(
            fakes
                .push("/draft-worktree", None, Some(PROJECT_ID), "pushed")
                .await,
            once()
        );
    }

    #[tokio::test]
    async fn a_thread_names_the_project_before_the_input_does() {
        let fakes = Fakes::default();
        let refreshed = fakes
            .push(WORKSPACE_ROOT, Some(THREAD_ID), Some("other"), "pushed")
            .await;
        assert_eq!(refreshed, once());
    }

    #[tokio::test]
    async fn a_missing_thread_falls_back_to_the_project_and_the_folder() {
        let fakes = Fakes {
            thread: Ok(None),
            ..Fakes::default()
        };
        let thread = Some("gone");
        assert_eq!(
            fakes
                .push("/worktree", thread, Some("other"), "pushed")
                .await,
            [("other".to_owned(), true)]
        );
        assert_eq!(
            fakes.push(WORKSPACE_ROOT, thread, None, "pushed").await,
            once()
        );
    }

    #[tokio::test]
    async fn a_failed_read_refreshes_nothing() {
        let fakes = Fakes {
            thread: Err(json!({ "_tag": "OrchestratorProjectionError" })),
            projects: Err(json!({ "_tag": "ProjectStoreV2Error" })),
            ..Fakes::default()
        };
        assert_eq!(
            fakes
                .push(WORKSPACE_ROOT, Some(THREAD_ID), Some(PROJECT_ID), "pushed")
                .await,
            []
        );
        assert_eq!(fakes.push(WORKSPACE_ROOT, None, None, "pushed").await, []);
    }
}
