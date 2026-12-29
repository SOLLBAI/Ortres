#![allow(dead_code)]

//! What Node asks of sign-in while ortresd owns it (`apps/server/src/ortresd/OrtresdSignIn.ts`),
//! over the connection that only the Node process this one started can open.
//!
//! Requests and replies hold credentials: nothing here has a `Debug`, and a failure carries only
//! fixed text. Node refuses its client on any failure and never asks again.

use std::sync::Arc;
use std::time::Duration;

use futures::stream::{self, StreamExt as _};
use futures::{FutureExt as _, future};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use ortres_store::payload_scalars::format_iso_millis;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::environment_auth::{
    AuthenticateError, AuthenticatedSession, ConsumeMcpApprovalCodeError, CreatePairingLinkError,
    CredentialCheckError, EnvironmentAuth, IssueMcpClientSessionInput, IssuePairingCredentialInput,
    ServerAuthCredentialError, ServerAuthInternalError, ServerAuthInvalidCredentialError,
};
use super::owner::{Answering, AuthOwner};
use super::pairing_grant_store::{AuthMcpClientAccess, IssueOneTimeTokenInput};
use super::session_store::AuthWebSocketTicketUse;

const PREFIX: &str = "internal.auth.";
const CONNECTED: &str = "internal.auth.connected";
const CHANGES: &str = "internal.auth.changes";

/// The unary calls: the names of [`NodeCall`].
const CALLS: [&str; 14] = [
    "authenticate",
    "authenticateMcpClient",
    "awaitInvalidation",
    "listPairingLinks",
    "listSessions",
    "listClientSessions",
    "listConnectDevices",
    "createPairingLink",
    "issuePairingCredential",
    "issueStartupPairingCredential",
    "issueConnectCredential",
    "issueMcpClientSession",
    "consumeMcpApprovalCode",
    "revokeMcpClientToken",
];
const REVOCATION_COUNT: &str = "internal.auth.otherSessionRevocationCount";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum RequestUse {
    Http,
    Rpc,
    Media,
}

#[derive(Deserialize)]
#[serde(
    tag = "call",
    content = "input",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum NodeCall {
    Authenticate {
        #[serde(rename = "use")]
        request_use: RequestUse,
        request: Value,
    },
    AuthenticateMcpClient {
        request: Value,
    },
    AwaitInvalidation {
        session_id: String,
        proof_key_thumbprint: Option<String>,
    },
    ListPairingLinks,
    ListSessions,
    ListClientSessions {
        current_session_id: String,
    },
    ListConnectDevices,
    CreatePairingLink {
        scopes: Vec<String>,
        label: Option<String>,
        ttl_ms: Option<u64>,
    },
    IssuePairingCredential {
        label: Option<String>,
        access: AuthMcpClientAccess,
    },
    IssueStartupPairingCredential,
    IssueConnectCredential {
        proof_key_thumbprint: String,
        require_approval: bool,
    },
    IssueMcpClientSession {
        label: String,
        access: AuthMcpClientAccess,
        peer_link: bool,
        client: Value,
        approved_at_revocation_count: Option<u64>,
    },
    ConsumeMcpApprovalCode {
        code: String,
        access: AuthMcpClientAccess,
        peer_link: bool,
    },
    RevokeMcpClientToken {
        token: String,
    },
}

/// Only the tag is logged: a cause can quote what it failed on.
fn failed(tag: &str) -> Failure {
    tracing::error!(error = tag, "a sign-in call of Node failed");
    Failure::Die(json!("Sign-in failed in ortresd."))
}

impl From<ServerAuthInternalError> for Failure {
    fn from(error: ServerAuthInternalError) -> Self {
        failed(error.tag())
    }
}

impl From<ServerAuthInvalidCredentialError> for Failure {
    fn from(error: ServerAuthInvalidCredentialError) -> Self {
        Self::Fail(without_nulls(json!({
            "_tag": "ServerAuthInvalidCredentialError",
            "diagnostic": error.diagnostic,
            "dpopFailureReason": error.dpop_failure_reason,
        })))
    }
}

impl From<CredentialCheckError> for Failure {
    fn from(error: CredentialCheckError) -> Self {
        match error {
            CredentialCheckError::Invalid(error) => error.into(),
            CredentialCheckError::Internal(error) => error.into(),
        }
    }
}

impl From<AuthenticateError> for Failure {
    fn from(error: AuthenticateError) -> Self {
        match error {
            AuthenticateError::Credential(
                ServerAuthCredentialError::ServerAuthMissingCredentialError,
            ) => Self::Fail(json!({ "_tag": "ServerAuthMissingCredentialError" })),
            AuthenticateError::Credential(
                ServerAuthCredentialError::ServerAuthInvalidCredentialError(error),
            ) => error.into(),
            AuthenticateError::Internal(error) => error.into(),
        }
    }
}

impl From<CreatePairingLinkError> for Failure {
    fn from(error: CreatePairingLinkError) -> Self {
        match error {
            CreatePairingLinkError::Internal(error) => error.into(),
            // Node keeps sign-in while a managed policy applies.
            CreatePairingLinkError::PolicyRefused(_) => failed("ManagedPolicyRefusedError"),
        }
    }
}

impl From<ConsumeMcpApprovalCodeError> for Failure {
    fn from(error: ConsumeMcpApprovalCodeError) -> Self {
        match error {
            ConsumeMcpApprovalCodeError::Code(error) => Self::Fail(json!({
                "_tag": "ServerAuthMcpApprovalCodeError",
                "reason": error.reason.as_str(),
            })),
            ConsumeMcpApprovalCodeError::Internal(error) => error.into(),
        }
    }
}

/// Node's schemas know a missing field as absent.
fn without_nulls(mut value: Value) -> Value {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, field| !field.is_null());
    }
    value
}

fn encoded(value: &impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|_| failed("encoding"))
}

fn authenticated(session: AuthenticatedSession) -> Value {
    without_nulls(json!({
        "sessionId": session.session_id,
        "subject": session.subject,
        "method": session.method,
        "scopes": session.scopes,
        "proofKeyThumbprint": session.proof_key_thumbprint,
        "expiresAt": format_iso_millis(session.expires_at_ms),
    }))
}

async fn run(auth: &EnvironmentAuth, call: NodeCall) -> Result<Value, Failure> {
    match call {
        NodeCall::Authenticate {
            request_use,
            request,
        } => {
            let session = match request_use {
                RequestUse::Http => auth.authenticate_http_request(&request).await,
                RequestUse::Rpc => {
                    auth.authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Rpc)
                        .await
                }
                RequestUse::Media => {
                    auth.authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Media)
                        .await
                }
            };
            Ok(authenticated(session?))
        }
        NodeCall::AuthenticateMcpClient { request } => {
            let client = auth.authenticate_mcp_client(&request).await?;
            Ok(without_nulls(json!({
                "sessionId": client.session_id,
                "label": client.label,
                "access": client.access.as_str(),
                "peerLink": client.peer_link,
                "linkExpiresAt": client.link_expires_at_ms.map(format_iso_millis),
            })))
        }
        NodeCall::AwaitInvalidation {
            session_id,
            proof_key_thumbprint,
        } => auth
            .sessions()
            .await_invalidation(&session_id, proof_key_thumbprint.as_deref())
            .await
            .map(|()| Value::Null)
            .map_err(|error| failed(error.tag())),
        NodeCall::ListPairingLinks => encoded(&auth.list_pairing_links(None).await?),
        NodeCall::ListSessions => encoded(&auth.list_sessions().await?),
        NodeCall::ListClientSessions { current_session_id } => {
            encoded(&auth.list_client_sessions(&current_session_id).await?)
        }
        NodeCall::ListConnectDevices => encoded(&auth.list_connect_devices().await?),
        NodeCall::CreatePairingLink {
            scopes,
            label,
            ttl_ms,
        } => {
            let input = IssueOneTimeTokenInput {
                scopes: Some(scopes),
                subject: Some("one-time-token".to_owned()),
                label,
                ttl: ttl_ms.map(Duration::from_millis),
                ..IssueOneTimeTokenInput::default()
            };
            let issued = auth.create_pairing_link(input).await?;
            Ok(without_nulls(json!({
                "id": issued.id,
                "credential": issued.credential.value(),
                "scopes": issued.scopes,
                "subject": issued.subject,
                "label": issued.label,
                "createdAt": format_iso_millis(issued.created_at_ms),
                "expiresAt": format_iso_millis(issued.expires_at_ms),
            })))
        }
        NodeCall::IssuePairingCredential { label, access } => {
            let input = IssuePairingCredentialInput {
                label,
                access: Some(access),
                is_peer_link: true,
                ..IssuePairingCredentialInput::default()
            };
            encoded(&auth.issue_pairing_credential(input).await?)
        }
        NodeCall::IssueStartupPairingCredential => {
            encoded(&auth.issue_startup_pairing_credential().await?)
        }
        NodeCall::IssueConnectCredential {
            proof_key_thumbprint,
            require_approval,
        } => {
            let issued = auth
                .issue_connect_credential(&proof_key_thumbprint, require_approval)
                .await?;
            Ok(json!({
                "credential": issued.credential.value(),
                "expiresAt": format_iso_millis(issued.expires_at_ms),
            }))
        }
        NodeCall::IssueMcpClientSession {
            label,
            access,
            peer_link,
            client,
            approved_at_revocation_count,
        } => {
            let input = IssueMcpClientSessionInput {
                label,
                access,
                peer_link,
                client,
                approved_at_revocation_count,
            };
            let issued = auth.issue_mcp_client_session(input).await?;
            Ok(json!({
                "sessionId": issued.session_id,
                "token": issued.token.value(),
                "expiresAt": format_iso_millis(issued.expires_at_ms),
            }))
        }
        NodeCall::ConsumeMcpApprovalCode {
            code,
            access,
            peer_link,
        } => {
            let level = auth
                .consume_mcp_approval_code(&code, access, peer_link)
                .await?;
            Ok(json!(level.as_str()))
        }
        NodeCall::RevokeMcpClientToken { token } => {
            Ok(json!(auth.revoke_mcp_client_token(&token).await?))
        }
    }
}

/// Counts one live socket of Node's on the session for as long as Node keeps this stream, so a
/// lost connection takes back every socket that was counted over it.
fn connected(auth: EnvironmentAuth, session_id: String) -> ChunkStream {
    let (counted, is_counted) = oneshot::channel::<()>();
    let (held, released) = oneshot::channel::<()>();
    // One task, so that a caller who leaves at once cannot be taken back before it is counted.
    tokio::spawn(async move {
        auth.sessions().mark_connected(&session_id).await;
        let _ = counted.send(());
        let _ = released.await;
        auth.sessions().mark_disconnected(&session_id).await;
    });
    stream::once(async move {
        let _ = is_counted.await;
        Ok(vec![Value::Null])
    })
    .chain(stream::once(async move {
        let _held = held;
        future::pending().await
    }))
    .boxed()
}

/// `ready` once nothing can be missed, and then each change of a session or a pairing link.
fn changes(auth: &EnvironmentAuth) -> ChunkStream {
    let batch = |change: Result<Value, Failure>| change.map(|change| vec![change]);
    let sessions = auth
        .sessions()
        .stream_changes()
        .map(move |change| batch(encoded(&change)));
    let pairing_links = auth
        .pairing_link_changes()
        .map(move |change| batch(encoded(&change)));
    let ready = future::ready(Ok(vec![json!({ "type": "ready" })]));
    stream::once(ready)
        .chain(stream::select(sessions, pairing_links))
        .boxed()
}

fn sign_in(owner: &AuthOwner) -> Result<EnvironmentAuth, Failure> {
    match owner.answering() {
        Answering::Ortresd(routes) => Ok(routes.auth().clone()),
        Answering::Node | Answering::Nobody => {
            Err(Failure::Die(json!("ortresd does not own sign-in")))
        }
    }
}

/// The error of an unreadable payload could quote a credential in it.
fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid payload for {tag}")))
}

fn refused(failure: Failure) -> ChunkStream {
    stream::once(future::ready(Err(failure))).boxed()
}

pub(super) fn routes(router: Router, owner: &Arc<AuthOwner>) -> Router {
    let router = CALLS.iter().fold(router, |router, name| {
        let owner = Arc::clone(owner);
        let tag = format!("{PREFIX}{name}");
        router.unary(&tag.clone(), move |payload, _| {
            let auth = sign_in(&owner);
            let call = serde_json::from_value(json!({ "call": name, "input": payload }))
                .map_err(|_| invalid(&tag));
            async move { run(&auth?, call?).await }.boxed()
        })
    });
    let (counting, holding, telling) = (Arc::clone(owner), Arc::clone(owner), Arc::clone(owner));
    router
        .unary(REVOCATION_COUNT, move |_, _| {
            let count = sign_in(&counting).map(|auth| json!(auth.other_session_revocation_count()));
            future::ready(count).boxed()
        })
        .stream(CONNECTED, move |payload, _| {
            let session_id = payload["sessionId"].as_str().map(str::to_owned);
            match (sign_in(&holding), session_id) {
                (Ok(auth), Some(session_id)) => connected(auth, session_id),
                (Err(failure), _) => refused(failure),
                (Ok(_), None) => refused(invalid(CONNECTED)),
            }
        })
        .stream(CHANGES, move |_, _| match sign_in(&telling) {
            Ok(auth) => changes(&auth),
            Err(failure) => refused(failure),
        })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "node_calls_tests.rs"]
mod tests;
