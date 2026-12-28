#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuth.ts` lines 1136–1631 (part 4): exchanging a
//! bootstrap credential for an access token, pairing links, Ortres Connect devices, sessions, and
//! the tickets of WebSocket upgrades.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use serde_json::{Value, json};

use super::bootstrap_exchange_result::{
    ResolvedGrantMethod, authenticated, by_session_priority, connect_devices_error,
    reject_mcp_client_audience, request_header, to_session_verification_error, with_label,
};
use super::{
    AuthAccessTokenResult, AuthPairingCredentialResult, AuthWebSocketTicketResult,
    AuthenticateError, AuthenticatedSession, BootstrapExchangeError, CLOUD_CONNECT_SUBJECT,
    ConnectCredential, CreatePairingLinkError, DEFAULT_SESSION_SUBJECT, EnvironmentAuth,
    INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT, IssueBearerSessionInput,
    IssuePairingCredentialInput, IssuedBearerSession, IssuedPairingLink, PAIRING_LINK_SUBJECT,
    RENEWABLE_ACCESS_TOKEN_TTL, RENEWABLE_SESSION_WINDOW, RevokeClientSessionError,
    ServerAuthErrorCause, ServerAuthForbiddenOperationError, ServerAuthInternalError,
    ServerAuthInvalidCredentialError, ServerAuthInvalidRequestError, WithPermissions,
    auth_scope_response, mcp_client_scopes,
};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::{
    administrative_client_scopes, standard_client_scopes,
};
use crate::auth::pairing_grant_store::{
    AuthConnectDevice, AuthPairingLink, ConsumeInput, IssueOneTimeTokenInput,
    ServerAuthBootstrapMethod,
};
use crate::auth::session_store::{
    AuthClientSession, AuthWebSocketTicketUse, IssueSessionInput, IssueWebSocketTokenInput,
    SessionCredentialError,
};
use crate::auth_utils::js_trim;
use crate::forge::source_control_github::server_git_hub_credentials::Redacted;
use crate::policy::managed_limits::{allows_remote_clients, refuse_remote_clients};
use crate::request_url::request_url;
use ortres_store::auth_pairing_links::{
    MCP_APPROVAL_SUBJECT_PREFIX, PEER_LINK_PAIRING_SUBJECT_PREFIX,
};

const MINUTE: Duration = Duration::from_secs(60);

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn normalize_verification_code(code: &str) -> String {
    code.to_uppercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// The links `listPairingLinks` shows, newest first. `exclude_subjects` defaults to the
/// startup link's.
pub(crate) fn listed_pairing_links(
    links: Vec<AuthPairingLink>,
    exclude_subjects: Option<&[String]>,
) -> Vec<WithPermissions<AuthPairingLink>> {
    let is_excluded = |subject: &str| match exclude_subjects {
        Some(excluded) => excluded.iter().any(|excluded| excluded == subject),
        None => subject == INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT,
    };
    let mut listed: Vec<_> = links
        .into_iter()
        .filter(|link| {
            !is_excluded(&link.subject) && !link.subject.starts_with(MCP_APPROVAL_SUBJECT_PREFIX)
        })
        .map(|mut link| {
            let response = auth_scope_response(std::mem::take(&mut link.scopes));
            link.scopes = response.scopes;
            WithPermissions {
                listed: link,
                permissions: response.permissions,
            }
        })
        .collect();
    // ISO strings of one format, so they sort as the times they name.
    listed.sort_by(|left, right| right.listed.created_at.cmp(&left.listed.created_at));
    listed
}

/// Sessions as `listClientSessions` shows them to the caller.
pub(crate) fn marked_client_sessions(
    sessions: Vec<AuthClientSession>,
    current_session_id: &str,
) -> Vec<WithPermissions<AuthClientSession>> {
    sessions
        .into_iter()
        .map(|mut session| {
            let response = auth_scope_response(std::mem::take(&mut session.scopes));
            session.scopes = response.scopes;
            session.current = session.session_id == current_session_id;
            WithPermissions {
                listed: session,
                permissions: response.permissions,
            }
        })
        .collect()
}

fn to_pairing_credential(issued: IssuedPairingLink) -> AuthPairingCredentialResult {
    AuthPairingCredentialResult {
        id: issued.id,
        credential: issued.credential,
        label: issued.label,
        expires_at_ms: issued.expires_at_ms,
        purpose: None,
        access: None,
    }
}

fn session_revocation_error(cause: impl Into<ServerAuthErrorCause>) -> ServerAuthInternalError {
    ServerAuthInternalError::ServerAuthSessionRevocationError {
        cause: cause.into(),
    }
}

fn pairing_link_creation_error(cause: impl Into<ServerAuthErrorCause>) -> ServerAuthInternalError {
    ServerAuthInternalError::ServerAuthPairingLinkCreationError {
        cause: cause.into(),
    }
}

/// `baseUrl` at `/pair`, with the credential in the fragment, which browsers never send.
fn startup_pairing_url(base_url: &str, credential: &str) -> Result<String, String> {
    let mut url = Url::parse(base_url).map_err(|error| error.to_string())?;
    url.set_path("/pair");
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(name, _)| name != "token")
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    url.query_pairs_mut()
        .clear()
        .append_pair("token", credential);
    let fragment = url.query().map(str::to_owned);
    url.set_query(None);
    if !kept.is_empty() {
        url.query_pairs_mut().extend_pairs(kept);
    }
    url.set_fragment(fragment.as_deref());
    Ok(url.into())
}

impl EnvironmentAuth {
    /// Spends `credential` for a session token. Without `requested_scopes` the session has the
    /// scopes the credential grants; with them, those of them it grants, and never more.
    ///
    /// `proof_key_thumbprint` binds the session to the caller's DPoP key.
    pub async fn exchange_bootstrap_credential_for_access_token(
        &self,
        credential: &str,
        requested_scopes: Option<&[String]>,
        request_metadata: Value,
        proof_key_thumbprint: Option<&str>,
    ) -> Result<AuthAccessTokenResult, BootstrapExchangeError> {
        let proof_key = proof_key_thumbprint.filter(|thumbprint| !thumbprint.is_empty());
        let revocations_at_start = self.other_session_revocation_count();
        // A proof-key exchange holds the lock from before it spends its credential.
        let turn = match proof_key {
            Some(_) => Some(self.trust_turn().await),
            None => None,
        };
        let grant = self
            .resolve_bootstrap_grant(
                turn.as_ref(),
                credential,
                ConsumeInput {
                    proof_key_thumbprint: proof_key_thumbprint.map(str::to_owned),
                    requested_scopes: requested_scopes.map(<[String]>::to_vec),
                    ..ConsumeInput::default()
                },
                Some(&request_metadata),
            )
            .await?;
        // Every Ortres Connect key that gets in is remembered, so turning approval on later keeps
        // the devices already in use and lists them for review.
        if grant.subject == CLOUD_CONNECT_SUBJECT
            && let (Some(turn), Some(proof_key)) = (&turn, proof_key)
        {
            let pairing_links = Arc::clone(&self.inner.pairing_links);
            let proof_key = proof_key.to_owned();
            let client = request_metadata.clone();
            turn.step(async move { pairing_links.trust_connect_device(&proof_key, client).await })
                .await
                .map_err(connect_devices_error)?;
        }
        let granted_scopes = match requested_scopes {
            None => grant.scopes,
            Some(requested) => {
                let mut granted: Vec<String> = Vec::new();
                for scope in requested {
                    if grant.scopes.contains(scope) && !granted.contains(scope) {
                        granted.push(scope.clone());
                    }
                }
                granted
            }
        };
        if granted_scopes.is_empty() {
            return Err(ServerAuthInvalidRequestError::ServerAuthScopeNotGrantedError.into());
        }
        // Only plain pairing links renew. Ortres Connect, CLI, desktop and peer sessions keep their
        // own lifetimes, so unlinking Connect or rotating a credential still cuts off.
        let is_renewable = proof_key.is_some()
            && grant.method
                == ResolvedGrantMethod::Bootstrap(ServerAuthBootstrapMethod::OneTimeToken)
            && grant.subject == PAIRING_LINK_SUBJECT;
        let method = match proof_key {
            Some(_) => "dpop-access-token",
            None => "bearer-access-token",
        };
        let input = IssueSessionInput {
            method: Some(method.to_owned()),
            subject: Some(grant.subject),
            scopes: Some(granted_scopes),
            proof_key_thumbprint: proof_key.map(str::to_owned),
            ttl: proof_key.map(|_| RENEWABLE_ACCESS_TOKEN_TTL),
            renewal_window: is_renewable.then_some(RENEWABLE_SESSION_WINDOW),
            replace_active_for_subject_and_method: grant.method
                == ResolvedGrantMethod::Bootstrap(ServerAuthBootstrapMethod::DesktopBootstrap),
            client: Some(with_label(request_metadata, grant.label.as_deref())),
            ..IssueSessionInput::default()
        };
        let failed =
            |cause| ServerAuthInternalError::ServerAuthAuthenticatedAccessTokenIssueError { cause };
        let session = match &turn {
            Some(turn) => self.issue_in(Some(turn), input, failed).await?,
            None => {
                self.issue_unless_others_revoked_since(revocations_at_start, input, failed)
                    .await?
            }
        };
        Ok(self.to_access_token_result(session)?)
    }

    async fn issue_pairing_link(
        &self,
        input: IssueOneTimeTokenInput,
    ) -> Result<IssuedPairingLink, ServerAuthInternalError> {
        let created_at_ms = self.now_ms();
        let scopes = input.scopes.unwrap_or_else(standard_client_scopes);
        let subject = input
            .subject
            .unwrap_or_else(|| PAIRING_LINK_SUBJECT.to_owned());
        let issued = self
            .inner
            .pairing_links
            .issue_one_time_token(IssueOneTimeTokenInput {
                scopes: Some(scopes.clone()),
                subject: Some(subject.clone()),
                label: non_empty(input.label),
                proof_key_thumbprint: non_empty(input.proof_key_thumbprint),
                ..input
            })
            .await
            .map_err(pairing_link_creation_error)?;
        Ok(IssuedPairingLink {
            id: issued.id,
            credential: Redacted::make(issued.credential),
            scopes,
            subject,
            label: non_empty(issued.label),
            created_at_ms,
            expires_at_ms: issued.expires_at.as_millisecond(),
        })
    }

    /// Scopes default to the standard client's, and the subject to a plain pairing link's.
    pub async fn create_pairing_link(
        &self,
        input: IssueOneTimeTokenInput,
    ) -> Result<IssuedPairingLink, CreatePairingLinkError> {
        // The startup link is for a browser on this machine; every other link lets a device pair.
        if !input.is_startup && !allows_remote_clients(&self.inner.managed_policy) {
            return Err(refuse_remote_clients(
                &self.inner.managed_policy,
                Some("so this server cannot create pairing links".to_owned()),
            )
            .into());
        }
        Ok(self.issue_pairing_link(input).await?)
    }

    /// The active pairing links, newest first, without agents' approval codes. `exclude_subjects`
    /// defaults to the startup link's.
    pub async fn list_pairing_links(
        &self,
        exclude_subjects: Option<&[String]>,
    ) -> Result<Vec<WithPermissions<AuthPairingLink>>, ServerAuthInternalError> {
        let links = self
            .inner
            .pairing_links
            .list_active()
            .await
            .map_err(
                |cause| ServerAuthInternalError::ServerAuthPairingLinksListError {
                    cause: cause.into(),
                },
            )?;
        Ok(listed_pairing_links(links, exclude_subjects))
    }

    pub async fn revoke_pairing_link(&self, id: &str) -> Result<bool, ServerAuthInternalError> {
        self.inner.pairing_links.revoke(id).await.map_err(|cause| {
            ServerAuthInternalError::ServerAuthPairingLinkRevocationError {
                cause: cause.into(),
            }
        })
    }

    /// The one-time credential Ortres Connect hands a device. With approval required, an untrusted
    /// device key gets one that waits for approval, and keeps it across retries.
    pub async fn issue_connect_credential(
        &self,
        proof_key_thumbprint: &str,
        require_approval: bool,
    ) -> Result<ConnectCredential, CreatePairingLinkError> {
        let turn = self.trust_turn().await;
        let proof_key = proof_key_thumbprint.to_owned();
        let mut must_wait = false;
        if require_approval {
            let pairing_links = Arc::clone(&self.inner.pairing_links);
            let key = proof_key.clone();
            must_wait = !turn
                .step(async move { pairing_links.is_connect_device_trusted(&key).await })
                .await
                .map_err(connect_devices_error)?;
        }
        if must_wait {
            let pairing_links = Arc::clone(&self.inner.pairing_links);
            let key = proof_key.clone();
            let pending = turn
                .step(async move { pairing_links.find_pending_connect(&key).await })
                .await
                .map_err(connect_devices_error)?;
            if let Some(pending) = pending {
                return Ok(ConnectCredential {
                    credential: Redacted::make(pending.credential),
                    expires_at_ms: pending.expires_at.as_millisecond(),
                });
            }
        }
        let auth = self.clone();
        let issued = turn
            .step(async move {
                auth.create_pairing_link(IssueOneTimeTokenInput {
                    scopes: Some(standard_client_scopes()),
                    subject: Some(CLOUD_CONNECT_SUBJECT.to_owned()),
                    // Long enough for someone to notice the request and approve it.
                    ttl: Some(if must_wait { MINUTE * 10 } else { MINUTE * 2 }),
                    label: Some("Ortres Connect".to_owned()),
                    proof_key_thumbprint: Some(proof_key),
                    requires_connect_approval: must_wait,
                    ..IssueOneTimeTokenInput::default()
                })
                .await
            })
            .await?;
        Ok(ConnectCredential {
            credential: issued.credential,
            expires_at_ms: issued.expires_at_ms,
        })
    }

    pub async fn approve_connect_device(
        &self,
        pairing_link_id: &str,
    ) -> Result<bool, ServerAuthInternalError> {
        self.inner
            .pairing_links
            .approve_connect_request(pairing_link_id)
            .await
            .map_err(connect_devices_error)
    }

    /// Pairing link ids of waiting devices that show this code; more than one is ambiguous.
    pub async fn connect_requests_showing_code(
        &self,
        verification_code: &str,
    ) -> Result<Vec<String>, ServerAuthInternalError> {
        let wanted = normalize_verification_code(verification_code);
        let links = self
            .inner
            .pairing_links
            .list_active()
            .await
            .map_err(
                |cause| ServerAuthInternalError::ServerAuthPairingLinksListError {
                    cause: cause.into(),
                },
            )?;
        Ok(links
            .into_iter()
            .filter(|link| {
                link.connect_device_request.as_ref().is_some_and(|request| {
                    normalize_verification_code(&request.verification_code) == wanted
                })
            })
            .map(|link| link.id)
            .collect())
    }

    pub async fn list_connect_devices(
        &self,
    ) -> Result<Vec<AuthConnectDevice>, ServerAuthInternalError> {
        self.inner
            .pairing_links
            .list_connect_devices()
            .await
            .map_err(connect_devices_error)
    }

    /// Stops trusting a device key and ends the sessions it holds.
    pub async fn revoke_connect_device(
        &self,
        proof_key_thumbprint: &str,
    ) -> Result<bool, ServerAuthInternalError> {
        let turn = self.trust_turn().await;
        let pairing_links = Arc::clone(&self.inner.pairing_links);
        let key = proof_key_thumbprint.to_owned();
        let was_removed = turn
            .step(async move { pairing_links.revoke_connect_device(&key).await })
            .await
            .map_err(connect_devices_error)?;
        let sessions = self.inner.sessions.clone();
        let key = proof_key_thumbprint.to_owned();
        let revoked_sessions = turn
            .step(async move { sessions.revoke_by_proof_key(&key).await })
            .await
            .map_err(session_revocation_error)?;
        Ok(was_removed || revoked_sessions > 0)
    }

    /// Trusted devices that show this code; more than one is ambiguous.
    pub async fn connect_devices_showing_code(
        &self,
        verification_code: &str,
    ) -> Result<Vec<AuthConnectDevice>, ServerAuthInternalError> {
        let wanted = normalize_verification_code(verification_code);
        let mut devices = self.list_connect_devices().await?;
        devices.retain(|device| normalize_verification_code(&device.verification_code) == wanted);
        Ok(devices)
    }

    pub async fn issue_session(
        &self,
        input: IssueBearerSessionInput,
    ) -> Result<IssuedBearerSession, ServerAuthInternalError> {
        let subject = input
            .subject
            .unwrap_or_else(|| DEFAULT_SESSION_SUBJECT.to_owned());
        let issued = self
            .issue_in(
                None,
                IssueSessionInput {
                    subject: Some(subject.clone()),
                    method: Some("bearer-access-token".to_owned()),
                    scopes: Some(input.scopes.unwrap_or_else(standard_client_scopes)),
                    client: Some(with_label(
                        json!({ "deviceType": "bot" }),
                        input.label.as_deref(),
                    )),
                    ttl: input.ttl,
                    ..IssueSessionInput::default()
                },
                |cause| ServerAuthInternalError::ServerAuthSessionTokenIssueError { cause },
            )
            .await?;
        Ok(IssuedBearerSession {
            session_id: issued.session_id,
            token: Redacted::make(issued.token),
            method: "bearer-access-token".to_owned(),
            scopes: issued.scopes,
            subject,
            client: issued.client,
            expires_at_ms: issued.expires_at_ms,
        })
    }

    pub async fn list_sessions(&self) -> Result<Vec<AuthClientSession>, ServerAuthInternalError> {
        let mut sessions = self.inner.sessions.list_active().await.map_err(|cause| {
            ServerAuthInternalError::ServerAuthSessionsListError {
                cause: cause.into(),
            }
        })?;
        sessions.sort_by(by_session_priority);
        Ok(sessions)
    }

    pub async fn revoke_session(&self, session_id: &str) -> Result<bool, ServerAuthInternalError> {
        self.inner
            .sessions
            .revoke(session_id)
            .await
            .map_err(session_revocation_error)
    }

    pub async fn issue_pairing_credential(
        &self,
        input: IssuePairingCredentialInput,
    ) -> Result<AuthPairingCredentialResult, CreatePairingLinkError> {
        let peer_link_access = input.access.filter(|_| input.is_peer_link);
        let issued = self
            .create_pairing_link(IssueOneTimeTokenInput {
                scopes: Some(match input.access {
                    Some(access) => mcp_client_scopes(access),
                    None => input.scopes.unwrap_or_else(standard_client_scopes),
                }),
                subject: Some(match peer_link_access {
                    Some(access) => {
                        format!("{PEER_LINK_PAIRING_SUBJECT_PREFIX}{}", access.as_str())
                    }
                    None => PAIRING_LINK_SUBJECT.to_owned(),
                }),
                label: input.label,
                mcp_approval: input.access.filter(|_| !input.is_peer_link),
                ..IssueOneTimeTokenInput::default()
            })
            .await?;
        Ok(AuthPairingCredentialResult {
            access: input.access.map(|access| access.as_str()),
            purpose: peer_link_access.map(|_| "peer-link"),
            ..to_pairing_credential(issued)
        })
    }

    pub async fn issue_startup_pairing_credential(
        &self,
    ) -> Result<AuthPairingCredentialResult, ServerAuthInternalError> {
        if let Some(dev_auth) = &self.inner.dev_auth {
            match self.inner.sessions.verify(&dev_auth.credential).await {
                Ok(session) => {
                    return Ok(AuthPairingCredentialResult {
                        id: session.session_id,
                        credential: Redacted::make(dev_auth.credential.clone()),
                        label: Some("Reusable dev token".to_owned()),
                        expires_at_ms: session.expires_at_ms,
                        purpose: None,
                        access: None,
                    });
                }
                Err(SessionCredentialError::Invalid(_)) => {}
                Err(cause) => return Err(pairing_link_creation_error(cause)),
            }
        }
        // Unguarded: startup already refused auth policies the managed policy leaves out.
        let issued = self
            .issue_pairing_link(IssueOneTimeTokenInput {
                scopes: Some(administrative_client_scopes()),
                subject: Some(INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT.to_owned()),
                is_startup: true,
                ..IssueOneTimeTokenInput::default()
            })
            .await?;
        Ok(to_pairing_credential(issued))
    }

    /// Every active session, with the caller's own marked `current`.
    pub async fn list_client_sessions(
        &self,
        current_session_id: &str,
    ) -> Result<Vec<WithPermissions<AuthClientSession>>, ServerAuthInternalError> {
        let sessions = self.list_sessions().await?;
        Ok(marked_client_sessions(sessions, current_session_id))
    }

    async fn proof_key_of(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, ServerAuthInternalError> {
        self.inner
            .sessions
            .proof_key_thumbprint_of(session_id)
            .await
            .map_err(session_revocation_error)
    }

    /// Revokes a session; one bound to a device key takes the device's trust and sessions with it.
    pub async fn revoke_client(&self, session_id: &str) -> Result<bool, ServerAuthInternalError> {
        // An Ortres Connect device would otherwise mint itself a new session right away.
        match self.proof_key_of(session_id).await? {
            None => self.revoke_session(session_id).await,
            Some(proof_key) => self.revoke_connect_device(&proof_key).await,
        }
    }

    pub async fn revoke_client_session(
        &self,
        current_session_id: &str,
        target_session_id: &str,
    ) -> Result<bool, RevokeClientSessionError> {
        if current_session_id == target_session_id {
            return Err(ServerAuthForbiddenOperationError.into());
        }
        // Revoking the caller's own device would cut off the caller too.
        let is_own_device = match self.proof_key_of(target_session_id).await? {
            None => false,
            Some(target) => self.proof_key_of(current_session_id).await?.as_ref() == Some(&target),
        };
        Ok(if is_own_device {
            self.revoke_session(target_session_id).await?
        } else {
            self.revoke_client(target_session_id).await?
        })
    }

    /// "Revoke all others": every other session, unspent link and trusted device. Returns how many
    /// sessions it ended.
    pub async fn revoke_other_client_sessions(
        &self,
        current_session_id: &str,
    ) -> Result<usize, ServerAuthInternalError> {
        let failed = |cause: ServerAuthErrorCause| {
            ServerAuthInternalError::ServerAuthOtherSessionsRevocationError { cause }
        };
        let sessions = self.inner.sessions.clone();
        let current_proof_key = sessions
            .proof_key_thumbprint_of(current_session_id)
            .await
            .map_err(|cause| failed(cause.into()))?;
        // Counted last, after unspent links and session rows are gone, so whatever reads the new
        // count can no longer use either.
        let turn = self.counted_trust_turn().await;
        let pairing_links = Arc::clone(&self.inner.pairing_links);
        turn.step(async move {
            pairing_links
                .revoke_connect_devices_except(current_proof_key.as_deref())
                .await
        })
        .await
        .map_err(connect_devices_error)?;
        let current_session_id = current_session_id.to_owned();
        turn.step(async move { sessions.revoke_all_except(&current_session_id).await })
            .await
            .map_err(|cause| failed(cause.into()))
    }

    pub async fn issue_startup_pairing_url(
        &self,
        base_url: &str,
    ) -> Result<String, ServerAuthInternalError> {
        let issued = self.issue_startup_pairing_credential().await?;
        // A base URL that does not parse is a defect in Node.
        startup_pairing_url(base_url, issued.credential.value())
            .map_err(|cause| pairing_link_creation_error(ServerAuthErrorCause::Defect(cause)))
    }

    /// Only the RPC socket's ticket is bound to the client's proof key. The media routes reuse one
    /// ticket across `<img>`, EventSource and several sockets, and each of those would need its own
    /// single-use proof.
    pub fn issue_web_socket_ticket(
        &self,
        session_id: &str,
        proof_key_thumbprint: Option<&str>,
        ticket_use: Option<AuthWebSocketTicketUse>,
    ) -> Result<AuthWebSocketTicketResult, ServerAuthInternalError> {
        let issued = self
            .inner
            .sessions
            .issue_web_socket_token(
                session_id,
                IssueWebSocketTokenInput {
                    ttl: None,
                    audience: ticket_use,
                    proof_key_thumbprint: proof_key_thumbprint
                        .filter(|thumbprint| {
                            ticket_use == Some(AuthWebSocketTicketUse::Rpc)
                                && !thumbprint.is_empty()
                        })
                        .map(str::to_owned),
                },
            )
            .map_err(
                |cause| ServerAuthInternalError::ServerAuthWebSocketTokenIssueError {
                    cause: cause.into(),
                },
            )?;
        Ok(AuthWebSocketTicketResult {
            ticket: Redacted::make(issued.token),
            expires_at_ms: issued.expires_at_ms,
        })
    }

    pub async fn authenticate_http_request(
        &self,
        request: &Value,
    ) -> Result<AuthenticatedSession, AuthenticateError> {
        self.authenticate_request(request).await
    }

    /// Accepts the ticket in the query when there is one, or else what any HTTP request may carry.
    pub async fn authenticate_web_socket_upgrade(
        &self,
        request: &Value,
        ticket_use: AuthWebSocketTicketUse,
    ) -> Result<AuthenticatedSession, AuthenticateError> {
        let url = request_url(request);
        // `Object.fromEntries` keeps the last of a repeated parameter.
        let query = |name: &str| {
            url.as_ref()?
                .query_pairs()
                .filter(|(key, _)| key == name)
                .last()
                .map(|(_, value)| value.into_owned())
        };
        let Some(ticket) = query("wsTicket").filter(|ticket| !js_trim(ticket).is_empty()) else {
            return self.authenticate_request(request).await;
        };
        let verified = self
            .inner
            .sessions
            .verify_web_socket_token(&ticket)
            .await
            .map_err(to_session_verification_error)?;
        reject_mcp_client_audience(&verified.session.subject)?;
        if let Some(audience) = verified.audience.filter(|audience| *audience != ticket_use) {
            return Err(ServerAuthInvalidCredentialError::diagnostic(format!(
                "WebSocket ticket was issued for the {} route.",
                audience.as_str()
            ))
            .into());
        }
        let session = authenticated(verified.session);
        if let Some(thumbprint) = &session.proof_key_thumbprint {
            // WebSocket clients cannot set headers, so the proof travels in the query.
            // The proof hashes the ticket; consuming its jti prevents replay after first use.
            // Only encrypted transport prevents an active interceptor from racing that use.
            let proof = request_header(request, "dpop")
                .map(str::to_owned)
                .or_else(|| query("dpop"))
                .filter(|proof| !proof.is_empty());
            let Some(proof) = proof else {
                return Err(ServerAuthInvalidCredentialError {
                    dpop_failure_reason: Some("invalid_proof"),
                    ..ServerAuthInvalidCredentialError::diagnostic(
                        "DPoP-bound WebSocket ticket requires a DPoP proof.",
                    )
                }
                .into());
            };
            self.verify_request_proof(request, Some(&proof), thumbprint, &ticket)
                .await?;
        }
        Ok(session)
    }
}
