//! `cancelTask`.

use super::*;

/// `agentStopReason`.
fn agent_stop_reason(reason: Option<&str>) -> String {
    reason.map_or_else(
        || "Stopped by an agent".to_owned(),
        |reason| format!("Stopped by an agent: {reason}"),
    )
}

/// `assertStoppable`: the thread and every task under it, against the parent's modes.
fn assert_stoppable<'a, T: TaskThreads>(
    threads: &'a T,
    parent: &'a ThreadRecords,
    thread_id: String,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let shell = threads.shell(&thread_id).await?;
        if let Some(shell) = shell.filter(|shell| unset(shell, "deletedAt")) {
            let (Some(limits), Some(modes)) = (modes_of(&parent.thread), modes_of(&shell)) else {
                return Err(OrchestratorMcpError::Defect(format!(
                    "Thread {thread_id} has modes this server cannot read."
                )));
            };
            resolve_runtime_mode(limits.runtime_mode, Some(modes.runtime_mode), None)?;
            resolve_interaction_mode(limits.interaction_mode, Some(modes.interaction_mode))?;
        }
        for child in threads.child_thread_ids(&thread_id).await? {
            assert_stoppable(threads, parent, child).await?;
        }
        Ok(())
    })
}

async fn cancel_remotely<T: TaskThreads>(
    threads: &T,
    caller: &McpInvocationScope,
    input: TaskCancelInput,
) -> Result<Value> {
    let remote = threads.remote_delegation();
    let remote = remote.ok_or(OrchestratorMcpError::DeferredTool)?;
    let scope = require_thread_scope(caller, "task_cancel")?;
    let tasks = load_tasks(threads, &scope.thread.thread_id, &input.task_id).await?;
    let task = tasks.into_iter().find(|task| {
        field(task, "id") == Some(&input.task_id)
            && is_app_owned(task)
            && !unset(task, "remoteChild")
    });
    let Some(task) = task else {
        return Err(task_not_found(threads, scope, &input.task_id).await);
    };
    // Its stop there and its record here both happen, also when the caller goes away.
    let caller = caller.clone();
    outlive(async move {
        let scope = require_thread_scope(&caller, "task_cancel")?;
        Ok(remote.cancel(scope, &task, &input).await?)
    })
    .await
}

fn limit_runtime_mode(mode: RuntimeMode) -> limit::RuntimeMode {
    match mode {
        RuntimeMode::ApprovalRequired => limit::RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits => limit::RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto => limit::RuntimeMode::Auto,
        RuntimeMode::FullAccess => limit::RuntimeMode::FullAccess,
    }
}

pub(super) async fn cancel_task<T: TaskThreads>(
    threads: &T,
    caller: &McpInvocationScope,
    input: TaskCancelInput,
) -> Result<Value> {
    let scope = require_thread_scope(caller, "task_cancel")?;
    let status_only = Read {
        wait_timed_out: false,
        acknowledge_terminal: false,
        ..Read::acknowledging()
    };
    let current = read_task(threads, scope, &input.task_id, status_only).await?;
    let Some(child_thread_id) = field(&current, "childThreadId").map(str::to_owned) else {
        // The task runs in a linked environment: its thread there is stopped through the link.
        return cancel_remotely(threads, caller, input).await;
    };
    let thread_id = &scope.thread.thread_id;
    let key = request_key(input.client_request_id.as_deref());
    let parent = threads
        .records(thread_id, &[], ProjectionRecordFilter::default())
        .await?;
    // Cancelling stops the child and every task under it, each a write to a thread its user may
    // have raised above the parent's modes since it was delegated. All of them are checked before
    // anything is stopped.
    assert_stoppable(threads, &parent, child_thread_id.clone()).await?;
    let modes = modes_of(&parent.thread).ok_or_else(|| {
        OrchestratorMcpError::Defect(format!(
            "Thread {thread_id} has modes this server cannot read."
        ))
    })?;
    let parent_task = load_tasks(threads, thread_id, &input.task_id)
        .await?
        .into_iter()
        .find(|task| field(task, "id") == Some(&input.task_id) && is_app_owned(task));
    let cancel = Cancel {
        threads: threads.clone(),
        scope: caller.clone(),
        key,
        child_thread_id,
        current,
        parent_task,
        reason: agent_stop_reason(input.reason.as_deref()),
        task_id: input.task_id,
        limits: (
            limit_runtime_mode(modes.runtime_mode),
            match modes.interaction_mode {
                ProviderInteractionMode::Plan => limit::ProviderInteractionMode::Plan,
                ProviderInteractionMode::Default => limit::ProviderInteractionMode::Default,
            },
        ),
    };
    // Several writes: they all happen, also when the caller goes away.
    outlive(cancel.run()).await
}

/// The writes of `cancelTask`, and what was read for them.
struct Cancel<T> {
    threads: T,
    scope: McpInvocationScope,
    task_id: String,
    key: String,
    child_thread_id: String,
    current: Value,
    parent_task: Option<Value>,
    reason: String,
    limits: (limit::RuntimeMode, limit::ProviderInteractionMode),
}

impl<T: TaskThreads> Cancel<T> {
    fn command_id(&self, operation: &str) -> String {
        stable_command_id(&self.scope, &self.key, operation, None)
    }

    fn parent_thread_id(&self) -> &str {
        self.scope
            .thread
            .as_ref()
            .map_or("", |thread| thread.thread_id.as_str())
    }

    async fn dispose_delivery(&self) -> Result<()> {
        let disposed = self
            .parent_task
            .as_ref()
            .is_some_and(|task| delivery_state(task) == Some("disposed"));
        if disposed {
            return Ok(());
        }
        let command = json!({
            "type": "delegated_task.completion-delivery.dispose",
            "commandId": self.command_id("cancel-task-completion-delivery"),
            "parentThreadId": self.parent_thread_id(),
            "taskId": self.task_id,
        });
        let dispatched = self.threads.dispatch(command).await;
        dispatched.map(drop).map_err(|error| {
            failure(
                "orchestration_error",
                format!(
                    "Unable to dispose delegated task {} completion delivery: {}",
                    self.task_id,
                    dispatch_message(&error)
                ),
            )
        })
    }

    fn belongs_to_task(&self, run: &Value) -> bool {
        field(run, "delegatedTaskId") == Some(&self.task_id)
            || field(run, "id") == field(&self.current, "childRunId")
    }

    async fn stop_child(&self) -> Result<()> {
        let command = json!({
            "type": "thread.stop",
            "commandId": self.command_id("cancel-task"),
            "threadId": self.child_thread_id,
            "stopDelegatedTasks": false,
            "reason": self.reason,
        });
        let cancelled =
            self.threads
                .cancel_delegated_task(self.parent_thread_id(), &self.task_id, &command);
        cancelled.await.map_err(|error| {
            failure(
                "task_not_cancellable",
                format!(
                    "Unable to stop delegated task {}: {}",
                    self.task_id,
                    dispatch_message(&error.into())
                ),
            )
        })?;
        let fields = [Field::Runs];
        let filter = ProjectionRecordFilter::default();
        let stopped = self
            .threads
            .child_records(&self.child_thread_id, &fields, filter)
            .await?;
        for run in &stopped.runs {
            if run["status"] != "queued" || !self.belongs_to_task(run) {
                continue;
            }
            // Stop preserves the queue for Resume. Cancelling a task must also remove that
            // task's queued turn, including a previously held one.
            let run_id = text_of(run, "id");
            let command = json!({
                "type": "queued-run.cancel",
                "commandId": self.command_id(&format!("cancel-task-queued-run:{run_id}")),
                "threadId": self.child_thread_id,
                "runId": run_id,
            });
            let dispatched = self.threads.dispatch(command).await;
            dispatched.map_err(|error| thread_management_failure(&error))?;
        }
        Ok(())
    }

    /// Checked before; a user raising one of these threads meanwhile is caught again under that
    /// thread's lock, which leaves it running.
    async fn stop_within_limit(&self) -> Result<()> {
        let refused = Arc::new(Mutex::new(None));
        let value = limit::DispatchModeLimitValue {
            runtime_mode: self.limits.0,
            interaction_mode: self.limits.1,
            refused: Some(Arc::clone(&refused)),
        };
        let stopped = with_dispatch_mode_limit(value, self.stop_child()).await;
        let Err(OrchestratorMcpError::Failure(error)) = stopped else {
            return stopped;
        };
        let refusal = refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        Err(match refusal {
            None => OrchestratorMcpError::Failure(error),
            Some(refusal) => {
                let code = match refusal.mode {
                    limit::ExceededMode::Runtime => "runtime_mode_escalation_denied",
                    limit::ExceededMode::Interaction => "interaction_mode_escalation_denied",
                };
                failure(
                    code,
                    format!(
                        "Thread {} now runs in {}/{} mode, above this thread's; its user changed it while the task was being cancelled.",
                        refusal.thread_id,
                        refusal.runtime_mode.as_str(),
                        refusal.interaction_mode.as_str(),
                    ),
                )
            }
        })
    }

    /// A follow-up that lost its child run stays running on the parent, while its status here
    /// comes from the child's last run. Stop on the parent cancels that task.
    async fn cancel_orphan(&self) -> Result<bool> {
        let Some(task) = self.parent_task.as_ref().filter(|task| {
            !unset(task, "runId") && is_orchestration_v2_work_active(text_of(task, "status"))
        }) else {
            return Ok(false);
        };
        let command = json!({
            "type": "subagent.stop",
            "commandId": self.command_id("cancel-task-orphan"),
            "threadId": self.parent_thread_id(),
            "runId": task["runId"],
            "subagentId": task["id"],
        });
        let dispatched = self.threads.dispatch(command).await;
        dispatched.map_err(|error| thread_management_failure(&error))?;
        let filter = ProjectionRecordFilter {
            subagent_ids: Some(vec![self.task_id.clone()]),
            ..ProjectionRecordFilter::default()
        };
        let records = self
            .threads
            .child_records(self.parent_thread_id(), &[Field::Subagents], filter)
            .await?;
        Ok(records
            .subagents
            .iter()
            .any(|task| field(task, "id") == Some(&self.task_id) && task["status"] == "cancelled"))
    }

    fn answer(&self, status: &str) -> Value {
        json!({ "taskId": self.task_id, "status": status })
    }

    async fn run(self) -> Result<Value> {
        let status = text_of(&self.current, "status");
        if is_terminal_task_status(status) {
            // The child can still run work for another turn, so it is stopped either way.
            self.stop_within_limit().await?;
            let cancelled = self.cancel_orphan().await?;
            self.dispose_delivery().await?;
            return Ok(self.answer(if cancelled { "cancelled" } else { status }));
        }
        let fields = [Field::Runs];
        let filter = ProjectionRecordFilter::default();
        let child = self
            .threads
            .records(&self.child_thread_id, &fields, filter)
            .await?;
        if self.current["workState"] != "waiting_for_children"
            && latest_active_run(&child.runs).is_none()
            && !child
                .runs
                .iter()
                .any(|run| run["status"] == "queued" && self.belongs_to_task(run))
        {
            if self.cancel_orphan().await? {
                return Ok(self.answer("cancelled"));
            }
            return Err(failure(
                "task_not_cancellable",
                format!(
                    "Delegated task {} has no interruptible child run.",
                    self.task_id
                ),
            ));
        }
        self.stop_within_limit().await?;
        if let Err(error) = self.dispose_delivery().await {
            tracing::warn!(
                task_id = %self.task_id,
                ?error,
                "orchestrator-mcp.cancel-task.delivery-dispose-failed"
            );
        }
        Ok(self.answer("cancel_requested"))
    }
}
