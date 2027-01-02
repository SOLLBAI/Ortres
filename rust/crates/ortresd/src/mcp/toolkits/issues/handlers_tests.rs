//! The cases of `apps/server/src/mcp/toolkits/issues/handlers.test.ts`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::server_issue_tracker::{IssueTrackerError, IssueTrackerErrorReason};
use pretty_assertions::assert_eq;

use super::*;
use crate::issue::issue_service::tests::{
    Fake, bindings, fake, linear, repo, service, service_with,
};
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::tasks::handlers::tests::scope;

const THREAD: &str = "thread:tasks";
const PROJECT: &str = "project-1";
const URL: &str = "https://github.com/acme/web/issues/7";

/// The commands the link service dispatched.
#[derive(Clone, Default)]
struct Links {
    dispatched: Arc<Mutex<Vec<Value>>>,
    issues: Vec<Value>,
}

impl ThreadIssueOrchestrator for Links {
    type Error = ();

    async fn get_thread_shell(&self, _: &str) -> Result<Option<Value>, ()> {
        Ok(Some(json!({ "issues": self.issues })))
    }

    async fn dispatch(&self, command: Value) -> Result<(), ()> {
        self.dispatched.lock().unwrap().push(command);
        Ok(())
    }
}

struct World {
    threads: Threads,
    links: Links,
    issues: IssueService,
    scope: McpInvocationScope,
}

/// The caller's thread in [`PROJECT`], with `linked` issues.
fn world(issues: IssueService, linked: Vec<Value>) -> World {
    let mut shell = live_thread_shell(THREAD);
    shell["projectId"] = json!(PROJECT);
    shell["issues"] = json!(linked);
    let mut scope = scope();
    scope.capabilities.insert(McpCapability::Issues);
    World {
        threads: Threads::of([shell]),
        links: Links {
            dispatched: Arc::default(),
            issues: linked,
        },
        issues,
        scope,
    }
}

fn github() -> IssueService {
    service(vec![repo(PROJECT, "acme/web")], vec![fake("github")])
}

impl World {
    async fn call(&self, tool: Tool, arguments: Value) -> Result<Value, String> {
        let tools = Issues {
            scope: &self.scope,
            threads: &self.threads,
            issues: &self.issues,
            orchestrator: self.links.clone(),
        };
        match tools.answer(tool, arguments.as_object().unwrap()).await {
            ToolOutcome::Success(value) => Ok(value),
            ToolOutcome::ErrorText(message) => Err(message),
            ToolOutcome::DeferredTool => Err("to node".to_owned()),
            _ => Err("another outcome".to_owned()),
        }
    }
}

fn link(url: &str) -> Value {
    json!({
        "tracker": "github",
        "host": "github.com",
        "scope": "acme/web",
        "key": "7",
        "projectId": PROJECT,
        "url": url,
        "source": "manual",
        "linkedAt": "2026-08-10T00:00:00.000Z",
        "displayKey": "#7",
        "title": "Seven",
    })
}

/// Linear bound to the project's `ENG` team, and to `OPS` beside it.
fn bound_linear(tracker: Fake) -> IssueService {
    let binding = json!({ "tracker": "linear", "scope": "ENG", "additionalScopes": ["OPS"] });
    let store = bindings(&[(PROJECT, binding)]);
    service_with(vec![repo(PROJECT, "acme/web")], vec![tracker], store)
}

#[tokio::test]
async fn returns_a_linear_issue_by_url_with_one_issue_read_left_before_the_rate_limit() {
    let reads = Arc::new(AtomicUsize::new(1));
    let mut tracker = linear();
    let read = linear();
    let target_tracker = tracker.kind.clone();
    tracker.reading = Box::new(move |target| {
        if reads
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            (read.reading)(target)
        } else {
            Err(IssueTrackerError {
                tracker: target_tracker.clone(),
                operation: "getIssue".to_owned(),
                reason: IssueTrackerErrorReason::RateLimited,
                detail: "Linear's rate limit was reached.".to_owned(),
                retry_at: None,
                cause: None,
            })
        }
    });
    let world = world(bound_linear(tracker), Vec::new());
    let url = "https://linear.app/acme/issue/ENG-1/issue-title";
    let issue = world.call(Tool::Read, json!({ "url": url })).await.unwrap();
    assert_eq!(issue["url"], url);
    assert_eq!(issue["displayKey"], "ENG-1");
}

#[tokio::test]
async fn files_an_issue_in_the_bound_linear_team_an_agent_names() {
    let tracker = linear();
    let calls = Arc::clone(&tracker.calls);
    let world = world(bound_linear(tracker), Vec::new());
    let ops = json!({ "title": "Backup ran twice", "scope": "ops" });
    let ops = world.call(Tool::Create, ops).await.unwrap();
    assert_eq!(
        (&ops["scope"], &ops["key"]),
        (&json!("OPS"), &json!("OPS-1"))
    );
    let own = world
        .call(Tool::Create, json!({ "title": "Label typo" }))
        .await
        .unwrap();
    assert_eq!(
        (&own["scope"], &own["key"]),
        (&json!("ENG"), &json!("ENG-1"))
    );
    let unbound = json!({ "title": "Flaky test", "scope": "QA" });
    let refusal = world.call(Tool::Create, unbound).await.unwrap_err();
    assert!(
        refusal.starts_with("Issue operation scope failed: "),
        "{refusal}"
    );
    assert!(refusal.contains("Use one of: ENG, OPS."), "{refusal}");
    assert_eq!(*calls.lock().unwrap(), ["create OPS", "create ENG"]);
}

#[tokio::test]
async fn refuses_a_credential_without_the_issues_capability() {
    let mut world = world(github(), Vec::new());
    world.scope.capabilities.remove(&McpCapability::Issues);
    let refused = "MCP credential does not grant the issues capability.";
    for (tool, arguments) in [
        (Tool::ListThread, json!({})),
        // Naming the project or the issue outright must not skip the check.
        (Tool::List, json!({ "projectId": PROJECT })),
        (Tool::Read, json!({ "projectId": PROJECT, "key": "7" })),
        (Tool::Read, json!({ "projectId": PROJECT, "url": URL })),
    ] {
        assert_eq!(world.call(tool, arguments).await.unwrap_err(), refused);
    }
}

#[tokio::test]
async fn links_by_url_with_source_agent_on_the_calling_thread() {
    let world = world(github(), Vec::new());
    let linked = world.call(Tool::Link, json!({ "url": URL })).await.unwrap();
    assert_eq!(
        linked,
        json!({
            "projectId": PROJECT, "tracker": "github", "host": "github.com",
            "scope": "acme/web", "key": "7", "url": URL, "alreadyLinked": false,
        })
    );
    let mut dispatched = world.links.dispatched.lock().unwrap().clone();
    let command_id = dispatched[0]
        .as_object_mut()
        .unwrap()
        .remove("commandId")
        .unwrap();
    let prefix = format!("server:thread-issue-link:{THREAD}:");
    assert!(command_id.as_str().unwrap().starts_with(&prefix));
    assert_eq!(
        dispatched,
        [json!({
            "type": "thread.issue.link", "threadId": THREAD, "tracker": "github",
            "host": "github.com", "scope": "acme/web", "key": "7", "projectId": PROJECT,
            "url": URL, "displayKey": "#7", "title": "Issue 7", "source": "agent",
        })]
    );
}

#[tokio::test]
async fn links_by_key_through_the_threads_project_and_reads_the_url_from_the_tracker() {
    let world = world(github(), Vec::new());
    let linked = world.call(Tool::Link, json!({ "key": "7" })).await.unwrap();
    assert_eq!(linked["url"], URL);
    assert_eq!(world.links.dispatched.lock().unwrap()[0]["url"], URL);
    // Named by key and never read: the identity has no URL rather than an empty one.
    let unlinked = world
        .call(Tool::Unlink, json!({ "key": "7" }))
        .await
        .unwrap();
    assert_eq!(unlinked["wasLinked"], false);
    assert!(unlinked.get("url").is_none());
}

#[tokio::test]
async fn lists_linked_issues_from_the_thread_shell_as_they_were_named_when_linked() {
    let world = world(github(), vec![link(URL)]);
    let listed = world.call(Tool::ListThread, json!({})).await.unwrap();
    let mut entry = link(URL);
    entry.as_object_mut().unwrap().remove("linkedAt");
    assert_eq!(listed, json!({ "issues": [entry] }));
    let unlinked = world
        .call(Tool::Unlink, json!({ "url": URL }))
        .await
        .unwrap();
    assert_eq!(unlinked["wasLinked"], true);
}

#[tokio::test]
async fn a_thread_that_cannot_be_read_is_a_failed_link() {
    let mut world = world(github(), Vec::new());
    world.threads.unreadable = Some("other".to_owned());
    let refused = world.call(Tool::ListThread, json!({ "threadId": "other" }));
    assert_eq!(
        refused.await.unwrap_err(),
        "Could not change the issue link."
    );
}
