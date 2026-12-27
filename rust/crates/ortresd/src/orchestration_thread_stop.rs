#![allow(dead_code)]

//! `orchestration.stopWorkflow` and `orchestration.forceStopThread` of `apps/server/src/ws.ts`.
//! Both write orchestration events, so they can be answered here only once Node stops writing
//! them.

use futures::future::{BoxFuture, FutureExt};
use ortres_orchestration::thread_management_service::{
    ForceStopThreadError, ForceStopThreadResult, StopWorkflowError, StopWorkflowInput,
    ThreadManagement, ThreadManagementOrchestrator, ThreadManagementService,
};
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

/// `ThreadManagementService.stopWorkflow` and `forceStopThread`.
pub trait ThreadStops: Send + Sync {
    fn stop_workflow<'a>(
        &'a self,
        input: &'a StopWorkflowInput,
    ) -> BoxFuture<'a, Result<(), StopWorkflowError>>;

    fn force_stop_thread<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ForceStopThreadResult, ForceStopThreadError>>;
}

impl<O: ThreadManagementOrchestrator> ThreadStops for ThreadManagementService<O> {
    fn stop_workflow<'a>(
        &'a self,
        input: &'a StopWorkflowInput,
    ) -> BoxFuture<'a, Result<(), StopWorkflowError>> {
        ThreadManagement::stop_workflow(self, input).boxed()
    }

    fn force_stop_thread<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ForceStopThreadResult, ForceStopThreadError>> {
        ThreadManagementService::force_stop_thread(self, thread_id, run_id).boxed()
    }
}

/// `ForceStopThreadInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForceStopInput {
    pub thread_id: String,
    pub run_id: Option<String>,
}

/// `TrimmedNonEmptyString`, the schema of every entity id.
fn entity_id(payload: &Value, key: &str) -> Option<String> {
    let id = js_trim(payload.get(key)?.as_str()?);
    (!id.is_empty()).then(|| id.to_owned())
}

/// `None` is a payload Node refuses.
pub fn read_stop_workflow(payload: &Value) -> Option<StopWorkflowInput> {
    Some(StopWorkflowInput {
        thread_id: entity_id(payload, "threadId")?,
        subagent_id: entity_id(payload, "subagentId")?,
    })
}

/// `None` is a payload Node refuses.
pub fn read_force_stop(payload: &Value) -> Option<ForceStopInput> {
    let run_id = match payload.get("runId") {
        None => None,
        Some(_) => Some(entity_id(payload, "runId")?),
    };
    Some(ForceStopInput {
        thread_id: entity_id(payload, "threadId")?,
        run_id,
    })
}

pub async fn stop_workflow(
    threads: &impl ThreadStops,
    input: StopWorkflowInput,
) -> Result<Value, Failure> {
    match threads.stop_workflow(&input).await {
        Ok(()) => Ok(Value::Null),
        Err(error) => Err(Failure::Fail(error.to_value())),
    }
}

pub async fn force_stop_thread(
    threads: &impl ThreadStops,
    input: ForceStopInput,
) -> Result<Value, Failure> {
    let stopped = threads.force_stop_thread(&input.thread_id, input.run_id.as_deref());
    match stopped.await {
        Ok(result) => Ok(result.to_value()),
        Err(error) => Err(Failure::Fail(error.to_value())),
    }
}

#[cfg(test)]
#[path = "orchestration_thread_stop_tests.rs"]
mod tests;
