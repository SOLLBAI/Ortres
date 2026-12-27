//! `DispatchModeLimit`, and the refusals it and the administrator's ceiling cause.

use std::collections::HashMap;
use std::future::Future;

use ortres_provider::provider_adapter_input::{
    ProviderInteractionMode as AdapterInteractionMode, RuntimeMode as AdapterRuntimeMode,
};

use super::errors::CeilingRefusal;
use super::prelude::*;
use crate::dispatch_mode_limit::{
    CeilingRefusalKind, DispatchModeLimitValue, DispatchModeRefusal, DispatchModes,
    DispatchModesImpl, OrchestrationV2DomainEvent, ProviderInteractionMode, RuntimeMode,
    exceeded_dispatch_mode_limit, narrow_to_ceiling, runtime_mode_ceiling_refusal,
    threads_starting_work,
};

tokio::task_local! {
    static DISPATCH_MODE_LIMIT: DispatchModeLimitValue;
}

/// `Effect.provideService(DispatchModeLimit, limit)`: every command that `dispatch` sends is held
/// to `limit`. The orchestrator's own reactions run without one.
pub async fn with_dispatch_mode_limit<T>(
    limit: DispatchModeLimitValue,
    dispatch: impl Future<Output = T>,
) -> T {
    DISPATCH_MODE_LIMIT.scope(limit, dispatch).await
}

/// The limit of the caller, to carry into a task, which does not inherit it.
pub fn dispatch_mode_limit() -> Option<DispatchModeLimitValue> {
    DISPATCH_MODE_LIMIT.try_with(Clone::clone).ok()
}

pub(super) fn limit_mode(mode: AdapterRuntimeMode) -> RuntimeMode {
    match mode {
        AdapterRuntimeMode::ApprovalRequired => RuntimeMode::ApprovalRequired,
        AdapterRuntimeMode::AutoAcceptEdits => RuntimeMode::AutoAcceptEdits,
        AdapterRuntimeMode::Auto => RuntimeMode::Auto,
        AdapterRuntimeMode::FullAccess => RuntimeMode::FullAccess,
    }
}

pub(super) fn adapter_mode(mode: RuntimeMode) -> AdapterRuntimeMode {
    match mode {
        RuntimeMode::ApprovalRequired => AdapterRuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits => AdapterRuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto => AdapterRuntimeMode::Auto,
        RuntimeMode::FullAccess => AdapterRuntimeMode::FullAccess,
    }
}

/// The `runtimeMode` of a record. An unknown one counts as the most it can grant.
pub(crate) fn runtime_mode(record: &Value) -> RuntimeMode {
    match text(record, "runtimeMode") {
        Some("approval-required") => RuntimeMode::ApprovalRequired,
        Some("auto-accept-edits") => RuntimeMode::AutoAcceptEdits,
        Some("auto") => RuntimeMode::Auto,
        _ => RuntimeMode::FullAccess,
    }
}

/// The `runtimeMode` and `interactionMode` of a thread or of a turn's `startedModes`.
pub(crate) fn modes(record: &Value) -> DispatchModesImpl {
    DispatchModesImpl {
        runtime_mode: runtime_mode(record),
        interaction_mode: match text(record, "interactionMode") {
            Some("plan") => ProviderInteractionMode::Plan,
            _ => ProviderInteractionMode::Default,
        },
    }
}

/// `turnStartedModes`.
pub(crate) fn turn_started_modes(attempts: &[Value], run: Option<&Value>) -> DispatchModesImpl {
    run.and_then(|run| text(run, "activeAttemptId"))
        .and_then(|attempt_id| find(attempts, Some(attempt_id)))
        .and_then(|attempt| attempt.get("startedModes"))
        .map_or(
            DispatchModesImpl {
                runtime_mode: RuntimeMode::FullAccess,
                interaction_mode: ProviderInteractionMode::Default,
            },
            modes,
        )
}

impl Orchestrator {
    fn narrowed_limit(&self) -> Option<DispatchModeLimitValue> {
        narrow_to_ceiling(
            dispatch_mode_limit().as_ref(),
            self.runtime_mode_ceiling.as_ref(),
        )
    }

    /// `limitForbidsParkedSteer`.
    pub(crate) fn limit_forbids_parked_steer(&self) -> bool {
        self.narrowed_limit().is_some_and(|limit| {
            exceeded_dispatch_mode_limit(&limit, &turn_started_modes(&[], None)).is_some()
        })
    }

    /// `refuseAboveDispatchModeLimit`.
    pub(crate) fn refuse_above_dispatch_mode_limit(
        &self,
        command: &Value,
        thread_id: &str,
        modes: &DispatchModesImpl,
    ) -> Dispatched {
        let Some(limit) = self.narrowed_limit() else {
            return Ok(());
        };
        let Some(mode) = exceeded_dispatch_mode_limit(&limit, modes) else {
            return Ok(());
        };
        if let Some(refused) = &limit.refused {
            let refusal = DispatchModeRefusal {
                thread_id: thread_id.to_owned(),
                runtime_mode: modes.runtime_mode(),
                interaction_mode: modes.interaction_mode(),
                mode,
            };
            *refused
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(refusal);
        }
        Err(OrchestratorError::ThreadAboveModeLimit {
            command_id: command_id(command).to_owned(),
            thread_id: thread_id.to_owned(),
            mode: mode.as_str(),
            runtime_mode: adapter_mode(modes.runtime_mode()),
            interaction_mode: match modes.interaction_mode() {
                ProviderInteractionMode::Plan => AdapterInteractionMode::Plan,
                ProviderInteractionMode::Default => AdapterInteractionMode::Default,
            },
        })
    }

    /// `refuseAboveRuntimeModeCeiling`.
    pub(super) async fn refuse_above_runtime_mode_ceiling(
        &self,
        command: &Value,
        events: &Events,
    ) -> Dispatched {
        let Some(ceiling) = &self.runtime_mode_ceiling else {
            return Ok(());
        };
        let judged: Vec<OrchestrationV2DomainEvent<'_>> = events
            .iter()
            .map(|event| {
                let thread_id = required(event, "threadId");
                match required(event, "type") {
                    "thread.created" => OrchestrationV2DomainEvent::ThreadCreated {
                        thread_id,
                        runtime_mode: runtime_mode(&event["payload"]),
                    },
                    "thread.runtime-mode-updated" => {
                        OrchestrationV2DomainEvent::ThreadRuntimeModeUpdated {
                            thread_id,
                            runtime_mode: runtime_mode(&event["payload"]),
                        }
                    }
                    "run.created" => OrchestrationV2DomainEvent::RunCreated { thread_id },
                    "run-attempt.created" => {
                        OrchestrationV2DomainEvent::RunAttemptCreated { thread_id }
                    }
                    _ => OrchestrationV2DomainEvent::Other,
                }
            })
            .collect();
        let mut runtime_modes = HashMap::new();
        for thread_id in threads_starting_work(&judged) {
            if let Some(thread) = self.find_thread(&thread_id).await? {
                runtime_modes.insert(thread_id, runtime_mode(&thread));
            }
        }
        match runtime_mode_ceiling_refusal(ceiling.max_runtime_mode, &judged, &runtime_modes) {
            None => Ok(()),
            Some(refusal) => Err(OrchestratorError::RuntimeModeAboveCeiling {
                command_id: command_id(command).to_owned(),
                thread_id: refusal.thread_id,
                refused: match refusal.refused {
                    CeilingRefusalKind::Mode => CeilingRefusal::Mode,
                    CeilingRefusalKind::Turn => CeilingRefusal::Turn,
                },
                runtime_mode: adapter_mode(refusal.runtime_mode),
                max_runtime_mode: adapter_mode(ceiling.max_runtime_mode),
                organization: ceiling.organization.clone(),
            }),
        }
    }
}

#[cfg(test)]
mod tests;
