//! Ports the `ProviderAdapterV2` error contract from
//! `packages/provider-core/src/server/ProviderAdapter.ts`.

use serde::Serialize;
use serde_json::Value;
use std::fmt;

/// Fixed reasons that are safe to reach provider failure messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAdapterFailureReason {
    PreviousTurnActive,
    AttachmentUnreadable,
}

fn skip_none<T>(value: &Option<T>) -> bool {
    value.is_none()
}

/// The tagged errors raised by `ProviderAdapterV2` adapters and services.
///
/// Serializes as `{ "_tag": "<Tag>", ...camelCaseFields }`, matching the
/// Effect `Schema.TaggedError` shape consumed by provider failure handling.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
pub enum ProviderAdapterV2Error {
    #[serde(rename = "ProviderAdapterCapabilitiesError")]
    Capabilities { driver: String },

    #[serde(rename = "ProviderAdapterOpenSessionError")]
    OpenSession {
        driver: String,
        provider_session_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        requires_sign_in: Option<bool>,
        /// The refusal that stopped the open, as its fields and `message`.
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterCloseSessionError")]
    CloseSession {
        driver: String,
        provider_session_id: String,
    },

    #[serde(rename = "ProviderAdapterResumeThreadError")]
    ResumeThread {
        driver: String,
        provider_session_id: String,
        provider_thread_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterThreadInUseError")]
    ThreadInUse {
        driver: String,
        provider_thread_id: String,
        detail: String,
        cause: Box<Value>,
    },

    #[serde(rename = "ProviderResumeUnsupportedError")]
    ResumeUnsupported {
        driver: String,
        provider_thread_id: String,
    },

    #[serde(rename = "ProviderCompactionUnsupportedError")]
    CompactionUnsupported {
        driver: String,
        provider_thread_id: String,
    },

    #[serde(rename = "ProviderAdapterEnsureThreadError")]
    EnsureThread {
        driver: String,
        thread_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterReadThreadSnapshotError")]
    ReadThreadSnapshot {
        driver: String,
        provider_thread_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterDeleteNativeThreadError")]
    DeleteNativeThread {
        driver: String,
        native_thread_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterRollbackThreadError")]
    RollbackThread {
        driver: String,
        provider_thread_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        checkpoint_id: Option<String>,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterForkThreadError")]
    ForkThread {
        driver: String,
        provider_thread_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterTurnStartError")]
    TurnStart {
        driver: String,
        thread_id: String,
        provider_thread_id: String,
        run_id: String,
        /// The error that stopped the start, as `ProviderAdapterV2Error::to_cause` gives it. The
        /// failure shown to the user is read from it.
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
        #[serde(skip_serializing_if = "skip_none")]
        refused_before_prompt: Option<bool>,
    },

    #[serde(rename = "ProviderAdapterSteerRunUnsupportedError")]
    SteerRunUnsupported {
        driver: String,
        provider_thread_id: String,
    },

    #[serde(rename = "ProviderAdapterSteerDeclinedError")]
    SteerDeclined {
        driver: String,
        provider_thread_id: String,
        provider_turn_id: String,
    },

    #[serde(rename = "ProviderAdapterSteerRunError")]
    SteerRun {
        driver: String,
        provider_thread_id: String,
        provider_turn_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterInterruptError")]
    Interrupt {
        driver: String,
        provider_thread_id: String,
        provider_turn_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterInterruptTimeoutError")]
    InterruptTimeout {
        driver: String,
        provider_thread_id: String,
        provider_turn_id: String,
        timeout_ms: f64,
    },

    #[serde(rename = "ProviderAdapterRuntimeRequestResponseError")]
    RuntimeRequestResponse {
        driver: String,
        request_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterEventStreamError")]
    EventStream {
        driver: String,
        provider_session_id: String,
        #[serde(skip_serializing_if = "skip_none")]
        detached_thread_id: Option<String>,
        #[serde(skip_serializing_if = "skip_none")]
        raised_by_t3: Option<bool>,
        /// What ended the stream: a text of Ortres, or an error as `to_cause` gives it.
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterProtocolError")]
    Protocol {
        driver: String,
        detail: String,
        #[serde(skip_serializing_if = "skip_none")]
        reason: Option<ProviderAdapterFailureReason>,
        #[serde(skip_serializing_if = "skip_none")]
        payload: Option<Box<Value>>,
        #[serde(skip_serializing_if = "skip_none")]
        cause: Option<Box<Value>>,
    },

    #[serde(rename = "ProviderAdapterSessionStoppedError")]
    SessionStopped { driver: String },

    /// Not a failure: a cause that holds only interrupts. The server is shutting down, and restart
    /// recovery settles the run.
    #[serde(rename = "InterruptError")]
    Interrupted,
}

impl ProviderAdapterV2Error {
    /// This error as the `cause` of another: its fields and its `message`.
    pub fn to_cause(&self) -> Value {
        let mut cause = serde_json::to_value(self).unwrap_or_default();
        if let Some(fields) = cause.as_object_mut() {
            fields.insert("message".to_owned(), Value::String(self.to_string()));
        }
        cause
    }

    pub fn tag(&self) -> &'static str {
        match self {
            Self::Capabilities { .. } => "ProviderAdapterCapabilitiesError",
            Self::OpenSession { .. } => "ProviderAdapterOpenSessionError",
            Self::CloseSession { .. } => "ProviderAdapterCloseSessionError",
            Self::ResumeThread { .. } => "ProviderAdapterResumeThreadError",
            Self::ThreadInUse { .. } => "ProviderAdapterThreadInUseError",
            Self::ResumeUnsupported { .. } => "ProviderResumeUnsupportedError",
            Self::CompactionUnsupported { .. } => "ProviderCompactionUnsupportedError",
            Self::EnsureThread { .. } => "ProviderAdapterEnsureThreadError",
            Self::ReadThreadSnapshot { .. } => "ProviderAdapterReadThreadSnapshotError",
            Self::DeleteNativeThread { .. } => "ProviderAdapterDeleteNativeThreadError",
            Self::RollbackThread { .. } => "ProviderAdapterRollbackThreadError",
            Self::ForkThread { .. } => "ProviderAdapterForkThreadError",
            Self::TurnStart { .. } => "ProviderAdapterTurnStartError",
            Self::SteerRunUnsupported { .. } => "ProviderAdapterSteerRunUnsupportedError",
            Self::SteerDeclined { .. } => "ProviderAdapterSteerDeclinedError",
            Self::SteerRun { .. } => "ProviderAdapterSteerRunError",
            Self::Interrupt { .. } => "ProviderAdapterInterruptError",
            Self::InterruptTimeout { .. } => "ProviderAdapterInterruptTimeoutError",
            Self::RuntimeRequestResponse { .. } => "ProviderAdapterRuntimeRequestResponseError",
            Self::EventStream { .. } => "ProviderAdapterEventStreamError",
            Self::Protocol { .. } => "ProviderAdapterProtocolError",
            Self::SessionStopped { .. } => "ProviderAdapterSessionStoppedError",
            Self::Interrupted => "InterruptError",
        }
    }
}

impl fmt::Display for ProviderAdapterV2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capabilities { driver } => {
                write!(f, "Failed to read {driver} provider capabilities.")
            }
            Self::OpenSession {
                driver,
                provider_session_id,
                ..
            } => write!(
                f,
                "Failed to open {driver} provider session {provider_session_id}."
            ),
            Self::CloseSession {
                driver,
                provider_session_id,
            } => write!(
                f,
                "Failed to close {driver} provider session {provider_session_id}."
            ),
            Self::ResumeThread {
                driver,
                provider_thread_id,
                ..
            } => write!(
                f,
                "Failed to resume {driver} provider thread {provider_thread_id}."
            ),
            Self::ThreadInUse { detail, .. } => f.write_str(detail),
            Self::ResumeUnsupported { .. } => f.write_str(
                "This provider cannot resume without a new message. Send a message to continue.",
            ),
            Self::CompactionUnsupported { .. } => f.write_str(
                "This provider does not support /compact. Start a new thread to continue with a fresh context.",
            ),
            Self::EnsureThread {
                driver, thread_id, ..
            } => write!(
                f,
                "Failed to ensure {driver} provider thread for app thread {thread_id}."
            ),
            Self::ReadThreadSnapshot {
                driver,
                provider_thread_id,
                ..
            } => write!(
                f,
                "Failed to read {driver} provider thread snapshot {provider_thread_id}."
            ),
            Self::DeleteNativeThread {
                driver,
                native_thread_id,
                ..
            } => write!(
                f,
                "Failed to delete {driver} native thread {native_thread_id}."
            ),
            Self::RollbackThread {
                driver,
                provider_thread_id,
                ..
            } => write!(
                f,
                "Failed to roll back {driver} provider thread {provider_thread_id}."
            ),
            Self::ForkThread {
                driver,
                provider_thread_id,
                ..
            } => write!(
                f,
                "Failed to fork {driver} provider thread {provider_thread_id}."
            ),
            Self::TurnStart {
                driver,
                provider_thread_id,
                run_id,
                ..
            } => write!(
                f,
                "Failed to start run {run_id} on {driver} provider thread {provider_thread_id}."
            ),
            Self::SteerRunUnsupported {
                driver,
                provider_thread_id,
            } => write!(
                f,
                "{driver} provider thread {provider_thread_id} does not support active-run steering."
            ),
            // The TypeScript error does not override Error.message.
            Self::SteerDeclined { .. } => Ok(()),
            Self::SteerRun {
                driver,
                provider_thread_id,
                provider_turn_id,
                ..
            } => write!(
                f,
                "Failed to steer active run {provider_turn_id} on {driver} provider thread {provider_thread_id}."
            ),
            Self::Interrupt {
                driver,
                provider_turn_id,
                ..
            } => write!(
                f,
                "Failed to interrupt {driver} provider turn {provider_turn_id}."
            ),
            Self::InterruptTimeout {
                driver,
                provider_turn_id,
                timeout_ms,
                ..
            } => write!(
                f,
                "The {driver} provider did not confirm stopping turn {provider_turn_id} within {timeout_ms} ms."
            ),
            Self::RuntimeRequestResponse {
                driver, request_id, ..
            } => write!(
                f,
                "Failed to respond to {driver} runtime request {request_id}."
            ),
            Self::EventStream {
                driver,
                provider_session_id,
                ..
            } => write!(
                f,
                "Failed while streaming {driver} provider session {provider_session_id} events."
            ),
            Self::Protocol {
                driver, detail, ..
            } => write!(f, "{driver} provider protocol error: {detail}."),
            Self::SessionStopped { driver } => {
                write!(f, "No running {driver} session owns this thread.")
            }
            Self::Interrupted => f.write_str("All fibers interrupted without error."),
        }
    }
}

impl std::error::Error for ProviderAdapterV2Error {}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_failure::{curated_cause_messages, known_provider_failure_message};
    use serde_json::json;

    #[test]
    fn serializes_as_tagged_camel_case_error() {
        let error = ProviderAdapterV2Error::TurnStart {
            driver: "claude".into(),
            thread_id: "thread-1".into(),
            provider_thread_id: "pt-1".into(),
            run_id: "run-1".into(),
            cause: Some(Box::new(
                json!({ "_tag": "AcpModelSelectionError", "message": "no" }),
            )),
            refused_before_prompt: Some(true),
        };
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "_tag": "ProviderAdapterTurnStartError",
                "driver": "claude",
                "threadId": "thread-1",
                "providerThreadId": "pt-1",
                "runId": "run-1",
                "cause": { "_tag": "AcpModelSelectionError", "message": "no" },
                "refusedBeforePrompt": true
            })
        );
        assert_eq!(error.tag(), "ProviderAdapterTurnStartError");
        assert_eq!(
            error.to_string(),
            "Failed to start run run-1 on claude provider thread pt-1."
        );
    }

    #[test]
    fn omits_absent_optional_fields() {
        let error = ProviderAdapterV2Error::Protocol {
            driver: "codex".into(),
            detail: "bad frame".into(),
            reason: Some(ProviderAdapterFailureReason::PreviousTurnActive),
            payload: None,
            cause: None,
        };
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "_tag": "ProviderAdapterProtocolError",
                "driver": "codex",
                "detail": "bad frame",
                "reason": "previous_turn_active"
            })
        );
    }

    #[test]
    fn display_matches_typescript_messages() {
        let cases = vec![
            (
                ProviderAdapterV2Error::Capabilities {
                    driver: "claude".into(),
                },
                "Failed to read claude provider capabilities.",
            ),
            (
                ProviderAdapterV2Error::OpenSession {
                    driver: "claude".into(),
                    provider_session_id: "s-1".into(),
                    requires_sign_in: Some(true),
                    cause: None,
                },
                "Failed to open claude provider session s-1.",
            ),
            (
                ProviderAdapterV2Error::CloseSession {
                    driver: "claude".into(),
                    provider_session_id: "s-1".into(),
                },
                "Failed to close claude provider session s-1.",
            ),
            (
                ProviderAdapterV2Error::ResumeThread {
                    driver: "claude".into(),
                    provider_session_id: "s-1".into(),
                    provider_thread_id: "pt-1".into(),
                    cause: None,
                },
                "Failed to resume claude provider thread pt-1.",
            ),
            (
                ProviderAdapterV2Error::ThreadInUse {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    detail: "in use elsewhere".into(),
                    cause: Box::new(json!("busy")),
                },
                "in use elsewhere",
            ),
            (
                ProviderAdapterV2Error::ResumeUnsupported {
                    driver: "grok".into(),
                    provider_thread_id: "pt-1".into(),
                },
                "This provider cannot resume without a new message. Send a message to continue.",
            ),
            (
                ProviderAdapterV2Error::CompactionUnsupported {
                    driver: "grok".into(),
                    provider_thread_id: "pt-1".into(),
                },
                "This provider does not support /compact. Start a new thread to continue with a fresh context.",
            ),
            (
                ProviderAdapterV2Error::EnsureThread {
                    driver: "claude".into(),
                    thread_id: "t-1".into(),
                    cause: None,
                },
                "Failed to ensure claude provider thread for app thread t-1.",
            ),
            (
                ProviderAdapterV2Error::ReadThreadSnapshot {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    cause: None,
                },
                "Failed to read claude provider thread snapshot pt-1.",
            ),
            (
                ProviderAdapterV2Error::DeleteNativeThread {
                    driver: "claude".into(),
                    native_thread_id: "n-1".into(),
                    cause: None,
                },
                "Failed to delete claude native thread n-1.",
            ),
            (
                ProviderAdapterV2Error::RollbackThread {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    checkpoint_id: None,
                    cause: None,
                },
                "Failed to roll back claude provider thread pt-1.",
            ),
            (
                ProviderAdapterV2Error::ForkThread {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    cause: None,
                },
                "Failed to fork claude provider thread pt-1.",
            ),
            (
                ProviderAdapterV2Error::SteerRunUnsupported {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                },
                "claude provider thread pt-1 does not support active-run steering.",
            ),
            (
                ProviderAdapterV2Error::SteerDeclined {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    provider_turn_id: "turn-1".into(),
                },
                "",
            ),
            (
                ProviderAdapterV2Error::SteerRun {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    provider_turn_id: "turn-1".into(),
                    cause: None,
                },
                "Failed to steer active run turn-1 on claude provider thread pt-1.",
            ),
            (
                ProviderAdapterV2Error::Interrupt {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    provider_turn_id: "turn-1".into(),
                    cause: None,
                },
                "Failed to interrupt claude provider turn turn-1.",
            ),
            (
                ProviderAdapterV2Error::InterruptTimeout {
                    driver: "claude".into(),
                    provider_thread_id: "pt-1".into(),
                    provider_turn_id: "turn-1".into(),
                    timeout_ms: 5000.0,
                },
                "The claude provider did not confirm stopping turn turn-1 within 5000 ms.",
            ),
            (
                ProviderAdapterV2Error::RuntimeRequestResponse {
                    driver: "claude".into(),
                    request_id: "req-1".into(),
                    cause: None,
                },
                "Failed to respond to claude runtime request req-1.",
            ),
            (
                ProviderAdapterV2Error::EventStream {
                    driver: "claude".into(),
                    provider_session_id: "s-1".into(),
                    detached_thread_id: None,
                    raised_by_t3: None,
                    cause: None,
                },
                "Failed while streaming claude provider session s-1 events.",
            ),
            (
                ProviderAdapterV2Error::Protocol {
                    driver: "claude".into(),
                    detail: "missing result".into(),
                    reason: None,
                    payload: None,
                    cause: None,
                },
                "claude provider protocol error: missing result.",
            ),
            (
                ProviderAdapterV2Error::SessionStopped {
                    driver: "claude".into(),
                },
                "No running claude session owns this thread.",
            ),
            (
                ProviderAdapterV2Error::Interrupted,
                "All fibers interrupted without error.",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected, "tag {}", error.tag());
        }
    }

    #[test]
    fn serialized_errors_feed_provider_failure_categorization() {
        let turn_start = serde_json::to_value(ProviderAdapterV2Error::TurnStart {
            driver: "claude".into(),
            thread_id: "t-1".into(),
            provider_thread_id: "pt-1".into(),
            run_id: "run-1".into(),
            cause: None,
            refused_before_prompt: None,
        })
        .unwrap();
        assert_eq!(known_provider_failure_message(Some(&turn_start)), None);
        assert!(
            curated_cause_messages(Some(&turn_start))
                .category
                .unwrap()
                .contains("could not start this turn")
        );

        let wrap = json!({
            "_tag": "ProviderAdapterTurnStartError",
            "cause": serde_json::to_value(ProviderAdapterV2Error::Protocol {
                driver: "claude".into(),
                detail: "blocked".into(),
                reason: Some(ProviderAdapterFailureReason::PreviousTurnActive),
                payload: None,
                cause: None,
            })
            .unwrap()
        });
        assert!(
            curated_cause_messages(Some(&wrap))
                .category
                .unwrap()
                .contains("previous turn")
        );
    }
}
