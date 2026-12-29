//! `listScheduledTasks` and `deleteScheduledTask` of `OrchestratorMcpService.ts`, over encoded
//! tasks.

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_store::thread_records::ProjectionRecordField;
use serde_json::{Value, json};

use super::{
    OrchestratorMcpService, Result, failure, field, modes_of, orchestration_error, text_of, unset,
};
use crate::mcp::delegated_task_modes::{resolve_interaction_mode, resolve_runtime_mode};
use crate::mcp::mcp_invocation_context::{ClientModes, McpInvocationScope};
use crate::scheduled_tasks::host::Hosted;

/// The calls of `ScheduledTaskService` these tools make. Errors are the `ScheduledTaskError`'s
/// message.
pub trait ScheduledTasks: Send + Sync {
    /// `list`: the encoded tasks.
    fn list(&self) -> BoxFuture<'_, std::result::Result<Vec<Value>, String>>;

    /// `delete`.
    fn delete(&self, id: String) -> BoxFuture<'_, std::result::Result<(), String>>;
}

impl ScheduledTasks for Hosted {
    fn list(&self) -> BoxFuture<'_, std::result::Result<Vec<Value>, String>> {
        async move {
            let listed = self.run(async move |service| service.list().await).await;
            let list = listed
                .map_err(|failure| format!("{failure:?}"))?
                .map_err(|error| error.message)?;
            list.tasks
                .iter()
                .map(|task| serde_json::to_value(task).map_err(|error| error.to_string()))
                .collect()
        }
        .boxed()
    }

    fn delete(&self, id: String) -> BoxFuture<'_, std::result::Result<(), String>> {
        async move {
            let deleted = self
                .run(async move |service| service.delete(&id).await)
                .await;
            deleted
                .map_err(|failure| format!("{failure:?}"))?
                .map_err(|error| error.message)
        }
        .boxed()
    }
}

/// `scheduledTaskSummary` for a caller that gets no webhook URL.
pub fn summary(task: &Value) -> Value {
    let mut summary = json!({
        "scheduledTaskId": task["id"],
        "title": task["title"],
        "prompt": task["prompt"],
        "enabled": task["enabled"],
        "projectId": task["projectId"],
        "boundThreadId": task["threadId"],
        "freshSession": field(task, "threadMode") == Some("fresh_session"),
        "schedule": task["schedule"],
        "nextRunAt": task["nextRunAt"],
        "lastRunStatus": task["lastRunStatus"],
    });
    if let Some(webhook) = task.get("webhook") {
        let signature = if webhook["hasSecret"] == true {
            "set"
        } else {
            "none"
        };
        summary["webhookSignature"] = json!(signature);
    }
    if let Some(blocked) = task.get("blockedByPolicy") {
        summary["blockedByPolicy"] = blocked.clone();
    }
    summary
}

impl OrchestratorMcpService {
    /// `listScheduledTasks`.
    pub async fn list_scheduled_tasks(
        &self,
        tasks: &dyn ScheduledTasks,
        scope: &McpInvocationScope,
        project_id: Option<&str>,
        task_id: Option<&str>,
    ) -> Result<Value> {
        let caller = self.load_caller(scope, &[]).await?;
        let project_id = project_id.or_else(|| field(&caller.parent.as_ref()?.thread, "projectId"));
        let listed = tasks.list().await.map_err(|message| {
            failure(
                "orchestration_error",
                format!("Could not list scheduled tasks: {message}"),
            )
        })?;
        let summaries: Vec<Value> = listed
            .iter()
            .filter(|task| {
                project_id.is_none_or(|id| field(task, "projectId") == Some(id))
                    && task_id.is_none_or(|id| field(task, "id") == Some(id))
            })
            .map(summary)
            .collect();
        Ok(json!({ "tasks": summaries }))
    }

    /// `requireScheduledTaskWithinLimits`, over `scheduledTaskRunModes`.
    pub async fn require_scheduled_task_within_limits(
        &self,
        task: &Value,
        limits: ClientModes,
    ) -> Result<()> {
        let mut modes = vec![task.clone()];
        if let Some(thread_id) = field(task, "threadId") {
            let bound = self.threads.get_thread_shell(thread_id).await;
            let bound = bound.map_err(|error| orchestration_error(&error))?;
            modes.extend(bound.filter(|shell| unset(shell, "deletedAt")));
        }
        for modes in &modes {
            let modes = modes_of(modes).ok_or_else(|| {
                let id = text_of(task, "id");
                super::OrchestratorMcpError::Defect(format!(
                    "Scheduled task {id} has modes this server cannot read."
                ))
            })?;
            resolve_runtime_mode(limits.runtime_mode, Some(modes.runtime_mode), None)?;
            resolve_interaction_mode(limits.interaction_mode, Some(modes.interaction_mode))?;
        }
        Ok(())
    }

    /// `deleteScheduledTask`.
    pub async fn delete_scheduled_task(
        &self,
        tasks: &dyn ScheduledTasks,
        scope: &McpInvocationScope,
        task_id: &str,
    ) -> Result<Value> {
        let caller = self
            .load_caller(scope, &[ProjectionRecordField::Runs])
            .await?;
        // `loadScheduledTask`.
        let listed = tasks.list().await.map_err(|message| {
            failure(
                "orchestration_error",
                format!("Could not load scheduled task: {message}"),
            )
        })?;
        let existing = listed
            .iter()
            .find(|task| field(task, "id") == Some(task_id));
        let Some(existing) = existing else {
            return Err(failure(
                "task_not_found",
                format!("Scheduled task {task_id} was not found."),
            ));
        };
        self.require_scheduled_task_within_limits(existing, caller.limits)
            .await?;
        let project_id = text_of(existing, "projectId");
        self.assert_live_caller_for_other_project(scope, caller.parent.as_ref(), project_id)
            .await?;
        tasks.delete(task_id.to_owned()).await.map_err(|message| {
            failure(
                "orchestration_error",
                format!("Could not delete scheduled task: {message}"),
            )
        })?;
        Ok(json!({ "scheduledTaskId": task_id, "deleted": true }))
    }
}

#[cfg(test)]
#[path = "scheduled_tasks_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
