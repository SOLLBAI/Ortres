#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 1–310 (part 1): the sessions the store
//! hands out, its change events and the refusals of a credential.
//!
//! The parts of the store:
//! - [`web_socket_token_issue_error`] (part 2): its own failures, the service and `make`;
//! - [`replaced_session_ids`] (part 3): issuing, checking, renewing and revoking sessions;
//! - [`revoke_all_except`] (part 4): revoking the others, watching a live session, `layer`.
//!
//! What a token holds and how it is checked is in `auth_session_tokens`, without a database.
//! A `DateTime` is milliseconds since the epoch (`*_ms`), as in `ortres_store::auth_sessions`.
//! An `AuthClientMetadata` is JSON, as `derive_auth_client_metadata` makes it.
//! Types that hold a token print without it.

use std::fmt;

use ortres_store::payload_scalars::format_iso_millis;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::managed_settings::RuntimeMode;

pub mod replaced_session_ids;
pub mod revoke_all_except;
pub mod web_socket_token_issue_error;

// `EnvironmentAuth`, which uses these, is not ported yet.
#[allow(unused_imports)]
pub use replaced_session_ids::{
    IssueSessionInput, IssueWebSocketTokenInput, IssuedWebSocketToken, RenewSessionError,
    RenewSessionInput,
};
#[allow(unused_imports)]
pub use revoke_all_except::layer;
#[allow(unused_imports)]
pub use web_socket_token_issue_error::{
    MakeSessionStoreError, SessionCredentialError, SessionCredentialInternalError, SessionStore,
    SessionStoreConfig, SessionStoreDeps, make,
};

/// `AuthWebSocketTicketUse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthWebSocketTicketUse {
    Rpc,
    Media,
}

impl AuthWebSocketTicketUse {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rpc => "rpc",
            Self::Media => "media",
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct IssuedSession {
    pub session_id: String,
    pub token: String,
    pub method: String,
    pub client: Value,
    pub expires_at_ms: i64,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
}

impl fmt::Debug for IssuedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedSession")
            .field("session_id", &self.session_id)
            .field("method", &self.method)
            .field("client", &self.client)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("scopes", &self.scopes)
            .field("proof_key_thumbprint", &self.proof_key_thumbprint)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq)]
pub struct VerifiedSession {
    pub session_id: String,
    pub token: String,
    pub method: String,
    pub client: Value,
    /// Always set: only sessions this store does not make lack one in TypeScript.
    pub expires_at_ms: i64,
    pub subject: String,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
    pub runtime_mode_ceiling: Option<RuntimeMode>,
    /// An MCP client that is another Ortres environment's peer link.
    pub peer_link: bool,
}

impl fmt::Debug for VerifiedSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedSession")
            .field("session_id", &self.session_id)
            .field("method", &self.method)
            .field("client", &self.client)
            .field("expires_at_ms", &self.expires_at_ms)
            .field("subject", &self.subject)
            .field("scopes", &self.scopes)
            .field("proof_key_thumbprint", &self.proof_key_thumbprint)
            .field("runtime_mode_ceiling", &self.runtime_mode_ceiling)
            .field("peer_link", &self.peer_link)
            .finish_non_exhaustive()
    }
}

/// `VerifiedWebSocketTicket`: the session behind the ticket, and what the ticket is for.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedWebSocketTicket {
    pub session: VerifiedSession,
    pub audience: Option<AuthWebSocketTicketUse>,
}

fn iso<S: Serializer>(at_ms: &i64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format_iso_millis(*at_ms))
}

fn nullable_iso<S: Serializer>(at_ms: &Option<i64>, serializer: S) -> Result<S::Ok, S::Error> {
    at_ms.map(format_iso_millis).serialize(serializer)
}

/// `AuthClientSession`. `authScopeResponse` adds `permissions` where one is sent to a client.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthClientSession {
    pub session_id: String,
    pub subject: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub client: Value,
    #[serde(rename = "issuedAt", serialize_with = "iso")]
    pub issued_at_ms: i64,
    #[serde(rename = "expiresAt", serialize_with = "iso")]
    pub expires_at_ms: i64,
    #[serde(rename = "lastConnectedAt", serialize_with = "nullable_iso")]
    pub last_connected_at_ms: Option<i64>,
    pub connected: bool,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
#[allow(clippy::large_enum_variant)]
pub enum SessionCredentialChange {
    #[serde(rename = "clientUpserted")]
    ClientUpserted {
        #[serde(rename = "clientSession")]
        client_session: AuthClientSession,
    },
    #[serde(rename = "clientRemoved")]
    ClientRemoved {
        #[serde(rename = "sessionId")]
        session_id: String,
    },
}

/// `SessionCredentialInvalidError`: the credential is refused; the store itself worked.
///
/// The payload errors drop TypeScript's `cause`, which quotes the claims it could not decode.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum SessionCredentialInvalidError {
    MalformedSessionTokenError,
    InvalidSessionTokenSignatureError,
    InvalidSessionTokenPayloadError,
    SessionTokenExpiredError {
        session_id: String,
        expires_at_ms: i64,
        observed_at_ms: i64,
    },
    UnknownSessionTokenError {
        session_id: String,
    },
    SessionTokenRevokedError {
        session_id: String,
        revoked_at_ms: i64,
    },
    SessionTokenNotRenewableError {
        session_id: String,
    },
    InvalidSessionExpirationClaimError {
        session_id: String,
        expiration_claim: f64,
    },
    MalformedWebSocketTokenError,
    InvalidWebSocketTokenSignatureError,
    InvalidWebSocketTokenPayloadError,
    WebSocketTokenExpiredError {
        session_id: String,
        expires_at_ms: i64,
        observed_at_ms: i64,
    },
    UnknownWebSocketSessionError {
        session_id: String,
    },
    WebSocketSessionExpiredError {
        session_id: String,
        expires_at_ms: i64,
        observed_at_ms: i64,
    },
    WebSocketSessionRevokedError {
        session_id: String,
        revoked_at_ms: i64,
    },
}

impl SessionCredentialInvalidError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::MalformedSessionTokenError => "MalformedSessionTokenError",
            Self::InvalidSessionTokenSignatureError => "InvalidSessionTokenSignatureError",
            Self::InvalidSessionTokenPayloadError => "InvalidSessionTokenPayloadError",
            Self::SessionTokenExpiredError { .. } => "SessionTokenExpiredError",
            Self::UnknownSessionTokenError { .. } => "UnknownSessionTokenError",
            Self::SessionTokenRevokedError { .. } => "SessionTokenRevokedError",
            Self::SessionTokenNotRenewableError { .. } => "SessionTokenNotRenewableError",
            Self::InvalidSessionExpirationClaimError { .. } => "InvalidSessionExpirationClaimError",
            Self::MalformedWebSocketTokenError => "MalformedWebSocketTokenError",
            Self::InvalidWebSocketTokenSignatureError => "InvalidWebSocketTokenSignatureError",
            Self::InvalidWebSocketTokenPayloadError => "InvalidWebSocketTokenPayloadError",
            Self::WebSocketTokenExpiredError { .. } => "WebSocketTokenExpiredError",
            Self::UnknownWebSocketSessionError { .. } => "UnknownWebSocketSessionError",
            Self::WebSocketSessionExpiredError { .. } => "WebSocketSessionExpiredError",
            Self::WebSocketSessionRevokedError { .. } => "WebSocketSessionRevokedError",
        }
    }
}

impl fmt::Display for SessionCredentialInvalidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MalformedSessionTokenError => "Malformed session token.",
            Self::InvalidSessionTokenSignatureError => "Invalid session token signature.",
            Self::InvalidSessionTokenPayloadError => "Invalid session token payload.",
            Self::SessionTokenExpiredError { .. } => "Session token expired.",
            Self::UnknownSessionTokenError { .. } => "Unknown session token.",
            Self::SessionTokenRevokedError { .. } => "Session token revoked.",
            Self::SessionTokenNotRenewableError { .. } => {
                "Session token cannot be renewed with this key."
            }
            Self::InvalidSessionExpirationClaimError { .. } => "Invalid `exp` claim",
            Self::MalformedWebSocketTokenError => "Malformed websocket token.",
            Self::InvalidWebSocketTokenSignatureError => "Invalid websocket token signature.",
            Self::InvalidWebSocketTokenPayloadError => "Invalid websocket token payload.",
            Self::WebSocketTokenExpiredError { .. } => "Websocket token expired.",
            Self::UnknownWebSocketSessionError { .. } => "Unknown websocket session.",
            Self::WebSocketSessionExpiredError { .. } => "Websocket session expired.",
            Self::WebSocketSessionRevokedError { .. } => "Websocket session revoked.",
        })
    }
}

impl std::error::Error for SessionCredentialInvalidError {}

/// Whether the credential was refused, rather than the store failing.
pub fn is_session_credential_invalid_error(error: &SessionCredentialError) -> bool {
    matches!(error, SessionCredentialError::Invalid(_))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
