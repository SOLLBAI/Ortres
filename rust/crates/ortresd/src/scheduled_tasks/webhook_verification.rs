#![allow(dead_code)]

//! Port of `apps/server/src/scheduledTasks/webhookVerification.ts`.

use std::collections::HashMap;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// `utf8`: `new TextEncoder().encode(value)`.
pub fn utf8(value: &str) -> Vec<u8> {
    value.as_bytes().to_vec()
}

/// `constantTimeEquals`: hash both values with SHA-256 and compare in constant time.
pub fn constant_time_equals(a: &str, b: &str) -> bool {
    let left = Sha256::digest(utf8(a));
    let right = Sha256::digest(utf8(b));
    bool::from(left.as_slice().ct_eq(right.as_slice()))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = hex_value(*pair.first()?)?;
        let low = hex_value(*pair.get(1)?)?;
        decoded.push((high << 4) | low);
    }
    Some(decoded)
}

fn base64_value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut decoded = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        let chunk = bytes.get(offset..offset + 4)?;
        offset += 4;
        let padding = chunk.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 || (padding > 0 && offset < bytes.len()) {
            return None;
        }
        let data = chunk.get(..4 - padding)?;
        if data.is_empty() {
            return None;
        }
        let mut value = 0u32;
        for byte in data {
            value = (value << 6) | base64_value(*byte)?;
        }
        match data.len() {
            4 => {
                decoded.push((value >> 16) as u8);
                decoded.push((value >> 8) as u8);
                decoded.push(value as u8);
            }
            3 => {
                decoded.push((value >> 10) as u8);
                decoded.push((value >> 2) as u8);
            }
            2 => decoded.push((value >> 4) as u8),
            _ => return None,
        }
    }
    Some(decoded)
}

fn slice_utf16(text: &str, units_to_skip: usize) -> Option<&str> {
    let mut units = 0usize;
    for (byte_index, character) in text.char_indices() {
        if units == units_to_skip {
            return text.get(byte_index..);
        }
        if units > units_to_skip {
            return None;
        }
        units += character.len_utf16();
    }
    (units == units_to_skip).then_some("")
}

/// `verifyWebhookSignature`, with the `ScheduledTaskWebhookSignature` fields passed explicitly.
pub fn verify_webhook_signature(
    signature_header: &str,
    signature_encoding: &str,
    signature_prefix: &str,
    secret: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> bool {
    let Some(received) = headers.get(&signature_header.to_lowercase()) else {
        return false;
    };
    let value = received.trim();
    if !signature_prefix.is_empty()
        && !value
            .to_lowercase()
            .starts_with(&signature_prefix.to_lowercase())
    {
        return false;
    }
    let prefix_units = signature_prefix.encode_utf16().count();
    let Some(candidate) = slice_utf16(value, prefix_units) else {
        return false;
    };
    let tag = if signature_encoding == "hex" {
        decode_hex(&candidate.to_lowercase())
    } else {
        decode_base64(candidate)
    };
    let Some(tag) = tag else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(&utf8(secret)) else {
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    if expected.len() != tag.len() {
        return false;
    }
    bool::from(expected.as_slice().ct_eq(tag.as_slice()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const BODY: &[u8] = b"{\"action\":\"opened\"}";
    const SECRET: &str = "shared-secret";
    const HEX: &str = "c467daf2fcda8bba36799a284f7c551c9706ac15cc8081a93ec8460e1cfda12f";
    const BASE64: &str = "xGfa8vzai7o2eZooT3xVHJcGrBXMgIGpPshGDhz9oS8=";

    fn github_headers(value: &str) -> HashMap<String, String> {
        HashMap::from([("x-hub-signature-256".to_string(), value.to_string())])
    }

    #[test]
    fn rejects_a_tampered_body_a_wrong_secret_a_missing_header_and_a_missing_prefix() {
        let valid = format!("sha256={HEX}");
        let tampered = b"{\"action\":\"closed\"}";
        assert!(!verify_webhook_signature(
            "x-hub-signature-256",
            "hex",
            "sha256=",
            SECRET,
            &github_headers(&valid),
            tampered,
        ));
        assert!(!verify_webhook_signature(
            "x-hub-signature-256",
            "hex",
            "sha256=",
            "other",
            &github_headers(&valid),
            BODY,
        ));
        assert!(!verify_webhook_signature(
            "x-hub-signature-256",
            "hex",
            "sha256=",
            SECRET,
            &HashMap::new(),
            BODY,
        ));
        assert!(!verify_webhook_signature(
            "x-hub-signature-256",
            "hex",
            "sha256=",
            SECRET,
            &github_headers(HEX),
            BODY,
        ));
    }

    #[test]
    fn accepts_a_hex_signature_with_its_prefix_and_a_base64_signature_without_one() {
        let uppercase = format!("sha256={}", HEX.to_uppercase());
        assert!(verify_webhook_signature(
            "x-hub-signature-256",
            "hex",
            "sha256=",
            SECRET,
            &github_headers(&uppercase),
            BODY,
        ));
        let headers = HashMap::from([("x-signature".to_string(), BASE64.to_string())]);
        assert!(verify_webhook_signature(
            "X-Signature",
            "base64",
            "",
            SECRET,
            &headers,
            BODY,
        ));
    }

    #[test]
    fn helper_branches() {
        assert_eq!(utf8("é"), vec![0xc3, 0xa9]);
        assert!(constant_time_equals("same", "same"));
        assert!(!constant_time_equals("same", "other"));
        assert!(!constant_time_equals("", "x"));

        // The configured header is lowercased for lookup; invalid tags fail before HMAC.
        assert!(!verify_webhook_signature(
            "x-hub-signature-256",
            "hex",
            "sha256=",
            SECRET,
            &github_headers("sha256=zz"),
            BODY,
        ));
        assert!(!verify_webhook_signature(
            "X-Hub-Signature-256",
            "base64",
            "",
            SECRET,
            &HashMap::from([("X-Hub-Signature-256".to_string(), BASE64.to_string())]),
            BODY,
        ));
        assert!(verify_webhook_signature(
            "X-Hub-Signature-256",
            "base64",
            "",
            SECRET,
            &HashMap::from([("x-hub-signature-256".to_string(), BASE64.to_string())]),
            BODY,
        ));
    }
}
