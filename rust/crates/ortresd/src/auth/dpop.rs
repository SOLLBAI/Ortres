#![allow(dead_code)]

//! DPoP proof verification (RFC 9449), ported from `packages/shared/src/dpop.ts`,
//! `packages/shared/src/dpopCommon.ts` (#1137) and `apps/server/src/auth/dpop.ts` (#2727).
//!
//! The checks run in the same order as Node and fail with the same code and reason, so a
//! client sees the same error whichever server answers. Proof signatures are ES256: ECDSA
//! over P-256 with SHA-256, the signature in the 64-byte `r || s` form, checked with the
//! RustCrypto `p256` crate. [`check_request_dpop_proof`] checks a request's proof, and spending
//! it records the replay marker Node writes: the same file name and contents, so a proof spent
//! on one server is spent on the other.

use std::sync::Arc;

use p256::ecdsa::signature::hazmat::PrehashVerifier;
use p256::ecdsa::{Signature, VerifyingKey};
use reqwest::Url;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::auth::environment_auth::{
    CredentialCheckError, ServerAuthErrorCause, ServerAuthInternalError,
    ServerAuthInvalidCredentialError,
};
use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::auth_utils::{base64_url_decode, base64_url_decode_utf8, base64_url_encode, js_trim};
use crate::request_url::request_url;

const DPOP_TYP: &str = "dpop+jwt";
const DPOP_ALG: &str = "ES256";

/// How far a proof's `iat` may sit from the verifier's clock, in either direction.
pub const DPOP_MAX_CLOCK_SKEW_SECONDS: i64 = 300;

/// `DPOP_REPLAY_MARKER_PREFIX` in `apps/server/src/auth/dpop.ts`.
pub const DPOP_REPLAY_MARKER_PREFIX: &str = "dpop-proof-";

/// `Number.MAX_SAFE_INTEGER`: `iat` is `Schema.Int`, which is `Number.isSafeInteger`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpopVerificationFailureCode {
    MissingProof,
    MalformedProof,
    KeyMismatch,
    MethodMismatch,
    UrlMismatch,
    AccessTokenHashMismatch,
    TimeWindow,
    InvalidSignature,
    InvalidProof,
}

impl DpopVerificationFailureCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingProof => "missing_proof",
            Self::MalformedProof => "malformed_proof",
            Self::KeyMismatch => "key_mismatch",
            Self::MethodMismatch => "method_mismatch",
            Self::UrlMismatch => "url_mismatch",
            Self::AccessTokenHashMismatch => "access_token_hash_mismatch",
            Self::TimeWindow => "time_window",
            Self::InvalidSignature => "invalid_signature",
            Self::InvalidProof => "invalid_proof",
        }
    }

    /// `mapDpopFailureReason` in `apps/server/src/auth/dpop.ts`: the `DpopFailureReason`
    /// a client is told.
    pub fn failure_reason(self) -> &'static str {
        match self {
            Self::TimeWindow => "time_window",
            Self::KeyMismatch => "key_mismatch",
            Self::MethodMismatch | Self::UrlMismatch => "request_mismatch",
            Self::AccessTokenHashMismatch => "token_mismatch",
            Self::MissingProof
            | Self::MalformedProof
            | Self::InvalidSignature
            | Self::InvalidProof => "invalid_proof",
        }
    }
}

/// The `DpopFailureReason` for a proof whose replay marker already exists.
pub const DPOP_REPLAY_FAILURE_REASON: &str = "replay";
/// The diagnostic Node gives a replayed proof.
pub const DPOP_REPLAY_DIAGNOSTIC: &str = "DPoP proof replayed.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpopVerified {
    pub thumbprint: String,
    pub jti: String,
    pub iat: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpopFailure {
    pub code: DpopVerificationFailureCode,
    pub reason: &'static str,
}

impl DpopFailure {
    fn new(code: DpopVerificationFailureCode, reason: &'static str) -> Self {
        Self { code, reason }
    }

    fn invalid_proof() -> Self {
        Self::new(
            DpopVerificationFailureCode::InvalidProof,
            "Invalid DPoP proof.",
        )
    }
}

/// The input of `verifyDpopProof`. Empty `expected_*` strings count as absent, as in Node.
#[derive(Debug, Clone, Copy)]
pub struct DpopProofInput<'a> {
    pub proof: Option<&'a str>,
    pub method: &'a str,
    pub url: &'a str,
    pub now_epoch_seconds: i64,
    pub expected_thumbprint: Option<&'a str>,
    pub expected_access_token: Option<&'a str>,
    pub max_age_seconds: Option<i64>,
}

/// The public JWK a proof carries (`DpopPublicJwk`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpopPublicJwk {
    pub x: String,
    pub y: String,
}

struct ProofPayload {
    htm: String,
    htu: String,
    jti: String,
    iat: i64,
    ath: Option<String>,
}

/// `normalizeDpopHtu`: the URL without its query and fragment, or `None` when it does not
/// parse.
pub fn normalize_dpop_htu(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    parsed.set_fragment(None);
    parsed.set_query(None);
    Some(parsed.to_string())
}

/// `computeDpopJwkThumbprint`: the RFC 7638 thumbprint, base64url SHA-256 of the
/// required members in code-unit order.
pub fn compute_dpop_jwk_thumbprint(jwk: &DpopPublicJwk) -> String {
    // `stableStringify` writes each string as `JSON.stringify` does; serde_json escapes
    // the same characters the same way (`"`, `\`, and control characters).
    let input = format!(
        "{{\"crv\":\"P-256\",\"kty\":\"EC\",\"x\":{},\"y\":{}}}",
        json_string(&jwk.x),
        json_string(&jwk.y)
    );
    base64_url_encode(Sha256::digest(input.as_bytes()))
}

/// `computeDpopAccessTokenHash`: the `ath` claim, base64url SHA-256 of the token.
pub fn compute_dpop_access_token_hash(access_token: &str) -> String {
    base64_url_encode(Sha256::digest(access_token.as_bytes()))
}

fn json_string(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}

fn non_empty_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    match object.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        _ => None,
    }
}

/// `Schema.fromJsonString(Struct({ typ, alg, jwk }))` with the JWK refusing a `d` member.
/// Unknown members are ignored, as Effect's structs do.
fn decode_header(text: &str) -> Option<DpopPublicJwk> {
    let value: Value = serde_json::from_str(text).ok()?;
    let header = value.as_object()?;
    if header.get("typ").and_then(Value::as_str) != Some(DPOP_TYP)
        || header.get("alg").and_then(Value::as_str) != Some(DPOP_ALG)
    {
        return None;
    }
    let jwk = header.get("jwk")?.as_object()?;
    if jwk.get("kty").and_then(Value::as_str) != Some("EC")
        || jwk.get("crv").and_then(Value::as_str) != Some("P-256")
        || jwk.contains_key("d")
    {
        return None;
    }
    Some(DpopPublicJwk {
        x: non_empty_string(jwk, "x")?,
        y: non_empty_string(jwk, "y")?,
    })
}

/// A JSON number that is a safe integer, as `Schema.Int` accepts it.
fn safe_integer(value: &Value) -> Option<i64> {
    let number = value.as_number()?;
    if let Some(integer) = number.as_i64() {
        return (integer.abs() <= MAX_SAFE_INTEGER).then_some(integer);
    }
    if number.is_u64() {
        // Above i64::MAX, so above MAX_SAFE_INTEGER.
        return None;
    }
    let float = number.as_f64()?;
    if !float.is_finite() || float.fract() != 0.0 || float.abs() > MAX_SAFE_INTEGER as f64 {
        return None;
    }
    Some(float as i64)
}

fn decode_payload(text: &str) -> Option<ProofPayload> {
    let value: Value = serde_json::from_str(text).ok()?;
    let payload = value.as_object()?;
    let ath = match payload.get("ath") {
        None => None,
        Some(Value::String(ath)) => Some(ath.clone()),
        Some(_) => return None,
    };
    Some(ProofPayload {
        htm: non_empty_string(payload, "htm")?,
        htu: non_empty_string(payload, "htu")?,
        jti: non_empty_string(payload, "jti")?,
        iat: safe_integer(payload.get("iat")?)?,
        ath,
    })
}

fn constant_time_str_eq(left: &str, right: &str) -> bool {
    left.as_bytes().ct_eq(right.as_bytes()).into()
}

/// The uncompressed SEC1 point for the JWK; `None` where Node throws (bad base64 or a
/// coordinate that is not 32 bytes).
fn public_key_bytes_from_jwk(jwk: &DpopPublicJwk) -> Option<[u8; 65]> {
    let x = base64_url_decode(&jwk.x)?;
    let y = base64_url_decode(&jwk.y)?;
    if x.len() != 32 || y.len() != 32 {
        return None;
    }
    let mut public_key = [0u8; 65];
    public_key[0] = 0x04;
    public_key[1..33].copy_from_slice(&x);
    public_key[33..].copy_from_slice(&y);
    Some(public_key)
}

/// `p256.verify(signature, hash, publicKey, { prehash: false, format: "compact" })` from
/// @noble/curves 1.9: any signature or key that does not parse, a point off the curve, or
/// an `r`/`s` outside `[1, n)` is `false`. High-S signatures are accepted, as `lowS` is
/// not set there.
pub(crate) fn verify_es256(
    signature: &[u8],
    signature_input_hash: &[u8; 32],
    public_key: &[u8],
) -> bool {
    let Ok(signature) = Signature::from_slice(signature) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_sec1_bytes(public_key) else {
        return false;
    };
    key.verify_prehash(signature_input_hash, &signature).is_ok()
}

/// `verifyDpopProof`.
pub fn verify_dpop_proof(input: &DpopProofInput<'_>) -> Result<DpopVerified, DpopFailure> {
    use DpopVerificationFailureCode as Code;

    let proof = match input.proof {
        Some(proof) if !js_trim(proof).is_empty() => proof,
        _ => {
            return Err(DpopFailure::new(Code::MissingProof, "Missing DPoP proof."));
        }
    };

    let parts: Vec<&str> = proof.split('.').collect();
    let [header_part, payload_part, signature_part] = parts.as_slice() else {
        return Err(DpopFailure::new(
            Code::MalformedProof,
            "Invalid DPoP compact JWT.",
        ));
    };
    if header_part.is_empty() || payload_part.is_empty() || signature_part.is_empty() {
        return Err(DpopFailure::new(
            Code::MalformedProof,
            "Invalid DPoP compact JWT.",
        ));
    }

    // Node decodes both parts before looking at either; bad base64 throws.
    let header_text = base64_url_decode_utf8(header_part).ok_or_else(DpopFailure::invalid_proof)?;
    let header = decode_header(&header_text);
    let payload_text =
        base64_url_decode_utf8(payload_part).ok_or_else(DpopFailure::invalid_proof)?;
    let payload = decode_payload(&payload_text);
    let Some(jwk) = header else {
        return Err(DpopFailure::new(
            Code::MalformedProof,
            "Invalid DPoP JWT header.",
        ));
    };
    let Some(payload) = payload else {
        return Err(DpopFailure::new(
            Code::MalformedProof,
            "Invalid DPoP JWT payload.",
        ));
    };

    let thumbprint = compute_dpop_jwk_thumbprint(&jwk);
    if let Some(expected) = input.expected_thumbprint.filter(|value| !value.is_empty())
        && !constant_time_str_eq(&thumbprint, expected)
    {
        return Err(DpopFailure::new(
            Code::KeyMismatch,
            "DPoP key thumbprint mismatch.",
        ));
    }
    if payload.htm.to_uppercase() != input.method.to_uppercase() {
        return Err(DpopFailure::new(
            Code::MethodMismatch,
            "DPoP method mismatch.",
        ));
    }
    match normalize_dpop_htu(input.url) {
        Some(normalized) if payload.htu == normalized => {}
        _ => {
            return Err(DpopFailure::new(Code::UrlMismatch, "DPoP URL mismatch."));
        }
    }
    if let Some(access_token) = input
        .expected_access_token
        .filter(|value| !value.is_empty())
    {
        let expected_ath = compute_dpop_access_token_hash(access_token);
        let matches = payload
            .ath
            .as_deref()
            .is_some_and(|ath| constant_time_str_eq(ath, &expected_ath));
        if !matches {
            return Err(DpopFailure::new(
                Code::AccessTokenHashMismatch,
                "DPoP access token hash mismatch.",
            ));
        }
    }

    let signature = base64_url_decode(signature_part).ok_or_else(DpopFailure::invalid_proof)?;
    let signature_input_hash: [u8; 32] =
        Sha256::digest(format!("{header_part}.{payload_part}").as_bytes()).into();
    let public_key = public_key_bytes_from_jwk(&jwk).ok_or_else(DpopFailure::invalid_proof)?;
    if !verify_es256(&signature, &signature_input_hash, &public_key) {
        return Err(DpopFailure::new(
            Code::InvalidSignature,
            "Invalid DPoP signature.",
        ));
    }

    let max_age_seconds = input.max_age_seconds.unwrap_or(DPOP_MAX_CLOCK_SKEW_SECONDS);
    let skew = (i128::from(input.now_epoch_seconds) - i128::from(payload.iat)).abs();
    if skew > i128::from(max_age_seconds) {
        return Err(DpopFailure::new(
            Code::TimeWindow,
            "DPoP proof is outside the allowed time window.",
        ));
    }

    Ok(DpopVerified {
        thumbprint,
        jti: payload.jti,
        iat: payload.iat,
    })
}

/// The secret-store name of a verified proof's replay marker: `dpop-proof-` and the
/// base64url SHA-256 of `<thumbprint>:<jti>`. Creating it must fail when it exists; that
/// failure is a replay.
pub fn replay_marker_name(thumbprint: &str, jti: &str) -> String {
    let key = base64_url_encode(Sha256::digest(format!("{thumbprint}:{jti}").as_bytes()));
    format!("{DPOP_REPLAY_MARKER_PREFIX}{key}")
}

/// The replay marker's contents. `None` when `consumed_at_millis` is outside the years
/// `DateTime.formatIso` writes here.
pub fn replay_marker_contents(verified: &DpopVerified, consumed_at_millis: i64) -> Option<String> {
    let consumed_at = crate::iso::format(consumed_at_millis as f64)?;
    Some(format!(
        "thumbprint={}\njti={}\niat={}\nconsumedAt={consumed_at}",
        verified.thumbprint, verified.jti, verified.iat
    ))
}

/// `mapDpopReplayStoreError`: a marker that already exists is a replay, and anything else is the
/// store's failure.
pub fn map_dpop_replay_store_error(error: SecretStoreError) -> CredentialCheckError {
    if error.is_secret_already_exists() {
        return ServerAuthInvalidCredentialError {
            diagnostic: Some(DPOP_REPLAY_DIAGNOSTIC.to_owned()),
            dpop_failure_reason: Some(DPOP_REPLAY_FAILURE_REASON),
            cause: Some(error.into()),
        }
        .into();
    }
    ServerAuthInternalError::ServerAuthDpopReplayStateRecordError {
        cause: error.into(),
    }
    .into()
}

/// The input of `checkRequestDpopProof`.
#[derive(Clone, Copy)]
pub struct RequestDpopProofInput<'a> {
    pub request: &'a Value,
    /// Overrides the `DPoP` header for requests that cannot carry one, such as a WebSocket
    /// upgrade.
    pub proof: Option<&'a str>,
    pub expected_thumbprint: Option<&'a str>,
    pub expected_access_token: Option<&'a str>,
}

/// A proof that passed every check and is not recorded yet, so it could still be replayed.
#[derive(Debug)]
pub struct CheckedDpopProof {
    verified: DpopVerified,
    checked_at_ms: i64,
}

impl CheckedDpopProof {
    pub fn thumbprint(&self) -> &str {
        &self.verified.thumbprint
    }

    /// Records the proof's `jti`, so it cannot be replayed. Exactly one caller succeeds.
    pub async fn consume(
        self,
        secret_store: Arc<ServerSecretStore>,
    ) -> Result<(), CredentialCheckError> {
        let not_recorded =
            |cause: String| ServerAuthInternalError::ServerAuthDpopReplayStateRecordError {
                cause: ServerAuthErrorCause::Defect(cause),
            };
        let contents = replay_marker_contents(&self.verified, self.checked_at_ms)
            .ok_or_else(|| not_recorded(format!("Invalid time {}", self.checked_at_ms)))?;
        let name = replay_marker_name(&self.verified.thumbprint, &self.verified.jti);
        tokio::task::spawn_blocking(move || secret_store.create(&name, contents.as_bytes()))
            .await
            .map_err(|error| not_recorded(error.to_string()))?
            .map_err(map_dpop_replay_store_error)
    }
}

/// `checkRequestDpopProof`: checks a proof without recording it.
pub fn check_request_dpop_proof(
    input: &RequestDpopProofInput<'_>,
    now_ms: i64,
) -> Result<CheckedDpopProof, ServerAuthInvalidCredentialError> {
    let header = input
        .request
        .pointer("/headers/dpop")
        .and_then(Value::as_str);
    let Some(url) = request_url(input.request) else {
        return Err(ServerAuthInvalidCredentialError::diagnostic(
            "Invalid DPoP request URL.",
        ));
    };
    let verified = verify_dpop_proof(&DpopProofInput {
        proof: input.proof.or(header),
        method: input
            .request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        url: url.as_str(),
        now_epoch_seconds: now_ms.div_euclid(1_000),
        expected_thumbprint: input.expected_thumbprint,
        expected_access_token: input.expected_access_token,
        max_age_seconds: None,
    })
    .map_err(|failure| ServerAuthInvalidCredentialError {
        diagnostic: Some(failure.reason.to_owned()),
        dpop_failure_reason: Some(failure.code.failure_reason()),
        cause: None,
    })?;
    Ok(CheckedDpopProof {
        verified,
        checked_at_ms: now_ms,
    })
}

/// `verifyRequestDpopProof`: checks a proof and spends it. Returns its key's thumbprint.
pub async fn verify_request_dpop_proof(
    input: &RequestDpopProofInput<'_>,
    secret_store: &Arc<ServerSecretStore>,
    now_ms: i64,
) -> Result<String, CredentialCheckError> {
    let proof = check_request_dpop_proof(input, now_ms)?;
    let thumbprint = proof.thumbprint().to_owned();
    proof.consume(Arc::clone(secret_store)).await?;
    Ok(thumbprint)
}

/// `dpop.testkit.ts`: a client's DPoP key, signing proofs the way a browser or the mobile app does.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod testkit {
    use std::sync::atomic::{AtomicU32, Ordering};

    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::hazmat::PrehashSigner;
    use serde_json::json;

    use super::*;

    pub(crate) struct DpopKey {
        key: SigningKey,
        jwk: DpopPublicJwk,
        pub(crate) thumbprint: String,
        proof_count: AtomicU32,
    }

    #[derive(Clone, Copy)]
    pub(crate) struct SignInput<'a> {
        pub(crate) method: &'a str,
        pub(crate) url: &'a str,
        pub(crate) token: &'a str,
        pub(crate) iat: i64,
    }

    impl DpopKey {
        pub(crate) fn make() -> Self {
            let mut secret = [0_u8; 32];
            getrandom::fill(&mut secret).unwrap();
            let key = SigningKey::from_slice(&secret).unwrap();
            let point = key.verifying_key().to_encoded_point(false);
            let jwk = DpopPublicJwk {
                x: base64_url_encode(point.x().unwrap()),
                y: base64_url_encode(point.y().unwrap()),
            };
            Self {
                key,
                thumbprint: compute_dpop_jwk_thumbprint(&jwk),
                jwk,
                proof_count: AtomicU32::new(0),
            }
        }

        pub(crate) fn sign(&self, input: SignInput<'_>) -> String {
            let header = json!({
                "typ": DPOP_TYP,
                "alg": DPOP_ALG,
                "jwk": { "kty": "EC", "crv": "P-256", "x": self.jwk.x, "y": self.jwk.y },
            });
            let payload = json!({
                "htm": input.method,
                "htu": input.url,
                "jti": format!("proof-{}", self.proof_count.fetch_add(1, Ordering::SeqCst) + 1),
                "iat": input.iat,
                "ath": compute_dpop_access_token_hash(input.token),
            });
            let signed = format!(
                "{}.{}",
                base64_url_encode(header.to_string()),
                base64_url_encode(payload.to_string())
            );
            let signature: Signature = self
                .key
                .sign_prehash(&Sha256::digest(signed.as_bytes()))
                .unwrap();
            format!("{signed}.{}", base64_url_encode(signature.to_bytes()))
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::testkit::{DpopKey, SignInput};
    use super::*;

    const NOW_MS: i64 = 1_767_225_600_000;
    const TOKEN: &str = "session-token";

    fn store_failure(already_exists: bool) -> SecretStoreError {
        SecretStoreError::Persist {
            resource: "DPoP proof".to_owned(),
            cause: "open dpop-proof.bin".to_owned(),
            already_exists,
        }
    }

    #[test]
    fn reports_replay_conflicts_as_invalid_credentials() {
        let cause = store_failure(true);
        let CredentialCheckError::Invalid(error) = map_dpop_replay_store_error(cause.clone())
        else {
            panic!("expected an invalid credential");
        };
        assert_eq!(error.cause, Some(cause.into()));
        assert_eq!(error.dpop_failure_reason, Some("replay"));
        assert_eq!(error.diagnostic.as_deref(), Some("DPoP proof replayed."));
    }

    #[test]
    fn reports_a_marker_that_cannot_be_written_as_the_servers_failure() {
        let cause = store_failure(false);
        assert_eq!(
            map_dpop_replay_store_error(cause.clone()),
            CredentialCheckError::Internal(
                ServerAuthInternalError::ServerAuthDpopReplayStateRecordError {
                    cause: cause.into(),
                }
            )
        );
    }

    fn secrets() -> (Arc<ServerSecretStore>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = ServerSecretStore::open(dir.path().join("secrets")).unwrap();
        (Arc::new(store), dir)
    }

    fn sign_input() -> SignInput<'static> {
        SignInput {
            method: "POST",
            url: "https://box.example/api/thing",
            token: TOKEN,
            iat: NOW_MS / 1_000,
        }
    }

    fn request(proof: &str) -> Value {
        json!({
            "method": "POST",
            "url": "/api/thing?page=2",
            "headers": { "host": "box.example", "x-forwarded-proto": "https", "dpop": proof },
        })
    }

    fn bound_to<'a>(request: &'a Value, thumbprint: &'a str) -> RequestDpopProofInput<'a> {
        RequestDpopProofInput {
            request,
            proof: None,
            expected_thumbprint: Some(thumbprint),
            expected_access_token: Some(TOKEN),
        }
    }

    #[tokio::test]
    async fn accepts_a_proof_once_and_writes_the_marker_node_writes() {
        let (store, _dir) = secrets();
        let key = DpopKey::make();
        let request = request(&key.sign(sign_input()));
        let input = bound_to(&request, &key.thumbprint);

        // Checking alone spends nothing.
        check_request_dpop_proof(&input, NOW_MS).unwrap();
        check_request_dpop_proof(&input, NOW_MS).unwrap();
        assert_eq!(
            verify_request_dpop_proof(&input, &store, NOW_MS)
                .await
                .unwrap(),
            key.thumbprint
        );
        let marker = store
            .get(&replay_marker_name(&key.thumbprint, "proof-1"))
            .unwrap()
            .unwrap();
        assert_eq!(
            String::from_utf8(marker).unwrap(),
            format!(
                "thumbprint={}\njti=proof-1\niat={}\nconsumedAt=2026-01-01T00:00:00.000Z",
                key.thumbprint,
                NOW_MS / 1_000
            )
        );

        let replayed = verify_request_dpop_proof(&input, &store, NOW_MS)
            .await
            .unwrap_err();
        assert!(matches!(
            replayed,
            CredentialCheckError::Invalid(ServerAuthInvalidCredentialError {
                dpop_failure_reason: Some("replay"),
                ..
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lets_exactly_one_of_many_callers_spend_a_proof() {
        let (store, _dir) = secrets();
        let key = DpopKey::make();
        let request = request(&key.sign(sign_input()));
        let attempts = (0..16).map(|_| {
            let proof =
                check_request_dpop_proof(&bound_to(&request, &key.thumbprint), NOW_MS).unwrap();
            tokio::spawn(proof.consume(Arc::clone(&store)))
        });
        let results = futures::future::join_all(attempts).await;
        let accepted = results
            .into_iter()
            .filter(|result| result.as_ref().unwrap().is_ok())
            .count();
        assert_eq!(accepted, 1);
    }

    #[test]
    fn refuses_a_proof_made_for_another_request_key_or_token() {
        let key = DpopKey::make();
        let other = DpopKey::make();
        let good = sign_input();
        let cases = [
            (
                "method",
                SignInput {
                    method: "GET",
                    ..good
                },
                "request_mismatch",
            ),
            (
                "path",
                SignInput {
                    url: "https://box.example/api/other",
                    ..good
                },
                "request_mismatch",
            ),
            (
                "scheme",
                SignInput {
                    url: "http://box.example/api/thing",
                    ..good
                },
                "request_mismatch",
            ),
            (
                "host",
                SignInput {
                    url: "https://other.example/api/thing",
                    ..good
                },
                "request_mismatch",
            ),
            (
                "token",
                SignInput {
                    token: "other",
                    ..good
                },
                "token_mismatch",
            ),
            (
                "time",
                SignInput {
                    iat: good.iat - DPOP_MAX_CLOCK_SKEW_SECONDS - 1,
                    ..good
                },
                "time_window",
            ),
        ];
        for (name, input, reason) in cases {
            let request = request(&key.sign(input));
            let error =
                check_request_dpop_proof(&bound_to(&request, &key.thumbprint), NOW_MS).unwrap_err();
            assert_eq!(error.dpop_failure_reason, Some(reason), "{name}");
            assert_eq!(
                error.to_string(),
                "Server authentication credential is invalid.",
                "{name}"
            );
        }
        let wrong_key = request(&other.sign(good));
        let error =
            check_request_dpop_proof(&bound_to(&wrong_key, &key.thumbprint), NOW_MS).unwrap_err();
        assert_eq!(error.dpop_failure_reason, Some("key_mismatch"));
    }

    #[test]
    fn a_given_proof_replaces_the_header_and_a_request_without_either_is_refused() {
        let key = DpopKey::make();
        let request = request("not-a-proof");
        let proof = key.sign(sign_input());
        let input = bound_to(&request, &key.thumbprint);
        assert!(check_request_dpop_proof(&input, NOW_MS).is_err());
        assert!(
            check_request_dpop_proof(
                &RequestDpopProofInput {
                    proof: Some(&proof),
                    ..input
                },
                NOW_MS
            )
            .is_ok()
        );
        // An empty override is the caller's proof, not a reason to read the header.
        let mut signed = request.clone();
        signed["headers"]["dpop"] = json!(proof);
        assert!(
            check_request_dpop_proof(
                &RequestDpopProofInput {
                    proof: Some(""),
                    ..bound_to(&signed, &key.thumbprint)
                },
                NOW_MS
            )
            .is_err()
        );

        let bare = json!({ "method": "POST", "url": "/api/thing", "headers": {} });
        let error =
            check_request_dpop_proof(&bound_to(&bare, &key.thumbprint), NOW_MS).unwrap_err();
        assert_eq!(error.diagnostic.as_deref(), Some("Missing DPoP proof."));

        let no_url = json!({ "method": "POST", "url": "/", "headers": { "host": "a b" } });
        let error =
            check_request_dpop_proof(&bound_to(&no_url, &key.thumbprint), NOW_MS).unwrap_err();
        assert_eq!(
            error,
            ServerAuthInvalidCredentialError::diagnostic("Invalid DPoP request URL.")
        );
    }

    fn fixture() -> Value {
        let raw = include_str!("../../../../fixtures/auth/dpop-proofs.json");
        serde_json::from_str(raw).unwrap_or(Value::Null)
    }

    fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
        value.get(key).and_then(Value::as_str)
    }

    #[test]
    fn matches_node_for_every_recorded_proof() {
        let fixture = fixture();
        let cases = fixture["cases"].as_array().cloned().unwrap_or_default();
        assert!(cases.len() > 80, "fixture has {} cases", cases.len());
        for case in cases {
            let name = str_field(&case, "name").unwrap_or_default();
            let input = &case["input"];
            let result = verify_dpop_proof(&DpopProofInput {
                proof: str_field(input, "proof"),
                method: str_field(input, "method").unwrap_or_default(),
                url: str_field(input, "url").unwrap_or_default(),
                now_epoch_seconds: input["nowEpochSeconds"].as_i64().unwrap_or_default(),
                expected_thumbprint: str_field(input, "expectedThumbprint"),
                expected_access_token: str_field(input, "expectedAccessToken"),
                max_age_seconds: input["maxAgeSeconds"].as_i64(),
            });
            let expected = &case["result"];
            if expected["ok"] == Value::Bool(true) {
                let verified = result.unwrap_or_else(|failure| {
                    panic!("{name}: expected ok, got {failure:?}");
                });
                assert_eq!(
                    Some(verified.thumbprint.as_str()),
                    str_field(expected, "thumbprint"),
                    "{name}"
                );
                assert_eq!(
                    Some(verified.jti.as_str()),
                    str_field(expected, "jti"),
                    "{name}"
                );
                assert_eq!(Some(verified.iat), expected["iat"].as_i64(), "{name}");
            } else {
                let failure = match result {
                    Ok(verified) => panic!("{name}: expected failure, got {verified:?}"),
                    Err(failure) => failure,
                };
                assert_eq!(
                    Some(failure.code.as_str()),
                    str_field(expected, "code"),
                    "{name}"
                );
                assert_eq!(
                    Some(failure.reason),
                    str_field(expected, "reason"),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn thumbprints_hashes_and_replay_keys_match_node() {
        let fixture = fixture();
        for case in fixture["thumbprintCases"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let jwk = DpopPublicJwk {
                x: str_field(&case["jwk"], "x").unwrap_or_default().to_owned(),
                y: str_field(&case["jwk"], "y").unwrap_or_default().to_owned(),
            };
            assert_eq!(
                Some(compute_dpop_jwk_thumbprint(&jwk).as_str()),
                str_field(&case, "thumbprint")
            );
        }
        for case in fixture["accessTokenHashes"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            assert_eq!(
                Some(
                    compute_dpop_access_token_hash(str_field(&case, "token").unwrap_or_default())
                        .as_str()
                ),
                str_field(&case, "hash")
            );
        }
        for case in fixture["replayKeys"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            let name = replay_marker_name(
                str_field(&case, "thumbprint").unwrap_or_default(),
                str_field(&case, "jti").unwrap_or_default(),
            );
            assert_eq!(
                name,
                format!("dpop-proof-{}", str_field(&case, "key").unwrap_or_default())
            );
        }
    }

    #[test]
    fn maps_failure_codes_to_client_reasons() {
        use DpopVerificationFailureCode as Code;
        let expected = [
            (Code::TimeWindow, "time_window"),
            (Code::KeyMismatch, "key_mismatch"),
            (Code::MethodMismatch, "request_mismatch"),
            (Code::UrlMismatch, "request_mismatch"),
            (Code::AccessTokenHashMismatch, "token_mismatch"),
            (Code::MissingProof, "invalid_proof"),
            (Code::MalformedProof, "invalid_proof"),
            (Code::InvalidSignature, "invalid_proof"),
            (Code::InvalidProof, "invalid_proof"),
        ];
        for (code, reason) in expected {
            assert_eq!(code.failure_reason(), reason, "{code:?}");
        }
    }

    #[test]
    fn writes_the_replay_marker_node_writes() {
        let verified = DpopVerified {
            thumbprint: "tp".to_owned(),
            jti: "proof-1".to_owned(),
            iat: 100,
        };
        assert_eq!(
            replay_marker_contents(&verified, 1_767_225_600_000).as_deref(),
            Some("thumbprint=tp\njti=proof-1\niat=100\nconsumedAt=2026-01-01T00:00:00.000Z")
        );
    }

    /// JSON.parse accepts a lone surrogate escape; serde_json refuses it, so Rust rejects
    /// such a payload as malformed where Node would go on. Stricter, never looser.
    #[test]
    fn rejects_a_lone_surrogate_in_the_payload() {
        assert!(
            decode_payload(r#"{"htm":"POST","htu":"https://e/","jti":"\ud800","iat":1}"#).is_none()
        );
    }
}
