#![allow(dead_code)]

//! How the `t3` commands reach sign-in while ortresd owns it (`apps/server/src/cli/cliAuth.ts`).
//!
//! One route on the loopback listener that Node dials back into, never on a public one. Its secret
//! is new for each run, allows only the calls below, and is given out in a file in the owner-only
//! secrets directory. The commands decide by the lock in `owner.rs`, so a file that outlives its
//! run is not trusted for who owns sign-in.

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Request, Response, StatusCode, header};
use ortres_store::auth_sessions::AUTH_ENVIRONMENT_SCOPES;
use ortres_store::payload_scalars::format_iso_millis;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;

use super::environment_auth::{
    CreatePairingLinkError, CredentialCheckError, EnvironmentAuth, IssueBearerSessionInput,
    IssueMcpClientSessionInput, ServerAuthInternalError,
};
use super::pairing_grant_store::{AuthMcpClientAccess, IssueOneTimeTokenInput};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::net::SIDECAR_HEADER;

pub const PATH: &str = "/internal/cli";
const SECRET_HEADER: &str = "x-ortres-cli";
/// The secret store adds `.bin`.
const FILE: &str = "ortresd-cli";
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_TTL_MS: u64 = 100 * 366 * 24 * 60 * 60 * 1000;
/// A browser or a proxy sends one of these; a command sends none.
const FOREIGN_HEADERS: [&str; 8] = [
    "origin",
    "cookie",
    "sec-fetch-site",
    "forwarded",
    "via",
    "x-forwarded-for",
    "x-forwarded-host",
    SIDECAR_HEADER,
];

static CHANNEL: LazyLock<Arc<CliChannel>> = LazyLock::new(Arc::default);

struct Opened {
    secret: String,
    auth: EnvironmentAuth,
    files: Arc<ServerSecretStore>,
}

#[derive(Default)]
pub struct CliChannel {
    address: OnceLock<SocketAddr>,
    opened: RwLock<Option<Opened>>,
}

/// Exactly what the commands need. No `Debug`, as a label or an id is the user's.
#[derive(Clone, Deserialize, Serialize)]
#[serde(
    tag = "call",
    content = "input",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum CliCall {
    CreatePairingLink {
        scopes: Vec<String>,
        label: Option<String>,
        ttl_ms: Option<u64>,
    },
    ListPairingLinks {
        exclude_subjects: Option<Vec<String>>,
    },
    RevokePairingLink {
        id: String,
    },
    IssueSession {
        scopes: Vec<String>,
        subject: Option<String>,
        label: Option<String>,
        ttl_ms: Option<u64>,
    },
    IssueMcpClientSession {
        label: String,
    },
    ListSessions,
    RevokeSession {
        session_id: String,
    },
    RevokeClient {
        session_id: String,
    },
    ListConnectDevices,
    ConnectRequestsShowingCode {
        verification_code: String,
    },
    ConnectDevicesShowingCode {
        verification_code: String,
    },
    ApproveConnectDevice {
        pairing_link_id: String,
    },
    RevokeConnectDevice {
        proof_key_thumbprint: String,
    },
}

pub(crate) enum CallError {
    Invalid,
    Failed(String),
}

impl From<ServerAuthInternalError> for CallError {
    fn from(error: ServerAuthInternalError) -> Self {
        // Only the tag: a cause can quote what it failed on.
        tracing::error!(error = error.tag(), "a t3 command's sign-in call failed");
        Self::Failed(error.to_string())
    }
}

impl From<CreatePairingLinkError> for CallError {
    fn from(error: CreatePairingLinkError) -> Self {
        match error {
            CreatePairingLinkError::Internal(error) => error.into(),
            CreatePairingLinkError::PolicyRefused(error) => Self::Failed(error.to_string()),
        }
    }
}

impl From<CredentialCheckError> for CallError {
    fn from(error: CredentialCheckError) -> Self {
        match error {
            CredentialCheckError::Internal(error) => error.into(),
            CredentialCheckError::Invalid(error) => Self::Failed(error.to_string()),
        }
    }
}

fn listed(items: &impl Serialize) -> Result<Value, CallError> {
    serde_json::to_value(items)
        .map_err(|_| CallError::Failed("Could not encode the list.".to_owned()))
}

fn checked_scopes(scopes: Vec<String>) -> Result<Vec<String>, CallError> {
    let known = |scope: &String| AUTH_ENVIRONMENT_SCOPES.contains(&scope.as_str());
    if !scopes.is_empty() && scopes.iter().all(known) {
        Ok(scopes)
    } else {
        Err(CallError::Invalid)
    }
}

fn checked_ttl(ttl_ms: Option<u64>) -> Result<Option<Duration>, CallError> {
    match ttl_ms {
        Some(ttl_ms) if ttl_ms > MAX_TTL_MS => Err(CallError::Invalid),
        ttl_ms => Ok(ttl_ms.map(Duration::from_millis)),
    }
}

pub(crate) async fn run(auth: &EnvironmentAuth, call: CliCall) -> Result<Value, CallError> {
    match call {
        CliCall::CreatePairingLink {
            scopes,
            label,
            ttl_ms,
        } => {
            let input = IssueOneTimeTokenInput {
                scopes: Some(checked_scopes(scopes)?),
                subject: Some("one-time-token".to_owned()),
                label,
                ttl: checked_ttl(ttl_ms)?,
                ..IssueOneTimeTokenInput::default()
            };
            let issued = auth.create_pairing_link(input).await?;
            let mut value = json!({
                "id": issued.id,
                "credential": issued.credential.value(),
                "scopes": issued.scopes,
                "subject": issued.subject,
                "createdAt": format_iso_millis(issued.created_at_ms),
                "expiresAt": format_iso_millis(issued.expires_at_ms),
            });
            if let (Some(label), Some(fields)) = (issued.label, value.as_object_mut()) {
                fields.insert("label".to_owned(), Value::String(label));
            }
            Ok(value)
        }
        CliCall::ListPairingLinks { exclude_subjects } => {
            listed(&auth.list_pairing_links(exclude_subjects.as_deref()).await?)
        }
        CliCall::RevokePairingLink { id } => Ok(json!(auth.revoke_pairing_link(&id).await?)),
        CliCall::IssueSession {
            scopes,
            subject,
            label,
            ttl_ms,
        } => {
            let input = IssueBearerSessionInput {
                scopes: Some(checked_scopes(scopes)?),
                subject,
                label,
                ttl: checked_ttl(ttl_ms)?,
            };
            let issued = auth.issue_session(input).await?;
            Ok(json!({
                "sessionId": issued.session_id,
                "token": issued.token.value(),
                "method": issued.method,
                "scopes": issued.scopes,
                "subject": issued.subject,
                "client": issued.client,
                "expiresAt": format_iso_millis(issued.expires_at_ms),
            }))
        }
        CliCall::IssueMcpClientSession { label } => {
            // A command runs as the machine's owner, so its access is fixed.
            let input = IssueMcpClientSessionInput {
                label,
                access: AuthMcpClientAccess::FullAccess,
                peer_link: false,
                client: json!({ "deviceType": "bot" }),
                approved_at_revocation_count: None,
            };
            let issued = auth.issue_mcp_client_session(input).await?;
            Ok(json!({
                "sessionId": issued.session_id,
                "token": issued.token.value(),
                "expiresAt": format_iso_millis(issued.expires_at_ms),
            }))
        }
        CliCall::ListSessions => listed(&auth.list_sessions().await?),
        CliCall::RevokeSession { session_id } => Ok(json!(auth.revoke_session(&session_id).await?)),
        CliCall::RevokeClient { session_id } => Ok(json!(auth.revoke_client(&session_id).await?)),
        CliCall::ListConnectDevices => listed(&auth.list_connect_devices().await?),
        CliCall::ConnectRequestsShowingCode { verification_code } => {
            let ids = auth.connect_requests_showing_code(&verification_code).await;
            listed(&ids?)
        }
        CliCall::ConnectDevicesShowingCode { verification_code } => {
            let devices = auth.connect_devices_showing_code(&verification_code).await;
            listed(&devices?)
        }
        CliCall::ApproveConnectDevice { pairing_link_id } => {
            Ok(json!(auth.approve_connect_device(&pairing_link_id).await?))
        }
        CliCall::RevokeConnectDevice {
            proof_key_thumbprint,
        } => {
            let revoked = auth.revoke_connect_device(&proof_key_thumbprint).await;
            Ok(json!(revoked?))
        }
    }
}

fn reply(status: StatusCode, body: Option<&Value>) -> Response<Body> {
    let content = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let mut response = Response::new(content);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if body.is_some() {
        let json = HeaderValue::from_static("application/json");
        headers.insert(header::CONTENT_TYPE, json);
    }
    response
}

impl CliChannel {
    /// Gives out the secret of this run. Blocks on the file.
    fn open(&self, auth: EnvironmentAuth, files: Arc<ServerSecretStore>) -> Result<(), String> {
        let address = self.address.get().ok_or("there is no internal listener")?;
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).map_err(|error| error.to_string())?;
        let secret = hex::encode(secret);
        let contents = json!({
            "version": 1,
            "pid": std::process::id(),
            "port": address.port(),
            "secret": secret,
        });
        // `create`, unlike `set`, makes the file owner-only before the secret is in it.
        files.remove(FILE).map_err(|error| error.to_string())?;
        files
            .create(FILE, contents.to_string().as_bytes())
            .map_err(|error| error.to_string())?;
        *self.opened.write().unwrap_or_else(PoisonError::into_inner) = Some(Opened {
            secret,
            auth,
            files,
        });
        Ok(())
    }

    fn close(&self) {
        let opened = self
            .opened
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(opened) = opened
            && let Err(error) = opened.files.remove(FILE)
        {
            tracing::warn!(%error, "could not remove the t3 commands' sign-in file");
        }
    }

    /// Sign-in for a request that a command of this user sent straight to this listener.
    fn authorize(&self, headers: &HeaderMap) -> Result<EnvironmentAuth, StatusCode> {
        let host = headers.get(header::HOST).map(HeaderValue::as_bytes);
        let own_host = self.address.get().map(SocketAddr::to_string);
        // The host check stops a web page whose name was pointed at this machine.
        if FOREIGN_HEADERS
            .iter()
            .any(|name| headers.contains_key(*name))
            || host.is_none()
            || host != own_host.as_deref().map(str::as_bytes)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let opened = self.opened.read().unwrap_or_else(PoisonError::into_inner);
        let opened = opened.as_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let presented = headers
            .get(SECRET_HEADER)
            .map_or(b"".as_slice(), HeaderValue::as_bytes);
        if bool::from(presented.ct_eq(opened.secret.as_bytes())) {
            Ok(opened.auth.clone())
        } else {
            Err(StatusCode::UNAUTHORIZED)
        }
    }

    async fn answer(&self, request: Request<Body>) -> Response<Body> {
        let (parts, body) = request.into_parts();
        let auth = match self.authorize(&parts.headers) {
            Ok(auth) => auth,
            Err(status) => return reply(status, None),
        };
        let Ok(body) = to_bytes(body, MAX_BODY_BYTES).await else {
            return reply(StatusCode::BAD_REQUEST, None);
        };
        let Ok(call) = serde_json::from_slice::<CliCall>(&body) else {
            return reply(StatusCode::BAD_REQUEST, None);
        };
        // Its own task, so that a command that is stopped cannot leave a change half made.
        let ran = tokio::spawn(async move { run(&auth, call).await }).await;
        match ran {
            Ok(Ok(value)) => reply(StatusCode::OK, Some(&json!({ "value": value }))),
            Ok(Err(CallError::Invalid)) => reply(StatusCode::BAD_REQUEST, None),
            Ok(Err(CallError::Failed(message))) => reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(&json!({ "error": message })),
            ),
            Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None),
        }
    }
}

async fn handle(State(channel): State<Arc<CliChannel>>, request: Request<Body>) -> Response<Body> {
    channel.answer(request).await
}

/// The route for the internal listener, which listens on `address`.
pub fn router(address: SocketAddr) -> axum::Router {
    let _ = CHANNEL.address.set(address);
    router_of(Arc::clone(&CHANNEL))
}

fn router_of(channel: Arc<CliChannel>) -> axum::Router {
    axum::Router::new()
        .route(PATH, axum::routing::post(handle))
        .with_state(channel)
}

/// Called once ortresd signs clients in. Blocks on the file.
pub fn open(auth: EnvironmentAuth, files: Arc<ServerSecretStore>) -> Result<(), String> {
    CHANNEL.open(auth, files)
}

/// Called before the process ends. Does nothing when ortresd never owned sign-in.
pub fn close() {
    CHANNEL.close();
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "cli_channel_tests.rs"]
mod tests;
