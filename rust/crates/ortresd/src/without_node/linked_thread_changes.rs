//! Tells the clients that the threads linked to a pull request or an issue changed, as Node's
//! `ThreadPullRequestServiceV2` does (`makeLinkedThreadsChangeDetector` in
//! `apps/server/src/pullRequest/linkedThreads.ts`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_shared::js_text::js_trim;
use ortres_store::payload_scalars::iso_millis;
use serde_json::Value;
use tokio::sync::Notify;

use crate::orchestrator_runtime::run::RunningThreads;
use crate::pull_request::pull_request_service::live::refreshes::REFRESHES;
use crate::source_control::thread_pull_requests::{
    ThreadPullRequests, visible_thread_pull_requests,
};
use crate::watch_directory_replacements::AbortOnDrop;

/// A running linked thread can reorder its answers on every event, so reorders refresh readers at
/// most this often.
const REORDER_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Changed,
    /// Activity on a linked thread, or on one whose links are unknown since a restart.
    Reordered,
}

/// What the answers show of a thread that has links.
#[derive(PartialEq)]
struct View {
    keys: Vec<String>,
    title: Value,
    project_id: Value,
    archived: bool,
    settled: bool,
}

struct Changes {
    pull_requests: ThreadPullRequests,
    views: HashMap<String, Option<View>>,
    /// Last activity of each thread with visible links.
    active_at: HashMap<String, i64>,
}

fn list<'a>(thread: &'a Value, key: &str) -> &'a [Value] {
    thread[key].as_array().map_or(&[], Vec::as_slice)
}

/// `threadIssueKeyOf`.
fn issue_key(issue: &Value) -> String {
    let part = |key: &str| js_trim(issue[key].as_str().unwrap_or_default());
    let tracker = issue["tracker"].as_str().unwrap_or_default();
    let (host, scope) = (part("host").to_lowercase(), part("scope").to_lowercase());
    format!("{tracker}\0{host}\0{scope}\0{}", part("key"))
}

fn millis(time: &Value) -> i64 {
    time.as_str().and_then(iso_millis).unwrap_or_default()
}

impl Changes {
    fn new(pull_requests: ThreadPullRequests) -> Self {
        Self {
            pull_requests,
            views: HashMap::new(),
            active_at: HashMap::new(),
        }
    }

    fn view(&self, thread: &Value) -> Option<View> {
        if !thread["deletedAt"].is_null() || thread["lineage"]["sideChat"] == true {
            return None;
        }
        let links = visible_thread_pull_requests(list(thread, "pullRequests"));
        let links = links
            .iter()
            .map(|link| self.pull_requests.thread_pull_request_key_of(&link.into()));
        let issues = list(thread, "issues").iter().map(issue_key);
        let mut keys: Vec<String> = links.chain(issues).collect();
        keys.sort_unstable();
        (!keys.is_empty()).then(|| View {
            keys,
            title: thread["title"].clone(),
            project_id: thread["projectId"].clone(),
            archived: !thread["archivedAt"].is_null(),
            settled: !thread["settledAt"].is_null() || thread["settledOverride"] == "settled",
        })
    }

    fn activity(&mut self, thread_id: &str, at: i64) -> Option<Change> {
        let previous = self.active_at.get_mut(thread_id)?;
        if at <= *previous {
            return None;
        }
        *previous = at;
        Some(Change::Reordered)
    }

    fn of(&mut self, event: &Value) -> Option<Change> {
        let thread_id = event["threadId"].as_str()?;
        let kind = event["type"].as_str()?;
        if !kind.starts_with("thread.") {
            if !self.views.contains_key(thread_id) {
                return Some(Change::Reordered);
            }
            return self.activity(thread_id, millis(&event["occurredAt"]));
        }
        let thread = &event["payload"];
        thread.get("lineage")?;
        let view = self.view(thread);
        let is_linked = view.is_some();
        let previous = self.views.get(thread_id);
        let is_same = match previous {
            Some(previous) => *previous == view,
            None => kind == "thread.created" && !is_linked,
        };
        if kind == "thread.deleted" {
            self.views.remove(thread_id);
        } else {
            self.views.insert(thread_id.to_owned(), view);
        }
        if !is_linked {
            self.active_at.remove(thread_id);
        }
        let at = millis(&thread["updatedAt"]);
        if is_same {
            return self.activity(thread_id, at);
        }
        if is_linked {
            self.active_at.insert(thread_id.to_owned(), at);
        }
        Some(Change::Changed)
    }
}

/// Calls `tell` for the changes among `events`, until they end.
async fn follow_events(
    mut events: BoxStream<'static, Value>,
    pull_requests: ThreadPullRequests,
    tell: impl Fn(),
) {
    let mut changes = Changes::new(pull_requests);
    let reordered = Notify::new();
    let telling = async {
        loop {
            reordered.notified().await;
            tell();
            tokio::time::sleep(REORDER_INTERVAL).await;
        }
    };
    let reading = async {
        while let Some(event) = events.next().await {
            match changes.of(&event) {
                Some(Change::Changed) => tell(),
                Some(Change::Reordered) => reordered.notify_one(),
                None => {}
            }
        }
    };
    tokio::select! {
        () = telling => {}
        () = reading => {}
    }
}

/// Follows the threads for as long as what it returns lives.
pub fn follow(threads: &RunningThreads) -> AbortOnDrop {
    let definitions = Arc::clone(&threads.source_control().definitions);
    let events = threads.runtime.orchestrator.stream_domain_events();
    let events = events.filter_map(|event| async move {
        event
            .inspect_err(|error| tracing::warn!(%error, "the linked threads are not followed"))
            .ok()
    });
    AbortOnDrop(tokio::spawn(follow_events(
        events.boxed(),
        ThreadPullRequests::over(definitions),
        || REFRESHES.raise_linked_threads(),
    )))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "linked_thread_changes_tests.rs"]
mod tests;
