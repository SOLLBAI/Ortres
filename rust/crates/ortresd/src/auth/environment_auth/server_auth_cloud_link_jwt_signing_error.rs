#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuth.ts` lines 307–677 (part 2): the errors, and the
//! `EnvironmentAuth` service with what its methods take and return. The internal errors of part 1
//! are here too, as Rust needs the whole union in one place.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use futures::stream::BoxStream;
use serde::Serialize;
use serde_json::Value;

use super::{AuthScopeResponse, iso, optional_iso, redacted};
use crate::auth::environment_auth_policy::EnvironmentAuthPolicy;
use crate::auth::pairing_grant_store::stored_bootstrap_grant::Clock;
use crate::auth::pairing_grant_store::{
    AuthMcpClientAccess, BootstrapCredentialChange, BootstrapCredentialError,
    BootstrapCredentialInternalError, PairingGrantStore,
};
use crate::auth::reusable_dev_auth::ResolvedReusableDevAuth;
use crate::auth::session_store::{
    SessionCredentialError, SessionCredentialInternalError, SessionStore,
};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::policy::managed_limits::{ManagedPolicyRefusedError, PolicyDocument};

/// The `cause` of an error here. None of these quotes a credential.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerAuthErrorCause {
    SessionCredential(Box<SessionCredentialError>),
    BootstrapCredential(Box<BootstrapCredentialError>),
    SecretStore(Box<SecretStoreError>),
    Defect(String),
}

impl From<SessionCredentialError> for ServerAuthErrorCause {
    fn from(cause: SessionCredentialError) -> Self {
        Self::SessionCredential(Box::new(cause))
    }
}

impl From<SessionCredentialInternalError> for ServerAuthErrorCause {
    fn from(cause: SessionCredentialInternalError) -> Self {
        SessionCredentialError::from(cause).into()
    }
}

impl From<BootstrapCredentialError> for ServerAuthErrorCause {
    fn from(cause: BootstrapCredentialError) -> Self {
        Self::BootstrapCredential(Box::new(cause))
    }
}

impl From<BootstrapCredentialInternalError> for ServerAuthErrorCause {
    fn from(cause: BootstrapCredentialInternalError) -> Self {
        BootstrapCredentialError::from(cause).into()
    }
}

impl From<SecretStoreError> for ServerAuthErrorCause {
    fn from(cause: SecretStoreError) -> Self {
        Self::SecretStore(Box::new(cause))
    }
}

/// `ServerAuthInternalError`: the server failed, whatever the credential.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum ServerAuthInternalError {
    ServerAuthBootstrapCredentialValidationError { cause: ServerAuthErrorCause },
    ServerAuthSessionCredentialValidationError { cause: ServerAuthErrorCause },
    ServerAuthAuthenticatedSessionIssueError { cause: ServerAuthErrorCause },
    ServerAuthAuthenticatedAccessTokenIssueError { cause: ServerAuthErrorCause },
    ServerAuthPairingLinkCreationError { cause: ServerAuthErrorCause },
    ServerAuthPairingLinksListError { cause: ServerAuthErrorCause },
    ServerAuthPairingLinkRevocationError { cause: ServerAuthErrorCause },
    ServerAuthSessionTokenIssueError { cause: ServerAuthErrorCause },
    ServerAuthSessionsListError { cause: ServerAuthErrorCause },
    ServerAuthSessionRevocationError { cause: ServerAuthErrorCause },
    ServerAuthOtherSessionsRevocationError { cause: ServerAuthErrorCause },
    ServerAuthWebSocketTokenIssueError { cause: ServerAuthErrorCause },
    ServerAuthDpopReplayStateRecordError { cause: ServerAuthErrorCause },
    ServerAuthDpopReplayKeyCalculationError { cause: ServerAuthErrorCause },
    ServerAuthLinkedCloudAccountVerificationError { cause: ServerAuthErrorCause },
    ServerAuthLinkedCloudAccountReadError { cause: ServerAuthErrorCause },
    ServerAuthLinkedCloudAccountMissingError,
    ServerAuthCloudLinkJwtSigningError { cause: ServerAuthErrorCause },
    ServerAuthCloudMintPublicKeyMissingError,
    ServerAuthCloudRelayIssuerMissingError,
    ServerAuthCloudHealthJwtSigningError { cause: ServerAuthErrorCause },
    ServerAuthCloudMintJwtSigningError { cause: ServerAuthErrorCause },
    ServerAuthConnectDevicesError { cause: ServerAuthErrorCause },
}

impl ServerAuthInternalError {
    fn tag_and_message(&self) -> (&'static str, &'static str) {
        match self {
            Self::ServerAuthBootstrapCredentialValidationError { .. } => (
                "ServerAuthBootstrapCredentialValidationError",
                "Failed to validate bootstrap credential.",
            ),
            Self::ServerAuthSessionCredentialValidationError { .. } => (
                "ServerAuthSessionCredentialValidationError",
                "Failed to validate session credential.",
            ),
            Self::ServerAuthAuthenticatedSessionIssueError { .. } => (
                "ServerAuthAuthenticatedSessionIssueError",
                "Failed to issue authenticated session.",
            ),
            Self::ServerAuthAuthenticatedAccessTokenIssueError { .. } => (
                "ServerAuthAuthenticatedAccessTokenIssueError",
                "Failed to issue authenticated access token.",
            ),
            Self::ServerAuthPairingLinkCreationError { .. } => (
                "ServerAuthPairingLinkCreationError",
                "Failed to create pairing link.",
            ),
            Self::ServerAuthPairingLinksListError { .. } => (
                "ServerAuthPairingLinksListError",
                "Failed to list pairing links.",
            ),
            Self::ServerAuthPairingLinkRevocationError { .. } => (
                "ServerAuthPairingLinkRevocationError",
                "Failed to revoke pairing link.",
            ),
            Self::ServerAuthSessionTokenIssueError { .. } => (
                "ServerAuthSessionTokenIssueError",
                "Failed to issue session token.",
            ),
            Self::ServerAuthSessionsListError { .. } => {
                ("ServerAuthSessionsListError", "Failed to list sessions.")
            }
            Self::ServerAuthSessionRevocationError { .. } => (
                "ServerAuthSessionRevocationError",
                "Failed to revoke session.",
            ),
            Self::ServerAuthOtherSessionsRevocationError { .. } => (
                "ServerAuthOtherSessionsRevocationError",
                "Failed to revoke other sessions.",
            ),
            Self::ServerAuthWebSocketTokenIssueError { .. } => (
                "ServerAuthWebSocketTokenIssueError",
                "Failed to issue websocket token.",
            ),
            Self::ServerAuthDpopReplayStateRecordError { .. } => (
                "ServerAuthDpopReplayStateRecordError",
                "Failed to record DPoP proof replay state.",
            ),
            Self::ServerAuthDpopReplayKeyCalculationError { .. } => (
                "ServerAuthDpopReplayKeyCalculationError",
                "Failed to calculate DPoP replay key.",
            ),
            Self::ServerAuthLinkedCloudAccountVerificationError { .. } => (
                "ServerAuthLinkedCloudAccountVerificationError",
                "Could not verify the linked cloud account.",
            ),
            Self::ServerAuthLinkedCloudAccountReadError { .. } => (
                "ServerAuthLinkedCloudAccountReadError",
                "Could not read the linked cloud account.",
            ),
            Self::ServerAuthLinkedCloudAccountMissingError => (
                "ServerAuthLinkedCloudAccountMissingError",
                "Cloud linked user is not installed for this environment.",
            ),
            Self::ServerAuthCloudLinkJwtSigningError { .. } => (
                "ServerAuthCloudLinkJwtSigningError",
                "Failed to sign cloud link JWT.",
            ),
            Self::ServerAuthCloudMintPublicKeyMissingError => (
                "ServerAuthCloudMintPublicKeyMissingError",
                "Cloud mint public key is not installed for this environment.",
            ),
            Self::ServerAuthCloudRelayIssuerMissingError => (
                "ServerAuthCloudRelayIssuerMissingError",
                "Cloud relay issuer is not installed for this environment.",
            ),
            Self::ServerAuthCloudHealthJwtSigningError { .. } => (
                "ServerAuthCloudHealthJwtSigningError",
                "Failed to sign cloud health JWT.",
            ),
            Self::ServerAuthCloudMintJwtSigningError { .. } => (
                "ServerAuthCloudMintJwtSigningError",
                "Failed to sign cloud mint JWT.",
            ),
            Self::ServerAuthConnectDevicesError { .. } => (
                "ServerAuthConnectDevicesError",
                "Failed to update Ortres Connect devices.",
            ),
        }
    }

    pub fn tag(&self) -> &'static str {
        self.tag_and_message().0
    }
}

impl fmt::Display for ServerAuthInternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag_and_message().1)
    }
}

impl std::error::Error for ServerAuthInternalError {}

/// `ServerAuthInvalidCredentialError`. Its message never says which check refused; `diagnostic`
/// and `cause` are for the server's own log, and only `dpop_failure_reason` is told to a client.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerAuthInvalidCredentialError {
    pub diagnostic: Option<String>,
    /// A `DpopFailureReason`.
    pub dpop_failure_reason: Option<&'static str>,
    pub cause: Option<ServerAuthErrorCause>,
}

impl ServerAuthInvalidCredentialError {
    pub(crate) fn diagnostic(diagnostic: impl Into<String>) -> Self {
        Self {
            diagnostic: Some(diagnostic.into()),
            ..Self::default()
        }
    }

    pub(super) fn cause(cause: impl Into<ServerAuthErrorCause>) -> Self {
        Self {
            cause: Some(cause.into()),
            ..Self::default()
        }
    }
}

impl fmt::Display for ServerAuthInvalidCredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Server authentication credential is invalid.")
    }
}

impl std::error::Error for ServerAuthInvalidCredentialError {}

// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum ServerAuthCredentialError {
    ServerAuthMissingCredentialError,
    ServerAuthInvalidCredentialError(ServerAuthInvalidCredentialError),
}

impl ServerAuthCredentialError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::ServerAuthMissingCredentialError => "ServerAuthMissingCredentialError",
            Self::ServerAuthInvalidCredentialError(_) => "ServerAuthInvalidCredentialError",
        }
    }
}

impl fmt::Display for ServerAuthCredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerAuthMissingCredentialError => {
                f.write_str("Server authentication credential is missing.")
            }
            Self::ServerAuthInvalidCredentialError(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ServerAuthCredentialError {}

pub fn server_auth_credential_reason(error: &ServerAuthCredentialError) -> &'static str {
    match error {
        ServerAuthCredentialError::ServerAuthMissingCredentialError => "missing_credential",
        ServerAuthCredentialError::ServerAuthInvalidCredentialError(_) => "invalid_credential",
    }
}

pub fn server_auth_dpop_failure_reason(error: &ServerAuthCredentialError) -> Option<&'static str> {
    match error {
        ServerAuthCredentialError::ServerAuthMissingCredentialError => None,
        ServerAuthCredentialError::ServerAuthInvalidCredentialError(error) => {
            error.dpop_failure_reason
        }
    }
}

// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAuthInvalidRequestError {
    ServerAuthInvalidScopeError,
    ServerAuthScopeNotGrantedError,
}

impl ServerAuthInvalidRequestError {
    pub fn tag(self) -> &'static str {
        match self {
            Self::ServerAuthInvalidScopeError => "ServerAuthInvalidScopeError",
            Self::ServerAuthScopeNotGrantedError => "ServerAuthScopeNotGrantedError",
        }
    }
}

impl fmt::Display for ServerAuthInvalidRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ServerAuthInvalidScopeError => "The requested authentication scope is invalid.",
            Self::ServerAuthScopeNotGrantedError => {
                "The requested authentication scope was not granted."
            }
        })
    }
}

impl std::error::Error for ServerAuthInvalidRequestError {}

pub fn server_auth_invalid_request_reason(error: ServerAuthInvalidRequestError) -> &'static str {
    match error {
        ServerAuthInvalidRequestError::ServerAuthInvalidScopeError => "invalid_scope",
        ServerAuthInvalidRequestError::ServerAuthScopeNotGrantedError => "scope_not_granted",
    }
}

/// `ServerAuthMcpApprovalCodeError.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpApprovalCodeRefusal {
    UnknownOrUsed,
    NotAPairingCode,
    InsufficientScope,
}

impl McpApprovalCodeRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownOrUsed => "unknown_or_used",
            Self::NotAPairingCode => "not_a_pairing_code",
            Self::InsufficientScope => "insufficient_scope",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerAuthMcpApprovalCodeError {
    pub reason: McpApprovalCodeRefusal,
}

impl fmt::Display for ServerAuthMcpApprovalCodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.reason {
            McpApprovalCodeRefusal::InsufficientScope => {
                "That pairing code cannot grant this access. It has not been used, so choose an access level it grants, or create a code with the standard scopes."
            }
            McpApprovalCodeRefusal::NotAPairingCode => "That is not a one-time pairing code.",
            McpApprovalCodeRefusal::UnknownOrUsed => {
                "That pairing code is unknown, expired, or already used."
            }
        })
    }
}

impl std::error::Error for ServerAuthMcpApprovalCodeError {}

/// Defines the union of errors one group of methods fails with. Each case prints as itself.
macro_rules! error_union {
    ($(#[$meta:meta])* $name:ident { $($variant:ident($error:ty)),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq)]
        pub enum $name {
            $($variant($error)),+
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$variant(error) => error.fmt(f)),+
                }
            }
        }

        impl std::error::Error for $name {}

        $(impl From<$error> for $name {
            fn from(error: $error) -> Self {
                Self::$variant(error)
            }
        })+
    };
}

error_union! {
    /// Why a credential was not accepted.
    CredentialCheckError {
        Invalid(ServerAuthInvalidCredentialError),
        Internal(ServerAuthInternalError),
    }
}

error_union! {
    /// Why a request was not authenticated.
    AuthenticateError {
        Credential(ServerAuthCredentialError),
        Internal(ServerAuthInternalError),
    }
}

impl From<ServerAuthInvalidCredentialError> for AuthenticateError {
    fn from(error: ServerAuthInvalidCredentialError) -> Self {
        Self::Credential(ServerAuthCredentialError::ServerAuthInvalidCredentialError(
            error,
        ))
    }
}

impl From<CredentialCheckError> for AuthenticateError {
    fn from(error: CredentialCheckError) -> Self {
        match error {
            CredentialCheckError::Invalid(error) => error.into(),
            CredentialCheckError::Internal(error) => error.into(),
        }
    }
}

/// `ServerAuthConnectApprovalPendingError`: the credential is fine, but the host has not approved
/// this Ortres Connect device yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerAuthConnectApprovalPendingError;

impl fmt::Display for ServerAuthConnectApprovalPendingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("This Ortres Connect device is waiting for approval.")
    }
}

impl std::error::Error for ServerAuthConnectApprovalPendingError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerAuthForbiddenOperationError;

impl fmt::Display for ServerAuthForbiddenOperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The current authentication session cannot revoke itself.")
    }
}

impl std::error::Error for ServerAuthForbiddenOperationError {}

error_union! {
    /// Why a bootstrap credential was not exchanged.
    BootstrapExchangeError {
        Invalid(ServerAuthInvalidCredentialError),
        InvalidRequest(ServerAuthInvalidRequestError),
        ConnectApprovalPending(ServerAuthConnectApprovalPendingError),
        Internal(ServerAuthInternalError),
    }
}

impl From<CredentialCheckError> for BootstrapExchangeError {
    fn from(error: CredentialCheckError) -> Self {
        match error {
            CredentialCheckError::Invalid(error) => error.into(),
            CredentialCheckError::Internal(error) => error.into(),
        }
    }
}

error_union! {
    /// Why no pairing link was created.
    CreatePairingLinkError {
        Internal(ServerAuthInternalError),
        PolicyRefused(ManagedPolicyRefusedError),
    }
}

error_union! {
    /// Why a client's session was not revoked.
    RevokeClientSessionError {
        Forbidden(ServerAuthForbiddenOperationError),
        Internal(ServerAuthInternalError),
    }
}

error_union! {
    /// Why an approval code was not spent.
    ConsumeMcpApprovalCodeError {
        Code(ServerAuthMcpApprovalCodeError),
        Internal(ServerAuthInternalError),
    }
}

/// `AuthSessionState`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthSessionState {
    pub authenticated: bool,
    /// A `ServerAuthDescriptor`.
    pub auth: Value,
    #[serde(flatten)]
    pub scope_response: Option<AuthScopeResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_method: Option<String>,
    #[serde(
        rename = "expiresAt",
        serialize_with = "optional_iso",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at_ms: Option<i64>,
}

/// `AuthBrowserSessionResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthBrowserSessionResult {
    pub authenticated: bool,
    #[serde(flatten)]
    pub scope_response: AuthScopeResponse,
    pub session_method: String,
    #[serde(rename = "expiresAt", serialize_with = "iso")]
    pub expires_at_ms: i64,
}

/// `BootstrapExchangeResult`: the body of the answer, and the cookie that carries the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapExchangeResult {
    pub response: AuthBrowserSessionResult,
    pub session_token: Redacted,
    pub cookie_name: Option<String>,
    pub expire_normal_cookie: bool,
}

/// `AuthAccessTokenResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthAccessTokenResult {
    #[serde(serialize_with = "redacted")]
    pub access_token: Redacted,
    pub issued_token_type: &'static str,
    pub token_type: &'static str,
    /// Seconds.
    pub expires_in: i64,
    pub scope: String,
}

/// `AuthPairingCredentialResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPairingCredentialResult {
    pub id: String,
    #[serde(serialize_with = "redacted")]
    pub credential: Redacted,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(rename = "expiresAt", serialize_with = "iso")]
    pub expires_at_ms: i64,
    /// `peer-link`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<&'static str>,
    /// The `AuthMcpClientAccess` the code approves one agent sign-in at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<&'static str>,
}

/// `AuthWebSocketTicketResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthWebSocketTicketResult {
    #[serde(serialize_with = "redacted")]
    pub ticket: Redacted,
    #[serde(rename = "expiresAt", serialize_with = "iso")]
    pub expires_at_ms: i64,
}

/// The one-time credential Ortres Connect hands a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectCredential {
    pub credential: Redacted,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedMcpClientSession {
    pub session_id: String,
    pub token: Redacted,
    pub expires_at_ms: i64,
}

/// `AuthCreatePairingCredentialInput`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssuePairingCredentialInput {
    pub label: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub access: Option<AuthMcpClientAccess>,
    /// `purpose: "peer-link"`, which always names an `access`.
    pub is_peer_link: bool,
}

/// `issueSession`'s input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueBearerSessionInput {
    pub ttl: Option<Duration>,
    pub subject: Option<String>,
    pub scopes: Option<Vec<String>>,
    pub label: Option<String>,
}

/// `issueMcpClientSession`'s input.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueMcpClientSessionInput {
    pub label: String,
    pub access: AuthMcpClientAccess,
    pub peer_link: bool,
    /// An `AuthClientMetadata`.
    pub client: Value,
    /// `other_session_revocation_count` read before the sign-in was approved. The session is
    /// refused when "revoke all others" has run since.
    pub approved_at_revocation_count: Option<u64>,
}

/// The `ServerConfig` fields the service reads itself. `dev_auth_token` is a secret.
#[derive(Debug, Clone, Default)]
pub struct EnvironmentAuthConfig {
    pub mode: String,
    pub dev_url: Option<String>,
    pub dev_auth_token: Option<Redacted>,
    pub dev_allowed_origins: Vec<String>,
}

/// What `make` builds the service from.
pub struct EnvironmentAuthDeps {
    pub config: EnvironmentAuthConfig,
    pub policy: EnvironmentAuthPolicy,
    pub managed_policy: PolicyDocument,
    pub pairing_links: Arc<dyn PairingGrantStore>,
    pub sessions: SessionStore,
    pub secrets: Arc<ServerSecretStore>,
    pub now: Clock,
}

pub(super) struct Inner {
    pub(super) descriptor: Value,
    pub(super) managed_policy: PolicyDocument,
    pub(super) pairing_links: Arc<dyn PairingGrantStore>,
    pub(super) sessions: SessionStore,
    pub(super) secrets: Arc<ServerSecretStore>,
    pub(super) dev_auth: Option<ResolvedReusableDevAuth>,
    pub(super) trusted_browser_origins: HashSet<String>,
    /// Ortres Connect credential issuance, DPoP exchanges and device revocation take turns. Two
    /// mints at once would open two requests with one code, and a revoke landing between an
    /// exchange spending its credential and trusting the key would be undone by that exchange.
    pub(super) connect_trust_lock: Arc<tokio::sync::Mutex<()>>,
    /// Counts "revoke all others" runs. An exchange or sign-in approval that began before a run
    /// issues its session under the lock the run holds, so it cannot leave a session behind.
    pub(super) other_session_revocations: Arc<AtomicU64>,
    pub(super) now: Clock,
}

/// `EnvironmentAuth`: who may use this environment. Clones share one service.
#[derive(Clone)]
pub struct EnvironmentAuth {
    pub(super) inner: Arc<Inner>,
}

impl EnvironmentAuth {
    pub fn get_descriptor(&self) -> &Value {
        &self.inner.descriptor
    }

    pub fn sessions(&self) -> &SessionStore {
        &self.inner.sessions
    }

    /// Every change of a pairing link or a trusted device from now on.
    pub fn pairing_link_changes(&self) -> BoxStream<'static, BootstrapCredentialChange> {
        self.inner.pairing_links.stream_changes()
    }

    /// `otherSessionRevocationCount`: how many times "revoke all others" has run since this
    /// server started.
    pub fn other_session_revocation_count(&self) -> u64 {
        self.inner
            .other_session_revocations
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(super) fn now_ms(&self) -> i64 {
        (self.inner.now)().as_millisecond()
    }
}
