#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/mcpApps/McpSignIn.ts`.

use std::fmt;
use std::sync::Arc;

use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Error;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpSignIn, ProviderAdapterV2McpSignInCompleteInput,
    ProviderAdapterV2McpSignInError, ProviderAdapterV2McpSignInStartInput, ProviderMcpSignInError,
};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::thread_management_input::{LiveProviderSessions, ThreadManagement};

/// One of an agent's MCP servers, in the thread whose session asked for a sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMcpSignInStartInput {
    pub thread_id: String,
    pub provider_thread_id: String,
    pub server: String,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMcpSignInStartResult {
    /// The page to approve the sign-in on; `None` when the server needs none any more.
    pub authorization_url: Option<String>,
    /// The environment's time when it found the server already signed in.
    pub signed_in_at: Option<String>,
}

impl fmt::Debug for ProviderMcpSignInStartResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderMcpSignInStartResult")
            .field("signed_in_at", &self.signed_in_at)
            .finish_non_exhaustive()
    }
}

/// No `Debug`: the callback URL carries the sign-in code.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMcpSignInCompleteInput {
    #[serde(flatten)]
    pub target: ProviderMcpSignInStartInput,
    /// The address the browser was sent to after approving, usually a localhost page.
    pub callback_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMcpSignInCompleteResult {
    /// The environment's time, so a later notice that needs a sign-in again offers one.
    pub signed_in_at: String,
}

/// What stops a step, before the caller is told. No `Debug`: a cause can echo URLs or tokens.
enum SignInFailure {
    SignIn(ProviderMcpSignInError),
    Adapter(ProviderAdapterV2Error),
    Orchestrator(OrchestratorError),
    Sessions(ProviderSessionManagerV2Error),
}

impl From<ProviderAdapterV2McpSignInError> for SignInFailure {
    fn from(error: ProviderAdapterV2McpSignInError) -> Self {
        match error {
            ProviderAdapterV2McpSignInError::SignIn(error) => Self::SignIn(error),
            ProviderAdapterV2McpSignInError::Adapter(error) => Self::Adapter(error),
        }
    }
}

impl From<OrchestratorError> for SignInFailure {
    fn from(error: OrchestratorError) -> Self {
        Self::Orchestrator(error)
    }
}

impl From<ProviderSessionManagerV2Error> for SignInFailure {
    fn from(error: ProviderSessionManagerV2Error) -> Self {
        Self::Sessions(error)
    }
}

fn fail(server: &str, detail: &str) -> ProviderMcpSignInError {
    ProviderMcpSignInError {
        server: server.to_owned(),
        detail: detail.to_owned(),
    }
}

fn stopped(server: &str) -> ProviderMcpSignInError {
    fail(
        server,
        "The agent session has ended. Send a message, then sign in again.",
    )
}

/// Adapter and lookup failures can echo URLs or tokens, so callers see only a generic line.
fn to_sign_in_error(
    input: &ProviderMcpSignInStartInput,
    detail: &str,
    failure: SignInFailure,
) -> ProviderMcpSignInError {
    let tag = match failure {
        SignInFailure::SignIn(error) => return error,
        SignInFailure::Adapter(ProviderAdapterV2Error::SessionStopped { .. }) => {
            return stopped(&input.server);
        }
        SignInFailure::Adapter(error) => error.tag(),
        SignInFailure::Orchestrator(error) => error.tag(),
        SignInFailure::Sessions(error) => error.tag(),
    };
    tracing::warn!(
        threadId = %input.thread_id,
        server = %input.server,
        cause = tag,
        "mcp-sign-in.failed"
    );
    fail(&input.server, detail)
}

/// Signs an agent's MCP server in through the session that reported it needs one. Agents keep the
/// credential themselves, so this never starts a session.
pub struct McpSignIn {
    pub thread_management: Arc<dyn ThreadManagement>,
    pub provider_sessions: Arc<dyn LiveProviderSessions>,
    /// Epoch milliseconds.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl McpSignIn {
    async fn resolve(
        &self,
        input: &ProviderMcpSignInStartInput,
    ) -> Result<(Value, Arc<dyn ProviderAdapterV2McpSignIn>), SignInFailure> {
        let projection = self
            .thread_management
            .get_thread_records(
                &input.thread_id,
                &[ProjectionRecordField::ProviderThreads],
                ProjectionRecordFilter::default(),
            )
            .await?;
        let ended = || SignInFailure::SignIn(stopped(&input.server));
        let provider_thread = projection
            .provider_threads
            .into_iter()
            .find(|candidate| {
                candidate.get("id").and_then(Value::as_str)
                    == Some(input.provider_thread_id.as_str())
            })
            .ok_or_else(ended)?;
        let provider_session_id = provider_thread
            .get("providerSessionId")
            .and_then(Value::as_str)
            .ok_or_else(ended)?;
        let runtime = self
            .provider_sessions
            .get(provider_session_id)
            .await?
            .ok_or_else(ended)?;
        let mcp_sign_in = runtime.mcp_sign_in().ok_or_else(|| {
            SignInFailure::SignIn(fail(
                &input.server,
                "This agent can't sign MCP servers in from Ortres.",
            ))
        })?;
        Ok((provider_thread, mcp_sign_in))
    }

    async fn start_in_session(
        &self,
        input: &ProviderMcpSignInStartInput,
    ) -> Result<ProviderMcpSignInStartResult, SignInFailure> {
        let (provider_thread, mcp_sign_in) = self.resolve(input).await?;
        let started = mcp_sign_in
            .start(ProviderAdapterV2McpSignInStartInput {
                provider_thread,
                server: input.server.clone(),
            })
            .await?;
        let signed_in_at = started
            .authorization_url
            .is_none()
            .then(|| format_iso_millis((self.now)()));
        Ok(ProviderMcpSignInStartResult {
            authorization_url: started.authorization_url,
            signed_in_at,
        })
    }

    async fn complete_in_session(
        &self,
        input: &ProviderMcpSignInStartInput,
        callback_url: String,
    ) -> Result<ProviderMcpSignInCompleteResult, SignInFailure> {
        let (provider_thread, mcp_sign_in) = self.resolve(input).await?;
        mcp_sign_in
            .complete(ProviderAdapterV2McpSignInCompleteInput {
                provider_thread,
                server: input.server.clone(),
                callback_url,
            })
            .await?;
        Ok(ProviderMcpSignInCompleteResult {
            signed_in_at: format_iso_millis((self.now)()),
        })
    }

    pub async fn start(
        &self,
        input: ProviderMcpSignInStartInput,
    ) -> Result<ProviderMcpSignInStartResult, ProviderMcpSignInError> {
        self.start_in_session(&input).await.map_err(|failure| {
            let detail = format!("Couldn't start the sign-in to {}.", input.server);
            to_sign_in_error(&input, &detail, failure)
        })
    }

    pub async fn complete(
        &self,
        input: ProviderMcpSignInCompleteInput,
    ) -> Result<ProviderMcpSignInCompleteResult, ProviderMcpSignInError> {
        let ProviderMcpSignInCompleteInput {
            target,
            callback_url,
        } = input;
        self.complete_in_session(&target, callback_url)
            .await
            .map_err(|failure| {
                let detail = format!("Couldn't finish the sign-in to {}.", target.server);
                to_sign_in_error(&target, &detail, failure)
            })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use futures::FutureExt;
    use futures::future::BoxFuture;
    use ortres_orchestration::orchestrator::OrchestratorV2DispatchResult;
    use ortres_orchestration::run_execution_service::RunExecutionCause;
    use ortres_orchestration::thread_management_service::ThreadManagementFailure;
    use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2McpSignInStartResult;
    use ortres_store::thread_records::records::ThreadRecords;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::device::device_service::test_hosts::Logged;
    use crate::mcp_apps::mcp_app_requests::tests::{Runtime, Sessions};
    use crate::thread_management_input::LiveProviderSession;

    const TOKEN: &str = "secret-token-4f2a";
    const NOW_MS: i64 = 1_767_225_600_000;
    const NOW: &str = "2026-01-01T00:00:00.000Z";
    const ENDED: &str = "The agent session has ended. Send a message, then sign in again.";

    struct Threads {
        provider_thread: Value,
        broken: bool,
    }

    impl ThreadManagement for Threads {
        fn get_thread_records<'a>(
            &'a self,
            thread_id: &'a str,
            _: &'a [ProjectionRecordField],
            _: ProjectionRecordFilter,
        ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
            let answer = if self.broken {
                Err(OrchestratorError::Projection {
                    thread_id: thread_id.to_owned(),
                    cause: Some(TOKEN.into()),
                })
            } else {
                Ok(ThreadRecords {
                    provider_threads: vec![self.provider_thread.clone()],
                    ..ThreadRecords::default()
                })
            };
            futures::future::ready(answer).boxed()
        }

        fn dispatch<'a>(
            &'a self,
            _: &'a Value,
        ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
            panic!("unused dispatch")
        }
    }

    struct SignIn {
        authorization_url: Option<String>,
        failure: Option<ProviderAdapterV2McpSignInError>,
        callbacks: Mutex<Vec<(String, String)>>,
    }

    impl SignIn {
        fn answering(authorization_url: Option<&str>) -> Self {
            Self {
                authorization_url: authorization_url.map(str::to_owned),
                failure: None,
                callbacks: Mutex::default(),
            }
        }

        fn failing(failure: impl Into<ProviderAdapterV2McpSignInError>) -> Self {
            Self {
                failure: Some(failure.into()),
                ..Self::answering(None)
            }
        }
    }

    impl ProviderAdapterV2McpSignIn for SignIn {
        fn start(
            &self,
            _: ProviderAdapterV2McpSignInStartInput,
        ) -> BoxFuture<
            'static,
            Result<ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpSignInError>,
        > {
            let answer = match &self.failure {
                Some(failure) => Err(failure.clone()),
                None => Ok(ProviderAdapterV2McpSignInStartResult {
                    authorization_url: self.authorization_url.clone(),
                }),
            };
            futures::future::ready(answer).boxed()
        }

        fn complete(
            &self,
            input: ProviderAdapterV2McpSignInCompleteInput,
        ) -> BoxFuture<'static, Result<(), ProviderAdapterV2McpSignInError>> {
            let mut callbacks = self.callbacks.lock().unwrap();
            callbacks.push((input.server, input.callback_url));
            let answer = self.failure.clone().map_or(Ok(()), Err);
            futures::future::ready(answer).boxed()
        }
    }

    fn provider_thread() -> Value {
        json!({"id": "provider-thread", "providerSessionId": "provider-session"})
    }

    fn service_with(
        provider_thread: Value,
        broken: bool,
        sessions: LiveProviderSession,
    ) -> McpSignIn {
        McpSignIn {
            thread_management: Arc::new(Threads {
                provider_thread,
                broken,
            }),
            provider_sessions: Arc::new(Sessions(sessions)),
            now: Arc::new(|| NOW_MS),
        }
    }

    fn live(mcp_sign_in: Option<Arc<dyn ProviderAdapterV2McpSignIn>>) -> LiveProviderSession {
        Ok(Some(Arc::new(Runtime {
            mcp_sign_in,
            ..Runtime::default()
        })))
    }

    fn service(sign_in: SignIn) -> McpSignIn {
        service_with(provider_thread(), false, live(Some(Arc::new(sign_in))))
    }

    fn target() -> ProviderMcpSignInStartInput {
        ProviderMcpSignInStartInput {
            thread_id: "thread".to_owned(),
            provider_thread_id: "provider-thread".to_owned(),
            server: "linear".to_owned(),
        }
    }

    fn callback() -> ProviderMcpSignInCompleteInput {
        ProviderMcpSignInCompleteInput {
            target: target(),
            callback_url: format!("http://localhost/callback?code={TOKEN}"),
        }
    }

    fn open_failure() -> ProviderAdapterV2Error {
        ProviderAdapterV2Error::OpenSession {
            driver: "claudeAgent".to_owned(),
            provider_session_id: "provider-session".to_owned(),
            requires_sign_in: None,
            cause: Some(Box::new(json!({"message": TOKEN}))),
        }
    }

    #[tokio::test]
    async fn start_gives_the_page_to_approve_on() {
        let service = service(SignIn::answering(Some("https://auth.example/approve")));
        let result = service.start(target()).await.unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({"authorizationUrl": "https://auth.example/approve", "signedInAt": null})
        );
    }

    #[tokio::test]
    async fn start_dates_a_server_that_is_already_signed_in() {
        let service = service(SignIn::answering(None));
        let result = service.start(target()).await.unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            json!({"authorizationUrl": null, "signedInAt": NOW})
        );
    }

    #[tokio::test]
    async fn complete_passes_the_callback_url_on_and_dates_the_sign_in() {
        let sign_in = Arc::new(SignIn::answering(None));
        let service = service_with(provider_thread(), false, live(Some(sign_in.clone())));
        let result = service.complete(callback()).await.unwrap();
        assert_eq!(result.signed_in_at, NOW);
        assert_eq!(
            *sign_in.callbacks.lock().unwrap(),
            [("linear".to_owned(), callback().callback_url)]
        );
    }

    #[tokio::test]
    async fn a_missing_session_has_ended() {
        for (thread, sessions) in [
            (
                json!({"id": "another", "providerSessionId": "s"}),
                live(None),
            ),
            (json!({"id": "provider-thread"}), live(None)),
            (
                json!({"id": "provider-thread", "providerSessionId": null}),
                live(None),
            ),
            (provider_thread(), Ok(None)),
        ] {
            let service = service_with(thread, false, sessions);
            let error = service.start(target()).await.unwrap_err();
            assert_eq!(error, fail("linear", ENDED));
        }
    }

    #[tokio::test]
    async fn an_agent_without_mcp_sign_in_says_so() {
        let service = service_with(provider_thread(), false, live(None));
        let error = service.complete(callback()).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "This agent can't sign MCP servers in from Ortres."
        );
    }

    #[tokio::test]
    async fn the_adapters_own_sign_in_error_passes_through() {
        let refused = fail("linear", "Approve the sign-in first.");
        let service = service(SignIn::failing(refused.clone()));
        assert_eq!(service.start(target()).await.unwrap_err(), refused);
        assert_eq!(service.complete(callback()).await.unwrap_err(), refused);
    }

    #[tokio::test]
    async fn a_stopped_session_has_ended() {
        let service = service(SignIn::failing(ProviderAdapterV2Error::SessionStopped {
            driver: "claudeAgent".to_owned(),
        }));
        let error = service.complete(callback()).await.unwrap_err();
        assert_eq!(error, fail("linear", ENDED));
    }

    #[tokio::test]
    async fn any_other_failure_becomes_the_generic_line() {
        let service = service(SignIn::failing(open_failure()));
        assert_eq!(
            service.start(target()).await.unwrap_err().to_string(),
            "Couldn't start the sign-in to linear."
        );
        assert_eq!(
            service.complete(callback()).await.unwrap_err().to_string(),
            "Couldn't finish the sign-in to linear."
        );
    }

    #[tokio::test]
    async fn an_unknown_provider_thread_has_ended() {
        let service = service(SignIn::answering(None));
        let mut unknown = target();
        unknown.provider_thread_id = "gone".to_owned();
        let error = service.start(unknown).await.unwrap_err();
        assert_eq!(error, fail("linear", ENDED));
    }

    #[tokio::test]
    async fn a_failure_never_shows_the_token_its_cause_holds() {
        let logged = Logged::default();
        let _subscriber = tracing::subscriber::set_default(logged.clone());
        let lookup = ProviderSessionManagerV2Error::Lookup {
            provider_session_id: "provider-session".to_owned(),
            cause: Some(RunExecutionCause(json!({"message": TOKEN}))),
        };
        let mut seen = String::new();
        for service in [
            service(SignIn::failing(open_failure())),
            service_with(provider_thread(), false, Err(lookup)),
            service_with(provider_thread(), true, Ok(None)),
        ] {
            let error = service.complete(callback()).await.unwrap_err();
            seen.push_str(&format!(
                "{error} {error:?} {}",
                serde_json::to_string(&error).unwrap()
            ));
        }
        let page = format!("https://auth.example/approve?state={TOKEN}");
        let started = service_with(
            provider_thread(),
            false,
            live(Some(Arc::new(SignIn::answering(Some(&page))))),
        )
        .start(target())
        .await
        .unwrap();
        seen.push_str(&format!("{started:?}"));
        let logs = logged.0.lock().unwrap().clone();
        for tag in [
            "ProviderAdapterOpenSessionError",
            "ProviderSessionLookupError",
            "OrchestratorProjectionError",
        ] {
            assert!(logs.contains(tag), "{tag} is not logged");
        }
        assert!(!seen.contains(TOKEN));
        assert!(!logs.contains(TOKEN));
    }
}
