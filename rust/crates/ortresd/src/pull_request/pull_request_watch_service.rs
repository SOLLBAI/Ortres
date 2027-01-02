//! Port of `apps/server/src/pullRequest/PullRequestWatchService.ts`.

use ortres_orchestration::thread_issue_service::ThreadIssueOrchestrator;
use serde_json::{Map, Value, json};

use super::pull_request_target::{PullRequestTarget, ResolvedTarget, TargetError, resolve_target};
use super::pull_request_tools::{PullRequestTools, Refusal, Stop};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::source_control::thread_pull_requests::ThreadPullRequests;

pub const WATCH_FAILED: &str = "Could not change whether the pull request is watched.";
const FROM_SUBAGENT: &str = "This thread is a subagent, so it cannot watch pull requests. Its parent thread owns the pull request: finish your task and report back instead.";

/// Why a watch did not change. `ThreadNotFound` is `PullRequestWatchThreadNotFoundError`, which
/// the tool words with the id the caller may have meant.
#[derive(Debug)]
pub enum WatchStop {
    ThreadNotFound(String),
    Stop(Stop),
}

impl From<Stop> for WatchStop {
    fn from(stop: Stop) -> Self {
        Self::Stop(stop)
    }
}

pub struct SetWatching<'a> {
    pub thread_id: &'a str,
    pub target: &'a PullRequestTarget,
    pub watching: bool,
    /// `checks` or `merged`.
    pub until: Option<&'a str>,
}

pub struct PullRequestWatchService<'a, O> {
    pub orchestrator: &'a O,
    pub pull_requests: &'a dyn PullRequestTools,
    pub definitions: &'a SourceControlDefinitionRegistry,
    pub links: &'a ThreadPullRequests,
}

/// A watch on an ended PR could only report that it ended, so report it now instead.
fn already_ended(
    mut result: Map<String, Value>,
    was_watching: bool,
    state: &str,
) -> Map<String, Value> {
    result.insert("watching".into(), json!(false));
    result.insert("wasWatching".into(), json!(was_watching));
    result.insert("state".into(), json!(state));
    result
}

fn failed(message: &str) -> WatchStop {
    Stop::Error(message.to_owned()).into()
}

impl<O: ThreadIssueOrchestrator + Sync> PullRequestWatchService<'_, O> {
    /// `unreadable` is what a failed read answers: Node before the write, the failure after it.
    async fn require_thread(&self, thread_id: &str, unreadable: Stop) -> Result<Value, WatchStop> {
        let shell = self.orchestrator.get_thread_shell(thread_id).await;
        shell
            .map_err(|_| unreadable)?
            .filter(|shell| shell["deletedAt"].is_null())
            .ok_or_else(|| WatchStop::ThreadNotFound(thread_id.to_owned()))
    }

    /// The link of `thread` to the target, unless its stack dismissed it.
    fn watched_link(&self, thread: &Value, target: &ResolvedTarget) -> Option<Value> {
        let links = self.links.thread_pull_requests_of(thread);
        links.into_iter().find(|link| {
            link["source"] != "stack-dismissed"
                && self
                    .links
                    .thread_pull_request_keys_equal(&link.into(), &target.key_source())
        })
    }

    /// `setWatching`. The result is the target with `watching` and `wasWatching`.
    pub async fn set_watching(
        &self,
        input: SetWatching<'_>,
    ) -> Result<Map<String, Value>, WatchStop> {
        let watching = input.watching;
        let thread = self
            .require_thread(input.thread_id, Stop::DeferredTool)
            .await?;
        let project_id = thread["projectId"].as_str().unwrap_or_default().to_owned();
        let project = self.pull_requests.addressed_project(&project_id).await;
        let project = project.map_err(|refusal| match refusal {
            Refusal::Failed(_) => failed(WATCH_FAILED),
            other => Stop::from(other).into(),
        })?;
        let target = resolve_target(self.definitions, self.links, input.target, project.as_ref())
            .map_err(|error| match error {
            TargetError::Undecodable => Stop::DeferredTool.into(),
            error => failed(error.message()),
        })?;
        if watching && thread["lineage"]["relationshipToParent"] == "subagent" {
            return Err(failed(FROM_SUBAGENT));
        }
        let before = self.watched_link(&thread, &target);
        let was_watching = before.as_ref().is_some_and(|link| !link["watch"].is_null());
        let mut result = Map::new();
        result.insert("host".into(), json!(target.host));
        result.insert("repository".into(), json!(target.repository));
        result.insert("number".into(), json!(target.number));
        result.insert("url".into(), json!(target.url));
        // A closed snapshot still gets a read below, since the PR may have reopened.
        if watching
            && before
                .as_ref()
                .is_some_and(|link| link["snapshot"]["state"] == "merged")
        {
            return Ok(already_ended(result, was_watching, "merged"));
        }
        // A pending rollup has no failure yet, so any failure the first read finds is news.
        let mut checks_pending = None;
        let mut checks_state = None;
        if watching && !was_watching {
            let reference = json!({
                "projectId": project_id,
                "host": target.host,
                "repository": target.repository,
                "number": target.number,
                "allowStale": false,
            });
            let read = match self.pull_requests.fresh_summary(reference).await {
                Ok(read) => Some(read),
                // Host and transport errors can recover while the watch is active. A failed
                // read leaves the seed to the link's last sync.
                Err(Refusal::Failed(error)) if error["_tag"] == "PullRequestOperationError" => None,
                Err(other) => return Err(Stop::from(other).into()),
            };
            if let Some(read) = read {
                if let Some(state @ ("merged" | "closed")) = read["state"].as_str() {
                    return Ok(already_ended(result, was_watching, state));
                }
                checks_pending = Some(read["checksState"] == "pending");
                checks_state = read["checksState"].as_str().map(str::to_owned);
            }
        }
        let thread_id = thread["id"].as_str().unwrap_or_default().to_owned();
        let mut command = json!({
            "type": "thread.pull-request.watch",
            "commandId": format!("server:mcp-pr-watch:{thread_id}:{}", uuid::Uuid::new_v4()),
            "threadId": thread_id,
            "host": target.host,
            "repository": target.repository,
            "number": target.number,
            "watching": watching,
        });
        if watching {
            command["link"] = json!({ "url": target.url, "source": "agent" });
            if let Some(until) = input.until {
                command["until"] = json!(until);
            }
            if let Some(pending) = checks_pending {
                command["checksPending"] = json!(pending);
            }
        }
        let dispatched = self.orchestrator.dispatch(command).await;
        dispatched.map_err(|_| failed(WATCH_FAILED))?;
        let after = self
            .require_thread(&thread_id, Stop::Error(WATCH_FAILED.to_owned()))
            .await?;
        let watched = self.watched_link(&after, &target);
        let watches = watched.is_some_and(|link| !link["watch"].is_null());
        result.insert("watching".into(), json!(watches));
        result.insert("wasWatching".into(), json!(was_watching));
        if let Some(checks_state) = checks_state {
            result.insert("checksState".into(), json!(checks_state));
        }
        Ok(result)
    }
}
