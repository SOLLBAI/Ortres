#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/ThreadIssueService.ts`: issues linked to threads,
//! through the link and unlink commands the server's own surfaces (MCP) go through. A link
//! records how the tracker named the issue when it was made; nothing refreshes it, and opening the
//! issue reads its live state.
//!
//! `linkedThreads` is a read of the projection alone, which `ortresd` answers in
//! `linked_threads`.

use std::future::Future;

use serde_json::{Value, json};

/// The orchestrator the service links through.
pub trait ThreadIssueOrchestrator {
    type Error;

    fn get_thread_shell(
        &self,
        thread_id: &str,
    ) -> impl Future<Output = Result<Option<Value>, Self::Error>> + Send;

    fn dispatch(&self, command: Value) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// `ThreadIssueKey`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadIssueKey {
    pub tracker: String,
    pub host: String,
    pub scope: String,
    pub key: String,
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

/// Whether the shell's link `value` names `key`, as `threadIssueKeysEqual` compares.
fn names(value: &Value, key: &ThreadIssueKey) -> bool {
    let text = |name: &str| value.get(name).and_then(Value::as_str);
    let same = |found: Option<&str>, wanted: &str| {
        found.is_some_and(|found| found.trim().to_lowercase() == wanted.trim().to_lowercase())
    };
    text("tracker") == Some(key.tracker.as_str())
        && same(text("host"), &key.host)
        && same(text("scope"), &key.scope)
        && text("key").map(str::trim) == Some(key.key.trim())
}

pub struct ThreadIssueService<O> {
    orchestrator: O,
    random_uuid: Box<dyn Fn() -> String + Send + Sync>,
}

impl<O: ThreadIssueOrchestrator + Sync> ThreadIssueService<O> {
    pub fn new(orchestrator: O, random_uuid: impl Fn() -> String + Send + Sync + 'static) -> Self {
        Self {
            orchestrator,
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
        Ok(thread
            .as_ref()
            .and_then(|thread| thread.get("issues"))
            .and_then(Value::as_array)
            .is_some_and(|issues| issues.iter().any(|link| names(link, key))))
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
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pretty_assertions::assert_eq;

    use super::*;

    #[derive(Clone, Default)]
    struct Orchestrator {
        shell: Option<Result<Value, String>>,
        dispatched: Arc<Mutex<Vec<Value>>>,
    }

    impl ThreadIssueOrchestrator for Orchestrator {
        type Error = String;

        async fn get_thread_shell(&self, _thread_id: &str) -> Result<Option<Value>, String> {
            self.shell.clone().transpose()
        }

        async fn dispatch(&self, command: Value) -> Result<(), String> {
            self.dispatched.lock().unwrap().push(command);
            Ok(())
        }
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
        let orchestrator = Orchestrator {
            shell: Some(Err("projection".into())),
            ..Orchestrator::default()
        };
        let service = ThreadIssueService::new(orchestrator, || "uuid".into());
        assert_eq!(
            service.unlink("thread-1", &key()).await,
            Err("projection".to_string())
        );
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
        let unlinked = Orchestrator::default();
        let dispatched = Arc::clone(&unlinked.dispatched);
        let service = ThreadIssueService::new(unlinked, || "uuid".into());
        assert_eq!(service.unlink("thread-1", &key()).await, Ok(false));
        assert_eq!(service.link(&link).await, Ok(false));
        assert_eq!(
            *dispatched.lock().unwrap(),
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

        let linked = Orchestrator {
            shell: Some(Ok(json!({ "issues": [{
                "tracker": "github", "host": "GitHub.com", "scope": "T3Tools/T3Code", "key": "7"
            }] }))),
            ..Orchestrator::default()
        };
        let dispatched = Arc::clone(&linked.dispatched);
        let service = ThreadIssueService::new(linked, || "uuid".into());
        assert_eq!(service.link(&link).await, Ok(true));
        assert_eq!(service.unlink("thread-1", &key()).await, Ok(true));
        let dispatched = dispatched.lock().unwrap();
        assert_eq!(dispatched.len(), 1);
        assert_eq!(dispatched[0]["type"], "thread.issue.unlink");
    }
}
