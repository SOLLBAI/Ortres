//! The errors of `ProviderSessionManager.ts`, and `ProviderWorkspaceMissingError` of
//! `apps/server/src/provider/Errors.ts`.

use std::fmt;

use serde_json::{Value, json};

use super::ProviderSessionReleaseReason;
use crate::run_execution_service::RunExecutionCause;

/// What stopped a step, as the JSON error graph the failure messages are read from.
pub type Cause = RunExecutionCause;

/// `ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE` (packages/contracts/src/orchestrationV2.ts).
pub const ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE: &str = "workspace_missing";

/// `ProviderWorkspaceMissingError`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderWorkspaceMissingError {
    pub thread_id: String,
    pub cwd: String,
}

impl ProviderWorkspaceMissingError {
    /// `code`: read by `makeProviderFailure`, so the chat can offer to relink or recreate the folder.
    pub fn code(&self) -> &'static str {
        ORCHESTRATION_V2_WORKSPACE_MISSING_FAILURE_CODE
    }

    /// `message`
    pub fn message(&self) -> String {
        format!(
            "This thread's workspace folder no longer exists or is not a directory: {}. Restore the folder at this path before retrying.",
            self.cwd
        )
    }
}

impl fmt::Display for ProviderWorkspaceMissingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProviderWorkspaceMissingError {}

/// `ProviderSessionManagerV2Error`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderSessionManagerV2Error {
    Open {
        instance_id: String,
        provider_session_id: String,
        cause: Option<Cause>,
    },
    WorkspaceMissing(ProviderWorkspaceMissingError),
    Lookup {
        provider_session_id: String,
        cause: Option<Cause>,
    },
    Close {
        provider_session_id: String,
        cause: Option<Cause>,
    },
    Release {
        provider_session_id: String,
        reason: ProviderSessionReleaseReason,
        cause: Option<Cause>,
    },
    Activity {
        provider_session_id: String,
        cause: Option<Cause>,
    },
}

impl ProviderSessionManagerV2Error {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Open { .. } => "ProviderSessionOpenError",
            Self::WorkspaceMissing(_) => "ProviderWorkspaceMissingError",
            Self::Lookup { .. } => "ProviderSessionLookupError",
            Self::Close { .. } => "ProviderSessionCloseError",
            Self::Release { .. } => "ProviderSessionReleaseError",
            Self::Activity { .. } => "ProviderSessionActivityError",
        }
    }

    /// This error as the `cause` of another: its fields and its `message`.
    pub fn to_cause(&self) -> Cause {
        let (mut fields, cause) = match self {
            Self::Open {
                instance_id,
                provider_session_id,
                cause,
            } => (
                json!({ "instanceId": instance_id, "providerSessionId": provider_session_id }),
                cause,
            ),
            Self::WorkspaceMissing(error) => (
                json!({ "threadId": error.thread_id, "cwd": error.cwd, "code": error.code() }),
                &None,
            ),
            Self::Release {
                provider_session_id,
                reason,
                cause,
            } => (
                json!({ "providerSessionId": provider_session_id, "reason": reason.as_str() }),
                cause,
            ),
            Self::Lookup {
                provider_session_id,
                cause,
            }
            | Self::Close {
                provider_session_id,
                cause,
            }
            | Self::Activity {
                provider_session_id,
                cause,
            } => (json!({ "providerSessionId": provider_session_id }), cause),
        };
        fields["_tag"] = json!(self.tag());
        fields["message"] = json!(self.to_string());
        if let Some(cause) = cause {
            fields["cause"] = cause.0.clone();
        }
        RunExecutionCause(fields)
    }
}

impl fmt::Display for ProviderSessionManagerV2Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open {
                instance_id,
                provider_session_id,
                ..
            } => write!(
                formatter,
                "Failed to open provider instance {instance_id} session {provider_session_id}."
            ),
            Self::WorkspaceMissing(error) => error.fmt(formatter),
            Self::Lookup {
                provider_session_id,
                ..
            } => write!(
                formatter,
                "Failed to look up provider session {provider_session_id}."
            ),
            Self::Close {
                provider_session_id,
                ..
            } => write!(
                formatter,
                "Failed to close provider session {provider_session_id}."
            ),
            Self::Release {
                provider_session_id,
                ..
            } => write!(
                formatter,
                "Failed to release provider session {provider_session_id}."
            ),
            Self::Activity {
                provider_session_id,
                ..
            } => write!(
                formatter,
                "Failed to update provider session activity for {provider_session_id}."
            ),
        }
    }
}

impl std::error::Error for ProviderSessionManagerV2Error {}

impl From<ProviderSessionManagerV2Error> for RunExecutionCause {
    fn from(error: ProviderSessionManagerV2Error) -> Self {
        error.to_cause()
    }
}

/// A cause that is a plain text.
pub(super) fn text_cause(text: impl Into<String>) -> Cause {
    RunExecutionCause(Value::String(text.into()))
}

/// `Cause.interrupt()` where a caller still waits for an answer: the service is closing.
pub(super) fn interrupt_cause() -> Cause {
    text_cause("All fibers interrupted without error.")
}
