//! `stopWorkflow` and `awaitBackgroundTasks`: what the service asks of a live provider session.

use std::collections::HashSet;
use std::time::Duration;

use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2AwaitBackgroundTasksInput, ProviderAdapterV2StopTaskInput,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use super::errors::{
    BackgroundWaitReason, StopWorkflowError, StopWorkflowReason,
    ThreadManagementBackgroundWaitError, TimeoutError,
};
use super::{ThreadManagement, ThreadManagementOrchestrator};
use crate::dispatch_mode_limit::{DispatchModeRefusal, exceeded_dispatch_mode_limit};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::mode_limit::{dispatch_mode_limit, modes};
use crate::orchestrator::prelude::{find, text};

/// The limit of a call to a provider, which `Effect.timeout` calls `15 seconds`.
const PROVIDER_ANSWER_WAIT: Duration = Duration::from_secs(15);
const PROVIDER_ANSWER_TIMEOUT: TimeoutError = TimeoutError { after: "15s" };

/// `OrchestrationV2StopWorkflowInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopWorkflowInput {
    pub thread_id: String,
    pub subagent_id: String,
}

/// The input of `awaitBackgroundTasks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitBackgroundTasksInput {
    pub thread_id: String,
    pub task_ids: Vec<String>,
    pub awaited: bool,
}

/// What `awaitBackgroundTasks` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwaitedBackgroundTasks {
    pub matched: Vec<String>,
    pub unmatched: Vec<String>,
}

impl<O: ThreadManagementOrchestrator> ThreadManagement<O> {
    /// `stopWorkflow`.
    pub async fn stop_workflow(&self, input: &StopWorkflowInput) -> Result<(), StopWorkflowError> {
        let lock = &self.services.thread_dispatch;
        lock.with_lock(input.thread_id.clone(), self.stop_workflow_locked(input))
            .await
    }

    async fn stop_workflow_locked(
        &self,
        input: &StopWorkflowInput,
    ) -> Result<(), StopWorkflowError> {
        let error = |reason, cause: Option<WriteCause>| StopWorkflowError {
            thread_id: input.thread_id.clone(),
            subagent_id: input.subagent_id.clone(),
            reason,
            cause,
        };
        let unavailable = || error(StopWorkflowReason::Unavailable, None);
        let thread_id = Some(input.thread_id.as_str());
        let records = self
            .services
            .orchestrator
            .get_thread_records(
                &input.thread_id,
                &[
                    ProjectionRecordField::Subagents,
                    ProjectionRecordField::Runs,
                    ProjectionRecordField::ProviderThreads,
                ],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(|cause| error(StopWorkflowReason::Unavailable, Some(cause.into())))?;
        if !records.thread["deletedAt"].is_null() {
            return Err(unavailable());
        }
        // Check mode limits under the lock so users cannot raise modes between validation and Stop.
        if let Some(limit) = dispatch_mode_limit() {
            let thread_modes = modes(&records.thread);
            if let Some(mode) = exceeded_dispatch_mode_limit(&limit, &thread_modes) {
                if let Some(refused) = &limit.refused
                    && let Ok(mut refused) = refused.lock()
                {
                    *refused = Some(DispatchModeRefusal {
                        thread_id: input.thread_id.clone(),
                        runtime_mode: thread_modes.runtime_mode,
                        interaction_mode: thread_modes.interaction_mode,
                        mode,
                    });
                }
                return Err(unavailable());
            }
        }
        let task = find(&records.subagents, Some(&input.subagent_id)).filter(|task| {
            text(task, "threadId") == thread_id
                && task.get("workflow").is_some()
                && text(task, "status") == Some("running")
        });
        let Some(task) = task else {
            return Err(error(StopWorkflowReason::NotRunning, None));
        };
        if text(task, "origin") != Some("provider_native")
            || text(task, "driver") != Some("claudeAgent")
        {
            return Err(error(StopWorkflowReason::Unsupported, None));
        }
        let provider_thread_id = text(task, "providerThreadId").or_else(|| {
            let run = find(&records.runs, text(task, "runId"))?;
            text(run, "providerThreadId")
        });
        let provider_thread =
            find(&records.provider_threads, provider_thread_id).filter(|thread| {
                text(thread, "appThreadId") == thread_id
                    && thread["providerInstanceId"] == task["providerInstanceId"]
                    && thread["driver"] == task["driver"]
            });
        let task_id = text(&task["nativeTaskRef"], "nativeId").filter(|id| !id.is_empty());
        let (Some((provider_thread, provider_session_id)), Some(task_id)) =
            (provider_thread.and_then(with_session), task_id)
        else {
            return Err(unavailable());
        };
        let runtime = self
            .services
            .sessions
            .get(provider_session_id)
            .await
            .map_err(|cause| error(StopWorkflowReason::Unavailable, Some(cause.into())))?
            .ok_or_else(unavailable)?;
        let stopped = runtime
            .stop_task(ProviderAdapterV2StopTaskInput {
                provider_thread: provider_thread.clone(),
                task_id: task_id.to_owned(),
            })
            .ok_or_else(|| error(StopWorkflowReason::Unsupported, None))?;
        // Bounded so a provider that never answers cannot hold the thread lock.
        let failed = |cause| error(StopWorkflowReason::StopFailed, Some(cause));
        match self.within(PROVIDER_ANSWER_WAIT, stopped).await {
            None => Err(failed(PROVIDER_ANSWER_TIMEOUT.into())),
            Some(stopped) => stopped.map_err(|cause| failed(cause.into())),
        }
    }

    /// `awaitBackgroundTasks`.
    pub async fn await_background_tasks(
        &self,
        input: &AwaitBackgroundTasksInput,
    ) -> Result<AwaitedBackgroundTasks, ThreadManagementBackgroundWaitError> {
        let error = |reason, cause: Option<WriteCause>| ThreadManagementBackgroundWaitError {
            thread_id: input.thread_id.clone(),
            reason,
            cause,
        };
        let unavailable = || error(BackgroundWaitReason::Unavailable, None);
        let records = self
            .services
            .orchestrator
            .get_thread_records(
                &input.thread_id,
                &[ProjectionRecordField::ProviderThreads],
                ProjectionRecordFilter::default(),
            )
            .await
            .map_err(|cause| error(BackgroundWaitReason::Unavailable, Some(cause.into())))?;
        let Some((provider_thread, provider_session_id)) =
            awaiting_provider_thread(&records, &input.thread_id)
        else {
            return Err(unavailable());
        };
        let runtime = self
            .services
            .sessions
            .get(provider_session_id)
            .await
            .map_err(|cause| error(BackgroundWaitReason::Unavailable, Some(cause.into())))?
            .ok_or_else(unavailable)?;
        let marked = runtime
            .await_background_tasks(ProviderAdapterV2AwaitBackgroundTasksInput {
                provider_thread: provider_thread.clone(),
                task_ids: input.task_ids.clone(),
                awaited: input.awaited,
            })
            .ok_or_else(|| error(BackgroundWaitReason::Unsupported, None))?;
        let failed = |cause| error(BackgroundWaitReason::Failed, Some(cause));
        let matched = match self.within(PROVIDER_ANSWER_WAIT, marked).await {
            None => return Err(failed(PROVIDER_ANSWER_TIMEOUT.into())),
            Some(marked) => marked.map_err(|cause| failed(cause.into()))?.matched,
        };
        awaited_background_tasks(input, matched)
    }
}

/// The active provider thread of a live thread, with its session: who is asked to mark tasks.
pub fn awaiting_provider_thread<'a>(
    records: &'a ThreadRecords,
    thread_id: &str,
) -> Option<(&'a Value, &'a str)> {
    let active = text(&records.thread, "activeProviderThreadId");
    find(&records.provider_threads, active)
        .filter(|thread| text(thread, "appThreadId") == Some(thread_id))
        .filter(|_| records.thread["deletedAt"].is_null())
        .and_then(with_session)
}

/// What `awaitBackgroundTasks` answers for the tasks the provider `matched`.
pub fn awaited_background_tasks(
    input: &AwaitBackgroundTasksInput,
    matched: Vec<String>,
) -> Result<AwaitedBackgroundTasks, ThreadManagementBackgroundWaitError> {
    if input.awaited && matched.is_empty() {
        return Err(ThreadManagementBackgroundWaitError {
            thread_id: input.thread_id.clone(),
            reason: BackgroundWaitReason::Unmatched,
            cause: None,
        });
    }
    let found: HashSet<&String> = matched.iter().collect();
    let missed = input.task_ids.iter().filter(|id| !found.contains(id));
    let unmatched = missed.cloned().collect();
    Ok(AwaitedBackgroundTasks { matched, unmatched })
}

/// A provider thread with the id of its session, when it has one.
fn with_session(provider_thread: &Value) -> Option<(&Value, &str)> {
    Some((provider_thread, text(provider_thread, "providerSessionId")?))
}
