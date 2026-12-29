#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsPki.ts` lines 1–300 (X20).

use std::net::IpAddr;
use std::path::Path;

pub mod ensure_local_mtls_pki;
pub mod issue_mtls_client_certificate;
pub mod sign_x509_certificate;
pub mod x509_certificate;

use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const OID_ECDSA_WITH_SHA256: &str = "1.2.840.10045.4.3.2";
pub const OID_COMMON_NAME: &str = "2.5.4.3";
pub const OID_ORGANIZATION: &str = "2.5.4.10";
pub const OID_SUBJECT_KEY_ID: &str = "2.5.29.14";
pub const OID_KEY_USAGE: &str = "2.5.29.15";
pub const OID_SUBJECT_ALT_NAME: &str = "2.5.29.17";
pub const OID_BASIC_CONSTRAINTS: &str = "2.5.29.19";
pub const OID_AUTHORITY_KEY_ID: &str = "2.5.29.35";
pub const OID_EXT_KEY_USAGE: &str = "2.5.29.37";
pub const OID_SERVER_AUTH: &str = "1.3.6.1.5.5.7.3.1";
pub const OID_CLIENT_AUTH: &str = "1.3.6.1.5.5.7.3.2";

pub const DEFAULT_CA_TTL_DAYS: u64 = 3650;
pub const DEFAULT_SERVER_TTL_DAYS: u64 = 365;
pub const DEFAULT_CLIENT_TTL_DAYS: u64 = 90;
pub const SERVER_RENEWAL_LEAD_MS: u64 = 30 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtlsClientRecord {
    pub id: String,
    pub label: String,
    pub serial_number: String,
    pub fingerprint256: String,
    pub created_at: String,
    pub expires_at: String,
    // An explicit null is a damaged registry, not an unrevoked client.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_string"
    )]
    pub revoked_at: Option<String>,
}

fn present_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtlsRegistryFile {
    pub version: u8,
    pub clients: Vec<MtlsClientRecord>,
}

pub type MtlsRegistryJson = String;

fn invalid_registry_version() -> serde_json::Error {
    serde_json::Error::io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "MtlsRegistryFile version must be 1",
    ))
}

pub fn decode_registry_json(json: &str) -> Result<MtlsRegistryFile, serde_json::Error> {
    let file: MtlsRegistryFile = serde_json::from_str(json)?;
    if file.version != 1 {
        return Err(invalid_registry_version());
    }
    Ok(file)
}

pub fn encode_registry_json(
    file: &MtlsRegistryFile,
) -> Result<MtlsRegistryJson, serde_json::Error> {
    serde_json::to_string(file)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtlsPaths {
    pub dir: String,
    pub ca_cert_path: String,
    pub ca_key_path: String,
    pub server_cert_path: String,
    pub server_key_path: String,
    pub clients_dir: String,
    pub registry_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtlsServerMaterials {
    pub ca_cert_pem: String,
    pub ca_fingerprint256: String,
    pub server_cert_pem: String,
    pub server_key_pem: String,
    pub server_fingerprint256: String,
    pub server_expires_at: String,
    pub sans: Vec<String>,
    pub paths: MtlsPaths,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedMtlsClientBundle {
    pub record: MtlsClientRecord,
    pub cert_pem: String,
    pub key_pem: String,
    pub ca_cert_pem: String,
    pub cert_path: String,
    pub key_path: String,
    pub ca_cert_path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtlsPkiError {
    pub operation: String,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Value>,
}

impl MtlsPkiError {
    pub fn message(&self) -> String {
        format!(
            "Local mTLS PKI failed ({}): {}",
            self.operation, self.detail
        )
    }
}

impl std::fmt::Display for MtlsPkiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for MtlsPkiError {}

fn join_path(directory: &str, child: &str) -> String {
    Path::new(directory)
        .join(child)
        .to_string_lossy()
        .into_owned()
}

pub fn resolve_mtls_paths(mtls_dir: &str) -> MtlsPaths {
    MtlsPaths {
        dir: mtls_dir.to_owned(),
        ca_cert_path: join_path(mtls_dir, "ca-cert.pem"),
        ca_key_path: join_path(mtls_dir, "ca-key.pem"),
        server_cert_path: join_path(mtls_dir, "server-cert.pem"),
        server_key_path: join_path(mtls_dir, "server-key.pem"),
        clients_dir: join_path(mtls_dir, "clients"),
        registry_path: join_path(mtls_dir, "clients.json"),
    }
}

pub fn der_length(length: usize) -> Vec<u8> {
    if length < 0x80 {
        return vec![length as u8];
    }
    let mut bytes: Vec<u8> = Vec::new();
    let mut remaining = length;
    while remaining > 0 {
        bytes.insert(0, (remaining & 0xff) as u8);
        remaining >>= 8;
    }
    let mut out = Vec::with_capacity(bytes.len() + 1);
    out.push(0x80 | bytes.len() as u8);
    out.extend(bytes);
    out
}

pub fn der_tag(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 8 + content.len());
    out.push(tag);
    out.extend(der_length(content.len()));
    out.extend_from_slice(content);
    out
}

pub fn der_sequence(items: &[Vec<u8>]) -> Vec<u8> {
    let content: Vec<u8> = items.iter().flatten().copied().collect();
    der_tag(0x30, &content)
}

pub fn der_set(items: &[Vec<u8>]) -> Vec<u8> {
    let content: Vec<u8> = items.iter().flatten().copied().collect();
    der_tag(0x31, &content)
}

pub fn der_integer_bytes(raw: &[u8]) -> Vec<u8> {
    let mut start = 0usize;
    while start + 1 < raw.len() && raw[start] == 0x00 {
        start += 1;
    }
    let trimmed = &raw[start..];
    let needs_zero_prefix = trimmed.first().copied().unwrap_or(0) >= 0x80;
    if needs_zero_prefix {
        let mut content = Vec::with_capacity(trimmed.len() + 1);
        content.push(0x00);
        content.extend_from_slice(trimmed);
        der_tag(0x02, &content)
    } else {
        der_tag(0x02, trimmed)
    }
}

pub fn der_integer(value: u64) -> Vec<u8> {
    if value == 0 {
        return der_tag(0x02, &[0x00]);
    }
    let mut bytes: Vec<u8> = Vec::new();
    let mut remaining = value;
    while remaining > 0 {
        bytes.insert(0, (remaining & 0xff) as u8);
        remaining >>= 8;
    }
    der_integer_bytes(&bytes)
}

pub fn der_boolean(value: bool) -> Vec<u8> {
    der_tag(0x01, &[if value { 0xff } else { 0x00 }])
}

pub fn der_bit_string(bytes: &[u8], unused_bits: u8) -> Vec<u8> {
    let mut content = Vec::with_capacity(bytes.len() + 1);
    content.push(unused_bits);
    content.extend_from_slice(bytes);
    der_tag(0x03, &content)
}

pub fn der_octet_string(bytes: &[u8]) -> Vec<u8> {
    der_tag(0x04, bytes)
}

pub fn der_utf8_string(value: &str) -> Vec<u8> {
    der_tag(0x0c, value.as_bytes())
}

pub fn der_oid(oid: &str) -> Vec<u8> {
    let arcs: Vec<u64> = oid
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect();
    let first = arcs.first().copied().unwrap_or(0);
    let second = arcs.get(1).copied().unwrap_or(0);
    let mut out: Vec<u8> = vec![(first * 40 + second) as u8];
    for value in arcs.iter().skip(2) {
        if *value < 0x80 {
            out.push(*value as u8);
            continue;
        }
        let mut encoded: Vec<u8> = vec![(*value & 0x7f) as u8];
        let mut remaining = *value >> 7;
        while remaining > 0 {
            encoded.insert(0, ((remaining & 0x7f) | 0x80) as u8);
            remaining >>= 7;
        }
        out.extend(encoded);
    }
    der_tag(0x06, &out)
}

pub fn der_explicit(tag_number: u8, content: &[u8]) -> Vec<u8> {
    der_tag(0xa0 | tag_number, content)
}

fn pad2(value: i64) -> String {
    format!("{value:02}")
}

pub fn der_time(date: &jiff::Timestamp) -> Vec<u8> {
    let datetime = TimeZone::UTC.to_datetime(*date);
    let year = i64::from(datetime.year());
    let mm = pad2(i64::from(datetime.month()));
    let dd = pad2(i64::from(datetime.day()));
    let hh = pad2(i64::from(datetime.hour()));
    let mi = pad2(i64::from(datetime.minute()));
    let ss = pad2(i64::from(datetime.second()));
    if (1950..=2049).contains(&year) {
        let yy = pad2(year % 100);
        der_tag(0x17, format!("{yy}{mm}{dd}{hh}{mi}{ss}Z").as_bytes())
    } else {
        der_tag(0x18, format!("{year}{mm}{dd}{hh}{mi}{ss}Z").as_bytes())
    }
}

pub fn der_name(fields: &[(&str, &str)]) -> Vec<u8> {
    let items: Vec<Vec<u8>> = fields
        .iter()
        .map(|(oid, value)| der_set(&[der_sequence(&[der_oid(oid), der_utf8_string(value)])]))
        .collect();
    der_sequence(&items)
}

pub fn der_extension(oid: &str, critical: bool, value: &[u8]) -> Vec<u8> {
    let mut items = vec![der_oid(oid)];
    if critical {
        items.push(der_boolean(true));
    }
    items.push(der_octet_string(value));
    der_sequence(&items)
}

fn parse_ipv4_bytes(ip: &str) -> Vec<u8> {
    ip.split('.')
        .map(|part| (part.parse::<u64>().unwrap_or(0) & 0xff) as u8)
        .collect()
}

fn parse_ipv6_bytes(ip: &str) -> Vec<u8> {
    let normalized = if ip.starts_with('[') && ip.ends_with(']') {
        &ip[1..ip.len() - 1]
    } else {
        ip
    };
    let zone_stripped = normalized.split('%').next().unwrap_or(normalized);
    let (left_raw, right_raw) = match zone_stripped.split_once("::") {
        Some((left, right)) => (Some(left), Some(right)),
        None => (Some(zone_stripped), None),
    };
    let expand_part = |part: Option<&str>| -> Vec<u16> {
        let Some(part) = part else {
            return Vec::new();
        };
        if part.is_empty() {
            return Vec::new();
        }
        let mut groups: Vec<u16> = Vec::new();
        for token in part.split(':') {
            if token.contains('.') {
                let ipv4 = parse_ipv4_bytes(token);
                let first = ipv4.first().copied().unwrap_or(0);
                let second = ipv4.get(1).copied().unwrap_or(0);
                let third = ipv4.get(2).copied().unwrap_or(0);
                let fourth = ipv4.get(3).copied().unwrap_or(0);
                groups.push((u16::from(first) << 8) | u16::from(second));
                groups.push((u16::from(third) << 8) | u16::from(fourth));
            } else {
                groups.push(u16::from_str_radix(token, 16).unwrap_or(0));
            }
        }
        groups
    };
    let left = expand_part(left_raw);
    let right = match right_raw {
        Some(raw) => expand_part(Some(raw)),
        None => Vec::new(),
    };
    let missing = if right_raw.is_some() {
        8usize.saturating_sub(left.len() + right.len())
    } else {
        0
    };
    let mut full: Vec<u16> = Vec::with_capacity(8);
    full.extend(left);
    full.extend(std::iter::repeat_n(0u16, missing));
    full.extend(right);
    let mut out = vec![0u8; 16];
    for index in 0..8 {
        let group = full.get(index).copied().unwrap_or(0);
        out[index * 2] = (group >> 8) as u8;
        out[index * 2 + 1] = (group & 0xff) as u8;
    }
    out
}

pub(crate) fn encode_san_extension(sans: &[String]) -> Vec<u8> {
    let general_names: Vec<Vec<u8>> = sans
        .iter()
        .map(|raw_entry| {
            let entry = if raw_entry.starts_with('[') && raw_entry.ends_with(']') {
                &raw_entry[1..raw_entry.len() - 1]
            } else {
                raw_entry.as_str()
            };
            match entry.parse::<IpAddr>() {
                Ok(IpAddr::V4(_)) => der_tag(0x87, &parse_ipv4_bytes(entry)),
                Ok(IpAddr::V6(_)) => der_tag(0x87, &parse_ipv6_bytes(entry)),
                Err(_) => der_tag(0x82, entry.as_bytes()),
            }
        })
        .collect();
    der_extension(OID_SUBJECT_ALT_NAME, false, &der_sequence(&general_names))
}

pub fn compute_key_id(spki_der: &[u8]) -> Vec<u8> {
    let digest = Sha256::digest(spki_der);
    digest.iter().take(20).copied().collect()
}

pub fn generate_serial_number() -> (Vec<u8>, String) {
    let mut bytes = *uuid::Uuid::new_v4().as_bytes();
    // Keep positive and ensure non-zero MSB so DER length is stable.
    bytes[0] = (bytes[0] & 0x7f) | 0x01;
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<String>();
    (bytes.to_vec(), hex)
}

pub(crate) fn base64_encode_bytes(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let third = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let combined = (first << 16) | (second << 8) | third;
        out.push(ALPHABET[((combined >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((combined >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((combined >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(combined & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn der_to_pem(label: &str, der: &[u8]) -> String {
    let base64 = base64_encode_bytes(der);
    let mut lines: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < base64.len() {
        let end = (index + 64).min(base64.len());
        lines.push(base64[index..end].to_owned());
        index += 64;
    }
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        lines.join("\n")
    )
}

fn is_ascii_hex_digit(character: char) -> bool {
    character.is_ascii_hexdigit()
}

pub fn normalize_cert_serial(serial: &str) -> String {
    let cleaned: String = serial
        .chars()
        .filter(|character| is_ascii_hex_digit(*character))
        .collect();
    let stripped = cleaned.trim_start_matches('0');
    stripped.to_ascii_uppercase()
}

pub fn normalize_cert_fingerprint(fingerprint: &str) -> String {
    fingerprint
        .chars()
        .filter(|character| is_ascii_hex_digit(*character))
        .collect::<String>()
        .to_ascii_uppercase()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_the_ts_declarations() {
        assert_eq!(OID_ECDSA_WITH_SHA256, "1.2.840.10045.4.3.2");
        assert_eq!(OID_COMMON_NAME, "2.5.4.3");
        assert_eq!(OID_ORGANIZATION, "2.5.4.10");
        assert_eq!(OID_SUBJECT_KEY_ID, "2.5.29.14");
        assert_eq!(OID_KEY_USAGE, "2.5.29.15");
        assert_eq!(OID_SUBJECT_ALT_NAME, "2.5.29.17");
        assert_eq!(OID_BASIC_CONSTRAINTS, "2.5.29.19");
        assert_eq!(OID_AUTHORITY_KEY_ID, "2.5.29.35");
        assert_eq!(OID_EXT_KEY_USAGE, "2.5.29.37");
        assert_eq!(OID_SERVER_AUTH, "1.3.6.1.5.5.7.3.1");
        assert_eq!(OID_CLIENT_AUTH, "1.3.6.1.5.5.7.3.2");
        assert_eq!(DEFAULT_CA_TTL_DAYS, 3650);
        assert_eq!(DEFAULT_SERVER_TTL_DAYS, 365);
        assert_eq!(DEFAULT_CLIENT_TTL_DAYS, 90);
        assert_eq!(SERVER_RENEWAL_LEAD_MS, 2_592_000_000);
    }

    #[test]
    fn resolves_all_mtls_paths_below_the_directory() {
        let base = if cfg!(windows) { "C:\\mtls" } else { "/mtls" };
        let paths = resolve_mtls_paths(base);
        assert_eq!(paths.dir, base);
        assert_eq!(paths.ca_cert_path, join_path(base, "ca-cert.pem"));
        assert_eq!(paths.ca_key_path, join_path(base, "ca-key.pem"));
        assert_eq!(paths.server_cert_path, join_path(base, "server-cert.pem"));
        assert_eq!(paths.server_key_path, join_path(base, "server-key.pem"));
        assert_eq!(paths.clients_dir, join_path(base, "clients"));
        assert_eq!(paths.registry_path, join_path(base, "clients.json"));
    }

    #[test]
    fn mtls_pki_error_formats_operation_and_detail() {
        let error = MtlsPkiError {
            operation: "ensureServerMaterials".to_owned(),
            detail: "boom".to_owned(),
            cause: None,
        };
        assert_eq!(
            error.message(),
            "Local mTLS PKI failed (ensureServerMaterials): boom"
        );
        assert_eq!(
            error.to_string(),
            "Local mTLS PKI failed (ensureServerMaterials): boom"
        );
    }

    #[test]
    fn registry_json_roundtrips_and_rejects_other_versions() {
        let file = MtlsRegistryFile {
            version: 1,
            clients: vec![
                MtlsClientRecord {
                    id: "client-1".to_owned(),
                    label: "Laptop".to_owned(),
                    serial_number: "AB".to_owned(),
                    fingerprint256: "CD".to_owned(),
                    created_at: "2026-01-01T00:00:00.000Z".to_owned(),
                    expires_at: "2026-04-01T00:00:00.000Z".to_owned(),
                    revoked_at: None,
                },
                MtlsClientRecord {
                    id: "client-2".to_owned(),
                    label: "Phone".to_owned(),
                    serial_number: "EF".to_owned(),
                    fingerprint256: "01".to_owned(),
                    created_at: "2026-01-01T00:00:00.000Z".to_owned(),
                    expires_at: "2026-04-01T00:00:00.000Z".to_owned(),
                    revoked_at: Some("2026-02-01T00:00:00.000Z".to_owned()),
                },
            ],
        };
        let encoded = encode_registry_json(&file).expect("encode");
        assert!(encoded.contains("\"serialNumber\":\"AB\""));
        assert!(encoded.contains("\"fingerprint256\":\"CD\""));
        assert!(!encoded.contains("\"revokedAt\"") || encoded.contains("2026-02-01"));
        let decoded = decode_registry_json(&encoded).expect("decode");
        assert_eq!(decoded, file);
        assert!(decode_registry_json("{\"version\":2,\"clients\":[]}").is_err());
        assert!(decode_registry_json("not json").is_err());
        assert!(
            decode_registry_json(&encoded.replace("\"2026-02-01T00:00:00.000Z\"", "null")).is_err()
        );
    }

    #[test]
    fn der_length_encodes_short_and_long_forms() {
        assert_eq!(der_length(0), vec![0x00]);
        assert_eq!(der_length(0x7f), vec![0x7f]);
        assert_eq!(der_length(0x80), vec![0x81, 0x80]);
        assert_eq!(der_length(0x100), vec![0x82, 0x01, 0x00]);
        assert_eq!(der_length(0x10000), vec![0x83, 0x01, 0x00, 0x00]);
    }

    #[test]
    fn der_tags_sequences_sets_and_primitives_use_the_ts_tags() {
        assert_eq!(der_tag(0x04, &[1, 2]), vec![0x04, 0x02, 1, 2]);
        assert_eq!(
            der_sequence(&[der_tag(0x02, &[1]), der_tag(0x02, &[2])]),
            vec![0x30, 0x06, 0x02, 0x01, 1, 0x02, 0x01, 2]
        );
        assert_eq!(
            der_set(&[der_tag(0x02, &[1])]),
            vec![0x31, 0x03, 0x02, 0x01, 1]
        );
        assert_eq!(
            der_integer_bytes(&[0x00, 0x00, 0x80]),
            vec![0x02, 0x02, 0x00, 0x80]
        );
        assert_eq!(der_integer_bytes(&[0x00, 0x7f]), vec![0x02, 0x01, 0x7f]);
        assert_eq!(der_integer(0), vec![0x02, 0x01, 0x00]);
        assert_eq!(der_integer(128), vec![0x02, 0x02, 0x00, 0x80]);
        assert_eq!(der_integer(65535), vec![0x02, 0x03, 0x00, 0xff, 0xff]);
        assert_eq!(der_boolean(true), vec![0x01, 0x01, 0xff]);
        assert_eq!(der_boolean(false), vec![0x01, 0x01, 0x00]);
        assert_eq!(der_bit_string(&[0x06], 0), vec![0x03, 0x02, 0x00, 0x06]);
        assert_eq!(der_octet_string(&[0xaa]), vec![0x04, 0x01, 0xaa]);
        assert_eq!(der_utf8_string("hi"), vec![0x0c, 0x02, b'h', b'i']);
        assert_eq!(
            der_explicit(0, &[0x02, 0x01, 1]),
            vec![0xa0, 0x03, 0x02, 0x01, 1]
        );
    }

    #[test]
    fn der_oid_encodes_common_oids() {
        assert_eq!(
            der_oid("1.2.840.113549.1.1.11"),
            vec![
                0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b
            ]
        );
        assert_eq!(
            der_oid(OID_ECDSA_WITH_SHA256),
            vec![0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]
        );
        assert_eq!(der_oid(OID_COMMON_NAME), vec![0x06, 0x03, 0x55, 0x04, 0x03]);
        assert_eq!(
            der_oid("1.3.6.1.5.5.7.3.1"),
            vec![0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]
        );
    }

    #[test]
    fn der_time_uses_utc_time_for_both_centuries() {
        let utc: jiff::Timestamp = "1960-01-02T03:04:05Z".parse().expect("timestamp");
        assert_eq!(der_time(&utc), b"\x17\x0d600102030405Z".to_vec());
        let later: jiff::Timestamp = "2050-01-02T03:04:05Z".parse().expect("timestamp");
        assert_eq!(der_time(&later), b"\x18\x0f20500102030405Z".to_vec());
    }

    #[test]
    fn der_name_and_extension_wrap_their_items() {
        assert_eq!(
            der_name(&[(OID_COMMON_NAME, "test")]),
            vec![
                0x30, 0x0f, 0x31, 0x0d, 0x30, 0x0b, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x04, b't',
                b'e', b's', b't'
            ]
        );
        let critical = der_extension(OID_BASIC_CONSTRAINTS, true, &[0x30, 0x00]);
        assert_eq!(&critical[..4], &[0x30, 0x0c, 0x06, 0x03]);
        assert!(
            critical
                .windows(3)
                .any(|window| window == [0x01, 0x01, 0xff])
        );
        assert!(critical.windows(2).any(|window| window == [0x04, 0x02]));
    }

    #[test]
    fn parse_ip_helpers_match_node_buffer_encoding() {
        assert_eq!(parse_ipv4_bytes("192.168.1.1"), vec![192, 168, 1, 1]);
        assert_eq!(
            parse_ipv6_bytes("2001:db8::1"),
            vec![
                0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01
            ]
        );
        assert_eq!(
            parse_ipv6_bytes("[fe80::1%eth0]"),
            vec![0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01]
        );
        assert_eq!(
            parse_ipv6_bytes("::ffff:192.0.2.1"),
            vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 0, 2, 1]
        );
        assert_eq!(
            parse_ipv6_bytes("1:2:3:4:5:6:7:8"),
            vec![0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8]
        );
    }

    #[test]
    fn san_extension_encodes_dns_and_ip_general_names() {
        let dns = encode_san_extension(&["localhost".to_owned()]);
        let oid = der_oid(OID_SUBJECT_ALT_NAME);
        assert!(
            dns.windows(oid.len())
                .any(|window| window == oid.as_slice())
        );
        assert!(dns.windows(11).any(|window| {
            window
                == [
                    0x82, 0x09, b'l', b'o', b'c', b'a', b'l', b'h', b'o', b's', b't',
                ]
        }));
        let ipv4 = encode_san_extension(&["127.0.0.1".to_owned()]);
        assert!(
            ipv4.windows(6)
                .any(|window| window == [0x87, 0x04, 127, 0, 0, 1])
        );
        let ipv6 = encode_san_extension(&["[::1]".to_owned()]);
        assert!(ipv6.windows(18).any(|window| {
            window == [0x87, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        }));
    }

    #[test]
    fn key_id_hashes_spki_with_sha256_and_takes_twenty_bytes() {
        let key_id = compute_key_id(b"abc");
        let hex = key_id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(hex, "ba7816bf8f01cfea414140de5dae2223b00361a3");
    }

    #[test]
    fn serial_number_is_positive_sixteen_bytes_with_uppercase_hex() {
        let (bytes, hex) = generate_serial_number();
        assert_eq!(bytes.len(), 16);
        assert_eq!(bytes[0] & 0x80, 0);
        assert_eq!(bytes[0] & 0x01, 0x01);
        assert_eq!(hex.len(), 32);
        assert_eq!(
            hex,
            bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<String>()
        );
    }

    #[test]
    fn der_to_pem_wraps_base64_at_sixty_four_columns() {
        assert_eq!(
            der_to_pem("CERTIFICATE", &[0x30, 0x03, 0x02, 0x01, 0x00]),
            "-----BEGIN CERTIFICATE-----\nMAMCAQA=\n-----END CERTIFICATE-----\n"
        );
        let long = der_to_pem("PRIVATE KEY", &[0u8; 60]);
        let body_lines: Vec<&str> = long.lines().collect();
        assert_eq!(body_lines[0], "-----BEGIN PRIVATE KEY-----");
        assert_eq!(body_lines[1].len(), 64);
        assert_eq!(body_lines[2].len(), 16);
        assert_eq!(body_lines[3], "-----END PRIVATE KEY-----");
    }

    #[test]
    fn cert_serial_and_fingerprint_strip_non_hex_and_normalize_case() {
        assert_eq!(normalize_cert_serial(" 00:ab:cd:EF "), "ABCDEF");
        assert_eq!(normalize_cert_serial("0000"), "");
        assert_eq!(normalize_cert_fingerprint("ab:CD ef 00"), "ABCDEF00");
    }
}
