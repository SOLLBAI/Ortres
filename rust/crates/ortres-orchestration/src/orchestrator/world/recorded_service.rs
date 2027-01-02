//! [`World`] as the replay of the recorded sequences drives it.

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_store::control_reads::ControlReadError;
use serde_json::{Value, json};

use super::{World, caller_limit};
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::OrchestratorV2DispatchResult;
use crate::orchestrator::closure::{REACHED, Reached, is_unported};
use crate::orchestrator::errors::{CeilingRefusal, OrchestratorError, SettleRefused};
use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::mode_limit::with_dispatch_mode_limit;
use crate::orchestrator::recorded::Service;
use crate::orchestrator::service::{AutoArmLimitRecovery, CancelDelegatedTaskInput};
use crate::provider_adapter_registry::ProviderAdapterRegistryV2Error;
use crate::provider_runtime_recovery_service::RecoveryTrigger;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;

fn cause_json(cause: &WriteCause) -> Value {
    if let Some(error) = cause.downcast_ref::<OrchestratorError>() {
        return error_json(error);
    }
    if let Some(refusal) = cause.downcast_ref::<SettleRefused>() {
        return refusal.to_value();
    }
    let message = cause.to_string();
    match (
        cause.downcast_ref::<ControlReadError>(),
        cause.downcast_ref::<ProviderAdapterRegistryV2Error>(),
    ) {
        (Some(ControlReadError::ThreadNotFound(missing)), _) => json!({
            "_tag": "ProjectionStoreThreadNotFoundError",
            "message": message,
            "threadId": missing.thread_id,
        }),
        (_, Some(ProviderAdapterRegistryV2Error::Lookup { instance_id })) => json!({
            "_tag": "ProviderAdapterRegistryLookupError",
            "message": message,
            "instanceId": instance_id,
        }),
        _ => Value::String(message),
    }
}

/// `errorJson` of `rust/fixtures/golden/orchestrator/recording.mts`.
pub fn error_json(error: &OrchestratorError) -> Value {
    let fields = match error {
        OrchestratorError::Dispatch {
            command_id,
            command_type,
            ..
        }
        | OrchestratorError::CommandRejected {
            command_id,
            command_type,
            ..
        } => json!({"commandId": command_id, "commandType": command_type}),
        OrchestratorError::ThreadAlreadyExists {
            command_id,
            thread_id,
        }
        | OrchestratorError::SubagentThreadReadOnly {
            command_id,
            thread_id,
        }
        | OrchestratorError::ProviderSelectionBusy {
            command_id,
            thread_id,
        } => json!({"commandId": command_id, "threadId": thread_id}),
        OrchestratorError::Projection { thread_id, .. } => json!({"threadId": thread_id}),
        OrchestratorError::DomainEventStream { .. } => json!({}),
        OrchestratorError::ProviderAdapter {
            command_id,
            provider_instance_id,
            ..
        } => json!({"commandId": command_id, "providerInstanceId": provider_instance_id}),
        OrchestratorError::CommandPreviouslyRejected {
            command_id,
            command_type,
            detail,
        } => json!({"commandId": command_id, "commandType": command_type, "detail": detail}),
        OrchestratorError::CommandIdConflict {
            command_id,
            command_type,
            receipt_thread_id,
            command_thread_id,
        } => json!({
            "commandId": command_id,
            "commandType": command_type,
            "receiptThreadId": receipt_thread_id,
            "commandThreadId": command_thread_id,
        }),
        OrchestratorError::ThreadAboveModeLimit {
            command_id,
            thread_id,
            mode,
            runtime_mode,
            interaction_mode,
        } => json!({
            "commandId": command_id,
            "threadId": thread_id,
            "mode": mode,
            "runtimeMode": runtime_mode,
            "interactionMode": interaction_mode,
        }),
        OrchestratorError::RuntimeModeAboveCeiling {
            command_id,
            thread_id,
            refused,
            runtime_mode,
            max_runtime_mode,
            organization,
        } => json!({
            "commandId": command_id,
            "threadId": thread_id,
            "refused": match refused {
                CeilingRefusal::Mode => "mode",
                CeilingRefusal::Turn => "turn",
            },
            "runtimeMode": runtime_mode,
            "maxRuntimeMode": max_runtime_mode,
            "organization": organization,
        }),
    };
    let mut json = spread(
        &json!({"_tag": error.tag(), "message": error.to_string()}),
        fields,
    );
    if let Some(cause) = error.cause() {
        json["cause"] = cause_json(cause);
    }
    json
}

/// An answer of the service. `dispatchUnsupported` stands for everything that is not ported.
fn answered(result: Result<Value, OrchestratorError>) -> Result<Value, Value> {
    result.map_err(|error| {
        if is_unported(&error) {
            json!({"_tag": "OrchestratorDispatchError", "message": error.to_string()})
        } else {
            error_json(&error)
        }
    })
}

fn dispatched(result: &OrchestratorV2DispatchResult) -> Value {
    let events: Vec<&Value> = result
        .stored_events
        .iter()
        .map(|stored| &stored["sequence"])
        .collect();
    let mut json = json!({"sequence": result.sequence, "events": events});
    if result.replayed {
        json["replayed"] = json!(true);
    }
    json
}

fn continuation(request: ProviderContinuationRequest) -> Value {
    let mut json = json!({
        "threadId": request.thread_id,
        "providerThreadId": request.provider_thread_id,
        "driver": request.driver,
        "detail": request.detail,
    });
    if let Some(notification) = request.notification {
        json["notification"] = notification;
    }
    if let Some(completion) = request.delegated_completion {
        json["delegatedCompletion"] = json!({
            "parentRunId": completion.parent_run_id,
            "generation": completion.generation,
            "messageId": completion.message_id,
        });
    }
    if let Some(delivery) = request.delivery {
        json["delivery"] = json!(delivery.as_str());
    }
    if let Some(message_id) = request.message_id {
        json["messageId"] = json!(message_id);
    }
    json
}

impl Service for World {
    fn sink(&self) -> &SqlEventSink {
        &self.sink
    }

    fn set_now(&self, millis: i64) {
        self.clock.set(millis);
    }

    fn set_session(&self, provider_session_id: &str, state: &Value) {
        self.sessions.set(provider_session_id, state);
    }

    fn take_continuations(&self) -> Vec<Value> {
        let requests = World::take_continuations(self).into_iter();
        requests.map(continuation).collect()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
        limit: Option<&'a Value>,
    ) -> BoxFuture<'a, Result<Value, Value>> {
        async move {
            let dispatch = self.orchestrator.dispatch(command);
            let result = match limit {
                None => dispatch.await,
                Some(limit) => with_dispatch_mode_limit(caller_limit(limit), dispatch).await,
            };
            answered(result.map(|result| dispatched(&result)))
        }
        .boxed()
    }

    fn call<'a>(
        &'a self,
        method: &'a str,
        args: &'a [Value],
    ) -> BoxFuture<'a, Result<Value, Value>> {
        async move {
            let orchestrator = &self.orchestrator;
            answered(match method {
                "autoArmLimitRecovery" => {
                    let input = AutoArmLimitRecovery {
                        command_id: text(&args[0], "commandId").unwrap().to_owned(),
                        thread_id: text(&args[0], "threadId").unwrap().to_owned(),
                        limit_recovery: args[0]["limitRecovery"].clone(),
                    };
                    let armed = orchestrator.auto_arm_limit_recovery(&input).await;
                    armed.map(|()| Value::Null)
                }
                "resumeQueuedRuns" => orchestrator.resume_queued_runs().await.map(Value::from),
                "recoverDelegatedTasks" => {
                    let recovered = orchestrator.recover_delegated_tasks().await;
                    recovered.map(|()| Value::Null)
                }
                "recoverDelegatedTask" => {
                    let options = args.get(1).cloned().unwrap_or_default();
                    let recovered = orchestrator.recover_delegated_task(
                        args[0].as_str().unwrap(),
                        text(&options, "sourceRunId"),
                        text(&options, "completedRunId"),
                    );
                    recovered.await.map(|()| Value::Null)
                }
                "cancelDelegatedTask" => {
                    let descendants = list(&args[0], "stopDescendants").to_vec();
                    let cancelled = orchestrator.cancel_delegated_task(CancelDelegatedTaskInput {
                        parent_thread_id: text(&args[0], "parentThreadId").unwrap(),
                        task_id: text(&args[0], "taskId").unwrap(),
                        command: &args[0]["command"],
                        stop_descendants: Box::new(move |dispatch| {
                            Box::pin(async move {
                                for command in descendants {
                                    dispatch(command).await?;
                                }
                                Ok(())
                            })
                        }),
                    });
                    cancelled.await.map(|()| Value::Null)
                }
                "delegatedTaskResultPending" => {
                    let pending = orchestrator.delegated_task_result_pending(
                        args[0].as_str().unwrap(),
                        args.get(1).and_then(Value::as_str),
                    );
                    pending.await.map(Value::from)
                }
                "restartContinuationPending" => {
                    let run_id = text(&args[0], "id").unwrap();
                    Ok(json!(
                        orchestrator.restart_continuation_pending(run_id).await
                    ))
                }
                method => panic!("{method} has no recorded call yet"),
            })
        }
        .boxed()
    }

    fn recover<'a>(&'a self, step: &'a str) -> BoxFuture<'a, Result<Value, Value>> {
        async move {
            let recovery = self.recorded_recovery();
            let trigger = match step {
                "prepare" => {
                    let prepared = recovery.prepare_for_shutdown().await;
                    return prepared
                        .map(|()| Value::Null)
                        .map_err(|error| json!(error.to_string()));
                }
                "shutdown" => RecoveryTrigger::Shutdown,
                "startup" => RecoveryTrigger::Startup,
                step => panic!("unknown step {step}"),
            };
            let summary = recovery.reconcile(trigger).await;
            let summary = summary.map_err(|error| json!(error.to_string()))?;
            assert!(summary.skipped_threads.is_empty(), "{summary:?}");
            Ok(json!({
                "terminalizedRuns": summary.terminalized_runs,
                "stoppedSessions": summary.stopped_sessions,
                "closedRequests": summary.closed_requests,
                "retiredEffects": summary.retired_effects,
                "requeuedEffects": summary.requeued_effects,
            }))
        }
        .boxed()
    }

    fn settled(&self) -> BoxFuture<'_, ()> {
        World::settled(self).boxed()
    }

    fn take_reached(&self) -> Option<Reached> {
        REACHED.take()
    }
}
