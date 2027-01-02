//! `verifyRelayJwt` of `packages/shared/src/relayJwt.ts`, and what `CloudLink.ts` and
//! `linkChecks.ts` then ask of a signed request of the relay.
//!
//! `CloudLink.ts` tells nobody why it refused a proof, so a refusal here is only `None`. Text that
//! only JavaScript reads as JSON, such as a lone surrogate, is refused too.

use ortres_shared::js_text::js_trim;
use ring::digest;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::{Map, Value};
use tokio_rustls::rustls::pki_types::SubjectPublicKeyInfoDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;

use crate::auth_utils::{base64_url_decode, base64_url_encode};

/// An Ed25519 `SubjectPublicKeyInfo` up to its 32-byte key.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const MAX_TOKEN_AGE_SECONDS: i64 = 5 * 60;
const CLOCK_TOLERANCE_SECONDS: i64 = 60;
/// `CLOUD_PROOF_MAX_LIFETIME_SECONDS`.
const MAX_LIFETIME_SECONDS: i64 = 5 * 60;
/// `CLOUD_PROOF_CLOCK_SKEW_SECONDS`.
const CLOCK_SKEW_SECONDS: i64 = 60;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Clone)]
pub struct RelayPublicKey([u8; 32]);

impl RelayPublicKey {
    /// RFC 7638 thumbprint: base64url SHA-256 of `{"crv":"Ed25519","kty":"OKP","x":"..."}`.
    pub fn thumbprint(&self) -> String {
        let x = base64_url_encode(&self.0);
        let canonical = format!("{{\"crv\":\"Ed25519\",\"kty\":\"OKP\",\"x\":\"{x}\"}}");
        base64_url_encode(digest::digest(&digest::SHA256, canonical.as_bytes()).as_ref())
    }
}

/// `token`'s header `kid`, when it names a key.
pub fn token_kid(token: &str) -> Option<String> {
    let header = token.split('.').next()?;
    let header = json_segment(header)?;
    header.get("kid")?.as_str().map(str::to_owned)
}

/// An Ed25519 JWK (`kty: OKP`, `crv: Ed25519`).
pub fn import_relay_jwk(jwk: &Value) -> Option<RelayPublicKey> {
    let object = jwk.as_object()?;
    if object.get("kty")?.as_str()? != "OKP" || object.get("crv")?.as_str()? != "Ed25519" {
        return None;
    }
    let x = object.get("x")?.as_str()?;
    let bytes = segment(x)?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .ok()
        .map(RelayPublicKey)
}

/// A signed key manifest payload, after its signature checked out.
pub(crate) fn verify_signed_manifest(
    key: &RelayPublicKey,
    token: &str,
    typ: &str,
) -> Option<Map<String, Value>> {
    let mut segments = token.split('.');
    let (header, payload, signature) = (segments.next()?, segments.next()?, segments.next()?);
    if segments.next().is_some() || !is_accepted_header(&json_segment(header)?, typ) {
        return None;
    }
    UnparsedPublicKey::new(&ED25519, key.0)
        .verify(
            format!("{header}.{payload}").as_bytes(),
            &segment(signature)?,
        )
        .ok()?;
    json_segment(payload)
}

/// `importRelayPublicKey`: an SPKI PEM, whose newlines may be escaped.
pub fn import_relay_public_key(pem: &str) -> Option<RelayPublicKey> {
    let unescaped = pem.replace("\\n", "\n");
    let normalized = js_trim(&unescaped);
    // The parser skips text around the block; TypeScript takes exactly one block.
    if !normalized.starts_with("-----BEGIN PUBLIC KEY-----")
        || !normalized.ends_with("-----END PUBLIC KEY-----")
        || normalized.matches("-----BEGIN ").count() != 1
    {
        return None;
    }
    let der = SubjectPublicKeyInfoDer::from_pem_slice(normalized.as_bytes()).ok()?;
    let key = der.strip_prefix(&ED25519_SPKI_PREFIX)?;
    <[u8; 32]>::try_from(key).ok().map(RelayPublicKey)
}

/// What a proof must say to be meant for this environment now.
pub struct Expected<'a> {
    pub typ: &'a str,
    /// Normalized.
    pub issuer: &'a str,
    pub environment_id: &'a str,
    /// The linked account.
    pub cloud_user_id: &'a str,
    pub scope: &'a str,
    /// Whether the proof hands a credential to one client key.
    pub names_client_key: bool,
    pub now_seconds: i64,
}

/// What is used of an accepted proof.
pub struct RelayProof {
    pub jti: String,
    pub nonce: String,
    /// `clientProofKeyThumbprint`, and only when [`Expected::names_client_key`].
    pub client_key: Option<String>,
}

pub fn verify_relay_proof(
    key: &RelayPublicKey,
    token: &str,
    expected: &Expected<'_>,
) -> Option<RelayProof> {
    let mut segments = token.split('.');
    let (header, payload, signature) = (segments.next()?, segments.next()?, segments.next()?);
    let parsed_header = json_segment(header)?;
    if segments.next().is_some() || !is_accepted_header(&parsed_header, expected.typ) {
        return None;
    }
    if let Some(kid) = parsed_header.get("kid").and_then(Value::as_str)
        && kid != key.thumbprint()
    {
        return None;
    }
    UnparsedPublicKey::new(&ED25519, key.0)
        .verify(
            format!("{header}.{payload}").as_bytes(),
            &segment(signature)?,
        )
        .ok()?;
    accepted_claims(&json_segment(payload)?, expected)
}

/// Canonical base64url without padding.
fn segment(text: &str) -> Option<Vec<u8>> {
    let decoded = base64_url_decode(text)?;
    (base64_url_encode(&decoded) == text).then_some(decoded)
}

fn json_segment(text: &str) -> Option<Map<String, Value>> {
    serde_json::from_slice(&segment(text)?).ok()
}

fn is_accepted_header(header: &Map<String, Value>, typ: &str) -> bool {
    let media_type = |value: &str| {
        let value = value.to_lowercase();
        if value.contains('/') {
            value
        } else {
            format!("application/{value}")
        }
    };
    header.get("alg").and_then(Value::as_str) == Some("EdDSA")
        && !header.contains_key("crit")
        && !header.contains_key("b64")
        && ["kid", "cty"]
            .iter()
            .all(|name| header.get(*name).is_none_or(Value::is_string))
        && header
            .get("typ")
            .and_then(Value::as_str)
            .is_some_and(|held| media_type(held) == media_type(typ))
}

/// `TrimmedNonEmptyString`.
fn text<'a>(claims: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    let value = js_trim(claims.get(name)?.as_str()?);
    (!value.is_empty()).then_some(value)
}

/// `Schema.Int`.
fn integer(claims: &Map<String, Value>, name: &str) -> Option<i64> {
    let value = claims.get(name)?.as_f64()?;
    (value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER).then_some(value as i64)
}

fn accepted_claims(claims: &Map<String, Value>, expected: &Expected<'_>) -> Option<RelayProof> {
    let raw = |name: &str| claims.get(name).and_then(Value::as_str);
    let now = expected.now_seconds;
    let (iat, exp) = (integer(claims, "iat")?, integer(claims, "exp")?);
    // Set by nobody, and still a limit when there is one.
    let is_valid_yet = match claims.get("nbf") {
        None => true,
        Some(nbf) => nbf.as_f64()? <= (now + CLOCK_TOLERANCE_SECONDS) as f64,
    };
    // The issuer and audience are compared as sent, and the other names once trimmed.
    let is_meant_for_this = raw("iss") == Some(expected.issuer)
        && raw("aud") == Some(format!("t3-env:{}", expected.environment_id).as_str())
        && text(claims, "environmentId") == Some(expected.environment_id)
        && text(claims, "sub") == Some(expected.cloud_user_id)
        && claims.get("scope") == Some(&Value::from(vec![expected.scope]));
    let is_timely = is_valid_yet
        && exp > now - CLOCK_TOLERANCE_SECONDS
        && iat <= now + CLOCK_TOLERANCE_SECONDS
        && now - iat - CLOCK_TOLERANCE_SECONDS <= MAX_TOKEN_AGE_SECONDS
        && has_bounded_lifetime(iat, exp, now);
    if !is_meant_for_this || !is_timely || text(claims, "iss").is_none() {
        return None;
    }
    let client_key = if expected.names_client_key {
        Some(client_key(claims)?)
    } else {
        None
    };
    Some(RelayProof {
        jti: text(claims, "jti")?.to_owned(),
        nonce: text(claims, "nonce")?.to_owned(),
        client_key,
    })
}

/// The key that both `clientProofKeyThumbprint` and `cnf.jkt` name.
fn client_key(claims: &Map<String, Value>) -> Option<String> {
    let thumbprint = text(claims, "clientProofKeyThumbprint")?;
    let confirmed = text(claims.get("cnf")?.as_object()?, "jkt")?;
    let is_device_named = !claims.contains_key("deviceId") || text(claims, "deviceId").is_some();
    (thumbprint == confirmed && is_device_named).then(|| thumbprint.to_owned())
}

/// `hasBoundedCloudProofLifetime`.
fn has_bounded_lifetime(iat: i64, exp: i64, now_seconds: i64) -> bool {
    exp > iat && exp - iat <= MAX_LIFETIME_SECONDS && iat <= now_seconds + CLOCK_SKEW_SECONDS
}
