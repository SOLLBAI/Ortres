#![allow(dead_code)]

//! Session and websocket token verification, ported from `SessionStore.verify`,
//! `SessionStore.verifyWebSocketToken`, the token encoding of `SessionStore.issue` and
//! `ReusableDevAuth.ts` in `apps/server/src/auth/` (#1137).
//!
//! A token is `<base64url claims JSON>.<base64url HMAC-SHA256 of the first part>`, signed
//! with the `server-signing-key` secret through [`PayloadSigner`]. The checks run in
//! Node's order and fail with Node's error tags, so a client cannot tell which server
//! answered. The `AuthSessions` row is read through a caller-supplied lookup, since who
//! writes that table during the move is still open (#1021); issuing, renewing and
//! revoking sessions stay in Node.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::auth_utils::{base64_url_decode_utf8, base64_url_encode, js_trim};
use crate::payload_signer::PayloadSigner;

/// `AuthEnvironmentScope` in `packages/contracts/src/auth.ts`, `review:write` included:
/// it is still decoded from existing credentials.
pub const AUTH_ENVIRONMENT_SCOPES: &[&str] = &[
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "providers:manage",
    "environment:maintain",
    "preview:operate",
    "diagnostics:read",
    "terminal:read",
    "terminal:operate",
    "filesystem:read",
    "filesystem:write",
    "review:write",
    "source-control:write",
    "access:read",
    "access:write",
    "relay:read",
    "relay:write",
    "relay:configure",
];

/// `ServerAuthSessionMethod`.
pub const SESSION_METHODS: &[&str] = &[
    "browser-session-cookie",
    "bearer-access-token",
    "dpop-access-token",
];

/// `RuntimeMode` in `packages/contracts/src/providerPolicy.ts`.
pub const RUNTIME_MODES: &[&str] = &[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
];

/// `AuthWebSocketTicketUse`.
pub const WEBSOCKET_TICKET_USES: &[&str] = &["rpc", "media"];

pub const SIGNING_SECRET_NAME: &str = "server-signing-key";
pub const REUSABLE_DEV_SESSION_PREFIX: &str = "dev-auth-";

/// Milliseconds a JavaScript `Date` can hold either side of the epoch.
const MAX_DATE_MILLIS: f64 = 8.64e15;

/// The `client` record of an `AuthSessions` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionClientRecord {
    pub label: Option<String>,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub device_type: String,
    pub os: Option<String>,
    pub browser: Option<String>,
}

impl SessionClientRecord {
    /// `toClientMetadata`: empty and missing fields are left out; `deviceType` always stays.
    pub fn to_client_metadata(&self) -> Value {
        let mut out = Map::new();
        let mut put = |key: &str, value: &Option<String>| {
            if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
                out.insert(key.to_owned(), Value::String(value.clone()));
            }
        };
        put("label", &self.label);
        put("ipAddress", &self.ip_address);
        put("userAgent", &self.user_agent);
        out.insert(
            "deviceType".to_owned(),
            Value::String(self.device_type.clone()),
        );
        let mut put = |key: &str, value: &Option<String>| {
            if let Some(value) = value.as_ref().filter(|value| !value.is_empty()) {
                out.insert(key.to_owned(), Value::String(value.clone()));
            }
        };
        put("os", &self.os);
        put("browser", &self.browser);
        Value::Object(out)
    }
}

/// The fields of an `AuthSessions` row that verification reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub session_id: String,
    pub subject: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub client: SessionClientRecord,
    pub expires_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedSession {
    pub session_id: String,
    pub method: String,
    pub client: Value,
    /// Always set here; Node's type allows none only for sessions this port does not make.
    pub expires_at_ms: i64,
    pub subject: String,
    pub scopes: Vec<String>,
    pub proof_key_thumbprint: Option<String>,
    pub runtime_mode_ceiling: Option<String>,
    pub peer_link: bool,
    /// Set on websocket tickets only.
    pub audience: Option<String>,
}

/// `SessionCredentialError`: the refusals (`SessionCredentialInvalidError`) and the two
/// internal errors verification can raise. `E` is the error of the signer's key loader.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionTokenError<E> {
    MalformedSessionToken,
    InvalidSessionTokenSignature,
    InvalidSessionTokenPayload,
    SessionTokenExpired {
        session_id: String,
        expires_at_ms: i64,
        observed_at_ms: i64,
    },
    UnknownSessionToken {
        session_id: String,
    },
    SessionTokenRevoked {
        session_id: String,
        revoked_at_ms: i64,
    },
    InvalidSessionExpirationClaim {
        session_id: String,
        expiration_claim: f64,
    },
    MalformedWebSocketToken,
    InvalidWebSocketTokenSignature,
    InvalidWebSocketTokenPayload,
    WebSocketTokenExpired {
        session_id: String,
        expires_at_ms: i64,
        observed_at_ms: i64,
    },
    UnknownWebSocketSession {
        session_id: String,
    },
    WebSocketSessionExpired {
        session_id: String,
        expires_at_ms: i64,
        observed_at_ms: i64,
    },
    WebSocketSessionRevoked {
        session_id: String,
        revoked_at_ms: i64,
    },
    /// `SessionCredentialVerificationError`: the session row could not be read.
    SessionCredentialVerification {
        session_id: String,
        cause: String,
    },
    /// `WebSocketTokenVerificationError`.
    WebSocketTokenVerification {
        session_id: String,
        cause: String,
    },
    /// The signing key could not be loaded. In Node this is the secret store's error.
    SigningKey(E),
}

impl<E> SessionTokenError<E> {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::MalformedSessionToken => "MalformedSessionTokenError",
            Self::InvalidSessionTokenSignature => "InvalidSessionTokenSignatureError",
            Self::InvalidSessionTokenPayload => "InvalidSessionTokenPayloadError",
            Self::SessionTokenExpired { .. } => "SessionTokenExpiredError",
            Self::UnknownSessionToken { .. } => "UnknownSessionTokenError",
            Self::SessionTokenRevoked { .. } => "SessionTokenRevokedError",
            Self::InvalidSessionExpirationClaim { .. } => "InvalidSessionExpirationClaimError",
            Self::MalformedWebSocketToken => "MalformedWebSocketTokenError",
            Self::InvalidWebSocketTokenSignature => "InvalidWebSocketTokenSignatureError",
            Self::InvalidWebSocketTokenPayload => "InvalidWebSocketTokenPayloadError",
            Self::WebSocketTokenExpired { .. } => "WebSocketTokenExpiredError",
            Self::UnknownWebSocketSession { .. } => "UnknownWebSocketSessionError",
            Self::WebSocketSessionExpired { .. } => "WebSocketSessionExpiredError",
            Self::WebSocketSessionRevoked { .. } => "WebSocketSessionRevokedError",
            Self::SessionCredentialVerification { .. } => "SessionCredentialVerificationError",
            Self::WebSocketTokenVerification { .. } => "WebSocketTokenVerificationError",
            Self::SigningKey(_) => "SecretStoreError",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::MalformedSessionToken => "Malformed session token.",
            Self::InvalidSessionTokenSignature => "Invalid session token signature.",
            Self::InvalidSessionTokenPayload => "Invalid session token payload.",
            Self::SessionTokenExpired { .. } => "Session token expired.",
            Self::UnknownSessionToken { .. } => "Unknown session token.",
            Self::SessionTokenRevoked { .. } => "Session token revoked.",
            Self::InvalidSessionExpirationClaim { .. } => "Invalid `exp` claim",
            Self::MalformedWebSocketToken => "Malformed websocket token.",
            Self::InvalidWebSocketTokenSignature => "Invalid websocket token signature.",
            Self::InvalidWebSocketTokenPayload => "Invalid websocket token payload.",
            Self::WebSocketTokenExpired { .. } => "Websocket token expired.",
            Self::UnknownWebSocketSession { .. } => "Unknown websocket session.",
            Self::WebSocketSessionExpired { .. } => "Websocket session expired.",
            Self::WebSocketSessionRevoked { .. } => "Websocket session revoked.",
            Self::SessionCredentialVerification { .. } => "Failed to verify session credential.",
            Self::WebSocketTokenVerification { .. } => "Failed to verify websocket token.",
            Self::SigningKey(_) => "Failed to load the session signing key.",
        }
    }

    /// Whether this is a `SessionCredentialInvalidError`: the credential is refused, not
    /// the server failing.
    pub fn is_invalid_credential(&self) -> bool {
        !matches!(
            self,
            Self::SessionCredentialVerification { .. }
                | Self::WebSocketTokenVerification { .. }
                | Self::SigningKey(_)
        )
    }
}

/// `resolveReusableDevAuth`: a fixed token for `web` mode with a dev URL.
#[derive(Clone)]
pub struct ReusableDevAuth {
    hash: [u8; 32],
    pub session_id: String,
    pub cookie_name: String,
}

impl std::fmt::Debug for ReusableDevAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReusableDevAuth")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl ReusableDevAuth {
    pub fn resolve(mode: &str, has_dev_url: bool, dev_auth_token: Option<&str>) -> Option<Self> {
        if mode != "web" || !has_dev_url {
            return None;
        }
        let token = dev_auth_token.filter(|token| !token.is_empty())?;
        let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let token_id = hex::encode(hash);
        Some(Self {
            hash,
            session_id: format!("{REUSABLE_DEV_SESSION_PREFIX}{token_id}"),
            cookie_name: format!("t3_dev_session_{token_id}"),
        })
    }

    /// Compares SHA-256 digests in constant time, as `Mac.timingSafeEqual` does in Node.
    pub fn matches(&self, credential: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(credential.as_bytes()).into();
        self.hash.ct_eq(&digest).into()
    }
}

struct SessionClaims {
    sid: String,
    sub: String,
    method: String,
    jkt: Option<String>,
    rtc: Option<String>,
    plk: bool,
    exp: f64,
}

struct WebSocketClaims {
    sid: String,
    aud: Option<String>,
    jkt: Option<String>,
    exp: f64,
}

/// The fields of a session token, as `SessionStore.issue` writes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSessionClaims {
    pub sid: String,
    pub sub: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub jkt: Option<String>,
    pub rtc: Option<String>,
    pub peer_link: bool,
    pub renewable: bool,
    pub iat_ms: i64,
    pub exp_ms: i64,
}

/// `signClaims`: the token `SessionStore.issue` hands out for these claims, byte for byte.
pub fn encode_session_token<E>(
    signer: &PayloadSigner<E>,
    claims: &IssueSessionClaims,
) -> Result<String, E> {
    let mut object = Map::new();
    object.insert("v".to_owned(), Value::from(1));
    object.insert("kind".to_owned(), Value::from("session"));
    object.insert("sid".to_owned(), Value::from(claims.sid.as_str()));
    object.insert("sub".to_owned(), Value::from(claims.sub.as_str()));
    object.insert(
        "scopes".to_owned(),
        Value::Array(
            claims
                .scopes
                .iter()
                .map(|scope| Value::from(scope.as_str()))
                .collect(),
        ),
    );
    object.insert("method".to_owned(), Value::from(claims.method.as_str()));
    if let Some(jkt) = claims.jkt.as_deref().filter(|jkt| !jkt.is_empty()) {
        object.insert("jkt".to_owned(), Value::from(jkt));
    }
    if let Some(rtc) = claims.rtc.as_deref().filter(|rtc| !rtc.is_empty()) {
        object.insert("rtc".to_owned(), Value::from(rtc));
    }
    if claims.peer_link {
        object.insert("plk".to_owned(), Value::from(1));
    }
    if claims.renewable {
        object.insert("rnw".to_owned(), Value::from(1));
    }
    object.insert("iat".to_owned(), Value::from(claims.iat_ms));
    object.insert("exp".to_owned(), Value::from(claims.exp_ms));
    let encoded_payload = base64_url_encode(Value::Object(object).to_string());
    let signature = signer.sign(&encoded_payload)?;
    Ok(format!("{encoded_payload}.{signature}"))
}

/// `token.split(".")` destructured as `[payload, signature]`: parts after the second are
/// ignored, as in Node.
fn split_token(token: &str) -> Option<(&str, &str)> {
    let mut parts = token.split('.');
    let payload = parts.next().filter(|part| !part.is_empty())?;
    let signature = parts.next().filter(|part| !part.is_empty())?;
    Some((payload, signature))
}

fn number(object: &Map<String, Value>, key: &str) -> Option<f64> {
    object.get(key)?.as_f64()
}

fn is_literal_number(object: &Map<String, Value>, key: &str, allowed: &[f64]) -> bool {
    number(object, key).is_some_and(|value| allowed.contains(&value))
}

fn string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key)?.as_str().map(str::to_owned)
}

/// An optional key: absent is `Some(None)`, a wrong type is `None`.
fn optional_string(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

fn optional_literal(
    object: &Map<String, Value>,
    key: &str,
    allowed: &[&str],
) -> Option<Option<String>> {
    match optional_string(object, key)? {
        Some(value) if !allowed.contains(&value.as_str()) => None,
        other => Some(other),
    }
}

/// `AuthSessionId`: trimmed, then non-blank.
fn session_id(object: &Map<String, Value>) -> Option<String> {
    let raw = object.get("sid")?.as_str()?;
    let trimmed = js_trim(raw);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_object(encoded_payload: &str) -> Option<Map<String, Value>> {
    let text = base64_url_decode_utf8(encoded_payload)?;
    match serde_json::from_str(&text).ok()? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

fn decode_session_claims(encoded_payload: &str) -> Option<SessionClaims> {
    let object = parse_object(encoded_payload)?;
    if !is_literal_number(&object, "v", &[1.0, 2.0])
        || object.get("kind").and_then(Value::as_str) != Some("session")
    {
        return None;
    }
    let sid = session_id(&object)?;
    let sub = string(&object, "sub")?;
    let scopes = object.get("scopes")?.as_array()?;
    if !scopes.iter().all(|scope| {
        scope
            .as_str()
            .is_some_and(|scope| AUTH_ENVIRONMENT_SCOPES.contains(&scope))
    }) {
        return None;
    }
    let method = string(&object, "method")?;
    if !SESSION_METHODS.contains(&method.as_str()) {
        return None;
    }
    let jkt = optional_string(&object, "jkt")?;
    let rtc = optional_literal(&object, "rtc", RUNTIME_MODES)?;
    let plk = match object.get("plk") {
        None => false,
        Some(_) if is_literal_number(&object, "plk", &[1.0]) => true,
        Some(_) => return None,
    };
    if object.contains_key("rnw") && !is_literal_number(&object, "rnw", &[1.0]) {
        return None;
    }
    number(&object, "iat")?;
    let exp = number(&object, "exp")?;
    Some(SessionClaims {
        sid,
        sub,
        method,
        jkt,
        rtc,
        plk,
        exp,
    })
}

fn decode_websocket_claims(encoded_payload: &str) -> Option<WebSocketClaims> {
    let object = parse_object(encoded_payload)?;
    if !is_literal_number(&object, "v", &[1.0])
        || object.get("kind").and_then(Value::as_str) != Some("websocket")
    {
        return None;
    }
    let sid = session_id(&object)?;
    let aud = optional_literal(&object, "aud", WEBSOCKET_TICKET_USES)?;
    let jkt = optional_string(&object, "jkt")?;
    number(&object, "iat")?;
    let exp = number(&object, "exp")?;
    Some(WebSocketClaims { sid, aud, jkt, exp })
}

/// `DateTime.make(ms)`: `None` outside a JavaScript `Date`'s range; fractions are cut
/// toward zero, as `new Date` does.
fn date_millis(value: f64) -> Option<i64> {
    (value.is_finite() && value.abs() <= MAX_DATE_MILLIS).then(|| value.trunc() as i64)
}

/// `SessionStore.verify`. `lookup` reads the `AuthSessions` row by id; its error becomes
/// `SessionCredentialVerificationError`.
pub fn verify_session_token<E, L>(
    signer: &PayloadSigner<E>,
    dev_auth: Option<&ReusableDevAuth>,
    token: &str,
    now_ms: i64,
    lookup: impl FnOnce(&str) -> Result<Option<SessionRow>, L>,
) -> Result<VerifiedSession, SessionTokenError<E>>
where
    L: std::fmt::Display,
{
    if let Some(dev_auth) = dev_auth.filter(|dev_auth| dev_auth.matches(token)) {
        let session_id = dev_auth.session_id.clone();
        let row = lookup(&session_id)
            .map_err(|cause| SessionTokenError::SessionCredentialVerification {
                session_id: session_id.clone(),
                cause: cause.to_string(),
            })?
            .ok_or_else(|| SessionTokenError::UnknownSessionToken {
                session_id: session_id.clone(),
            })?;
        if let Some(revoked_at_ms) = row.revoked_at_ms {
            return Err(SessionTokenError::SessionTokenRevoked {
                session_id,
                revoked_at_ms,
            });
        }
        if row.expires_at_ms <= now_ms {
            return Err(SessionTokenError::SessionTokenExpired {
                session_id,
                expires_at_ms: row.expires_at_ms,
                observed_at_ms: now_ms,
            });
        }
        return Ok(VerifiedSession {
            session_id: row.session_id,
            method: row.method,
            client: row.client.to_client_metadata(),
            expires_at_ms: row.expires_at_ms,
            subject: row.subject,
            scopes: row.scopes,
            proof_key_thumbprint: None,
            runtime_mode_ceiling: None,
            peer_link: false,
            audience: None,
        });
    }

    let (encoded_payload, signature) =
        split_token(token).ok_or(SessionTokenError::MalformedSessionToken)?;
    if !signer
        .verify(encoded_payload, signature)
        .map_err(SessionTokenError::SigningKey)?
    {
        return Err(SessionTokenError::InvalidSessionTokenSignature);
    }
    // Node throws a defect when a signed payload is not base64url; that is refused here.
    let claims = decode_session_claims(encoded_payload)
        .ok_or(SessionTokenError::InvalidSessionTokenPayload)?;

    let Some(expires_at_ms) = date_millis(claims.exp) else {
        return Err(SessionTokenError::InvalidSessionExpirationClaim {
            session_id: claims.sid,
            expiration_claim: claims.exp,
        });
    };
    // A peer link's session renews while it is used and its token is never reissued, so
    // the session row holds its deadline, not the token.
    let row_holds_deadline = claims.plk;
    if !row_holds_deadline && claims.exp <= now_ms as f64 {
        return Err(SessionTokenError::SessionTokenExpired {
            session_id: claims.sid,
            expires_at_ms,
            observed_at_ms: now_ms,
        });
    }

    let row = lookup(&claims.sid)
        .map_err(|cause| SessionTokenError::SessionCredentialVerification {
            session_id: claims.sid.clone(),
            cause: cause.to_string(),
        })?
        .ok_or_else(|| SessionTokenError::UnknownSessionToken {
            session_id: claims.sid.clone(),
        })?;
    if let Some(revoked_at_ms) = row.revoked_at_ms {
        return Err(SessionTokenError::SessionTokenRevoked {
            session_id: claims.sid,
            revoked_at_ms,
        });
    }
    if row_holds_deadline && row.expires_at_ms <= now_ms {
        return Err(SessionTokenError::SessionTokenExpired {
            session_id: claims.sid,
            expires_at_ms: row.expires_at_ms,
            observed_at_ms: now_ms,
        });
    }

    Ok(VerifiedSession {
        session_id: claims.sid,
        method: claims.method,
        client: row.client.to_client_metadata(),
        expires_at_ms: if row_holds_deadline {
            row.expires_at_ms
        } else {
            expires_at_ms
        },
        subject: claims.sub,
        // The row's scopes, not the token's: a narrowed session narrows its old tokens.
        scopes: row.scopes,
        proof_key_thumbprint: claims.jkt.filter(|jkt| !jkt.is_empty()),
        runtime_mode_ceiling: claims.rtc.filter(|rtc| !rtc.is_empty()),
        peer_link: claims.plk,
        audience: None,
    })
}

/// `SessionStore.verifyWebSocketToken`.
pub fn verify_websocket_token<E, L>(
    signer: &PayloadSigner<E>,
    dev_auth: Option<&ReusableDevAuth>,
    token: &str,
    now_ms: i64,
    lookup: impl FnOnce(&str) -> Result<Option<SessionRow>, L>,
) -> Result<VerifiedSession, SessionTokenError<E>>
where
    L: std::fmt::Display,
{
    let (encoded_payload, signature) =
        split_token(token).ok_or(SessionTokenError::MalformedWebSocketToken)?;
    if !signer
        .verify(encoded_payload, signature)
        .map_err(SessionTokenError::SigningKey)?
    {
        return Err(SessionTokenError::InvalidWebSocketTokenSignature);
    }
    let claims = decode_websocket_claims(encoded_payload)
        .ok_or(SessionTokenError::InvalidWebSocketTokenPayload)?;
    if claims.sid.starts_with(REUSABLE_DEV_SESSION_PREFIX)
        && dev_auth.is_none_or(|dev_auth| dev_auth.session_id != claims.sid)
    {
        return Err(SessionTokenError::UnknownWebSocketSession {
            session_id: claims.sid,
        });
    }

    let Some(expires_at_ms) = date_millis(claims.exp) else {
        return Err(SessionTokenError::InvalidSessionExpirationClaim {
            session_id: claims.sid,
            expiration_claim: claims.exp,
        });
    };
    if claims.exp <= now_ms as f64 {
        return Err(SessionTokenError::WebSocketTokenExpired {
            session_id: claims.sid,
            expires_at_ms,
            observed_at_ms: now_ms,
        });
    }

    let row = lookup(&claims.sid)
        .map_err(|cause| SessionTokenError::WebSocketTokenVerification {
            session_id: claims.sid.clone(),
            cause: cause.to_string(),
        })?
        .ok_or_else(|| SessionTokenError::UnknownWebSocketSession {
            session_id: claims.sid.clone(),
        })?;
    if row.expires_at_ms <= now_ms {
        return Err(SessionTokenError::WebSocketSessionExpired {
            session_id: claims.sid,
            expires_at_ms: row.expires_at_ms,
            observed_at_ms: now_ms,
        });
    }
    if let Some(revoked_at_ms) = row.revoked_at_ms {
        return Err(SessionTokenError::WebSocketSessionRevoked {
            session_id: claims.sid,
            revoked_at_ms,
        });
    }

    Ok(VerifiedSession {
        session_id: row.session_id,
        method: row.method,
        client: row.client.to_client_metadata(),
        expires_at_ms: row.expires_at_ms,
        subject: row.subject,
        scopes: row.scopes,
        proof_key_thumbprint: claims.jkt.filter(|jkt| !jkt.is_empty()),
        runtime_mode_ceiling: None,
        peer_link: false,
        audience: claims.aud.filter(|aud| !aud.is_empty()),
    })
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;
    use crate::auth_utils::base64_url_decode;
    use crate::payload_signer::from_secret;
    use std::convert::Infallible;

    fn fixture() -> Value {
        let raw = include_str!("../../../../fixtures/auth/session-tokens.json");
        serde_json::from_str(raw).unwrap_or(Value::Null)
    }

    fn signer(fixture: &Value) -> PayloadSigner<Infallible> {
        let key = fixture["signingKeyBase64Url"]
            .as_str()
            .and_then(base64_url_decode)
            .unwrap_or_default();
        from_secret(&key).unwrap_or_else(|| panic!("fixture has no signing key"))
    }

    fn opt_string(value: &Value) -> Option<String> {
        value.as_str().map(str::to_owned)
    }

    fn row_from(value: &Value) -> Option<SessionRow> {
        let object = value.as_object()?;
        let client = &object["client"];
        Some(SessionRow {
            session_id: opt_string(&object["sessionId"])?,
            subject: opt_string(&object["subject"])?,
            scopes: object["scopes"]
                .as_array()?
                .iter()
                .filter_map(opt_string)
                .collect(),
            method: opt_string(&object["method"])?,
            client: SessionClientRecord {
                label: opt_string(&client["label"]),
                ip_address: opt_string(&client["ipAddress"]),
                user_agent: opt_string(&client["userAgent"]),
                device_type: opt_string(&client["deviceType"])?,
                os: opt_string(&client["os"]),
                browser: opt_string(&client["browser"]),
            },
            expires_at_ms: object["expiresAtMs"].as_i64()?,
            revoked_at_ms: object["revokedAtMs"].as_i64(),
        })
    }

    fn verified_json(verified: &VerifiedSession) -> Value {
        let mut out = Map::new();
        out.insert(
            "sessionId".into(),
            Value::from(verified.session_id.as_str()),
        );
        out.insert("method".into(), Value::from(verified.method.as_str()));
        out.insert("subject".into(), Value::from(verified.subject.as_str()));
        out.insert(
            "scopes".into(),
            Value::Array(
                verified
                    .scopes
                    .iter()
                    .map(|s| Value::from(s.as_str()))
                    .collect(),
            ),
        );
        out.insert("client".into(), verified.client.clone());
        out.insert("expiresAtMs".into(), Value::from(verified.expires_at_ms));
        if let Some(jkt) = &verified.proof_key_thumbprint {
            out.insert("proofKeyThumbprint".into(), Value::from(jkt.as_str()));
        }
        if let Some(rtc) = &verified.runtime_mode_ceiling {
            out.insert("runtimeModeCeiling".into(), Value::from(rtc.as_str()));
        }
        if verified.peer_link {
            out.insert("peerLink".into(), Value::Bool(true));
        }
        if let Some(aud) = &verified.audience {
            out.insert("audience".into(), Value::from(aud.as_str()));
        }
        Value::Object(out)
    }

    fn error_json(error: &SessionTokenError<Infallible>) -> Value {
        let mut out = Map::new();
        out.insert("tag".into(), Value::from(error.tag()));
        out.insert("message".into(), Value::from(error.message()));
        use SessionTokenError as Error;
        match error {
            Error::SessionTokenExpired {
                session_id,
                expires_at_ms,
                observed_at_ms,
            }
            | Error::WebSocketTokenExpired {
                session_id,
                expires_at_ms,
                observed_at_ms,
            }
            | Error::WebSocketSessionExpired {
                session_id,
                expires_at_ms,
                observed_at_ms,
            } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
                out.insert("expiresAtMs".into(), Value::from(*expires_at_ms));
                out.insert("observedAtMs".into(), Value::from(*observed_at_ms));
            }
            Error::SessionTokenRevoked {
                session_id,
                revoked_at_ms,
            }
            | Error::WebSocketSessionRevoked {
                session_id,
                revoked_at_ms,
            } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
                out.insert("revokedAtMs".into(), Value::from(*revoked_at_ms));
            }
            Error::UnknownSessionToken { session_id }
            | Error::UnknownWebSocketSession { session_id } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
            }
            Error::InvalidSessionExpirationClaim {
                session_id,
                expiration_claim,
            } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
                // Node records the claim as a JS number; these fixtures hold integers.
                out.insert(
                    "expirationClaim".into(),
                    Value::from(*expiration_claim as i64),
                );
            }
            _ => {}
        }
        Value::Object(out)
    }

    #[test]
    fn matches_node_for_every_recorded_check() {
        let fixture = fixture();
        let signer = signer(&fixture);
        let checks = fixture["checks"].as_array().cloned().unwrap_or_default();
        assert!(checks.len() > 40, "fixture has {} checks", checks.len());
        for check in checks {
            let name = check["name"].as_str().unwrap_or_default();
            let token = check["token"].as_str().unwrap_or_default();
            let now_ms = check["nowMs"].as_i64().unwrap_or_default();
            let row = row_from(&check["row"]);
            let lookup = |sid: &str| -> Result<Option<SessionRow>, String> {
                Ok(row.clone().filter(|row| row.session_id == sid))
            };
            let result = if check["kind"] == "session" {
                verify_session_token(&signer, None, token, now_ms, lookup)
            } else {
                verify_websocket_token(&signer, None, token, now_ms, lookup)
            };
            let actual = match &result {
                Ok(verified) => serde_json::json!({ "ok": verified_json(verified) }),
                Err(error) => serde_json::json!({ "error": error_json(error) }),
            };
            assert_eq!(actual, check["result"], "{name}");
        }
    }

    #[test]
    fn issues_the_same_token_bytes_as_node() {
        let fixture = fixture();
        let signer = signer(&fixture);
        for sample in fixture["claimSamples"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let token = sample["token"].as_str().unwrap_or_default();
            let claims: Value = sample["payloadJson"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or(Value::Null);
            if claims["kind"] != "session" {
                continue;
            }
            let issue = IssueSessionClaims {
                sid: opt_string(&claims["sid"]).unwrap_or_default(),
                sub: opt_string(&claims["sub"]).unwrap_or_default(),
                scopes: claims["scopes"]
                    .as_array()
                    .map(|scopes| scopes.iter().filter_map(opt_string).collect())
                    .unwrap_or_default(),
                method: opt_string(&claims["method"]).unwrap_or_default(),
                jkt: opt_string(&claims["jkt"]),
                rtc: opt_string(&claims["rtc"]),
                peer_link: claims["plk"] == 1,
                renewable: claims["rnw"] == 1,
                iat_ms: claims["iat"].as_i64().unwrap_or_default(),
                exp_ms: claims["exp"].as_i64().unwrap_or_default(),
            };
            let Ok(encoded) = encode_session_token(&signer, &issue);
            assert_eq!(encoded, token);
        }
    }

    #[test]
    fn reusable_dev_auth_matches_only_its_token() {
        assert!(ReusableDevAuth::resolve("desktop", true, Some("t")).is_none());
        assert!(ReusableDevAuth::resolve("web", false, Some("t")).is_none());
        assert!(ReusableDevAuth::resolve("web", true, Some("")).is_none());
        let Some(dev) = ReusableDevAuth::resolve("web", true, Some("dev-token")) else {
            panic!("expected dev auth");
        };
        let id = hex::encode(Sha256::digest(b"dev-token"));
        assert_eq!(dev.session_id, format!("dev-auth-{id}"));
        assert_eq!(dev.cookie_name, format!("t3_dev_session_{id}"));
        assert!(dev.matches("dev-token"));
        assert!(!dev.matches("dev-token "));
        assert!(!format!("{dev:?}").contains("dev-token"));
    }

    #[test]
    fn dev_tokens_use_the_dev_row_and_never_the_signer() {
        let fixture = fixture();
        let signer = signer(&fixture);
        let Some(dev) = ReusableDevAuth::resolve("web", true, Some("dev-token")) else {
            panic!("expected dev auth");
        };
        let row = SessionRow {
            session_id: dev.session_id.clone(),
            subject: "dev".into(),
            scopes: vec!["orchestration:read".into()],
            method: "browser-session-cookie".into(),
            client: SessionClientRecord {
                device_type: "desktop".into(),
                label: Some(String::new()),
                ..SessionClientRecord::default()
            },
            expires_at_ms: 253_402_300_799_999,
            revoked_at_ms: None,
        };
        let verified = verify_session_token(&signer, Some(&dev), "dev-token", 0, |sid| {
            Ok::<_, String>((sid == row.session_id).then(|| row.clone()))
        });
        let Ok(verified) = verified else {
            panic!("expected the dev session");
        };
        assert_eq!(verified.subject, "dev");
        assert_eq!(
            verified.client,
            serde_json::json!({ "deviceType": "desktop" })
        );

        let revoked = SessionRow {
            revoked_at_ms: Some(5),
            ..row.clone()
        };
        let result = verify_session_token(&signer, Some(&dev), "dev-token", 0, |_| {
            Ok::<_, String>(Some(revoked.clone()))
        });
        assert!(matches!(
            result,
            Err(SessionTokenError::SessionTokenRevoked { .. })
        ));

        let missing = verify_session_token(&signer, Some(&dev), "dev-token", 0, |_| {
            Ok::<_, String>(None)
        });
        assert!(matches!(
            missing,
            Err(SessionTokenError::UnknownSessionToken { .. })
        ));

        // Without dev auth the same string is just a malformed token.
        let plain = verify_session_token(&signer, None, "dev-token", 0, |_| Ok::<_, String>(None));
        assert!(matches!(
            plain,
            Err(SessionTokenError::MalformedSessionToken)
        ));
    }

    #[test]
    fn a_failed_row_read_is_an_internal_error_not_a_refusal() {
        let fixture = fixture();
        let signer = signer(&fixture);
        let Some(sample) = fixture["claimSamples"][0]["token"].as_str() else {
            panic!("fixture has no sample token");
        };
        let fixture_now = 1_767_225_600_000;
        let result = verify_session_token(&signer, None, sample, fixture_now, |_| {
            Err("database locked")
        });
        let Err(error) = result else {
            panic!("expected an error");
        };
        assert_eq!(error.tag(), "SessionCredentialVerificationError");
        assert!(!error.is_invalid_credential());
    }
}
