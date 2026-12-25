#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 311–774 (part 2): the store's own
//! failures, the service, `make`, and which sessions are connected.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::channel::mpsc;
use jiff::Timestamp;
use ortres_store::auth_sessions::{
    self, AuthSessionClientMetadataRecord, AuthSessionRecord, AuthSessionRepository,
    CreateAuthSessionInput, GetAuthSessionByIdInput, SetAuthSessionLastConnectedAtInput,
};
use ortres_store::errors::AuthSessionRepositoryError;
use ortres_store::payload_scalars::iso_millis;
use rusqlite::Connection;
use serde_json::{Map, Value, json};

use super::{AuthClientSession, SessionCredentialChange, SessionCredentialInvalidError};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::{
    Clock, RandomBytes, administrative_client_scopes,
};
use crate::auth::reusable_dev_auth::{
    REUSABLE_DEV_SESSION_EXPIRES_AT, ResolvedReusableDevAuth, resolve_reusable_dev_auth,
};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::auth_session_tokens::SIGNING_SECRET_NAME;
use crate::auth_utils::{resolve_legacy_session_cookie_name, resolve_session_cookie_name};
use crate::payload_signer::{self, PayloadSigner};
use crate::peer::peer_mcp_client::Sleep;

/// `SessionClaimsEncodingError.operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimsEncodingOperation {
    EncodeSessionClaims,
    EncodeWebsocketClaims,
}

impl ClaimsEncodingOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EncodeSessionClaims => "encode_session_claims",
            Self::EncodeWebsocketClaims => "encode_websocket_claims",
        }
    }
}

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

/// `SessionCredentialInternalError`: the store failed, whatever the credential.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCredentialInternalError {
    SessionClaimsEncodingError {
        session_id: String,
        operation: ClaimsEncodingOperation,
        cause: String,
    },
    SessionCredentialIssueError {
        session_id: Option<String>,
        cause: String,
    },
    SessionCredentialVerificationError {
        session_id: String,
        cause: String,
    },
    WebSocketTokenIssueError {
        session_id: String,
        cause: String,
    },
    WebSocketTokenVerificationError {
        session_id: String,
        cause: String,
    },
    ActiveSessionsListError {
        cause: String,
    },
    SessionRevocationError {
        session_id: String,
        cause: String,
    },
    OtherSessionsRevocationError {
        current_session_id: String,
        cause: String,
    },
    ProofKeySessionsError {
        operation: ProofKeySessionsOperation,
        cause: String,
    },
}

impl SessionCredentialInternalError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::SessionClaimsEncodingError { .. } => "SessionClaimsEncodingError",
            Self::SessionCredentialIssueError { .. } => "SessionCredentialIssueError",
            Self::SessionCredentialVerificationError { .. } => "SessionCredentialVerificationError",
            Self::WebSocketTokenIssueError { .. } => "WebSocketTokenIssueError",
            Self::WebSocketTokenVerificationError { .. } => "WebSocketTokenVerificationError",
            Self::ActiveSessionsListError { .. } => "ActiveSessionsListError",
            Self::SessionRevocationError { .. } => "SessionRevocationError",
            Self::OtherSessionsRevocationError { .. } => "OtherSessionsRevocationError",
            Self::ProofKeySessionsError { .. } => "ProofKeySessionsError",
        }
    }

    pub fn cause(&self) -> &str {
        match self {
            Self::SessionClaimsEncodingError { cause, .. }
            | Self::SessionCredentialIssueError { cause, .. }
            | Self::SessionCredentialVerificationError { cause, .. }
            | Self::WebSocketTokenIssueError { cause, .. }
            | Self::WebSocketTokenVerificationError { cause, .. }
            | Self::ActiveSessionsListError { cause }
            | Self::SessionRevocationError { cause, .. }
            | Self::OtherSessionsRevocationError { cause, .. }
            | Self::ProofKeySessionsError { cause, .. } => cause,
        }
    }
}

impl fmt::Display for SessionCredentialInternalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionClaimsEncodingError { .. } => f.write_str("Failed to encode claims"),
            Self::SessionCredentialIssueError { .. } => {
                f.write_str("Failed to issue session credential.")
            }
            Self::SessionCredentialVerificationError { .. } => {
                f.write_str("Failed to verify session credential.")
            }
            Self::WebSocketTokenIssueError { .. } => {
                f.write_str("Failed to issue websocket token.")
            }
            Self::WebSocketTokenVerificationError { .. } => {
                f.write_str("Failed to verify websocket token.")
            }
            Self::ActiveSessionsListError { .. } => f.write_str("Failed to list active sessions."),
            Self::SessionRevocationError { .. } => f.write_str("Failed to revoke session."),
            Self::OtherSessionsRevocationError { .. } => {
                f.write_str("Failed to revoke other sessions.")
            }
            Self::ProofKeySessionsError { operation, .. } => {
                write!(f, "Failed to {} sessions by proof key.", operation.as_str())
            }
        }
    }
}

impl std::error::Error for SessionCredentialInternalError {}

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
}

impl fmt::Display for SessionCredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => error.fmt(f),
            Self::Internal(error) => error.fmt(f),
        }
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

pub(super) const DEFAULT_SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub(super) const DEFAULT_WEBSOCKET_TOKEN_TTL: Duration = Duration::from_secs(5 * 60);

pub(super) fn create_default_client_metadata() -> Value {
    json!({ "deviceType": "unknown" })
}

/// An `AuthClientMetadata` without the fields the record leaves empty.
pub(crate) fn to_client_metadata(record: &AuthSessionClientMetadataRecord) -> Value {
    let mut metadata = Map::new();
    for (key, value) in [
        ("label", &record.label),
        ("ipAddress", &record.ip_address),
        ("userAgent", &record.user_agent),
        ("deviceType", &Some(record.device_type.clone())),
        ("os", &record.os),
        ("browser", &record.browser),
    ] {
        if let Some(value) = value
            && (!value.is_empty() || key == "deviceType")
        {
            metadata.insert(key.to_owned(), Value::from(value.as_str()));
        }
    }
    Value::Object(metadata)
}

/// The record of an `AuthClientMetadata`.
pub(super) fn to_client_record(client: &Value) -> AuthSessionClientMetadataRecord {
    let field = |key: &str| client.get(key).and_then(Value::as_str).map(str::to_owned);
    AuthSessionClientMetadataRecord {
        label: field("label"),
        ip_address: field("ipAddress"),
        user_agent: field("userAgent"),
        device_type: field("deviceType").unwrap_or_default(),
        os: field("os"),
        browser: field("browser"),
    }
}

pub(super) fn to_auth_client_session(row: AuthSessionRecord, connected: bool) -> AuthClientSession {
    AuthClientSession {
        client: to_client_metadata(&row.client),
        session_id: row.session_id,
        subject: row.subject,
        scopes: row.scopes,
        method: row.method,
        issued_at_ms: row.issued_at_ms,
        expires_at_ms: row.expires_at_ms,
        last_connected_at_ms: row.last_connected_at_ms,
        connected,
        current: false,
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn get_by_id(session_id: &str) -> GetAuthSessionByIdInput {
    GetAuthSessionByIdInput {
        session_id: session_id.to_owned(),
    }
}

/// The `ServerConfig` and `ServerEnvironment` values the store reads. `dev_auth_token` is a
/// secret, so this has no `Debug`.
#[derive(Clone, Default)]
pub struct SessionStoreConfig {
    pub mode: String,
    pub port: u16,
    pub host: Option<String>,
    pub state_dir: String,
    pub dev_url: Option<String>,
    pub dev_auth_token: Option<String>,
    pub environment_id: String,
}

pub struct SessionStoreDeps {
    pub connection: Arc<Mutex<Connection>>,
    pub config: SessionStoreConfig,
    pub random: RandomBytes,
    pub now: Clock,
    pub sleep: Sleep,
}

/// What the store remembers only while the server runs.
#[derive(Default)]
pub(super) struct Memory {
    /// Live sockets per session.
    pub(super) connected_sessions: HashMap<String, usize>,
    /// Newest session per DPoP key. A live socket moves to it at expiry, so a client that renews
    /// its short-lived token keeps its socket.
    pub(super) latest_session_by_proof_key: HashMap<String, String>,
}

pub(super) struct Inner {
    pub(super) deps: SessionStoreDeps,
    pub(super) signer: PayloadSigner,
    pub(super) dev_auth: Option<ResolvedReusableDevAuth>,
    cookie_name: String,
    legacy_cookie_name: Option<String>,
    memory: Mutex<Memory>,
    subscribers: Mutex<Vec<mpsc::UnboundedSender<SessionCredentialChange>>>,
}

impl Inner {
    pub(super) fn now_ms(&self) -> i64 {
        (self.deps.now)().as_millisecond()
    }

    /// Runs one step on the rows and the memory that goes with them. No other step runs until it
    /// returns, so changes are published in the order the rows changed.
    pub(super) fn with_sessions<T>(
        &self,
        step: impl FnOnce(&AuthSessionRepository<'_>, &mut Memory) -> T,
    ) -> T {
        let connection = lock(&self.deps.connection);
        step(&auth_sessions::make(&connection), &mut lock(&self.memory))
    }

    pub(super) fn get_row(
        &self,
        session_id: &str,
    ) -> Result<Option<AuthSessionRecord>, AuthSessionRepositoryError> {
        self.with_sessions(|sessions, _| sessions.get_by_id(&get_by_id(session_id)))
    }

    pub(super) fn subscribe(&self) -> mpsc::UnboundedReceiver<SessionCredentialChange> {
        let (sender, receiver) = mpsc::unbounded();
        lock(&self.subscribers).push(sender);
        receiver
    }

    fn publish(&self, change: SessionCredentialChange) {
        lock(&self.subscribers)
            .retain(|subscriber| subscriber.unbounded_send(change.clone()).is_ok());
    }

    pub(super) fn emit_upsert(&self, client_session: AuthClientSession) {
        self.publish(SessionCredentialChange::ClientUpserted { client_session });
    }

    fn emit_removed(&self, session_id: &str) {
        self.publish(SessionCredentialChange::ClientRemoved {
            session_id: session_id.to_owned(),
        });
    }

    /// Sessions that were just revoked count as disconnected before anyone hears of it.
    pub(super) fn remove_sessions(&self, memory: &mut Memory, session_ids: &[String]) {
        for session_id in session_ids {
            memory.connected_sessions.remove(session_id);
        }
        for session_id in session_ids {
            self.emit_removed(session_id);
        }
    }

    /// The session as clients see it, unless it is gone, revoked, or expired with no socket left.
    pub(super) fn load_active_session(
        &self,
        sessions: &AuthSessionRepository<'_>,
        memory: &Memory,
        session_id: &str,
    ) -> Result<Option<AuthClientSession>, AuthSessionRepositoryError> {
        let row = sessions
            .get_by_id(&get_by_id(session_id))?
            .filter(|row| row.revoked_at_ms.is_none());
        Ok(row.and_then(|row| {
            let connected = memory.connected_sessions.contains_key(&row.session_id);
            (connected || row.expires_at_ms > self.now_ms())
                .then(|| to_auth_client_session(row, connected))
        }))
    }

    fn mark_connected(&self, session_id: &str) -> Result<(), AuthSessionRepositoryError> {
        self.with_sessions(|sessions, memory| {
            let connections = memory
                .connected_sessions
                .entry(session_id.to_owned())
                .or_insert(0);
            *connections += 1;
            if *connections == 1 {
                sessions.set_last_connected_at(&SetAuthSessionLastConnectedAtInput {
                    session_id: session_id.to_owned(),
                    last_connected_at_ms: self.now_ms(),
                })?;
            }
            if let Some(session) = self.load_active_session(sessions, memory, session_id)? {
                self.emit_upsert(session);
            }
            Ok(())
        })
    }

    fn mark_disconnected(&self, session_id: &str) -> Result<(), AuthSessionRepositoryError> {
        self.with_sessions(|sessions, memory| {
            match memory.connected_sessions.get_mut(session_id) {
                Some(connections) if *connections > 1 => *connections -= 1,
                _ => {
                    memory.connected_sessions.remove(session_id);
                }
            }
            match self.load_active_session(sessions, memory, session_id)? {
                Some(session) => self.emit_upsert(session),
                None => self.emit_removed(session_id),
            }
            Ok(())
        })
    }
}

/// `SessionStore`: the sessions this server has issued. Clones share one store.
///
/// Each operation that writes runs to its end even when its caller goes away, so no row changes
/// without its change event.
#[derive(Clone)]
pub struct SessionStore {
    pub(super) inner: Arc<Inner>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MakeSessionStoreError {
    SigningKey(SecretStoreError),
    DevSession(SessionCredentialInternalError),
}

impl fmt::Display for MakeSessionStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SigningKey(error) => f.write_str(&error.message()),
            Self::DevSession(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for MakeSessionStoreError {}

/// `make`. It reads the signing key and the database, so it blocks.
pub fn make(
    deps: SessionStoreDeps,
    secret_store: &ServerSecretStore,
) -> Result<SessionStore, MakeSessionStoreError> {
    let secret = secret_store
        .get_or_create_random(SIGNING_SECRET_NAME, 32)
        .map_err(MakeSessionStoreError::SigningKey)?;
    // `get_or_create_random` replaces an empty key, so this is a key another process emptied.
    let signer = payload_signer::from_secret(&secret).ok_or_else(|| {
        MakeSessionStoreError::SigningKey(SecretStoreError::ConcurrentRead {
            resource: format!("secret {SIGNING_SECRET_NAME}"),
        })
    })?;
    let config = &deps.config;
    let development = config.dev_url.is_some();
    let host = config.host.as_deref();
    let store = SessionStore {
        inner: Arc::new(Inner {
            signer,
            cookie_name: resolve_session_cookie_name(
                &config.mode,
                config.port,
                host,
                &config.state_dir,
                &config.environment_id,
                development,
            ),
            legacy_cookie_name: resolve_legacy_session_cookie_name(&config.mode, host, development),
            dev_auth: resolve_reusable_dev_auth(
                &config.mode,
                config.dev_url.as_deref(),
                config.dev_auth_token.as_deref(),
            ),
            memory: Mutex::default(),
            subscribers: Mutex::default(),
            deps,
        }),
    };
    if let Some(dev_auth) = &store.inner.dev_auth {
        create_dev_session(&store.inner, &dev_auth.session_id)
            .map_err(MakeSessionStoreError::DevSession)?;
    }
    Ok(store)
}

fn create_dev_session(
    inner: &Inner,
    session_id: &str,
) -> Result<(), SessionCredentialInternalError> {
    let failed = |cause: String| SessionCredentialInternalError::SessionCredentialIssueError {
        session_id: Some(session_id.to_owned()),
        cause,
    };
    let expires_at_ms = iso_millis(REUSABLE_DEV_SESSION_EXPIRES_AT)
        .ok_or_else(|| failed(format!("Invalid date {REUSABLE_DEV_SESSION_EXPIRES_AT}")))?;
    let session = CreateAuthSessionInput {
        session_id: session_id.to_owned(),
        subject: "reusable-dev-token".to_owned(),
        scopes: administrative_client_scopes(),
        method: "browser-session-cookie".to_owned(),
        client: AuthSessionClientMetadataRecord {
            label: Some("Reusable dev token".to_owned()),
            device_type: "unknown".to_owned(),
            ..AuthSessionClientMetadataRecord::default()
        },
        issued_at_ms: inner.now_ms(),
        expires_at_ms,
        proof_key_thumbprint: None,
    };
    inner
        .with_sessions(|sessions, _| sessions.create_if_absent(&session))
        .map_err(|cause| failed(cause.to_string()))
}

impl SessionStore {
    pub fn cookie_name(&self) -> &str {
        &self.inner.cookie_name
    }

    pub fn legacy_cookie_name(&self) -> Option<&str> {
        self.inner.legacy_cookie_name.as_deref()
    }

    /// Runs a step off the async threads, to its end even when the caller stops waiting.
    /// `failed` describes a step that never finished.
    pub(super) async fn run<T, E>(
        &self,
        step: impl FnOnce(&Inner) -> Result<T, E> + Send + 'static,
        failed: impl FnOnce(String) -> E,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        match tokio::task::spawn_blocking(move || step(&inner)).await {
            Ok(result) => result,
            Err(error) => Err(failed(error.to_string())),
        }
    }

    /// Counts one more live socket on the session. A failure is logged: the socket is open.
    pub async fn mark_connected(&self, session_id: &str) {
        let id = session_id.to_owned();
        let step =
            move |inner: &Inner| inner.mark_connected(&id).map_err(|cause| cause.to_string());
        if let Err(cause) = self.run(step, |cause| cause).await {
            tracing::error!(
                session_id,
                cause,
                "Failed to publish connected-session auth update."
            );
        }
    }

    /// Takes back one [`SessionStore::mark_connected`].
    pub async fn mark_disconnected(&self, session_id: &str) {
        let id = session_id.to_owned();
        let step = move |inner: &Inner| {
            inner
                .mark_disconnected(&id)
                .map_err(|cause| cause.to_string())
        };
        if let Err(cause) = self.run(step, |cause| cause).await {
            tracing::error!(
                session_id,
                cause,
                "Failed to publish disconnected-session auth update."
            );
        }
    }
}

/// The system's random source, clock and timer.
pub(super) fn system_deps(
    connection: Arc<Mutex<Connection>>,
    config: SessionStoreConfig,
) -> SessionStoreDeps {
    SessionStoreDeps {
        connection,
        config,
        random: Arc::new(|bytes| getrandom::fill(bytes).map_err(|error| error.to_string())),
        now: Arc::new(Timestamp::now),
        sleep: crate::peer::peer_mcp_client::tokio_sleep(),
    }
}
