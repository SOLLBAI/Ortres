#![allow(dead_code)]
// `ProviderAdapterV2Error` is part of the adapter contract and is over the limit.
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/orchestration-v2/RuntimeRequestService.ts`: delivers the answer of a
//! resolved runtime request to the live session that asked.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderApprovalDecision,
};
use ortres_store::control_reads::ControlReadError;
use ortres_store::control_reads::single_records::get_runtime_request;
use serde_json::{Value, json};

use crate::provider_session_manager::ProviderSessionManagerV2Shape;
use crate::run_execution_service::RunExecutionCause;
use crate::sql_client::SqlClient;

/// `RuntimeRequestResponseExecutionError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeRequestFailureReason {
    RequestMissing,
    RequestNotReady,
    RequestNotResumable,
    ProviderSessionNotActive,
    UnexpectedFailure,
}

impl RuntimeRequestFailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequestMissing => "request-missing",
            Self::RequestNotReady => "request-not-ready",
            Self::RequestNotResumable => "request-not-resumable",
            Self::ProviderSessionNotActive => "provider-session-not-active",
            Self::UnexpectedFailure => "unexpected-failure",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeRequestResponseExecutionError {
    pub reason: RuntimeRequestFailureReason,
    pub thread_id: String,
    pub provider_session_id: String,
    pub request_id: String,
    pub cause: Option<RunExecutionCause>,
}

impl RuntimeRequestResponseExecutionError {
    pub const TAG: &'static str = "RuntimeRequestResponseExecutionError";
}

impl fmt::Display for RuntimeRequestResponseExecutionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            thread_id,
            provider_session_id,
            request_id,
            ..
        } = self;
        match self.reason {
            RuntimeRequestFailureReason::RequestMissing => write!(
                formatter,
                "Runtime request {request_id} no longer exists on thread {thread_id}."
            ),
            RuntimeRequestFailureReason::RequestNotReady => write!(
                formatter,
                "Runtime request {request_id} on thread {thread_id} is not ready for response execution."
            ),
            RuntimeRequestFailureReason::RequestNotResumable => write!(
                formatter,
                "Runtime request {request_id} on thread {thread_id} is not resumable on provider session {provider_session_id}."
            ),
            RuntimeRequestFailureReason::ProviderSessionNotActive => write!(
                formatter,
                "Provider session {provider_session_id} is not active for runtime request {request_id} on thread {thread_id}."
            ),
            RuntimeRequestFailureReason::UnexpectedFailure => write!(
                formatter,
                "Failed to respond to runtime request {request_id} on thread {thread_id} via provider session {provider_session_id}."
            ),
        }
    }
}

impl std::error::Error for RuntimeRequestResponseExecutionError {}

/// A store failure as the `cause` of a service's error.
pub(crate) fn control_read_cause(error: &ControlReadError) -> RunExecutionCause {
    let (tag, thread_id) = match error {
        ControlReadError::ThreadNotFound(error) => {
            ("ProjectionStoreThreadNotFoundError", &error.thread_id)
        }
        ControlReadError::Read(error) => ("ProjectionStoreReadError", &error.thread_id),
    };
    RunExecutionCause(json!({ "_tag": tag, "threadId": thread_id, "message": error.to_string() }))
}

/// The read of `ProjectionStoreV2` this service needs.
pub trait RuntimeRequestProjections: Send + Sync {
    fn get_runtime_request<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, ControlReadError>>;
}

impl RuntimeRequestProjections for SqlClient {
    fn get_runtime_request<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, ControlReadError>> {
        Box::pin(
            self.read(move |connection| get_runtime_request(connection, thread_id, request_id)),
        )
    }
}

/// The input of `respond`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RuntimeRequestRespondInput {
    pub thread_id: String,
    pub provider_session_id: String,
    pub request_id: String,
    pub decision: Option<ProviderApprovalDecision>,
    pub feedback: Option<String>,
    pub answers: Option<Value>,
}

/// `RuntimeRequestServiceV2Shape`.
pub trait RuntimeRequestServiceV2Shape: Send + Sync {
    fn respond(
        &self,
        input: RuntimeRequestRespondInput,
    ) -> BoxFuture<'_, Result<(), RuntimeRequestResponseExecutionError>>;
}

/// `RuntimeRequestServiceV2`.
pub struct RuntimeRequestServiceV2 {
    projections: Arc<dyn RuntimeRequestProjections>,
    sessions: Arc<dyn ProviderSessionManagerV2Shape>,
}

/// `layer`.
pub fn layer(
    projections: Arc<dyn RuntimeRequestProjections>,
    sessions: Arc<dyn ProviderSessionManagerV2Shape>,
) -> RuntimeRequestServiceV2 {
    RuntimeRequestServiceV2 {
        projections,
        sessions,
    }
}

impl RuntimeRequestServiceV2 {
    async fn deliver(
        &self,
        input: &RuntimeRequestRespondInput,
    ) -> Result<(), (RuntimeRequestFailureReason, Option<RunExecutionCause>)> {
        use RuntimeRequestFailureReason as Reason;

        let unexpected = |cause| (Reason::UnexpectedFailure, Some(cause));
        let request = self
            .projections
            .get_runtime_request(&input.thread_id, &input.request_id)
            .await
            .map_err(|error| unexpected(control_read_cause(&error)))?
            .ok_or((Reason::RequestMissing, None))?;
        // Dispatch persists resolution before this effect runs; pending requests are not executable.
        if request["status"] != "resolved" {
            return Err((Reason::RequestNotReady, None));
        }
        let capability = &request["responseCapability"];
        if capability["type"] != "live"
            || capability["providerSessionId"] != input.provider_session_id.as_str()
        {
            return Err((Reason::RequestNotResumable, None));
        }
        let session = self
            .sessions
            .get(&input.provider_session_id)
            .await
            .map_err(|error| unexpected(error.to_cause()))?
            .ok_or((Reason::ProviderSessionNotActive, None))?;
        session
            .respond_to_runtime_request(ProviderAdapterV2RuntimeRequestResponseInput {
                request_id: input.request_id.clone(),
                decision: input.decision,
                feedback: input.feedback.clone(),
                answers: input.answers.clone(),
            })
            .await
            .map_err(|error| unexpected(RunExecutionCause(error.to_cause())))
    }
}

impl RuntimeRequestServiceV2Shape for RuntimeRequestServiceV2 {
    fn respond(
        &self,
        input: RuntimeRequestRespondInput,
    ) -> BoxFuture<'_, Result<(), RuntimeRequestResponseExecutionError>> {
        Box::pin(async move {
            let delivered = self.deliver(&input).await;
            delivered.map_err(|(reason, cause)| RuntimeRequestResponseExecutionError {
                reason,
                thread_id: input.thread_id,
                provider_session_id: input.provider_session_id,
                request_id: input.request_id,
                cause,
            })
        })
    }
}

#[cfg(test)]
#[path = "runtime_request_service_tests.rs"]
pub(crate) mod tests;
