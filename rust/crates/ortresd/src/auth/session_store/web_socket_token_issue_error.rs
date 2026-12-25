#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 311–774 (part 2): the remaining
//! credential errors and their unions, the `SessionStore` service interface, claim shapes and
//! decoders, and the client-metadata helpers.
//!
//! `ortres-types` has no auth session contracts yet, so contract-backed ids, scopes, methods,
//! runtime modes, ticket uses, client metadata and sessions stay in their string/JSON shapes.
//! `make` and its local setup are not ported here: the service is assembled past this slice and
//! its `AuthSessions.AuthSessionRepository` dependency is not ported on `origin/main` yet.

use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use jiff::Timestamp;
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};

use crate::auth_session_tokens::{
    AUTH_ENVIRONMENT_SCOPES, RUNTIME_MODES, SESSION_METHODS, WEBSOCKET_TICKET_USES,
};
use crate::auth_utils::js_trim;
use crate::session_store::{
    IssuedSession, SessionClaimsEncodingError, SessionCredentialChange,
    SessionCredentialInternalErrorContext, SessionCredentialInvalidError,
    SessionCredentialIssueError, SessionCredentialVerificationError, VerifiedSession,
    VerifiedWebSocketTicket,
};

/// `WebSocketTokenIssueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketTokenIssueError {
    pub session_id: String,
    pub cause: SessionCredentialInternalErrorContext,
}

impl WebSocketTokenIssueError {
    pub fn tag(&self) -> &'static str {
        "WebSocketTokenIssueError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to issue websocket token."
    }
}

impl std::fmt::Display for WebSocketTokenIssueError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for WebSocketTokenIssueError {}

/// `WebSocketTokenVerificationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSocketTokenVerificationError {
    pub session_id: String,
    pub cause: SessionCredentialInternalErrorContext,
}

impl WebSocketTokenVerificationError {
    pub fn tag(&self) -> &'static str {
        "WebSocketTokenVerificationError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to verify websocket token."
    }
}

impl std::fmt::Display for WebSocketTokenVerificationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for WebSocketTokenVerificationError {}

/// `ActiveSessionsListError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSessionsListError {
    pub cause: SessionCredentialInternalErrorContext,
}

impl ActiveSessionsListError {
    pub fn tag(&self) -> &'static str {
        "ActiveSessionsListError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to list active sessions."
    }
}

impl std::fmt::Display for ActiveSessionsListError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ActiveSessionsListError {}

/// `SessionRevocationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRevocationError {
    pub session_id: String,
    pub cause: SessionCredentialInternalErrorContext,
}

impl SessionRevocationError {
    pub fn tag(&self) -> &'static str {
        "SessionRevocationError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to revoke session."
    }
}

impl std::fmt::Display for SessionRevocationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SessionRevocationError {}

/// `OtherSessionsRevocationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherSessionsRevocationError {
    pub current_session_id: String,
    pub cause: SessionCredentialInternalErrorContext,
}

impl OtherSessionsRevocationError {
    pub fn tag(&self) -> &'static str {
        "OtherSessionsRevocationError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to revoke other sessions."
    }
}

impl std::fmt::Display for OtherSessionsRevocationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for OtherSessionsRevocationError {}

/// `ProofKeySessionsError.operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofKeySessionsOperation {
    Lookup,
    Revoke,
}

impl ProofKeySessionsOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lookup => "lookup",
            Self::Revoke => "revoke",
        }
    }
}

/// `ProofKeySessionsError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofKeySessionsError {
    pub operation: ProofKeySessionsOperation,
    pub cause: SessionCredentialInternalErrorContext,
}

impl ProofKeySessionsError {
    pub fn tag(&self) -> &'static str {
        "ProofKeySessionsError"
    }

    pub fn message(&self) -> String {
        format!(
            "Failed to {} sessions by proof key.",
            self.operation.as_str()
        )
    }
}

impl std::fmt::Display for ProofKeySessionsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProofKeySessionsError {}

/// `SessionCredentialInternalError`.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCredentialInternalError {
    SessionClaimsEncodingError(SessionClaimsEncodingError),
    SessionCredentialIssueError(SessionCredentialIssueError),
    SessionCredentialVerificationError(SessionCredentialVerificationError),
    WebSocketTokenIssueError(WebSocketTokenIssueError),
    WebSocketTokenVerificationError(WebSocketTokenVerificationError),
    ActiveSessionsListError(ActiveSessionsListError),
    SessionRevocationError(SessionRevocationError),
    OtherSessionsRevocationError(OtherSessionsRevocationError),
    ProofKeySessionsError(ProofKeySessionsError),
}

impl SessionCredentialInternalError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::SessionClaimsEncodingError(error) => error.tag(),
            Self::SessionCredentialIssueError(error) => error.tag(),
            Self::SessionCredentialVerificationError(error) => error.tag(),
            Self::WebSocketTokenIssueError(error) => error.tag(),
            Self::WebSocketTokenVerificationError(error) => error.tag(),
            Self::ActiveSessionsListError(error) => error.tag(),
            Self::SessionRevocationError(error) => error.tag(),
            Self::OtherSessionsRevocationError(error) => error.tag(),
            Self::ProofKeySessionsError(error) => error.tag(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::SessionClaimsEncodingError(error) => error.message().to_owned(),
            Self::SessionCredentialIssueError(error) => error.message().to_owned(),
            Self::SessionCredentialVerificationError(error) => error.message().to_owned(),
            Self::WebSocketTokenIssueError(error) => error.message().to_owned(),
            Self::WebSocketTokenVerificationError(error) => error.message().to_owned(),
            Self::ActiveSessionsListError(error) => error.message().to_owned(),
            Self::SessionRevocationError(error) => error.message().to_owned(),
            Self::OtherSessionsRevocationError(error) => error.message().to_owned(),
            Self::ProofKeySessionsError(error) => error.message(),
        }
    }
}

impl std::fmt::Display for SessionCredentialInternalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for SessionCredentialInternalError {}

impl From<SessionClaimsEncodingError> for SessionCredentialInternalError {
    fn from(error: SessionClaimsEncodingError) -> Self {
        Self::SessionClaimsEncodingError(error)
    }
}

impl From<SessionCredentialIssueError> for SessionCredentialInternalError {
    fn from(error: SessionCredentialIssueError) -> Self {
        Self::SessionCredentialIssueError(error)
    }
}

impl From<SessionCredentialVerificationError> for SessionCredentialInternalError {
    fn from(error: SessionCredentialVerificationError) -> Self {
        Self::SessionCredentialVerificationError(error)
    }
}

impl From<WebSocketTokenIssueError> for SessionCredentialInternalError {
    fn from(error: WebSocketTokenIssueError) -> Self {
        Self::WebSocketTokenIssueError(error)
    }
}

impl From<WebSocketTokenVerificationError> for SessionCredentialInternalError {
    fn from(error: WebSocketTokenVerificationError) -> Self {
        Self::WebSocketTokenVerificationError(error)
    }
}

impl From<ActiveSessionsListError> for SessionCredentialInternalError {
    fn from(error: ActiveSessionsListError) -> Self {
        Self::ActiveSessionsListError(error)
    }
}

impl From<SessionRevocationError> for SessionCredentialInternalError {
    fn from(error: SessionRevocationError) -> Self {
        Self::SessionRevocationError(error)
    }
}

impl From<OtherSessionsRevocationError> for SessionCredentialInternalError {
    fn from(error: OtherSessionsRevocationError) -> Self {
        Self::OtherSessionsRevocationError(error)
    }
}

impl From<ProofKeySessionsError> for SessionCredentialInternalError {
    fn from(error: ProofKeySessionsError) -> Self {
        Self::ProofKeySessionsError(error)
    }
}

/// `SessionCredentialError`.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionCredentialError {
    Invalid(SessionCredentialInvalidError),
    Internal(SessionCredentialInternalError),
}

impl SessionCredentialError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Invalid(error) => error.tag(),
            Self::Internal(error) => error.tag(),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Invalid(error) => error.message().to_owned(),
            Self::Internal(error) => error.message(),
        }
    }
}

impl std::fmt::Display for SessionCredentialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for SessionCredentialError {}

impl From<SessionCredentialInvalidError> for SessionCredentialError {
    fn from(error: SessionCredentialInvalidError) -> Self {
        Self::Invalid(error)
    }
}

impl From<SessionCredentialInternalError> for SessionCredentialError {
    fn from(error: SessionCredentialInternalError) -> Self {
        Self::Internal(error)
    }
}

/// `SessionStore` (the service interface). `renew` is not ported: its signature names
/// `ServerAuthInvalidCredentialError` and `ServerAuthInternalError` from `EnvironmentAuth.ts`,
/// which is not ported yet. Inline input objects are kept as their JSON shape until the
/// contract types exist.
pub trait SessionStore: Send + Sync {
    fn cookie_name(&self) -> &str;
    fn legacy_cookie_name(&self) -> Option<&str>;
    fn issue(
        &self,
        input: Option<Value>,
    ) -> BoxFuture<'_, Result<IssuedSession, SessionCredentialInternalError>>;
    fn verify(
        &self,
        token: String,
    ) -> BoxFuture<'_, Result<VerifiedSession, SessionCredentialError>>;
    fn extend(
        &self,
        session_id: String,
        expires_at: Timestamp,
        step: Duration,
    ) -> BoxFuture<'_, Result<Option<Timestamp>, SessionCredentialInternalError>>;
    fn issue_web_socket_token(
        &self,
        session_id: String,
        input: Option<Value>,
    ) -> BoxFuture<'_, Result<(String, Timestamp), SessionCredentialInternalError>>;
    fn verify_web_socket_token(
        &self,
        token: String,
    ) -> BoxFuture<'_, Result<VerifiedWebSocketTicket, SessionCredentialError>>;
    fn list_active(&self) -> BoxFuture<'_, Result<Vec<Value>, SessionCredentialInternalError>>;
    fn stream_changes(&self) -> BoxStream<'static, SessionCredentialChange>;
    fn await_invalidation(
        &self,
        session_id: String,
        proof_key_thumbprint: Option<String>,
    ) -> BoxFuture<'_, Result<(), SessionCredentialVerificationError>>;
    fn revoke(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<bool, SessionCredentialInternalError>>;
    fn revoke_all_except(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<usize, SessionCredentialInternalError>>;
    fn proof_key_thumbprint_of(
        &self,
        session_id: String,
    ) -> BoxFuture<'_, Result<Option<String>, SessionCredentialInternalError>>;
    fn revoke_by_proof_key(
        &self,
        proof_key_thumbprint: String,
    ) -> BoxFuture<'_, Result<usize, SessionCredentialInternalError>>;
    fn mark_connected(&self, session_id: String) -> BoxFuture<'_, ()>;
    fn mark_disconnected(&self, session_id: String) -> BoxFuture<'_, ()>;
}

/// `SIGNING_SECRET_NAME`.
pub const SIGNING_SECRET_NAME: &str = "server-signing-key";
/// `DEFAULT_SESSION_TTL`: `Duration.days(30)`.
pub const DEFAULT_SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// `DEFAULT_WEBSOCKET_TOKEN_TTL`: `Duration.minutes(5)`.
pub const DEFAULT_WEBSOCKET_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);

fn serialize_js_number<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    if value.is_finite()
        && value.fract() == 0.0
        && *value >= i64::MIN as f64
        && *value <= i64::MAX as f64
    {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

/// `SessionClaims`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionClaims {
    pub v: u8,
    pub kind: String,
    pub sid: String,
    pub sub: String,
    pub scopes: Vec<String>,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jkt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plk: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rnw: Option<u8>,
    #[serde(serialize_with = "serialize_js_number")]
    pub iat: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub exp: f64,
}

/// `WebSocketClaims`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebSocketClaims {
    pub v: u8,
    pub kind: String,
    pub sid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jkt: Option<String>,
    #[serde(serialize_with = "serialize_js_number")]
    pub iat: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub exp: f64,
}

fn invalid_session_claims() -> String {
    "SessionClaims".to_owned()
}

fn invalid_websocket_claims() -> String {
    "WebSocketClaims".to_owned()
}

fn trim_session_id(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn required_session_id(object: &Map<String, Value>, key: &str) -> Option<String> {
    trim_session_id(object.get(key)?.as_str()?)
}

fn required_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    Some(object.get(key)?.as_str()?.to_owned())
}

fn required_number(object: &Map<String, Value>, key: &str) -> Option<f64> {
    object.get(key)?.as_f64()
}

fn optional_string(
    object: &Map<String, Value>,
    key: &str,
    invalid: fn() -> String,
) -> Result<Option<String>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid()),
    }
}

fn optional_literal(
    object: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
    invalid: fn() -> String,
) -> Result<Option<String>, String> {
    match optional_string(object, key, invalid)? {
        Some(value) if !allowed.contains(&value.as_str()) => Err(invalid()),
        other => Ok(other),
    }
}

fn optional_one(
    object: &Map<String, Value>,
    key: &str,
    invalid: fn() -> String,
) -> Result<Option<u8>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(value) if value.as_f64() == Some(1.0) => Ok(Some(1)),
        Some(_) => Err(invalid()),
    }
}

/// `decodeSessionClaims`.
pub fn decode_session_claims(json: &str) -> Result<SessionClaims, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let Some(object) = value.as_object() else {
        return Err(invalid_session_claims());
    };
    let v = match required_number(object, "v") {
        Some(value) if value == 1.0 => 1,
        Some(value) if value == 2.0 => 2,
        _ => return Err(invalid_session_claims()),
    };
    if required_string(object, "kind").as_deref() != Some("session") {
        return Err(invalid_session_claims());
    }
    let sid = required_session_id(object, "sid").ok_or_else(invalid_session_claims)?;
    let sub = required_string(object, "sub").ok_or_else(invalid_session_claims)?;
    let scopes = object
        .get("scopes")
        .and_then(Value::as_array)
        .ok_or_else(invalid_session_claims)?
        .iter()
        .map(|scope| {
            scope
                .as_str()
                .filter(|scope| AUTH_ENVIRONMENT_SCOPES.contains(scope))
                .map(str::to_owned)
                .ok_or_else(invalid_session_claims)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let method = required_string(object, "method").ok_or_else(invalid_session_claims)?;
    if !SESSION_METHODS.contains(&method.as_str()) {
        return Err(invalid_session_claims());
    }
    let jkt = optional_string(object, "jkt", invalid_session_claims)?;
    let rtc = optional_literal(object, "rtc", RUNTIME_MODES, invalid_session_claims)?;
    let plk = optional_one(object, "plk", invalid_session_claims)?;
    let rnw = optional_one(object, "rnw", invalid_session_claims)?;
    let iat = required_number(object, "iat").ok_or_else(invalid_session_claims)?;
    let exp = required_number(object, "exp").ok_or_else(invalid_session_claims)?;
    Ok(SessionClaims {
        v,
        kind: "session".to_owned(),
        sid,
        sub,
        scopes,
        method,
        jkt,
        rtc,
        plk,
        rnw,
        iat,
        exp,
    })
}

/// `decodeWebSocketClaims`.
pub fn decode_websocket_claims(json: &str) -> Result<WebSocketClaims, String> {
    let value: Value = serde_json::from_str(json).map_err(|error| error.to_string())?;
    let Some(object) = value.as_object() else {
        return Err(invalid_websocket_claims());
    };
    if required_number(object, "v") != Some(1.0) {
        return Err(invalid_websocket_claims());
    }
    if required_string(object, "kind").as_deref() != Some("websocket") {
        return Err(invalid_websocket_claims());
    }
    let sid = required_session_id(object, "sid").ok_or_else(invalid_websocket_claims)?;
    let aud = optional_literal(
        object,
        "aud",
        WEBSOCKET_TICKET_USES,
        invalid_websocket_claims,
    )?;
    let jkt = optional_string(object, "jkt", invalid_websocket_claims)?;
    let iat = required_number(object, "iat").ok_or_else(invalid_websocket_claims)?;
    let exp = required_number(object, "exp").ok_or_else(invalid_websocket_claims)?;
    Ok(WebSocketClaims {
        v: 1,
        kind: "websocket".to_owned(),
        sid,
        aud,
        jkt,
        iat,
        exp,
    })
}

/// `createDefaultClientMetadata`.
pub fn create_default_client_metadata() -> Value {
    let mut metadata = Map::new();
    metadata.insert("deviceType".to_owned(), Value::String("unknown".to_owned()));
    Value::Object(metadata)
}

fn put_non_empty(metadata: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        metadata.insert(key.to_owned(), Value::String(value.to_owned()));
    }
}

/// `toClientMetadata`.
pub fn to_client_metadata(record: &Value) -> Value {
    let mut metadata = Map::new();
    put_non_empty(
        &mut metadata,
        "label",
        record.get("label").and_then(Value::as_str),
    );
    put_non_empty(
        &mut metadata,
        "ipAddress",
        record.get("ipAddress").and_then(Value::as_str),
    );
    put_non_empty(
        &mut metadata,
        "userAgent",
        record.get("userAgent").and_then(Value::as_str),
    );
    if let Some(device_type) = record.get("deviceType").and_then(Value::as_str) {
        metadata.insert(
            "deviceType".to_owned(),
            Value::String(device_type.to_owned()),
        );
    }
    put_non_empty(
        &mut metadata,
        "os",
        record.get("os").and_then(Value::as_str),
    );
    put_non_empty(
        &mut metadata,
        "browser",
        record.get("browser").and_then(Value::as_str),
    );
    Value::Object(metadata)
}

/// `toAuthClientSession`.
pub fn to_auth_client_session(input: &Value) -> Value {
    let mut session = input.as_object().cloned().unwrap_or_default();
    session.insert("current".to_owned(), Value::Bool(false));
    Value::Object(session)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn internal_errors_keep_their_tags_and_messages() {
        let issue = WebSocketTokenIssueError {
            session_id: "session".into(),
            cause: "disk".into(),
        };
        assert_eq!(issue.tag(), "WebSocketTokenIssueError");
        assert_eq!(issue.to_string(), "Failed to issue websocket token.");

        let verification = WebSocketTokenVerificationError {
            session_id: "session".into(),
            cause: "disk".into(),
        };
        assert_eq!(verification.tag(), "WebSocketTokenVerificationError");
        assert_eq!(
            verification.to_string(),
            "Failed to verify websocket token."
        );

        let list = ActiveSessionsListError {
            cause: "disk".into(),
        };
        assert_eq!(list.tag(), "ActiveSessionsListError");
        assert_eq!(list.to_string(), "Failed to list active sessions.");

        let revoke = SessionRevocationError {
            session_id: "session".into(),
            cause: "disk".into(),
        };
        assert_eq!(revoke.tag(), "SessionRevocationError");
        assert_eq!(revoke.to_string(), "Failed to revoke session.");

        let others = OtherSessionsRevocationError {
            current_session_id: "session".into(),
            cause: "disk".into(),
        };
        assert_eq!(others.tag(), "OtherSessionsRevocationError");
        assert_eq!(others.to_string(), "Failed to revoke other sessions.");

        let lookup = ProofKeySessionsError {
            operation: ProofKeySessionsOperation::Lookup,
            cause: "disk".into(),
        };
        assert_eq!(lookup.tag(), "ProofKeySessionsError");
        assert_eq!(
            lookup.to_string(),
            "Failed to lookup sessions by proof key."
        );
        let revoke = ProofKeySessionsError {
            operation: ProofKeySessionsOperation::Revoke,
            cause: "disk".into(),
        };
        assert_eq!(
            revoke.to_string(),
            "Failed to revoke sessions by proof key."
        );
    }

    #[test]
    fn credential_unions_keep_their_tags_and_messages() {
        let invalid: SessionCredentialError =
            SessionCredentialInvalidError::SessionTokenExpiredError {
                session_id: "session".into(),
                expires_at: Timestamp::UNIX_EPOCH,
                observed_at: Timestamp::UNIX_EPOCH,
            }
            .into();
        assert_eq!(invalid.tag(), "SessionTokenExpiredError");
        assert_eq!(invalid.to_string(), "Session token expired.");

        let internal: SessionCredentialInternalError = ActiveSessionsListError {
            cause: "disk".into(),
        }
        .into();
        assert_eq!(internal.tag(), "ActiveSessionsListError");
        assert_eq!(internal.message(), "Failed to list active sessions.");

        let error: SessionCredentialError = internal.into();
        assert_eq!(error.tag(), "ActiveSessionsListError");
        assert_eq!(error.to_string(), "Failed to list active sessions.");
    }

    #[test]
    fn session_claims_decode_like_the_schema() {
        let claims = decode_session_claims(
            &json!({
                "v": 2,
                "kind": "session",
                "sid": "  session  ",
                "sub": "browser",
                "scopes": ["orchestration:read", "review:write"],
                "method": "browser-session-cookie",
                "jkt": "key",
                "rtc": "approval-required",
                "plk": 1,
                "rnw": 1,
                "iat": 1,
                "exp": 2.5
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            claims,
            SessionClaims {
                v: 2,
                kind: "session".into(),
                sid: "session".into(),
                sub: "browser".into(),
                scopes: vec!["orchestration:read".into(), "review:write".into()],
                method: "browser-session-cookie".into(),
                jkt: Some("key".into()),
                rtc: Some("approval-required".into()),
                plk: Some(1),
                rnw: Some(1),
                iat: 1.0,
                exp: 2.5,
            }
        );
        for invalid in [
            json!({ "v": 3, "kind": "session", "sid": "s", "sub": "b", "scopes": [], "method": "browser-session-cookie", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "websocket", "sid": "s", "sub": "b", "scopes": [], "method": "browser-session-cookie", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": " ", "sub": "b", "scopes": [], "method": "browser-session-cookie", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "sub": "b", "scopes": ["forged:scope"], "method": "browser-session-cookie", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "sub": "b", "scopes": [], "method": "forged", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "sub": "b", "scopes": [], "method": "browser-session-cookie", "jkt": null, "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "sub": "b", "scopes": [], "method": "browser-session-cookie", "rtc": "forged", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "sub": "b", "scopes": [], "method": "browser-session-cookie", "plk": 2, "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "sub": "b", "scopes": [], "method": "browser-session-cookie", "iat": 1 }),
        ] {
            assert_eq!(
                decode_session_claims(&invalid.to_string()),
                Err("SessionClaims".into())
            );
        }
        assert!(decode_session_claims("not json").is_err());
    }

    #[test]
    fn websocket_claims_decode_like_the_schema() {
        assert_eq!(
            decode_websocket_claims(
                &json!({
                    "v": 1,
                    "kind": "websocket",
                    "sid": " session ",
                    "aud": "media",
                    "jkt": "key",
                    "iat": 1,
                    "exp": 2
                })
                .to_string()
            ),
            Ok(WebSocketClaims {
                v: 1,
                kind: "websocket".into(),
                sid: "session".into(),
                aud: Some("media".into()),
                jkt: Some("key".into()),
                iat: 1.0,
                exp: 2.0,
            })
        );
        for invalid in [
            json!({ "v": 2, "kind": "websocket", "sid": "s", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "session", "sid": "s", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "websocket", "sid": "s", "aud": "forged", "iat": 1, "exp": 2 }),
            json!({ "v": 1, "kind": "websocket", "sid": "s", "jkt": null, "iat": 1, "exp": 2 }),
        ] {
            assert_eq!(
                decode_websocket_claims(&invalid.to_string()),
                Err("WebSocketClaims".into())
            );
        }
    }

    #[test]
    fn claims_serialize_with_the_schema_keys() {
        let claims = SessionClaims {
            v: 1,
            kind: "session".into(),
            sid: "session".into(),
            sub: "browser".into(),
            scopes: vec![],
            method: "browser-session-cookie".into(),
            jkt: None,
            rtc: None,
            plk: Some(1),
            rnw: None,
            iat: 10.0,
            exp: 20.0,
        };
        assert_eq!(
            serde_json::to_value(claims).unwrap(),
            json!({
                "v": 1,
                "kind": "session",
                "sid": "session",
                "sub": "browser",
                "scopes": [],
                "method": "browser-session-cookie",
                "plk": 1,
                "iat": 10,
                "exp": 20
            })
        );
    }

    #[test]
    fn metadata_helpers_match_the_store() {
        assert_eq!(
            create_default_client_metadata(),
            json!({ "deviceType": "unknown" })
        );
        assert_eq!(
            to_client_metadata(&json!({
                "label": "Laptop",
                "ipAddress": "",
                "userAgent": null,
                "deviceType": "desktop",
                "os": "macOS",
                "browser": null
            })),
            json!({
                "label": "Laptop",
                "deviceType": "desktop",
                "os": "macOS"
            })
        );
        assert_eq!(
            to_auth_client_session(&json!({
                "sessionId": "session",
                "connected": true
            })),
            json!({
                "sessionId": "session",
                "connected": true,
                "current": false
            })
        );
    }

    #[test]
    fn constants_match_the_store() {
        assert_eq!(SIGNING_SECRET_NAME, "server-signing-key");
        assert_eq!(DEFAULT_SESSION_TTL, Duration::from_secs(30 * 24 * 60 * 60));
        assert_eq!(DEFAULT_WEBSOCKET_TOKEN_TTL, Duration::from_secs(5 * 60));
    }
}
