#![allow(dead_code)]

//! What session and websocket tokens hold and how one is checked: the claims, `signClaims`, and
//! the bodies of `SessionStore.verify` and `SessionStore.verifyWebSocketToken` in
//! `apps/server/src/auth/SessionStore.ts`, plus `ReusableDevAuth.ts`.
//!
//! A token is `<base64url claims JSON>.<base64url HMAC-SHA256 of the first part>`, signed
//! with the `server-signing-key` secret through [`PayloadSigner`]. The checks run in
//! Node's order and fail with Node's error tags, so a client cannot tell which server
//! answered. Nothing here touches a database: the caller passes the `AuthSessions` row
//! lookup. `auth::session_store` owns the rows, the live connections and the change events.

use ortres_store::auth_sessions::{AUTH_ENVIRONMENT_SCOPES, AuthSessionRecord, SESSION_METHODS};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::auth::session_store::web_socket_token_issue_error::{
    ClaimsEncodingOperation, to_client_metadata,
};
use crate::auth::session_store::{
    AuthWebSocketTicketUse, SessionCredentialError, SessionCredentialInternalError,
    SessionCredentialInvalidError, VerifiedSession, VerifiedWebSocketTicket,
};
use crate::auth_utils::{base64_url_decode_utf8, base64_url_encode, js_trim};
use crate::managed_settings::RuntimeMode;
use crate::payload_signer::PayloadSigner;

const RUNTIME_MODES: [RuntimeMode; 4] = [
    RuntimeMode::ApprovalRequired,
    RuntimeMode::AutoAcceptEdits,
    RuntimeMode::Auto,
    RuntimeMode::FullAccess,
];

const WEBSOCKET_TICKET_USES: [AuthWebSocketTicketUse; 2] =
    [AuthWebSocketTicketUse::Rpc, AuthWebSocketTicketUse::Media];

pub const SIGNING_SECRET_NAME: &str = "server-signing-key";
pub const REUSABLE_DEV_SESSION_PREFIX: &str = "dev-auth-";

/// Milliseconds a JavaScript `Date` can hold either side of the epoch.
const MAX_DATE_MILLIS: f64 = 8.64e15;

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

/// `SessionClaims`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionClaims {
    /// 1, or 2 in tokens from older servers.
    pub v: i64,
    pub sid: String,
    pub sub: String,
    pub scopes: Vec<String>,
    pub method: String,
    pub jkt: Option<String>,
    pub rtc: Option<RuntimeMode>,
    /// Signed, so a client cannot shed its peer link's limits.
    pub plk: bool,
    /// Signed, so only sessions issued as renewable can renew.
    pub rnw: bool,
    pub iat: Number,
    pub exp: Number,
}

/// `WebSocketClaims`.
#[derive(Debug, Clone, PartialEq)]
pub struct WebSocketClaims {
    pub sid: String,
    pub aud: Option<AuthWebSocketTicketUse>,
    pub jkt: Option<String>,
    pub iat: Number,
    pub exp: Number,
}

fn sign(signer: &PayloadSigner, claims: Map<String, Value>) -> String {
    let encoded_payload = base64_url_encode(Value::Object(claims).to_string());
    let Ok(signature) = signer.sign(&encoded_payload);
    format!("{encoded_payload}.{signature}")
}

fn encoding_error(
    session_id: &str,
    operation: ClaimsEncodingOperation,
) -> SessionCredentialInternalError {
    SessionCredentialInternalError::SessionClaimsEncodingError {
        session_id: session_id.to_owned(),
        operation,
        cause: format!("{} refused the claims", operation.as_str()),
    }
}

/// `signClaims`. Claims that verification would refuse are not signed.
pub fn sign_session_claims(
    signer: &PayloadSigner,
    claims: &SessionClaims,
) -> Result<String, SessionCredentialInternalError> {
    let mut object = Map::new();
    let mut put = |key: &str, value: Value| {
        object.insert(key.to_owned(), value);
    };
    put("v", Value::from(claims.v));
    put("kind", Value::from("session"));
    put("sid", Value::from(claims.sid.as_str()));
    put("sub", Value::from(claims.sub.as_str()));
    put("scopes", Value::from(claims.scopes.clone()));
    put("method", Value::from(claims.method.as_str()));
    if let Some(jkt) = &claims.jkt {
        put("jkt", Value::from(jkt.as_str()));
    }
    if let Some(rtc) = claims.rtc {
        put("rtc", Value::from(rtc.as_str()));
    }
    if claims.plk {
        put("plk", Value::from(1));
    }
    if claims.rnw {
        put("rnw", Value::from(1));
    }
    put("iat", Value::Number(claims.iat.clone()));
    put("exp", Value::Number(claims.exp.clone()));
    if session_claims(&object).is_none_or(|decoded| decoded != *claims) {
        return Err(encoding_error(
            &claims.sid,
            ClaimsEncodingOperation::EncodeSessionClaims,
        ));
    }
    Ok(sign(signer, object))
}

/// The token `SessionStore.issueWebSocketToken` hands out for these claims.
pub fn sign_websocket_claims(
    signer: &PayloadSigner,
    claims: &WebSocketClaims,
) -> Result<String, SessionCredentialInternalError> {
    let mut object = Map::new();
    let mut put = |key: &str, value: Value| {
        object.insert(key.to_owned(), value);
    };
    put("v", Value::from(1));
    put("kind", Value::from("websocket"));
    put("sid", Value::from(claims.sid.as_str()));
    if let Some(aud) = claims.aud {
        put("aud", Value::from(aud.as_str()));
    }
    if let Some(jkt) = &claims.jkt {
        put("jkt", Value::from(jkt.as_str()));
    }
    put("iat", Value::Number(claims.iat.clone()));
    put("exp", Value::Number(claims.exp.clone()));
    if websocket_claims(&object).is_none_or(|decoded| decoded != *claims) {
        return Err(encoding_error(
            &claims.sid,
            ClaimsEncodingOperation::EncodeWebsocketClaims,
        ));
    }
    Ok(sign(signer, object))
}

/// `token.split(".")` destructured as `[payload, signature]`: parts after the second are
/// ignored, as in Node.
fn split_token(token: &str) -> Option<(&str, &str)> {
    let mut parts = token.split('.');
    let payload = parts.next().filter(|part| !part.is_empty())?;
    let signature = parts.next().filter(|part| !part.is_empty())?;
    Some((payload, signature))
}

fn number(object: &Map<String, Value>, key: &str) -> Option<Number> {
    object.get(key)?.as_number().cloned()
}

fn literal_number(object: &Map<String, Value>, key: &str, allowed: &[i64]) -> Option<i64> {
    let value = object.get(key)?.as_f64()?;
    allowed
        .iter()
        .copied()
        .find(|literal| *literal as f64 == value)
}

/// An optional `Schema.Literal(1)` flag.
fn optional_flag(object: &Map<String, Value>, key: &str) -> Option<bool> {
    if !object.contains_key(key) {
        return Some(false);
    }
    literal_number(object, key, &[1]).map(|_| true)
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

/// An optional key holding one of `allowed`.
fn optional_literal<T: Copy>(
    object: &Map<String, Value>,
    key: &str,
    allowed: &[T],
    as_str: impl Fn(T) -> &'static str,
) -> Option<Option<T>> {
    let Some(value) = optional_string(object, key)? else {
        return Some(None);
    };
    allowed
        .iter()
        .copied()
        .find(|literal| as_str(*literal) == value)
        .map(Some)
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

/// `decodeSessionClaims`.
fn session_claims(object: &Map<String, Value>) -> Option<SessionClaims> {
    let v = literal_number(object, "v", &[1, 2])?;
    if object.get("kind")?.as_str() != Some("session") {
        return None;
    }
    let scopes = object
        .get("scopes")?
        .as_array()?
        .iter()
        .map(|scope| {
            scope
                .as_str()
                .filter(|scope| AUTH_ENVIRONMENT_SCOPES.contains(scope))
                .map(str::to_owned)
        })
        .collect::<Option<Vec<_>>>()?;
    Some(SessionClaims {
        v,
        sid: session_id(object)?,
        sub: string(object, "sub")?,
        scopes,
        method: string(object, "method")
            .filter(|method| SESSION_METHODS.contains(&method.as_str()))?,
        jkt: optional_string(object, "jkt")?,
        rtc: optional_literal(object, "rtc", &RUNTIME_MODES, RuntimeMode::as_str)?,
        plk: optional_flag(object, "plk")?,
        rnw: optional_flag(object, "rnw")?,
        iat: number(object, "iat")?,
        exp: number(object, "exp")?,
    })
}

/// `decodeWebSocketClaims`.
fn websocket_claims(object: &Map<String, Value>) -> Option<WebSocketClaims> {
    literal_number(object, "v", &[1])?;
    if object.get("kind")?.as_str() != Some("websocket") {
        return None;
    }
    Some(WebSocketClaims {
        sid: session_id(object)?,
        aud: optional_literal(
            object,
            "aud",
            &WEBSOCKET_TICKET_USES,
            AuthWebSocketTicketUse::as_str,
        )?,
        jkt: optional_string(object, "jkt")?,
        iat: number(object, "iat")?,
        exp: number(object, "exp")?,
    })
}

/// `DateTime.make(ms)`: `None` outside a JavaScript `Date`'s range, else the claim and the
/// date's milliseconds; fractions are cut toward zero, as `new Date` does.
fn date_millis(claim: &Number) -> Option<(f64, i64)> {
    let value = claim.as_f64()?;
    (value.is_finite() && value.abs() <= MAX_DATE_MILLIS).then(|| (value, value.trunc() as i64))
}

fn invalid_expiration(session_id: String, claim: &Number) -> SessionCredentialError {
    SessionCredentialInvalidError::InvalidSessionExpirationClaimError {
        session_id,
        expiration_claim: claim.as_f64().unwrap_or(f64::NAN),
    }
    .into()
}

/// The claims of a session token this server signed, whatever its expiry.
pub fn read_session_claims(
    signer: &PayloadSigner,
    token: &str,
) -> Result<SessionClaims, SessionCredentialInvalidError> {
    let (encoded_payload, signature) =
        split_token(token).ok_or(SessionCredentialInvalidError::MalformedSessionTokenError)?;
    let Ok(is_signed) = signer.verify(encoded_payload, signature);
    if !is_signed {
        return Err(SessionCredentialInvalidError::InvalidSessionTokenSignatureError);
    }
    // Node throws a defect when a signed payload is not base64url; that is refused here.
    parse_object(encoded_payload)
        .and_then(|object| session_claims(&object))
        .ok_or(SessionCredentialInvalidError::InvalidSessionTokenPayloadError)
}

/// `SessionStore.verify`. `lookup` reads the `AuthSessions` row by id; its error becomes
/// `SessionCredentialVerificationError`.
pub fn verify_session_token<L: std::fmt::Display>(
    signer: &PayloadSigner,
    dev_auth: Option<&ReusableDevAuth>,
    token: &str,
    now_ms: i64,
    lookup: impl FnOnce(&str) -> Result<Option<AuthSessionRecord>, L>,
) -> Result<VerifiedSession, SessionCredentialError> {
    use SessionCredentialInvalidError as Refused;

    let read_live_row = |session_id: &str| {
        let row = lookup(session_id)
            .map_err(
                |cause| SessionCredentialInternalError::SessionCredentialVerificationError {
                    session_id: session_id.to_owned(),
                    cause: cause.to_string(),
                },
            )?
            .ok_or_else(|| Refused::UnknownSessionTokenError {
                session_id: session_id.to_owned(),
            })?;
        match row.revoked_at_ms {
            Some(revoked_at_ms) => Err(SessionCredentialError::from(
                Refused::SessionTokenRevokedError {
                    session_id: session_id.to_owned(),
                    revoked_at_ms,
                },
            )),
            None => Ok(row),
        }
    };
    let expired = |session_id: &str, expires_at_ms: i64| {
        SessionCredentialError::from(Refused::SessionTokenExpiredError {
            session_id: session_id.to_owned(),
            expires_at_ms,
            observed_at_ms: now_ms,
        })
    };

    if let Some(dev_auth) = dev_auth.filter(|dev_auth| dev_auth.matches(token)) {
        let row = read_live_row(&dev_auth.session_id)?;
        if row.expires_at_ms <= now_ms {
            return Err(expired(&row.session_id, row.expires_at_ms));
        }
        return Ok(VerifiedSession {
            session_id: row.session_id,
            token: token.to_owned(),
            method: row.method,
            client: to_client_metadata(&row.client),
            expires_at_ms: row.expires_at_ms,
            subject: row.subject,
            scopes: row.scopes,
            proof_key_thumbprint: None,
            runtime_mode_ceiling: None,
            peer_link: false,
        });
    }

    let claims = read_session_claims(signer, token)?;
    let Some((exp, expires_at_ms)) = date_millis(&claims.exp) else {
        return Err(invalid_expiration(claims.sid, &claims.exp));
    };
    // A peer link's session renews while it is used and its token is never reissued, so
    // the session row holds its deadline, not the token.
    let row_holds_deadline = claims.plk;
    if !row_holds_deadline && exp <= now_ms as f64 {
        return Err(expired(&claims.sid, expires_at_ms));
    }
    let row = read_live_row(&claims.sid)?;
    if row_holds_deadline && row.expires_at_ms <= now_ms {
        return Err(expired(&claims.sid, row.expires_at_ms));
    }

    Ok(VerifiedSession {
        session_id: claims.sid,
        token: token.to_owned(),
        method: claims.method,
        client: to_client_metadata(&row.client),
        expires_at_ms: if row_holds_deadline {
            row.expires_at_ms
        } else {
            expires_at_ms
        },
        subject: claims.sub,
        // The row's scopes, not the token's: a narrowed session narrows its old tokens.
        scopes: row.scopes,
        proof_key_thumbprint: claims.jkt.filter(|jkt| !jkt.is_empty()),
        runtime_mode_ceiling: claims.rtc,
        peer_link: claims.plk,
    })
}

/// `SessionStore.verifyWebSocketToken`.
pub fn verify_websocket_token<L: std::fmt::Display>(
    signer: &PayloadSigner,
    dev_auth: Option<&ReusableDevAuth>,
    token: &str,
    now_ms: i64,
    lookup: impl FnOnce(&str) -> Result<Option<AuthSessionRecord>, L>,
) -> Result<VerifiedWebSocketTicket, SessionCredentialError> {
    use SessionCredentialInvalidError as Refused;

    let (encoded_payload, signature) =
        split_token(token).ok_or(Refused::MalformedWebSocketTokenError)?;
    let Ok(is_signed) = signer.verify(encoded_payload, signature);
    if !is_signed {
        return Err(Refused::InvalidWebSocketTokenSignatureError.into());
    }
    let claims = parse_object(encoded_payload)
        .and_then(|object| websocket_claims(&object))
        .ok_or(Refused::InvalidWebSocketTokenPayloadError)?;
    let session_id = claims.sid;
    if session_id.starts_with(REUSABLE_DEV_SESSION_PREFIX)
        && dev_auth.is_none_or(|dev_auth| dev_auth.session_id != session_id)
    {
        return Err(Refused::UnknownWebSocketSessionError { session_id }.into());
    }

    let Some((exp, expires_at_ms)) = date_millis(&claims.exp) else {
        return Err(invalid_expiration(session_id, &claims.exp));
    };
    if exp <= now_ms as f64 {
        return Err(Refused::WebSocketTokenExpiredError {
            session_id,
            expires_at_ms,
            observed_at_ms: now_ms,
        }
        .into());
    }

    let row = lookup(&session_id).map_err(|cause| {
        SessionCredentialInternalError::WebSocketTokenVerificationError {
            session_id: session_id.clone(),
            cause: cause.to_string(),
        }
    })?;
    let Some(row) = row else {
        return Err(Refused::UnknownWebSocketSessionError { session_id }.into());
    };
    if row.expires_at_ms <= now_ms {
        return Err(Refused::WebSocketSessionExpiredError {
            session_id,
            expires_at_ms: row.expires_at_ms,
            observed_at_ms: now_ms,
        }
        .into());
    }
    if let Some(revoked_at_ms) = row.revoked_at_ms {
        return Err(Refused::WebSocketSessionRevokedError {
            session_id,
            revoked_at_ms,
        }
        .into());
    }

    Ok(VerifiedWebSocketTicket {
        session: VerifiedSession {
            session_id: row.session_id,
            token: token.to_owned(),
            method: row.method,
            client: to_client_metadata(&row.client),
            expires_at_ms: row.expires_at_ms,
            subject: row.subject,
            scopes: row.scopes,
            proof_key_thumbprint: claims.jkt.filter(|jkt| !jkt.is_empty()),
            runtime_mode_ceiling: None,
            peer_link: false,
        },
        audience: claims.aud,
    })
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use ortres_store::auth_sessions::AuthSessionClientMetadataRecord;

    use super::*;
    use crate::auth::session_store::is_session_credential_invalid_error;
    use crate::auth_utils::base64_url_decode;
    use crate::payload_signer::from_secret;

    fn fixture() -> Value {
        let raw = include_str!("../../../../fixtures/auth/session-tokens.json");
        serde_json::from_str(raw).unwrap_or(Value::Null)
    }

    fn signer(fixture: &Value) -> PayloadSigner {
        let key = fixture["signingKeyBase64Url"]
            .as_str()
            .and_then(base64_url_decode)
            .unwrap_or_default();
        from_secret(&key).unwrap_or_else(|| panic!("fixture has no signing key"))
    }

    fn opt_string(value: &Value) -> Option<String> {
        value.as_str().map(str::to_owned)
    }

    fn row_from(value: &Value) -> Option<AuthSessionRecord> {
        let object = value.as_object()?;
        let client = &object["client"];
        Some(AuthSessionRecord {
            session_id: opt_string(&object["sessionId"])?,
            subject: opt_string(&object["subject"])?,
            scopes: object["scopes"]
                .as_array()?
                .iter()
                .filter_map(opt_string)
                .collect(),
            method: opt_string(&object["method"])?,
            client: AuthSessionClientMetadataRecord {
                label: opt_string(&client["label"]),
                ip_address: opt_string(&client["ipAddress"]),
                user_agent: opt_string(&client["userAgent"]),
                device_type: opt_string(&client["deviceType"])?,
                os: opt_string(&client["os"]),
                browser: opt_string(&client["browser"]),
            },
            issued_at_ms: 0,
            expires_at_ms: object["expiresAtMs"].as_i64()?,
            last_connected_at_ms: None,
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
        if let Some(rtc) = verified.runtime_mode_ceiling {
            out.insert("runtimeModeCeiling".into(), Value::from(rtc.as_str()));
        }
        if verified.peer_link {
            out.insert("peerLink".into(), Value::Bool(true));
        }
        Value::Object(out)
    }

    fn ticket_json(ticket: &VerifiedWebSocketTicket) -> Value {
        let mut out = verified_json(&ticket.session);
        if let Some(aud) = ticket.audience {
            out["audience"] = Value::from(aud.as_str());
        }
        out
    }

    fn error_json(error: &SessionCredentialError) -> Value {
        let mut out = Map::new();
        out.insert("tag".into(), Value::from(error.tag()));
        out.insert("message".into(), Value::from(error.to_string()));
        use SessionCredentialInvalidError as Error;
        let SessionCredentialError::Invalid(error) = error else {
            return Value::Object(out);
        };
        match error {
            Error::SessionTokenExpiredError {
                session_id,
                expires_at_ms,
                observed_at_ms,
            }
            | Error::WebSocketTokenExpiredError {
                session_id,
                expires_at_ms,
                observed_at_ms,
            }
            | Error::WebSocketSessionExpiredError {
                session_id,
                expires_at_ms,
                observed_at_ms,
            } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
                out.insert("expiresAtMs".into(), Value::from(*expires_at_ms));
                out.insert("observedAtMs".into(), Value::from(*observed_at_ms));
            }
            Error::SessionTokenRevokedError {
                session_id,
                revoked_at_ms,
            }
            | Error::WebSocketSessionRevokedError {
                session_id,
                revoked_at_ms,
            } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
                out.insert("revokedAtMs".into(), Value::from(*revoked_at_ms));
            }
            Error::UnknownSessionTokenError { session_id }
            | Error::UnknownWebSocketSessionError { session_id } => {
                out.insert("sessionId".into(), Value::from(session_id.as_str()));
            }
            Error::InvalidSessionExpirationClaimError {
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
            let lookup = |sid: &str| -> Result<Option<AuthSessionRecord>, String> {
                Ok(row.clone().filter(|row| row.session_id == sid))
            };
            let result = if check["kind"] == "session" {
                verify_session_token(&signer, None, token, now_ms, lookup)
                    .map(|verified| verified_json(&verified))
            } else {
                verify_websocket_token(&signer, None, token, now_ms, lookup)
                    .map(|ticket| ticket_json(&ticket))
            };
            let actual = match &result {
                Ok(verified) => serde_json::json!({ "ok": verified }),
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
            let object = claims.as_object().cloned().unwrap_or_default();
            let encoded = if claims["kind"] == "session" {
                let Some(claims) = session_claims(&object) else {
                    panic!("sample claims do not decode: {claims}");
                };
                sign_session_claims(&signer, &claims)
            } else {
                let Some(claims) = websocket_claims(&object) else {
                    panic!("sample claims do not decode: {claims}");
                };
                sign_websocket_claims(&signer, &claims)
            };
            let Ok(encoded) = encoded else {
                panic!("claims were not signed");
            };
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
        let row = AuthSessionRecord {
            session_id: dev.session_id.clone(),
            subject: "dev".into(),
            scopes: vec!["orchestration:read".into()],
            method: "browser-session-cookie".into(),
            client: AuthSessionClientMetadataRecord {
                device_type: "desktop".into(),
                label: Some(String::new()),
                ..AuthSessionClientMetadataRecord::default()
            },
            issued_at_ms: 0,
            expires_at_ms: 253_402_300_799_999,
            last_connected_at_ms: None,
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

        let revoked = AuthSessionRecord {
            revoked_at_ms: Some(5),
            ..row.clone()
        };
        let result = verify_session_token(&signer, Some(&dev), "dev-token", 0, |_| {
            Ok::<_, String>(Some(revoked.clone()))
        });
        assert!(matches!(
            result,
            Err(SessionCredentialError::Invalid(
                SessionCredentialInvalidError::SessionTokenRevokedError { .. }
            ))
        ));

        let missing = verify_session_token(&signer, Some(&dev), "dev-token", 0, |_| {
            Ok::<_, String>(None)
        });
        assert!(matches!(
            missing,
            Err(SessionCredentialError::Invalid(
                SessionCredentialInvalidError::UnknownSessionTokenError { .. }
            ))
        ));

        // Without dev auth the same string is just a malformed token.
        let plain = verify_session_token(&signer, None, "dev-token", 0, |_| Ok::<_, String>(None));
        assert!(matches!(
            plain,
            Err(SessionCredentialError::Invalid(
                SessionCredentialInvalidError::MalformedSessionTokenError
            ))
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
        assert!(!is_session_credential_invalid_error(&error));
    }
}
