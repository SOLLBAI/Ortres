#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `selectAcpAgentAuthMethod`, `isAcpAuthenticationRequired`, `withStartupTimeout` and the
//! decision and messages of `authenticateAfterRequired` in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};

use crate::acp_session_config::js_trim;
use crate::server_acp_session_router::AcpError;

const AUTHENTICATION_REQUIRED_ERROR_CODE: i64 = -32000;

/// `AcpTransportError` with `operation: "call-rpc"`.
fn call_rpc_error(method: &str, detail: &str) -> AcpError {
    AcpError::transport_operation(Some("call-rpc"), Some(method), Some(detail), None, "")
}

fn text<'a>(method: &'a Value, key: &str) -> Option<&'a str> {
    method.get(key).and_then(Value::as_str)
}

/// Only the id and type: the rest of a method can hold environment values or other secrets, and
/// the cause of an `AcpError` is logged.
fn loggable_auth_method(method: &Value) -> Value {
    let mut loggable = json!({ "id": method["id"] });
    if let Some(method_type) = method.get("type") {
        loggable["type"] = method_type.clone();
    }
    loggable
}

/// `selectAcpAgentAuthMethod`. `auth_methods` is the normalized `authMethods` of `initialize`.
pub fn select_acp_agent_auth_method<'a>(
    auth_methods: Option<&'a [Value]>,
    preferred_method_id: Option<&str>,
) -> Option<&'a Value> {
    let mut auth_methods = auth_methods?.iter();
    match preferred_method_id.map(js_trim).filter(|id| !id.is_empty()) {
        Some(preferred) => auth_methods.find(|method| text(method, "id") == Some(preferred)),
        None => auth_methods
            .find(|method| text(method, "type").is_none_or(|method_type| method_type == "agent")),
    }
}

/// `isAcpAuthenticationRequired`.
pub fn is_acp_authentication_required(error: &AcpError) -> bool {
    error.tag() == "AcpRequestError" && error.code == AUTHENTICATION_REQUIRED_ERROR_CODE
}

/// Effect's `Duration.format`.
pub fn format_duration(duration: Duration) -> String {
    if duration.is_zero() {
        return "0".to_owned();
    }
    let seconds = duration.as_secs();
    let nanos = duration.subsec_nanos();
    [
        (seconds / 86_400, "d"),
        (seconds / 3_600 % 24, "h"),
        (seconds / 60 % 60, "m"),
        (seconds % 60, "s"),
        (u64::from(nanos / 1_000_000), "ms"),
        (u64::from(nanos % 1_000_000), "ns"),
    ]
    .into_iter()
    .filter(|(amount, _)| *amount != 0)
    .map(|(amount, unit)| format!("{amount}{unit}"))
    .collect::<Vec<_>>()
    .join(" ")
}

/// The sign-in that `authenticateAfterRequired` chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAuthenticationAttempt {
    /// The `methodId` of the `authenticate` request.
    pub method_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
}

/// The decision of `authenticateAfterRequired`. Gives `auth_required_error` back when there is no
/// method to sign in with.
pub fn plan_authentication_after_required(
    auth_method_id: Option<&str>,
    auth_methods: Option<&[Value]>,
    auth_required_error: AcpError,
) -> Result<AcpAuthenticationAttempt, AcpError> {
    let configured = auth_method_id.map(js_trim).filter(|id| !id.is_empty());
    let auth_method = select_acp_agent_auth_method(auth_methods, configured);
    if let (Some(configured), Some(auth_methods), None) = (configured, auth_methods, auth_method) {
        let methods: Vec<Value> = auth_methods.iter().map(loggable_auth_method).collect();
        return Err(AcpError::transport(
            &format!(
                "ACP agent did not advertise configured authentication method \"{configured}\""
            ),
            json!({ "configuredAuthMethodId": configured, "authMethods": methods }).to_string(),
        ));
    }
    if let Some(auth_method) = auth_method
        && let Some(method_type) = text(auth_method, "type")
        && method_type != "agent"
    {
        return Err(AcpError::transport(
            &format!(
                "ACP authentication method \"{}\" requires {method_type} authentication, which cannot run inside a headless provider session",
                text(auth_method, "id").unwrap_or_default()
            ),
            loggable_auth_method(auth_method).to_string(),
        ));
    }

    let method_id = auth_method
        .and_then(|method| text(method, "id"))
        .or(configured)
        .filter(|id| !id.is_empty());
    let Some(method_id) = method_id else {
        return Err(auth_required_error);
    };
    let field = |key| {
        auth_method
            .and_then(|method| text(method, key))
            .map(str::to_owned)
    };
    Ok(AcpAuthenticationAttempt {
        method_id: method_id.to_owned(),
        name: field("name"),
        description: field("description"),
    })
}

/// `withStartupTimeout`.
pub async fn with_startup_timeout<T>(
    method: &str,
    startup_timeout: Duration,
    request: impl Future<Output = Result<T, AcpError>>,
) -> Result<T, AcpError> {
    tokio::time::timeout(startup_timeout, request)
        .await
        .unwrap_or_else(|_| {
            Err(call_rpc_error(
                method,
                &format!("{method} timed out waiting for RPC response"),
            ))
        })
}

/// The time limit of the `authenticate` request in `authenticateAfterRequired`. An agent that is
/// not signed in may wait for a login in a terminal no one sees, so the error says what to do.
pub async fn with_authentication_timeout<T>(
    attempt: &AcpAuthenticationAttempt,
    startup_timeout: Duration,
    request: impl Future<Output = Result<T, AcpError>>,
) -> Result<T, AcpError> {
    tokio::time::timeout(startup_timeout, request)
        .await
        .unwrap_or_else(|_| Err(authentication_timeout_error(attempt, startup_timeout)))
}

fn authentication_timeout_error(
    attempt: &AcpAuthenticationAttempt,
    startup_timeout: Duration,
) -> AcpError {
    let name = attempt.name.as_deref().unwrap_or(&attempt.method_id);
    let hint = match attempt.description.as_deref().filter(|it| !it.is_empty()) {
        Some(description) => format!(" {description}, then try again."),
        None => " Sign in to it in a terminal, then try again.".to_owned(),
    };
    call_rpc_error(
        "authenticate",
        &format!(
            "The agent asked to sign in (\"{name}\") and did not finish within {}.{hint}",
            format_duration(startup_timeout)
        ),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::future::{pending, ready};

    use pretty_assertions::assert_eq;

    use super::*;

    fn auth_required() -> AcpError {
        AcpError {
            code: AUTHENTICATION_REQUIRED_ERROR_CODE,
            ..AcpError::invalid_params("Authentication required")
        }
    }

    fn plan(
        configured: Option<&str>,
        methods: Option<&[Value]>,
    ) -> Result<AcpAuthenticationAttempt, AcpError> {
        plan_authentication_after_required(configured, methods, auth_required())
    }

    fn selected<'a>(methods: &'a [Value], preferred: Option<&str>) -> Option<&'a str> {
        select_acp_agent_auth_method(Some(methods), preferred).and_then(|method| text(method, "id"))
    }

    // apps/server/src/provider/acp/AcpJsonRpcConnection.test.ts:596
    #[test]
    fn selects_explicit_or_agent_managed_authentication_without_choosing_terminal_auth() {
        let methods = [
            json!({ "id": "browser", "name": "Browser", "type": "terminal" }),
            json!({ "id": "api-key", "name": "API key", "type": "agent" }),
        ];
        assert_eq!(selected(&methods, None), Some("api-key"));
        assert_eq!(selected(&methods, Some("browser")), Some("browser"));
        assert_eq!(selected(&methods, Some("missing")), None);
    }

    #[test]
    fn trims_the_preferred_method_and_accepts_a_method_without_a_type() {
        let methods = [
            json!({ "id": "env", "type": "env_var" }),
            json!({ "id": "untyped" }),
        ];
        assert_eq!(selected(&methods, Some(" env ")), Some("env"));
        assert_eq!(selected(&methods, Some("\u{feff}untyped")), Some("untyped"));
        assert_eq!(selected(&methods, Some("  ")), Some("untyped"));
        assert_eq!(select_acp_agent_auth_method(None, Some("env")), None);
    }

    #[test]
    fn only_a_request_error_with_the_code_requires_authentication() {
        assert!(is_acp_authentication_required(&auth_required()));
        assert!(!is_acp_authentication_required(&AcpError::invalid_params(
            "Invalid params"
        )));
        let mut transport = AcpError::transport("closed", "closed");
        transport.code = AUTHENTICATION_REQUIRED_ERROR_CODE;
        assert!(!is_acp_authentication_required(&transport));
    }

    #[test]
    fn formats_durations_like_effect() {
        assert_eq!(format_duration(Duration::ZERO), "0");
        assert_eq!(format_duration(Duration::from_secs(90)), "1m 30s");
        assert_eq!(format_duration(Duration::from_millis(300)), "300ms");
        assert_eq!(format_duration(Duration::new(1, 1_000_001)), "1s 1ms 1ns");
        assert_eq!(
            format_duration(Duration::from_secs(2 * 86_400 + 3 * 3_600 + 4 * 60 + 5)),
            "2d 3h 4m 5s"
        );
        assert_eq!(format_duration(Duration::new(0, 999_999)), "999999ns");
    }

    #[test]
    fn plans_the_configured_or_the_first_agent_method() {
        let methods = [
            json!({ "id": "env", "type": "env_var" }),
            json!({ "id": "login", "name": "Login", "description": "Log in", "type": "agent" }),
        ];
        let login = AcpAuthenticationAttempt {
            method_id: "login".to_owned(),
            name: Some("Login".to_owned()),
            description: Some("Log in".to_owned()),
        };
        assert_eq!(plan(Some(" login "), Some(&methods)), Ok(login.clone()));
        assert_eq!(plan(None, Some(&methods)), Ok(login));
    }

    #[test]
    fn uses_the_configured_method_when_the_agent_lists_none() {
        assert_eq!(
            plan(Some(" configured "), None),
            Ok(AcpAuthenticationAttempt {
                method_id: "configured".to_owned(),
                name: None,
                description: None,
            })
        );
    }

    #[test]
    fn gives_the_auth_required_error_back_without_a_method() {
        assert_eq!(plan(None, None), Err(auth_required()));
        assert_eq!(plan(Some(" "), Some(&[])), Err(auth_required()));
        let terminal_only = [json!({ "id": "browser", "type": "terminal" })];
        assert_eq!(plan(None, Some(&terminal_only)), Err(auth_required()));
    }

    #[test]
    fn rejects_a_configured_method_the_agent_does_not_offer() {
        let methods = [json!({ "id": "login", "_meta": { "token": "hidden" } })];
        let error = plan(Some("missing"), Some(&methods)).unwrap_err();
        assert_eq!(error.tag(), "AcpTransportError");
        assert_eq!(
            error.to_string(),
            "ACP transport operation failed: ACP agent did not advertise configured authentication method \"missing\"."
        );
        assert_eq!(
            error.cause.as_deref(),
            Some(r#"{"configuredAuthMethodId":"missing","authMethods":[{"id":"login"}]}"#)
        );
        assert!(plan(Some("missing"), Some(&[])).is_err());
    }

    #[test]
    fn rejects_a_method_that_needs_a_terminal_or_an_environment_value() {
        let methods = [json!({
            "id": "env",
            "type": "env_var",
            "vars": [{ "name": "KEY", "label": "hidden" }],
        })];
        let error = plan(Some("env"), Some(&methods)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ACP transport operation failed: ACP authentication method \"env\" requires env_var authentication, which cannot run inside a headless provider session."
        );
        assert_eq!(
            error.cause.as_deref(),
            Some(r#"{"id":"env","type":"env_var"}"#)
        );
    }

    #[tokio::test]
    async fn a_startup_request_keeps_its_result_or_times_out() {
        let limit = Duration::from_secs(60);
        assert_eq!(
            with_startup_timeout("initialize", limit, ready(Ok(42))).await,
            Ok(42)
        );
        assert_eq!(
            with_startup_timeout::<()>("initialize", limit, ready(Err(auth_required()))).await,
            Err(auth_required())
        );
        let error = with_startup_timeout::<()>("session/new", Duration::ZERO, pending())
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "AcpTransportError");
        assert_eq!(error.method.as_deref(), Some("session/new"));
        assert_eq!(error.operation.as_deref(), Some("call-rpc"));
        assert_eq!(
            error.to_string(),
            "ACP transport operation call-rpc failed for method session/new: session/new timed out waiting for RPC response."
        );
    }

    // packages/provider-acp/src/server/AcpSessionRuntime.authTimeout.test.ts:39 (message)
    #[test]
    fn gives_up_on_a_sign_in_that_never_finishes_and_says_how_to_sign_in() {
        let methods = [json!({
            "id": "kilo-login",
            "name": "Login with Kilo",
            "description": "Run kilo auth login in the terminal",
        })];
        let attempt = plan(None, Some(&methods)).unwrap();
        assert_eq!(
            authentication_timeout_error(&attempt, Duration::from_millis(300)).to_string(),
            "ACP transport operation call-rpc failed for method authenticate: The agent asked to sign in (\"Login with Kilo\") and did not finish within 300ms. Run kilo auth login in the terminal, then try again."
        );
    }

    #[tokio::test]
    async fn a_sign_in_without_a_description_points_to_a_terminal() {
        let attempt = plan(Some("kilo-login"), None).unwrap();
        let limit = Duration::from_secs(60);
        assert_eq!(
            with_authentication_timeout(&attempt, limit, ready(Ok(()))).await,
            Ok(())
        );
        let error = with_authentication_timeout::<()>(&attempt, Duration::ZERO, pending())
            .await
            .unwrap_err();
        assert_eq!(error.method.as_deref(), Some("authenticate"));
        assert_eq!(
            error.to_string(),
            "ACP transport operation call-rpc failed for method authenticate: The agent asked to sign in (\"kilo-login\") and did not finish within 0. Sign in to it in a terminal, then try again."
        );
    }
}
