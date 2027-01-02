#![allow(dead_code)]

//! The routes of `apps/server/src/auth/http.ts`, those of [`mcp`], and those of Ortres Connect
//! (`cloud/http.ts`), on the ported services, for when ortresd owns sign-in (`auth/owner.rs`). A request
//! that Node would judge in a way this cannot copy is refused here, never forwarded: two processes
//! must not both read one credential.
//!
//! Requests, forms and replies hold credentials, so nothing here has a `Debug` and only fixed
//! names are logged.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, header};
use jiff::Timestamp;
use ortres_shared::js_text::js_trim;
use ortres_shared::oauth_scope::parse_oauth_scope;
use ortres_store::auth_sessions::AUTH_ENVIRONMENT_SCOPES;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::bootstrap_exchange_result::{
    RequestCredentialSource, is_browser_cookie_credential, select_request_credential,
};
use super::{
    AUTH_ACCESS_TOKEN_TYPE, AUTH_ACCESS_WRITE_SCOPE, AuthenticateError, AuthenticatedSession,
    BootstrapExchangeError, CreatePairingLinkError, CredentialCheckError, EnvironmentAuth,
    IssuePairingCredentialInput, RevokeClientSessionError, ServerAuthCredentialError,
    ServerAuthInternalError, ServerAuthInvalidCredentialError, mcp_client_scopes,
    server_auth_credential_reason, server_auth_dpop_failure_reason,
    server_auth_invalid_request_reason,
};
use crate::auth::node_request::node_request;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::auth::pairing_grant_store::stored_bootstrap_grant::standard_client_scopes;
use crate::auth::session_store::AuthWebSocketTicketUse;
use crate::auth_dpop::{CheckedDpopProof, RequestDpopProofInput, check_request_dpop_proof};
use crate::auth_transport_security::{
    RemoteTransportPolicy, TransportRequest, classify_request_transport,
    transport_allowed_by_policy,
};
use crate::auth_utils::derive_auth_client_metadata;
use crate::cloud::connect_credentials::{ConnectCredentials, ConnectRefusal, RelayRequest};
use crate::cloud::connect_owner::{ConnectOwner, ConnectRequest, Refused};
use crate::http_cors::{BROWSER_API_CORS_ALLOWED_HEADERS, BROWSER_API_CORS_ALLOWED_METHODS};
use crate::request_url::request_url;
use crate::server_settings::{SettingsClient, get_settings};

/// `API_MAX_BODY_BYTES` in http.ts.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const TICKET_PATH: &str = "/api/auth/websocket-ticket";
const JSON_TYPE: &str = "application/json";
const FORM_TYPE: &str = "application/x-www-form-urlencoded";
const TOKEN_EXCHANGE_GRANT: &str = "urn:ietf:params:oauth:grant-type:token-exchange";
const BOOTSTRAP_TOKEN_TYPE: &str = "urn:t3:params:oauth:token-type:environment-bootstrap";
const DEVICE_TYPES: [&str; 5] = ["desktop", "mobile", "tablet", "bot", "unknown"];
/// The one scope that is still read from old credentials and can no longer be granted.
const RETIRED_SCOPE: &str = "review:write";
const TRANSPORT_REFUSAL: &str = "This host only accepts remote connections over private end-to-end-encrypted transports (Tailscale or SSH). Connect over one of those, or change the policy on the host.";

mod mcp;
mod mcp_oauth;

pub use mcp::{McpRefusal, McpSignIn};

/// The host's `remoteTransportPolicy`, read for each request. `None` when only Node could say.
pub type TransportPolicySource = Arc<dyn Fn() -> Option<RemoteTransportPolicy> + Send + Sync>;

/// Text that strict JSON rejects is `None`, as Node also reads JSON with comments.
pub fn transport_policy_in(settings_path: PathBuf) -> TransportPolicySource {
    Arc::new(
        move || match read_settings(&settings_path)?.get("remoteTransportPolicy") {
            None => Some(RemoteTransportPolicy::Any),
            Some(policy) => RemoteTransportPolicy::parse(policy.as_str()?),
        },
    )
}

/// Settings that are off by default.
#[derive(Clone, Copy, Default)]
pub struct Switches {
    pub linked_environments: bool,
    pub workflows: bool,
}

/// Read for each request.
pub type SwitchSource = Arc<dyn Fn() -> Switches + Send + Sync>;

/// A file that cannot be read has everything off.
pub fn switches_in(settings_path: PathBuf) -> SwitchSource {
    Arc::new(move || {
        let settings = read_settings(&settings_path).unwrap_or_default();
        let is_on = |name: &str| settings.get(name) == Some(&Value::Bool(true));
        Switches {
            linked_environments: is_on("linkedEnvironmentsEnabled"),
            workflows: is_on("workflowsEnabled"),
        }
    })
}

/// A missing file holds no settings.
fn read_settings(path: &Path) -> Option<Map<String, Value>> {
    // The file does not hold what a managed policy locks; the settings' owner does.
    if crate::policy::managed_policy::in_force().is_some() {
        let settings = get_settings(path, false, SettingsClient::default())?;
        return settings.as_object().cloned();
    }
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw).ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Map::new()),
        Err(_) => None,
    }
}

/// Whether Node could route `path` to one of these routes once a proxy or router has decoded and
/// normalized it. Wider than [`Route::of`] on purpose: what only this accepts is refused.
pub fn covers(path: &str) -> bool {
    // Other spellings of these stay with Node, whose answer holds nothing of its own.
    if mcp::DOCUMENTS.contains(&path) {
        return true;
    }
    let decoded = percent_decode(path, false)
        .to_ascii_lowercase()
        .replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            segment => segments.push(segment),
        }
    }
    matches!(
        segments.as_slice(),
        ["api", "auth", ..]
            | ["api", "peer-link", "client-pairing", ..]
            | ["api", "t3-connect", "health" | "mint-credential", ..]
            | ["api", "connect", ..]
            | ["oauth", "token" | "mcp", ..]
    )
}

fn percent_decode(text: &str, plus_is_space: bool) -> String {
    let hex = |byte: Option<&u8>| char::from(*byte?).to_digit(16);
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes.iter();
    while let Some(byte) = rest.next() {
        let mut ahead = rest.clone();
        match byte {
            b'+' if plus_is_space => decoded.push(b' '),
            b'%' => match (hex(ahead.next()), hex(ahead.next())) {
                (Some(high), Some(low)) => {
                    decoded.push(u8::try_from(high * 16 + low).unwrap_or(b'%'));
                    rest = ahead;
                }
                _ => decoded.push(b'%'),
            },
            byte => decoded.push(*byte),
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    value.bytes().fold(String::new(), |mut encoded, byte| {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
        encoded
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route {
    Session,
    BrowserSession,
    Token,
    Ticket,
    TicketFor,
    PairingToken,
    RevokePairingLink,
    RevokeClient,
    RevokeOtherClients,
    ApproveConnectDevice,
    RevokeConnectDevice,
    /// Asked by the relay.
    Relay(RelayRequest),
    /// Asked by a client.
    Connect(ConnectRequest),
    Mcp(mcp::McpRoute),
}

impl Route {
    /// Only the exact spelling of a route.
    fn of(method: &Method, path: &str) -> Option<Self> {
        if let Some(route) = mcp::McpRoute::of(method, path) {
            return Some(Self::Mcp(route));
        }
        if let Some(request) = ConnectRequest::of(method, path) {
            return Some(Self::Connect(request));
        }
        if path == "/api/auth/session" {
            // Effect answers HEAD with the GET route, and hyper leaves out the body.
            return (method == Method::GET || method == Method::HEAD).then_some(Self::Session);
        }
        if method != Method::POST {
            return None;
        }
        Some(match path {
            "/api/auth/browser-session" => Self::BrowserSession,
            "/oauth/token" => Self::Token,
            TICKET_PATH => Self::Ticket,
            "/api/auth/pairing-token" => Self::PairingToken,
            "/api/auth/pairing-links/revoke" => Self::RevokePairingLink,
            "/api/auth/clients/revoke" => Self::RevokeClient,
            "/api/auth/clients/revoke-others" => Self::RevokeOtherClients,
            "/api/auth/connect-devices/approve" => Self::ApproveConnectDevice,
            "/api/auth/connect-devices/revoke" => Self::RevokeConnectDevice,
            "/api/t3-connect/health" => Self::Relay(RelayRequest::Health),
            "/api/t3-connect/mint-credential" => Self::Relay(RelayRequest::Mint),
            path => {
                let ticket_use = path.strip_prefix(TICKET_PATH)?.strip_prefix('/')?;
                if ticket_use.is_empty() || ticket_use.contains(['/', '%']) {
                    return None;
                }
                Self::TicketFor
            }
        })
    }
}

#[derive(Default)]
enum Content {
    #[default]
    Empty,
    Json(Vec<u8>),
    Text(String),
    Html(String),
}

#[derive(Default)]
struct Reply {
    status: StatusCode,
    content: Content,
    no_store: bool,
    dpop_challenge: bool,
    cookies: Vec<HeaderValue>,
    more: Vec<(HeaderName, HeaderValue)>,
}

/// Both sides are sent to the client; the error side only ends the handler early.
type Answer = Result<Reply, Box<Reply>>;

impl Reply {
    fn empty(status: StatusCode) -> Box<Self> {
        Box::new(Self {
            status,
            ..Self::default()
        })
    }

    fn json(status: StatusCode, body: &impl Serialize) -> Self {
        match serde_json::to_vec(body) {
            Ok(body) => Self {
                status,
                content: Content::Json(body),
                ..Self::default()
            },
            Err(_) => *Self::empty(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }

    fn into_response(self) -> Response<Body> {
        let (content_type, body) = match self.content {
            Content::Empty => (None, Body::empty()),
            Content::Json(body) => (Some(JSON_TYPE), Body::from(body)),
            Content::Text(body) => (Some("text/plain"), Body::from(body)),
            Content::Html(body) => (Some("text/html; charset=utf-8"), Body::from(body)),
        };
        let mut response = Response::new(body);
        *response.status_mut() = self.status;
        let headers = response.headers_mut();
        // Node's CORS for a server without a dev URL; a dev server keeps sign-in in Node.
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        );
        if let Some(content_type) = content_type {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        }
        if self.no_store {
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        }
        if self.dpop_challenge {
            headers.insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("DPoP"));
        }
        for cookie in self.cookies {
            headers.append(header::SET_COOKIE, cookie);
        }
        for (name, value) in self.more {
            headers.insert(name, value);
        }
        response
    }
}

fn preflight() -> Response<Body> {
    let mut response = Reply::empty(StatusCode::NO_CONTENT).into_response();
    let mut set = |name: HeaderName, value: String| {
        if let Ok(value) = HeaderValue::from_str(&value) {
            response.headers_mut().insert(name, value);
        }
    };
    set(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        BROWSER_API_CORS_ALLOWED_METHODS.join(", "),
    );
    set(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        BROWSER_API_CORS_ALLOWED_HEADERS.join(","),
    );
    set(header::ACCESS_CONTROL_MAX_AGE, "600".to_owned());
    response
}

fn no_store(answer: Answer) -> Answer {
    match answer {
        Ok(mut reply) => {
            reply.no_store = true;
            Ok(reply)
        }
        Err(mut reply) => {
            reply.no_store = true;
            Err(reply)
        }
    }
}

fn trace_id() -> String {
    let mut id = [0_u8; 16];
    match getrandom::fill(&mut id) {
        Ok(()) => hex::encode(id),
        Err(_) => "unavailable".to_owned(),
    }
}

/// A tagged error of `packages/contracts/src/environmentHttp.ts`.
fn failure(status: StatusCode, tag: &str, code: &str, fields: &[(&str, &str)]) -> Box<Reply> {
    let mut body = Map::new();
    body.insert("_tag".to_owned(), json!(tag));
    body.insert("code".to_owned(), json!(code));
    for (name, value) in fields {
        body.insert((*name).to_owned(), json!(value));
    }
    body.insert("traceId".to_owned(), json!(trace_id()));
    Box::new(Reply::json(status, &body))
}

fn auth_invalid(reason: &str, dpop_failure_reason: Option<&'static str>) -> Box<Reply> {
    let mut fields = vec![("reason", reason)];
    fields.extend(dpop_failure_reason.map(|reason| ("dpopFailureReason", reason)));
    failure(
        StatusCode::UNAUTHORIZED,
        "EnvironmentAuthInvalidError",
        "auth_invalid",
        &fields,
    )
}

fn invalid_credential(error: &ServerAuthInvalidCredentialError) -> Box<Reply> {
    auth_invalid("invalid_credential", error.dpop_failure_reason)
}

fn invalid_request(reason: &str) -> Box<Reply> {
    failure(
        StatusCode::BAD_REQUEST,
        "EnvironmentRequestInvalidError",
        "invalid_request",
        &[("reason", reason)],
    )
}

fn internal(reason: &'static str) -> impl Fn(ServerAuthInternalError) -> Box<Reply> {
    move |error| {
        // Only the tag: a cause can quote what it failed on.
        tracing::error!(
            reason,
            error = error.tag(),
            "environment api operation failed"
        );
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "EnvironmentInternalError",
            "internal_error",
            &[("reason", reason)],
        )
    }
}

fn check_failed(reason: &'static str) -> impl Fn(CredentialCheckError) -> Box<Reply> {
    move |error| match error {
        CredentialCheckError::Invalid(error) => invalid_credential(&error),
        CredentialCheckError::Internal(error) => internal(reason)(error),
    }
}

/// `authScopeRequiredResponse`: clients from before a permission know it by its parent.
fn scope_required(permission: &str) -> Box<Reply> {
    let scope = match permission {
        "relay:configure" => "relay:write",
        "filesystem:read" | "diagnostics:read" => "orchestration:read",
        "settings:write"
        | "providers:manage"
        | "environment:maintain"
        | "preview:operate"
        | "source-control:write"
        | "filesystem:write" => "orchestration:operate",
        "terminal:read" => "terminal:operate",
        scope => scope,
    };
    failure(
        StatusCode::FORBIDDEN,
        "EnvironmentScopeRequiredError",
        "insufficient_scope",
        &[("requiredScope", scope), ("requiredPermission", permission)],
    )
}

fn require_scope(session: &AuthenticatedSession, scope: &str) -> Result<(), Box<Reply>> {
    if session.scopes.iter().any(|held| held == scope) {
        Ok(())
    } else {
        Err(scope_required(scope))
    }
}

fn is_grant_scope(scope: &str) -> bool {
    scope != RETIRED_SCOPE && AUTH_ENVIRONMENT_SCOPES.contains(&scope)
}

/// Effect's answer to a payload its schema refuses.
fn undecodable() -> Box<Reply> {
    Reply::empty(StatusCode::BAD_REQUEST)
}

fn trimmed_non_empty(value: &str) -> Result<String, Box<Reply>> {
    match js_trim(value) {
        "" => Err(undecodable()),
        value => Ok(value.to_owned()),
    }
}

/// A request that passed `node_request`. Its body goes beside it, as `&Body` cannot cross an await.
struct Call {
    headers: HeaderMap,
    path: String,
    /// What the auth services read. It holds the caller's credentials.
    request: Value,
}

impl Call {
    async fn text(&self, body: Body, expected: &str) -> Result<String, Box<Reply>> {
        let content_type = match self.headers.get(header::CONTENT_TYPE) {
            None => JSON_TYPE.to_owned(),
            Some(value) => {
                let value = String::from_utf8_lossy(value.as_bytes()).to_lowercase();
                js_trim(value.split(';').next().unwrap_or_default()).to_owned()
            }
        };
        if content_type != expected {
            return Err(Box::new(Reply {
                status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
                content: Content::Text(format!("Unsupported content-type: {content_type}")),
                ..Reply::default()
            }));
        }
        Self::unlabelled_text(body).await
    }

    /// A body whose content type does not matter.
    async fn unlabelled_text(body: Body) -> Result<String, Box<Reply>> {
        let body = to_bytes(body, MAX_BODY_BYTES)
            .await
            .map_err(|_| Reply::empty(StatusCode::PAYLOAD_TOO_LARGE))?;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    async fn json(&self, body: Body) -> Result<Map<String, Value>, Box<Reply>> {
        let text = self.text(body, JSON_TYPE).await?;
        serde_json::from_str(&text).map_err(|_| undecodable())
    }

    /// The one field of a payload that has no other.
    async fn json_field(&self, body: Body, name: &str) -> Result<String, Box<Reply>> {
        text_field(&self.json(body).await?, name)?.ok_or_else(undecodable)
    }

    async fn form(&self, body: Body) -> Result<Form, Box<Reply>> {
        let text = self.text(body, FORM_TYPE).await?;
        // As `URLSearchParams` reads a string.
        let text = text.strip_prefix('?').unwrap_or(&text);
        Ok(Form(
            text.split('&')
                .filter(|pair| !pair.is_empty())
                .map(|pair| {
                    let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                    (percent_decode(name, true), percent_decode(value, true))
                })
                .collect(),
        ))
    }

    fn is_https(&self) -> bool {
        request_url(&self.request).is_some_and(|url| url.scheme() == "https")
    }
}

/// `optionalKey(TrimmedNonEmptyString)`: absent is fine, and `null` is not.
fn text_field(payload: &Map<String, Value>, name: &str) -> Result<Option<String>, Box<Reply>> {
    match payload.get(name) {
        None => Ok(None),
        Some(Value::String(value)) => trimmed_non_empty(value).map(Some),
        Some(_) => Err(undecodable()),
    }
}

struct Form(Vec<(String, String)>);

impl Form {
    /// A repeated field decodes as a list, which no field of the token exchange is.
    fn raw(&self, name: &str) -> Result<Option<&str>, Box<Reply>> {
        let mut values = self.0.iter().filter(|(key, _)| key == name);
        match (values.next(), values.next()) {
            (_, Some(_)) => Err(undecodable()),
            (value, None) => Ok(value.map(|(_, value)| value.as_str())),
        }
    }

    fn text(&self, name: &str) -> Result<Option<String>, Box<Reply>> {
        self.raw(name)?.map(trimmed_non_empty).transpose()
    }

    fn one_of(&self, name: &str, allowed: &[&str]) -> Result<Option<&str>, Box<Reply>> {
        match self.raw(name)? {
            Some(value) if !allowed.contains(&value) => Err(undecodable()),
            value => Ok(value),
        }
    }
}

/// `AuthTokenExchangeRequest`.
struct TokenExchange {
    subject_token: String,
    renews: bool,
    scope: Option<String>,
    /// `AuthClientPresentationMetadata`.
    presented: Value,
}

impl TokenExchange {
    fn decode(form: &Form) -> Result<Self, Box<Reply>> {
        form.one_of("grant_type", &[TOKEN_EXCHANGE_GRANT])?
            .ok_or_else(undecodable)?;
        form.one_of("requested_token_type", &[AUTH_ACCESS_TOKEN_TYPE])?
            .ok_or_else(undecodable)?;
        let subject_token_type = form
            .one_of(
                "subject_token_type",
                &[BOOTSTRAP_TOKEN_TYPE, AUTH_ACCESS_TOKEN_TYPE],
            )?
            .ok_or_else(undecodable)?;
        let mut presented = Map::new();
        if let Some(label) = form.text("client_label")? {
            presented.insert("label".to_owned(), json!(label));
        }
        if let Some(device_type) = form.one_of("client_device_type", &DEVICE_TYPES)? {
            presented.insert("deviceType".to_owned(), json!(device_type));
        }
        if let Some(os) = form.text("client_os")? {
            presented.insert("os".to_owned(), json!(os));
        }
        Ok(Self {
            subject_token: form.text("subject_token")?.ok_or_else(undecodable)?,
            renews: subject_token_type == AUTH_ACCESS_TOKEN_TYPE,
            scope: form.text("scope")?,
            presented: Value::Object(presented),
        })
    }

    /// `None` when the request names no scope. Scopes nobody can grant are left out.
    fn requested_scopes(&self) -> Result<Option<Vec<String>>, Box<Reply>> {
        let Some(scope) = &self.scope else {
            return Ok(None);
        };
        let mut scopes = parse_oauth_scope(scope).unwrap_or_default();
        scopes.retain(|scope| is_grant_scope(scope));
        if scopes.is_empty() {
            return Err(invalid_request("invalid_scope"));
        }
        Ok(Some(scopes))
    }
}

/// `AuthCreatePairingCredentialInput`.
fn decode_pairing_input(
    payload: &Map<String, Value>,
) -> Result<IssuePairingCredentialInput, Box<Reply>> {
    let scopes = match payload.get("scopes") {
        None => None,
        Some(Value::Array(scopes)) => Some(
            scopes
                .iter()
                .map(|scope| {
                    let scope = scope.as_str().filter(|scope| is_grant_scope(scope));
                    scope.map(str::to_owned).ok_or_else(undecodable)
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => return Err(undecodable()),
    };
    let access = match payload.get("access") {
        None => None,
        Some(access) => Some(
            access
                .as_str()
                .and_then(AuthMcpClientAccess::parse)
                .ok_or_else(undecodable)?,
        ),
    };
    let is_peer_link = match payload.get("purpose") {
        None => false,
        Some(purpose) if purpose == "peer-link" && access.is_some() => true,
        Some(_) => return Err(undecodable()),
    };
    Ok(IssuePairingCredentialInput {
        label: text_field(payload, "label")?,
        scopes,
        access,
        is_peer_link,
    })
}

/// `None` when the cookie cannot be written.
fn session_cookie(
    name: &str,
    token: &str,
    expires_at_ms: i64,
    secure: bool,
) -> Option<HeaderValue> {
    cookie(
        name,
        &encode_uri_component(token),
        "",
        expires_at_ms,
        secure,
    )
}

fn expired_cookie(name: &str, secure: bool) -> Option<HeaderValue> {
    cookie(name, "", "; Max-Age=0", 0, secure)
}

fn cookie(
    name: &str,
    value: &str,
    max_age: &str,
    expires_at_ms: i64,
    secure: bool,
) -> Option<HeaderValue> {
    let expires = Timestamp::from_millisecond(expires_at_ms).ok()?;
    let expires = expires.strftime("%a, %d %b %Y %H:%M:%S GMT");
    let secure = if secure { "; Secure" } else { "" };
    let cookie = format!(
        "{name}={value}{max_age}; Path=/; Expires={expires}; HttpOnly{secure}; SameSite=Lax"
    );
    HeaderValue::from_str(&cookie).ok()
}

fn cookie_failed() -> Box<Reply> {
    failure(
        StatusCode::INTERNAL_SERVER_ERROR,
        "EnvironmentInternalError",
        "internal_error",
        &[("reason", "browser_session_cookie_failed")],
    )
}

/// The scopes of a request that [`AuthRoutes::admit`] let in.
pub struct Caller(Vec<String>);

impl Caller {
    /// For a route that signs its requests in otherwise.
    pub fn of(session: &AuthenticatedSession) -> Self {
        Self(session.scopes.clone())
    }

    /// `requireEnvironmentScope`.
    pub fn require(&self, scope: &str) -> Result<(), Box<Response<Body>>> {
        if self.0.iter().any(|held| held == scope) {
            Ok(())
        } else {
            Err(Box::new(scope_required(scope).into_response()))
        }
    }
}

/// A tagged error of `packages/contracts/src/environmentHttp.ts` with a `reason`.
pub fn tagged_failure(status: StatusCode, tag: &str, code: &str, reason: &str) -> Response<Body> {
    failure(status, tag, code, &[("reason", reason)]).into_response()
}

/// `EnvironmentInternalError`. `detail` is what the user may read of the failure.
pub fn internal_failure(reason: &str, detail: Option<&str>) -> Response<Body> {
    let mut fields = vec![("reason", reason)];
    fields.extend(detail.map(|detail| ("detail", detail)));
    let (tag, code) = ("EnvironmentInternalError", "internal_error");
    failure(StatusCode::INTERNAL_SERVER_ERROR, tag, code, &fields).into_response()
}

/// The auth routes, over the one [`EnvironmentAuth`] that writes.
pub struct AuthRoutes {
    auth: EnvironmentAuth,
    transport_policy: TransportPolicySource,
    mcp: McpSignIn,
    relay_credentials: ConnectCredentials,
    connect: Arc<ConnectOwner>,
}

impl AuthRoutes {
    pub fn new(
        auth: EnvironmentAuth,
        transport_policy: TransportPolicySource,
        mcp: McpSignIn,
        relay_credentials: ConnectCredentials,
        connect: Arc<ConnectOwner>,
    ) -> Self {
        Self {
            auth,
            transport_policy,
            mcp,
            relay_credentials,
            connect,
        }
    }

    pub fn auth(&self) -> &EnvironmentAuth {
        &self.auth
    }

    pub fn connect(&self) -> &Arc<ConnectOwner> {
        &self.connect
    }

    /// `EnvironmentAuthenticatedAuth` for a route that is served elsewhere. `path` is the
    /// request's, and `request` what `node_request` read of it.
    pub async fn admit(
        &self,
        headers: HeaderMap,
        path: &str,
        request: Value,
    ) -> Result<Caller, Box<Response<Body>>> {
        let call = Call {
            headers,
            path: path.to_owned(),
            request,
        };
        let session = self.authenticate(&call).await;
        let session = session.map_err(|reply| Box::new(reply.into_response()))?;
        Ok(Caller(session.scopes))
    }

    /// Answers any request whose path [`covers`] accepts. `peer` is the connection's address.
    pub async fn serve(&self, parts: Parts, body: Body, peer: IpAddr) -> Response<Body> {
        if parts.method == Method::OPTIONS {
            return preflight();
        }
        match self.answer(parts, body, peer).await {
            Ok(reply) => reply.into_response(),
            Err(reply) => reply.into_response(),
        }
    }

    async fn answer(&self, parts: Parts, body: Body, peer: IpAddr) -> Answer {
        let route = Route::of(&parts.method, parts.uri.path())
            .ok_or_else(|| Reply::empty(StatusCode::NOT_FOUND))?;
        // `x-forwarded-proto` says so when ortresd ended TLS (mtls_server.rs).
        let request =
            node_request(&parts, peer, false).map_err(|_| Reply::empty(StatusCode::BAD_REQUEST))?;
        let call = Call {
            path: parts.uri.path().to_owned(),
            headers: parts.headers,
            request,
        };
        match route {
            Route::Session => self.session(&call).await,
            Route::BrowserSession => self.browser_session(&call, body).await,
            Route::Token => self.token(&call, body).await,
            Route::Relay(request) => self.relay(request, &call, body).await,
            Route::Mcp(route) => self.mcp_route(route, &call, body).await,
            _ => {
                let session = self.authenticate(&call).await?;
                self.authenticated(route, &call, body, &session).await
            }
        }
    }

    /// The proof is the relay's whole credential, so these have no session.
    async fn relay(&self, request: RelayRequest, call: &Call, body: Body) -> Answer {
        let proof = call.json_field(body, "proof").await?;
        match self.relay_credentials.answer(request, proof).await {
            Ok(answer) => no_store(Ok(Reply::json(StatusCode::OK, &answer))),
            Err(refusal) => Err(connect_refusal(&refusal)),
        }
    }

    async fn connect_route(
        &self,
        request: ConnectRequest,
        call: &Call,
        body: Body,
        session: &AuthenticatedSession,
    ) -> Answer {
        let payload = if request.has_payload() {
            call.json(body).await?
        } else {
            Map::new()
        };
        if !request.is_readable(&payload) {
            return Err(undecodable());
        }
        require_scope(session, request.scope())?;
        let may_link = ["relay:configure", "relay:write"]
            .iter()
            .all(|scope| require_scope(session, scope).is_ok());
        let answer = self.connect.answer(request, &payload, may_link).await;
        let answer = answer.map_err(|refused| match refused {
            Refused::Undecodable => undecodable(),
            Refused::Stopping => Reply::empty(StatusCode::SERVICE_UNAVAILABLE),
            Refused::Refusal(refusal) => connect_refusal(&refusal),
        })?;
        let reply = Ok(Reply::json(StatusCode::OK, &answer));
        if request.is_secret() {
            no_store(reply)
        } else {
            reply
        }
    }

    /// `layerAuthenticatedAuth`.
    async fn authenticate(&self, call: &Call) -> Result<AuthenticatedSession, Box<Reply>> {
        let peer = call.request.pointer("/source/remoteAddress");
        let kind = classify_request_transport(&TransportRequest::from_headers(
            peer.and_then(Value::as_str),
            &call.headers,
        ));
        // A private transport is allowed under every policy, so the settings decide nothing there.
        if !transport_allowed_by_policy(kind, RemoteTransportPolicy::PrivateE2eeOnly) {
            let policy = (self.transport_policy)()
                .ok_or_else(|| Reply::empty(StatusCode::SERVICE_UNAVAILABLE))?;
            if !transport_allowed_by_policy(kind, policy) {
                return Err(Box::new(Reply::json(
                    StatusCode::FORBIDDEN,
                    &json!({
                        "code": "REMOTE_TRANSPORT_NOT_ALLOWED",
                        "message": TRANSPORT_REFUSAL,
                    }),
                )));
            }
        }
        self.auth
            .authenticate_http_request(&call.request)
            .await
            .map_err(|error| match error {
                AuthenticateError::Credential(error) => refused_session(&call.request, &error),
                AuthenticateError::Internal(error) => internal("internal_error")(error),
            })
    }

    async fn session(&self, call: &Call) -> Answer {
        let state = self
            .auth
            .get_session_state(&call.request)
            .await
            .map_err(internal("internal_error"))?;
        let mut reply = Reply::json(StatusCode::OK, &state);
        let sessions = &self.auth.inner.sessions;
        let credential = select_request_credential(
            &call.request,
            sessions.cookie_name(),
            sessions.legacy_cookie_name(),
        );
        if let (Some(credential), Some(expires_at_ms)) = (credential, state.expires_at_ms)
            && credential.source == RequestCredentialSource::LegacyCookie
            && state.authenticated
            && state.session_method.as_deref() == Some("browser-session-cookie")
        {
            let cookie = session_cookie(
                sessions.cookie_name(),
                credential.token.value(),
                expires_at_ms,
                call.is_https(),
            );
            reply.cookies.push(cookie.ok_or_else(cookie_failed)?);
            reply.no_store = true;
        }
        Ok(reply)
    }

    async fn browser_session(&self, call: &Call, body: Body) -> Answer {
        let secure = call.is_https();
        let request = &call.request;
        let credential = call.json_field(body, "credential").await?;
        let sessions = &self.auth.inner.sessions;
        let previous = select_request_credential(
            request,
            sessions.cookie_name(),
            sessions.legacy_cookie_name(),
        )
        .filter(|previous| is_browser_cookie_credential(previous.source));
        let created = self
            .auth
            .create_browser_session(
                &credential,
                derive_auth_client_metadata(request, None),
                previous.as_ref().map(|previous| previous.token.value()),
            )
            .await
            .map_err(check_failed("browser_session_issuance_failed"))?;
        let normal_name = sessions.cookie_name();
        let mut cookies = vec![session_cookie(
            created.cookie_name.as_deref().unwrap_or(normal_name),
            created.session_token.value(),
            created.response.expires_at_ms,
            secure,
        )];
        if created.expire_normal_cookie {
            cookies.push(expired_cookie(normal_name, secure));
        }
        let cookies: Option<Vec<HeaderValue>> = cookies.into_iter().collect();
        Ok(Reply {
            no_store: true,
            cookies: cookies.ok_or_else(cookie_failed)?,
            ..Reply::json(StatusCode::OK, &created.response)
        })
    }

    async fn token(&self, call: &Call, body: Body) -> Answer {
        let request = &call.request;
        let exchange = TokenExchange::decode(&call.form(body).await?)?;
        let requested_scopes = exchange.requested_scopes()?;
        let has_proof = request
            .pointer("/headers/dpop")
            .and_then(Value::as_str)
            .is_some_and(|proof| !proof.is_empty());
        // A bootstrap exchange leaves the proof unspent: its key is not always trusted.
        let proof = if has_proof {
            let input = RequestDpopProofInput {
                request,
                proof: None,
                expected_thumbprint: None,
                expected_access_token: None,
            };
            let checked = check_request_dpop_proof(&input, self.auth.now_ms());
            Some(checked.map_err(|error| {
                let mut reply = invalid_credential(&error);
                reply.dpop_challenge = true;
                reply
            })?)
        } else {
            None
        };
        no_store(
            self.exchange(request, exchange, requested_scopes, proof)
                .await,
        )
    }

    async fn exchange(
        &self,
        request: &Value,
        exchange: TokenExchange,
        requested_scopes: Option<Vec<String>>,
        proof: Option<CheckedDpopProof>,
    ) -> Answer {
        const FAILED: &str = "access_token_issuance_failed";
        let thumbprint = proof.as_ref().map(|proof| proof.thumbprint().to_owned());
        if exchange.renews {
            if requested_scopes.is_some() {
                return Err(invalid_request("invalid_scope"));
            }
            let (Some(proof), Some(thumbprint)) = (proof, thumbprint) else {
                let mut reply = auth_invalid("invalid_credential", None);
                reply.dpop_challenge = true;
                return Err(reply);
            };
            let spend = proof.consume(Arc::clone(&self.auth.inner.secrets));
            let renewed = self
                .auth
                .renew_access_token(&exchange.subject_token, &thumbprint, spend)
                .await
                .map_err(check_failed(FAILED))?;
            return Ok(Reply::json(StatusCode::OK, &renewed));
        }
        let issued = self
            .auth
            .exchange_bootstrap_credential_for_access_token(
                &exchange.subject_token,
                requested_scopes.as_deref(),
                derive_auth_client_metadata(request, Some(&exchange.presented)),
                thumbprint.as_deref(),
            )
            .await
            .map_err(|error| match error {
                BootstrapExchangeError::Invalid(error) => invalid_credential(&error),
                BootstrapExchangeError::InvalidRequest(error) => {
                    invalid_request(server_auth_invalid_request_reason(error))
                }
                BootstrapExchangeError::ConnectApprovalPending(_) => failure(
                    StatusCode::FORBIDDEN,
                    "EnvironmentConnectApprovalPendingError",
                    "connect_approval_pending",
                    &[],
                ),
                BootstrapExchangeError::Internal(error) => internal(FAILED)(error),
            })?;
        Ok(Reply::json(StatusCode::OK, &issued))
    }

    /// The payload is decoded before the scope is checked, as Node's router does.
    async fn authenticated(
        &self,
        route: Route,
        call: &Call,
        body: Body,
        session: &AuthenticatedSession,
    ) -> Answer {
        let auth = &self.auth;
        let id = &session.session_id;
        let answer = match route {
            Route::Session
            | Route::BrowserSession
            | Route::Token
            | Route::Relay(_)
            | Route::Mcp(_) => {
                return Err(Reply::empty(StatusCode::NOT_FOUND));
            }
            Route::Connect(request) => {
                return self.connect_route(request, call, body, session).await;
            }
            Route::Ticket => return self.ticket(session, None),
            Route::TicketFor => {
                let ticket_use = match call.path.rsplit('/').next() {
                    Some("rpc") => AuthWebSocketTicketUse::Rpc,
                    Some("media") => AuthWebSocketTicketUse::Media,
                    _ => return Err(undecodable()),
                };
                return self.ticket(session, Some(ticket_use));
            }
            Route::PairingToken => {
                let input = decode_pairing_input(&call.json(body).await?)?;
                return self.pairing_token(session, input).await;
            }
            Route::RevokePairingLink => {
                let link = call.json_field(body, "id").await?;
                require_scope(session, AUTH_ACCESS_WRITE_SCOPE)?;
                let revoked = auth.revoke_pairing_link(&link).await;
                json!({ "revoked": revoked.map_err(internal("pairing_link_revoke_failed"))? })
            }
            Route::RevokeClient => {
                const FAILED: &str = "client_session_revoke_failed";
                let target = call.json_field(body, "sessionId").await?;
                require_scope(session, AUTH_ACCESS_WRITE_SCOPE)?;
                let revoked = auth.revoke_client_session(id, &target).await;
                let revoked = revoked.map_err(|error| match error {
                    RevokeClientSessionError::Forbidden(_) => failure(
                        StatusCode::FORBIDDEN,
                        "EnvironmentOperationForbiddenError",
                        "operation_forbidden",
                        &[("reason", "current_session_revoke_not_allowed")],
                    ),
                    RevokeClientSessionError::Internal(error) => internal(FAILED)(error),
                })?;
                json!({ "revoked": revoked })
            }
            Route::RevokeOtherClients => {
                require_scope(session, AUTH_ACCESS_WRITE_SCOPE)?;
                let revoked = auth.revoke_other_client_sessions(id).await;
                let revoked = revoked.map_err(internal("client_session_revoke_failed"))?;
                json!({ "revokedCount": revoked })
            }
            Route::ApproveConnectDevice => {
                let link = call.json_field(body, "pairingLinkId").await?;
                require_scope(session, AUTH_ACCESS_WRITE_SCOPE)?;
                let approved = auth.approve_connect_device(&link).await;
                json!({ "approved": approved.map_err(internal("connect_device_approve_failed"))? })
            }
            Route::RevokeConnectDevice => {
                let thumbprint = call.json_field(body, "proofKeyThumbprint").await?;
                require_scope(session, AUTH_ACCESS_WRITE_SCOPE)?;
                let revoked = auth.revoke_connect_device(&thumbprint).await;
                json!({ "revoked": revoked.map_err(internal("connect_device_revoke_failed"))? })
            }
        };
        Ok(Reply::json(StatusCode::OK, &answer))
    }

    fn ticket(
        &self,
        session: &AuthenticatedSession,
        ticket_use: Option<AuthWebSocketTicketUse>,
    ) -> Answer {
        let issued = self
            .auth
            .issue_web_socket_ticket(
                &session.session_id,
                session.proof_key_thumbprint.as_deref(),
                ticket_use,
            )
            .map_err(internal("websocket_ticket_issuance_failed"));
        no_store(issued.map(|ticket| Reply::json(StatusCode::OK, &ticket)))
    }

    async fn pairing_token(
        &self,
        session: &AuthenticatedSession,
        input: IssuePairingCredentialInput,
    ) -> Answer {
        require_scope(session, AUTH_ACCESS_WRITE_SCOPE)?;
        let delegated = match input.access {
            Some(access) => mcp_client_scopes(access),
            None => input.scopes.clone().unwrap_or_else(standard_client_scopes),
        };
        let mut seen: Vec<&String> = Vec::new();
        for scope in &delegated {
            if seen.contains(&scope) {
                return Err(invalid_request("invalid_scope"));
            }
            seen.push(scope);
        }
        if delegated.is_empty() {
            return Err(invalid_request("invalid_scope"));
        }
        for scope in &delegated {
            require_scope(session, scope)?;
        }
        let issued = self.auth.issue_pairing_credential(input).await;
        let issued = issued.map_err(|error| match error {
            CreatePairingLinkError::Internal(error) => {
                internal("pairing_credential_issuance_failed")(error)
            }
            CreatePairingLinkError::PolicyRefused(error) => Box::new(Reply::json(
                StatusCode::FORBIDDEN,
                &json!({
                    "_tag": "EnvironmentHttpForbiddenError",
                    "message": error.to_string(),
                }),
            )),
        })?;
        Ok(Reply::json(StatusCode::OK, &issued))
    }
}

fn connect_refusal(refusal: &ConnectRefusal) -> Box<Reply> {
    Box::new(Reply::json(refusal.status, &refusal.body()))
}

/// `appendDpopChallengeOnUnauthorized`.
fn refused_session(request: &Value, error: &ServerAuthCredentialError) -> Box<Reply> {
    let mut reply = auth_invalid(
        server_auth_credential_reason(error),
        server_auth_dpop_failure_reason(error),
    );
    reply.dpop_challenge = request
        .pointer("/headers/authorization")
        .and_then(Value::as_str)
        .and_then(|value| value.get(..5))
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("DPoP "));
    reply
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "http_routes_tests.rs"]
pub(crate) mod tests;
