#![allow(dead_code)]

//! Port of `apps/server/src/workflows/WorkflowAgentLinks.ts`.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use ortres_paths::{file_basename, is_windows_drive_path, normalize_project_path_for_comparison};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::ProviderInteractionMode;
use crate::peer::peer_mcp_client::{
    OrchestratorMcpFailure, PeerCall, PeerCallLimits, PeerLinks, PeerMcpClient, Sleep,
};
use crate::workflows::workflow_agents::{
    AgentLaunch, AgentModel, AgentResult, AgentTurn, WorkflowAgentError, is_project_path,
    launchOnContinue,
};

// A run acts for whoever owns this environment, not for an agent with modes of its own, so the
// only ceiling on what it starts there is the access the link was paired with.
const LIMITS: PeerCallLimits = PeerCallLimits {
    runtime_mode: RuntimeMode::FullAccess,
    interaction_mode: ProviderInteractionMode::Default,
};

// Ortres Connect's edge drops a request that is idle for about 100 s, so a wait goes out in pieces.
const WAIT_PIECE: Duration = Duration::from_secs(50);

// The other machine asleep or a dropped route is worth a few more tries before the run pauses.
const RETRY_BASE: Duration = Duration::from_secs(2);
const RETRY_TIMES: u32 = 5;

/// The link is gone or the thread is: asking again cannot help.
fn is_final(error: &OrchestratorMcpFailure) -> bool {
    matches!(
        error.code.as_str(),
        "capability_denied" | "thread_not_found" | "run_not_found" | "invalid_request"
    )
}

/// `PeerMcpClient.call`.
pub trait PeerCalls: Send + Sync {
    fn call<T: DeserializeOwned + Send>(
        &self,
        input: PeerCall,
    ) -> impl Future<Output = Result<T, OrchestratorMcpFailure>> + Send;
}

impl PeerCalls for PeerMcpClient {
    fn call<T: DeserializeOwned + Send>(
        &self,
        input: PeerCall,
    ) -> impl Future<Output = Result<T, OrchestratorMcpFailure>> + Send {
        PeerMcpClient::call::<T>(self, input)
    }
}

/// What `start` reads of `WorkflowAgents["start"]`'s input.
#[derive(Debug, Clone, Copy)]
pub struct StartInput<'a> {
    pub run_id: &'a str,
    pub workflow: &'a str,
    pub step: &'a str,
    pub title: &'a str,
    pub prompt: &'a str,
    pub output_schema: Option<&'a Value>,
    pub model: Option<&'a AgentModel>,
    pub project: Option<&'a str>,
    pub thread: Option<&'a str>,
    pub launch: Option<&'a AgentLaunch>,
}

/// A field that may be `null` but not left out.
fn required<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    T::deserialize(deserializer)
}

/// An optional field whose `null` is a value.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRef {
    id: String,
    workspace_root: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectListPage {
    projects: Vec<ProjectRef>,
    #[serde(deserialize_with = "required")]
    next_cursor: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendResult {
    thread_id: String,
    run_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LaunchResult {
    thread_id: String,
    #[serde(deserialize_with = "required")]
    run_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaitResult {
    timed_out: bool,
    #[serde(default, deserialize_with = "present")]
    output: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadRun {
    run_id: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TimelineItem {
    item_id: String,
    #[serde(deserialize_with = "required")]
    run_id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    #[serde(deserialize_with = "required")]
    text: Option<String>,
    #[serde(default)]
    text_truncated: bool,
    #[serde(default)]
    next_text_offset: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadResult {
    recent_runs: Vec<ThreadRun>,
    items: Vec<TimelineItem>,
    #[serde(deserialize_with = "required")]
    next_position: Option<u64>,
    has_more: bool,
}

#[derive(Deserialize)]
struct InterruptResult {
    status: String,
}

pub struct WorkflowAgentLinks<P = PeerMcpClient> {
    peers: Arc<P>,
    links: Arc<dyn PeerLinks>,
    sleep: Sleep,
}

pub fn make<P: PeerCalls>(
    peers: Arc<P>,
    links: Arc<dyn PeerLinks>,
    sleep: Sleep,
) -> WorkflowAgentLinks<P> {
    WorkflowAgentLinks {
        peers,
        links,
        sleep,
    }
}

fn arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// `Duration.toMillis`.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl<P: PeerCalls> WorkflowAgentLinks<P> {
    async fn call<T: DeserializeOwned + Send>(
        &self,
        environment: &str,
        tool: &str,
        arguments: Map<String, Value>,
    ) -> Result<T, WorkflowAgentError> {
        let mut wait = RETRY_BASE;
        let mut retries = 0;
        loop {
            let answer = self
                .peers
                .call::<T>(PeerCall {
                    environment_id: environment.to_owned(),
                    tool: tool.to_owned(),
                    arguments: arguments.clone(),
                    limits: LIMITS,
                    sender: None,
                })
                .await;
            match answer {
                Ok(success) => return Ok(success),
                Err(error) if retries < RETRY_TIMES && !is_final(&error) => {
                    (self.sleep)(wait).await;
                    wait *= 2;
                    retries += 1;
                }
                Err(error) => {
                    return Err(WorkflowAgentError {
                        reason: format!(
                            "Environment {environment} refused {tool}: {}",
                            error.message
                        ),
                    });
                }
            }
        }
    }

    /// `WorkflowAgentLinks.listed`.
    async fn listed(
        &self,
        environment: &str,
        path: &str,
    ) -> Result<Option<String>, WorkflowAgentError> {
        let target = normalize_project_path_for_comparison(path);
        let mut cursor = Some(0);
        while let Some(at) = cursor {
            let page: ProjectListPage = self
                .call(
                    environment,
                    "t3_project_list",
                    arguments(json!({ "cursor": at, "limit": 100 })),
                )
                .await?;
            let found = page.projects.into_iter().find(|project| {
                normalize_project_path_for_comparison(&project.workspace_root) == target
            });
            if let Some(found) = found {
                return Ok(Some(found.id));
            }
            cursor = page.next_cursor;
        }
        Ok(None)
    }

    /// The project at a folder there. A machine made for one run has the folder and no project
    /// yet, so a folder that is not one is registered. Two steps may do that at once; the one
    /// that is refused finds the other's.
    async fn project_at(
        &self,
        environment: &str,
        path: &str,
    ) -> Result<String, WorkflowAgentError> {
        if let Some(known) = self.listed(environment, path).await? {
            return Ok(known);
        }
        let title = if is_windows_drive_path(path) {
            file_basename(path)
        } else {
            path.split('/')
                .rfind(|part| !part.is_empty())
                .unwrap_or(path)
        };
        let created = self
            .call::<ProjectRef>(
                environment,
                "t3_project_create",
                arguments(json!({ "title": title, "workspaceRoot": path })),
            )
            .await;
        match created {
            Ok(project) => Ok(project.id),
            Err(refused) => self.listed(environment, path).await?.ok_or(refused),
        }
    }

    /// The whole text of the run's last assistant message.
    async fn reply(
        &self,
        turn: &AgentTurn,
        environment: &str,
    ) -> Result<String, WorkflowAgentError> {
        let mut last: Option<TimelineItem> = None;
        let mut after_position: Option<u64> = None;
        loop {
            let mut args = arguments(json!({
                "threadId": turn.thread_id,
                "view": "messages",
                "limit": 100,
            }));
            if let Some(after) = after_position {
                args.insert("afterPosition".to_owned(), json!(after));
            }
            let read: ReadResult = self.call(environment, "t3_thread_read", args).await?;
            last = read
                .items
                .into_iter()
                .rfind(|item| {
                    item.kind == "assistant_message"
                        && item.run_id.as_deref() == Some(turn.turn_id.as_str())
                })
                .or(last);
            match read.next_position {
                Some(next) if read.has_more => after_position = Some(next),
                _ => break,
            }
        }
        let Some(last) = last else {
            return Ok(String::new());
        };
        let mut text = last.text.unwrap_or_default();
        let mut text_offset = last.next_text_offset.filter(|_| last.text_truncated);
        while let Some(offset) = text_offset {
            let rest: ReadResult = self
                .call(
                    environment,
                    "t3_thread_read",
                    arguments(json!({
                        "threadId": turn.thread_id,
                        "itemId": last.item_id,
                        "textOffset": offset,
                        "maxCharsPerItem": 50_000,
                    })),
                )
                .await?;
            let Some(part) = rest.items.into_iter().next() else {
                break;
            };
            text.push_str(part.text.as_deref().unwrap_or_default());
            text_offset = part.next_text_offset.filter(|_| part.text_truncated);
        }
        Ok(text)
    }

    pub async fn start(
        &self,
        input: StartInput<'_>,
        environment: &str,
        request_id: &str,
        here: &str,
    ) -> Result<AgentTurn, WorkflowAgentError> {
        if !self.links.enabled().await {
            return Err(WorkflowAgentError {
                reason: "Linked environments is off on this machine, so an agent step cannot run \
                         in another one. Turn it on in Settings → Labs."
                    .to_owned(),
            });
        }
        let turn = |thread_id: String, turn_id: String| AgentTurn {
            thread_id,
            turn_id,
            environment: Some(environment.to_owned()),
            started_at: None,
            failed: None,
        };
        if let Some(thread) = input.thread {
            if input.launch.is_some() {
                return Err(launchOnContinue.clone());
            }
            let mut args = arguments(json!({
                "threadId": thread,
                "message": input.prompt,
                "mode": "queue",
            }));
            if let Some(schema) = input.output_schema {
                args.insert("outputSchema".to_owned(), schema.clone());
            }
            args.insert("clientRequestId".to_owned(), json!(request_id));
            let sent: SendResult = self.call(environment, "t3_thread_send", args).await?;
            return Ok(turn(sent.thread_id, sent.run_id));
        }
        let Some(project) = input.project else {
            return Err(WorkflowAgentError {
                reason: "An agent step needs a `project` to start in, or a `thread` to continue."
                    .to_owned(),
            });
        };
        let project_id = if is_project_path(project) {
            self.project_at(environment, project).await?
        } else {
            project.to_owned()
        };
        let mut args = arguments(json!({ "projectId": project_id, "title": input.title }));
        if let Some(model) = input.model {
            args.insert("modelSelection".to_owned(), json!(model));
        }
        if let Some(launch) = input.launch {
            if let Some(mode) = &launch.runtime_mode {
                args.insert("runtimeMode".to_owned(), json!(mode));
            }
            if let Some(mode) = &launch.interaction_mode {
                args.insert("interactionMode".to_owned(), json!(mode));
            }
            if let Some(workspace) = &launch.workspace {
                args.insert("workspaceStrategy".to_owned(), workspace.clone());
            }
        }
        args.insert("message".to_owned(), json!(input.prompt));
        if let Some(schema) = input.output_schema {
            args.insert("outputSchema".to_owned(), schema.clone());
        }
        args.insert("clientRequestId".to_owned(), json!(request_id));
        // The thread there says which run it is a step of, and where that run lives.
        args.insert(
            "workflowRun".to_owned(),
            json!({
                "environmentId": here,
                "runId": input.run_id,
                "workflow": input.workflow,
                "step": input.step,
            }),
        );
        let launched: LaunchResult = self.call(environment, "t3_thread_launch", args).await?;
        let Some(run_id) = launched.run_id else {
            return Err(WorkflowAgentError {
                reason: format!(
                    "Thread {} in {environment} started without a turn for its first message.",
                    launched.thread_id
                ),
            });
        };
        Ok(turn(launched.thread_id, run_id))
    }

    /// The result a later turn submits, or nothing once the thread has been quiet.
    async fn owed(
        &self,
        turn: &AgentTurn,
        environment: &str,
        quiet: Duration,
    ) -> Result<Option<Value>, WorkflowAgentError> {
        let mut left = quiet;
        // The newest turn already seen to end without the result, so quiet is not restarted by it.
        let mut counted = turn.turn_id.clone();
        loop {
            let piece = left.min(WAIT_PIECE);
            let waited: WaitResult = self
                .call(
                    environment,
                    "t3_thread_wait",
                    arguments(json!({
                        "threadId": turn.thread_id,
                        "runId": turn.turn_id,
                        "untilOutput": true,
                        "timeoutMs": millis(piece),
                    })),
                )
                .await?;
            if waited.output.is_some() {
                return Ok(waited.output);
            }
            // An environment that does not know `untilOutput` answers at once: nothing to wait on.
            if !waited.timed_out {
                return Ok(None);
            }
            left = left.saturating_sub(piece);
            if !left.is_zero() {
                continue;
            }
            let read: ReadResult = self
                .call(
                    environment,
                    "t3_thread_read",
                    arguments(json!({ "threadId": turn.thread_id, "limit": 1, "runLimit": 1 })),
                )
                .await?;
            let Some(latest) = read.recent_runs.into_iter().next() else {
                return Ok(None);
            };
            if latest.run_id == counted {
                return Ok(None);
            }
            // Quiet is counted from the thread's last turn: one under way, or one not yet counted.
            if matches!(
                latest.status.as_str(),
                "completed" | "failed" | "interrupted" | "cancelled" | "rolled_back"
            ) {
                counted = latest.run_id;
            }
            left = quiet;
        }
    }

    pub async fn result(
        &self,
        turn: &AgentTurn,
        environment: &str,
        quiet: Option<Duration>,
    ) -> Result<AgentResult, WorkflowAgentError> {
        loop {
            let waited: WaitResult = self
                .call(
                    environment,
                    "t3_thread_wait",
                    arguments(json!({
                        "threadId": turn.thread_id,
                        "runId": turn.turn_id,
                        "timeoutMs": millis(WAIT_PIECE),
                    })),
                )
                .await?;
            if waited.timed_out {
                continue;
            }
            // The newest activity carries a turn's error, so a failed turn needs no second read.
            let read: ReadResult = self
                .call(
                    environment,
                    "t3_thread_read",
                    arguments(json!({
                        "threadId": turn.thread_id,
                        "view": "activity",
                        "limit": 10,
                        "runLimit": 50,
                    })),
                )
                .await?;
            let status = read
                .recent_runs
                .iter()
                .find(|run| run.run_id == turn.turn_id)
                .map(|run| run.status.clone());
            let Some(status) = status else {
                return Err(WorkflowAgentError {
                    reason: format!(
                        "Thread {} in {environment} no longer lists turn {}.",
                        turn.thread_id, turn.turn_id
                    ),
                });
            };
            match status.as_str() {
                "completed" => {
                    let output = match (waited.output, quiet) {
                        (None, Some(quiet)) => self.owed(turn, environment, quiet).await?,
                        (output, _) => output,
                    };
                    return Ok(AgentResult {
                        ending: "completed".to_owned(),
                        detail: String::new(),
                        reply: self.reply(turn, environment).await?,
                        output,
                        usage_limited: None,
                        reset_at: None,
                    });
                }
                "failed" | "interrupted" | "cancelled" | "rolled_back" => {
                    let ending = if status == "failed" {
                        "failed"
                    } else {
                        "stopped"
                    };
                    let error = read.items.iter().rev().find_map(|item| {
                        (item.kind == "error"
                            && item.run_id.as_deref() == Some(turn.turn_id.as_str()))
                        .then(|| item.text.clone())
                        .flatten()
                    });
                    let detail = match error {
                        Some(error) if !error.is_empty() => format!("{status}: {error}"),
                        _ => status,
                    };
                    return Ok(AgentResult {
                        ending: ending.to_owned(),
                        detail,
                        reply: String::new(),
                        output: None,
                        usage_limited: None,
                        reset_at: None,
                    });
                }
                // The wait answered for a turn that has not ended. Asking again at once would spin.
                _ => (self.sleep)(Duration::from_secs(5)).await,
            }
        }
    }

    /// `"stopped"` or `"ended"`.
    pub async fn interrupt(
        &self,
        thread_id: &str,
        environment: &str,
        run_id: Option<&str>,
    ) -> Result<String, WorkflowAgentError> {
        let mut args = arguments(json!({ "threadId": thread_id }));
        if let Some(run_id) = run_id {
            args.insert("runId".to_owned(), json!(run_id));
        }
        args.insert("reason".to_owned(), json!("Its workflow run was cancelled"));
        let stopped: InterruptResult = self.call(environment, "t3_thread_interrupt", args).await?;
        let outcome = if stopped.status == "interrupt_requested" {
            "stopped"
        } else {
            "ended"
        };
        Ok(outcome.to_owned())
    }
}

#[cfg(test)]
#[path = "workflow_agent_links_tests.rs"]
mod tests;
