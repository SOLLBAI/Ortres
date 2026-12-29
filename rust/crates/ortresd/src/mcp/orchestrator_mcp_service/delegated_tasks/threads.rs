//! What the task tools ask of the service, and the service as that.

use super::super::access::is_live_caller_shell;
use super::*;

/// What the task tools ask of the service, so that a test can answer in its place.
pub(super) trait TaskThreads: Clone + Send + Sync + 'static {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords>>;
    /// `getThreadRecords`, failing as `threadManagementFailure`.
    fn child_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords>>;
    fn caller_records<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<ThreadRecords>>;
    fn background_run<'a>(
        &'a self,
        scope: &'a McpInvocationScope,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>>>;
    fn shell<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<Option<Value>>>;
    fn child_thread_ids<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<Vec<String>>>;
    fn result_pending<'a>(
        &'a self,
        child_thread_id: &'a str,
        task_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool>>;
    fn event_sequence<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<f64, String>>;
    fn events(&self, input: StreamInput) -> BoxStream<'static, std::result::Result<Value, String>>;
    fn has_receipt<'a>(&'a self, command_id: &'a str) -> BoxFuture<'a, bool>;
    /// Runs to its end even when the caller goes away.
    fn dispatch(
        &self,
        command: Value,
    ) -> BoxFuture<
        'static,
        std::result::Result<OrchestratorV2DispatchResult, ThreadManagementFailure>,
    >;
    /// `cancelDelegatedTask`, stopping what the child delegated.
    fn cancel_delegated_task<'a>(
        &'a self,
        parent_thread_id: &'a str,
        task_id: &'a str,
        command: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<(), OrchestratorError>>;
    fn providers(&self) -> BoxFuture<'_, Vec<Value>>;
    fn parent_cwd<'a>(&'a self, parent: &'a ThreadRecords) -> BoxFuture<'a, Option<String>>;
    fn resolve<'a>(
        &'a self,
        input: ResolveTarget<'a>,
        cwd: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ResolvedTarget>>;
    fn project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Result<Project>>;
}

impl TaskThreads for OrchestratorMcpService {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords>> {
        Box::pin(self.load_thread_records(thread_id, fields, filter))
    }

    fn child_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [Field],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords>> {
        Box::pin(async move {
            let records = self.threads.get_thread_records(thread_id, fields, filter);
            records
                .await
                .map_err(|error| thread_management_failure(&error.into()))
        })
    }

    fn caller_records<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<ThreadRecords>> {
        Box::pin(self.load_caller_records(thread_id, &[Field::Runs]))
    }

    fn background_run<'a>(
        &'a self,
        scope: &'a McpInvocationScope,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(self.background_subagent_run(scope, thread_id))
    }

    fn shell<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<Option<Value>>> {
        Box::pin(async move {
            let shell = self.threads.get_thread_shell(thread_id).await;
            shell.map_err(|error| thread_management_failure(&error.into()))
        })
    }

    fn child_thread_ids<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
        Box::pin(async move {
            let ids = self
                .threads
                .list_app_owned_child_thread_ids(thread_id)
                .await;
            ids.map_err(|error| thread_management_failure(&error.into()))
        })
    }

    fn result_pending<'a>(
        &'a self,
        child_thread_id: &'a str,
        task_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let pending = self
                .threads
                .delegated_task_result_pending(child_thread_id, task_id);
            pending
                .await
                .map_err(|error| thread_management_failure(&error.into()))
        })
    }

    fn event_sequence<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<f64, String>> {
        Box::pin(async move {
            let sequence = self.threads.get_thread_event_sequence(thread_id).await;
            sequence.map_err(|error| error.to_string())
        })
    }

    fn events(&self, input: StreamInput) -> BoxStream<'static, std::result::Result<Value, String>> {
        let events = self.threads.stream_stored_events_from(input);
        events
            .map(|event| match event {
                Ok(event) => Ok((*event).clone()),
                Err(error) => Err(error.to_string()),
            })
            .boxed()
    }

    fn has_receipt<'a>(&'a self, command_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(self.threads.has_receipt(command_id))
    }

    fn dispatch(
        &self,
        command: Value,
    ) -> BoxFuture<
        'static,
        std::result::Result<OrchestratorV2DispatchResult, ThreadManagementFailure>,
    > {
        let threads = Arc::clone(&self.threads);
        Box::pin(outlive(async move { threads.dispatch(&command).await }))
    }

    fn cancel_delegated_task<'a>(
        &'a self,
        parent_thread_id: &'a str,
        task_id: &'a str,
        command: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<(), OrchestratorError>> {
        let threads = Arc::clone(&self.threads);
        let child = text_of(command, "threadId").to_owned();
        let command_id = text_of(command, "commandId").to_owned();
        let reason = field(command, "reason").map(str::to_owned);
        Box::pin(async move {
            let input = ortres_orchestration::orchestrator::CancelDelegatedTaskInput {
                parent_thread_id,
                task_id,
                command,
                stop_descendants: Box::new(move |remote_dispatch| {
                    Box::pin(async move {
                        let input = StopDelegatedTasksInput {
                            remote_dispatch: Some(&remote_dispatch),
                            thread_id: &child,
                            command_id: &command_id,
                            reason: reason.as_deref(),
                        };
                        let stopped = threads.stop_delegated_tasks(input).await;
                        stopped.map_err(|error| match error {
                            ThreadManagementFailure::Orchestrator(error) => error,
                            other => OrchestratorError::Dispatch {
                                command_id: command_id.clone(),
                                command_type: "thread.stop".to_owned(),
                                cause: Some(other.to_string().into()),
                            },
                        })
                    })
                }),
            };
            self.threads.cancel_delegated_task(input).await
        })
    }

    fn providers(&self) -> BoxFuture<'_, Vec<Value>> {
        self.providers.get_providers()
    }

    fn parent_cwd<'a>(&'a self, parent: &'a ThreadRecords) -> BoxFuture<'a, Option<String>> {
        Box::pin(self.parent_workspace_cwd(parent))
    }

    fn resolve<'a>(
        &'a self,
        input: ResolveTarget<'a>,
        cwd: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ResolvedTarget>> {
        Box::pin(self.resolve_target_rechecking(input, cwd, true))
    }

    fn project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Result<Project>> {
        Box::pin(self.require_project(project_id))
    }
}

/// Lets `work` finish when the caller goes away. It keeps the caller's `DispatchModeLimit`, which
/// a task does not inherit.
pub(super) fn outlive<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> impl Future<Output = T> + Send {
    let limit = dispatch_mode_limit();
    let task = async move {
        match limit {
            Some(limit) => with_dispatch_mode_limit(limit, work).await,
            None => work.await,
        }
    };
    async move {
        match tokio::spawn(task).await {
            Ok(value) => value,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // The runtime is stopping, and takes this caller with it.
                Err(_) => std::future::pending().await,
            },
        }
    }
}

impl OrchestratorMcpService {
    /// `McpToolAccess.actsAsCaller`. Stand-in until Rust has `McpToolAccess`.
    pub async fn acts_as_caller(&self, scope: &McpInvocationScope) -> Result<()> {
        let caller = require_thread_scope(scope, "This tool")?;
        if scope
            .client
            .as_ref()
            .is_some_and(|client| client.access.as_str() == "read-only")
        {
            return Err(failure(
                "capability_denied",
                "This tool changes the environment, and this MCP client was approved for read-only access.",
            ));
        }
        let shell = self
            .threads
            .get_thread_shell(&caller.thread.thread_id)
            .await;
        let shell = shell.map_err(|_| {
            failure(
                "orchestration_error",
                "The operation could not be completed.",
            )
        })?;
        let Some(shell) = shell.filter(|shell| unset(shell, "deletedAt")) else {
            return Err(failure(
                "thread_not_found",
                "The calling thread was not found.",
            ));
        };
        let instance = caller.thread.provider_instance_id.as_str();
        if !is_live_caller_shell(Some(&shell), Some(instance)) {
            return Err(failure(
                "parent_not_active",
                "The calling provider no longer owns an active thread run.",
            ));
        }
        Ok(())
    }
}
