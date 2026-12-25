#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 775–1225 (part 3): session verification,
//! websocket token issue/verification, claim encoding and the proof-key lookup.
//!
//! The `AuthSessions.AuthSessionRepository` port is not on `origin/main` yet, so reads go
//! through a caller-supplied lookup, as `auth_session_tokens` already does. The clock is passed
//! in (`observed_at` / `issued_at`) instead of reading `DateTime.now` at each step.
//! `extend`, `renew`, `listActive`, `revoke` and `revokeByProofKey` stay out: they call the
//! repository and make-local state (`loadActiveSession`, `emitUpsert`, `emitRemoved`,
//! `connectedSessionsRef`) that part 2 did not port.

use std::convert::Infallible;
use std::fmt;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use crate::auth::reusable_dev_auth::ResolvedReusableDevAuth;
use crate::auth_session_tokens::{REUSABLE_DEV_SESSION_PREFIX, SessionRow};
use crate::auth_utils::{base64_url_decode_utf8, base64_url_encode};
use crate::payload_signer::PayloadSigner;
use crate::session_store::{
    SessionClaimsEncodingError, SessionClaimsEncodingOperation, SessionCredentialInternalError,
    SessionCredentialInvalidError, SessionCredentialVerificationError, VerifiedSession,
    VerifiedWebSocketTicket, WebSocketClaims, decode_session_claims, decode_websocket_claims,
};
use crate::web_socket_token_issue_error::{
    DEFAULT_WEBSOCKET_TOKEN_TTL, ProofKeySessionsError, ProofKeySessionsOperation,
    SessionCredentialError, WebSocketTokenIssueError, WebSocketTokenVerificationError,
};

const MAX_DATE_MILLIS: f64 = 8.64e15;

fn invalid(error: SessionCredentialInvalidError) -> SessionCredentialError {
    SessionCredentialError::Invalid(error)
}

fn internal(error: SessionCredentialInternalError) -> SessionCredentialError {
    SessionCredentialError::Internal(error)
}

fn split_token(token: &str) -> Option<(&str, &str)> {
    let mut parts = token.split('.');
    let payload = parts.next().unwrap_or("");
    let signature = parts.next().unwrap_or("");
    (!payload.is_empty() && !signature.is_empty()).then_some((payload, signature))
}

fn sign(signer: &PayloadSigner<Infallible>, payload: &str) -> String {
    match signer.sign(payload) {
        Ok(signature) => signature,
        Err(never) => match never {},
    }
}

fn verify_signature(signer: &PayloadSigner<Infallible>, payload: &str, signature: &str) -> bool {
    match signer.verify(payload, signature) {
        Ok(verified) => verified,
        Err(never) => match never {},
    }
}

fn date_timestamp(exp: f64) -> Option<Timestamp> {
    if !exp.is_finite() || exp.abs() > MAX_DATE_MILLIS {
        return None;
    }
    Timestamp::from_millisecond(exp.trunc() as i64).ok()
}

fn row_timestamp(millis: i64) -> Result<Timestamp, String> {
    Timestamp::from_millisecond(millis).map_err(|error| error.to_string())
}

/// `encodeWsClaims`.
pub fn encode_ws_claims(claims: &WebSocketClaims) -> Result<String, String> {
    serde_json::to_string(claims).map_err(|error| error.to_string())
}

/// `issueWebSocketToken`.
pub fn issue_web_socket_token(
    signer: &PayloadSigner<Infallible>,
    session_id: &str,
    ttl: Option<Duration>,
    audience: Option<&str>,
    proof_key_thumbprint: Option<&str>,
    issued_at: Timestamp,
) -> Result<(String, Timestamp), SessionCredentialInternalError> {
    let ttl = ttl.unwrap_or(DEFAULT_WEBSOCKET_TOKEN_TTL);
    let millis = i64::try_from(ttl.as_millis()).map_err(|error| {
        SessionCredentialInternalError::from(WebSocketTokenIssueError {
            session_id: session_id.to_owned(),
            cause: error.to_string(),
        })
    })?;
    let expires_at = issued_at
        .checked_add(SignedDuration::from_millis(millis))
        .map_err(|error| {
            SessionCredentialInternalError::from(WebSocketTokenIssueError {
                session_id: session_id.to_owned(),
                cause: error.to_string(),
            })
        })?;
    let claims = WebSocketClaims {
        v: 1,
        kind: "websocket".to_owned(),
        sid: session_id.to_owned(),
        aud: audience
            .filter(|audience| !audience.is_empty())
            .map(str::to_owned),
        jkt: proof_key_thumbprint
            .filter(|thumbprint| !thumbprint.is_empty())
            .map(str::to_owned),
        iat: issued_at.as_millisecond() as f64,
        exp: expires_at.as_millisecond() as f64,
    };
    let encoded = encode_ws_claims(&claims).map_err(|cause| {
        let encoding = SessionClaimsEncodingError {
            session_id: session_id.to_owned(),
            operation: SessionClaimsEncodingOperation::EncodeWebsocketClaims,
            cause,
        };
        SessionCredentialInternalError::from(WebSocketTokenIssueError {
            session_id: session_id.to_owned(),
            cause: encoding.to_string(),
        })
    })?;
    let encoded_payload = base64_url_encode(encoded);
    let signature = sign(signer, &encoded_payload);
    Ok((format!("{encoded_payload}.{signature}"), expires_at))
}

/// `verify`.
pub fn verify<L>(
    signer: &PayloadSigner<Infallible>,
    dev_auth: Option<&ResolvedReusableDevAuth>,
    token: &str,
    observed_at: Timestamp,
    lookup: impl FnOnce(&str) -> Result<Option<SessionRow>, L>,
) -> Result<VerifiedSession, SessionCredentialError>
where
    L: fmt::Display,
{
    let observed_ms = observed_at.as_millisecond();
    if let Some(dev_auth) = dev_auth.filter(|dev_auth| dev_auth.matches(token)) {
        let session_id = dev_auth.session_id.clone();
        let row = lookup(&session_id)
            .map_err(|cause| {
                internal(
                    SessionCredentialVerificationError {
                        session_id: session_id.clone(),
                        cause: cause.to_string(),
                    }
                    .into(),
                )
            })?
            .ok_or_else(|| {
                invalid(SessionCredentialInvalidError::UnknownSessionTokenError {
                    session_id: session_id.clone(),
                })
            })?;
        if let Some(revoked_at_ms) = row.revoked_at_ms {
            let revoked_at = row_timestamp(revoked_at_ms).map_err(|cause| {
                internal(
                    SessionCredentialVerificationError {
                        session_id: session_id.clone(),
                        cause,
                    }
                    .into(),
                )
            })?;
            return Err(invalid(
                SessionCredentialInvalidError::SessionTokenRevokedError {
                    session_id,
                    revoked_at,
                },
            ));
        }
        let expires_at = row_timestamp(row.expires_at_ms).map_err(|cause| {
            internal(
                SessionCredentialVerificationError {
                    session_id: session_id.clone(),
                    cause,
                }
                .into(),
            )
        })?;
        if row.expires_at_ms <= observed_ms {
            return Err(invalid(
                SessionCredentialInvalidError::SessionTokenExpiredError {
                    session_id,
                    expires_at,
                    observed_at,
                },
            ));
        }
        return Ok(VerifiedSession {
            session_id: row.session_id,
            token: token.to_owned(),
            method: row.method,
            client: row.client.to_client_metadata(),
            expires_at: Some(expires_at),
            subject: row.subject,
            scopes: row.scopes,
            proof_key_thumbprint: None,
            runtime_mode_ceiling: None,
            peer_link: false,
        });
    }

    let Some((encoded_payload, signature)) = split_token(token) else {
        return Err(invalid(
            SessionCredentialInvalidError::MalformedSessionTokenError,
        ));
    };
    if !verify_signature(signer, encoded_payload, signature) {
        return Err(invalid(
            SessionCredentialInvalidError::InvalidSessionTokenSignatureError,
        ));
    }
    let decoded_payload = base64_url_decode_utf8(encoded_payload).ok_or_else(|| {
        invalid(
            SessionCredentialInvalidError::InvalidSessionTokenPayloadError {
                cause: String::new(),
            },
        )
    })?;
    let claims = decode_session_claims(&decoded_payload).map_err(|cause| {
        invalid(SessionCredentialInvalidError::InvalidSessionTokenPayloadError { cause })
    })?;
    let expires_at = match date_timestamp(claims.exp) {
        Some(expires_at) => expires_at,
        None => {
            return Err(invalid(
                SessionCredentialInvalidError::InvalidSessionExpirationClaimError {
                    session_id: claims.sid,
                    expiration_claim: claims.exp,
                },
            ));
        }
    };
    let row_holds_deadline = claims.plk == Some(1);
    if !row_holds_deadline && claims.exp <= observed_ms as f64 {
        return Err(invalid(
            SessionCredentialInvalidError::SessionTokenExpiredError {
                session_id: claims.sid,
                expires_at,
                observed_at,
            },
        ));
    }

    let session_id = claims.sid.clone();
    let row = lookup(&session_id)
        .map_err(|cause| {
            internal(
                SessionCredentialVerificationError {
                    session_id: session_id.clone(),
                    cause: cause.to_string(),
                }
                .into(),
            )
        })?
        .ok_or_else(|| {
            invalid(SessionCredentialInvalidError::UnknownSessionTokenError {
                session_id: session_id.clone(),
            })
        })?;
    if let Some(revoked_at_ms) = row.revoked_at_ms {
        let revoked_at = row_timestamp(revoked_at_ms).map_err(|cause| {
            internal(
                SessionCredentialVerificationError {
                    session_id: session_id.clone(),
                    cause,
                }
                .into(),
            )
        })?;
        return Err(invalid(
            SessionCredentialInvalidError::SessionTokenRevokedError {
                session_id,
                revoked_at,
            },
        ));
    }
    if row_holds_deadline && row.expires_at_ms <= observed_ms {
        let row_expires_at = row_timestamp(row.expires_at_ms).map_err(|cause| {
            internal(
                SessionCredentialVerificationError {
                    session_id: session_id.clone(),
                    cause,
                }
                .into(),
            )
        })?;
        return Err(invalid(
            SessionCredentialInvalidError::SessionTokenExpiredError {
                session_id,
                expires_at: row_expires_at,
                observed_at,
            },
        ));
    }
    let row_expires_at = if row_holds_deadline {
        row_timestamp(row.expires_at_ms).map_err(|cause| {
            internal(
                SessionCredentialVerificationError {
                    session_id: session_id.clone(),
                    cause,
                }
                .into(),
            )
        })?
    } else {
        expires_at
    };

    Ok(VerifiedSession {
        session_id: row.session_id,
        token: token.to_owned(),
        method: claims.method,
        client: row.client.to_client_metadata(),
        expires_at: Some(row_expires_at),
        subject: claims.sub,
        scopes: row.scopes,
        proof_key_thumbprint: claims.jkt.filter(|jkt| !jkt.is_empty()),
        runtime_mode_ceiling: claims.rtc.filter(|rtc| !rtc.is_empty()),
        peer_link: row_holds_deadline,
    })
}

/// `verifyWebSocketToken`.
pub fn verify_web_socket_token<L>(
    signer: &PayloadSigner<Infallible>,
    dev_auth: Option<&ResolvedReusableDevAuth>,
    token: &str,
    observed_at: Timestamp,
    lookup: impl FnOnce(&str) -> Result<Option<SessionRow>, L>,
) -> Result<VerifiedWebSocketTicket, SessionCredentialError>
where
    L: fmt::Display,
{
    let Some((encoded_payload, signature)) = split_token(token) else {
        return Err(invalid(
            SessionCredentialInvalidError::MalformedWebSocketTokenError,
        ));
    };
    if !verify_signature(signer, encoded_payload, signature) {
        return Err(invalid(
            SessionCredentialInvalidError::InvalidWebSocketTokenSignatureError,
        ));
    }
    let decoded_payload = base64_url_decode_utf8(encoded_payload).ok_or_else(|| {
        invalid(
            SessionCredentialInvalidError::InvalidWebSocketTokenPayloadError {
                cause: String::new(),
            },
        )
    })?;
    let claims = decode_websocket_claims(&decoded_payload).map_err(|cause| {
        invalid(SessionCredentialInvalidError::InvalidWebSocketTokenPayloadError { cause })
    })?;
    if claims.sid.starts_with(REUSABLE_DEV_SESSION_PREFIX)
        && dev_auth.map(|dev_auth| dev_auth.session_id.as_str()) != Some(claims.sid.as_str())
    {
        return Err(invalid(
            SessionCredentialInvalidError::UnknownWebSocketSessionError {
                session_id: claims.sid,
            },
        ));
    }
    let observed_ms = observed_at.as_millisecond();
    let expires_at = match date_timestamp(claims.exp) {
        Some(expires_at) => expires_at,
        None => {
            return Err(invalid(
                SessionCredentialInvalidError::InvalidSessionExpirationClaimError {
                    session_id: claims.sid,
                    expiration_claim: claims.exp,
                },
            ));
        }
    };
    if claims.exp <= observed_ms as f64 {
        return Err(invalid(
            SessionCredentialInvalidError::WebSocketTokenExpiredError {
                session_id: claims.sid,
                expires_at,
                observed_at,
            },
        ));
    }

    let session_id = claims.sid.clone();
    let row = lookup(&session_id)
        .map_err(|cause| {
            internal(
                WebSocketTokenVerificationError {
                    session_id: session_id.clone(),
                    cause: cause.to_string(),
                }
                .into(),
            )
        })?
        .ok_or_else(|| {
            invalid(
                SessionCredentialInvalidError::UnknownWebSocketSessionError {
                    session_id: session_id.clone(),
                },
            )
        })?;
    let row_expires_at = row_timestamp(row.expires_at_ms).map_err(|cause| {
        internal(
            WebSocketTokenVerificationError {
                session_id: session_id.clone(),
                cause,
            }
            .into(),
        )
    })?;
    if row.expires_at_ms <= observed_ms {
        return Err(invalid(
            SessionCredentialInvalidError::WebSocketSessionExpiredError {
                session_id,
                expires_at: row_expires_at,
                observed_at,
            },
        ));
    }
    if let Some(revoked_at_ms) = row.revoked_at_ms {
        let revoked_at = row_timestamp(revoked_at_ms).map_err(|cause| {
            internal(
                WebSocketTokenVerificationError {
                    session_id: session_id.clone(),
                    cause,
                }
                .into(),
            )
        })?;
        return Err(invalid(
            SessionCredentialInvalidError::WebSocketSessionRevokedError {
                session_id,
                revoked_at,
            },
        ));
    }

    Ok(VerifiedWebSocketTicket {
        session_id: row.session_id,
        token: token.to_owned(),
        method: row.method,
        client: row.client.to_client_metadata(),
        expires_at: Some(row_expires_at),
        subject: row.subject,
        scopes: row.scopes,
        proof_key_thumbprint: claims.jkt.filter(|jkt| !jkt.is_empty()),
        runtime_mode_ceiling: None,
        peer_link: false,
        audience: claims.aud.filter(|audience| !audience.is_empty()),
    })
}

/// `proofKeyThumbprintOf`.
pub fn proof_key_thumbprint_of<L>(
    session_id: &str,
    lookup: impl FnOnce(&str) -> Result<Option<String>, L>,
) -> Result<Option<String>, SessionCredentialInternalError>
where
    L: fmt::Display,
{
    lookup(session_id).map_err(|cause| {
        ProofKeySessionsError {
            operation: ProofKeySessionsOperation::Lookup,
            cause: cause.to_string(),
        }
        .into()
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::auth::reusable_dev_auth::resolve_reusable_dev_auth;
    use crate::auth_session_tokens::SessionClientRecord;
    use crate::session_store::SessionClaims;

    fn signer() -> PayloadSigner<Infallible> {
        PayloadSigner::from_secret(b"test-secret").expect("signer")
    }

    fn timestamp(millis: i64) -> Timestamp {
        Timestamp::from_millisecond(millis).unwrap()
    }

    fn client() -> SessionClientRecord {
        SessionClientRecord {
            label: Some("Laptop".into()),
            ip_address: None,
            user_agent: None,
            device_type: "desktop".into(),
            os: None,
            browser: None,
        }
    }

    fn row(session_id: &str, expires_at_ms: i64) -> SessionRow {
        SessionRow {
            session_id: session_id.into(),
            subject: "owner".into(),
            scopes: vec!["orchestration:read".into()],
            method: "browser-session-cookie".into(),
            client: client(),
            expires_at_ms,
            revoked_at_ms: None,
        }
    }

    fn session_claims(exp: f64, plk: Option<u8>) -> SessionClaims {
        SessionClaims {
            v: 1,
            kind: "session".into(),
            sid: "session".into(),
            sub: "owner".into(),
            scopes: vec!["orchestration:read".into()],
            method: "browser-session-cookie".into(),
            jkt: Some("thumb".into()),
            rtc: Some("auto".into()),
            plk,
            rnw: None,
            iat: 0.0,
            exp,
        }
    }

    fn token_for_claims(signer: &PayloadSigner<Infallible>, claims: &SessionClaims) -> String {
        let payload = base64_url_encode(serde_json::to_string(claims).unwrap());
        let signature = signer.sign(&payload).unwrap();
        format!("{payload}.{signature}")
    }

    #[test]
    fn encode_ws_claims_serializes_the_websocket_claim_shape() {
        assert_eq!(
            serde_json::from_str::<Value>(
                &encode_ws_claims(&WebSocketClaims {
                    v: 1,
                    kind: "websocket".into(),
                    sid: "session".into(),
                    aud: Some("media".into()),
                    jkt: None,
                    iat: 10.0,
                    exp: 20.0,
                })
                .unwrap()
            )
            .unwrap(),
            json!({
                "v": 1,
                "kind": "websocket",
                "sid": "session",
                "aud": "media",
                "iat": 10,
                "exp": 20
            })
        );
    }

    #[test]
    fn verify_accepts_a_signed_token_for_a_live_session() {
        let signer = signer();
        let token = token_for_claims(&signer, &session_claims(2000.0, None));
        let verified = verify(
            &signer,
            None,
            &token,
            timestamp(1000),
            |session_id| -> Result<Option<SessionRow>, String> {
                Ok((session_id == "session").then(|| row("session", 5000)))
            },
        )
        .unwrap();
        assert_eq!(
            verified,
            VerifiedSession {
                session_id: "session".into(),
                token,
                method: "browser-session-cookie".into(),
                client: json!({ "label": "Laptop", "deviceType": "desktop" }),
                expires_at: Some(timestamp(2000)),
                subject: "owner".into(),
                scopes: vec!["orchestration:read".into()],
                proof_key_thumbprint: Some("thumb".into()),
                runtime_mode_ceiling: Some("auto".into()),
                peer_link: false,
            }
        );
    }

    #[test]
    fn verify_uses_the_row_deadline_for_a_peer_link() {
        let signer = signer();
        let token = token_for_claims(&signer, &session_claims(1000.0, Some(1)));
        let verified = verify(
            &signer,
            None,
            &token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(Some(row("session", 5000))) },
        )
        .unwrap();
        assert_eq!(verified.expires_at, Some(timestamp(5000)));
        assert!(verified.peer_link);
    }

    #[test]
    fn verify_rejects_malformed_expired_and_unknown_tokens() {
        let signer = signer();
        let malformed = verify(
            &signer,
            None,
            "token",
            timestamp(1000),
            |_| -> Result<Option<SessionRow>, String> { Ok(None) },
        )
        .unwrap_err();
        assert_eq!(malformed.tag(), "MalformedSessionTokenError");

        let expired_token = token_for_claims(&signer, &session_claims(1000.0, None));
        let expired = verify(
            &signer,
            None,
            &expired_token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(Some(row("session", 5000))) },
        )
        .unwrap_err();
        assert_eq!(expired.tag(), "SessionTokenExpiredError");
        assert_eq!(expired.to_string(), "Session token expired.");

        let live_token = token_for_claims(&signer, &session_claims(3000.0, None));
        let unknown = verify(
            &signer,
            None,
            &live_token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(None) },
        )
        .unwrap_err();
        assert_eq!(unknown.tag(), "UnknownSessionTokenError");

        let revoked = verify(
            &signer,
            None,
            &live_token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> {
                Ok(Some(SessionRow {
                    revoked_at_ms: Some(1500),
                    ..row("session", 5000)
                }))
            },
        )
        .unwrap_err();
        assert_eq!(revoked.tag(), "SessionTokenRevokedError");

        let failed = verify(
            &signer,
            None,
            &live_token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Err("db".into()) },
        )
        .unwrap_err();
        assert_eq!(failed.tag(), "SessionCredentialVerificationError");
    }

    #[test]
    fn verify_accepts_the_reusable_dev_credential() {
        let signer = signer();
        let dev_auth =
            resolve_reusable_dev_auth("web", Some("http://127.0.0.1:5173"), Some("dev-token"))
                .unwrap();
        let dev_session_id = dev_auth.session_id.clone();
        let verified = verify(
            &signer,
            Some(&dev_auth),
            &dev_auth.credential,
            timestamp(1000),
            |session_id| -> Result<Option<SessionRow>, String> {
                assert_eq!(session_id, dev_session_id);
                Ok(Some(row(&dev_session_id, 5000)))
            },
        )
        .unwrap();
        assert_eq!(verified.session_id, dev_auth.session_id);
        assert_eq!(verified.expires_at, Some(timestamp(5000)));
        assert_eq!(verified.proof_key_thumbprint, None);
    }

    #[test]
    fn issue_and_verify_a_websocket_token() {
        let signer = signer();
        let (token, expires_at) = issue_web_socket_token(
            &signer,
            "session",
            None,
            Some("media"),
            Some("thumb"),
            timestamp(1000),
        )
        .unwrap();
        assert_eq!(expires_at, timestamp(1000 + 5 * 60 * 1000));
        let ticket = verify_web_socket_token(
            &signer,
            None,
            &token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(Some(row("session", 10_000))) },
        )
        .unwrap();
        assert_eq!(
            ticket,
            VerifiedWebSocketTicket {
                session_id: "session".into(),
                token,
                method: "browser-session-cookie".into(),
                client: json!({ "label": "Laptop", "deviceType": "desktop" }),
                expires_at: Some(timestamp(10_000)),
                subject: "owner".into(),
                scopes: vec!["orchestration:read".into()],
                proof_key_thumbprint: Some("thumb".into()),
                runtime_mode_ceiling: None,
                peer_link: false,
                audience: Some("media".into()),
            }
        );
    }

    #[test]
    fn websocket_verification_rejects_malformed_expired_and_unknown_tokens() {
        let signer = signer();
        let malformed = verify_web_socket_token(
            &signer,
            None,
            "token",
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(None) },
        )
        .unwrap_err();
        assert_eq!(malformed.tag(), "MalformedWebSocketTokenError");

        let (short_lived, _) = issue_web_socket_token(
            &signer,
            "session",
            Some(Duration::from_millis(1)),
            None,
            None,
            timestamp(1000),
        )
        .unwrap();
        let expired = verify_web_socket_token(
            &signer,
            None,
            &short_lived,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(Some(row("session", 10_000))) },
        )
        .unwrap_err();
        assert_eq!(expired.tag(), "WebSocketTokenExpiredError");

        let (token, _) =
            issue_web_socket_token(&signer, "session", None, None, None, timestamp(1000)).unwrap();
        let unknown = verify_web_socket_token(
            &signer,
            None,
            &token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> { Ok(None) },
        )
        .unwrap_err();
        assert_eq!(unknown.tag(), "UnknownWebSocketSessionError");

        let revoked = verify_web_socket_token(
            &signer,
            None,
            &token,
            timestamp(2000),
            |_| -> Result<Option<SessionRow>, String> {
                Ok(Some(SessionRow {
                    revoked_at_ms: Some(1500),
                    ..row("session", 10_000)
                }))
            },
        )
        .unwrap_err();
        assert_eq!(revoked.tag(), "WebSocketSessionRevokedError");
    }

    #[test]
    fn proof_key_lookup_maps_repository_errors() {
        let thumbprint =
            proof_key_thumbprint_of("session", |_| Ok::<_, String>(Some("thumb".to_owned())))
                .unwrap();
        assert_eq!(thumbprint.as_deref(), Some("thumb"));
        let failed =
            proof_key_thumbprint_of("session", |_| Err::<Option<String>, _>("db")).unwrap_err();
        assert_eq!(failed.tag(), "ProofKeySessionsError");
        assert_eq!(failed.message(), "Failed to lookup sessions by proof key.");
    }
}
