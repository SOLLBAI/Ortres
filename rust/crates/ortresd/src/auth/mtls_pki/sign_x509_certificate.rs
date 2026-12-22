#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsPki.ts` lines 301–489 (part 2 of 5).
//!
//! Declarations: `signX509Certificate`, `generateEcKeyPair`, `VALID_DNS_SAN`,
//! `isValidSanEntry`, `collectDefaultServerSans`, `parseCertificateSans`,
//! `canonicalSanKey`, `readRegistrySync`, `writeFileWithMode`, `writeSecretFile`.
//! Part 1 (`mod.rs`, #2148) holds the DER helpers/paths used here. Node's
//! `KeyObject`/`X509Certificate` become byte-level SPKI/private-key inputs and
//! an injected signer; fingerprints and serials come from the part-1 helpers.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr};

use p256::ecdsa::SigningKey;
use sha2::{Digest, Sha256};

use super::{
    MtlsPkiError, MtlsRegistryFile, OID_AUTHORITY_KEY_ID, OID_BASIC_CONSTRAINTS, OID_COMMON_NAME,
    OID_ECDSA_WITH_SHA256, OID_EXT_KEY_USAGE, OID_KEY_USAGE, OID_ORGANIZATION, OID_SUBJECT_KEY_ID,
    compute_key_id, decode_registry_json, der_bit_string, der_boolean, der_explicit, der_extension,
    der_integer, der_integer_bytes, der_name, der_octet_string, der_oid, der_sequence, der_tag,
    der_time, der_to_pem, encode_san_extension, generate_serial_number, normalize_cert_serial,
};

const OID_EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
const OID_P256: &str = "1.2.840.10045.3.1.7";

/// `signX509Certificate` input (lines 301–312).
pub struct SignX509CertificateInput<'a> {
    pub subject_common_name: &'a str,
    pub issuer_common_name: &'a str,
    pub subject_spki_der: &'a [u8],
    pub issuer_public_key_spki_der: &'a [u8],
    pub not_before: jiff::Timestamp,
    pub not_after: jiff::Timestamp,
    pub is_ca: bool,
    pub extended_key_usages: Option<&'a [&'a str]>,
    pub sans: Option<&'a [&'a str]>,
}

/// `signX509Certificate` output (lines 312–317; `x509` fields flattened).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedCertificate {
    pub pem: String,
    pub serial_number: String,
    pub fingerprint256: String,
}

/// `signX509Certificate` (lines 301–385): builds the TBSCertificate, signs via
/// `sign` (ECDSA-SHA256 DER), and wraps it in a certificate PEM.
pub fn sign_x509_certificate<F>(input: &SignX509CertificateInput<'_>, sign: F) -> SignedCertificate
where
    F: FnOnce(&[u8]) -> Vec<u8>,
{
    let (serial_bytes, _serial_hex) = generate_serial_number();
    let sig_alg = der_sequence(&[der_oid(OID_ECDSA_WITH_SHA256)]);
    let subject_key_id = compute_key_id(input.subject_spki_der);
    let authority_key_id = compute_key_id(input.issuer_public_key_spki_der);

    let basic_constraints_value = if input.is_ca {
        der_sequence(&[der_boolean(true), der_integer(0)])
    } else {
        der_sequence(&[])
    };
    let key_usage_value = if input.is_ca {
        // keyCertSign (bit 5) | cRLSign (bit 6)
        der_bit_string(&[0x06], 1)
    } else {
        // digitalSignature (bit 0)
        der_bit_string(&[0x80], 7)
    };
    let mut extensions: Vec<Vec<u8>> = vec![
        der_extension(OID_BASIC_CONSTRAINTS, true, &basic_constraints_value),
        der_extension(OID_KEY_USAGE, true, &key_usage_value),
        der_extension(
            OID_SUBJECT_KEY_ID,
            false,
            &der_octet_string(&subject_key_id),
        ),
        der_extension(
            OID_AUTHORITY_KEY_ID,
            false,
            &der_sequence(&[der_tag(0x80, &authority_key_id)]),
        ),
    ];

    if let Some(usages) = input.extended_key_usages
        && !usages.is_empty()
    {
        extensions.push(der_extension(
            OID_EXT_KEY_USAGE,
            false,
            &der_sequence(&usages.iter().map(|oid| der_oid(oid)).collect::<Vec<_>>()),
        ));
    }
    if let Some(sans) = input.sans
        && !sans.is_empty()
    {
        let owned: Vec<String> = sans.iter().map(|san| san.to_string()).collect();
        extensions.push(encode_san_extension(&owned));
    }

    let tbs_der = der_sequence(&[
        der_explicit(0, &der_integer(2)), // v3
        der_integer_bytes(&serial_bytes),
        sig_alg.clone(),
        der_name(&[
            (OID_ORGANIZATION, "Ortres Local"),
            (OID_COMMON_NAME, input.issuer_common_name),
        ]),
        der_sequence(&[der_time(&input.not_before), der_time(&input.not_after)]),
        der_name(&[
            (OID_ORGANIZATION, "Ortres Local"),
            (OID_COMMON_NAME, input.subject_common_name),
        ]),
        input.subject_spki_der.to_vec(),
        der_explicit(3, &der_sequence(&extensions)),
    ]);

    let signature = sign(&tbs_der);
    let cert_der = der_sequence(&[tbs_der, sig_alg, der_bit_string(&signature, 0)]);
    let pem = der_to_pem("CERTIFICATE", &cert_der);
    let fingerprint = Sha256::digest(&cert_der)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let serial_number = normalize_cert_serial(&_serial_hex);
    SignedCertificate {
        pem,
        serial_number,
        fingerprint256: fingerprint,
    }
}

/// `generateEcKeyPair` (lines 387–397): returns (private_key_der, public_spki_der, private_key_pem),
/// both keys encoded as Node's `pkcs8` and `spki` exports.
pub fn generate_ec_key_pair() -> Result<(Vec<u8>, Vec<u8>, String), String> {
    // A random scalar is outside the curve's order about once in 2^32 tries.
    let key = loop {
        let mut scalar = [0u8; 32];
        getrandom::fill(&mut scalar).map_err(|error| error.to_string())?;
        if let Ok(key) = SigningKey::from_slice(&scalar) {
            break key;
        }
    };
    let point = key.verifying_key().to_encoded_point(false);
    let algorithm = der_sequence(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_P256)]);
    let public_key = der_bit_string(point.as_bytes(), 0);
    let ec_private_key = der_sequence(&[
        der_integer(1),
        der_octet_string(&key.to_bytes()),
        der_explicit(1, &public_key),
    ]);
    let private_der = der_sequence(&[
        der_integer(0),
        algorithm.clone(),
        der_octet_string(&ec_private_key),
    ]);
    let private_pem = der_to_pem("PRIVATE KEY", &private_der);
    Ok((
        private_der,
        der_sequence(&[algorithm, public_key]),
        private_pem,
    ))
}

pub const VALID_DNS_SAN: &str = r"^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$";

fn is_valid_dns_label_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '-'
}

fn is_valid_dns_san(entry: &str) -> bool {
    // Regex-free equivalent of VALID_DNS_SAN.
    if entry.is_empty() {
        return false;
    }
    for label in entry.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let chars: Vec<char> = label.chars().collect();
        if !chars[0].is_ascii_alphanumeric() || !chars[chars.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !chars.iter().all(|c| is_valid_dns_label_char(*c)) {
            return false;
        }
    }
    true
}

pub fn is_valid_san_entry(entry: &str) -> bool {
    if entry.is_empty() || entry.chars().count() > 253 {
        return false;
    }
    if entry.parse::<IpAddr>().is_ok() {
        return true;
    }
    is_valid_dns_san(entry)
}

/// `Interfaces` input row for `collectDefaultServerSans`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceEntry {
    pub address: String,
    pub family: String,
    pub internal: bool,
}

/// `collectDefaultServerSans` (lines 408–439): `localhost`, loopback IPs, the
/// hostname, non-internal non-link-local IPv4s, then validated extras (sorted).
pub fn collect_default_server_sans(
    extra_sans: Option<&[&str]>,
    hostname_value: &str,
    interfaces: &[NetworkInterfaceEntry],
) -> Result<Vec<String>, MtlsPkiError> {
    let mut sans: HashSet<String> = [
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
    ]
    .into_iter()
    .collect();
    let hostname = hostname_value.trim();
    if is_valid_san_entry(hostname) {
        sans.insert(hostname.to_string());
    }
    for entry in interfaces {
        if entry.internal {
            continue;
        }
        if entry.family == "IPv4" && !entry.address.starts_with("169.254.") {
            sans.insert(entry.address.clone());
        }
    }
    for raw in extra_sans.unwrap_or(&[]) {
        let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
        let trimmed = trimmed.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() || trimmed == "0.0.0.0" || trimmed == "::" {
            continue;
        }
        if !is_valid_san_entry(trimmed) {
            return Err(MtlsPkiError {
                operation: "validate-san".to_string(),
                detail: format!(
                    "Invalid SAN entry \"{raw}\"; expected an IP address or RFC 1123 DNS hostname."
                ),
                cause: None,
            });
        }
        sans.insert(trimmed.to_string());
    }
    let mut sorted: Vec<String> = sans.into_iter().collect();
    sorted.sort();
    Ok(sorted)
}

pub(super) fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | '\u{20}'
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

/// `parseCertificateSans` (lines 441–449): splits Node's subjectAltName text.
pub fn parse_certificate_sans(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    raw.split(',')
        .map(|entry| {
            let trimmed = js_trim(entry);
            let stripped = strip_san_prefix(trimmed);
            js_trim(stripped).to_string()
        })
        .filter(|entry| !entry.is_empty())
        .collect()
}

fn strip_san_prefix(entry: &str) -> &str {
    let lowered = entry.to_lowercase();
    for prefix in ["dns:", "ip address:"] {
        if lowered.starts_with(prefix) {
            return &entry[prefix.len()..];
        }
    }
    entry
}

/// `canonicalSanKey` (lines 451–461).
pub fn canonical_san_key(raw_entry: &str) -> String {
    let entry = js_trim(raw_entry)
        .trim_start_matches('[')
        .trim_end_matches(']');
    match entry.parse::<IpAddr>() {
        Ok(IpAddr::V6(address)) => {
            let bytes = ipv6_bytes(address);
            format!("ip6:{}", hex_lower(&bytes))
        }
        Ok(IpAddr::V4(_)) => format!("ip4:{entry}"),
        Err(_) => format!("dns:{}", entry.to_lowercase()),
    }
}

fn ipv6_bytes(address: Ipv6Addr) -> [u8; 16] {
    address.octets()
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `readRegistrySync` (lines 463–470). An unreadable registry is an error, never an empty one:
/// writing an empty one back would undo every revocation.
pub fn read_registry_sync(registry_path: &str) -> Result<MtlsRegistryFile, String> {
    let empty = MtlsRegistryFile {
        version: 1,
        clients: Vec::new(),
    };
    let raw = match std::fs::read_to_string(registry_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(empty),
        Err(error) => return Err(error.to_string()),
    };
    let raw = js_trim(&raw);
    if raw.is_empty() {
        return Ok(empty);
    }
    decode_registry_json(raw).map_err(|error| error.to_string())
}

/// `writeFileWithMode` (lines 472–486): atomic write, then best-effort chmod.
pub fn write_file_with_mode(file_path: &str, contents: &str, mode: u32) -> Result<(), String> {
    ortres_shared::atomic_write::write_file_string_atomically(
        std::path::Path::new(file_path),
        contents,
    )
    .map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(file_path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// `writeSecretFile` (lines 488–489): mode `0o600`.
pub fn write_secret_file(file_path: &str, contents: &str) -> Result<(), String> {
    write_file_with_mode(file_path, contents, 0o600)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::x509_certificate::PrivateKey;
    use super::*;

    #[test]
    fn generated_keys_are_distinct_and_load_as_pkcs8() {
        let (_, spki, pem) = generate_ec_key_pair().unwrap();
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----"));
        let loaded = PrivateKey::from_pem(&pem).ok().unwrap();
        assert_eq!(loaded.public_key_spki().unwrap(), spki);
        assert_ne!(generate_ec_key_pair().unwrap().1, spki);
    }

    // TS branch cases (no TS test exists): SAN validation, canonical keys, signing shape
    #[test]
    fn san_validation_accepts_ips_and_dns_names() {
        assert_eq!(
            VALID_DNS_SAN,
            r"^[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(\.[a-zA-Z0-9]([a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$"
        );
        assert!(is_valid_san_entry("localhost"));
        assert!(is_valid_san_entry("box.tail.ts.net"));
        assert!(is_valid_san_entry("192.168.1.1"));
        assert!(is_valid_san_entry("::1"));
        assert!(is_valid_san_entry("fe80::1"));
        assert!(!is_valid_san_entry(""));
        assert!(!is_valid_san_entry(&"a".repeat(254)));
        assert!(!is_valid_san_entry("-bad.example"));
        assert!(!is_valid_san_entry("bad_name.example"));
        assert!(!is_valid_san_entry("bad..example"));
        assert!(!is_valid_san_entry(&format!("{}.example", "a".repeat(64))));
    }

    #[test]
    fn collect_default_sans_merges_and_validates_extras() {
        let interfaces = vec![
            NetworkInterfaceEntry {
                address: "192.168.1.10".into(),
                family: "IPv4".into(),
                internal: false,
            },
            NetworkInterfaceEntry {
                address: "169.254.1.1".into(),
                family: "IPv4".into(),
                internal: false,
            },
            NetworkInterfaceEntry {
                address: "fe80::1".into(),
                family: "IPv6".into(),
                internal: false,
            },
            NetworkInterfaceEntry {
                address: "10.0.0.5".into(),
                family: "IPv4".into(),
                internal: true,
            },
        ];
        let sans = collect_default_server_sans(
            Some(&[" example.com ", "[::1]", "0.0.0.0", "", "::"]),
            " my-host ",
            &interfaces,
        )
        .expect("sans");
        assert!(sans.contains(&"localhost".to_string()));
        assert!(sans.contains(&"127.0.0.1".to_string()));
        assert!(sans.contains(&"::1".to_string()));
        assert!(sans.contains(&"my-host".to_string()));
        assert!(sans.contains(&"192.168.1.10".to_string()));
        assert!(sans.contains(&"example.com".to_string()));
        assert!(!sans.contains(&"169.254.1.1".to_string()));
        assert!(!sans.contains(&"10.0.0.5".to_string()));
        assert!(!sans.iter().any(|san| san == "0.0.0.0" || san == "::"));
        // Sorted (JS `toSorted` default order).
        let mut sorted = sans.clone();
        sorted.sort();
        // Rust String sort is byte order; JS sorts UTF-16 code units — same for these ASCII entries.
        assert_eq!(sans, sorted);

        let error = collect_default_server_sans(Some(&["not_a_host!"]), "host", &interfaces)
            .expect_err("invalid extra");
        assert_eq!(error.operation, "validate-san");
        assert_eq!(
            error.detail,
            "Invalid SAN entry \"not_a_host!\"; expected an IP address or RFC 1123 DNS hostname."
        );
    }

    #[test]
    fn certificate_sans_parse_and_canonicalize() {
        assert!(parse_certificate_sans(None).is_empty());
        assert!(parse_certificate_sans(Some("")).is_empty());
        let parsed = parse_certificate_sans(Some(
            "DNS:box.tail.ts.net, IP Address:192.168.1.1, IP Address:0:0:0:0:0:0:0:1, DNS:EXAMPLE.com",
        ));
        assert_eq!(
            parsed,
            [
                "box.tail.ts.net",
                "192.168.1.1",
                "0:0:0:0:0:0:0:1",
                "EXAMPLE.com"
            ]
        );
        assert_eq!(canonical_san_key("box.tail.ts.net"), "dns:box.tail.ts.net");
        assert_eq!(canonical_san_key("BOX.Tail.TS.Net"), "dns:box.tail.ts.net");
        assert_eq!(canonical_san_key("192.168.1.1"), "ip4:192.168.1.1");
        assert_eq!(
            canonical_san_key("[::1]"),
            "ip6:00000000000000000000000000000001"
        );
        assert_eq!(
            canonical_san_key("0:0:0:0:0:0:0:1"),
            "ip6:00000000000000000000000000000001"
        );
        assert_eq!(canonical_san_key(" 192.168.1.1 "), "ip4:192.168.1.1");
    }

    #[test]
    fn sign_x509_certificate_builds_ca_and_leaf_shapes() {
        let not_before: jiff::Timestamp = "2026-01-01T00:00:00Z".parse().expect("ts");
        let not_after: jiff::Timestamp = "2027-01-01T00:00:00Z".parse().expect("ts");
        let signed = sign_x509_certificate(
            &SignX509CertificateInput {
                subject_common_name: "Ortres Local CA (local)",
                issuer_common_name: "Ortres Local CA (local)",
                subject_spki_der: b"spki-ca",
                issuer_public_key_spki_der: b"spki-ca",
                not_before,
                not_after,
                is_ca: true,
                extended_key_usages: None,
                sans: None,
            },
            |tbs| {
                let mut digest = Sha256::new();
                digest.update(tbs);
                digest.finalize().to_vec()
            },
        );
        assert!(signed.pem.contains("-----BEGIN CERTIFICATE-----"), "ca pem");
        assert!(signed.pem.contains("-----END CERTIFICATE-----"));
        // The serial is random and its leading zeros are dropped.
        assert!((1..=32).contains(&signed.serial_number.len()));
        assert!(signed.serial_number.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(signed.fingerprint256.split(':').count(), 32);

        let leaf = sign_x509_certificate(
            &SignX509CertificateInput {
                subject_common_name: "Ortres Local Server",
                issuer_common_name: "Ortres Local CA (local)",
                subject_spki_der: b"spki-leaf",
                issuer_public_key_spki_der: b"spki-ca",
                not_before,
                not_after,
                is_ca: false,
                extended_key_usages: Some(&["1.3.6.1.5.5.7.3.1"]),
                sans: Some(&["localhost", "127.0.0.1"]),
            },
            |_tbs| vec![0x11; 32],
        );
        assert!(leaf.pem.contains("-----BEGIN CERTIFICATE-----"), "leaf pem");
        assert_ne!(leaf.fingerprint256, signed.fingerprint256);
    }

    #[test]
    fn registry_read_and_secret_write_round_trip() {
        let directory = tempfile::tempdir().expect("tempdir");
        let registry = directory.path().join("clients.json");
        let missing = read_registry_sync(&registry.to_string_lossy()).unwrap();
        assert_eq!(missing.version, 1);
        assert!(missing.clients.is_empty());

        std::fs::write(&registry, "  ").expect("blank");
        assert!(
            read_registry_sync(&registry.to_string_lossy())
                .unwrap()
                .clients
                .is_empty()
        );

        std::fs::write(&registry, r#"{"version":1,"clients":[{"id":"c1","label":"Laptop","serialNumber":"AB","fingerprint256":"CD","createdAt":"2026-01-01T00:00:00.000Z","expiresAt":"2026-04-01T00:00:00.000Z"}]}"#)
            .expect("write");
        let loaded = read_registry_sync(&registry.to_string_lossy()).unwrap();
        assert_eq!(loaded.clients.len(), 1);
        assert_eq!(loaded.clients[0].id, "c1");
        std::fs::write(&registry, "{corrupted-json").expect("corrupt");
        assert!(read_registry_sync(&registry.to_string_lossy()).is_err());

        let secret = directory.path().join("secret.pem");
        write_secret_file(&secret.to_string_lossy(), "pem-data").expect("secret write");
        assert_eq!(std::fs::read_to_string(&secret).expect("read"), "pem-data");
    }
}
