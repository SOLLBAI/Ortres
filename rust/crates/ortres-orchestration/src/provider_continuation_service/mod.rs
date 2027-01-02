//! Ports `orchestration-v2/ProviderContinuationService.ts`: turns the continuations that adapters
//! and delegated tasks ask for into queued messages of their threads.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_provider::provider_core::server_provider_continuation_requests::{
    ContinuationDelivery, DelegatedCompletion, DispatchExit, EffectFuture,
    ProviderContinuationRequest, ProviderContinuationRequests,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::notification_mailbox::is_undelivered_mailbox_steer;
use crate::orchestrator::helpers::{find, list, text};
use crate::orchestrator::message::delegated_completion::mailbox_of;
use crate::orchestrator::reactions::thread_reactions::ThreadReactions;
use crate::orchestrator::scope::{self, Scope, ScopeRef};
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use crate::provider_commit_batch::BoxError;
use crate::provider_session_manager::ProviderSessionClock;
use crate::pull_request_sync_reactor::support::{Failure, caught};
use crate::thread_management_inputs::{ThreadDispatch, ThreadRecordReads};
use crate::thread_management_service::{
    ThreadManagement, ThreadManagementError, ThreadManagementFailure, is_terminal_run_status,
};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

const CONTINUATION_MESSAGE_TEXT: &str = "Background task completed.";

/// `ThreadManagementService`, as far as the worker uses it.
pub trait ContinuationThreads: ThreadRecordReads + ThreadDispatch {
    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>>;
}

impl ContinuationThreads for ThreadManagement {
    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        Self::stream_stored_events_from(self, input)
    }
}

fn delegated_completion_text(task_ids: &[Value]) -> String {
    let ids: Vec<&str> = task_ids.iter().filter_map(Value::as_str).collect();
    let task_list = ids.join(", ");
    if ids.len() == 1 {
        format!(
            "Delegated task {task_list} reached a terminal state. Use task_status with taskId {task_list} to read the result."
        )
    } else {
        format!(
            "Delegated tasks {task_list} reached terminal states. Use task_status with each taskId to read the results."
        )
    }
}

/// `currentDelegatedCompletionDelivery`.
fn current_delivery<'a>(
    records: &'a ThreadRecords,
    completion: &DelegatedCompletion,
) -> Result<Option<&'a Value>, OrchestratorError> {
    let Some(source_run) = find(&records.runs, Some(&completion.parent_run_id)) else {
        return Ok(None);
    };
    let cohort = &source_run["delegatedCompletion"];
    let delivery = &cohort["delivery"];
    if cohort["disposition"] != "open"
        || delivery["generation"] != completion.generation
        || delivery["messageId"] != completion.message_id
    {
        return Ok(None);
    }
    if let Some(message) = find(&records.messages, Some(&completion.message_id))
        && !is_undelivered_mailbox_steer(&mailbox_of(records, message)?, &completion.message_id)
    {
        return Ok(None);
    }
    Ok(Some(delivery))
}

fn retry_key(request: &ProviderContinuationRequest, completion: &DelegatedCompletion) -> String {
    let DelegatedCompletion {
        parent_run_id,
        generation,
        message_id,
    } = completion;
    format!(
        "{}:{parent_run_id}:{generation}:{message_id}",
        request.thread_id
    )
}

/// The project and the instance of a `ThreadManagementProviderInstanceDisabledError`.
fn disabled_instance(error: &BoxError) -> Option<(&str, &str)> {
    match error.downcast_ref::<ThreadManagementFailure>()? {
        ThreadManagementFailure::Management(ThreadManagementError::ProviderInstanceDisabled {
            project_id,
            instance_id,
        }) => Some((project_id, instance_id)),
        _ => None,
    }
}

/// `clearIfCurrent`, or else `dispatchIfCurrent(Effect.void)`.
async fn release(request: &ProviderContinuationRequest) -> Result<(), Failure> {
    if let Some(clear) = &request.clear_if_current {
        clear().await;
    } else if let Some(dispatch_if_current) = &request.dispatch_if_current {
        let nothing: EffectFuture<DispatchExit> = Box::pin(async { Ok(Value::Null) });
        dispatch_if_current(nothing).await.transpose()?;
    }
    Ok(())
}

/// The worker of [`ProviderContinuationRequests`]. It takes requests from its creation until it is
/// dropped, which ends its retries and its watches too.
pub struct ProviderContinuationService {
    _scope: Scope,
}

impl ProviderContinuationService {
    /// `layer`. Call it on a Tokio runtime.
    pub fn new(
        requests: ProviderContinuationRequests,
        threads: Arc<dyn ContinuationThreads>,
        clock: Arc<dyn ProviderSessionClock>,
    ) -> Self {
        let (scope, fibers) = scope::make();
        let worker = Arc::new(Worker {
            requests,
            threads,
            clock,
            retry_attempts: Mutex::default(),
            delayed_retry_keys: Mutex::default(),
            fibers: fibers.clone(),
        });
        let continuations = ThreadReactions::new(fibers.clone());
        fibers.fork(async move {
            loop {
                let request = worker.requests.take().await;
                let thread_id = request.thread_id.clone();
                // A dispatch can wait on its parent's lock, so only its own thread's later requests
                // queue behind it.
                continuations.run(&thread_id, Arc::clone(&worker).handle(request));
            }
        });
        Self { _scope: scope }
    }
}

struct Worker {
    requests: ProviderContinuationRequests,
    threads: Arc<dyn ContinuationThreads>,
    clock: Arc<dyn ProviderSessionClock>,
    retry_attempts: Mutex<HashMap<String, u32>>,
    delayed_retry_keys: Mutex<HashSet<String>>,
    fibers: ScopeRef,
}

impl Worker {
    fn retry_attempts(&self) -> MutexGuard<'_, HashMap<String, u32>> {
        let attempts = self.retry_attempts.lock();
        attempts.unwrap_or_else(PoisonError::into_inner)
    }

    fn delayed_retry_keys(&self) -> MutexGuard<'_, HashSet<String>> {
        let keys = self.delayed_retry_keys.lock();
        keys.unwrap_or_else(PoisonError::into_inner)
    }

    fn clear_retry_attempt(&self, key: &str) {
        self.retry_attempts().remove(key);
    }

    fn next_retry_delay(&self, key: String) -> Duration {
        let mut attempts = self.retry_attempts();
        let attempt = attempts.entry(key).or_default();
        let delay_ms = (100 * 2_u64.pow((*attempt).min(6))).min(5_000);
        *attempt += 1;
        Duration::from_millis(delay_ms)
    }

    async fn read_records(
        &self,
        request: &ProviderContinuationRequest,
    ) -> Result<ThreadRecords, BoxError> {
        const FIELDS: [ProjectionRecordField; 3] = [
            ProjectionRecordField::Messages,
            ProjectionRecordField::Runs,
            ProjectionRecordField::ProviderTurns,
        ];
        let completion = request.delegated_completion.iter();
        let message_ids = completion.map(|completion| completion.message_id.clone());
        let filter = ProjectionRecordFilter {
            message_ids: Some(message_ids.collect()),
            ..ProjectionRecordFilter::default()
        };
        self.threads
            .get_thread_records(&request.thread_id, &FIELDS, filter)
            .await
            .map_err(|error| Arc::new(error) as BoxError)
    }

    async fn handle(self: Arc<Self>, request: ProviderContinuationRequest) {
        let Err(cause) = caught(self.dispatch_continuation(&request)).await else {
            return;
        };
        tracing::warn!(
            thread_id = request.thread_id,
            provider_thread_id = request.provider_thread_id,
            %cause,
            "orchestration-v2.provider-continuation.dispatch-failed"
        );
        if let Some(completion) = &request.delegated_completion {
            let delay = self.next_retry_delay(retry_key(&request, completion));
            self.fibers
                .fork(Arc::clone(&self).retry_after(delay, request));
        } else if let Some(clear) = &request.clear_if_current {
            clear().await;
        }
    }

    async fn retry_after(self: Arc<Self>, delay: Duration, request: ProviderContinuationRequest) {
        let is_current = caught(async {
            self.clock.sleep(delay).await;
            let records = self.read_records(&request).await?;
            let Some(completion) = &request.delegated_completion else {
                return Ok(false);
            };
            let delivery = current_delivery(&records, completion)
                .map_err(|error| Arc::new(error) as BoxError)?;
            if delivery.is_none() {
                self.clear_retry_attempt(&retry_key(&request, completion));
            }
            Ok(delivery.is_some())
        });
        let is_current = is_current.await.unwrap_or_else(|cause| {
            tracing::warn!(
                thread_id = request.thread_id,
                provider_thread_id = request.provider_thread_id,
                %cause,
                "orchestration-v2.provider-continuation.retry-check-failed"
            );
            true
        });
        if is_current {
            self.requests.offer(request);
        }
    }

    async fn dispatch_continuation(
        self: &Arc<Self>,
        request: &ProviderContinuationRequest,
    ) -> Result<(), Failure> {
        let records = self.read_records(request).await?;
        if !records.thread["archivedAt"].is_null() || !records.thread["deletedAt"].is_null() {
            tracing::info!(
                thread_id = request.thread_id,
                provider_thread_id = request.provider_thread_id,
                "orchestration-v2.provider-continuation.thread-archived"
            );
            if let Some(completion) = &request.delegated_completion {
                self.clear_retry_attempt(&retry_key(request, completion));
            }
            return release(request).await;
        }
        if let Some(completion) = &request.delegated_completion {
            let retry = retry_key(request, completion);
            let delivery = current_delivery(&records, completion)
                .map_err(|error| Arc::new(error) as BoxError)?;
            let Some(delivery) = delivery else {
                self.clear_retry_attempt(&retry);
                return Ok(());
            };
            if let Some(delay_ms) = request.delay_ms.filter(|delay| *delay > 0) {
                let scheduled = {
                    let mut keys = self.delayed_retry_keys();
                    if keys.contains(&retry) {
                        false
                    } else {
                        keys.insert(retry.clone());
                        true
                    }
                };
                if !scheduled {
                    return Ok(());
                }
                let mut ready = request.clone();
                ready.delay_ms = None;
                let worker = Arc::clone(self);
                self.fibers.fork(async move {
                    worker.clock.sleep(Duration::from_millis(delay_ms)).await;
                    worker.delayed_retry_keys().remove(&retry);
                    worker.requests.offer(ready);
                });
                return Ok(());
            }
            if self.delayed_retry_keys().contains(&retry) {
                return Ok(());
            }
            self.dispatch_delegated(request, completion, delivery)
                .await?;
            self.clear_retry_attempt(&retry);
            self.delayed_retry_keys().remove(&retry);
            return Ok(());
        }
        let dispatch = Arc::clone(self).dispatch_wake(request.clone());
        // The adapter sees the raw failure first; `clear_if_current` is idempotent and covers the
        // adapters that do not clear on one.
        let exit = match &request.dispatch_if_current {
            Some(dispatch_if_current) => dispatch_if_current(Box::pin(dispatch)).await,
            None => Some(dispatch.await),
        };
        let Some(Err(error)) = exit else {
            return Ok(());
        };
        let Some((project_id, instance_id)) = disabled_instance(&error) else {
            return Err(error.into());
        };
        tracing::info!(
            thread_id = request.thread_id,
            provider_thread_id = request.provider_thread_id,
            project_id,
            instance_id,
            "orchestration-v2.provider-continuation.instance-disabled"
        );
        if let Some(clear) = &request.clear_if_current {
            clear().await;
        }
        Ok(())
    }

    async fn dispatch(&self, command: &Value) -> Result<OrchestratorV2DispatchResult, BoxError> {
        let dispatched = self.threads.dispatch(command).await;
        dispatched.map_err(|error| Arc::new(error) as BoxError)
    }

    async fn dispatch_delegated(
        &self,
        request: &ProviderContinuationRequest,
        completion: &DelegatedCompletion,
        delivery: &Value,
    ) -> Result<(), Failure> {
        let task_ids = list(delivery, "taskIds");
        let command = json!({
            "type": "message.dispatch",
            "commandId": allocate::command("delegated-completion", "dispatch"),
            "threadId": request.thread_id,
            "messageId": delivery["messageId"],
            "text": delegated_completion_text(task_ids),
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" },
            "createdBy": "agent",
            "creationSource": "server",
            "delegatedCompletion": {
                "parentRunId": completion.parent_run_id,
                "generation": delivery["generation"],
                "taskIds": task_ids,
            },
        });
        let Err(error) = self.dispatch(&command).await else {
            return Ok(());
        };
        let Some((project_id, instance_id)) = disabled_instance(&error) else {
            return Err(error.into());
        };
        tracing::info!(
            thread_id = request.thread_id,
            project_id,
            instance_id,
            "orchestration-v2.provider-continuation.delegated-completion-disabled"
        );
        for task_id in task_ids {
            let command = json!({
                "type": "delegated_task.completion-delivery.dispose",
                "commandId": allocate::command("delegated-completion", "dispose-disabled"),
                "parentThreadId": request.thread_id,
                "taskId": task_id,
            });
            self.dispatch(&command).await?;
        }
        release(request).await
    }

    /// The dispatch of a request that is no delegated completion.
    async fn dispatch_wake(self: Arc<Self>, request: ProviderContinuationRequest) -> DispatchExit {
        // Without a message id filter the read found no message, so the ordinal is always 1.
        let message_id = request
            .message_id
            .clone()
            .unwrap_or_else(|| allocate::message(&request.thread_id, 1));
        let notification = request.notification.clone().unwrap_or_else(|| {
            json!({
                "source": { "kind": "background_task" },
                "outcome": "updated",
                "summary": "Background activity updated",
            })
        });
        // Only buffered wakes come from the "provider": Claude would drain an empty buffer instead
        // of prompting a message text.
        let creation_source = match request.delivery {
            Some(ContinuationDelivery::MessageText) => "server",
            _ => "provider",
        };
        let command = json!({
            "type": "message.dispatch",
            "commandId": format!("provider-continuation:{message_id}"),
            "threadId": request.thread_id,
            "messageId": message_id,
            "text": request.detail.as_deref().unwrap_or(CONTINUATION_MESSAGE_TEXT),
            "notification": notification,
            "attachments": [],
            "dispatchMode": { "type": "queue_after_active" },
            "createdBy": "agent",
            "creationSource": creation_source,
        });
        let dispatched = self.dispatch(&command).await?;
        self.release_if_never_started(&request, &message_id, &dispatched);
        Ok(Value::Null)
    }

    /// Cancelling or stopping a queued continuation ends it unstarted; only the request can release
    /// the adapter's wake latch.
    fn release_if_never_started(
        &self,
        request: &ProviderContinuationRequest,
        message_id: &str,
        dispatched: &OrchestratorV2DispatchResult,
    ) {
        let Some(on_run_ended_without_starting) = request.on_run_ended_without_starting.clone()
        else {
            return;
        };
        let created = dispatched.stored_events.iter().find_map(|stored| {
            let event = &stored["event"];
            (event["type"] == "run.created" && event["payload"]["userMessageId"] == message_id)
                .then(|| text(&event["payload"], "id"))?
        });
        let Some(run_id) = created.map(str::to_owned) else {
            return;
        };
        let after_sequence = dispatched.sequence as f64;
        let mut updates = self.threads.stream_stored_events_from(StreamInput {
            thread_id: Some(request.thread_id.clone()),
            after_sequence: Some(after_sequence),
            event_type: Some("run.updated".to_owned()),
            bounded: false,
        });
        let thread_id = request.thread_id.clone();
        let provider_thread_id = request.provider_thread_id.clone();
        self.fibers.fork(async move {
            let watched = caught(async {
                while let Some(stored) = updates.next().await {
                    let stored = stored.map_err(|error| Arc::new(error) as BoxError)?;
                    let run = &stored["event"]["payload"];
                    let has_ended = text(run, "status").is_some_and(is_terminal_run_status);
                    if stored["event"]["type"] != "run.updated" || run["id"] != run_id || !has_ended
                    {
                        continue;
                    }
                    if run["startedAt"].is_null() {
                        on_run_ended_without_starting().await;
                    }
                    break;
                }
                Ok(())
            });
            if let Err(cause) = watched.await {
                tracing::warn!(
                    thread_id,
                    provider_thread_id,
                    %cause,
                    "orchestration-v2.provider-continuation.run-watch-failed"
                );
            }
        });
    }
}
