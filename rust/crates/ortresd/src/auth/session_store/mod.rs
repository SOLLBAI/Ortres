#![allow(dead_code)]

//! Port of `apps/server/src/auth/SessionStore.ts` lines 1–310 (part 1): the session shapes,
//! credential-change events and error types. The store implementation is in the other parts.
//!
//! `ortres-types` has no auth session contracts yet, so contract-backed ids, scopes, methods,
//! runtime modes, ticket uses, client metadata and sessions are kept in their string/JSON shapes
//! here. Types that hold a credential print without it.

use std::fmt;

use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;

/// `IssuedSession`.
#[derive(Clone, PartialEq)]
pub struct IssuedSession {
    pub session_id: String,
    pub token: String,
    pub method: String,
    pub client: Value,
    pub expires_at: Timestamp,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
}

impl fmt::Debug for IssuedSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedSession")
            .field("session_id", &self.session_id)
            .field("token", &"<redacted>")
            .field("method", &self.method)
            .field("client", &self.client)
            .field("expires_at", &self.expires_at)
            .field("scopes", &self.scopes)
            .field("proof_key_thumbprint", &self.proof_key_thumbprint)
            .finish()
    }
}

/// `VerifiedSession`.
#[derive(Clone, PartialEq)]
pub struct VerifiedSession {
    pub session_id: String,
    pub token: String,
    pub method: String,
    pub client: Value,
    pub expires_at: Option<Timestamp>,
    pub subject: String,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
    pub runtime_mode_ceiling: Option<String>,
    pub peer_link: bool,
}

impl fmt::Debug for VerifiedSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VerifiedSession")
            .field("session_id", &self.session_id)
            .field("token", &"<redacted>")
            .field("method", &self.method)
            .field("client", &self.client)
            .field("expires_at", &self.expires_at)
            .field("subject", &self.subject)
            .field("scopes", &self.scopes)
            .field("proof_key_thumbprint", &self.proof_key_thumbprint)
            .field("runtime_mode_ceiling", &self.runtime_mode_ceiling)
            .field("peer_link", &self.peer_link)
            .finish()
    }
}

/// `VerifiedWebSocketTicket`.
#[derive(Clone, PartialEq)]
pub struct VerifiedWebSocketTicket {
    pub session_id: String,
    pub token: String,
    pub method: String,
    pub client: Value,
    pub expires_at: Option<Timestamp>,
    pub subject: String,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
    pub runtime_mode_ceiling: Option<String>,
    pub peer_link: bool,
    pub audience: Option<String>,
}

impl fmt::Debug for VerifiedWebSocketTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VerifiedWebSocketTicket")
            .field("session_id", &self.session_id)
            .field("token", &"<redacted>")
            .field("method", &self.method)
            .field("client", &self.client)
            .field("expires_at", &self.expires_at)
            .field("subject", &self.subject)
            .field("scopes", &self.scopes)
            .field("proof_key_thumbprint", &self.proof_key_thumbprint)
            .field("runtime_mode_ceiling", &self.runtime_mode_ceiling)
            .field("peer_link", &self.peer_link)
            .field("audience", &self.audience)
            .finish()
    }
}

/// `SessionCredentialChange`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type")]
pub enum SessionCredentialChange {
    #[serde(rename = "clientUpserted")]
    ClientUpserted {
        #[serde(rename = "clientSession")]
        client_session: Value,
    },
    #[serde(rename = "clientRemoved")]
    ClientRemoved {
        #[serde(rename = "sessionId")]
        session_id: String,
    },
}

/// `MalformedSessionTokenError`, `InvalidSessionTokenSignatureError`,
/// `InvalidSessionTokenPayloadError`, `SessionTokenExpiredError`, `UnknownSessionTokenError`,
/// `SessionTokenRevokedError`, `SessionTokenNotRenewableError`,
/// `InvalidSessionExpirationClaimError`, `MalformedWebSocketTokenError`,
/// `InvalidWebSocketTokenSignatureError`, `InvalidWebSocketTokenPayloadError`,
/// `WebSocketTokenExpiredError`, `UnknownWebSocketSessionError`,
/// `WebSocketSessionExpiredError` and `WebSocketSessionRevokedError`.
// The variants are the TS error tags.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Clone, PartialEq)]
pub enum SessionCredentialInvalidError {
    MalformedSessionTokenError,
    InvalidSessionTokenSignatureError,
    InvalidSessionTokenPayloadError {
        cause: String,
    },
    SessionTokenExpiredError {
        session_id: String,
        expires_at: Timestamp,
        observed_at: Timestamp,
    },
    UnknownSessionTokenError {
        session_id: String,
    },
    SessionTokenRevokedError {
        session_id: String,
        revoked_at: Timestamp,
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
    InvalidWebSocketTokenPayloadError {
        cause: String,
    },
    WebSocketTokenExpiredError {
        session_id: String,
        expires_at: Timestamp,
        observed_at: Timestamp,
    },
    UnknownWebSocketSessionError {
        session_id: String,
    },
    WebSocketSessionExpiredError {
        session_id: String,
        expires_at: Timestamp,
        observed_at: Timestamp,
    },
    WebSocketSessionRevokedError {
        session_id: String,
        revoked_at: Timestamp,
    },
}

impl SessionCredentialInvalidError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::MalformedSessionTokenError => "MalformedSessionTokenError",
            Self::InvalidSessionTokenSignatureError => "InvalidSessionTokenSignatureError",
            Self::InvalidSessionTokenPayloadError { .. } => "InvalidSessionTokenPayloadError",
            Self::SessionTokenExpiredError { .. } => "SessionTokenExpiredError",
            Self::UnknownSessionTokenError { .. } => "UnknownSessionTokenError",
            Self::SessionTokenRevokedError { .. } => "SessionTokenRevokedError",
            Self::SessionTokenNotRenewableError { .. } => "SessionTokenNotRenewableError",
            Self::InvalidSessionExpirationClaimError { .. } => "InvalidSessionExpirationClaimError",
            Self::MalformedWebSocketTokenError => "MalformedWebSocketTokenError",
            Self::InvalidWebSocketTokenSignatureError => "InvalidWebSocketTokenSignatureError",
            Self::InvalidWebSocketTokenPayloadError { .. } => "InvalidWebSocketTokenPayloadError",
            Self::WebSocketTokenExpiredError { .. } => "WebSocketTokenExpiredError",
            Self::UnknownWebSocketSessionError { .. } => "UnknownWebSocketSessionError",
            Self::WebSocketSessionExpiredError { .. } => "WebSocketSessionExpiredError",
            Self::WebSocketSessionRevokedError { .. } => "WebSocketSessionRevokedError",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::MalformedSessionTokenError => "Malformed session token.",
            Self::InvalidSessionTokenSignatureError => "Invalid session token signature.",
            Self::InvalidSessionTokenPayloadError { .. } => "Invalid session token payload.",
            Self::SessionTokenExpiredError { .. } => "Session token expired.",
            Self::UnknownSessionTokenError { .. } => "Unknown session token.",
            Self::SessionTokenRevokedError { .. } => "Session token revoked.",
            Self::SessionTokenNotRenewableError { .. } => {
                "Session token cannot be renewed with this key."
            }
            Self::InvalidSessionExpirationClaimError { .. } => "Invalid `exp` claim",
            Self::MalformedWebSocketTokenError => "Malformed websocket token.",
            Self::InvalidWebSocketTokenSignatureError => "Invalid websocket token signature.",
            Self::InvalidWebSocketTokenPayloadError { .. } => "Invalid websocket token payload.",
            Self::WebSocketTokenExpiredError { .. } => "Websocket token expired.",
            Self::UnknownWebSocketSessionError { .. } => "Unknown websocket session.",
            Self::WebSocketSessionExpiredError { .. } => "Websocket session expired.",
            Self::WebSocketSessionRevokedError { .. } => "Websocket session revoked.",
        }
    }
}

impl fmt::Display for SessionCredentialInvalidError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SessionCredentialInvalidError {}

/// `isSessionCredentialInvalidError`: every value of [`SessionCredentialInvalidError`] is one of
/// its variants, as `Schema.is` over the union.
pub fn is_session_credential_invalid_error(_error: &SessionCredentialInvalidError) -> bool {
    true
}

/// `sessionCredentialInternalErrorContext`: the `cause: Schema.Defect()` field the internal
/// errors share, kept as the defect's string form.
pub type SessionCredentialInternalErrorContext = String;

/// `SessionClaimsEncodingError.operation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionClaimsEncodingOperation {
    EncodeSessionClaims,
    EncodeWebsocketClaims,
}

impl SessionClaimsEncodingOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EncodeSessionClaims => "encode_session_claims",
            Self::EncodeWebsocketClaims => "encode_websocket_claims",
        }
    }
}

/// `SessionClaimsEncodingError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionClaimsEncodingError {
    pub session_id: String,
    pub operation: SessionClaimsEncodingOperation,
    pub cause: SessionCredentialInternalErrorContext,
}

impl SessionClaimsEncodingError {
    pub fn tag(&self) -> &'static str {
        "SessionClaimsEncodingError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to encode claims"
    }
}

impl fmt::Display for SessionClaimsEncodingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SessionClaimsEncodingError {}

/// `SessionCredentialIssueError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCredentialIssueError {
    pub session_id: Option<String>,
    pub cause: SessionCredentialInternalErrorContext,
}

impl SessionCredentialIssueError {
    pub fn tag(&self) -> &'static str {
        "SessionCredentialIssueError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to issue session credential."
    }
}

impl fmt::Display for SessionCredentialIssueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SessionCredentialIssueError {}

/// `SessionCredentialVerificationError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionCredentialVerificationError {
    pub session_id: String,
    pub cause: SessionCredentialInternalErrorContext,
}

impl SessionCredentialVerificationError {
    pub fn tag(&self) -> &'static str {
        "SessionCredentialVerificationError"
    }

    pub fn message(&self) -> &'static str {
        "Failed to verify session credential."
    }
}

impl fmt::Display for SessionCredentialVerificationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for SessionCredentialVerificationError {}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cause() -> String {
        "disk".to_string()
    }

    #[test]
    fn invalid_errors_keep_their_tags_and_messages() {
        use SessionCredentialInvalidError as Error;
        for (error, tag, message) in [
            (
                Error::MalformedSessionTokenError,
                "MalformedSessionTokenError",
                "Malformed session token.",
            ),
            (
                Error::InvalidSessionTokenSignatureError,
                "InvalidSessionTokenSignatureError",
                "Invalid session token signature.",
            ),
            (
                Error::InvalidSessionTokenPayloadError { cause: cause() },
                "InvalidSessionTokenPayloadError",
                "Invalid session token payload.",
            ),
            (
                Error::SessionTokenExpiredError {
                    session_id: "session".into(),
                    expires_at: Timestamp::UNIX_EPOCH,
                    observed_at: Timestamp::UNIX_EPOCH,
                },
                "SessionTokenExpiredError",
                "Session token expired.",
            ),
            (
                Error::UnknownSessionTokenError {
                    session_id: "session".into(),
                },
                "UnknownSessionTokenError",
                "Unknown session token.",
            ),
            (
                Error::SessionTokenRevokedError {
                    session_id: "session".into(),
                    revoked_at: Timestamp::UNIX_EPOCH,
                },
                "SessionTokenRevokedError",
                "Session token revoked.",
            ),
            (
                Error::SessionTokenNotRenewableError {
                    session_id: "session".into(),
                },
                "SessionTokenNotRenewableError",
                "Session token cannot be renewed with this key.",
            ),
            (
                Error::InvalidSessionExpirationClaimError {
                    session_id: "session".into(),
                    expiration_claim: 0.0,
                },
                "InvalidSessionExpirationClaimError",
                "Invalid `exp` claim",
            ),
            (
                Error::MalformedWebSocketTokenError,
                "MalformedWebSocketTokenError",
                "Malformed websocket token.",
            ),
            (
                Error::InvalidWebSocketTokenSignatureError,
                "InvalidWebSocketTokenSignatureError",
                "Invalid websocket token signature.",
            ),
            (
                Error::InvalidWebSocketTokenPayloadError { cause: cause() },
                "InvalidWebSocketTokenPayloadError",
                "Invalid websocket token payload.",
            ),
            (
                Error::WebSocketTokenExpiredError {
                    session_id: "session".into(),
                    expires_at: Timestamp::UNIX_EPOCH,
                    observed_at: Timestamp::UNIX_EPOCH,
                },
                "WebSocketTokenExpiredError",
                "Websocket token expired.",
            ),
            (
                Error::UnknownWebSocketSessionError {
                    session_id: "session".into(),
                },
                "UnknownWebSocketSessionError",
                "Unknown websocket session.",
            ),
            (
                Error::WebSocketSessionExpiredError {
                    session_id: "session".into(),
                    expires_at: Timestamp::UNIX_EPOCH,
                    observed_at: Timestamp::UNIX_EPOCH,
                },
                "WebSocketSessionExpiredError",
                "Websocket session expired.",
            ),
            (
                Error::WebSocketSessionRevokedError {
                    session_id: "session".into(),
                    revoked_at: Timestamp::UNIX_EPOCH,
                },
                "WebSocketSessionRevokedError",
                "Websocket session revoked.",
            ),
        ] {
            assert_eq!(error.tag(), tag);
            assert_eq!(error.to_string(), message);
            assert!(is_session_credential_invalid_error(&error));
        }
    }

    #[test]
    fn internal_errors_keep_their_tags_and_messages() {
        let encoding = SessionClaimsEncodingError {
            session_id: "session".into(),
            operation: SessionClaimsEncodingOperation::EncodeSessionClaims,
            cause: cause(),
        };
        assert_eq!(encoding.tag(), "SessionClaimsEncodingError");
        assert_eq!(encoding.to_string(), "Failed to encode claims");
        assert_eq!(
            SessionClaimsEncodingOperation::EncodeWebsocketClaims.as_str(),
            "encode_websocket_claims"
        );

        let issue = SessionCredentialIssueError {
            session_id: None,
            cause: cause(),
        };
        assert_eq!(issue.tag(), "SessionCredentialIssueError");
        assert_eq!(issue.to_string(), "Failed to issue session credential.");

        let verification = SessionCredentialVerificationError {
            session_id: "session".into(),
            cause: cause(),
        };
        assert_eq!(verification.tag(), "SessionCredentialVerificationError");
        assert_eq!(
            verification.to_string(),
            "Failed to verify session credential."
        );
    }

    #[test]
    fn changes_serialize_as_the_client_reads_them() {
        let session = json!({
            "sessionId": "session",
            "subject": "owner",
            "scopes": ["orchestration:read"],
            "method": "browser-session-cookie",
            "client": { "deviceType": "desktop" },
            "issuedAt": "2026-01-01T00:00:00.000Z",
            "expiresAt": "2026-01-01T01:00:00.000Z",
            "lastConnectedAt": null,
            "connected": false,
            "current": false
        });
        assert_eq!(
            serde_json::to_value(SessionCredentialChange::ClientUpserted {
                client_session: session.clone(),
            })
            .unwrap(),
            json!({ "type": "clientUpserted", "clientSession": session })
        );
        assert_eq!(
            serde_json::to_value(SessionCredentialChange::ClientRemoved {
                session_id: "session".into(),
            })
            .unwrap(),
            json!({ "type": "clientRemoved", "sessionId": "session" })
        );
    }

    #[test]
    fn credentials_do_not_print_their_tokens() {
        let issued = IssuedSession {
            session_id: "session".into(),
            token: "SECRETTOKEN".into(),
            method: "browser-session-cookie".into(),
            client: json!({ "deviceType": "desktop" }),
            expires_at: Timestamp::UNIX_EPOCH,
            scopes: vec!["orchestration:read".into()],
            proof_key_thumbprint: None,
        };
        assert!(!format!("{issued:?}").contains("SECRETTOKEN"));
        let verified = VerifiedSession {
            session_id: "session".into(),
            token: "SECRETTOKEN".into(),
            method: "browser-session-cookie".into(),
            client: json!({ "deviceType": "desktop" }),
            expires_at: None,
            subject: "owner".into(),
            scopes: vec!["orchestration:read".into()],
            proof_key_thumbprint: None,
            runtime_mode_ceiling: None,
            peer_link: false,
        };
        assert!(!format!("{verified:?}").contains("SECRETTOKEN"));
        let ticket = VerifiedWebSocketTicket {
            session_id: "session".into(),
            token: "SECRETTOKEN".into(),
            method: "browser-session-cookie".into(),
            client: json!({ "deviceType": "desktop" }),
            expires_at: None,
            subject: "owner".into(),
            scopes: vec!["orchestration:read".into()],
            proof_key_thumbprint: None,
            runtime_mode_ceiling: None,
            peer_link: false,
            audience: None,
        };
        assert!(!format!("{ticket:?}").contains("SECRETTOKEN"));
    }
}
