//! `Jwt.verifyWithKeySet` over `Jwks.makeLocal`, from Effect's `jose` modules, for the two
//! algorithms the ChatGPT sign-in accepts.

use ortres_shared::js_json;
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};
use tokio_rustls::rustls::SignatureScheme;

use super::super::{IdTokenClaims, KeySet};
use crate::auth_dpop::verify_es256;
use crate::auth_mtls_pki::x509_certificate::tls_provider;
use crate::auth_mtls_pki::{der_integer_bytes, der_sequence};
use crate::auth_utils::base64_url_decode;

const CLOCK_TOLERANCE_SECONDS: f64 = 5.0;
const PRIVATE_MEMBERS: [&str; 8] = ["d", "p", "q", "dp", "dq", "qi", "oth", "k"];
/// The `Algorithm` schema: any other `alg` makes the header malformed.
const ALGORITHMS: [&str; 13] = [
    "HS256", "HS384", "HS512", "RS256", "RS384", "RS512", "PS256", "PS384", "PS512", "ES256",
    "ES384", "ES512", "EdDSA",
];

/// `JoseError`'s reasons, without any part of the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoseError {
    InvalidToken,
    AlgorithmNotAllowed,
    /// The set would not decode as `Jwks.KeySet`.
    InvalidKeySet,
    KeyNotFound,
    AmbiguousKey,
    InvalidKey,
    SignatureVerificationFailed,
    ClaimValidationFailed(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Algorithm {
    Rs256,
    Es256,
}

enum KeyMembers {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    P256 {
        x: Vec<u8>,
        y: Vec<u8>,
    },
    /// A curve that only algorithms outside the allowed two use.
    Other,
}

struct PublicJwk {
    kid: Option<String>,
    alg: Option<String>,
    usage: Option<String>,
    key_ops: Option<Vec<String>>,
    members: KeyMembers,
}

/// `supportedKeys`: the keys of a `Jwks.KeySet` that can be selected.
struct SupportedKeys(Vec<PublicJwk>);

pub struct VerifyOptions<'a> {
    pub issuer: &'a str,
    pub audience: &'a str,
    pub now_ms: i64,
}

/// `isCanonicalSegment`: base64url whose unused bits are zero, so a value has one spelling.
fn is_canonical_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let is_alphabet = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
    if !bytes.iter().all(is_alphabet) {
        return false;
    }
    let last = bytes.last().copied().unwrap_or_default();
    match bytes.len() % 4 {
        0 => true,
        2 => b"AQgw".contains(&last),
        3 => b"AEIMQUYcgkosw048".contains(&last),
        _ => false,
    }
}

fn decode_segment(segment: &str) -> Option<Vec<u8>> {
    is_canonical_segment(segment)
        .then(|| base64_url_decode(segment))
        .flatten()
}

fn parse_json_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    let text = std::str::from_utf8(bytes).ok()?;
    match js_json::parse(text.strip_prefix('\u{feff}').unwrap_or(text))? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// An `optionalKey(String)` member: `Err` when it is present and not a string.
fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

fn string_array(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?.iter();
    items.map(|item| item.as_str().map(str::to_owned)).collect()
}

/// The `PublicJwk` schema.
fn decode_public_jwk(jwk: &Map<String, Value>) -> Option<PublicJwk> {
    let text = |key: &str| jwk.get(key).and_then(Value::as_str);
    let segment = |key: &str| decode_segment(text(key)?);
    let members = match text("kty")? {
        "RSA" => KeyMembers::Rsa {
            n: segment("n")?,
            e: segment("e")?,
        },
        "EC" => {
            let (x, y) = (segment("x")?, segment("y")?);
            match text("crv")? {
                "P-256" => KeyMembers::P256 { x, y },
                "P-384" | "P-521" => KeyMembers::Other,
                _ => return None,
            }
        }
        "OKP" if text("crv")? == "Ed25519" => {
            segment("x")?;
            KeyMembers::Other
        }
        _ => return None,
    };
    Some(PublicJwk {
        kid: optional_string(jwk, "kid").ok()?,
        alg: optional_string(jwk, "alg").ok()?,
        usage: optional_string(jwk, "use").ok()?,
        key_ops: match jwk.get("key_ops") {
            Some(operations) => Some(string_array(operations)?),
            None => None,
        },
        members,
    })
}

/// The `UnsupportedJwk` schema: a family or curve that no algorithm here uses.
fn is_unsupported_jwk(jwk: &Map<String, Value>) -> bool {
    let Some(kty) = jwk.get("kty").and_then(Value::as_str) else {
        return false;
    };
    let Ok(crv) = optional_string(jwk, "crv") else {
        return false;
    };
    let other_curve = |known: &[&str]| crv.as_deref().is_some_and(|crv| !known.contains(&crv));
    match kty {
        "oct" | "RSA" => false,
        "EC" => other_curve(&["P-256", "P-384", "P-521"]),
        "OKP" => other_curve(&["Ed25519"]),
        _ => true,
    }
}

/// The checks of the `Jwks.KeySet` schema: one malformed key, or one with private members, refuses
/// the whole set.
fn supported_keys(set: &KeySet) -> Option<SupportedKeys> {
    let mut keys = Vec::new();
    for jwk in &set.keys {
        if PRIVATE_MEMBERS.iter().any(|name| jwk.contains_key(*name)) {
            return None;
        }
        match decode_public_jwk(jwk) {
            Some(key) => keys.push(key),
            None if is_unsupported_jwk(jwk) => {}
            None => return None,
        }
    }
    Some(SupportedKeys(keys))
}

impl SupportedKeys {
    fn resolve(&self, algorithm: Algorithm, kid: Option<&str>) -> Result<&PublicJwk, JoseError> {
        let name = match algorithm {
            Algorithm::Rs256 => "RS256",
            Algorithm::Es256 => "ES256",
        };
        let mut candidates = self.0.iter().filter(|key| {
            matches!(
                (algorithm, &key.members),
                (Algorithm::Rs256, KeyMembers::Rsa { .. })
                    | (Algorithm::Es256, KeyMembers::P256 { .. })
            ) && kid.is_none_or(|kid| key.kid.as_deref() == Some(kid))
                && key.alg.as_deref().is_none_or(|alg| alg == name)
                && key.usage.as_deref().is_none_or(|usage| usage == "sig")
                && key
                    .key_ops
                    .as_ref()
                    .is_none_or(|operations| operations.iter().any(|name| name == "verify"))
        });
        let found = candidates.next().ok_or(JoseError::KeyNotFound)?;
        match candidates.next() {
            Some(_) => Err(JoseError::AmbiguousKey),
            None => Ok(found),
        }
    }
}

/// RSASSA-PKCS1-v1_5 with SHA-256, from the TLS library's own certificate checks.
fn verify_rs256(n: &[u8], e: &[u8], signing_input: &[u8], signature: &[u8]) -> bool {
    let public_key = der_sequence(&[der_integer_bytes(n), der_integer_bytes(e)]);
    tls_provider()
        .signature_verification_algorithms
        .mapping
        .iter()
        .filter(|(scheme, _)| *scheme == SignatureScheme::RSA_PKCS1_SHA256)
        .flat_map(|(_, algorithms)| algorithms.iter())
        .any(|algorithm| {
            algorithm
                .verify_signature(&public_key, signing_input, signature)
                .is_ok()
        })
}

fn verify_signature(
    key: &KeyMembers,
    signing_input: &[u8],
    signature: &[u8],
) -> Result<(), JoseError> {
    let is_valid = match key {
        KeyMembers::Rsa { n, e } => {
            let significant = n
                .iter()
                .position(|byte| *byte != 0)
                .map(|start| &n[start..]);
            let bits = significant.map_or(0, |n| n.len() * 8 - n[0].leading_zeros() as usize);
            if bits < 2048 {
                return Err(JoseError::InvalidKey);
            }
            verify_rs256(n, e, signing_input, signature)
        }
        KeyMembers::P256 { x, y } => {
            if x.len() != 32 || y.len() != 32 {
                return Err(JoseError::InvalidKey);
            }
            let public_key = [&[0x04], x.as_slice(), y.as_slice()].concat();
            verify_es256(
                signature,
                &Sha256::digest(signing_input).into(),
                &public_key,
            )
        }
        KeyMembers::Other => return Err(JoseError::InvalidKey),
    };
    if is_valid {
        Ok(())
    } else {
        Err(JoseError::SignatureVerificationFailed)
    }
}

/// `checkClaims` with `requiredClaims: ["exp"]`.
fn check_claims(claims: &Map<String, Value>, options: &VerifyOptions<'_>) -> Result<(), JoseError> {
    let failed = JoseError::ClaimValidationFailed;
    let text = |name: &'static str| optional_string(claims, name).map_err(|()| failed(name));
    let number = |name: &'static str| match claims.get(name) {
        None => Ok(None),
        Some(value) => value.as_f64().map(Some).ok_or(failed(name)),
    };
    let iss = text("iss")?;
    text("sub")?;
    let audiences = match claims.get("aud") {
        None => None,
        Some(Value::String(audience)) => Some(vec![audience.clone()]),
        Some(value) => Some(string_array(value).ok_or(failed("aud"))?),
    };
    let exp = number("exp")?.ok_or(failed("exp"))?;
    let nbf = number("nbf")?;
    number("iat")?;
    text("jti")?;
    if iss.as_deref() != Some(options.issuer) {
        return Err(failed("iss"));
    }
    if !audiences.is_some_and(|all| all.iter().any(|audience| audience == options.audience)) {
        return Err(failed("aud"));
    }
    let now = options.now_ms.div_euclid(1000) as f64;
    if exp <= now - CLOCK_TOLERANCE_SECONDS {
        return Err(failed("exp"));
    }
    if nbf.is_some_and(|nbf| nbf > now + CLOCK_TOLERANCE_SECONDS) {
        return Err(failed("nbf"));
    }
    Ok(())
}

/// `Jwt.verifyWithKeySet`. The key is chosen before the signature is checked, so `KeyNotFound`
/// says nothing about the token being genuine.
pub fn verify_with_key_set(
    token: &str,
    keys: &KeySet,
    options: &VerifyOptions<'_>,
) -> Result<IdTokenClaims, JoseError> {
    let segments: Vec<&str> = token.split('.').collect();
    let [header, payload, signature] = segments.as_slice() else {
        return Err(JoseError::InvalidToken);
    };
    let protected = decode_segment(header)
        .and_then(|bytes| parse_json_object(&bytes))
        .filter(|protected| !protected.contains_key("crit") && !protected.contains_key("b64"))
        .ok_or(JoseError::InvalidToken)?;
    let member = |key: &str| optional_string(&protected, key).map_err(|()| JoseError::InvalidToken);
    let algorithm = member("alg")?
        .filter(|algorithm| ALGORITHMS.contains(&algorithm.as_str()))
        .ok_or(JoseError::InvalidToken)?;
    let kid = member("kid")?;
    member("typ")?;
    member("cty")?;
    let claims = decode_segment(payload).ok_or(JoseError::InvalidToken)?;
    let signature = decode_segment(signature).ok_or(JoseError::InvalidToken)?;
    let algorithm = match algorithm.as_str() {
        "RS256" => Algorithm::Rs256,
        "ES256" => Algorithm::Es256,
        _ => return Err(JoseError::AlgorithmNotAllowed),
    };
    let keys = supported_keys(keys).ok_or(JoseError::InvalidKeySet)?;
    let key = keys.resolve(algorithm, kid.as_deref())?;
    let signing_input = format!("{header}.{payload}");
    verify_signature(&key.members, signing_input.as_bytes(), &signature)?;

    let mut claims = parse_json_object(&claims).ok_or(JoseError::InvalidToken)?;
    check_claims(&claims, options)?;
    let sub = claims.get("sub").and_then(Value::as_str);
    Ok(IdTokenClaims {
        sub: sub
            .ok_or(JoseError::ClaimValidationFailed("sub"))?
            .to_owned(),
        nonce: claims.remove("nonce"),
        email: claims.remove("email"),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::test_harness::SigningKey;
    use super::*;
    use crate::auth_utils::base64_url_encode;

    const NOW: i64 = 1_000_000_000;
    const OPTIONS: VerifyOptions<'static> = VerifyOptions {
        issuer: "https://identity.test",
        audience: "oaiapp_test",
        now_ms: NOW,
    };
    // Made once with Node's `crypto`; the private keys were never kept.
    const RSA_MODULUS: &str = "yfoQKKLwY_7r3YqIGRLVKCwYmbrE0hxNkRep2YWCFYljvMtG8KOc4fLSxHL5zWOKdPQC03hBJ4QOTSZzV6DyN4RIwRTsQsRAStfn6xY1d26bE1zYFUVXWxfmsyqS6Gjx3NvH9EK8R_aOVxJt_kybb_dQee8dssAZuixE9pInajNgk1raqSxJZHUuT14kmjxNngPI5V0IVMFeW1ZhSqCA2e-9sCSdfLpwsYM_yc1cJmGEFLbbTGknxggXo-ipl54QD2Kp0orCyf4Awyr3hxoSD3sa3eJfQ4lSNor1FSz7ne3TTZGlhwpRKXEotiUML6aABt2Xx5Wo929vxTAHU-l6Mw";
    const RSA_TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6InJzYSJ9.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LnRlc3QiLCJhdWQiOiJvYWlhcHBfdGVzdCIsInN1YiI6InVzZXItdGVzdCIsIm5vbmNlIjoibm9uY2UiLCJleHAiOjQxMDI0NDQ4MDB9.fThi8xu7H75J_EIxKq6_51IU0ZOmbPAD-NufuPGfmteabMO1T1PBh8LtvvQxoJD3AmdLDiWh8Rtd4NPhXvChvpnpOLIxOOHxSxWoeii23X2cS4imEpUReGQcbCZvZQeITH5c0bJWeEskFIQwP9lX48-pVA_kxwYo8k1JMHHaHTlSj9YcqAVKowSJfSdUZly1SzivKIUaT-0JdYkisYX7w8wLv_sFHOI1AG6bQy86LQB34sSLsoXlGMJqBsoVBDrGdo2g-E5rT_l2JHujZLnZJ139WivfKkqFfxuyojMpYFP6eCYgINgq2PtpiGAb7WarRE6TjlzS-hGVSosa71zKTg";
    const SMALL_RSA_MODULUS: &str = "vz1DtpG8n1WPecW_tzNHDpiy0BxIDOoPDDxvDMvjy6B4o-9ZVnA7E8vxQnpGrLLhGzTwMH3vd4gMZfSX9EzpOc-wIAmI60FsHIChOPyzFhhLyW5y07Cb2P-Dshnoq4-3yxj5GhBWS48_5Vl09UnnV44mYIcK00hINYonMUWRHhk";
    const SMALL_RSA_TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6InNtYWxsIn0.eyJpc3MiOiJodHRwczovL2lkZW50aXR5LnRlc3QiLCJhdWQiOiJvYWlhcHBfdGVzdCIsInN1YiI6InVzZXItdGVzdCIsIm5vbmNlIjoibm9uY2UiLCJleHAiOjQxMDI0NDQ4MDB9.ppF0sLFC_SgQuOyZTs0yq9TOCXdBLRIWW8Eeg9_qL4etBlDqxkc6ykp_BjqAskGfBm9eToxwgseVaSY7PJdlAf6lTXHOvc9BThp6FyR-Twh0pxhkqnbzZTTJtvOb1WvPVZ2Nc_SvX__r-tORh351Bf4gOFKJazS88Gt_eViI9rw";

    fn rsa_key(kid: &str, modulus: &str) -> Value {
        json!({ "kty": "RSA", "n": modulus, "e": "AQAB", "kid": kid })
    }

    fn key_set(keys: Value) -> KeySet {
        let keys = keys.as_array().unwrap().iter();
        KeySet {
            keys: keys.map(|key| key.as_object().unwrap().clone()).collect(),
        }
    }

    fn verify(token: &str, keys: Value) -> Result<String, JoseError> {
        verify_with_key_set(token, &key_set(keys), &OPTIONS).map(|claims| claims.sub)
    }

    fn claims() -> Value {
        json!({
            "iss": "https://identity.test",
            "aud": "oaiapp_test",
            "sub": "user-test",
            "exp": NOW / 1000 + 60,
        })
    }

    fn with(mut value: Value, key: &str, changed: Value) -> Value {
        value[key] = changed;
        value
    }

    /// Verifies a token with these claims, signed by the only key of the set.
    fn verify_claims(claims: &Value) -> Result<String, JoseError> {
        let key = SigningKey::new("test", 1);
        let token = key.sign_as(&json!({ "alg": "ES256", "kid": "test" }), claims);
        verify(&token, json!([key.public_jwk()]))
    }

    #[test]
    fn verifies_an_rs256_token_made_by_node() {
        let keys = json!([rsa_key("rsa", RSA_MODULUS)]);
        assert_eq!(verify(RSA_TOKEN, keys.clone()), Ok("user-test".to_owned()));
        let (rest, signature) = RSA_TOKEN.rsplit_once('.').unwrap();
        let forged = format!("{rest}.{}", signature.replacen('f', "g", 1));
        let refused = Err(JoseError::SignatureVerificationFailed);
        assert_eq!(verify(&forged, keys), refused);
    }

    #[test]
    fn refuses_rsa_keys_below_2048_bits() {
        let keys = json!([rsa_key("small", SMALL_RSA_MODULUS)]);
        assert_eq!(verify(SMALL_RSA_TOKEN, keys), Err(JoseError::InvalidKey));
    }

    #[test]
    fn refuses_tokens_that_name_another_algorithm_or_none() {
        let key = SigningKey::new("test", 1);
        let verify_header =
            |header: Value| verify(&key.sign_as(&header, &claims()), json!([key.public_jwk()]));
        assert_eq!(
            verify_header(json!({ "alg": "ES256" })),
            Ok("user-test".to_owned())
        );
        for alg in ["HS256", "PS256", "ES384", "EdDSA"] {
            let refused = Err(JoseError::AlgorithmNotAllowed);
            assert_eq!(verify_header(json!({ "alg": alg })), refused, "{alg}");
        }
        for header in [
            json!({ "alg": "none" }),
            json!({}),
            json!({ "alg": "ES256", "crit": ["exp"] }),
            json!({ "alg": "ES256", "b64": false }),
            json!({ "alg": "ES256", "kid": 1 }),
        ] {
            assert_eq!(
                verify_header(header.clone()),
                Err(JoseError::InvalidToken),
                "{header}"
            );
        }
        let unsigned = format!(
            "{}.{}.",
            base64_url_encode(r#"{"alg":"none"}"#),
            base64_url_encode(claims().to_string())
        );
        let keys = json!([key.public_jwk()]);
        for token in ["", "a.b", "not-a-jwt", unsigned.as_str()] {
            assert_eq!(
                verify(token, keys.clone()),
                Err(JoseError::InvalidToken),
                "{token}"
            );
        }
    }

    #[test]
    fn chooses_the_one_key_that_the_header_names() {
        let (first, second) = (SigningKey::new("first", 1), SigningKey::new("second", 2));
        let both = json!([first.public_jwk(), second.public_jwk()]);
        let token = |header: Value| second.sign_as(&header, &claims());
        let named = token(json!({ "alg": "ES256", "kid": "second" }));
        assert_eq!(verify(&named, both.clone()), Ok("user-test".to_owned()));
        let unknown = token(json!({ "alg": "ES256", "kid": "third" }));
        assert_eq!(verify(&unknown, both.clone()), Err(JoseError::KeyNotFound));
        let unnamed = token(json!({ "alg": "ES256" }));
        assert_eq!(verify(&unnamed, both), Err(JoseError::AmbiguousKey));
        for (member, value) in [
            ("use", json!("enc")),
            ("alg", json!("ES384")),
            ("key_ops", json!(["sign"])),
        ] {
            let keys = json!([with(second.public_jwk(), member, value)]);
            assert_eq!(
                verify(&named, keys),
                Err(JoseError::KeyNotFound),
                "{member}"
            );
        }
    }

    #[test]
    fn a_malformed_or_private_key_refuses_the_whole_set() {
        let key = SigningKey::new("test", 1).public_jwk();
        let set = |other: Value| {
            supported_keys(&key_set(json!([key.clone(), other]))).map(|keys| keys.0.len())
        };
        assert_eq!(
            set(json!({ "kty": "OKP", "crv": "X25519", "x": "AA" })),
            Some(1)
        );
        assert_eq!(set(json!({ "kty": "EC", "crv": "secp256k1" })), Some(1));
        assert_eq!(set(json!({ "kty": "future" })), Some(1));
        assert_eq!(set(json!({ "kty": "EC" })), None);
        assert_eq!(set(json!({ "kty": "oct" })), None);
        assert_eq!(set(json!({ "kty": "RSA", "n": "AB", "e": "AQAB" })), None);
        assert_eq!(set(with(key.clone(), "d", json!("AA"))), None);
        assert_eq!(set(with(key.clone(), "kid", json!(1))), None);
    }

    #[test]
    fn checks_every_registered_claim() {
        let seconds = NOW / 1000;
        let failed = |claim| Err(JoseError::ClaimValidationFailed(claim));
        let changed = |claim: &str, value: Value| verify_claims(&with(claims(), claim, value));
        let accepted = Ok("user-test".to_owned());
        assert_eq!(verify_claims(&claims()), accepted);
        assert_eq!(changed("aud", json!(["other", "oaiapp_test"])), accepted);
        assert_eq!(changed("exp", json!(seconds - 4)), accepted);
        assert_eq!(changed("exp", json!(seconds - 5)), failed("exp"));
        assert_eq!(changed("nbf", json!(seconds + 5)), accepted);
        assert_eq!(changed("nbf", json!(seconds + 6)), failed("nbf"));
        assert_eq!(changed("iss", json!("https://other.test")), failed("iss"));
        assert_eq!(changed("aud", json!(["other"])), failed("aud"));
        assert_eq!(changed("aud", json!(1)), failed("aud"));
        assert_eq!(changed("iat", json!("now")), failed("iat"));
        assert_eq!(changed("jti", json!(1)), failed("jti"));
        for claim in ["iss", "aud", "exp", "sub"] {
            let mut missing = claims();
            missing.as_object_mut().unwrap().remove(claim);
            assert_eq!(verify_claims(&missing), failed(claim), "{claim}");
        }
    }

    #[test]
    fn a_segment_has_one_spelling() {
        for (segment, canonical) in [
            ("", true),
            ("AA", true),
            ("AB", false),
            ("AAA", true),
            ("AAB", false),
            ("A", false),
            ("AA==", false),
            ("A+", false),
        ] {
            assert_eq!(is_canonical_segment(segment), canonical, "{segment}");
        }
    }
}
