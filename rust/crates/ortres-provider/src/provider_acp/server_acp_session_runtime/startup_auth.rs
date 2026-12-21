use std::fmt;
use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};

use crate::acp_session_config::js_trim;
use crate::server_acp_session_router::AcpError;

pub const DEFAULT_STARTUP_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
pub const AUTHENTICATION_REQUIRED_ERROR_CODE: i64 = -32000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTransportOperation {
    CallRpc,
    ReadInputStream,
    ReadProcessExitStatus,
}

impl AcpTransportOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::CallRpc => "call-rpc",
            Self::ReadInputStream => "read-input-stream",
            Self::ReadProcessExitStatus => "read-process-exit-status",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpTransportError {
    pub operation: Option<AcpTransportOperation>,
    pub method: Option<String>,
    pub detail: Option<String>,
    pub pid: Option<i64>,
    pub cause: Option<Value>,
}

impl AcpTransportError {
    pub fn new(detail: impl Into<String>) -> Self {
        Self {
            operation: None,
            method: None,
            detail: Some(detail.into()),
            pid: None,
            cause: None,
        }
    }

    pub fn call_rpc(method: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            operation: Some(AcpTransportOperation::CallRpc),
            method: Some(method.into()),
            detail: Some(detail.into()),
            pid: None,
            cause: None,
        }
    }
}

impl fmt::Display for AcpTransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let operation = self
            .operation
            .map(|operation| format!(" {}", operation.as_str()))
            .unwrap_or_default();
        let method = self
            .method
            .as_deref()
            .filter(|method| !method.is_empty())
            .map(|method| format!(" for method {method}"))
            .unwrap_or_default();
        let detail = self
            .detail
            .as_deref()
            .filter(|detail| !detail.is_empty())
            .map(|detail| format!(": {}", detail.strip_suffix('.').unwrap_or(detail)))
            .unwrap_or_default();
        write!(
            formatter,
            "ACP transport operation{operation} failed{method}{detail}."
        )
    }
}

impl std::error::Error for AcpTransportError {}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpAgentAuthMethod {
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub method_type: Option<String>,
    pub raw: Value,
}

impl AcpAgentAuthMethod {
    pub fn from_value(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let id = object
            .get("id")
            .or_else(|| object.get("methodId"))
            .and_then(Value::as_str)?;
        Some(Self {
            id: id.to_owned(),
            name: object
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            description: object
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned),
            method_type: object
                .get("type")
                .and_then(Value::as_str)
                .map(str::to_owned),
            raw: value.clone(),
        })
    }
}

pub fn parse_acp_agent_auth_methods(
    auth_methods: Option<&Value>,
) -> Option<Vec<AcpAgentAuthMethod>> {
    let auth_methods = auth_methods?.as_array()?;
    Some(
        auth_methods
            .iter()
            .filter_map(AcpAgentAuthMethod::from_value)
            .collect(),
    )
}

pub fn parse_initialize_auth_methods(initialize_result: &Value) -> Option<Vec<AcpAgentAuthMethod>> {
    parse_acp_agent_auth_methods(initialize_result.get("authMethods"))
}

pub fn select_acp_agent_auth_method<'a>(
    auth_methods: Option<&'a [AcpAgentAuthMethod]>,
    preferred_method_id: Option<&str>,
) -> Option<&'a AcpAgentAuthMethod> {
    let auth_methods = auth_methods?;
    let preferred_method_id = preferred_method_id.map(js_trim);
    if let Some(preferred_method_id) = preferred_method_id.filter(|id| !id.is_empty()) {
        return auth_methods
            .iter()
            .find(|method| method.id == preferred_method_id);
    }
    auth_methods.iter().find(|method| {
        method
            .method_type
            .as_deref()
            .is_none_or(|method_type| method_type == "agent")
    })
}

pub fn is_authentication_required(error: &AcpError) -> bool {
    error.code == AUTHENTICATION_REQUIRED_ERROR_CODE
}

pub fn should_authenticate_on_auth_required(
    error: &AcpError,
    authenticate_on_auth_required: Option<bool>,
) -> bool {
    is_authentication_required(error) && authenticate_on_auth_required != Some(false)
}

pub fn resolve_startup_timeout(startup_timeout: Option<Duration>) -> Duration {
    startup_timeout.unwrap_or(DEFAULT_STARTUP_REQUEST_TIMEOUT)
}

pub fn format_duration(duration: Duration) -> String {
    if duration.is_zero() {
        return "0".to_owned();
    }
    let total_seconds = duration.as_secs();
    let days = total_seconds / 86_400;
    let hours = (total_seconds / 3_600) % 24;
    let minutes = (total_seconds / 60) % 60;
    let seconds = total_seconds % 60;
    let millis = u64::from(duration.subsec_millis());
    let nanos = duration.subsec_nanos() % 1_000_000;
    let mut pieces = Vec::new();
    if days != 0 {
        pieces.push(format!("{days}d"));
    }
    if hours != 0 {
        pieces.push(format!("{hours}h"));
    }
    if minutes != 0 {
        pieces.push(format!("{minutes}m"));
    }
    if seconds != 0 {
        pieces.push(format!("{seconds}s"));
    }
    if millis != 0 {
        pieces.push(format!("{millis}ms"));
    }
    if nanos != 0 {
        pieces.push(format!("{nanos}ns"));
    }
    pieces.join(" ")
}

pub fn startup_request_timeout_error(method: &str) -> AcpTransportError {
    AcpTransportError::call_rpc(
        method,
        format!("{method} timed out waiting for RPC response"),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpAuthenticationAttempt {
    pub method_id: String,
    pub method: Option<AcpAgentAuthMethod>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AuthenticationAfterRequiredPlan {
    Authenticate(AcpAuthenticationAttempt),
    PropagateAuthRequired,
}

#[allow(clippy::result_large_err)]
pub fn plan_authentication_after_required(
    configured_auth_method_id: Option<&str>,
    auth_methods: Option<&[AcpAgentAuthMethod]>,
) -> Result<AuthenticationAfterRequiredPlan, AcpTransportError> {
    let configured_auth_method_id = configured_auth_method_id
        .map(js_trim)
        .filter(|id| !id.is_empty());
    let auth_method = select_acp_agent_auth_method(auth_methods, configured_auth_method_id);
    if let Some(configured_auth_method_id) = configured_auth_method_id
        && let Some(auth_methods) = auth_methods
        && auth_method.is_none()
    {
        let advertised = Value::Array(
            auth_methods
                .iter()
                .map(|method| method.raw.clone())
                .collect(),
        );
        let mut error = AcpTransportError::new(format!(
            "ACP agent did not advertise configured authentication method \"{configured_auth_method_id}\""
        ));
        error.cause = Some(json!({
            "configuredAuthMethodId": configured_auth_method_id,
            "authMethods": advertised,
        }));
        return Err(error);
    }
    if let Some(auth_method) = auth_method
        && let Some(method_type) = auth_method.method_type.as_deref()
        && method_type != "agent"
    {
        let mut error = AcpTransportError::new(format!(
            "ACP authentication method \"{}\" requires {method_type} authentication, which cannot run inside a headless provider session",
            auth_method.id
        ));
        error.cause = Some(auth_method.raw.clone());
        return Err(error);
    }

    let method_id = auth_method
        .map(|method| method.id.clone())
        .or_else(|| configured_auth_method_id.map(str::to_owned));
    let Some(method_id) = method_id.filter(|method_id| !method_id.is_empty()) else {
        return Ok(AuthenticationAfterRequiredPlan::PropagateAuthRequired);
    };
    Ok(AuthenticationAfterRequiredPlan::Authenticate(
        AcpAuthenticationAttempt {
            method_id,
            method: auth_method.cloned(),
        },
    ))
}

pub fn authenticate_timeout_error(
    attempt: &AcpAuthenticationAttempt,
    startup_timeout: Duration,
) -> AcpTransportError {
    let name = attempt
        .method
        .as_ref()
        .and_then(|method| method.name.as_deref())
        .unwrap_or(&attempt.method_id);
    let hint = attempt
        .method
        .as_ref()
        .and_then(|method| method.description.as_deref())
        .filter(|description| !description.is_empty())
        .map(|description| format!(" {description}, then try again."))
        .unwrap_or_else(|| " Sign in to it in a terminal, then try again.".to_owned());
    AcpTransportError::call_rpc(
        "authenticate",
        format!(
            "The agent asked to sign in (\"{name}\") and did not finish within {}.{hint}",
            format_duration(startup_timeout)
        ),
    )
}

pub fn eager_authentication_payload(configured_auth_method_id: Option<&str>) -> Value {
    json!({ "methodId": configured_auth_method_id.unwrap_or("") })
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartupRequestError<E> {
    Timeout(AcpTransportError),
    Request(E),
}

impl<E: fmt::Display> fmt::Display for StartupRequestError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout(error) => error.fmt(formatter),
            Self::Request(error) => error.fmt(formatter),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for StartupRequestError<E> {}

#[allow(clippy::result_large_err)]
pub async fn with_startup_timeout<T, E>(
    method: &str,
    startup_timeout: Duration,
    request: impl Future<Output = Result<T, E>>,
) -> Result<T, StartupRequestError<E>> {
    match tokio::time::timeout(startup_timeout, request).await {
        Ok(result) => result.map_err(StartupRequestError::Request),
        Err(_) => Err(StartupRequestError::Timeout(startup_request_timeout_error(
            method,
        ))),
    }
}

#[allow(clippy::result_large_err)]
pub async fn with_authentication_timeout<T, E>(
    attempt: &AcpAuthenticationAttempt,
    startup_timeout: Duration,
    request: impl Future<Output = Result<T, E>>,
) -> Result<T, StartupRequestError<E>> {
    match tokio::time::timeout(startup_timeout, request).await {
        Ok(result) => result.map_err(StartupRequestError::Request),
        Err(_) => Err(StartupRequestError::Timeout(authenticate_timeout_error(
            attempt,
            startup_timeout,
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::future::{pending, ready};

    use serde_json::json;

    use super::*;

    fn method(value: Value) -> AcpAgentAuthMethod {
        AcpAgentAuthMethod::from_value(&value).unwrap()
    }

    fn auth_error(code: i64) -> AcpError {
        AcpError {
            code,
            error_message: "Authentication required".to_owned(),
            data: None,
            method: None,
            operation: None,
            cause: None,
        }
    }

    #[test]
    fn resolves_default_and_configured_startup_timeouts() {
        assert_eq!(resolve_startup_timeout(None), Duration::from_secs(90));
        assert_eq!(
            resolve_startup_timeout(Some(Duration::from_millis(300))),
            Duration::from_millis(300)
        );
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
    fn parses_auth_methods_from_initialize_result() {
        let result = json!({
            "authMethods": [
                {
                    "id": "kilo-login",
                    "name": "Login with Kilo",
                    "description": "Run kilo auth login in the terminal",
                    "type": "agent"
                },
                { "methodId": "legacy", "name": "Legacy" }
            ]
        });
        let methods = parse_initialize_auth_methods(&result).unwrap();
        assert_eq!(methods.len(), 2);
        assert_eq!(methods[0].id, "kilo-login");
        assert_eq!(methods[0].method_type.as_deref(), Some("agent"));
        assert_eq!(methods[1].id, "legacy");
        assert_eq!(methods[1].method_type, None);
        assert_eq!(parse_initialize_auth_methods(&json!({})), None);
        assert_eq!(parse_acp_agent_auth_methods(Some(&json!(null))), None);
    }

    #[test]
    fn selects_preferred_auth_method_then_default_agent_method() {
        let methods = vec![
            method(json!({ "id": "login", "type": "agent" })),
            method(json!({ "id": "api", "type": "env_var" })),
        ];
        assert_eq!(
            select_acp_agent_auth_method(Some(&methods), Some(" api "))
                .map(|method| method.id.as_str()),
            Some("api")
        );
        assert_eq!(
            select_acp_agent_auth_method(Some(&methods), Some("missing")),
            None
        );
        assert_eq!(
            select_acp_agent_auth_method(Some(&methods), Some("  "))
                .map(|method| method.id.as_str()),
            Some("login")
        );
        assert_eq!(
            select_acp_agent_auth_method(Some(&methods), None).map(|method| method.id.as_str()),
            Some("login")
        );
        let untyped = vec![method(json!({ "id": "untyped" }))];
        assert_eq!(
            select_acp_agent_auth_method(Some(&untyped), None).map(|method| method.id.as_str()),
            Some("untyped")
        );
        assert_eq!(select_acp_agent_auth_method(None, None), None);
        let trimmed = vec![method(json!({ "id": "trimmed" }))];
        assert_eq!(
            select_acp_agent_auth_method(Some(&trimmed), Some("\u{feff}trimmed"))
                .map(|method| method.id.as_str()),
            Some("trimmed")
        );
    }

    #[test]
    fn detects_authentication_required_and_respects_opt_out() {
        assert!(is_authentication_required(&auth_error(-32000)));
        assert!(!is_authentication_required(&auth_error(-32602)));
        assert!(should_authenticate_on_auth_required(
            &auth_error(-32000),
            None
        ));
        assert!(should_authenticate_on_auth_required(
            &auth_error(-32000),
            Some(true)
        ));
        assert!(!should_authenticate_on_auth_required(
            &auth_error(-32000),
            Some(false)
        ));
        assert!(!should_authenticate_on_auth_required(
            &auth_error(-32602),
            None
        ));
    }

    #[test]
    fn plans_authentication_after_required() {
        let methods = vec![
            method(json!({ "id": "login", "name": "Login", "type": "agent" })),
            method(json!({ "id": "env", "type": "env_var" })),
        ];
        let AuthenticationAfterRequiredPlan::Authenticate(attempt) =
            plan_authentication_after_required(Some(" login "), Some(&methods)).unwrap()
        else {
            panic!("expected authentication attempt");
        };
        assert_eq!(attempt.method_id, "login");
        assert_eq!(
            attempt
                .method
                .as_ref()
                .and_then(|method| method.name.as_deref()),
            Some("Login")
        );
        let AuthenticationAfterRequiredPlan::Authenticate(attempt) =
            plan_authentication_after_required(None, Some(&methods)).unwrap()
        else {
            panic!("expected authentication attempt");
        };
        assert_eq!(attempt.method_id, "login");
    }

    #[test]
    fn rejects_configured_auth_method_not_advertised() {
        let methods = vec![method(json!({ "id": "login" }))];
        let error =
            plan_authentication_after_required(Some("missing"), Some(&methods)).unwrap_err();
        assert_eq!(
            error.detail.as_deref(),
            Some("ACP agent did not advertise configured authentication method \"missing\"")
        );
        assert_eq!(
            error.cause,
            Some(json!({
                "configuredAuthMethodId": "missing",
                "authMethods": [{ "id": "login" }]
            }))
        );
    }

    #[test]
    fn rejects_non_agent_auth_method() {
        let methods = vec![method(json!({ "id": "env", "type": "env_var" }))];
        let error = plan_authentication_after_required(Some("env"), Some(&methods)).unwrap_err();
        assert_eq!(
            error.detail.as_deref(),
            Some(
                "ACP authentication method \"env\" requires env_var authentication, which cannot run inside a headless provider session"
            )
        );
        assert_eq!(error.cause, Some(json!({ "id": "env", "type": "env_var" })));
    }

    #[test]
    fn propagates_auth_required_when_no_method_can_be_chosen() {
        assert_eq!(
            plan_authentication_after_required(None, None).unwrap(),
            AuthenticationAfterRequiredPlan::PropagateAuthRequired
        );
        let AuthenticationAfterRequiredPlan::Authenticate(attempt) =
            plan_authentication_after_required(Some("configured"), None).unwrap()
        else {
            panic!("expected configured fallback");
        };
        assert_eq!(attempt.method_id, "configured");
        assert_eq!(attempt.method, None);
        let empty = Vec::new();
        assert!(plan_authentication_after_required(Some("configured"), Some(&empty)).is_err());
    }

    #[test]
    fn formats_startup_timeout_transport_error() {
        let error = startup_request_timeout_error("initialize");
        assert_eq!(
            error.detail.as_deref(),
            Some("initialize timed out waiting for RPC response")
        );
        assert_eq!(
            error.to_string(),
            "ACP transport operation call-rpc failed for method initialize: initialize timed out waiting for RPC response."
        );
    }

    #[test]
    fn formats_authentication_timeout_with_description_and_terminal_hint() {
        let described = AcpAuthenticationAttempt {
            method_id: "kilo-login".to_owned(),
            method: Some(method(json!({
                "id": "kilo-login",
                "name": "Login with Kilo",
                "description": "Run kilo auth login in the terminal",
                "type": "agent"
            }))),
        };
        let error = authenticate_timeout_error(&described, Duration::from_millis(300));
        assert_eq!(
            error.detail.as_deref(),
            Some(
                "The agent asked to sign in (\"Login with Kilo\") and did not finish within 300ms. Run kilo auth login in the terminal, then try again."
            )
        );
        assert_eq!(error.operation, Some(AcpTransportOperation::CallRpc));
        assert_eq!(error.method.as_deref(), Some("authenticate"));
        assert_eq!(error.cause, None);

        let fallback = AcpAuthenticationAttempt {
            method_id: "kilo-login".to_owned(),
            method: None,
        };
        let error = authenticate_timeout_error(&fallback, Duration::from_secs(90));
        assert_eq!(
            error.detail.as_deref(),
            Some(
                "The agent asked to sign in (\"kilo-login\") and did not finish within 1m 30s. Sign in to it in a terminal, then try again."
            )
        );
    }

    #[test]
    fn builds_eager_authentication_payload_from_configured_method() {
        assert_eq!(
            eager_authentication_payload(Some("custom-api-key")),
            json!({ "methodId": "custom-api-key" })
        );
        assert_eq!(
            eager_authentication_payload(None),
            json!({ "methodId": "" })
        );
    }

    #[tokio::test]
    async fn wraps_startup_requests_and_timeouts() {
        let result = with_startup_timeout(
            "initialize",
            Duration::from_secs(1),
            ready(Ok::<_, AcpError>(42)),
        )
        .await;
        assert_eq!(result, Ok(42));

        let error = with_startup_timeout::<(), AcpError>("session/new", Duration::ZERO, pending())
            .await
            .unwrap_err();
        let StartupRequestError::Timeout(error) = error else {
            panic!("expected timeout");
        };
        assert_eq!(
            error.detail.as_deref(),
            Some("session/new timed out waiting for RPC response")
        );
    }

    #[tokio::test]
    async fn wraps_authentication_request_and_timeouts() {
        let attempt = AcpAuthenticationAttempt {
            method_id: "kilo-login".to_owned(),
            method: None,
        };
        let error =
            with_authentication_timeout::<(), AcpError>(&attempt, Duration::ZERO, pending())
                .await
                .unwrap_err();
        let StartupRequestError::Timeout(error) = error else {
            panic!("expected timeout");
        };
        assert_eq!(
            error.detail.as_deref(),
            Some(
                "The agent asked to sign in (\"kilo-login\") and did not finish within 0. Sign in to it in a terminal, then try again."
            )
        );
    }
}
