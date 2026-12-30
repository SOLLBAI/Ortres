#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuth.ts` lines 1–306 (part 1): what a caller of the
//! environment's authentication gets back, and the lifetimes and subjects of its sessions.
//!
//! The parts of the service:
//! - [`server_auth_cloud_link_jwt_signing_error`] (part 2): every error, the service and its inputs;
//! - [`bootstrap_exchange_result`] (part 3): checking a request, and spending a credential;
//! - [`exchange_bootstrap_credential_for_access_token`] (part 4): access tokens, pairing links,
//!   Ortres Connect devices, sessions and socket tickets;
//! - [`renew_peer_link_session`] (part 5): MCP clients and peer links, `make` and `layer`.
//!
//! A request is JSON, as `request_url` and `derive_auth_client_metadata` read it, plus `method`:
//! header names are lowercase, and cookies are read from the `cookie` header. An
//! `AuthClientMetadata` is JSON and a `DateTime` is milliseconds (`*_ms`), as in `session_store`.
//! Everything that holds a credential prints without it.

use std::time::Duration;

use ortres_store::payload_scalars::format_iso_millis;
use serde::{Serialize, Serializer};
use serde_json::Value;

use super::pairing_grant_store::AuthMcpClientAccess;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;

pub mod bootstrap_exchange_result;
pub mod exchange_bootstrap_credential_for_access_token;
pub mod http_routes;
pub mod renew_peer_link_session;
pub mod server_auth_cloud_link_jwt_signing_error;

// The routes and RPC handlers that use these are not ported yet.
#[allow(unused_imports)]
pub use renew_peer_link_session::{layer, make};
#[allow(unused_imports)]
pub use server_auth_cloud_link_jwt_signing_error::*;

const DEFAULT_SESSION_SUBJECT: &str = "cli-issued-session";
pub const INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT: &str = "administrative-bootstrap";
/// Sessions and pairing links Ortres Connect minted for a device signed in to the linked account.
pub const CLOUD_CONNECT_SUBJECT: &str = "cloud-connect";

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// MCP client tokens are restricted to /mcp; HTTP API and WebSocket RPC would bypass their access
/// cap.
const MCP_CLIENT_SUBJECT: &str = "mcp-client";
const MCP_CLIENT_SESSION_TTL: Duration = DAY.saturating_mul(30);
/// A peer link's session moves back out to its full lifetime when a call finds it this far short,
/// so a used link never expires and a busy one writes at most once per step.
const PEER_LINK_RENEWAL_STEP: Duration = DAY;

/// A device pairing with its DPoP key renews the session itself, so the token can be short and the
/// device stays signed in while used. One idle for the whole window pairs again.
const RENEWABLE_ACCESS_TOKEN_TTL: Duration = Duration::from_secs(60 * 60);
const RENEWABLE_SESSION_WINDOW: Duration = DAY.saturating_mul(30);
const PAIRING_LINK_SUBJECT: &str = "one-time-token";

/// `AuthAccessTokenType` of `packages/contracts/src/auth.ts`.
pub const AUTH_ACCESS_TOKEN_TYPE: &str = "urn:ietf:params:oauth:token-type:access_token";
const AUTH_ACCESS_WRITE_SCOPE: &str = "access:write";
const AUTH_ORCHESTRATION_OPERATE_SCOPE: &str = "orchestration:operate";

/// `legacyScopes`: the scopes a client from before `permissions` can decode.
const LEGACY_SCOPES: [&str; 8] = [
    "orchestration:read",
    AUTH_ORCHESTRATION_OPERATE_SCOPE,
    "terminal:operate",
    "review:write",
    "access:read",
    AUTH_ACCESS_WRITE_SCOPE,
    "relay:read",
    "relay:write",
];

pub(crate) fn redacted<S: Serializer>(value: &Redacted, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value.value())
}

pub(crate) fn iso<S: Serializer>(at_ms: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format_iso_millis(*at_ms))
}

fn optional_iso<S: Serializer>(at_ms: &Option<i64>, serializer: S) -> Result<S::Ok, S::Error> {
    at_ms.map(format_iso_millis).serialize(serializer)
}

/// `authScopeResponse`: `permissions` holds every scope, `scopes` those older clients know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthScopeResponse {
    pub scopes: Vec<String>,
    pub permissions: Vec<String>,
}

pub fn auth_scope_response(scopes: Vec<String>) -> AuthScopeResponse {
    AuthScopeResponse {
        scopes: scopes
            .iter()
            .filter(|scope| LEGACY_SCOPES.contains(&scope.as_str()))
            .cloned()
            .collect(),
        permissions: scopes,
    }
}

/// `mcpClientScopes`: the scopes an agent session gets for an access level, and a pairing code
/// must carry.
pub fn mcp_client_scopes(access: AuthMcpClientAccess) -> Vec<String> {
    let scopes: &[&str] = match access {
        AuthMcpClientAccess::ReadOnly => &["orchestration:read"],
        AuthMcpClientAccess::FullAccess => &[
            "orchestration:read",
            AUTH_ORCHESTRATION_OPERATE_SCOPE,
            "settings:write",
            "source-control:write",
        ],
        AuthMcpClientAccess::ApprovalRequired
        | AuthMcpClientAccess::AutoAcceptEdits
        | AuthMcpClientAccess::Auto => &["orchestration:read", AUTH_ORCHESTRATION_OPERATE_SCOPE],
    };
    scopes.iter().map(|scope| (*scope).to_owned()).collect()
}

/// A listed `AuthPairingLink` or `AuthClientSession` as a client is sent it: its `scopes` are
/// those of `authScopeResponse`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WithPermissions<T> {
    #[serde(flatten)]
    pub listed: T,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedPairingLink {
    pub id: String,
    pub credential: Redacted,
    pub scopes: Vec<String>,
    pub subject: String,
    pub label: Option<String>,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Its method is always `bearer-access-token`.
#[derive(Debug, Clone, PartialEq)]
pub struct IssuedBearerSession {
    pub session_id: String,
    pub token: Redacted,
    pub method: String,
    pub scopes: Vec<String>,
    pub subject: String,
    pub client: Value,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpClientSession {
    pub session_id: String,
    pub label: String,
    pub access: AuthMcpClientAccess,
    /// Another Ortres environment's link, whose work here stays within it.
    pub peer_link: bool,
    /// When a peer link's session ends unless it is used again; the linking side keeps this.
    pub link_expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedSession {
    pub session_id: String,
    pub subject: String,
    pub method: String,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
    /// Always set: only sessions `session_store` does not make lack one in TypeScript.
    pub expires_at_ms: i64,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;
