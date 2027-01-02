//! How MCP clients and linked environments sign in: the routes of `auth/mcpOAuthHttp.ts` and
//! `peer/http.ts`, and the credentials that `/mcp` takes from them.

use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderName, HeaderValue, Method, StatusCode, header};
use futures::FutureExt as _;
use ortres_shared::thread_links::decode_uri_component;
use ortres_store::auth_sessions::AUTH_ENVIRONMENT_SCOPES;
use reqwest::Url;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::mcp_oauth::{
    Authorization, AuthorizationRefusal, AuthorizationRequest, Decision, McpOAuth, OAuthError,
    Registration, TokenRequest, Urls,
};
use super::{
    Answer, AuthRoutes, Call, Content, Reply, SwitchSource, Switches, no_store, text_field,
    trimmed_non_empty, undecodable,
};
use crate::auth::environment_auth::AuthenticateError;
use crate::auth::environment_auth::bootstrap_exchange_result::{
    parse_bearer_token, request_header,
};
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::js_trim;
use crate::mcp::mcp_invocation_context::{
    ClientModes, MODE_LIMIT_HEADER, McpCapability, McpClientCaller, McpInvocationScope,
    OrchestrationV2LinkedSender, SENDER_THREAD_HEADER,
};
use crate::peer::peer_client_pairing::{
    IssueClientPairingError, LinkPairing, PeerClientPairingIssuer, PeerLinkClientPairingRequest,
};
use crate::policy::managed_policy;
use crate::request_url::request_url;

const RESOURCE: &str = "/.well-known/oauth-protected-resource";
const MCP_RESOURCE: &str = "/.well-known/oauth-protected-resource/mcp";
const AUTHORIZATION_SERVER: &str = "/.well-known/oauth-authorization-server";
pub(super) const DOCUMENTS: [&str; 3] = [RESOURCE, MCP_RESOURCE, AUTHORIZATION_SERVER];
/// `MCP_OAUTH_SCOPES`.
const SCOPES: [&str; 2] = ["orchestration:read", "orchestration:operate"];
/// The page of the web app that asks for the approval.
const APPROVAL_PAGE: &str = "/connect-agent";
/// `HOSTED_APPROVAL_PATH`: the same page of the hosted app.
const HOSTED_APPROVAL_PAGE: &str = "/approve-agent";
const PAGE_HEADERS: [(&str, &str); 5] = [
    (
        "content-security-policy",
        "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'",
    ),
    ("x-frame-options", "DENY"),
    ("cache-control", "no-store"),
    ("referrer-policy", "no-referrer"),
    ("x-content-type-options", "nosniff"),
];

/// `renderErrorPage`, around the description.
const ERROR_PAGE: [&str; 2] = [
    r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <meta name="color-scheme" content="light dark" />
    <title>Sign-in failed</title>
    <style>
  :root { color-scheme: light dark; font-family: ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif; }
  body { margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 32px 16px; background: #f6f7f9; color: #17191f; }
  main { width: min(100%, 440px); }
  h1 { margin: 0 0 8px; font-size: 20px; }
  p { margin: 0 0 12px; line-height: 1.5; color: #4b5060; }
  @media (prefers-color-scheme: dark) {
    body { background: #0f1115; color: #e6e8ee; }
    p { color: #a0a6b4; }
  }
</style>
  </head>
  <body>
    <main><h1>This sign-in cannot continue</h1>
    <p>"#,
    r#"</p>
    <p>Close this page and start the sign-in again from your agent.</p></main>
  </body>
</html>"#,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum McpRoute {
    ProtectedResource,
    AuthorizationServer,
    Register,
    Authorize,
    Approval,
    Decision,
    Token,
    Revoke,
    ClientPairing,
}

impl McpRoute {
    pub(super) fn of(method: &Method, path: &str) -> Option<Self> {
        // Effect answers HEAD with the GET route, and hyper leaves out the body.
        if method == Method::GET || method == Method::HEAD {
            return match path {
                RESOURCE | MCP_RESOURCE => Some(Self::ProtectedResource),
                AUTHORIZATION_SERVER => Some(Self::AuthorizationServer),
                "/oauth/mcp/authorize" => Some(Self::Authorize),
                _ => None,
            };
        }
        if method != Method::POST {
            return None;
        }
        match path {
            "/oauth/mcp/register" => Some(Self::Register),
            "/oauth/mcp/approval" => Some(Self::Approval),
            "/oauth/mcp/decision" => Some(Self::Decision),
            "/oauth/mcp/token" => Some(Self::Token),
            "/oauth/mcp/revoke" => Some(Self::Revoke),
            "/api/peer-link/client-pairing" => Some(Self::ClientPairing),
            _ => None,
        }
    }
}

/// What the routes here need beside `EnvironmentAuth`.
pub struct McpSignIn {
    oauth: McpOAuth,
    switches: SwitchSource,
    environment_id: String,
    /// Where an outside client's thread links go.
    hosted_app_url: String,
    /// `agentApprovalAppUrlConfig`.
    agent_approval_app_url: String,
}

impl McpSignIn {
    pub fn open(
        secrets: &ServerSecretStore,
        switches: SwitchSource,
        environment_id: String,
        hosted_app_url: String,
        agent_approval_app_url: String,
    ) -> Result<Self, String> {
        Ok(Self {
            oauth: McpOAuth::open(secrets)?,
            switches,
            environment_id,
            hosted_app_url,
            agent_approval_app_url,
        })
    }
}

/// Why `/mcp` does not serve a client.
#[derive(Debug, PartialEq)]
pub enum McpRefusal {
    /// With what `www-authenticate` says.
    Credential(String),
    ModeLimit,
    LinkedEnvironmentsOff,
}

/// `AuthMcpApprovalDetails`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalDetails<'a> {
    client_name: &'a str,
    redirect_host: String,
    environment_host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    csrf_token: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    one_click_access: Option<Vec<AuthMcpClientAccess>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime_mode_ceiling: Option<Value>,
}

fn refused(status: StatusCode, body: &impl Serialize) -> Box<Reply> {
    Box::new(Reply::json(status, body))
}

fn message(status: StatusCode, tag: &str, message: &str) -> Box<Reply> {
    refused(status, &json!({ "_tag": tag, "message": message }))
}

fn approval_error(text: &str) -> Box<Reply> {
    message(StatusCode::BAD_REQUEST, "AuthMcpApprovalError", text)
}

fn oauth_error(error: &OAuthError) -> Box<Reply> {
    refused(StatusCode::BAD_REQUEST, error)
}

fn redirect_to(url: &str) -> Reply {
    Reply::json(StatusCode::OK, &json!({ "redirectTo": url }))
}

fn redirect(location: &str) -> Answer {
    let location = HeaderValue::from_str(location).map_err(|_| undecodable())?;
    Ok(Reply {
        status: StatusCode::FOUND,
        more: vec![
            (header::LOCATION, location),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
        ],
        ..Reply::default()
    })
}

/// `description` is one of this server's own texts, so nothing in it is escaped.
fn error_page(description: &'static str) -> Reply {
    let [before, after] = ERROR_PAGE;
    Reply {
        status: StatusCode::BAD_REQUEST,
        content: Content::Html(format!("{before}{description}{after}")),
        more: PAGE_HEADERS
            .into_iter()
            .map(|(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect(),
        ..Reply::default()
    }
}

/// `optionalKey(String)`: absent is fine, and `null` is not.
fn optional_text(payload: &Map<String, Value>, name: &str) -> Result<Option<String>, Box<Reply>> {
    match payload.get(name) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(undecodable()),
    }
}

fn object<'a>(
    payload: &'a Map<String, Value>,
    name: &str,
) -> Result<&'a Map<String, Value>, Box<Reply>> {
    let field = payload.get(name).and_then(Value::as_object);
    field.ok_or_else(undecodable)
}

fn access(payload: &Map<String, Value>) -> Result<AuthMcpClientAccess, Box<Reply>> {
    let access = payload.get("access").and_then(Value::as_str);
    access
        .and_then(AuthMcpClientAccess::parse)
        .ok_or_else(undecodable)
}

fn authorization_request(payload: &Map<String, Value>) -> Result<AuthorizationRequest, Box<Reply>> {
    let text = |name: &str| optional_text(payload, name);
    Ok(AuthorizationRequest {
        response_type: text("response_type")?,
        client_id: text("client_id")?,
        redirect_uri: text("redirect_uri")?,
        code_challenge: text("code_challenge")?,
        code_challenge_method: text("code_challenge_method")?,
        state: text("state")?,
        resource: text("resource")?,
    })
}

/// `AuthMcpApprovalDecision`; `None` is `deny`.
fn decode_decision(payload: &Map<String, Value>) -> Result<Option<Decision>, Box<Reply>> {
    match payload.get("_tag").and_then(Value::as_str) {
        Some("deny") => Ok(None),
        Some("pairing-code") => Ok(Some(Decision::PairingCode {
            access: access(payload)?,
            code: text_field(payload, "code")?.ok_or_else(undecodable)?,
        })),
        Some("browser-session") => Ok(Some(Decision::BrowserSession {
            access: access(payload)?,
            csrf_token: optional_text(payload, "csrfToken")?.ok_or_else(undecodable)?,
        })),
        _ => Err(undecodable()),
    }
}

/// `AuthMcpClientRegistration`, or Effect's words for the first thing wrong with it.
fn decode_registration(text: &str) -> Result<Registration, String> {
    let metadata: Value =
        serde_json::from_str(text).map_err(|_| "Expected a valid JSON string".to_owned())?;
    let metadata = metadata.as_object().ok_or("Expected object")?;
    let text = |name: &str| match metadata.get(name) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("Expected string\n  at [\"{name}\"]")),
    };
    let client_name = text("client_name")?;
    let software_id = text("software_id")?;
    let redirect_uris = match metadata.get("redirect_uris") {
        None => Vec::new(),
        Some(Value::Array(uris)) => uris
            .iter()
            .enumerate()
            .map(|(index, uri)| {
                let uri = uri.as_str().map(str::to_owned);
                uri.ok_or_else(|| format!("Expected string\n  at [\"redirect_uris\"][{index}]"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("Expected array\n  at [\"redirect_uris\"]".to_owned()),
    };
    text("token_endpoint_auth_method")?;
    Ok(Registration {
        client_name,
        software_id,
        redirect_uris,
    })
}

/// `PeerLinkClientPairingRequest`.
fn decode_client_pairing(
    payload: &Map<String, Value>,
) -> Result<PeerLinkClientPairingRequest, Box<Reply>> {
    let scopes = payload.get("scopes").and_then(Value::as_array);
    let scopes = scopes.ok_or_else(undecodable)?.iter().map(|scope| {
        let scope = scope.as_str();
        let scope = scope.filter(|scope| AUTH_ENVIRONMENT_SCOPES.contains(scope));
        scope.map(str::to_owned).ok_or_else(undecodable)
    });
    let link = match payload.get("link") {
        None => None,
        Some(_) => Some(LinkPairing {
            access: access(object(payload, "link")?)?,
        }),
    };
    Ok(PeerLinkClientPairingRequest {
        scopes: scopes.collect::<Result<_, _>>()?,
        client_label: text_field(payload, "clientLabel")?.ok_or_else(undecodable)?,
        link,
    })
}

/// `URL.host`.
fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    url.port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"))
}

/// Where the owner approves a client by signing in to Ortres Connect: only for a request that came
/// through the tunnel of this server's link, whose public name is `linked_hostname`.
fn hosted_approval_url(
    app_url: &str,
    environment_id: &str,
    issuer: &str,
    linked_hostname: &str,
    query: &str,
) -> Option<String> {
    if Url::parse(issuer).ok()?.host_str() != Some(linked_hostname) {
        return None;
    }
    let mut url = Url::parse(app_url).ok()?.join(HOSTED_APPROVAL_PAGE).ok()?;
    url.set_query(Some(query));
    // `URLSearchParams.set`: the first one is replaced where it is, and the others go.
    let mut is_set = false;
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (name, value) in url.query_pairs() {
        if name != "environment" {
            pairs.push((name.into_owned(), value.into_owned()));
        } else if !is_set {
            is_set = true;
            pairs.push((name.into_owned(), environment_id.to_owned()));
        }
    }
    if !is_set {
        pairs.push(("environment".to_owned(), environment_id.to_owned()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
    Some(url.into())
}

/// `parseModeLimit`.
fn mode_limit(value: &str) -> Option<ClientModes> {
    let (runtime_mode, interaction_mode) = js_trim(value).split_once('/')?;
    let modes = json!({ "runtimeMode": runtime_mode, "interactionMode": interaction_mode });
    serde_json::from_value(modes).ok()
}

/// The thread a linked environment calls for. A malformed header only loses the name.
fn sender_thread(value: &str) -> Option<OrchestrationV2LinkedSender> {
    let mut parts = js_trim(value).split('/').map(decode_uri_component);
    let (environment_id, thread_id, title) = (parts.next()??, parts.next()??, parts.next()??);
    if parts.next().is_some() {
        return None;
    }
    Some(OrchestrationV2LinkedSender {
        environment_id: trimmed_non_empty(&environment_id).ok()?,
        thread_id: trimmed_non_empty(&thread_id).ok()?,
        title,
    })
}

impl AuthRoutes {
    pub(super) async fn mcp_route(&self, route: McpRoute, call: &Call, body: Body) -> Answer {
        let urls = Urls::of(&call.request);
        match route {
            McpRoute::ProtectedResource => Ok(Reply::json(
                StatusCode::OK,
                &json!({
                    "resource": urls.resource,
                    "authorization_servers": [urls.issuer],
                    "scopes_supported": SCOPES,
                    "bearer_methods_supported": ["header"],
                    "resource_name": "Ortres",
                }),
            )),
            McpRoute::AuthorizationServer => {
                let endpoint = |name: &str| format!("{}/oauth/mcp/{name}", urls.issuer);
                Ok(Reply::json(
                    StatusCode::OK,
                    &json!({
                        "issuer": urls.issuer,
                        "authorization_endpoint": endpoint("authorize"),
                        "token_endpoint": endpoint("token"),
                        "registration_endpoint": endpoint("register"),
                        "revocation_endpoint": endpoint("revoke"),
                        "response_types_supported": ["code"],
                        "grant_types_supported": ["authorization_code"],
                        "code_challenge_methods_supported": ["S256"],
                        "token_endpoint_auth_methods_supported": ["none"],
                        "scopes_supported": SCOPES,
                        "authorization_response_iss_parameter_supported": true,
                    }),
                ))
            }
            McpRoute::Register => self.register(body).await,
            McpRoute::Authorize => self.authorize(call, &urls).await,
            McpRoute::Approval => {
                let request = authorization_request(&call.json(body).await?)?;
                let authorization = self.validated(&urls, request)?;
                no_store(self.approval(call, &urls, &authorization).await)
            }
            McpRoute::Decision => {
                let payload = call.json(body).await?;
                let decision = decode_decision(object(&payload, "decision")?)?;
                let request = authorization_request(object(&payload, "authorization")?)?;
                let authorization = self.validated(&urls, request)?;
                let Some(decision) = decision else {
                    return no_store(Ok(redirect_to(&McpOAuth::deny(&authorization))));
                };
                let oauth = &self.mcp.oauth;
                let approved = oauth.approve(&self.auth, &call.request, &authorization, decision);
                let approved = approved.await.map_err(|refusal| approval_error(&refusal));
                no_store(approved.map(|url| redirect_to(&url)))
            }
            McpRoute::Token => {
                let form = call.form(body).await?;
                let token = TokenRequest {
                    grant_type: form.raw("grant_type")?,
                    code: form.raw("code")?,
                    redirect_uri: form.raw("redirect_uri")?,
                    client_id: form.raw("client_id")?,
                    code_verifier: form.raw("code_verifier")?,
                    resource: form.raw("resource")?,
                };
                let oauth = &self.mcp.oauth;
                let issued = oauth.exchange_code(&self.auth, &call.request, &urls, token);
                let issued = issued.await.map_err(|error| oauth_error(&error));
                no_store(issued.map(|issued| Reply::json(StatusCode::OK, &issued)))
            }
            McpRoute::Revoke => {
                let form = call.form(body).await?;
                form.raw("token_type_hint")?;
                let token = form.raw("token")?;
                no_store(self.revoke(token).await)
            }
            McpRoute::ClientPairing => {
                let request = decode_client_pairing(&call.json(body).await?)?;
                no_store(self.client_pairing(call, &request).await)
            }
        }
    }

    async fn register(&self, body: Body) -> Answer {
        let text = Call::unlabelled_text(body).await?;
        let registration = decode_registration(&text).map_err(|reason| {
            let description = format!("Invalid client metadata: {reason}");
            oauth_error(&OAuthError::new("invalid_client_metadata", description))
        })?;
        let client = self
            .mcp
            .oauth
            .register(registration, || (self.mcp.switches)().linked_environments)
            .map_err(|error| oauth_error(&error))?;
        no_store(Ok(Reply::json(
            StatusCode::CREATED,
            &json!({
                "client_id": client.client_id,
                "client_name": client.name,
                "redirect_uris": client.redirect_uris,
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }),
        )))
    }

    fn authorization_of(
        &self,
        request: &Value,
        urls: &Urls,
    ) -> Result<Authorization, AuthorizationRefusal> {
        let url = request_url(request);
        // The last of a repeated parameter counts.
        let query: Map<String, Value> = url
            .iter()
            .flat_map(Url::query_pairs)
            .map(|(name, value)| (name.into_owned(), Value::from(value.into_owned())))
            .collect();
        let request = authorization_request(&query).unwrap_or_default();
        self.mcp.oauth.validate(urls, request)
    }

    async fn authorize(&self, call: &Call, urls: &Urls) -> Answer {
        match self.authorization_of(&call.request, urls) {
            Ok(authorization) => {
                let url = request_url(&call.request);
                let query = url.as_ref().and_then(Url::query).unwrap_or_default();
                // A link needs a plain pairing code, so it stays on this server's own page.
                let linked_hostname = if authorization.client.peer_link {
                    None
                } else {
                    self.connect.linked_hostname().await
                };
                let hosted = linked_hostname.and_then(|hostname| {
                    hosted_approval_url(
                        &self.mcp.agent_approval_app_url,
                        &self.mcp.environment_id,
                        &urls.issuer,
                        &hostname,
                        query,
                    )
                });
                redirect(&hosted.unwrap_or_else(|| format!("{APPROVAL_PAGE}?{query}")))
            }
            Err(AuthorizationRefusal::Page(description)) => Ok(error_page(description)),
            Err(AuthorizationRefusal::Redirect(url)) => redirect(&url),
        }
    }

    /// The `linkedEnvironmentsEnabled` setting as it is now.
    pub fn linked_environments(&self) -> bool {
        (self.mcp.switches)().linked_environments
    }

    /// The error side also ends the request for a refusal that goes back to the client.
    fn validated(
        &self,
        urls: &Urls,
        request: AuthorizationRequest,
    ) -> Result<Authorization, Box<Reply>> {
        let validated = self.mcp.oauth.validate(urls, request);
        validated.map_err(|refusal| match refusal {
            AuthorizationRefusal::Page(description) => approval_error(description),
            AuthorizationRefusal::Redirect(url) => Box::new(redirect_to(&url)),
        })
    }

    async fn approval(&self, call: &Call, urls: &Urls, authorization: &Authorization) -> Answer {
        let oauth = &self.mcp.oauth;
        let approver = oauth
            .approver(&self.auth, &call.request, authorization)
            .await;
        let environment = Url::parse(&urls.issuer).ok();
        let details = ApprovalDetails {
            client_name: &authorization.client.name,
            redirect_host: host_of(&authorization.redirect),
            environment_host: environment.as_ref().map(host_of).unwrap_or_default(),
            csrf_token: approver
                .as_ref()
                .map(|approver| approver.csrf_token.as_str()),
            one_click_access: approver.as_ref().map(|approver| {
                let mut offered = AuthMcpClientAccess::ALL.to_vec();
                offered.retain(|access| approver.may_grant(*access));
                offered
            }),
            runtime_mode_ceiling: managed_policy::in_force()
                .and_then(|policy| managed_policy::approval_ceiling(policy)),
        };
        Ok(Reply::json(StatusCode::OK, &details))
    }

    /// An unknown or already revoked token is answered as a revoked one (RFC 7009 §2.2).
    async fn revoke(&self, token: Option<&str>) -> Answer {
        if let Some(token) = token {
            self.auth
                .revoke_mcp_client_token(token)
                .await
                .map_err(|error| {
                    tracing::error!(error = error.tag(), "an MCP client could not be revoked");
                    Reply::empty(StatusCode::INTERNAL_SERVER_ERROR)
                })?;
        }
        Ok(*Reply::empty(StatusCode::OK))
    }

    async fn client_pairing(&self, call: &Call, request: &PeerLinkClientPairingRequest) -> Answer {
        let forbidden =
            |text: &str| message(StatusCode::FORBIDDEN, "EnvironmentHttpForbiddenError", text);
        let failed = |text: &str| {
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            message(status, "EnvironmentHttpInternalServerError", text)
        };
        // A browser never holds a link's token.
        if call.headers.contains_key(header::ORIGIN) {
            return Err(forbidden("This route does not accept browser requests."));
        }
        let caller = self.auth.authenticate_mcp_client(&call.request).await;
        let caller = caller.map_err(|error| match error {
            AuthenticateError::Credential(_) => message(
                StatusCode::UNAUTHORIZED,
                "EnvironmentHttpUnauthorizedError",
                "Only a linked environment's session is accepted here.",
            ),
            AuthenticateError::Internal(error) => {
                tracing::error!(error = error.tag(), "a link's session could not be checked");
                failed("The session could not be checked.")
            }
        })?;
        let is_enabled = (self.mcp.switches)().linked_environments;
        let issuer = PeerClientPairingIssuer {
            auth: self.auth.clone(),
            enabled: Arc::new(move || std::future::ready(is_enabled).boxed()),
            max_runtime_mode: crate::policy::managed_policy::ceiling(),
        };
        let issued = issuer.issue(&caller, request).await;
        let issued = issued.map_err(|error| match error {
            IssueClientPairingError::Refused(refusal) => forbidden(&refusal.message),
            IssueClientPairingError::Internal(error) => {
                tracing::error!(
                    error = error.tag(),
                    "could not mint a client pairing for a linked environment"
                );
                failed("The pairing could not be created.")
            }
        })?;
        Ok(Reply::json(StatusCode::OK, &issued))
    }

    /// Whom a request to `/mcp` with a client's credential, or with none, comes from: what
    /// `authenticateRequest` in McpHttpServer.ts says of it.
    pub async fn admit_mcp_client(
        &self,
        request: &Value,
    ) -> Result<McpInvocationScope, McpRefusal> {
        let origin = request_url(request).map(|url| url.origin().ascii_serialization());
        let refuse = |reason: &str, presented: bool| {
            tracing::warn!(reason, "rejected MCP request with an unusable credential");
            let metadata = format!("{}{MCP_RESOURCE}", origin.as_deref().unwrap_or_default());
            let error = if presented {
                r#", error="invalid_token""#
            } else {
                ""
            };
            McpRefusal::Credential(format!(r#"Bearer resource_metadata="{metadata}"{error}"#))
        };
        if parse_bearer_token(request).is_none() {
            return Err(refuse("no_bearer_token", false));
        }
        let session = self.auth.authenticate_mcp_client(request).await;
        let session = session.map_err(|error| {
            if let AuthenticateError::Internal(error) = &error {
                tracing::warn!(error = error.tag(), "MCP client authentication failed");
            }
            refuse("unknown_or_expired_token", true)
        })?;
        let linked = session.peer_link;
        let sender_thread = request_header(request, SENDER_THREAD_HEADER)
            .filter(|_| linked)
            .and_then(sender_thread);
        let narrowed_to = request_header(request, MODE_LIMIT_HEADER)
            .map(|value| mode_limit(value).ok_or(McpRefusal::ModeLimit))
            .transpose()?;
        let Switches {
            linked_environments,
            workflows,
        } = (self.mcp.switches)();
        if linked && !linked_environments {
            return Err(McpRefusal::LinkedEnvironmentsOff);
        }
        Ok(McpInvocationScope {
            environment_id: self.mcp.environment_id.clone(),
            capabilities: HashSet::from([
                McpCapability::Orchestration,
                McpCapability::Worktree,
                McpCapability::PullRequests,
            ]),
            issued_at: self.auth.now_ms() as f64,
            request_namespace: format!("client:{}", session.session_id),
            thread: None,
            client: Some(McpClientCaller {
                session_id: session.session_id,
                label: session.label,
                access: session.access,
                linked,
                link_expires_at: session.link_expires_at_ms,
                narrowed_to,
                sender_thread,
                hosted_app_url: (!linked).then(|| self.mcp.hosted_app_url.clone()),
            }),
            linked_environments: Some(linked_environments),
            runtime_mode_ceiling: None,
            workflows,
            origin,
            forge: None,
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "mcp_tests.rs"]
mod tests;
