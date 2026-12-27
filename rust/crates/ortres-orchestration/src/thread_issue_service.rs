#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadIssueService.ts`: issues linked to threads,
//! through the link and unlink commands the server's own surfaces (MCP) go through. A link
//! records how the tracker named the issue when it was made; nothing refreshes it, and opening the
//! issue reads its live state.

use std::future::Future;
use std::ops::Deref;

use serde_json::{Value, json};

use crate::orchestrator::prelude::{list, thread_issue_keys_equal};
use crate::orchestrator::{OrchestratorError, OrchestratorV2};

/// The orchestrator the service links through.
pub trait ThreadIssueOrchestrator {
    type Error;

    fn get_thread_shell(
        &self,
        thread_id: &str,
    ) -> impl Future<Output = Result<Option<Value>, Self::Error>> + Send;

    fn dispatch(&self, command: Value) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

impl<T: Deref<Target = OrchestratorV2> + Sync> ThreadIssueOrchestrator for T {
    type Error = OrchestratorError;

    async fn get_thread_shell(&self, thread_id: &str) -> Result<Option<Value>, OrchestratorError> {
        OrchestratorV2::get_thread_shell(self, thread_id).await
    }

    async fn dispatch(&self, command: Value) -> Result<(), OrchestratorError> {
        OrchestratorV2::dispatch(self, &command).await.map(drop)
    }
}

/// `listLinkedIssueThreads` of `apps/server/src/issue/linkedThreads.ts`, a read of the projection
/// alone.
pub trait LinkedIssueThreads {
    /// `IssueOperationError`.
    type Error;

    /// `IssueLinkedThreadsResult`. The parts of `key` may have spaces around them, which the
    /// adapter trims: `linked_threads::answer` of ortresd compares them as they are. Its `None`,
    /// for a host or scope outside ASCII, means that it does not know, never that no thread is
    /// linked.
    fn list_linked_issue_threads(
        &self,
        key: &ThreadIssueKey,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;
}

/// `ThreadIssueKey`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadIssueKey {
    pub tracker: String,
    pub host: String,
    pub scope: String,
    pub key: String,
}

impl ThreadIssueKey {
    fn to_value(&self) -> Value {
        json!({
            "tracker": self.tracker,
            "host": self.host,
            "scope": self.scope,
            "key": self.key,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadIssueLinkSource {
    Manual,
    Agent,
}

impl ThreadIssueLinkSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkThreadIssueInput {
    pub thread_id: String,
    pub project_id: String,
    pub issue: ThreadIssueKey,
    pub url: String,
    pub display_key: String,
    pub title: String,
    pub source: ThreadIssueLinkSource,
}

pub struct ThreadIssueService<O, L> {
    orchestrator: O,
    linked_issue_threads: L,
    random_uuid: Box<dyn Fn() -> String + Send + Sync>,
}

impl<O, L> ThreadIssueService<O, L>
where
    O: ThreadIssueOrchestrator + Sync,
    L: LinkedIssueThreads + Sync,
{
    pub fn new(
        orchestrator: O,
        linked_issue_threads: L,
        random_uuid: impl Fn() -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            orchestrator,
            linked_issue_threads,
            random_uuid: Box::new(random_uuid),
        }
    }

    fn command_id(&self, tag: &str, thread_id: &str) -> String {
        format!(
            "server:thread-issue-{tag}:{thread_id}:{}",
            (self.random_uuid)()
        )
    }

    async fn is_linked(&self, thread_id: &str, key: &ThreadIssueKey) -> Result<bool, O::Error> {
        let thread = self.orchestrator.get_thread_shell(thread_id).await?;
        let key = key.to_value();
        Ok(thread.is_some_and(|thread| {
            let mut issues = list(&thread, "issues").iter();
            issues.any(|link| thread_issue_keys_equal(link, &key))
        }))
    }

    /// Linking a linked issue is a no-op. Returns whether it was already linked.
    pub async fn link(&self, input: &LinkThreadIssueInput) -> Result<bool, O::Error> {
        if self.is_linked(&input.thread_id, &input.issue).await? {
            return Ok(true);
        }
        self.orchestrator
            .dispatch(json!({
                "type": "thread.issue.link",
                "commandId": self.command_id("link", &input.thread_id),
                "threadId": input.thread_id,
                "tracker": input.issue.tracker,
                "host": input.issue.host,
                "scope": input.issue.scope,
                "key": input.issue.key,
                "projectId": input.project_id,
                "url": input.url,
                "displayKey": input.display_key,
                "title": input.title,
                "source": input.source.as_str(),
            }))
            .await?;
        Ok(false)
    }

    /// Returns whether the issue was linked.
    pub async fn unlink(&self, thread_id: &str, key: &ThreadIssueKey) -> Result<bool, O::Error> {
        if !self.is_linked(thread_id, key).await? {
            return Ok(false);
        }
        self.orchestrator
            .dispatch(json!({
                "type": "thread.issue.unlink",
                "commandId": self.command_id("unlink", thread_id),
                "threadId": thread_id,
                "tracker": key.tracker,
                "host": key.host,
                "scope": key.scope,
                "key": key.key,
            }))
            .await?;
        Ok(true)
    }

    /// `linkedThreads`: every thread the issue is linked to, most recently active first.
    pub async fn linked_threads(&self, key: &ThreadIssueKey) -> Result<Value, L::Error> {
        self.linked_issue_threads
            .list_linked_issue_threads(key)
            .await
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::orchestrator::world::{PROJECT, World, create};

    #[derive(Default)]
    struct Orchestrator {
        shell: Option<Value>,
        unreadable: bool,
        dispatched: Mutex<Vec<Value>>,
    }

    impl ThreadIssueOrchestrator for Orchestrator {
        type Error = OrchestratorError;

        async fn get_thread_shell(
            &self,
            thread_id: &str,
        ) -> Result<Option<Value>, OrchestratorError> {
            if self.unreadable {
                return Err(OrchestratorError::Projection {
                    thread_id: thread_id.to_owned(),
                    cause: None,
                });
            }
            Ok(self.shell.clone())
        }

        async fn dispatch(&self, command: Value) -> Result<(), OrchestratorError> {
            self.dispatched.lock().unwrap().push(command);
            Ok(())
        }
    }

    /// Answers with the key it was asked for, or fails.
    struct LinkedThreads(Result<(), &'static str>);

    impl LinkedIssueThreads for LinkedThreads {
        type Error = &'static str;

        async fn list_linked_issue_threads(
            &self,
            key: &ThreadIssueKey,
        ) -> Result<Value, &'static str> {
            self.0.map(|()| json!({ "threads": [{ "id": key.key }] }))
        }
    }

    type Service = ThreadIssueService<Orchestrator, LinkedThreads>;

    fn service(orchestrator: Orchestrator) -> Service {
        ThreadIssueService::new(orchestrator, LinkedThreads(Ok(())), || "uuid".into())
    }

    fn key() -> ThreadIssueKey {
        ThreadIssueKey {
            tracker: "github".into(),
            host: "github.com".into(),
            scope: "t3tools/t3code".into(),
            key: "7".into(),
        }
    }

    #[tokio::test]
    async fn fails_an_unlink_whose_thread_cannot_be_read_instead_of_reporting_it_unlinked() {
        let service = service(Orchestrator {
            unreadable: true,
            ..Orchestrator::default()
        });
        let error = service.unlink("thread-1", &key()).await.unwrap_err();
        assert!(matches!(
            error,
            OrchestratorError::Projection { thread_id, .. } if thread_id == "thread-1"
        ));
    }

    #[tokio::test]
    async fn links_and_unlinks_only_what_changes() {
        let link = LinkThreadIssueInput {
            thread_id: "thread-1".into(),
            project_id: "project-1".into(),
            issue: key(),
            url: "https://github.com/t3tools/t3code/issues/7".into(),
            display_key: "#7".into(),
            title: "Seven".into(),
            source: ThreadIssueLinkSource::Agent,
        };
        let unlinked = service(Orchestrator::default());
        assert!(!unlinked.unlink("thread-1", &key()).await.unwrap());
        assert!(!unlinked.link(&link).await.unwrap());
        assert_eq!(
            *unlinked.orchestrator.dispatched.lock().unwrap(),
            [json!({
                "type": "thread.issue.link",
                "commandId": "server:thread-issue-link:thread-1:uuid",
                "threadId": "thread-1",
                "tracker": "github",
                "host": "github.com",
                "scope": "t3tools/t3code",
                "key": "7",
                "projectId": "project-1",
                "url": "https://github.com/t3tools/t3code/issues/7",
                "displayKey": "#7",
                "title": "Seven",
                "source": "agent",
            })]
        );

        let linked = service(Orchestrator {
            shell: Some(json!({ "issues": [{
                "tracker": "github", "host": "GitHub.com", "scope": "T3Tools/T3Code", "key": "7"
            }] })),
            ..Orchestrator::default()
        });
        assert!(linked.link(&link).await.unwrap());
        assert!(linked.unlink("thread-1", &key()).await.unwrap());
        assert_eq!(
            *linked.orchestrator.dispatched.lock().unwrap(),
            [json!({
                "type": "thread.issue.unlink",
                "commandId": "server:thread-issue-unlink:thread-1:uuid",
                "threadId": "thread-1",
                "tracker": "github",
                "host": "github.com",
                "scope": "t3tools/t3code",
                "key": "7",
            })]
        );
    }

    #[tokio::test]
    async fn linked_threads_answers_what_the_projection_does() {
        let found = service(Orchestrator::default());
        let threads = found.linked_threads(&key()).await;
        assert_eq!(threads, Ok(json!({ "threads": [{ "id": "7" }] })));
        let failing = LinkedThreads(Err("Could not load linked threads."));
        let failing = ThreadIssueService::new(Orchestrator::default(), failing, String::new);
        let failed = failing.linked_threads(&key()).await;
        assert_eq!(failed, Err("Could not load linked threads."));
    }

    /// The threads that the stored projection links to the key.
    struct Stored<'a>(&'a World);

    impl LinkedIssueThreads for Stored<'_> {
        type Error = String;

        async fn list_linked_issue_threads(&self, key: &ThreadIssueKey) -> Result<Value, String> {
            let query = format!(
                "SELECT t.thread_id FROM orchestration_v2_projection_threads AS t
                 JOIN json_each(t.payload_json, '$.issues') AS link
                 WHERE t.deleted_at IS NULL
                   AND json_extract(link.value, '$.tracker') = '{}'
                   AND lower(json_extract(link.value, '$.host')) = lower('{}')
                   AND lower(json_extract(link.value, '$.scope')) = lower('{}')
                   AND json_extract(link.value, '$.key') = '{}'
                 ORDER BY t.updated_at DESC, t.thread_id",
                key.tracker.trim(),
                key.host.trim(),
                key.scope.trim(),
                key.key.trim(),
            );
            Ok(json!({ "threads": self.0.rows(&query).await }))
        }
    }

    #[tokio::test]
    async fn linked_threads_follows_what_the_real_orchestrator_links() {
        let world = World::new().await;
        for thread in ["a", "b"] {
            world.dispatch(&create(thread, json!({}))).await.unwrap();
        }
        let service = ThreadIssueService::new(world.orchestrator.as_ref(), Stored(&world), || {
            "uuid".into()
        });
        let spelled = |host: &str, number: &str| ThreadIssueKey {
            host: host.into(),
            key: number.into(),
            ..key()
        };
        let link = |thread: &str, issue: ThreadIssueKey| LinkThreadIssueInput {
            thread_id: thread.into(),
            project_id: PROJECT.into(),
            issue,
            url: "https://github.com/t3tools/t3code/issues/7".into(),
            display_key: "#7".into(),
            title: "Seven".into(),
            source: ThreadIssueLinkSource::Agent,
        };
        let linked = async |key: ThreadIssueKey| {
            world.settled().await;
            service.linked_threads(&key).await.unwrap()["threads"].take()
        };

        assert!(!service.link(&link("a", key())).await.unwrap());
        assert!(
            !service
                .link(&link("b", spelled("github.com", "8")))
                .await
                .unwrap()
        );
        assert!(
            service
                .link(&link("a", spelled("GitHub.com", "7")))
                .await
                .unwrap()
        );
        assert_eq!(linked(spelled("GitHub.com", " 7 ")).await, json!(["a"]));
        assert!(service.unlink("a", &key()).await.unwrap());
        assert_eq!(linked(key()).await, json!([]));
        assert_eq!(linked(spelled("github.com", "8")).await, json!(["b"]));
    }
}
