//! `OrchestrationMilestones.ts`: turns orchestration events into thread, guest and pull request
//! watch milestones. Events and records are read in their encoded form.

use std::collections::HashMap;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_orchestration::background_projections::BackgroundProjections as _;
use ortres_orchestration::sql_client::SqlClient;
use ortres_store::payload_scalars::iso_millis;
use serde_json::{Map, Value, json};

use super::milestone_hub::MilestoneHub;
use crate::orchestrator_runtime::run::RunningThreads;
use crate::watch_directory_replacements::AbortOnDrop;

/// `ProjectionStoreV2.getThread`: the thread, or why it could not be read.
pub type GetThread = Box<dyn Fn(String) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;

pub struct OrchestrationMilestones {
    hub: MilestoneHub,
    get_thread: GetThread,
    /// A record updated again after a restart is not news unless its change is from after it.
    since: i64,
    /// Each thread's waiting guest messages with their share, so a resolution is told once and a
    /// closed link is seen.
    guest_pending: HashMap<String, Vec<(String, String)>>,
}

fn input_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "user_input" | "mcp-elicitation" => Some("user_input"),
        "command" | "file-read" | "file-change" | "permission" => Some("approval"),
        _ => None,
    }
}

fn formatted(time: &Value) -> Value {
    let millis = time.as_str().and_then(iso_millis);
    millis
        .and_then(|millis| crate::iso::format(millis as f64))
        .map_or_else(|| time.clone(), Value::from)
}

/// The envelope of a milestone about `thread`, with what its type adds.
fn milestone(id: String, thread: &Value, occurred_at: &Value, actor: Value, more: Value) -> Value {
    let lineage = &thread["lineage"];
    let mut event = Map::new();
    event.insert("id".to_owned(), Value::from(id));
    event.insert("occurredAt".to_owned(), formatted(occurred_at));
    event.insert("projectId".to_owned(), thread["projectId"].clone());
    event.insert("threadId".to_owned(), thread["id"].clone());
    let parent = lineage["parentThreadId"].clone();
    event.insert("parentThreadId".to_owned(), parent);
    event.insert("actor".to_owned(), actor);
    let subagent = lineage["relationshipToParent"] == "subagent";
    event.insert("isSubagentChild".to_owned(), Value::Bool(subagent));
    if let Some(run) = thread["workflowRun"].get("runId") {
        event.insert("workflowRunId".to_owned(), run.clone());
    }
    if let Value::Object(more) = more {
        event.extend(more);
    }
    Value::Object(event)
}

impl OrchestrationMilestones {
    pub fn new(hub: MilestoneHub, get_thread: GetThread, since: i64) -> Self {
        Self {
            hub,
            get_thread,
            since,
            guest_pending: HashMap::new(),
        }
    }

    fn is_new(&self, at: &Value) -> bool {
        let at = at.as_str().and_then(iso_millis);
        at.is_some_and(|at| at >= self.since)
    }

    fn guest_milestones(&mut self, thread: &Value, occurred_at: &Value) -> Vec<Value> {
        let thread_id = thread["id"].as_str().unwrap_or_default().to_owned();
        let share = &thread["guestShare"];
        let messages = share["messages"].as_array().map_or(&[][..], Vec::as_slice);
        let before = self.guest_pending.remove(&thread_id).unwrap_or_default();
        let mut pending: Vec<(String, String)> = Vec::new();
        let mut out = Vec::new();
        let resolved = |share_id: &str, message_id: &str, resolution: &str| {
            milestone(
                format!("thread.guest_request_resolved:{message_id}"),
                thread,
                occurred_at,
                json!({ "type": "user" }),
                json!({
                    "type": "thread.guest_request_resolved",
                    "shareId": share_id,
                    "guestMessageId": message_id,
                    "resolution": resolution,
                }),
            )
        };
        if let Some(share_id) = share["id"].as_str() {
            let mut guest = json!({ "type": "guest", "id": share_id });
            if let Some(name) = share["guestName"].as_str() {
                guest["label"] = Value::from(name);
            }
            for message in messages {
                let id = message["id"].as_str().unwrap_or_default();
                let waited = before.iter().any(|(known, _)| known == id);
                let status = message["status"].as_str().unwrap_or_default();
                if status != "pending" {
                    if waited {
                        out.push(resolved(share_id, id, status));
                    }
                    continue;
                }
                pending.push((id.to_owned(), share_id.to_owned()));
                if waited || !self.is_new(&message["submittedAt"]) {
                    continue;
                }
                out.push(milestone(
                    format!("thread.guest_request:{id}"),
                    thread,
                    occurred_at,
                    guest.clone(),
                    json!({
                        "type": "thread.guest_request",
                        "shareId": share_id,
                        "guestMessageId": id,
                    }),
                ));
            }
        }
        // Gone from the share without an answer: the link was closed or replaced.
        for (message_id, share_id) in &before {
            if !messages.iter().any(|message| message["id"] == *message_id) {
                out.push(resolved(share_id, message_id, "closed"));
            }
        }
        if !pending.is_empty() {
            self.guest_pending.insert(thread_id, pending);
        }
        out
    }

    /// Runs for every domain event, token deltas included; most return before reading anything.
    async fn derived(&mut self, event: &Value) -> Result<Vec<Value>, String> {
        let thread_id = event["threadId"].as_str().unwrap_or_default().to_owned();
        let payload = &event["payload"];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        Ok(match event["type"].as_str().unwrap_or_default() {
            "run.updated" => {
                let outcome = text(&payload["status"]);
                // A queued run cancelled before it started did no work worth telling of.
                if payload["startedAt"].is_null()
                    || !self.is_new(&payload["completedAt"])
                    || !["completed", "failed", "interrupted", "cancelled"]
                        .contains(&outcome.as_str())
                {
                    return Ok(Vec::new());
                }
                let thread = (self.get_thread)(thread_id).await?;
                let run = text(&payload["id"]);
                vec![milestone(
                    format!("thread.run_settled:{run}"),
                    &thread,
                    &payload["completedAt"],
                    json!({ "type": "agent", "id": payload["providerInstanceId"] }),
                    json!({ "type": "thread.run_settled", "runId": run, "outcome": outcome }),
                )]
            }
            "runtime-request.updated" => {
                let Some(kind) = input_kind(payload["kind"].as_str().unwrap_or_default()) else {
                    return Ok(Vec::new());
                };
                let id = text(&payload["id"]);
                let status = text(&payload["status"]);
                let (name, at, actor, resolution) = if status == "pending" {
                    let at = &payload["createdAt"];
                    ("thread.needs_input", at, "agent", None)
                } else {
                    let at = match &payload["resolvedAt"] {
                        Value::Null => &event["occurredAt"],
                        at => at,
                    };
                    let actor = if status == "resolved" {
                        "user"
                    } else {
                        "system"
                    };
                    ("thread.input_resolved", at, actor, Some(status))
                };
                if !self.is_new(at) {
                    return Ok(Vec::new());
                }
                let thread = (self.get_thread)(thread_id).await?;
                let mut more = json!({ "type": name, "requestId": id, "kind": kind });
                if let Some(resolution) = resolution {
                    more["resolution"] = Value::from(resolution);
                }
                let actor = json!({ "type": actor });
                vec![milestone(format!("{name}:{id}"), &thread, at, actor, more)]
            }
            "thread.guest-share-updated" => self.guest_milestones(payload, &event["occurredAt"]),
            "message.updated" => {
                let notification = &payload["notification"];
                let source = &notification["source"];
                if source["kind"] != "monitor"
                    || !source["pullRequest"].is_object()
                    || !self.is_new(&payload["createdAt"])
                {
                    return Ok(Vec::new());
                }
                let others = source["otherPullRequests"].as_array();
                let stamps: Vec<&Value> = std::iter::once(&source["pullRequest"])
                    .chain(others.into_iter().flatten())
                    .collect();
                let pulls: Vec<Value> = stamps
                    .iter()
                    .map(|stamp| {
                        json!({
                            "host": stamp["host"],
                            "repository": stamp["repository"],
                            "number": stamp["number"],
                        })
                    })
                    .collect();
                let thread = (self.get_thread)(thread_id).await?;
                let ended = stamps.iter().any(|stamp| stamp["watchEnded"] == true);
                vec![milestone(
                    format!("pr.watch_wake:{}", text(&payload["id"])),
                    &thread,
                    &payload["createdAt"],
                    json!({ "type": "system", "label": "pull request watch" }),
                    json!({
                        "type": "pr.watch_wake",
                        "pullRequests": pulls,
                        "outcome": notification["outcome"],
                        "summary": notification["summary"],
                        "watchEnded": ended,
                    }),
                )]
            }
            _ => Vec::new(),
        })
    }

    pub async fn handle(&mut self, event: &Value) {
        match self.derived(event).await {
            Ok(milestones) => {
                for milestone in milestones {
                    self.hub.publish(milestone);
                }
            }
            Err(error) => {
                let thread = event["threadId"].as_str();
                tracing::warn!(thread, %error, "deriving a milestone failed");
            }
        }
    }

    /// Follows the events for as long as what it returns lives.
    pub fn start(mut self, mut events: BoxStream<'static, Value>) -> AbortOnDrop {
        AbortOnDrop(tokio::spawn(async move {
            while let Some(event) = events.next().await {
                self.handle(&event).await;
            }
        }))
    }
}

/// `start`, for a server without Node: with one, Node's hub is told by Node.
pub fn follow(threads: &RunningThreads, sql: SqlClient) -> AbortOnDrop {
    let events = threads.runtime.threads.management().stream_domain_events();
    let events = events.filter_map(|event| {
        let event = event.inspect_err(|error| {
            tracing::warn!(%error, "orchestration milestone stream failed");
        });
        std::future::ready(event.ok())
    });
    let get_thread: GetThread = Box::new(move |thread_id| {
        let sql = sql.clone();
        Box::pin(async move {
            let thread = sql.get_thread(&thread_id).await;
            thread.map_err(|error| error.to_string())
        })
    });
    let since = crate::owned_tables::now_millis();
    OrchestrationMilestones::new(super::HUB.clone(), get_thread, since).start(events.boxed())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "orchestration_milestones_tests.rs"]
mod tests;
