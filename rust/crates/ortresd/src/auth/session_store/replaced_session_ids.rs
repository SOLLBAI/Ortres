#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 775–1225 (part 3): issuing, checking,
//! extending, renewing, listing and revoking sessions, and websocket tickets.

use std::fmt;
use std::time::Duration;

use ortres_store::auth_sessions::{
    AuthSessionRecord, CreateAuthSessionInput, CreateReplacingActiveAuthSessionInput,
    ExtendAuthSessionInput, GetAuthSessionByIdInput, ListActiveAuthSessionsInput,
    RevokeAuthSessionInput, RevokeAuthSessionsByProofKeyInput,
};
use ortres_store::errors::AuthSessionRepositoryError;
use serde_json::Value;

use super::web_socket_token_issue_error::{
    DEFAULT_SESSION_TTL, DEFAULT_WEBSOCKET_TOKEN_TTL, Inner, ProofKeySessionsOperation,
    create_default_client_metadata, to_auth_client_session, to_client_metadata, to_client_record,
};
use super::{
    AuthClientSession, AuthWebSocketTicketUse, IssuedSession, SessionCredentialError,
    SessionCredentialInternalError, SessionCredentialInvalidError, SessionStore, VerifiedSession,
    VerifiedWebSocketTicket,
};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::standard_client_scopes;
use crate::auth_session_tokens::{
    SessionClaims, WebSocketClaims, read_session_claims, sign_session_claims,
    sign_websocket_claims, verify_session_token, verify_websocket_token,
};
use crate::managed_settings::RuntimeMode;

/// The last moment a JavaScript `Date` can hold.
const MAX_DATE_MS: i64 = 8_640_000_000_000_000;

/// `issue`'s input.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IssueSessionInput {
    pub ttl: Option<Duration>,
    pub subject: Option<String>,
    pub method: Option<String>,
    pub scopes: Option<Vec<String>>,
    /// An `AuthClientMetadata`.
    pub client: Option<Value>,
    pub proof_key_thumbprint: Option<String>,
    pub runtime_mode_ceiling: Option<RuntimeMode>,
    pub peer_link: bool,
    pub replace_active_for_subject_and_method: bool,
    pub replace_session_id: Option<String>,
    /// Keeps the session alive this long past each renewal; `ttl` then bounds only the token.
    pub renewal_window: Option<Duration>,
}

/// `renew`'s input.
pub struct RenewSessionInput<P> {
    pub proof_key_thumbprint: String,
    pub ttl: Duration,
    pub renewal_window: Duration,
    /// Spends the caller's DPoP proof. It runs once, and only for a token that can be renewed.
    pub consume_proof: P,
}

/// What stopped `renew`: the credential, or the error of `consume_proof`.
#[derive(Debug, Clone, PartialEq)]
pub enum RenewSessionError<E> {
    Credential(SessionCredentialError),
    ConsumeProof(E),
}

impl<E> From<SessionCredentialError> for RenewSessionError<E> {
    fn from(error: SessionCredentialError) -> Self {
        Self::Credential(error)
    }
}

/// `issueWebSocketToken`'s input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueWebSocketTokenInput {
    pub ttl: Option<Duration>,
    pub audience: Option<AuthWebSocketTicketUse>,
    pub proof_key_thumbprint: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct IssuedWebSocketToken {
    pub token: String,
    pub expires_at_ms: i64,
}

impl fmt::Debug for IssuedWebSocketToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedWebSocketToken")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish_non_exhaustive()
    }
}

/// `DateTime.add`.
fn add(at_ms: i64, duration: Duration) -> Result<i64, String> {
    i64::try_from(duration.as_millis())
        .ok()
        .and_then(|duration| at_ms.checked_add(duration))
        .filter(|sum| *sum <= MAX_DATE_MS)
        .ok_or_else(|| "Invalid date".to_owned())
}

/// A failure as the `cause` of the one that wraps it.
fn nested(error: &SessionCredentialInternalError) -> String {
    format!("{}: {error}: {}", error.tag(), error.cause())
}

fn issue_error(session_id: Option<&str>, cause: impl ToString) -> SessionCredentialInternalError {
    SessionCredentialInternalError::SessionCredentialIssueError {
        session_id: session_id.map(str::to_owned),
        cause: cause.to_string(),
    }
}

pub(super) fn verification_error(
    session_id: &str,
    cause: impl ToString,
) -> SessionCredentialInternalError {
    SessionCredentialInternalError::SessionCredentialVerificationError {
        session_id: session_id.to_owned(),
        cause: cause.to_string(),
    }
}

impl Inner {
    /// `signClaims`.
    fn sign_claims(
        &self,
        claims: &SessionClaims,
    ) -> Result<String, SessionCredentialInternalError> {
        sign_session_claims(&self.signer, claims)
            .map_err(|error| issue_error(Some(&claims.sid), nested(&error)))
    }

    fn issue(
        &self,
        input: IssueSessionInput,
    ) -> Result<IssuedSession, SessionCredentialInternalError> {
        let mut id_bytes = [0_u8; 16];
        (self.deps.random)(&mut id_bytes).map_err(|cause| issue_error(None, cause))?;
        let session_id = uuid::Builder::from_random_bytes(id_bytes)
            .into_uuid()
            .to_string();
        let failed = |cause: String| issue_error(Some(&session_id), cause);
        let issued_at_ms = self.now_ms();
        let expires_at_ms =
            add(issued_at_ms, input.ttl.unwrap_or(DEFAULT_SESSION_TTL)).map_err(failed)?;
        let session_expires_at_ms = match input.renewal_window {
            Some(window) => add(issued_at_ms, window).map_err(failed)?,
            None => expires_at_ms,
        };
        let claims = SessionClaims {
            v: 1,
            sid: session_id.clone(),
            sub: input.subject.unwrap_or_else(|| "browser".to_owned()),
            scopes: input.scopes.unwrap_or_else(standard_client_scopes),
            method: input
                .method
                .unwrap_or_else(|| "browser-session-cookie".to_owned()),
            jkt: input.proof_key_thumbprint.filter(|jkt| !jkt.is_empty()),
            rtc: input.runtime_mode_ceiling,
            plk: input.peer_link,
            rnw: input.renewal_window.is_some(),
            iat: issued_at_ms.into(),
            exp: expires_at_ms.into(),
        };
        let token = self.sign_claims(&claims)?;
        let client = input.client.unwrap_or_else(create_default_client_metadata);
        let session = CreateAuthSessionInput {
            session_id: session_id.clone(),
            subject: claims.sub.clone(),
            scopes: claims.scopes.clone(),
            method: claims.method.clone(),
            client: to_client_record(&client),
            issued_at_ms,
            expires_at_ms: session_expires_at_ms,
            proof_key_thumbprint: claims.jkt.clone(),
        };
        self.with_sessions(|sessions, memory| {
            let replaced_session_ids = if input.replace_session_id.is_some()
                || input.replace_active_for_subject_and_method
            {
                sessions.create_replacing_active(&CreateReplacingActiveAuthSessionInput {
                    session,
                    revoked_at_ms: issued_at_ms,
                    replace_session_id: input.replace_session_id,
                })
            } else {
                sessions.create(&session).map(|()| Vec::new())
            }
            .map_err(|cause| failed(cause.to_string()))?;
            if let Some(jkt) = &claims.jkt {
                memory
                    .latest_session_by_proof_key
                    .insert(jkt.clone(), session_id.clone());
            }
            self.remove_sessions(memory, &replaced_session_ids);
            self.emit_upsert(AuthClientSession {
                session_id: session_id.clone(),
                subject: claims.sub,
                scopes: claims.scopes.clone(),
                method: claims.method.clone(),
                client: client.clone(),
                issued_at_ms,
                expires_at_ms: session_expires_at_ms,
                last_connected_at_ms: None,
                connected: false,
                current: false,
            });
            Ok(())
        })?;
        Ok(IssuedSession {
            session_id,
            token,
            method: claims.method,
            client,
            expires_at_ms,
            scopes: claims.scopes,
            proof_key_thumbprint: claims.jkt,
        })
    }

    fn extend(
        &self,
        session_id: &str,
        expires_at_ms: i64,
        step: Duration,
    ) -> Result<Option<i64>, String> {
        let step_ms = i64::try_from(step.as_millis()).map_err(|error| error.to_string())?;
        self.with_sessions(|sessions, memory| {
            let now_ms = self.now_ms();
            // The step is checked in the update, so of two uses that read the same expiry one
            // writes.
            let extended = sessions.extend(&ExtendAuthSessionInput {
                session_id: session_id.to_owned(),
                expires_at_ms,
                now_ms,
                only_if_expires_by_ms: Some(expires_at_ms.saturating_sub(step_ms)),
            })?;
            if !extended {
                let row = sessions.get_by_id(&GetAuthSessionByIdInput {
                    session_id: session_id.to_owned(),
                })?;
                return Ok(row
                    .filter(|row| row.revoked_at_ms.is_none() && row.expires_at_ms > now_ms)
                    .map(|row| row.expires_at_ms));
            }
            if let Some(session) = self.load_active_session(sessions, memory, session_id)? {
                self.emit_upsert(session);
            }
            Ok(Some(expires_at_ms))
        })
        .map_err(|cause: AuthSessionRepositoryError| cause.to_string())
    }

    /// The part of `renew` before the proof is spent: the token's claims and its live row.
    fn read_renewable(
        &self,
        token: &str,
        proof_key_thumbprint: &str,
    ) -> Result<Renewable, SessionCredentialError> {
        let claims = read_session_claims(&self.signer, token)?;
        let session_id = claims.sid.clone();
        // The token's own expiry is ignored here: the session row's expiry is the renewal window.
        if !claims.rnw || claims.jkt.as_deref() != Some(proof_key_thumbprint) {
            return Err(
                SessionCredentialInvalidError::SessionTokenNotRenewableError { session_id }.into(),
            );
        }
        let row = self
            .get_row(&session_id)
            .map_err(|cause| verification_error(&session_id, cause))?;
        let Some(row) = row else {
            return Err(
                SessionCredentialInvalidError::UnknownSessionTokenError { session_id }.into(),
            );
        };
        if let Some(revoked_at_ms) = row.revoked_at_ms {
            return Err(SessionCredentialInvalidError::SessionTokenRevokedError {
                session_id,
                revoked_at_ms,
            }
            .into());
        }
        let now_ms = self.now_ms();
        if row.expires_at_ms <= now_ms {
            return Err(SessionCredentialInvalidError::SessionTokenExpiredError {
                session_id,
                expires_at_ms: row.expires_at_ms,
                observed_at_ms: now_ms,
            }
            .into());
        }
        Ok(Renewable {
            claims,
            row,
            now_ms,
        })
    }

    /// The part of `renew` after the proof is spent.
    fn renew(
        &self,
        renewable: Renewable,
        ttl: Duration,
        renewal_window: Duration,
    ) -> Result<IssuedSession, SessionCredentialError> {
        let Renewable {
            claims,
            row,
            now_ms,
        } = renewable;
        let session_id = claims.sid.clone();
        let failed = |cause: String| issue_error(Some(&session_id), cause);
        let expires_at_ms = add(now_ms, ttl).map_err(failed)?;
        let session_expires_at_ms = add(now_ms, renewal_window).map_err(failed)?;
        let claims = SessionClaims {
            iat: now_ms.into(),
            exp: expires_at_ms.into(),
            ..claims
        };
        let token = self.with_sessions(|sessions, memory| {
            let extended = sessions
                .extend(&ExtendAuthSessionInput {
                    session_id: session_id.clone(),
                    expires_at_ms: session_expires_at_ms,
                    now_ms,
                    only_if_expires_by_ms: None,
                })
                .map_err(|cause| failed(cause.to_string()))?;
            // A revoke can land while the proof is spent.
            if !extended {
                return Err(SessionCredentialError::from(
                    SessionCredentialInvalidError::SessionTokenNotRenewableError {
                        session_id: session_id.clone(),
                    },
                ));
            }
            let token = self.sign_claims(&claims)?;
            let session = self
                .load_active_session(sessions, memory, &session_id)
                .map_err(|cause| verification_error(&session_id, cause))?;
            if let Some(session) = session {
                self.emit_upsert(session);
            }
            Ok(token)
        })?;
        Ok(IssuedSession {
            session_id,
            token,
            method: claims.method,
            client: to_client_metadata(&row.client),
            expires_at_ms,
            scopes: row.scopes,
            proof_key_thumbprint: claims.jkt,
        })
    }

    fn list_active(&self) -> Result<Vec<AuthClientSession>, String> {
        self.with_sessions(|sessions, memory| {
            let rows = sessions
                .list_active(&ListActiveAuthSessionsInput {
                    now_ms: self.now_ms(),
                    connected_session_ids: Some(
                        memory.connected_sessions.keys().cloned().collect(),
                    ),
                })
                .map_err(|cause| cause.to_string())?;
            Ok(rows
                .into_iter()
                .map(|row| {
                    let connected = memory.connected_sessions.contains_key(&row.session_id);
                    to_auth_client_session(row, connected)
                })
                .collect())
        })
    }

    fn revoke(&self, session_id: &str) -> Result<bool, String> {
        self.with_sessions(|sessions, memory| {
            let revoked = sessions
                .revoke(&RevokeAuthSessionInput {
                    session_id: session_id.to_owned(),
                    revoked_at_ms: self.now_ms(),
                })
                .map_err(|cause| cause.to_string())?;
            if revoked {
                self.remove_sessions(memory, &[session_id.to_owned()]);
            }
            Ok(revoked)
        })
    }

    fn revoke_by_proof_key(&self, proof_key_thumbprint: String) -> Result<usize, String> {
        self.with_sessions(|sessions, memory| {
            let revoked_session_ids = sessions
                .revoke_by_proof_key(&RevokeAuthSessionsByProofKeyInput {
                    proof_key_thumbprint,
                    revoked_at_ms: self.now_ms(),
                })
                .map_err(|cause| cause.to_string())?;
            self.remove_sessions(memory, &revoked_session_ids);
            Ok(revoked_session_ids.len())
        })
    }
}

/// A token whose signature, key and session allow a renewal, as of `now_ms`.
struct Renewable {
    claims: SessionClaims,
    row: AuthSessionRecord,
    now_ms: i64,
}

impl SessionStore {
    pub async fn issue(
        &self,
        input: IssueSessionInput,
    ) -> Result<IssuedSession, SessionCredentialInternalError> {
        self.run(
            move |inner| inner.issue(input),
            |cause| issue_error(None, cause),
        )
        .await
    }

    pub async fn verify(&self, token: &str) -> Result<VerifiedSession, SessionCredentialError> {
        let token = token.to_owned();
        self.run(
            move |inner| {
                verify_session_token(
                    &inner.signer,
                    inner.dev_auth.as_ref().map(|dev_auth| &dev_auth.inner),
                    &token,
                    inner.now_ms(),
                    |session_id| inner.get_row(session_id),
                )
            },
            |cause| verification_error("", cause).into(),
        )
        .await
    }

    /// Moves a live session's expiry to `expires_at_ms` unless it is already within `step` of it,
    /// and returns the expiry it now has. None when it is revoked, expired or missing.
    pub async fn extend(
        &self,
        session_id: &str,
        expires_at_ms: i64,
        step: Duration,
    ) -> Result<Option<i64>, SessionCredentialInternalError> {
        let id = session_id.to_owned();
        self.run(
            move |inner| inner.extend(&id, expires_at_ms, step),
            |cause| cause,
        )
        .await
        .map_err(|cause| verification_error(session_id, cause))
    }

    /// Trades a renewable token, even an expired one, for a fresh token on the same session.
    pub async fn renew<P, E>(
        &self,
        token: &str,
        input: RenewSessionInput<P>,
    ) -> Result<IssuedSession, RenewSessionError<E>>
    where
        P: Future<Output = Result<(), E>>,
    {
        let RenewSessionInput {
            proof_key_thumbprint,
            ttl,
            renewal_window,
            consume_proof,
        } = input;
        let token = token.to_owned();
        let renewable = self
            .run(
                move |inner| inner.read_renewable(&token, &proof_key_thumbprint),
                |cause| verification_error("", cause).into(),
            )
            .await?;
        consume_proof
            .await
            .map_err(RenewSessionError::ConsumeProof)?;
        let session_id = renewable.claims.sid.clone();
        let renewed = self
            .run(
                move |inner| inner.renew(renewable, ttl, renewal_window),
                |cause| issue_error(Some(&session_id), cause).into(),
            )
            .await?;
        Ok(renewed)
    }

    pub fn issue_web_socket_token(
        &self,
        session_id: &str,
        input: IssueWebSocketTokenInput,
    ) -> Result<IssuedWebSocketToken, SessionCredentialInternalError> {
        let failed = |cause: String| SessionCredentialInternalError::WebSocketTokenIssueError {
            session_id: session_id.to_owned(),
            cause,
        };
        let issued_at_ms = self.inner.now_ms();
        let ttl = input.ttl.unwrap_or(DEFAULT_WEBSOCKET_TOKEN_TTL);
        let expires_at_ms = add(issued_at_ms, ttl).map_err(failed)?;
        let claims = WebSocketClaims {
            sid: session_id.to_owned(),
            aud: input.audience,
            jkt: input.proof_key_thumbprint.filter(|jkt| !jkt.is_empty()),
            iat: issued_at_ms.into(),
            exp: expires_at_ms.into(),
        };
        let token = sign_websocket_claims(&self.inner.signer, &claims)
            .map_err(|error| failed(nested(&error)))?;
        Ok(IssuedWebSocketToken {
            token,
            expires_at_ms,
        })
    }

    pub async fn verify_web_socket_token(
        &self,
        token: &str,
    ) -> Result<VerifiedWebSocketTicket, SessionCredentialError> {
        let token = token.to_owned();
        self.run(
            move |inner| {
                verify_websocket_token(
                    &inner.signer,
                    inner.dev_auth.as_ref().map(|dev_auth| &dev_auth.inner),
                    &token,
                    inner.now_ms(),
                    |session_id| inner.get_row(session_id),
                )
            },
            |cause| {
                SessionCredentialInternalError::WebSocketTokenVerificationError {
                    session_id: String::new(),
                    cause,
                }
                .into()
            },
        )
        .await
    }

    pub async fn list_active(
        &self,
    ) -> Result<Vec<AuthClientSession>, SessionCredentialInternalError> {
        self.run(Inner::list_active, |cause| cause)
            .await
            .map_err(|cause| SessionCredentialInternalError::ActiveSessionsListError { cause })
    }

    /// False when the session was already revoked or never existed.
    pub async fn revoke(&self, session_id: &str) -> Result<bool, SessionCredentialInternalError> {
        let id = session_id.to_owned();
        self.run(move |inner| inner.revoke(&id), |cause| cause)
            .await
            .map_err(
                |cause| SessionCredentialInternalError::SessionRevocationError {
                    session_id: session_id.to_owned(),
                    cause,
                },
            )
    }

    pub async fn proof_key_thumbprint_of(
        &self,
        session_id: &str,
    ) -> Result<Option<String>, SessionCredentialInternalError> {
        let session_id = session_id.to_owned();
        self.run(
            move |inner| {
                inner
                    .with_sessions(|sessions, _| {
                        sessions.get_proof_key_thumbprint(&GetAuthSessionByIdInput { session_id })
                    })
                    .map_err(|cause| cause.to_string())
            },
            |cause| cause,
        )
        .await
        .map_err(
            |cause| SessionCredentialInternalError::ProofKeySessionsError {
                operation: ProofKeySessionsOperation::Lookup,
                cause,
            },
        )
    }

    /// Revokes every session bound to this DPoP key, so a device it belongs to is cut off now.
    pub async fn revoke_by_proof_key(
        &self,
        proof_key_thumbprint: &str,
    ) -> Result<usize, SessionCredentialInternalError> {
        let proof_key_thumbprint = proof_key_thumbprint.to_owned();
        self.run(
            move |inner| inner.revoke_by_proof_key(proof_key_thumbprint),
            |cause| cause,
        )
        .await
        .map_err(
            |cause| SessionCredentialInternalError::ProofKeySessionsError {
                operation: ProofKeySessionsOperation::Revoke,
                cause,
            },
        )
    }
}
