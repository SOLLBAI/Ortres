//! `apps/server/src/scheduledTasks/RelayDeliveryProof.ts`: the relay's headers count only with a
//! proof signed by its mint key. Otherwise the request is a direct one.

use ortres_shared::js_text::js_trim;
use ortres_shared::managed_policy_file::run::decode_text;
use ortres_shared::relay_jwt::{
    RELAY_HOOK_DELIVERY_HEADER, RELAY_HOOK_DELIVERY_TYP, normalize_relay_issuer,
};
use ring::signature::{ED25519, UnparsedPublicKey};
use serde_json::{Map, Value};
use tokio_rustls::rustls::pki_types::SubjectPublicKeyInfoDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::{base64_url_decode, base64_url_encode};
use crate::cloud::config::{CLOUD_MINT_PUBLIC_KEY, RELAY_ISSUER_SECRET, RELAY_URL_SECRET};

/// Covers the relay's 24-hour hold plus a margin.
const MAX_PROOF_AGE_SECONDS: i64 = 25 * 60 * 60;
const CLOCK_TOLERANCE_SECONDS: i64 = 60;
/// An Ed25519 `SubjectPublicKeyInfo` up to its 32-byte key.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Debug, PartialEq, Eq)]
pub struct RelayDelivery {
    pub delivery_id: String,
    pub received_at: String,
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let found = headers.iter().find(|(header, _)| header == name);
    found.map(|(_, value)| value.as_str())
}

/// Whether [`verify`] has anything to check.
pub fn is_relayed(headers: &[(String, String)]) -> bool {
    header(headers, RELAY_HOOK_DELIVERY_HEADER).is_some()
}

/// `None` also when a secret cannot be read, as in Node. It reads files.
pub fn verify(
    secrets: &ServerSecretStore,
    headers: &[(String, String)],
    hook_id: &str,
    environment_id: &str,
    now_ms: i64,
) -> Option<RelayDelivery> {
    let proof = header(headers, RELAY_HOOK_DELIVERY_HEADER)?;
    let delivery_id = header(headers, "x-t3-relay-delivery-id")?;
    let received_at = header(headers, "x-t3-relay-received-at")?;
    let secret = |name| {
        secrets
            .get(name)
            .ok()
            .map(|held| held.as_deref().map(decode_text))
    };
    let public_key = secret(CLOUD_MINT_PUBLIC_KEY)??;
    let issuer = match secret(RELAY_ISSUER_SECRET)? {
        Some(issuer) => issuer,
        None => secret(RELAY_URL_SECRET)??,
    };
    let claims = signed_claims(proof, &public_key)?;
    let is_ours = claims.get("iss").and_then(Value::as_str)
        == Some(normalize_relay_issuer(&issuer).as_str())
        && claims.get("aud").and_then(Value::as_str)
            == Some(format!("t3-env:{environment_id}").as_str())
        && ["iss", "sub", "jti"]
            .iter()
            .all(|name| text(&claims, name).is_some());
    // The proof must name exactly this delivery, so it cannot be lifted onto another one.
    let names_this = text(&claims, "environmentId") == Some(environment_id)
        && text(&claims, "deliveryId") == Some(delivery_id)
        && text(&claims, "receivedAt") == Some(received_at)
        && text(&claims, "hookId") == Some(hook_id);
    (is_ours && names_this && is_timely(&claims, now_ms.div_euclid(1000))?).then(|| RelayDelivery {
        delivery_id: delivery_id.to_owned(),
        received_at: received_at.to_owned(),
    })
}

fn is_timely(claims: &Map<String, Value>, now: i64) -> Option<bool> {
    let (iat, exp) = (integer(claims, "iat")?, integer(claims, "exp")?);
    let is_valid_yet = match claims.get("nbf") {
        None => true,
        Some(nbf) => nbf.as_f64()? <= (now + CLOCK_TOLERANCE_SECONDS) as f64,
    };
    Some(
        is_valid_yet
            && exp > now - CLOCK_TOLERANCE_SECONDS
            && iat <= now + CLOCK_TOLERANCE_SECONDS
            && now - iat - CLOCK_TOLERANCE_SECONDS <= MAX_PROOF_AGE_SECONDS,
    )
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

/// `verifyRelayJwt` up to its signature and header.
fn signed_claims(token: &str, public_key: &str) -> Option<Map<String, Value>> {
    let key = ed25519_key(public_key)?;
    let mut segments = token.split('.');
    let (header, payload, signature) = (segments.next()?, segments.next()?, segments.next()?);
    if segments.next().is_some() || !is_accepted_header(&json_segment(header)?) {
        return None;
    }
    let signed = format!("{header}.{payload}");
    UnparsedPublicKey::new(&ED25519, key)
        .verify(signed.as_bytes(), &segment(signature)?)
        .ok()?;
    json_segment(payload)
}

/// `importRelayPublicKey`: an SPKI PEM, whose newlines may be escaped.
fn ed25519_key(pem: &str) -> Option<[u8; 32]> {
    let unescaped = pem.replace("\\n", "\n");
    let normalized = js_trim(&unescaped);
    if !normalized.starts_with("-----BEGIN PUBLIC KEY-----")
        || !normalized.ends_with("-----END PUBLIC KEY-----")
        || normalized.matches("-----BEGIN ").count() != 1
    {
        return None;
    }
    let der = SubjectPublicKeyInfoDer::from_pem_slice(normalized.as_bytes()).ok()?;
    der.strip_prefix(&ED25519_SPKI_PREFIX)?.try_into().ok()
}

/// Canonical base64url without padding.
fn segment(text: &str) -> Option<Vec<u8>> {
    let decoded = base64_url_decode(text)?;
    (base64_url_encode(&decoded) == text).then_some(decoded)
}

fn json_segment(text: &str) -> Option<Map<String, Value>> {
    serde_json::from_slice(&segment(text)?).ok()
}

fn is_accepted_header(header: &Map<String, Value>) -> bool {
    let media_type = |value: &str| {
        let value = value.to_lowercase();
        if value.contains('/') {
            value
        } else {
            format!("application/{value}")
        }
    };
    let typ = header.get("typ").and_then(Value::as_str).map(media_type);
    header.get("alg").and_then(Value::as_str) == Some("EdDSA")
        && !header.contains_key("crit")
        && !header.contains_key("b64")
        && ["kid", "cty"]
            .iter()
            .all(|name| header.get(*name).is_none_or(Value::is_string))
        && typ == Some(media_type(RELAY_HOOK_DELIVERY_TYP))
}
