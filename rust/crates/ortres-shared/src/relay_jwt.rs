#![allow(dead_code)]

//! Port of `packages/shared/src/relayJwt.ts` (constants, errors, issuer/PEM helpers and unverified decode).

use std::fmt;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const RELAY_LINK_PROOF_TYP: &str = "t3-env-link+jwt";
pub const RELAY_MINT_REQUEST_TYP: &str = "t3-cloud-mint+jwt";
pub const RELAY_HEALTH_REQUEST_TYP: &str = "t3-cloud-health+jwt";
pub const RELAY_MINT_RESPONSE_TYP: &str = "t3-env-mint+jwt";
pub const RELAY_HEALTH_RESPONSE_TYP: &str = "t3-env-health+jwt";
pub const RELAY_ACTIVITY_PUBLISH_TYP: &str = "t3-env-activity+jwt";
pub const RELAY_MANAGED_TUNNEL_RECOVERY_TYP: &str = "t3-env-managed-tunnel-recovery+jwt";
pub const RELAY_HOOK_DELIVERY_TYP: &str = "t3-relay-hook-delivery+jwt";
pub const RELAY_HOOK_DELIVERY_HEADER: &str = "x-t3-relay-delivery";

#[derive(Debug, Clone, PartialEq)]
pub struct RelayJwtError {
    pub tag: String,
    pub operation: String,
    pub typ: Option<String>,
    pub issuer: Option<String>,
    pub audience: Option<String>,
    pub cause: Value,
}

impl RelayJwtError {
    #[allow(clippy::result_large_err)]
    pub fn new(
        operation: &str,
        typ: Option<&str>,
        issuer: Option<&str>,
        audience: Option<&str>,
        cause: Value,
    ) -> Self {
        Self {
            tag: "RelayJwtError".to_owned(),
            operation: operation.to_owned(),
            typ: typ.map(str::to_owned),
            issuer: issuer.map(str::to_owned),
            audience: audience.map(str::to_owned),
            cause,
        }
    }

    pub fn message(&self) -> String {
        match &self.typ {
            None => format!("Failed to {} relay JWT.", self.operation),
            Some(typ) => format!("Failed to {} relay JWT of type \"{typ}\".", self.operation),
        }
    }

    /// `diagnosticCode`: the JOSE claim reason tag or schema error class name.
    pub fn diagnostic_code(&self) -> String {
        if let Some(reason) = self.cause.get("reason").and_then(Value::as_object)
            && let Some(tag) = reason.get("_tag").and_then(Value::as_str)
        {
            if tag == "ClaimValidationFailed" {
                let claim = reason.get("claim").and_then(Value::as_str).unwrap_or("");
                let inner = reason.get("reason").and_then(Value::as_str).unwrap_or("");
                return format!("{tag}.{claim}.{inner}");
            }
            return tag.to_owned();
        }
        if self.cause.get("_tag").and_then(Value::as_str) == Some("SchemaError") {
            return "SchemaError".to_owned();
        }
        "unknown".to_owned()
    }
}

impl fmt::Display for RelayJwtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for RelayJwtError {}

pub type RelayJwtClaims = Map<String, Value>;

pub fn normalize_relay_issuer(value: &str) -> String {
    value.trim().trim_end_matches('/').to_owned()
}

fn normalize_pem(value: &str) -> String {
    value.replace("\\n", "\n").trim().to_owned()
}

fn base64url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut buffer = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        let count = chunk.len() + 1;
        for _ in 0..count {
            output.push(ALPHABET[(buffer >> 18) as usize & 0x3f] as char);
            buffer <<= 6;
        }
    }
    output
}

/// SHA-256 of the text as unpadded base64url, as Node's `digest("base64url")`.
pub fn sha256_base64url(text: &str) -> String {
    base64url_encode(&Sha256::digest(text.as_bytes()))
}

pub fn base64url_decode(segment: &str) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for character in segment.chars() {
        if character == '=' {
            break;
        }
        let value = match character {
            'A'..='Z' => character as u32 - 'A' as u32,
            'a'..='z' => character as u32 - 'a' as u32 + 26,
            '0'..='9' => character as u32 - '0' as u32 + 52,
            '-' => 62,
            '_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(output)
}

/// Reads claims without verifying them. Never authorize on the result.
#[allow(clippy::result_large_err)]
pub fn decode_relay_jwt(token: &str) -> Result<RelayJwtClaims, RelayJwtError> {
    let decode_error = |cause: Value| RelayJwtError::new("decode", None, None, None, cause);
    let mut parts = token.split('.');
    let header = parts.next().filter(|part| !part.is_empty());
    let payload = parts.next().filter(|part| !part.is_empty());
    let signature = parts.next();
    if header.is_none() || payload.is_none() || signature.is_none() || parts.next().is_some() {
        return Err(decode_error(json!("ParseError")));
    }
    let header_bytes =
        base64url_decode(header.unwrap_or("")).ok_or_else(|| decode_error(json!("ParseError")))?;
    let header_value: Value = serde_json::from_slice(&header_bytes)
        .map_err(|_| decode_error(json!({"_tag": "SchemaError"})))?;
    if !header_value.is_object() {
        return Err(decode_error(json!({"_tag": "SchemaError"})));
    }
    let payload_bytes =
        base64url_decode(payload.unwrap_or("")).ok_or_else(|| decode_error(json!("ParseError")))?;
    let payload_value: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|_| decode_error(json!({"_tag": "SchemaError"})))?;
    match payload_value {
        Value::Object(claims) => Ok(claims),
        _ => Err(decode_error(json!({"_tag": "SchemaError"}))),
    }
}

// `importRelayPrivateKey`, `importRelayPublicKey`, `requireEdDsa`, `signRelayJwt` and `verifyRelayJwt`
// are NOT DONE: they require the JOSE/Ed25519 implementation (`effect/jose` Jwk/Jws/Jwt) that
// `ortres-shared` has no dependency for; `normalizePem`, `normalizeRelayIssuer`, `decodeRelayJwt`
// and the error/constants are ported above.

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn exposes_the_relay_token_types_and_header() {
        assert_eq!(RELAY_LINK_PROOF_TYP, "t3-env-link+jwt");
        assert_eq!(RELAY_MINT_REQUEST_TYP, "t3-cloud-mint+jwt");
        assert_eq!(RELAY_HEALTH_REQUEST_TYP, "t3-cloud-health+jwt");
        assert_eq!(RELAY_MINT_RESPONSE_TYP, "t3-env-mint+jwt");
        assert_eq!(RELAY_HEALTH_RESPONSE_TYP, "t3-env-health+jwt");
        assert_eq!(RELAY_ACTIVITY_PUBLISH_TYP, "t3-env-activity+jwt");
        assert_eq!(
            RELAY_MANAGED_TUNNEL_RECOVERY_TYP,
            "t3-env-managed-tunnel-recovery+jwt"
        );
        assert_eq!(RELAY_HOOK_DELIVERY_TYP, "t3-relay-hook-delivery+jwt");
        assert_eq!(RELAY_HOOK_DELIVERY_HEADER, "x-t3-relay-delivery");
    }

    #[test]
    fn formats_the_error_message_with_and_without_a_type() {
        let no_type = RelayJwtError::new("sign", None, None, None, json!("cause"));
        assert_eq!(no_type.message(), "Failed to sign relay JWT.");
        let typed = RelayJwtError::new("verify", Some("test+jwt"), None, None, json!("cause"));
        assert_eq!(
            typed.message(),
            "Failed to verify relay JWT of type \"test+jwt\"."
        );
        let decoded = RelayJwtError::new("decode", None, None, None, json!("cause"));
        assert_eq!(decoded.message(), "Failed to decode relay JWT.");
    }

    #[test]
    fn derives_diagnostic_codes_from_jose_and_schema_causes() {
        let claim = RelayJwtError::new(
            "verify",
            Some("test+jwt"),
            None,
            None,
            json!({"reason": {"_tag": "ClaimValidationFailed", "claim": "exp", "reason": "expired"}}),
        );
        assert_eq!(claim.diagnostic_code(), "ClaimValidationFailed.exp.expired");
        let algorithm = RelayJwtError::new(
            "sign",
            Some("test+jwt"),
            None,
            None,
            json!({"reason": {"_tag": "AlgorithmNotAllowed"}}),
        );
        assert_eq!(algorithm.diagnostic_code(), "AlgorithmNotAllowed");
        let schema = RelayJwtError::new("decode", None, None, None, json!({"_tag": "SchemaError"}));
        assert_eq!(schema.diagnostic_code(), "SchemaError");
        let unknown = RelayJwtError::new("decode", None, None, None, json!("boom"));
        assert_eq!(unknown.diagnostic_code(), "unknown");
    }

    #[test]
    fn normalizes_issuers_and_pem_text() {
        assert_eq!(
            normalize_relay_issuer("  https://relay.example///  "),
            "https://relay.example"
        );
        assert_eq!(normalize_relay_issuer("relay"), "relay");
        assert_eq!(normalize_relay_issuer("/"), "");
        assert_eq!(
            normalize_pem("  -----BEGIN-----\\nabc\\n-----END-----  "),
            "-----BEGIN-----\nabc\n-----END-----"
        );
        assert_eq!(normalize_pem("  plain  "), "plain");
    }

    #[test]
    fn decodes_unverified_claims_and_rejects_non_jwts() {
        // {"alg":"EdDSA","typ":"test+jwt"} . {"sub":"user","iss":"relay"} . signature
        let token = "eyJhbGciOiJFZERTQSIsInR5cCI6InRlc3Qrand0In0.eyJzdWIiOiJ1c2VyIiwiaXNzIjoicmVsYXkifQ.c2ln";
        let claims = decode_relay_jwt(token).unwrap();
        assert_eq!(claims.get("sub"), Some(&json!("user")));
        assert_eq!(claims.get("iss"), Some(&json!("relay")));

        let err = decode_relay_jwt("only-one-part").unwrap_err();
        assert_eq!(err.operation, "decode");
        assert_eq!(err.message(), "Failed to decode relay JWT.");
        assert_eq!(err.typ, None);
        assert!(decode_relay_jwt("a.b.c.d").is_err());
        assert!(decode_relay_jwt("!!!.e30.c2ln").is_err());
        assert!(decode_relay_jwt("e30.WzFd.c2ln").is_err());
    }
}
