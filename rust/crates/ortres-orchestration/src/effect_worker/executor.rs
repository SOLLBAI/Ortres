//! `layerExecutor` of `EffectWorker.ts`: what each kind of effect does.
//!
//! An interrupted execution is a dropped future, so nothing here reports or settles one.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_provider::provider_adapter_input::ProviderApprovalDecision;
use ortres_provider::provider_options::ModelSelection;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::inputs::{
    EffectAttachments, EffectNativeThreads, EffectRollbacks, EffectRunFinalization,
    EffectThreadTitles, EffectThreads, EffectTurnStarts, FailStartingRunError,
    FailStartingRunInput, RollbackFailure, StartRunExit, StartRunInput, ThreadCallError,
    error_cause,
};
use super::{EffectExecutionError, EffectExecutor, panic_text};
use crate::checkpoint_capture_service::CaptureExecuteInput;
use crate::checkpoint_rollback_service::service::{RollbackCause, rollback_failure_client_message};
use crate::checkpoint_rollback_service::{ROLLBACK_FAILED_MESSAGE, RollbackInput};
use crate::effect_outbox::{OrchestrationEffectRequestV2 as Request, OrchestrationEffectV2};
use crate::orchestrator::closure::{optional, required, strings};
use crate::orchestrator::helpers::{find, spread, text};
use crate::provider_adapter_registry::ProviderAdapterRegistryV2;
use crate::provider_session_manager::{DetachProviderSessionInput, ProviderSessionManagerV2Shape};
use crate::provider_turn_control_service::{
    ApplyModelSelectionInput, ApplyThreadTitleInput, InterruptAndAwaitTerminalInput,
    InterruptSubagent, ProviderTurnApplyError, ProviderTurnControlServiceV2Shape,
    ProviderTurnInterruptInput, ProviderTurnSteerInput,
};
use crate::resource_cleanup_service::{ResourceCleanupError, ResourceCleanupService};
use crate::restart_background_note::BackgroundWorkLossCause;
use crate::restart_continuation::{
    ContinueRestartedRunInput, RestartContinuationServices, continue_restarted_run,
};
use crate::run_execution_service::{RunExecutionCause, RunExecutionServerSettings};
use crate::runtime_request_service::{
    RuntimeRequestRespondInput, RuntimeRequestResponseExecutionError, RuntimeRequestServiceV2Shape,
};
use crate::sql_client::Clock;

type Executed = Result<(), EffectExecutionError>;

/// What the layer is built from.
pub struct EffectExecutorServices {
    pub threads: Arc<dyn EffectThreads>,
    pub settings: Arc<dyn RunExecutionServerSettings>,
    pub provider_adapters: Arc<dyn ProviderAdapterRegistryV2>,
    pub native_threads: Arc<dyn EffectNativeThreads>,
    pub provider_sessions: Arc<dyn ProviderSessionManagerV2Shape>,
    pub provider_turn_control: Arc<dyn ProviderTurnControlServiceV2Shape>,
    pub provider_turn_start: Arc<dyn EffectTurnStarts>,
    pub runtime_requests: Arc<dyn RuntimeRequestServiceV2Shape>,
    pub checkpoint_rollback: Arc<dyn EffectRollbacks>,
    pub run_finalization: Arc<dyn EffectRunFinalization>,
    pub resource_cleanup: ResourceCleanupService,
    pub attachments: Arc<dyn EffectAttachments>,
    pub thread_titles: Arc<dyn EffectThreadTitles>,
    pub now: Clock,
}

/// `OrchestrationEffectExecutorV2`.
pub struct OrchestrationEffectExecutorV2 {
    services: EffectExecutorServices,
}

/// `layerExecutor`.
pub fn layer_executor(services: EffectExecutorServices) -> OrchestrationEffectExecutorV2 {
    OrchestrationEffectExecutorV2 { services }
}

/// `new OrchestrationEffectExecutionError({ effectId, effectType, cause })`. The effect's row has
/// the id and the type; the text is the messages down the cause.
fn failed(cause: impl Into<RunExecutionCause>) -> EffectExecutionError {
    EffectExecutionError::Retry(cause.into().to_string())
}

fn apply_failed(error: ProviderTurnApplyError) -> EffectExecutionError {
    match error {
        ProviderTurnApplyError::Projection(error) => failed(error_cause(&error)),
        ProviderTurnApplyError::Session(error) => failed(error),
        ProviderTurnApplyError::Adapter(error) => failed(error),
    }
}

fn respond_failed(error: RuntimeRequestResponseExecutionError) -> EffectExecutionError {
    let message = error.to_string();
    failed(caused(message, error.cause))
}

fn rollback_failed(error: RollbackFailure) -> EffectExecutionError {
    let message = error.message();
    let cause = error.cause.map(|cause| match cause {
        RollbackCause::Restore(cause) | RollbackCause::Service(cause) => cause,
        RollbackCause::Session(error) => error.into(),
        RollbackCause::Adapter(error) => error.into(),
        RollbackCause::Write(error) => error.into(),
        cause => error_cause(&cause),
    });
    failed(caused(message, cause))
}

fn cleanup_failed(error: ResourceCleanupError) -> EffectExecutionError {
    let message = error.to_string();
    failed(caused(message, Some(RunExecutionCause(error.cause))))
}

fn caused(message: String, cause: Option<RunExecutionCause>) -> RunExecutionCause {
    let mut fields = json!({ "message": message });
    if let Some(RunExecutionCause(cause)) = cause {
        fields["cause"] = cause;
    }
    RunExecutionCause(fields)
}

/// A field of a request in its own type.
fn decoded<T: DeserializeOwned>(value: &Value) -> Result<T, EffectExecutionError> {
    serde_json::from_value(value.clone()).map_err(|error| failed(error_cause(&error)))
}

fn model_selection(value: Option<&Value>) -> Result<Option<ModelSelection>, EffectExecutionError> {
    value.map(decoded).transpose()
}

/// `Effect.exit` for what may also die: the error, or the text of a defect.
async fn exit_of<T, E>(work: impl Future<Output = Result<T, E>>) -> Result<T, Result<E, String>> {
    match AssertUnwindSafe(work).catch_unwind().await {
        Ok(result) => result.map_err(Ok),
        Err(panic) => Err(Err(panic_text(panic.as_ref()))),
    }
}

fn exit_error<E>(
    failure: Result<E, String>,
    error: impl FnOnce(E) -> EffectExecutionError,
) -> EffectExecutionError {
    failure.map_or_else(EffectExecutionError::Retry, error)
}

impl EffectExecutor for OrchestrationEffectExecutorV2 {
    fn execute(&self, effect: OrchestrationEffectV2, will_retry: bool) -> BoxFuture<'_, Executed> {
        Box::pin(async move { self.run(&effect, will_retry).await })
    }
}

impl OrchestrationEffectExecutorV2 {
    async fn run(&self, effect: &OrchestrationEffectV2, will_retry: bool) -> Executed {
        let services = &self.services;
        let thread_id = &effect.thread_id;
        match &effect.request {
            Request::ProviderRuntimeContinue {
                source_run_id,
                process_loss_count,
                cause,
            } => {
                let input = ContinueRestartedRunInput {
                    thread_id,
                    source_run_id,
                    process_loss_count: *process_loss_count,
                    cause: cause.as_deref().map(loss_cause),
                };
                self.continue_run(input, will_retry).await
            }
            Request::ProviderThreadDeleteNative {
                provider_instance_id,
                native_thread_id,
            } => {
                (services.provider_adapters.get(provider_instance_id).await)
                    .map_err(|error| failed(error_cause(&error)))?;
                (services.native_threads)
                    .delete_native_thread(provider_instance_id, native_thread_id)
                    .await
                    .map_err(failed)
            }
            Request::ProviderSessionDetach {
                provider_session_id,
                detail,
                revoke_mcp_credential,
            } => {
                let input = DetachProviderSessionInput {
                    provider_session_id: provider_session_id.clone(),
                    thread_id: thread_id.clone(),
                    detail: detail.clone(),
                    revoke_mcp_credential: *revoke_mcp_credential,
                };
                self.detach(input).await
            }
            Request::ProviderSessionApplyModelSelection {
                provider_session_id,
                provider_thread_id,
                model_selection,
            } => (services.provider_turn_control)
                .apply_model_selection(ApplyModelSelectionInput {
                    thread_id: thread_id.clone(),
                    provider_session_id: provider_session_id.clone(),
                    provider_thread_id: provider_thread_id.clone(),
                    model_selection: decoded(model_selection)?,
                })
                .await
                .map_err(apply_failed),
            Request::ProviderSessionApplyThreadTitle { title } => (services.provider_turn_control)
                .apply_thread_title(ApplyThreadTitleInput {
                    thread_id: thread_id.clone(),
                    title: title.clone(),
                })
                .await
                .map_err(apply_failed),
            Request::ProviderTurnStart { run_id } => {
                self.start_run(effect, run_id, will_retry).await
            }
            Request::ProviderTurnInterrupt { .. } => self.interrupt(effect).await,
            Request::ProviderTurnSteer { .. } => self.steer(effect).await,
            Request::ProviderTurnRestart { .. } => self.restart(effect, will_retry).await,
            Request::RuntimeRequestRespond { .. } => self.respond(effect, will_retry).await,
            Request::ProviderThreadRollback { .. } => self.rollback(effect, will_retry).await,
            Request::CheckpointCapture { run_id, scope_id } => {
                (services.run_finalization)
                    .finalize(CaptureExecuteInput {
                        thread_id: thread_id.clone(),
                        run_id: run_id.clone(),
                        scope_id: scope_id.clone(),
                    })
                    .await
                    .map_err(|error| failed(error_cause(&error)))?;
                // Completion bookkeeping must survive a missed live run update, including capture
                // retries.
                (services.threads)
                    .recover_delegated_task(thread_id, None, Some(run_id))
                    .await
                    .map_err(failed)
            }
            Request::ScheduledTasksCleanup => (services.resource_cleanup)
                .cleanup_scheduled_tasks(thread_id)
                .await
                .map_err(cleanup_failed),
            // Archive and delete queue this one per-thread teardown, so it also releases the
            // thread's device claims; the devices stay booted for other threads.
            Request::TerminalCleanup => {
                let terminals = services.resource_cleanup.cleanup_terminals(thread_id).await;
                let devices = services.resource_cleanup.cleanup_devices(thread_id).await;
                terminals.and(devices).map_err(cleanup_failed)
            }
            Request::PreviewCleanup => (services.resource_cleanup)
                .cleanup_previews(thread_id)
                .await
                .map_err(cleanup_failed),
            Request::AttachmentCleanup {
                attachment_ids,
                skip_referenced,
            } => {
                let mut attachment_ids = attachment_ids.clone();
                // Another message or answer may share the file, or a stale queued edit may restore
                // it.
                if *skip_referenced == Some(true) {
                    let referenced = (services.attachments)
                        .get_thread_attachment_ids(thread_id)
                        .await
                        .map_err(failed)?;
                    attachment_ids.retain(|id| !referenced.contains(id));
                }
                (services.resource_cleanup)
                    .cleanup_attachments(&attachment_ids)
                    .await
                    .map_err(cleanup_failed)
            }
            Request::ThreadTitleGenerate { kind } => (services.thread_titles)
                .execute(thread_id, &effect.command_id, kind)
                .await
                .map_err(failed),
            Request::DelegatedTasksStop { reason } => (services.threads)
                .stop_delegated_tasks(thread_id, &effect.command_id, reason.as_deref())
                .await
                .map_err(failed),
        }
    }

    async fn dispatch(&self, command: Value) -> Executed {
        let dispatched = self.services.threads.dispatch(command).await;
        dispatched.map_err(failed)
    }

    async fn detach(&self, input: DetachProviderSessionInput) -> Executed {
        let detached = self.services.provider_sessions.detach(input).await;
        detached.map_err(failed)
    }

    async fn continue_run(
        &self,
        input: ContinueRestartedRunInput<'_>,
        will_retry: bool,
    ) -> Executed {
        let services = &self.services;
        let continuation = RestartContinuationServices {
            threads: services.threads.as_ref(),
            settings: services.settings.as_ref(),
            now: &services.now,
        };
        let Err(error) = continue_restarted_run(continuation, input).await else {
            return Ok(());
        };
        if !will_retry {
            // The parent of a delegated child waits for a result that no continuation will bring.
            (services.threads)
                .recover_delegated_task(input.thread_id, Some(input.source_run_id), None)
                .await
                .map_err(failed)?;
        }
        Err(failed(error))
    }

    /// `startRun`. After the last attempt the run ends as failed, so it does not hang as starting.
    async fn start_run(
        &self,
        effect: &OrchestrationEffectV2,
        run_id: &str,
        will_retry: bool,
    ) -> Executed {
        let starts = &self.services.provider_turn_start;
        let input = StartRunInput {
            thread_id: effect.thread_id.clone(),
            run_id: run_id.to_owned(),
            will_retry,
        };
        let (cause, attempt) = match starts.start(input).await {
            Ok(()) => return Ok(()),
            Err(StartRunExit::Interrupted) => {
                return Err(EffectExecutionError::Retry(
                    "All fibers interrupted without error.".to_owned(),
                ));
            }
            Err(StartRunExit::Failed { cause, attempt }) => (cause, attempt),
        };
        if will_retry {
            return Err(failed(cause));
        }
        tracing::warn!(
            effect_id = effect.id,
            effect_type = effect.request.type_name(),
            run_id,
            %cause,
            "Last run start attempt failed"
        );
        // A failed read cannot identify the attempt. Keep retry ownership rather than settling
        // whichever attempt happens to be current.
        let Some(attempt) = attempt else {
            return Err(failed(cause));
        };
        let input = FailStartingRunInput {
            thread_id: effect.thread_id.clone(),
            run_id: run_id.to_owned(),
            attempt,
        };
        starts
            .fail_starting_run(input)
            .await
            .map_err(|error| match error {
                FailStartingRunError::RunStateMissing(cause) => {
                    EffectExecutionError::RunStateMissing(cause.to_string())
                }
                FailStartingRunError::Failed(cause) => failed(cause),
            })
    }

    async fn interrupt(&self, effect: &OrchestrationEffectV2) -> Executed {
        let Request::ProviderTurnInterrupt {
            provider_session_id,
            provider_thread_id,
            provider_turn_id,
            subagent,
        } = &effect.request
        else {
            return Ok(());
        };
        let interrupted = (self.services.provider_turn_control)
            .interrupt(ProviderTurnInterruptInput {
                subagent: subagent.as_ref().map(|subagent| InterruptSubagent {
                    id: required(subagent, "id").to_owned(),
                    native_task_id: required(subagent, "nativeTaskId").to_owned(),
                    requested_at: Some(effect.created_at.clone()),
                }),
                thread_id: effect.thread_id.clone(),
                provider_session_id: provider_session_id.clone(),
                provider_thread_id: provider_thread_id.clone(),
                provider_turn_id: provider_turn_id.clone(),
            })
            .await;
        let of_turn = json!({
            "threadId": effect.thread_id,
            "providerThreadId": provider_thread_id,
            "providerTurnId": provider_turn_id,
        });
        let outcome = match interrupted {
            Ok(outcome) => outcome,
            Err(error) if subagent.is_some() => {
                let cause = error.to_cause();
                tracing::warn!(
                    effect_id = effect.id,
                    %cause,
                    "orchestration-v2.subagent-stop-failed"
                );
                return Err(failed(cause));
            }
            // Settling here would end the run while the agent may still be running; the user
            // decides with Force stop instead.
            Err(error) if error.unresponsive == Some(true) => {
                let unresponsive = json!({
                    "type": "thread.interrupt.unresponsive",
                    "commandId": format!("{}:unresponsive", effect.id),
                });
                return self.dispatch(spread(&unresponsive, of_turn)).await;
            }
            Err(error) => {
                let cause = error.to_cause();
                if !super::already_stopped(&effect.request, &cause.to_string()) {
                    return Err(failed(cause));
                }
                None
            }
        };
        let stopped = match (subagent, outcome) {
            (None, _) => json!({}),
            (Some(_), None) => return Ok(()),
            (Some(subagent), Some(outcome)) => json!({
                "subagent": {
                    "id": subagent["id"],
                    "stoppedAt": effect.created_at,
                    "outcome": outcome,
                },
            }),
        };
        let settle = json!({
            "type": "thread.background-work.settle",
            "commandId": format!("{}:background-work-settled", effect.id),
        });
        self.dispatch(spread(&spread(&settle, stopped), of_turn))
            .await
    }

    async fn steer(&self, effect: &OrchestrationEffectV2) -> Executed {
        let Request::ProviderTurnSteer {
            provider_session_id,
            provider_thread_id,
            provider_turn_id,
            message_id,
            model_selection: selection,
            steer_follow_up_after_run_ordinal,
        } = &effect.request
        else {
            return Ok(());
        };
        let steered = (self.services.provider_turn_control)
            .steer(ProviderTurnSteerInput {
                thread_id: effect.thread_id.clone(),
                provider_session_id: provider_session_id.clone(),
                provider_thread_id: provider_thread_id.clone(),
                provider_turn_id: provider_turn_id.clone(),
                message_id: message_id.clone(),
                model_selection: model_selection(selection.as_ref())?,
            })
            .await;
        let error = match steered {
            Ok(()) => return self.accept_delivery(effect, message_id).await,
            Err(error) => error,
        };
        let steer_declined = error.steer_declined == Some(true);
        if error.turn_completed != Some(true) && !steer_declined {
            return Err(failed(error.to_cause()));
        }
        let projection = self.message_and_runs(effect, message_id).await?;
        let message = find(&projection.messages, Some(message_id));
        let run = message.and_then(|message| find(&projection.runs, text(message, "runId")));
        let (Some(message), Some(run)) = (message, run) else {
            return Err(failed(error.to_cause()));
        };
        let carries = |key: &str| message.get(key).is_some();
        // Notifications must be queued messages.
        let queued = carries("delegatedCompletion") || carries("notification") || steer_declined;
        let selection = match selection {
            Some(selection) if steer_declined => Some(selection.clone()),
            _ => carries("delegatedCompletion").then(|| run["modelSelection"].clone()),
        };
        // Reuse message ids and receipts so retries cannot duplicate messages or follow-ups.
        let mut command = json!({
            "type": "message.dispatch",
            "commandId": format!("command:steer-follow-up:{}", effect.id),
            "threadId": effect.thread_id,
            "messageId": message["id"],
            "text": message["text"],
            "attachments": message["attachments"],
            "dispatchMode": {
                "type": if queued { "queue_after_active" } else { "start_immediately" },
            },
            "createdBy": message["createdBy"],
            "creationSource": message["creationSource"],
        });
        let context = message.get("context").filter(|context| !context.is_null());
        for fields in [
            optional(
                "steerFollowUpOfRunId",
                steer_declined.then(|| run["id"].clone()),
            ),
            optional(
                "steerFollowUpAfterRunOrdinal",
                *steer_follow_up_after_run_ordinal,
            ),
            optional("context", context.cloned()),
            optional("modelSelection", selection),
        ] {
            command = spread(&command, fields);
        }
        for key in [
            "delegatedCompletion",
            "notification",
            "scheduledTaskId",
            "senderThreadId",
            "linkedSender",
        ] {
            command = spread(&command, optional(key, message.get(key).cloned()));
        }
        match self.services.threads.dispatch(command).await {
            // A disabled instance cannot retry this completed turn; its result stands.
            Err(ThreadCallError::ProviderInstanceDisabled {
                project_id,
                instance_id,
            }) => {
                tracing::info!(
                    thread_id = effect.thread_id,
                    message_id,
                    project_id,
                    instance_id,
                    "orchestration-v2.effect-worker.steer-follow-up-disabled"
                );
                Ok(())
            }
            dispatched => dispatched.map_err(failed),
        }
    }

    /// Tells the mailbox that the provider took a steered notification.
    async fn accept_delivery(&self, effect: &OrchestrationEffectV2, message_id: &str) -> Executed {
        let projection = self.message_and_runs(effect, message_id).await?;
        let is_delivery = find(&projection.messages, Some(message_id))
            .is_some_and(|message| message.get("delegatedCompletion").is_some());
        if !is_delivery {
            return Ok(());
        }
        self.dispatch(json!({
            "type": "notification.delivery.accept",
            "commandId": format!("command:mailbox-accepted:{}", effect.id),
            "threadId": effect.thread_id,
            "messageId": message_id,
        }))
        .await
    }

    async fn message_and_runs(
        &self,
        effect: &OrchestrationEffectV2,
        message_id: &str,
    ) -> Result<ThreadRecords, EffectExecutionError> {
        (self.services.threads)
            .get_thread_records(
                &effect.thread_id,
                &[ProjectionRecordField::Messages, ProjectionRecordField::Runs],
                ProjectionRecordFilter {
                    message_ids: strings(&[message_id]),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(failed)
    }

    async fn restart(&self, effect: &OrchestrationEffectV2, will_retry: bool) -> Executed {
        let Request::ProviderTurnRestart {
            provider_session_id,
            provider_thread_id,
            provider_turn_id,
            interrupted_attempt_id,
            run_id,
            session_transition,
        } = &effect.request
        else {
            return Ok(());
        };
        let transition = session_transition.as_ref().unwrap_or(&Value::Null);
        let replaces = text(transition, "type") == Some("replace");
        let replacement = replaces.then(|| required(transition, "replacementProviderSessionId"));
        (self.services.provider_turn_control)
            .interrupt_and_await_terminal(InterruptAndAwaitTerminalInput {
                thread_id: effect.thread_id.clone(),
                provider_session_id: provider_session_id.clone(),
                replacement_provider_session_id: replacement.map(str::to_owned),
                provider_thread_id: provider_thread_id.clone(),
                provider_turn_id: provider_turn_id.clone(),
                interrupted_attempt_id: interrupted_attempt_id.clone(),
            })
            .await
            .map_err(|error| failed(error.to_cause()))?;
        let detail = match text(transition, "type") {
            Some("replace") => Some("Selection change requires a provider session restart."),
            Some("detach") => Some("Provider thread handoff replaced this session binding."),
            _ => None,
        };
        if let Some(detail) = detail {
            self.detach(DetachProviderSessionInput {
                provider_session_id: provider_session_id.clone(),
                thread_id: effect.thread_id.clone(),
                detail: Some(detail.to_owned()),
                ..DetachProviderSessionInput::default()
            })
            .await?;
        }
        // Failed interruption or detach must not report the old process stopped.
        self.start_run(effect, run_id, will_retry).await
    }

    async fn respond(&self, effect: &OrchestrationEffectV2, will_retry: bool) -> Executed {
        let Request::RuntimeRequestRespond {
            provider_session_id,
            request_id,
            decision,
            feedback,
            answers,
        } = &effect.request
        else {
            return Ok(());
        };
        let decision = (decision.as_ref())
            .map(decoded::<ProviderApprovalDecision>)
            .transpose()?;
        let input = RuntimeRequestRespondInput {
            thread_id: effect.thread_id.clone(),
            provider_session_id: provider_session_id.clone(),
            request_id: request_id.clone(),
            decision,
            feedback: feedback.clone(),
            answers: answers.clone(),
        };
        let responded = exit_of(async { self.services.runtime_requests.respond(input).await });
        let Err(failure) = responded.await else {
            return Ok(());
        };
        if !will_retry {
            let recorded = exit_of(self.services.threads.dispatch(json!({
                "type": "runtime-request.delivery.fail",
                "commandId": format!("{}:delivery-failed", effect.command_id),
                "threadId": effect.thread_id,
                "requestId": request_id,
            })));
            if let Err(error) = recorded.await {
                let error = exit_error(error, failed);
                tracing::warn!(
                    effect_id = effect.id,
                    ?error,
                    "Failed to record answer delivery failure"
                );
            }
        }
        Err(exit_error(failure, respond_failed))
    }

    async fn rollback(&self, effect: &OrchestrationEffectV2, will_retry: bool) -> Executed {
        let Request::ProviderThreadRollback {
            restore_files,
            provider_thread_id,
            checkpoint_id,
            scope_id,
        } = &effect.request
        else {
            return Ok(());
        };
        let input = RollbackInput {
            thread_id: effect.thread_id.clone(),
            provider_thread_id: provider_thread_id.clone(),
            checkpoint_id: checkpoint_id.clone(),
            scope_id: scope_id.clone(),
            restore_files: *restore_files,
            request_id: Some(effect.command_id.clone()),
        };
        let rolled_back = exit_of(async { self.services.checkpoint_rollback.execute(input).await });
        let Err(failure) = rolled_back.await else {
            return Ok(());
        };
        if !will_retry {
            let message = match &failure {
                Ok(error) => rollback_failure_client_message(error),
                Err(_) => ROLLBACK_FAILED_MESSAGE.to_owned(),
            };
            let recorded = exit_of(self.services.threads.dispatch(json!({
                "type": "checkpoint.rollback.fail",
                "commandId": format!("{}:rollback-failed", effect.command_id),
                "threadId": effect.thread_id,
                "requestId": effect.command_id,
                "message": message,
            })));
            if let Err(error) = recorded.await {
                let error = exit_error(error, failed);
                tracing::warn!(
                    effect_id = effect.id,
                    ?error,
                    "Failed to record rollback failure"
                );
            }
        }
        Err(exit_error(failure, rollback_failed))
    }
}

/// `BackgroundWorkLossCause`.
fn loss_cause(cause: &str) -> BackgroundWorkLossCause {
    if cause == "provider_exit" {
        BackgroundWorkLossCause::ProviderExit
    } else {
        BackgroundWorkLossCause::ServerRestart
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    clippy::result_large_err,
    clippy::unwrap_used
)]
mod tests;
