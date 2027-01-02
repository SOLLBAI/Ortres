//! The error classes of `Orchestrator.ts`.

use ortres_provider::provider_adapter_input::{ProviderInteractionMode, RuntimeMode};
use serde_json::{Value, json};

use crate::event_sink::write_effect::WriteCause;
use crate::runtime_policy::{
    RuntimePolicyV2Error, ceiling_message, is_runtime_policy_above_ceiling_error,
};
use crate::thread_management_service::errors::encoded;

/// The `refused` literal of `OrchestratorRuntimeModeAboveCeilingError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeilingRefusal {
    Mode,
    Turn,
}

/// Why a settle was refused. The client writes the sentence for each code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleRefusalReason {
    WaitingOnApproval,
    Running,
    QueuedMessage,
    BackgroundWork,
}

impl SettleRefusalReason {
    pub fn code(self) -> &'static str {
        match self {
            Self::WaitingOnApproval => "waiting-on-approval",
            Self::Running => "running",
            Self::QueuedMessage => "queued-message",
            Self::BackgroundWork => "background-work",
        }
    }

    pub fn sentence(self) -> &'static str {
        match self {
            Self::WaitingOnApproval => {
                "This thread is waiting on an approval or question. Answer it before settling."
            }
            Self::Running => "This thread is still running. Stop it before settling.",
            Self::QueuedMessage => {
                "This thread has a queued message. Send it or remove it from the queue before settling."
            }
            Self::BackgroundWork => {
                "This thread is still running background agents or commands, and settling would end them. Wait for them to finish, open the thread to stop them, or snooze it instead."
            }
        }
    }
}

/// The cause of a refused `thread.settle`: only the reason, never the thread id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettleRefused {
    pub reason: SettleRefusalReason,
}

impl SettleRefused {
    pub fn new(reason: SettleRefusalReason) -> Self {
        Self { reason }
    }

    /// As the `Schema.Defect` of the refusal encodes it.
    pub fn to_value(&self) -> Value {
        json!({
            "name": "OrchestratorSettleRefusedError",
            "message": self.to_string(),
            "reason": self.reason.code(),
        })
    }
}

impl std::fmt::Display for SettleRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason.sentence())
    }
}

impl std::error::Error for SettleRefused {}

/// `OrchestratorV2Error`: one variant per error class, named without `Orchestrator…Error`.
#[derive(Debug)]
pub enum OrchestratorError {
    Dispatch {
        command_id: String,
        command_type: String,
        cause: Option<WriteCause>,
    },
    ThreadAlreadyExists {
        command_id: String,
        thread_id: String,
    },
    CommandRejected {
        command_id: String,
        command_type: String,
        cause: Option<WriteCause>,
    },
    Projection {
        thread_id: String,
        cause: Option<WriteCause>,
    },
    DomainEventStream {
        cause: Option<WriteCause>,
    },
    ProviderAdapter {
        command_id: String,
        provider_instance_id: String,
        cause: Option<WriteCause>,
    },
    CommandPreviouslyRejected {
        command_id: String,
        command_type: String,
        detail: String,
    },
    CommandIdConflict {
        command_id: String,
        command_type: String,
        receipt_thread_id: String,
        command_thread_id: String,
    },
    SubagentThreadReadOnly {
        command_id: String,
        thread_id: String,
    },
    ThreadAboveModeLimit {
        command_id: String,
        thread_id: String,
        /// `"runtime"` or `"interaction"`.
        mode: &'static str,
        runtime_mode: RuntimeMode,
        interaction_mode: ProviderInteractionMode,
    },
    ProviderSelectionBusy {
        command_id: String,
        thread_id: String,
    },
    RuntimeModeAboveCeiling {
        command_id: String,
        thread_id: String,
        refused: CeilingRefusal,
        runtime_mode: RuntimeMode,
        max_runtime_mode: RuntimeMode,
        organization: String,
    },
}

impl OrchestratorError {
    /// The `_tag` of the TypeScript class.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Dispatch { .. } => "OrchestratorDispatchError",
            Self::ThreadAlreadyExists { .. } => "OrchestratorThreadAlreadyExistsError",
            Self::CommandRejected { .. } => "OrchestratorCommandRejectedError",
            Self::Projection { .. } => "OrchestratorProjectionError",
            Self::DomainEventStream { .. } => "OrchestratorDomainEventStreamError",
            Self::ProviderAdapter { .. } => "OrchestratorProviderAdapterError",
            Self::CommandPreviouslyRejected { .. } => "OrchestratorCommandPreviouslyRejectedError",
            Self::CommandIdConflict { .. } => "OrchestratorCommandIdConflictError",
            Self::SubagentThreadReadOnly { .. } => "OrchestratorSubagentThreadReadOnlyError",
            Self::ThreadAboveModeLimit { .. } => "OrchestratorThreadAboveModeLimitError",
            Self::ProviderSelectionBusy { .. } => "OrchestratorProviderSelectionBusyError",
            Self::RuntimeModeAboveCeiling { .. } => "OrchestratorRuntimeModeAboveCeilingError",
        }
    }

    /// As `OrchestratorV2Error` encodes it.
    pub fn to_value(&self) -> Value {
        let mut fields = match self {
            Self::Dispatch {
                command_id,
                command_type,
                ..
            }
            | Self::CommandRejected {
                command_id,
                command_type,
                ..
            } => json!({ "commandId": command_id, "commandType": command_type }),
            Self::ThreadAlreadyExists {
                command_id,
                thread_id,
            }
            | Self::SubagentThreadReadOnly {
                command_id,
                thread_id,
            }
            | Self::ProviderSelectionBusy {
                command_id,
                thread_id,
            } => json!({ "commandId": command_id, "threadId": thread_id }),
            Self::Projection { thread_id, .. } => json!({ "threadId": thread_id }),
            Self::DomainEventStream { .. } => json!({}),
            Self::ProviderAdapter {
                command_id,
                provider_instance_id,
                ..
            } => json!({ "commandId": command_id, "providerInstanceId": provider_instance_id }),
            Self::CommandPreviouslyRejected {
                command_id,
                command_type,
                detail,
            } => json!({
                "commandId": command_id,
                "commandType": command_type,
                "detail": detail,
            }),
            Self::CommandIdConflict {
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
            Self::ThreadAboveModeLimit {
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
            Self::RuntimeModeAboveCeiling {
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
        fields["_tag"] = json!(self.tag());
        encoded(fields, self.cause())
    }

    pub fn cause(&self) -> Option<&WriteCause> {
        match self {
            Self::Dispatch { cause, .. }
            | Self::CommandRejected { cause, .. }
            | Self::Projection { cause, .. }
            | Self::DomainEventStream { cause }
            | Self::ProviderAdapter { cause, .. } => cause.as_ref(),
            _ => None,
        }
    }
}

impl std::fmt::Display for OrchestratorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dispatch {
                command_id,
                command_type,
                ..
            } => write!(
                f,
                "Failed to dispatch orchestration command {command_type} ({command_id})."
            ),
            Self::ThreadAlreadyExists { thread_id, .. } => {
                write!(f, "Thread {thread_id} already exists. Use a new thread id.")
            }
            Self::CommandRejected {
                command_id,
                command_type,
                ..
            } => write!(
                f,
                "Orchestration command {command_type} ({command_id}) was rejected before commit."
            ),
            Self::Projection { thread_id, .. } => write!(
                f,
                "Failed to load orchestration projection for thread {thread_id}."
            ),
            Self::DomainEventStream { .. } => {
                f.write_str("Failed while streaming orchestration domain events.")
            }
            Self::ProviderAdapter { command_id, .. } => write!(
                f,
                "Provider adapter failed while dispatching orchestration command {command_id}."
            ),
            Self::CommandPreviouslyRejected {
                command_id, detail, ..
            } => write!(f, "Command {command_id} was previously rejected: {detail}"),
            Self::CommandIdConflict {
                command_id,
                receipt_thread_id,
                command_thread_id,
                ..
            } => write!(
                f,
                "Command {command_id} was already handled for thread {receipt_thread_id} and cannot be replayed for {command_thread_id}."
            ),
            Self::SubagentThreadReadOnly { .. } => f.write_str(
                "This subagent is run by its provider and cannot take messages. Message the parent thread instead.",
            ),
            Self::ThreadAboveModeLimit {
                thread_id,
                runtime_mode,
                interaction_mode,
                ..
            } => write!(
                f,
                "Thread {thread_id} now runs in {}/{} mode, above what this caller may change.",
                runtime_mode_literal(*runtime_mode),
                match interaction_mode {
                    ProviderInteractionMode::Default => "default",
                    ProviderInteractionMode::Plan => "plan",
                }
            ),
            Self::ProviderSelectionBusy { thread_id, .. } => write!(
                f,
                "Thread {thread_id} has an active turn. Wait for it to finish, then retry the provider selection change."
            ),
            Self::RuntimeModeAboveCeiling {
                refused,
                max_runtime_mode,
                organization,
                ..
            } => {
                f.write_str(&ceiling_message(organization, *max_runtime_mode))?;
                match refused {
                    CeilingRefusal::Turn => f.write_str(" Switch this thread's mode to continue."),
                    CeilingRefusal::Mode => Ok(()),
                }
            }
        }
    }
}

impl std::error::Error for OrchestratorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.cause()
            .map(|cause| cause.as_ref() as &(dyn std::error::Error + 'static))
    }
}

fn runtime_mode_literal(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "approval-required",
        RuntimeMode::AutoAcceptEdits => "auto-accept-edits",
        RuntimeMode::Auto => "auto",
        RuntimeMode::FullAccess => "full-access",
    }
}

/// `runtimePolicyCeilingCause`: the ceiling refusal under however many dispatch errors wrapped it
/// on the way out.
pub fn runtime_policy_ceiling_cause<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> Option<&'a RuntimePolicyV2Error> {
    let mut current = error;
    while let Some(OrchestratorError::Dispatch { cause, .. }) =
        current.downcast_ref::<OrchestratorError>()
    {
        current = cause.as_deref()?;
    }
    current
        .downcast_ref::<RuntimePolicyV2Error>()
        .filter(|refusal| is_runtime_policy_above_ceiling_error(refusal))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn above_ceiling() -> RuntimePolicyV2Error {
        RuntimePolicyV2Error::AboveCeiling {
            thread_id: "thread".into(),
            runtime_mode: RuntimeMode::FullAccess,
            max_runtime_mode: RuntimeMode::ApprovalRequired,
            organization: "Acme".into(),
        }
    }

    fn dispatch(cause: WriteCause) -> OrchestratorError {
        OrchestratorError::Dispatch {
            command_id: "command".into(),
            command_type: "message.dispatch".into(),
            cause: Some(cause),
        }
    }

    #[test]
    fn finds_the_ceiling_refusal_under_the_dispatch_errors() {
        let error = dispatch(Box::new(dispatch(Box::new(above_ceiling()))));
        assert_eq!(runtime_policy_ceiling_cause(&error), Some(&above_ceiling()));
        assert!(runtime_policy_ceiling_cause(&dispatch("other".into())).is_none());
        let wrapped = OrchestratorError::Projection {
            thread_id: "thread".into(),
            cause: Some(Box::new(above_ceiling())),
        };
        assert!(runtime_policy_ceiling_cause(&wrapped).is_none());
    }

    #[test]
    fn a_refused_turn_says_how_to_continue() {
        let refusal = |refused| OrchestratorError::RuntimeModeAboveCeiling {
            command_id: "command".into(),
            thread_id: "thread".into(),
            refused,
            runtime_mode: RuntimeMode::FullAccess,
            max_runtime_mode: RuntimeMode::ApprovalRequired,
            organization: "Acme".into(),
        };
        assert_eq!(
            refusal(CeilingRefusal::Mode).to_string(),
            "Acme limits threads to Supervised."
        );
        assert_eq!(
            refusal(CeilingRefusal::Turn).to_string(),
            "Acme limits threads to Supervised. Switch this thread's mode to continue."
        );
    }
}
