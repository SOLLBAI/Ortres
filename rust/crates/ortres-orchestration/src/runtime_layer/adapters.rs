//! The services as the effects and the run finalization call them.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_store::checkpoint_context;
use ortres_store::control_reads::{ControlReadError, ProjectionStoreV2Error, ReadCause};
use ortres_store::shell_snapshot;
use ortres_store::thread_attachment_ids;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::effect_worker::{
    EffectAttachments, EffectNativeThreads, EffectThreadTitles, EffectThreads, EffectTurnStarts,
    FailStartingRunError, FailStartingRunInput, StartRunExit, StartRunInput, StartedAttempt,
    ThreadCallError, error_cause,
};
use crate::orchestrator::helpers::text;
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult, RenderAttachmentIds};
use crate::provider_adapter_registry::ProviderAdapterRegistryV2;
use crate::provider_turn_start_service::{
    self, ProviderTurnStartError, ProviderTurnStartExit, ProviderTurnStartInput,
    ProviderTurnStartServiceV2Shape,
};
use crate::run_execution_service::RunExecutionCause;
use crate::run_finalization_service::{
    CheckpointContext, CheckpointContextCheckpoint, CheckpointContextScope,
    RunFinalizationProjections, ThreadShell,
};
use crate::sql_client::SqlClient;
use crate::thread_management_inputs::{ThreadDispatch, ThreadRecordReads};
use crate::thread_management_service::{
    StopDelegatedTasksInput, ThreadManagementError, ThreadManagementFailure,
    ThreadManagementService,
};
use crate::thread_title_regeneration_service::{
    ThreadTitleRegenerationService, TitleRegenerationKind,
};

pub(super) struct Threads(pub(super) Arc<ThreadManagementService>);

fn orchestrator_failed(error: &OrchestratorError) -> ThreadCallError {
    let cause = error_cause(error);
    match error {
        OrchestratorError::RuntimeModeAboveCeiling { .. } => {
            ThreadCallError::RuntimeModeAboveCeiling(cause)
        }
        _ => ThreadCallError::Failed(cause),
    }
}

fn call_failed(error: ThreadManagementFailure) -> ThreadCallError {
    match error {
        ThreadManagementFailure::Management(ThreadManagementError::ProviderInstanceDisabled {
            project_id,
            instance_id,
        }) => ThreadCallError::ProviderInstanceDisabled {
            project_id,
            instance_id,
        },
        ThreadManagementFailure::Orchestrator(error) => orchestrator_failed(&error),
        error => ThreadCallError::Failed(error_cause(&error)),
    }
}

impl EffectThreads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadCallError>> {
        Box::pin(async move {
            let records = self.0.get_thread_records(thread_id, fields, filter).await;
            records.map_err(|error| orchestrator_failed(&error))
        })
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadCallError>> {
        Box::pin(async move {
            let dispatched = self.0.dispatch(&command).await;
            dispatched.map(|_| ()).map_err(call_failed)
        })
    }

    fn recover_delegated_task<'a>(
        &'a self,
        thread_id: &'a str,
        source_run_id: Option<&'a str>,
        completed_run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>> {
        Box::pin(async move {
            (self.0)
                .recover_delegated_task(thread_id, source_run_id, completed_run_id)
                .await
                .map_err(|error| orchestrator_failed(&error))
        })
    }

    fn stop_delegated_tasks<'a>(
        &'a self,
        thread_id: &'a str,
        command_id: &'a str,
        reason: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>> {
        Box::pin(async move {
            let input = StopDelegatedTasksInput {
                remote_dispatch: None,
                thread_id,
                command_id,
                reason,
            };
            (self.0.stop_delegated_tasks(input).await).map_err(call_failed)
        })
    }
}

impl ThreadRecordReads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        ThreadRecordReads::get_thread_records(&**self.0, thread_id, fields, filter)
    }
}

impl ThreadDispatch for Threads {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        ThreadDispatch::dispatch(&**self.0, command)
    }
}

pub(super) struct TurnStarts(pub(super) Arc<dyn ProviderTurnStartServiceV2Shape>);

/// Only an error that names both can say which attempt it was for.
fn started_attempt(error: &ProviderTurnStartError) -> Option<StartedAttempt> {
    Some(StartedAttempt {
        attempt_id: error.attempt_id.clone()?,
        root_node_id: error.root_node_id.clone()?,
    })
}

impl EffectTurnStarts for TurnStarts {
    fn start(&self, input: StartRunInput) -> BoxFuture<'_, Result<(), StartRunExit>> {
        let input = ProviderTurnStartInput {
            thread_id: input.thread_id,
            run_id: input.run_id,
            will_retry: input.will_retry,
        };
        Box::pin(async move {
            self.0.start(input).await.map_err(|exit| match exit {
                ProviderTurnStartExit::Interrupted => StartRunExit::Interrupted,
                ProviderTurnStartExit::Failed(error) => StartRunExit::Failed {
                    attempt: started_attempt(&error),
                    cause: error.into(),
                },
            })
        })
    }

    fn fail_starting_run(
        &self,
        input: FailStartingRunInput,
    ) -> BoxFuture<'_, Result<(), FailStartingRunError>> {
        let input = provider_turn_start_service::FailStartingRunInput {
            thread_id: input.thread_id,
            run_id: input.run_id,
            attempt_id: input.attempt.attempt_id,
            root_node_id: input.attempt.root_node_id,
        };
        Box::pin(async move {
            use provider_turn_start_service::FailStartingRunError as Error;
            let settled = self.0.fail_starting_run(input).await;
            settled.map_err(|error| match error {
                Error::RunStateMissing(error) => {
                    FailStartingRunError::RunStateMissing(error_cause(&error))
                }
                Error::Start(error) => FailStartingRunError::Failed(error.into()),
            })
        })
    }
}

pub(super) struct NativeThreads(pub(super) Arc<dyn ProviderAdapterRegistryV2>);

impl EffectNativeThreads for NativeThreads {
    fn delete_native_thread<'a>(
        &'a self,
        provider_instance_id: &'a str,
        native_thread_id: &'a str,
    ) -> BoxFuture<'a, Result<(), RunExecutionCause>> {
        Box::pin(async move {
            let adapter = self.0.get(provider_instance_id).await;
            let adapter = adapter.map_err(|error| error_cause(&error))?;
            match adapter.delete_native_thread(native_thread_id.to_owned()) {
                Some(deletion) => Ok(deletion.await?),
                None => Ok(()),
            }
        })
    }
}

pub(super) struct Attachments {
    pub(super) sql: SqlClient,
    pub(super) render_attachment_ids: RenderAttachmentIds,
}

impl EffectAttachments for Attachments {
    fn get_thread_attachment_ids<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, RunExecutionCause>> {
        Box::pin(async move {
            let render = &self.render_attachment_ids;
            let ids = self.sql.read(|connection| {
                thread_attachment_ids::get_thread_attachment_ids(
                    connection,
                    thread_id,
                    true,
                    &|thread_id, items| render(thread_id, items),
                )
            });
            ids.await.ok_or_else(|| error_cause(&unreadable(thread_id)))
        })
    }
}

pub(super) struct ThreadTitles(pub(super) ThreadTitleRegenerationService);

impl EffectThreadTitles for ThreadTitles {
    fn execute<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
        kind: &'a Value,
    ) -> BoxFuture<'a, Result<(), RunExecutionCause>> {
        Box::pin(async move {
            let kind = match (text(kind, "type"), text(kind, "messageId")) {
                (Some("initial"), Some(message_id)) => TitleRegenerationKind::Initial {
                    message_id: message_id.to_owned(),
                },
                (Some("regenerate"), _) => TitleRegenerationKind::Regenerate,
                _ => {
                    let message = "The thread title effect has an unknown kind.";
                    return Err(RunExecutionCause(Value::String(message.to_owned())));
                }
            };
            let executed = self.0.execute(thread_id, request_id, &kind).await;
            executed.map_err(|error| error_cause(&error))
        })
    }
}

fn unreadable(thread_id: &str) -> ControlReadError {
    ControlReadError::read(thread_id, ReadCause::HandBack)
}

impl RunFinalizationProjections for SqlClient {
    fn get_checkpoint_context<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<CheckpointContext, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let context = self
                .read(|connection| {
                    checkpoint_context::get_checkpoint_context(connection, thread_id)
                })
                .await?;
            Ok(CheckpointContext {
                checkpoint_scopes: (context.checkpoint_scopes.into_iter())
                    .map(|scope| CheckpointContextScope {
                        id: scope.id,
                        cwd: scope.cwd,
                        repository_path: scope.repository_path,
                    })
                    .collect(),
                checkpoints: (context.checkpoints.into_iter())
                    .map(|checkpoint| CheckpointContextCheckpoint {
                        scope_id: checkpoint.scope_id,
                        run_id: checkpoint.run_id,
                    })
                    .collect(),
            })
        })
    }

    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<ThreadShell>, ProjectionStoreV2Error>> {
        Box::pin(async move {
            let shell = self
                .read(|connection| shell_snapshot::get_thread_shell_by_value(connection, thread_id))
                .await
                .ok_or_else(|| unreadable(thread_id))?;
            let Some(shell) = shell else { return Ok(None) };
            let field = |name| text(&shell, name).map(str::to_owned);
            Ok(Some(ThreadShell {
                project_id: field("projectId").ok_or_else(|| unreadable(thread_id))?,
                branch: field("branch"),
                active_run_id: field("activeRunId"),
            }))
        })
    }
}
