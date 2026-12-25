#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuth.ts` lines 1632–1870 (part 5): agents signed in to
//! `/mcp` and the links of other environments, `make` with what the managed policy revokes at
//! startup, and `layer`.

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use ortres_shared::host_classification::is_local_loopback_host;
use ortres_store::auth_pairing_links::{
    MCP_APPROVAL_SUBJECT_PREFIX, PEER_LINK_PAIRING_SUBJECT_PREFIX,
};
use reqwest::Url;
use rusqlite::Connection;
use serde_json::{Map, Value};

use super::bootstrap_exchange_result::{
    ResolvedGrantMethod, parse_bearer_token, to_session_verification_error,
};
use super::{
    AUTH_ORCHESTRATION_OPERATE_SCOPE, AuthenticateError, BootstrapExchangeError,
    CLOUD_CONNECT_SUBJECT, ConsumeMcpApprovalCodeError, CredentialCheckError, EnvironmentAuth,
    EnvironmentAuthConfig, EnvironmentAuthDeps, INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT, Inner,
    IssueMcpClientSessionInput, IssuedMcpClientSession, MCP_CLIENT_SESSION_TTL, MCP_CLIENT_SUBJECT,
    McpApprovalCodeRefusal, McpClientSession, PAIRING_LINK_SUBJECT, PEER_LINK_RENEWAL_STEP,
    ServerAuthCredentialError, ServerAuthInternalError, ServerAuthInvalidCredentialError,
    ServerAuthMcpApprovalCodeError, mcp_client_scopes,
};
use crate::auth::environment_auth_policy::{self, AuthPolicyConfig};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::{
    self, PairingGrantStoreConfig, PairingGrantStoreDeps,
};
use crate::auth::pairing_grant_store::{
    AuthMcpClientAccess, BootstrapCredentialInternalError, ConsumeInput, PairingGrantStore,
    ServerAuthBootstrapMethod,
};
use crate::auth::reusable_dev_auth::resolve_reusable_dev_auth;
use crate::auth::session_store::{
    self, IssueSessionInput, MakeSessionStoreError, SessionCredentialError,
    SessionCredentialInternalError, SessionStore, SessionStoreConfig, VerifiedSession,
};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::http_cors::DESKTOP_RENDERER_ORIGINS;
use crate::managed_settings::RuntimeMode;
use crate::policy::managed_limits::{PolicyDocument, allows_connect, allows_remote_clients};

fn is_mcp_client(session: &VerifiedSession) -> bool {
    session.subject == MCP_CLIENT_SUBJECT && session.method == "bearer-access-token"
}

fn access_at(ceiling: RuntimeMode) -> AuthMcpClientAccess {
    match ceiling {
        RuntimeMode::ApprovalRequired => AuthMcpClientAccess::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits => AuthMcpClientAccess::AutoAcceptEdits,
        RuntimeMode::Auto => AuthMcpClientAccess::Auto,
        RuntimeMode::FullAccess => AuthMcpClientAccess::FullAccess,
    }
}

/// The ceiling of a session at `access`. A read-only one has none, as its scopes start no work.
fn runtime_mode_ceiling(access: AuthMcpClientAccess) -> Option<RuntimeMode> {
    match access {
        AuthMcpClientAccess::ReadOnly => None,
        AuthMcpClientAccess::ApprovalRequired => Some(RuntimeMode::ApprovalRequired),
        AuthMcpClientAccess::AutoAcceptEdits => Some(RuntimeMode::AutoAcceptEdits),
        AuthMcpClientAccess::Auto => Some(RuntimeMode::Auto),
        AuthMcpClientAccess::FullAccess => Some(RuntimeMode::FullAccess),
    }
}

/// `mcpApprovalLevel`: the level an approval code's subject names, or `None` for any other code.
fn mcp_approval_level(subject: &str) -> Option<AuthMcpClientAccess> {
    AuthMcpClientAccess::parse(subject.strip_prefix(MCP_APPROVAL_SUBJECT_PREFIX)?)
}

impl EnvironmentAuth {
    /// The expiry of a verified peer link session, moved out when this use finds it a step short.
    async fn renew_peer_link_session(
        &self,
        session_id: &str,
        expires_at_ms: i64,
    ) -> Result<i64, CredentialCheckError> {
        let millis =
            |duration: std::time::Duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        let renewed_ms = self.now_ms().saturating_add(millis(MCP_CLIENT_SESSION_TTL));
        if renewed_ms.saturating_sub(expires_at_ms) < millis(PEER_LINK_RENEWAL_STEP) {
            return Ok(expires_at_ms);
        }
        let current = self
            .inner
            .sessions
            .extend(session_id, renewed_ms, PEER_LINK_RENEWAL_STEP)
            .await
            .map_err(|cause| to_session_verification_error(cause.into()))?;
        // A revoke can land between the verification and the update.
        current.ok_or_else(|| {
            ServerAuthInvalidCredentialError::diagnostic(
                "The peer link session ended before it could be renewed.",
            )
            .into()
        })
    }

    pub async fn authenticate_mcp_client(
        &self,
        request: &Value,
    ) -> Result<McpClientSession, AuthenticateError> {
        let token = parse_bearer_token(request)
            .ok_or(ServerAuthCredentialError::ServerAuthMissingCredentialError)?;
        let session = self
            .inner
            .sessions
            .verify(token)
            .await
            .map_err(to_session_verification_error)?;
        if !is_mcp_client(&session) {
            return Err(ServerAuthInvalidCredentialError::diagnostic(
                "Only MCP client sessions are accepted here.",
            )
            .into());
        }
        let can_operate = session
            .scopes
            .iter()
            .any(|scope| scope == AUTH_ORCHESTRATION_OPERATE_SCOPE);
        let link_expires_at_ms = if session.peer_link {
            Some(
                self.renew_peer_link_session(&session.session_id, session.expires_at_ms)
                    .await?,
            )
        } else {
            None
        };
        Ok(McpClientSession {
            label: session
                .client
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("MCP client")
                .to_owned(),
            session_id: session.session_id,
            access: if can_operate {
                session
                    .runtime_mode_ceiling
                    .map_or(AuthMcpClientAccess::ApprovalRequired, access_at)
            } else {
                AuthMcpClientAccess::ReadOnly
            },
            peer_link: session.peer_link,
            link_expires_at_ms,
        })
    }

    /// Ends the MCP client session `token` belongs to. False when it is no live MCP client token.
    pub async fn revoke_mcp_client_token(
        &self,
        token: &str,
    ) -> Result<bool, ServerAuthInternalError> {
        match self.inner.sessions.verify(token).await {
            Ok(session) if is_mcp_client(&session) => {
                self.revoke_session(&session.session_id).await
            }
            Ok(_) | Err(SessionCredentialError::Invalid(_)) => Ok(false),
            Err(cause) => Err(
                ServerAuthInternalError::ServerAuthSessionCredentialValidationError {
                    cause: cause.into(),
                },
            ),
        }
    }

    pub async fn issue_mcp_client_session(
        &self,
        input: IssueMcpClientSessionInput,
    ) -> Result<IssuedMcpClientSession, CredentialCheckError> {
        let mut client = match input.client {
            Value::Object(client) => client,
            _ => Map::new(),
        };
        client.insert("label".to_owned(), Value::String(input.label));
        client.insert("deviceType".to_owned(), Value::String("bot".to_owned()));
        let session = IssueSessionInput {
            subject: Some(MCP_CLIENT_SUBJECT.to_owned()),
            method: Some("bearer-access-token".to_owned()),
            scopes: Some(mcp_client_scopes(input.access)),
            ttl: Some(MCP_CLIENT_SESSION_TTL),
            runtime_mode_ceiling: runtime_mode_ceiling(input.access),
            peer_link: input.peer_link,
            client: Some(Value::Object(client)),
            ..IssueSessionInput::default()
        };
        let failed = |cause| ServerAuthInternalError::ServerAuthSessionTokenIssueError { cause };
        let issued = match input.approved_at_revocation_count {
            None => self.issue_in(None, session, failed).await?,
            Some(since) => {
                self.issue_unless_others_revoked_since(since, session, failed)
                    .await?
            }
        };
        Ok(IssuedMcpClientSession {
            session_id: issued.session_id,
            token: Redacted::make(issued.token),
            expires_at_ms: issued.expires_at_ms,
        })
    }

    /// Spends a code covering all granted scopes and returns the level it approves. A level-bound
    /// code must name `access`. Rejects desktop grants and leaves refused codes unspent.
    pub async fn consume_mcp_approval_code(
        &self,
        code: &str,
        access: AuthMcpClientAccess,
        peer_link: bool,
    ) -> Result<AuthMcpClientAccess, ConsumeMcpApprovalCodeError> {
        let refused = |reason| ServerAuthMcpApprovalCodeError { reason };
        let prefix = if peer_link {
            PEER_LINK_PAIRING_SUBJECT_PREFIX
        } else {
            MCP_APPROVAL_SUBJECT_PREFIX
        };
        let grant = self
            .resolve_bootstrap_grant(
                None,
                crate::auth_utils::js_trim(code),
                ConsumeInput {
                    required_scopes: Some(mcp_client_scopes(access)),
                    allowed_subject: Some(format!("{prefix}{}", access.as_str())),
                    ..ConsumeInput::default()
                },
                None,
            )
            .await
            .map_err(|error| -> ConsumeMcpApprovalCodeError {
                match error {
                    BootstrapExchangeError::Invalid(_)
                    | BootstrapExchangeError::ConnectApprovalPending(_) => {
                        refused(McpApprovalCodeRefusal::UnknownOrUsed).into()
                    }
                    BootstrapExchangeError::InvalidRequest(_) => {
                        refused(McpApprovalCodeRefusal::InsufficientScope).into()
                    }
                    BootstrapExchangeError::Internal(error) => error.into(),
                }
            })?;
        match grant.method {
            ResolvedGrantMethod::Bootstrap(ServerAuthBootstrapMethod::DesktopBootstrap) => {
                Err(refused(McpApprovalCodeRefusal::NotAPairingCode).into())
            }
            ResolvedGrantMethod::Bootstrap(ServerAuthBootstrapMethod::OneTimeToken)
            | ResolvedGrantMethod::ReusableDevToken => {
                Ok(mcp_approval_level(&grant.subject).unwrap_or(access))
            }
        }
    }
}

/// Why the service could not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MakeEnvironmentAuthError {
    PairingGrantStore(String),
    SessionStore(MakeSessionStoreError),
    Sessions(SessionCredentialInternalError),
    PairingLinks(BootstrapCredentialInternalError),
    /// The task that opens the stores ended early.
    Interrupted(String),
}

impl fmt::Display for MakeEnvironmentAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionStore(error) => error.fmt(f),
            Self::Sessions(error) => error.fmt(f),
            Self::PairingLinks(error) => error.fmt(f),
            Self::PairingGrantStore(cause) | Self::Interrupted(cause) => f.write_str(cause),
        }
    }
}

impl std::error::Error for MakeEnvironmentAuthError {}

/// `make`. It first revokes the clients the managed policy no longer allows.
pub async fn make(deps: EnvironmentAuthDeps) -> Result<EnvironmentAuth, MakeEnvironmentAuthError> {
    let EnvironmentAuthConfig {
        mode,
        dev_url,
        dev_auth_token,
        dev_allowed_origins,
    } = deps.config;
    // Cookies span ports; reject cookie-authenticated requests and sockets from other same-site
    // origins.
    let trusted_browser_origins: HashSet<String> = dev_url
        .as_deref()
        .and_then(|dev_url| Url::parse(dev_url).ok())
        .map(|dev_url| dev_url.origin().ascii_serialization())
        .into_iter()
        .chain(
            DESKTOP_RENDERER_ORIGINS
                .iter()
                .map(|origin| (*origin).to_owned()),
        )
        .chain(dev_allowed_origins)
        .collect();
    revoke_paired_clients_the_policy_disallows(
        &deps.managed_policy,
        &deps.sessions,
        deps.pairing_links.as_ref(),
    )
    .await?;
    Ok(EnvironmentAuth {
        inner: Arc::new(Inner {
            descriptor: deps.policy.get_descriptor().clone(),
            managed_policy: deps.managed_policy,
            pairing_links: deps.pairing_links,
            sessions: deps.sessions,
            secrets: deps.secrets,
            dev_auth: resolve_reusable_dev_auth(
                &mode,
                dev_url.as_deref(),
                dev_auth_token.as_ref().map(Redacted::value),
            ),
            trusted_browser_origins,
            connect_trust_lock: Arc::default(),
            other_session_revocations: Arc::new(AtomicU64::new(0)),
            now: deps.now,
        }),
    })
}

/// Revokes sessions and unused links from pairing the policy no longer allows, so a policy rolled
/// out to a machine that already had phones paired takes effect on the next start.
async fn revoke_paired_clients_the_policy_disallows(
    policy: &PolicyDocument,
    sessions: &SessionStore,
    pairing_links: &dyn PairingGrantStore,
) -> Result<(), MakeEnvironmentAuthError> {
    let remote_allowed = allows_remote_clients(policy);
    let connect_allowed = allows_connect(policy);
    if remote_allowed && connect_allowed {
        return Ok(());
    }
    // How the client paired is in the subject of what its pairing link created.
    let is_disallowed = |subject: &str| {
        (!remote_allowed && subject == PAIRING_LINK_SUBJECT)
            || (!connect_allowed && subject == CLOUD_CONNECT_SUBJECT)
    };
    let mut disallowed_sessions = sessions
        .list_active()
        .await
        .map_err(MakeEnvironmentAuthError::Sessions)?;
    disallowed_sessions.retain(|session| {
        is_disallowed(&session.subject)
            // The startup link also pairs browsers on this machine; only a device elsewhere goes.
            || (!remote_allowed
                && session.subject == INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT
                && session
                    .client
                    .get("ipAddress")
                    .and_then(Value::as_str)
                    .is_some_and(|address| !is_local_loopback_host(address)))
    });
    let mut disallowed_links = pairing_links
        .list_active()
        .await
        .map_err(MakeEnvironmentAuthError::PairingLinks)?;
    disallowed_links.retain(|link| {
        is_disallowed(&link.subject)
            // Approval codes let an agent elsewhere sign in, as plain codes do.
            || (!remote_allowed && link.subject.starts_with(MCP_APPROVAL_SUBJECT_PREFIX))
    });
    for session in &disallowed_sessions {
        sessions
            .revoke(&session.session_id)
            .await
            .map_err(MakeEnvironmentAuthError::Sessions)?;
    }
    for link in &disallowed_links {
        pairing_links
            .revoke(&link.id)
            .await
            .map_err(MakeEnvironmentAuthError::PairingLinks)?;
    }
    if !disallowed_sessions.is_empty() || !disallowed_links.is_empty() {
        tracing::info!(
            sessions = disallowed_sessions.len(),
            pairing_links = disallowed_links.len(),
            "Revoked clients the managed policy does not allow."
        );
    }
    Ok(())
}

/// The `ServerConfig` fields the service and its stores read, and the server's environment id.
#[derive(Debug, Clone, Default)]
pub struct EnvironmentAuthLayerConfig {
    pub mode: String,
    pub host: Option<String>,
    pub port: u16,
    pub state_dir: String,
    pub environment_id: String,
    pub dev_url: Option<String>,
    pub dev_auth_token: Option<Redacted>,
    pub dev_allowed_origins: Vec<String>,
    pub desktop_bootstrap_token: Option<Redacted>,
    pub desktop_bootstrap_secret: Option<Redacted>,
}

/// `layer`: the service on stores of its own, over one database and secret store.
pub async fn layer(
    connection: Arc<Mutex<Connection>>,
    config: EnvironmentAuthLayerConfig,
    secrets: Arc<ServerSecretStore>,
    managed_policy: PolicyDocument,
) -> Result<EnvironmentAuth, MakeEnvironmentAuthError> {
    let policy = environment_auth_policy::make(&AuthPolicyConfig {
        mode: &config.mode,
        host: config.host.as_deref(),
        port: config.port,
        state_dir: &config.state_dir,
        environment_id: &config.environment_id,
        development: config.dev_url.is_some(),
    });
    let secret = |value: &Option<Redacted>| value.as_ref().map(|value| value.value().to_owned());
    let pairing_deps = PairingGrantStoreDeps::new(
        Arc::clone(&connection),
        PairingGrantStoreConfig {
            desktop_bootstrap_token: secret(&config.desktop_bootstrap_token),
            desktop_bootstrap_secret: secret(&config.desktop_bootstrap_secret),
            dev_url: config.dev_url.clone(),
        },
    );
    let now = Arc::clone(&pairing_deps.now);
    let session_config = SessionStoreConfig {
        mode: config.mode.clone(),
        port: config.port,
        host: config.host,
        state_dir: config.state_dir,
        dev_url: config.dev_url.clone(),
        dev_auth_token: secret(&config.dev_auth_token),
        environment_id: config.environment_id,
    };
    let session_secrets = Arc::clone(&secrets);
    let (pairing_links, sessions) = tokio::task::spawn_blocking(move || {
        let pairing_links = stored_bootstrap_grant::make(pairing_deps)
            .map_err(MakeEnvironmentAuthError::PairingGrantStore)?;
        let sessions = session_store::layer(connection, session_config, &session_secrets)
            .map_err(MakeEnvironmentAuthError::SessionStore)?;
        Ok((pairing_links, sessions))
    })
    .await
    .map_err(|error| MakeEnvironmentAuthError::Interrupted(error.to_string()))??;
    make(EnvironmentAuthDeps {
        config: EnvironmentAuthConfig {
            mode: config.mode,
            dev_url: config.dev_url,
            dev_auth_token: config.dev_auth_token,
            dev_allowed_origins: config.dev_allowed_origins,
        },
        policy,
        managed_policy,
        pairing_links: Arc::new(pairing_links),
        sessions,
        secrets,
        now,
    })
    .await
}
