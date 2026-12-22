use crate::supervisor::reducer::{
    ConnectionAttemptError, ConnectionAttemptStage, ConnectionBlockedReason,
    SupervisorConnectionPhase, SupervisorConnectionState,
};

/// What a screen shows about the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionStatus {
    /// Disconnected on request.
    Disconnected,
    Connecting {
        stage: ConnectionAttemptStage,
        /// Why the previous attempt failed.
        last_failure: Option<String>,
    },
    Connected,
    Offline {
        reason: String,
        /// Epoch milliseconds of the next attempt; `None` waits for a retry, a new token or a
        /// wakeup.
        retry_at_ms: Option<u64>,
    },
    /// The server refused the token. Nothing retries until a new token or an explicit retry.
    AuthenticationNeeded {
        reason: String,
    },
}

fn detail(error: &ConnectionAttemptError) -> &str {
    match error {
        ConnectionAttemptError::Transient { detail, .. }
        | ConnectionAttemptError::Blocked { detail, .. } => detail,
    }
}

impl From<&SupervisorConnectionState> for ConnectionStatus {
    fn from(state: &SupervisorConnectionState) -> Self {
        let last_failure = state
            .last_failure
            .as_ref()
            .map(|error| detail(error).to_owned());
        match state.phase {
            SupervisorConnectionPhase::Available => Self::Disconnected,
            SupervisorConnectionPhase::Connected => Self::Connected,
            SupervisorConnectionPhase::Connecting => Self::Connecting {
                stage: state.stage.unwrap_or(ConnectionAttemptStage::Preparing),
                last_failure,
            },
            SupervisorConnectionPhase::Blocked
                if matches!(
                    state.last_failure,
                    Some(ConnectionAttemptError::Blocked {
                        reason: ConnectionBlockedReason::Authentication
                            | ConnectionBlockedReason::Permission,
                        ..
                    })
                ) =>
            {
                Self::AuthenticationNeeded {
                    reason: last_failure.unwrap_or_default(),
                }
            }
            SupervisorConnectionPhase::Offline
            | SupervisorConnectionPhase::Backoff
            | SupervisorConnectionPhase::Blocked => Self::Offline {
                reason: last_failure.unwrap_or_else(|| "This device is offline.".to_owned()),
                retry_at_ms: state.retry_at,
            },
        }
    }
}
