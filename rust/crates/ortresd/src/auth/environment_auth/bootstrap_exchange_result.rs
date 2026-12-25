#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuth.ts` lines 678–1135 (part 3): choosing and
//! checking a request's credential, the lock that orders trust changes, and spending a bootstrap
//! credential for a browser session.

use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as Atomic};

use ortres_shared::oauth_scope::encode_oauth_scope;
use reqwest::Url;
use serde_json::Value;
use tokio::sync::OwnedMutexGuard;

use super::{
    AUTH_ACCESS_TOKEN_TYPE, AUTH_ACCESS_WRITE_SCOPE, AuthAccessTokenResult,
    AuthBrowserSessionResult, AuthSessionState, AuthenticateError, AuthenticatedSession,
    BootstrapExchangeError, BootstrapExchangeResult, CredentialCheckError, DAY, EnvironmentAuth,
    MCP_CLIENT_SUBJECT, RENEWABLE_ACCESS_TOKEN_TTL, RENEWABLE_SESSION_WINDOW,
    ServerAuthConnectApprovalPendingError, ServerAuthCredentialError, ServerAuthErrorCause,
    ServerAuthInternalError, ServerAuthInvalidCredentialError, ServerAuthInvalidRequestError,
    auth_scope_response,
};
use crate::auth::pairing_grant_store::{
    BootstrapCredentialError, BootstrapCredentialInvalidError, ConsumeInput,
    ServerAuthBootstrapMethod,
};
use crate::auth::session_store::{
    AuthClientSession, IssueSessionInput, IssuedSession, RenewSessionError, RenewSessionInput,
    SessionCredentialError, VerifiedSession,
};
use crate::auth_dpop::{RequestDpopProofInput, verify_request_dpop_proof};
use crate::auth_utils::js_trim;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::project::project_favicon_resolver::safe_decode_uri_component;

const AUTHORIZATION_PREFIX: &str = "Bearer ";
const DPOP_AUTHORIZATION_PREFIX: &str = "DPoP ";

/// Sessions that can manage access first, then connected ones, then the newest.
pub(super) fn by_session_priority(left: &AuthClientSession, right: &AuthClientSession) -> Ordering {
    let can_manage = |session: &AuthClientSession| {
        session
            .scopes
            .iter()
            .any(|scope| scope == AUTH_ACCESS_WRITE_SCOPE)
    };
    can_manage(right)
        .cmp(&can_manage(left))
        .then_with(|| right.connected.cmp(&left.connected))
        .then_with(|| right.issued_at_ms.cmp(&left.issued_at_ms))
}

fn to_bootstrap_exchange_error(cause: BootstrapCredentialError) -> CredentialCheckError {
    if matches!(cause, BootstrapCredentialError::Internal(_)) {
        return ServerAuthInternalError::ServerAuthBootstrapCredentialValidationError {
            cause: cause.into(),
        }
        .into();
    }
    ServerAuthInvalidCredentialError::cause(cause).into()
}

pub(super) fn reject_mcp_client_audience(
    subject: &str,
) -> Result<(), ServerAuthInvalidCredentialError> {
    if subject != MCP_CLIENT_SUBJECT {
        return Ok(());
    }
    tracing::warn!("Rejected an MCP client session outside /mcp.");
    Err(ServerAuthInvalidCredentialError::diagnostic(
        "MCP client sessions are only accepted by the MCP endpoint.",
    ))
}

pub(super) fn to_session_verification_error(cause: SessionCredentialError) -> CredentialCheckError {
    match cause {
        SessionCredentialError::Invalid(_) => ServerAuthInvalidCredentialError::cause(cause).into(),
        SessionCredentialError::Internal(_) => {
            ServerAuthInternalError::ServerAuthSessionCredentialValidationError {
                cause: cause.into(),
            }
            .into()
        }
    }
}

pub(super) fn request_header<'a>(request: &'a Value, name: &str) -> Option<&'a str> {
    request.get("headers")?.get(name)?.as_str()
}

/// `request.cookies[name]`, as Effect's `Cookies.parseHeader` reads it: the first cookie of that
/// name, unquoted, and decoded when its escapes are well formed.
pub(super) fn request_cookie(request: &Value, name: &str) -> Option<String> {
    request_header(request, "cookie")?
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| js_trim(key) == name)
        .map(|(_, value)| {
            let value = js_trim(value);
            let value = match value.strip_prefix('"') {
                Some(quoted) => {
                    let mut quoted = quoted.chars();
                    quoted.next_back();
                    js_trim(quoted.as_str())
                }
                None => value,
            };
            safe_decode_uri_component(value)
        })
}

fn authorization_token<'a>(request: &'a Value, scheme_prefix: &str) -> Option<&'a str> {
    let (scheme, token) =
        request_header(request, "authorization")?.split_at_checked(scheme_prefix.len())?;
    if !scheme.eq_ignore_ascii_case(scheme_prefix) {
        return None;
    }
    Some(js_trim(token)).filter(|token| !token.is_empty())
}

pub fn parse_bearer_token(request: &Value) -> Option<&str> {
    authorization_token(request, AUTHORIZATION_PREFIX)
}

fn parse_dpop_token(request: &Value) -> Option<&str> {
    authorization_token(request, DPOP_AUTHORIZATION_PREFIX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestCredentialSource {
    Cookie,
    Bearer,
    Dpop,
    LegacyCookie,
    DevCookie,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestCredential {
    pub token: Redacted,
    pub source: RequestCredentialSource,
}

pub fn select_request_credential(
    request: &Value,
    cookie_name: &str,
    legacy_cookie_name: Option<&str>,
) -> Option<RequestCredential> {
    use RequestCredentialSource as Source;
    let (token, source) = if let Some(token) =
        request_cookie(request, cookie_name).filter(|token| !token.is_empty())
    {
        (token, Source::Cookie)
    } else if let Some(token) = parse_bearer_token(request) {
        (token.to_owned(), Source::Bearer)
    } else if let Some(token) = parse_dpop_token(request) {
        (token.to_owned(), Source::Dpop)
    } else {
        let name = legacy_cookie_name.filter(|name| !name.is_empty())?;
        (request_cookie(request, name)?, Source::LegacyCookie)
    };
    Some(RequestCredential {
        token: Redacted::make(token),
        source,
    })
}

pub fn is_browser_cookie_credential(source: RequestCredentialSource) -> bool {
    matches!(
        source,
        RequestCredentialSource::Cookie
            | RequestCredentialSource::LegacyCookie
            | RequestCredentialSource::DevCookie
    )
}

fn first_header_value(value: Option<&str>) -> Option<String> {
    let first = js_trim(value?.split(',').next()?).to_lowercase();
    (!first.is_empty()).then_some(first)
}

/// `new URL(origin).host`, lowercase.
fn origin_host(origin: &str) -> Option<String> {
    let url = Url::parse(origin).ok()?;
    let host = url.host_str()?.to_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

/// Missing Origin allows same-origin reads and non-browser clients; otherwise require same-origin
/// Sec-Fetch-Site, this server's host (including X-Forwarded-Host), or a trusted app origin.
fn is_browser_origin_allowed(
    request: &Value,
    trusted_origins: &std::collections::HashSet<String>,
) -> bool {
    let Some(origin) = request_header(request, "origin") else {
        return true;
    };
    if request_header(request, "sec-fetch-site") == Some("same-origin")
        || trusted_origins.contains(origin)
    {
        return true;
    }
    let Some(origin_host) = origin_host(origin) else {
        return false;
    };
    ["host", "x-forwarded-host"].into_iter().any(|name| {
        first_header_value(request_header(request, name)).as_ref() == Some(&origin_host)
    })
}

/// `{ ...metadata, ...(label ? { label } : {}) }`.
pub(super) fn with_label(mut metadata: Value, label: Option<&str>) -> Value {
    if let (Value::Object(fields), Some(label)) =
        (&mut metadata, label.filter(|label| !label.is_empty()))
    {
        fields.insert("label".to_owned(), Value::String(label.to_owned()));
    }
    metadata
}

/// One turn under `connectTrustLock`.
///
/// Node cannot be interrupted inside a query, so there a caller that goes away gives up the lock
/// between two steps. Here a store call runs on after its caller is dropped, so each step keeps
/// the turn until its write is done.
pub(super) struct TrustTurn {
    /// Set on a "revoke all others" turn, which is counted when it ends, however it ends.
    counted_in: Option<Arc<AtomicU64>>,
    _lock: OwnedMutexGuard<()>,
}

impl Drop for TrustTurn {
    fn drop(&mut self) {
        if let Some(count) = &self.counted_in {
            count.fetch_add(1, Atomic::SeqCst);
        }
    }
}

impl TrustTurn {
    pub(super) async fn step<T: Send + 'static>(
        self: &Arc<Self>,
        store_call: impl Future<Output = T> + Send + 'static,
    ) -> T {
        let turn = Arc::clone(self);
        let step = tokio::spawn(async move {
            let result = store_call.await;
            drop(turn);
            result
        });
        match step.await {
            Ok(result) => result,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // The runtime is shutting down, and drops this caller too.
                Err(_) => std::future::pending().await,
            },
        }
    }
}

/// Runs a store call as a step of `turn`, or on its own outside one.
async fn step<T: Send + 'static>(
    turn: Option<&Arc<TrustTurn>>,
    store_call: impl Future<Output = T> + Send + 'static,
) -> T {
    match turn {
        Some(turn) => turn.step(store_call).await,
        None => store_call.await,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResolvedGrantMethod {
    Bootstrap(ServerAuthBootstrapMethod),
    ReusableDevToken,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedBootstrapGrant {
    pub(super) method: ResolvedGrantMethod,
    pub(super) scopes: Vec<String>,
    pub(super) subject: String,
    pub(super) label: Option<String>,
}

pub(super) fn authenticated(session: VerifiedSession) -> AuthenticatedSession {
    AuthenticatedSession {
        session_id: session.session_id,
        subject: session.subject,
        method: session.method,
        scopes: session.scopes,
        proof_key_thumbprint: session
            .proof_key_thumbprint
            .filter(|thumbprint| !thumbprint.is_empty()),
        expires_at_ms: session.expires_at_ms,
    }
}

impl EnvironmentAuth {
    async fn authenticate_token(
        &self,
        token: &str,
    ) -> Result<AuthenticatedSession, CredentialCheckError> {
        let session = self.inner.sessions.verify(token).await.map_err(|cause| {
            if let SessionCredentialError::Invalid(reason) = &cause {
                tracing::warn!(%reason, "Rejected authenticated session credential.");
            }
            to_session_verification_error(cause)
        })?;
        reject_mcp_client_audience(&session.subject)?;
        Ok(authenticated(session))
    }

    fn resolve_request_credential(&self, request: &Value) -> Option<RequestCredential> {
        let sessions = &self.inner.sessions;
        select_request_credential(
            request,
            sessions.cookie_name(),
            sessions.legacy_cookie_name(),
        )
        .or_else(|| {
            let dev_auth = self.inner.dev_auth.as_ref()?;
            if request
                .get("headers")
                .is_some_and(|headers| headers.get("authorization").is_some())
            {
                return None;
            }
            Some(RequestCredential {
                token: Redacted::make(request_cookie(request, &dev_auth.cookie_name)?),
                source: RequestCredentialSource::DevCookie,
            })
        })
    }

    pub(super) async fn authenticate_request(
        &self,
        request: &Value,
    ) -> Result<AuthenticatedSession, AuthenticateError> {
        let dpop_token = parse_dpop_token(request);
        let credential = self
            .resolve_request_credential(request)
            .filter(|credential| !credential.token.value().is_empty())
            .ok_or(ServerAuthCredentialError::ServerAuthMissingCredentialError)?;
        if is_browser_cookie_credential(credential.source)
            && !is_browser_origin_allowed(request, &self.inner.trusted_browser_origins)
        {
            return Err(ServerAuthInvalidCredentialError::diagnostic(
                "Browser sessions are only accepted from the app's own origin.",
            )
            .into());
        }
        let session = self.authenticate_token(credential.token.value()).await?;
        let refused = |diagnostic: &str| {
            AuthenticateError::from(ServerAuthInvalidCredentialError {
                dpop_failure_reason: Some("invalid_proof"),
                ..ServerAuthInvalidCredentialError::diagnostic(diagnostic)
            })
        };
        match (&session.proof_key_thumbprint, dpop_token) {
            (Some(thumbprint), Some(token)) if token == credential.token.value() => {
                self.verify_request_proof(request, None, thumbprint, token)
                    .await?;
                Ok(session)
            }
            (Some(_), _) => Err(refused(
                "DPoP-bound access token requires DPoP authorization.",
            )),
            (None, Some(_)) => Err(refused(
                "DPoP authorization requires a proof-bound access token.",
            )),
            (None, None) => Ok(session),
        }
    }

    pub(super) async fn verify_request_proof(
        &self,
        request: &Value,
        proof: Option<&str>,
        expected_thumbprint: &str,
        expected_access_token: &str,
    ) -> Result<(), CredentialCheckError> {
        verify_request_dpop_proof(
            &RequestDpopProofInput {
                request,
                proof,
                expected_thumbprint: Some(expected_thumbprint),
                expected_access_token: Some(expected_access_token),
            },
            &self.inner.secrets,
            self.now_ms(),
        )
        .await
        .map(|_| ())
    }

    pub async fn get_session_state(
        &self,
        request: &Value,
    ) -> Result<AuthSessionState, ServerAuthInternalError> {
        let auth = self.get_descriptor().clone();
        match self.authenticate_request(request).await {
            Ok(session) => Ok(AuthSessionState {
                authenticated: true,
                auth,
                scope_response: Some(auth_scope_response(session.scopes)),
                session_method: Some(session.method),
                expires_at_ms: Some(session.expires_at_ms),
            }),
            Err(AuthenticateError::Credential(_)) => Ok(AuthSessionState {
                authenticated: false,
                auth,
                scope_response: None,
                session_method: None,
                expires_at_ms: None,
            }),
            Err(AuthenticateError::Internal(error)) => Err(error),
        }
    }

    pub(super) async fn trust_turn(&self) -> Arc<TrustTurn> {
        Arc::new(TrustTurn {
            counted_in: None,
            _lock: Arc::clone(&self.inner.connect_trust_lock)
                .lock_owned()
                .await,
        })
    }

    /// A turn that `other_session_revocation_count` counts when it ends.
    pub(super) async fn counted_trust_turn(&self) -> Arc<TrustTurn> {
        let lock = Arc::clone(&self.inner.connect_trust_lock)
            .lock_owned()
            .await;
        Arc::new(TrustTurn {
            counted_in: Some(Arc::clone(&self.inner.other_session_revocations)),
            _lock: lock,
        })
    }

    /// Issues a session as a step of `turn`, or on its own.
    pub(super) async fn issue_in(
        &self,
        turn: Option<&Arc<TrustTurn>>,
        input: IssueSessionInput,
        failed: fn(ServerAuthErrorCause) -> ServerAuthInternalError,
    ) -> Result<IssuedSession, ServerAuthInternalError> {
        let sessions = self.inner.sessions.clone();
        step(turn, async move { sessions.issue(input).await })
            .await
            .map_err(|cause| failed(cause.into()))
    }

    pub(super) async fn issue_unless_others_revoked_since(
        &self,
        since: u64,
        input: IssueSessionInput,
        failed: fn(ServerAuthErrorCause) -> ServerAuthInternalError,
    ) -> Result<IssuedSession, CredentialCheckError> {
        let turn = self.trust_turn().await;
        if self.other_session_revocation_count() != since {
            return Err(ServerAuthInvalidCredentialError::diagnostic(
                "All other sessions were revoked before this one was issued.",
            )
            .into());
        }
        Ok(self.issue_in(Some(&turn), input, failed).await?)
    }

    pub async fn create_browser_session(
        &self,
        credential: &str,
        request_metadata: Value,
        previous_session_token: Option<&str>,
    ) -> Result<BootstrapExchangeResult, CredentialCheckError> {
        let sessions = &self.inner.sessions;
        if let Some(dev_auth) = &self.inner.dev_auth
            && dev_auth.matches(credential)
        {
            let session = sessions
                .verify(credential)
                .await
                .map_err(to_session_verification_error)?;
            let thirty_days = i64::try_from((DAY * 30).as_millis()).unwrap_or(i64::MAX);
            return Ok(BootstrapExchangeResult {
                response: AuthBrowserSessionResult {
                    authenticated: true,
                    scope_response: auth_scope_response(session.scopes),
                    session_method: session.method,
                    expires_at_ms: self.now_ms().saturating_add(thirty_days),
                },
                session_token: Redacted::make(credential.to_owned()),
                cookie_name: Some(dev_auth.cookie_name.clone()),
                expire_normal_cookie: true,
            });
        }
        let revocations_at_start = self.other_session_revocation_count();
        let previous_session = match previous_session_token {
            None => None,
            Some(token) => match sessions.verify(token).await {
                Ok(session) => Some(session),
                Err(SessionCredentialError::Invalid(_)) => None,
                Err(cause) => return Err(to_session_verification_error(cause)),
            },
        };
        let grant = self
            .inner
            .pairing_links
            .consume(credential, ConsumeInput::default())
            .await
            .map_err(to_bootstrap_exchange_error)?;
        let session = self
            .issue_unless_others_revoked_since(
                revocations_at_start,
                IssueSessionInput {
                    method: Some("browser-session-cookie".to_owned()),
                    subject: Some(grant.subject),
                    scopes: Some(grant.scopes),
                    replace_session_id: previous_session
                        .filter(|session| session.method == "browser-session-cookie")
                        .map(|session| session.session_id),
                    client: Some(with_label(request_metadata, grant.label.as_deref())),
                    ..IssueSessionInput::default()
                },
                |cause| ServerAuthInternalError::ServerAuthAuthenticatedSessionIssueError { cause },
            )
            .await?;
        Ok(BootstrapExchangeResult {
            response: AuthBrowserSessionResult {
                authenticated: true,
                scope_response: auth_scope_response(session.scopes),
                session_method: session.method,
                expires_at_ms: session.expires_at_ms,
            },
            session_token: Redacted::make(session.token),
            cookie_name: None,
            expire_normal_cookie: false,
        })
    }

    /// Spends `credential`. `request_metadata` is shown to approvers when the credential waits on
    /// Ortres Connect device approval.
    pub(super) async fn resolve_bootstrap_grant(
        &self,
        turn: Option<&Arc<TrustTurn>>,
        credential: &str,
        input: ConsumeInput,
        request_metadata: Option<&Value>,
    ) -> Result<ResolvedBootstrapGrant, BootstrapExchangeError> {
        let not_granted = ServerAuthInvalidRequestError::ServerAuthScopeNotGrantedError;
        if let Some(dev_auth) = &self.inner.dev_auth
            && dev_auth.matches(credential)
        {
            let session = self
                .inner
                .sessions
                .verify(credential)
                .await
                .map_err(to_session_verification_error)?;
            if input.required_scopes.is_some_and(|required| {
                required.iter().any(|scope| !session.scopes.contains(scope))
            }) {
                return Err(not_granted.into());
            }
            return Ok(ResolvedBootstrapGrant {
                method: ResolvedGrantMethod::ReusableDevToken,
                scopes: session.scopes,
                subject: "reusable-dev-token-child".to_owned(),
                label: None,
            });
        }
        let pairing_links = Arc::clone(&self.inner.pairing_links);
        let owned_credential = credential.to_owned();
        let consumed = step(turn, async move {
            pairing_links.consume(&owned_credential, input).await
        })
        .await;
        match consumed {
            Ok(grant) => Ok(ResolvedBootstrapGrant {
                method: ResolvedGrantMethod::Bootstrap(grant.method),
                scopes: grant.scopes,
                subject: grant.subject,
                label: grant.label,
            }),
            Err(BootstrapCredentialError::Invalid(
                BootstrapCredentialInvalidError::BootstrapCredentialConnectApprovalPendingError {
                    pairing_link_id,
                },
            )) => {
                if let Some(client) = request_metadata.cloned() {
                    let pairing_links = Arc::clone(&self.inner.pairing_links);
                    step(turn, async move {
                        pairing_links
                            .record_connect_request_client(&pairing_link_id, client)
                            .await
                    })
                    .await
                    .map_err(connect_devices_error)?;
                }
                Err(ServerAuthConnectApprovalPendingError.into())
            }
            Err(BootstrapCredentialError::BootstrapCredentialScopeNotGrantedError) => {
                Err(not_granted.into())
            }
            Err(cause) => Err(to_bootstrap_exchange_error(cause).into()),
        }
    }

    pub(super) fn to_access_token_result(
        &self,
        session: IssuedSession,
    ) -> Result<AuthAccessTokenResult, ServerAuthInternalError> {
        let is_bound = session
            .proof_key_thumbprint
            .is_some_and(|thumbprint| !thumbprint.is_empty());
        // Scopes that do not encode are a defect in Node: the request fails, naming none of them.
        let scope = encode_oauth_scope(&session.scopes).map_err(|error| {
            ServerAuthInternalError::ServerAuthAuthenticatedAccessTokenIssueError {
                cause: ServerAuthErrorCause::Defect(error.to_string()),
            }
        })?;
        Ok(AuthAccessTokenResult {
            access_token: Redacted::make(session.token),
            issued_token_type: AUTH_ACCESS_TOKEN_TYPE,
            token_type: if is_bound { "DPoP" } else { "Bearer" },
            expires_in: session
                .expires_at_ms
                .saturating_sub(self.now_ms())
                .div_euclid(1_000)
                .max(0),
            scope,
        })
    }

    /// Renews the session `access_token` belongs to. `consume_proof` spends the caller's DPoP
    /// proof, and runs only for a token that can be renewed.
    pub async fn renew_access_token(
        &self,
        access_token: &str,
        proof_key_thumbprint: &str,
        consume_proof: impl Future<Output = Result<(), CredentialCheckError>>,
    ) -> Result<AuthAccessTokenResult, CredentialCheckError> {
        let session = self
            .inner
            .sessions
            .renew(
                access_token,
                RenewSessionInput {
                    proof_key_thumbprint: proof_key_thumbprint.to_owned(),
                    ttl: RENEWABLE_ACCESS_TOKEN_TTL,
                    renewal_window: RENEWABLE_SESSION_WINDOW,
                    consume_proof,
                },
            )
            .await
            .map_err(|error| match error {
                RenewSessionError::Credential(cause) => to_session_verification_error(cause),
                RenewSessionError::ConsumeProof(error) => error,
            })?;
        Ok(self.to_access_token_result(session)?)
    }
}

pub(super) fn connect_devices_error(
    cause: impl Into<ServerAuthErrorCause>,
) -> ServerAuthInternalError {
    ServerAuthInternalError::ServerAuthConnectDevicesError {
        cause: cause.into(),
    }
}
