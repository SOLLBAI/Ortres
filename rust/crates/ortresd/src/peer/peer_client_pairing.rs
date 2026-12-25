#![allow(dead_code)]

//! Port of `apps/server/src/peer/PeerClientPairing.ts`: how a client of this environment gets a
//! one-time pairing credential for an environment this one links to, on both sides of the link.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::environment_auth::{
    CreatePairingLinkError, EnvironmentAuth, IssuePairingCredentialInput, McpClientSession,
    ServerAuthInternalError, iso, redacted,
};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::standard_client_scopes;
use crate::auth::pairing_grant_store::{AuthMcpClientAccess, IssueOneTimeTokenInput};
use crate::auth_utils::js_trim;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::managed_settings::RuntimeMode;
use crate::peer::peer_links::LINK_CLIENT_NAME_PREFIX;
use crate::peer::peer_mcp_client::{
    LINKED_ENVIRONMENTS_OFF, PeerHttp, PeerLinkError, PeerLinkErrorReason, PeerLinks, PeerRequest,
    Sleep, parse_date, probe_timeout, with_timeout,
};

/// Long enough for the client to reach the linked environment and redeem it, and no longer.
const CLIENT_PAIRING_TTL: std::time::Duration = std::time::Duration::from_secs(3 * 60);
const CLIENT_LABEL_MAX_LENGTH: usize = 80;
const CLIENT_PAIRING_PATH: &str = "/api/peer-link/client-pairing";
const UNNAMED_CLIENT: &str = "Ortres client";

/// `linkedEnvironmentsEnabled`, false when the settings cannot be read.
pub type LinkedEnvironmentsEnabled = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// `PeerLinkClientPairingRequest`: what a linking environment asks of the linked one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkClientPairingRequest {
    /// The client's scopes on the linking environment. The credential never carries more.
    pub scopes: Vec<String>,
    pub client_label: String,
    /// Set when the pairing is for a link from another environment, not for the client itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<LinkPairing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkPairing {
    pub access: AuthMcpClientAccess,
}

/// `PeerLinkClientPairingCredential`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkClientPairingCredential {
    #[serde(serialize_with = "redacted")]
    pub credential: Redacted,
    #[serde(rename = "expiresAt", serialize_with = "iso")]
    pub expires_at_ms: i64,
}

/// The linked environment, as this one's link names and reaches it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerLinkClientPairingTarget {
    pub environment_id: String,
    pub label: String,
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsupportedReason {
    LinkAccess,
    Version,
    Refused,
    Unreachable,
}

/// `PeerLinkClientPairingResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PeerLinkClientPairingResult {
    Credential {
        #[serde(flatten)]
        target: PeerLinkClientPairingTarget,
        #[serde(flatten)]
        issued: PeerLinkClientPairingCredential,
    },
    Unsupported {
        #[serde(flatten)]
        target: PeerLinkClientPairingTarget,
        reason: UnsupportedReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerClientPairingRefusedReason {
    Disabled,
    NotAFullAccessLink,
    NoScopes,
    Policy,
}

/// Why the linked environment will not mint a client pairing for this caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerClientPairingRefused {
    pub reason: PeerClientPairingRefusedReason,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum IssueClientPairingError {
    Refused(PeerClientPairingRefused),
    Internal(ServerAuthInternalError),
}

impl fmt::Display for IssueClientPairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refused) => f.write_str(&refused.message),
            Self::Internal(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for IssueClientPairingError {}

impl From<CreatePairingLinkError> for IssueClientPairingError {
    fn from(error: CreatePairingLinkError) -> Self {
        match error {
            CreatePairingLinkError::PolicyRefused(error) => {
                refused(PeerClientPairingRefusedReason::Policy, error.to_string())
            }
            CreatePairingLinkError::Internal(error) => Self::Internal(error),
        }
    }
}

fn refused(
    reason: PeerClientPairingRefusedReason,
    message: impl Into<String>,
) -> IssueClientPairingError {
    IssueClientPairingError::Refused(PeerClientPairingRefused {
        reason,
        message: message.into(),
    })
}

/// The linked side: mints a one-time pairing credential for a client of the environment that
/// links here, when that environment asks over its link.
#[derive(Clone)]
pub struct PeerClientPairingIssuer {
    pub auth: EnvironmentAuth,
    pub enabled: LinkedEnvironmentsEnabled,
    /// The managed policy's `limits.maxRuntimeMode`.
    pub max_runtime_mode: Option<RuntimeMode>,
}

impl PeerClientPairingIssuer {
    pub async fn issue(
        &self,
        caller: &McpClientSession,
        request: &PeerLinkClientPairingRequest,
    ) -> Result<PeerLinkClientPairingCredential, IssueClientPairingError> {
        if !(self.enabled)().await {
            return Err(refused(
                PeerClientPairingRefusedReason::Disabled,
                LINKED_ENVIRONMENTS_OFF,
            ));
        }
        // A full-access link's agents already run as this machine's user and could run
        // `t3 auth pairing create` themselves, so minting here adds no power. Any lower link would
        // gain more than it holds, and so would one an administrator's ceiling holds below full
        // access.
        if !caller.peer_link
            || caller.access != AuthMcpClientAccess::FullAccess
            || self
                .max_runtime_mode
                .is_some_and(|ceiling| ceiling != RuntimeMode::FullAccess)
        {
            return Err(refused(
                PeerClientPairingRefusedReason::NotAFullAccessLink,
                "Only a full-access link may pair a client here.",
            ));
        }
        let via = caller
            .label
            .strip_prefix(LINK_CLIENT_NAME_PREFIX)
            .unwrap_or(&caller.label);
        if let Some(link) = request.link {
            // A link pairing code, as this machine's own Sharing & access would mint: the
            // full-access caller could mint it by running the CLI here, so no access level is more
            // than it holds.
            let issued = self
                .auth
                .issue_pairing_credential(IssuePairingCredentialInput {
                    access: Some(link.access),
                    is_peer_link: true,
                    label: Some(format!("Link · via {via}")),
                    ..IssuePairingCredentialInput::default()
                })
                .await?;
            return Ok(PeerLinkClientPairingCredential {
                credential: issued.credential,
                expires_at_ms: issued.expires_at_ms,
            });
        }
        // Never more than the client holds where it asked, nor more than a pairing code grants.
        let mut scopes = standard_client_scopes();
        scopes.retain(|scope| request.scopes.contains(scope));
        if scopes.is_empty() {
            return Err(refused(
                PeerClientPairingRefusedReason::NoScopes,
                "The client holds no access a pairing could carry.",
            ));
        }
        let client_label: String = request
            .client_label
            .chars()
            .take(CLIENT_LABEL_MAX_LENGTH)
            .collect();
        let issued = self
            .auth
            .create_pairing_link(IssueOneTimeTokenInput {
                scopes: Some(scopes),
                ttl: Some(CLIENT_PAIRING_TTL),
                label: Some(format!("{client_label} · via {via}")),
                ..IssueOneTimeTokenInput::default()
            })
            .await?;
        Ok(PeerLinkClientPairingCredential {
            credential: issued.credential,
            expires_at_ms: issued.expires_at_ms,
        })
    }
}

/// The client that asks, by its session here.
#[derive(Debug, Clone, Copy)]
pub struct PairingClient<'a> {
    pub session_id: &'a str,
    pub scopes: &'a [String],
}

/// The linking side: gets a client of this environment a pairing credential for an environment
/// this one links to, so the client can connect there itself.
#[derive(Clone)]
pub struct PeerClientPairing {
    pub links: Arc<dyn PeerLinks>,
    pub auth: EnvironmentAuth,
    pub http_client: Arc<dyn PeerHttp>,
    /// Epoch milliseconds.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub sleep: Sleep,
}

impl PeerClientPairing {
    pub async fn request(
        &self,
        environment_id: &str,
        client: PairingClient<'_>,
    ) -> Result<PeerLinkClientPairingResult, PeerLinkError> {
        self.ask(environment_id, client.session_id, client.scopes, None)
            .await
    }

    /// Gets a pairing code from an environment this one links to, for the client to link another
    /// environment there with. The client made the request, so it is named beside the code.
    pub async fn request_for_link(
        &self,
        environment_id: &str,
        access: AuthMcpClientAccess,
        session_id: &str,
    ) -> Result<PeerLinkClientPairingResult, PeerLinkError> {
        self.ask(
            environment_id,
            session_id,
            &[],
            Some(LinkPairing { access }),
        )
        .await
    }

    /// What this environment's Connections calls the client that asked.
    async fn client_label_of(&self, session_id: &str) -> String {
        let sessions = self
            .auth
            .list_client_sessions(session_id)
            .await
            .unwrap_or_default();
        let client = sessions
            .iter()
            .find(|session| session.listed.session_id == session_id)
            .map(|session| &session.listed.client);
        let text = |name: &str| client?.get(name).and_then(Value::as_str);
        if let Some(label) = text("label") {
            return label.to_owned();
        }
        let parts: Vec<&str> = [text("browser"), text("os")]
            .into_iter()
            .flatten()
            .collect();
        if parts.is_empty() {
            UNNAMED_CLIENT.to_owned()
        } else {
            parts.join(" on ")
        }
    }

    /// Asks the linked environment for a pairing for the client, or for a link from elsewhere.
    async fn ask(
        &self,
        environment_id: &str,
        session_id: &str,
        scopes: &[String],
        link: Option<LinkPairing>,
    ) -> Result<PeerLinkClientPairingResult, PeerLinkError> {
        let failed = |reason, message: String| Err(PeerLinkError { reason, message });
        if !self.links.enabled().await {
            return failed(
                PeerLinkErrorReason::Disabled,
                LINKED_ENVIRONMENTS_OFF.to_owned(),
            );
        }
        let Some(stored) = self.links.get(environment_id).await? else {
            return failed(
                PeerLinkErrorReason::UnknownLink,
                "This environment is no longer linked to that one.".to_owned(),
            );
        };
        if stored.expires_at <= (self.now)() {
            return failed(
                PeerLinkErrorReason::Expired,
                format!(
                    "The link to {label} expired. Link it again with a new pairing code from {label}.",
                    label = stored.label
                ),
            );
        }
        let mut target = PeerLinkClientPairingTarget {
            environment_id: stored.environment_id,
            label: stored.label,
            urls: stored.urls,
        };
        let unsupported =
            |target, reason| Ok(PeerLinkClientPairingResult::Unsupported { target, reason });
        // The linked environment refuses this too; asking would only spend a round trip.
        if stored.access != AuthMcpClientAccess::FullAccess.as_str() {
            return unsupported(target, UnsupportedReason::LinkAccess);
        }
        let Ok(peer) = self.links.resolve(environment_id).await else {
            return unsupported(target, UnsupportedReason::Unreachable);
        };
        let client_label = self.client_label_of(session_id).await;
        target.label = peer.link.label;
        // One from before link pairing would read the request as a client's and pair the client
        // instead.
        if !peer.link_client_pairing || (link.is_some() && !peer.link_pairing_for_link) {
            return unsupported(target, UnsupportedReason::Version);
        }
        let client_label = js_trim(&client_label);
        let body = serde_json::to_string(&PeerLinkClientPairingRequest {
            scopes: scopes.to_vec(),
            client_label: client_label.to_owned(),
            link,
        });
        let (Ok(body), false) = (body, client_label.is_empty()) else {
            return unsupported(target, UnsupportedReason::Refused);
        };
        let answer = with_timeout(
            &self.sleep,
            probe_timeout(&peer.url),
            self.post(PeerRequest {
                method: reqwest::Method::POST,
                url: format!("{}{CLIENT_PAIRING_PATH}", peer.url),
                headers: vec![
                    ("authorization", format!("Bearer {}", peer.token)),
                    ("content-type", "application/json".to_owned()),
                ],
                body: Some(body),
            }),
        )
        .await
        .unwrap_or(Err(UnsupportedReason::Unreachable));
        // No cause is logged or returned: a response this version cannot read may hold the
        // credential.
        match answer {
            Ok(issued) => Ok(PeerLinkClientPairingResult::Credential { target, issued }),
            Err(reason) => unsupported(target, reason),
        }
    }

    async fn post(
        &self,
        request: PeerRequest,
    ) -> Result<PeerLinkClientPairingCredential, UnsupportedReason> {
        let response = self
            .http_client
            .execute(request)
            .await
            .map_err(|_| UnsupportedReason::Unreachable)?;
        let status = response.status;
        let body = response
            .text()
            .await
            .map_err(|_| UnsupportedReason::Unreachable)?;
        let body: Option<Value> = serde_json::from_str(&body).ok();
        let text = |name: &str| body.as_ref()?.get(name)?.as_str();
        if status == 200 {
            // An answer in a shape this version does not know counts as a refusal.
            let credential = text("credential")
                .map(js_trim)
                .filter(|credential| !credential.is_empty());
            let expires_at_ms = text("expiresAt").and_then(parse_date);
            return match (credential, expires_at_ms) {
                (Some(credential), Some(expires_at_ms)) => Ok(PeerLinkClientPairingCredential {
                    credential: Redacted::make(credential.to_owned()),
                    expires_at_ms,
                }),
                _ => Err(UnsupportedReason::Refused),
            };
        }
        let refusal = match status {
            401 => "EnvironmentHttpUnauthorizedError",
            403 => "EnvironmentHttpForbiddenError",
            500 => "EnvironmentHttpInternalServerError",
            _ => return Err(UnsupportedReason::Unreachable),
        };
        // Any other answer with that status is a proxy's, not the environment's.
        Err(
            if text("_tag") == Some(refusal) && text("message").is_some() {
                UnsupportedReason::Refused
            } else {
                UnsupportedReason::Unreachable
            },
        )
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "peer_client_pairing_tests.rs"]
mod tests;
