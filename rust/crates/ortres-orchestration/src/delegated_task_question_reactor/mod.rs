//! Ports `orchestration-v2/DelegatedTaskQuestionReactor.ts`: wakes the thread that delegated a
//! task when the task asks a question.

#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::Arc;

use futures::StreamExt;
use ortres_provider::provider_core::server_notification::report_label;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::background_projections::BackgroundProjections;
use crate::orchestrator::helpers::{find, number, text};
use crate::orchestrator::reactions::thread_reactions::ThreadReactions;
use crate::orchestrator::scope::{self, Scope, ScopeRef};
use crate::provider_commit_batch::BoxError;
use crate::pull_request_sync_reactor::support::{Failure, caught, fork_parked, log_skipped};
use crate::pull_request_sync_reactor::{BackgroundOrchestrator, ServerActivation};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

/// What `DelegatedTaskQuestionReactor.make` takes from its context.
#[derive(Clone)]
pub struct DelegatedTaskQuestionServices {
    pub orchestrator: Arc<dyn BackgroundOrchestrator>,
    pub projections: Arc<dyn BackgroundProjections>,
    pub activation: ServerActivation,
}

/// Dropping it ends its reactions.
pub struct DelegatedTaskQuestionReactor {
    services: DelegatedTaskQuestionServices,
    fibers: ScopeRef,
    _scope: Scope,
}

impl DelegatedTaskQuestionReactor {
    pub fn new(services: DelegatedTaskQuestionServices) -> Self {
        let (scope, fibers) = scope::make();
        Self {
            services,
            fibers,
            _scope: scope,
        }
    }

    pub fn start(&self) {
        let services = self.services.clone();
        // Every wake and cancel goes to the parent, so keying by it keeps a question's wake ahead
        // of its task's cancel while a busy parent's lock delays only that parent's reactions.
        let parent_reactions = ThreadReactions::new(self.fibers.clone());
        fork_parked(&self.fibers, &self.services.activation, async move {
            let mut events = services.orchestrator.stream_domain_events();
            let handled = async {
                while let Some(event) = events.next().await {
                    let event = event?;
                    match caught(services.parent_of(&event)).await {
                        Ok(None) => {}
                        Ok(Some(parent_thread_id)) => {
                            let services = services.clone();
                            parent_reactions.run(&parent_thread_id, async move {
                                services.handle(&event).await;
                            });
                        }
                        Err(cause) => tracing::warn!(
                            thread_id = text(&event, "threadId"),
                            %cause,
                            "finding the parent of a delegated task question failed"
                        ),
                    }
                }
                Ok(())
            };
            let message = "delegated task question event stream failed";
            log_skipped(message, None, handled).await;
        });
    }

    pub async fn handle(&self, event: &Value) {
        self.services.handle(event).await;
    }
}

fn is_settled_task(task: &Value) -> bool {
    matches!(
        text(task, "status"),
        Some("completed" | "failed" | "cancelled" | "interrupted")
    )
}

fn is_app_owned(task: &Value) -> bool {
    task["origin"] == "app_owned"
}

fn is_put_away(thread: &Value) -> bool {
    !thread["archivedAt"].is_null() || !thread["deletedAt"].is_null()
}

fn required<'a>(row: &'a Value, key: &str) -> Result<&'a str, Failure> {
    text(row, key).ok_or_else(|| Failure::Defect(format!("a record has no {key}")))
}

/// The task that the thread itself was made for.
fn task_of_thread(thread: &Value) -> Option<&str> {
    let forked_from = &thread["forkedFrom"];
    (forked_from["type"] == "node")
        .then(|| text(forked_from, "nodeId"))
        .flatten()
}

fn task_of_run<'a>(run: Option<&'a Value>, thread: &'a Value) -> Option<&'a str> {
    run.and_then(|run| text(run, "delegatedTaskId"))
        .or_else(|| task_of_thread(thread))
}

impl DelegatedTaskQuestionServices {
    async fn records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
    ) -> Result<ThreadRecords, BoxError> {
        let filter = ProjectionRecordFilter::default();
        self.projections
            .get_thread_records(thread_id, fields, filter)
            .await
    }

    async fn wake_parent(&self, task: &Value, request: &Value) -> Result<(), Failure> {
        let Some(child_thread_id) = text(task, "childThreadId") else {
            return Ok(());
        };
        let thread_id = required(task, "threadId")?;
        let task_id = required(task, "id")?;
        let request_id = required(request, "id")?;
        let key = format!("{thread_id}:{request_id}");
        let title = text(task, "title").map(js_trim);
        let title = title.filter(|title| !title.is_empty());
        let label = report_label(title.or_else(|| text(task, "prompt")))
            .map_or_else(String::new, |label| format!(" \"{label}\""));
        let situation = if request["responseCapability"]["type"] == "message" {
            format!("Delegated task {task_id} asked a question and is still working.")
        } else {
            format!(
                "Delegated task {task_id} is blocked on a question and cannot continue until it is answered."
            )
        };
        let command = json!({
            "type": "message.dispatch",
            "commandId": format!("server:delegated-task-question:{key}"),
            "threadId": thread_id,
            "messageId": format!("message:delegated-task-question:{key}"),
            "text": format!("{situation} Read it with t3_pending_request action read, threadId {child_thread_id}, and requestId {request_id}. Decide it yourself when the task, the code, the docs or the user's instructions answer it. Otherwise ask the user once, batched with every pending question, the child, the options and your recommendation, then answer the child. Record the user's choice in the team notes. If it is no longer pending, it was answered or dismissed."),
            "notification": {
                "source": {
                    "kind": "delegated_task",
                    "taskIds": [task_id],
                    "childThreadId": child_thread_id,
                },
                "outcome": "updated",
                "summary": format!("Delegated task{label} has a question"),
            },
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" },
            "createdBy": "agent",
            "creationSource": "server",
        });
        Ok(self.orchestrator.dispatch(command).await?)
    }

    async fn cancel_queued_wakes(
        &self,
        parent_thread_id: &str,
        request_ids: &[&str],
    ) -> Result<(), Failure> {
        let fields = [ProjectionRecordField::Runs];
        let parent = self.records(parent_thread_id, &fields).await?;
        for request_id in request_ids {
            let key = format!("{parent_thread_id}:{request_id}");
            let message_id = format!("message:delegated-task-question:{key}");
            let queued = parent
                .runs
                .iter()
                .find(|run| run["status"] == "queued" && run["userMessageId"] == message_id);
            let Some(queued) = queued else {
                continue;
            };
            let command = json!({
                "type": "queued-run.cancel",
                "commandId": format!("server:delegated-task-question-cancel:{key}"),
                "threadId": parent_thread_id,
                "runId": queued["id"],
            });
            let cancelled = async { Ok(self.orchestrator.dispatch(command).await?) };
            let message = "cancelling a delegated task question wake failed";
            log_skipped(message, Some(parent_thread_id), cancelled).await;
        }
        Ok(())
    }

    /// Runs for every domain event; most events return before any work is needed.
    async fn handle(&self, event: &Value) {
        let handled = async {
            let thread_id = required(event, "threadId")?;
            match text(event, "type") {
                Some("run.updated") => self.catch_up(thread_id, &event["payload"]).await,
                Some("subagent.updated") => self.cancel_wakes_of_task(&event["payload"]).await,
                Some("runtime-request.updated") if event["payload"]["kind"] == "user_input" => {
                    self.handle_question(thread_id, event).await
                }
                _ => Ok(()),
            }
        };
        let message = "waking the parent of a delegated task question failed";
        log_skipped(message, text(event, "threadId"), handled).await;
    }

    /// The questions that no wake was sent for while the parent's run could still wait for them.
    async fn catch_up(&self, parent_thread_id: &str, run: &Value) -> Result<(), Failure> {
        if !matches!(
            text(run, "status"),
            Some("completed" | "failed" | "waiting")
        ) {
            return Ok(());
        }
        let fields = [ProjectionRecordField::Subagents];
        let parent = self.records(parent_thread_id, &fields).await?;
        if is_put_away(&parent.thread) {
            return Ok(());
        }
        for task in &parent.subagents {
            if !is_app_owned(task)
                || task["runId"] != run["id"]
                || task["completionWake"] != "settled_only"
                || task["completionDelivery"]["state"] == "disposed"
                || is_settled_task(task)
            {
                continue;
            }
            let Some(child_thread_id) = text(task, "childThreadId") else {
                continue;
            };
            let fields = [ProjectionRecordField::RuntimeRequests];
            let child = self.records(child_thread_id, &fields).await?;
            for request in &child.runtime_requests {
                if request["kind"] == "user_input"
                    && request["status"] == "pending"
                    && request["responseCapability"]["type"] == "live"
                {
                    let message = "catching up a delegated task question failed";
                    let woken = self.wake_parent(task, request);
                    log_skipped(message, Some(parent_thread_id), woken).await;
                }
            }
        }
        Ok(())
    }

    /// A settled task can no longer use an answer to its still-pending questions.
    async fn cancel_wakes_of_task(&self, task: &Value) -> Result<(), Failure> {
        let Some(child_thread_id) = text(task, "childThreadId") else {
            return Ok(());
        };
        if !is_app_owned(task) || !is_settled_task(task) {
            return Ok(());
        }
        let fields = [ProjectionRecordField::RuntimeRequests];
        let mut questions = self
            .records(child_thread_id, &fields)
            .await?
            .runtime_requests;
        questions.retain(|request| request["kind"] == "user_input");
        if questions.is_empty() {
            return Ok(());
        }
        let fields = [ProjectionRecordField::Runs, ProjectionRecordField::Nodes];
        let child = self.records(child_thread_id, &fields).await?;
        let task_id = required(task, "id")?;
        let runs = child.runs.iter();
        let task_run_ids: HashSet<&str> = runs
            .filter(|run| task_of_run(Some(run), &child.thread) == Some(task_id))
            .filter_map(|run| text(run, "id"))
            .collect();
        let nodes = child.nodes.iter();
        let task_node_ids: HashSet<&str> = nodes
            .filter(|node| text(node, "runId").is_some_and(|id| task_run_ids.contains(id)))
            .filter_map(|node| text(node, "id"))
            .collect();
        let request_ids: Vec<&str> = questions
            .iter()
            .filter(|request| text(request, "nodeId").is_some_and(|id| task_node_ids.contains(id)))
            .filter_map(|request| text(request, "id"))
            .collect();
        self.cancel_queued_wakes(required(task, "threadId")?, &request_ids)
            .await
    }

    async fn handle_question(&self, child_thread_id: &str, event: &Value) -> Result<(), Failure> {
        let question = &event["payload"];
        let request_id = required(question, "id")?;
        let child = self.projections.get_thread(child_thread_id).await?;
        let Some(parent_thread_id) = text(&child["lineage"], "parentThreadId") else {
            return Ok(());
        };
        let request = self
            .projections
            .get_runtime_request(child_thread_id, request_id)
            .await?;
        let request = request
            .filter(|request| question["status"] == "pending" && request["status"] == "pending");
        let Some(request) = request else {
            return self
                .cancel_queued_wakes(parent_thread_id, &[request_id])
                .await;
        };
        let fields = [
            ProjectionRecordField::Subagents,
            ProjectionRecordField::Runs,
        ];
        let parent = self.records(parent_thread_id, &fields).await?;
        let fields = [ProjectionRecordField::Runs];
        let runs = self.records(child_thread_id, &fields).await?.runs;
        // The first one of the highest ordinal.
        let latest = || runs.iter().rev().max_by_key(|run| number(run, "ordinal"));
        let run = find(&runs, text(event, "runId")).or_else(latest);
        let task_id = task_of_run(run, &child);
        let mut tasks = parent.subagents.iter();
        let task = tasks.find(|task| is_app_owned(task) && text(task, "id") == task_id);
        let Some(task) = task.filter(|_| !is_put_away(&parent.thread)) else {
            return Ok(());
        };
        // A blocking delegate_task wait delivers the question itself.
        let is_waited_for = task["completionWake"] == "settled_only"
            && question["responseCapability"]["type"] == "live"
            && parent.runs.iter().any(|run| {
                run["id"] == task["runId"]
                    && matches!(
                        text(run, "status"),
                        Some("preparing" | "starting" | "running")
                    )
            });
        if is_waited_for {
            return Ok(());
        }
        self.wake_parent(task, &request).await
    }

    async fn parent_of(&self, event: &Value) -> Result<Option<String>, Failure> {
        let payload = &event["payload"];
        let parent = match text(event, "type") {
            Some("run.updated") => text(event, "threadId").map(str::to_owned),
            Some("subagent.updated") => text(payload, "threadId").map(str::to_owned),
            Some("runtime-request.updated") if payload["kind"] == "user_input" => {
                let thread_id = required(event, "threadId")?;
                let child = self.projections.get_thread(thread_id).await?;
                text(&child["lineage"], "parentThreadId").map(str::to_owned)
            }
            _ => None,
        };
        Ok(parent)
    }
}
