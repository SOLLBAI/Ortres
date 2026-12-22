#![allow(dead_code)]

//! The parts of Node's `X509Certificate` and `KeyObject` that `MtlsPki.ts` and `MtlsServer.ts`
//! use: reading a certificate's fields, checking who signed it, and signing with a private key.

use std::sync::Arc;

use sha2::{Digest, Sha256};
use tokio_rustls::rustls::SignatureScheme;
use tokio_rustls::rustls::crypto::{CryptoProvider, ring};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::sign::SigningKey;

use super::sign_x509_certificate::{
    SignX509CertificateInput, SignedCertificate, sign_x509_certificate,
};
use super::{OID_BASIC_CONSTRAINTS, OID_COMMON_NAME, OID_SUBJECT_ALT_NAME, der_oid};

const NOT_A_CERTIFICATE: &str = "The file does not hold a PEM certificate.";
const BAD_KEY: &str = "The file does not hold a usable private key.";

/// The algorithms every mTLS connection and certificate check uses, never the process default.
#[expect(
    deprecated,
    reason = "ring is the approved provider; it has no post-quantum key exchange"
)]
pub fn tls_provider() -> CryptoProvider {
    ring::default_provider()
}

/// A DER element: its tag, its content, its full bytes, and what follows it.
type DerElement<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

/// Splits one DER element off `input`.
fn der_element(input: &[u8]) -> Option<DerElement<'_>> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 4 || rest.len() < count {
            return None;
        }
        let (bytes, rest) = rest.split_at(count);
        let length = bytes
            .iter()
            .fold(0usize, |length, byte| (length << 8) | usize::from(*byte));
        // DER lengths use the shortest form.
        if length < 0x80 || bytes[0] == 0 {
            return None;
        }
        (length, rest)
    };
    if rest.len() < length {
        return None;
    }
    let (content, after) = rest.split_at(length);
    Some((tag, content, &input[..input.len() - after.len()], after))
}

/// Splits off an element that must have `tag`: its content, its full bytes, and what follows.
fn der_expect(input: &[u8], tag: u8) -> Option<(&[u8], &[u8], &[u8])> {
    let (found, content, whole, rest) = der_element(input)?;
    (found == tag).then_some((content, whole, rest))
}

/// The items inside a constructed element; stops at the first malformed one.
fn der_items(mut content: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (tag, item, _, rest) = der_element(content)?;
        content = rest;
        Some((tag, item))
    })
}

/// A BIT STRING's bytes; keys and signatures never have unused bits.
fn whole_bits(content: &[u8]) -> Option<&[u8]> {
    match content.split_first()? {
        (0, bits) => Some(bits),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X509Certificate {
    /// `x509.fingerprint256`: `AA:BB:...`.
    pub fingerprint256: String,
    /// `x509.serialNumber`: upper-case hex.
    pub serial_number: String,
    /// `x509.publicKey.export({ type: "spki", format: "der" })`.
    pub public_key_spki: Vec<u8>,
    tbs: Vec<u8>,
    signature_algorithm: Vec<u8>,
    signature: Vec<u8>,
    subject: Vec<u8>,
    not_after: (u8, Vec<u8>),
    extensions: Vec<u8>,
}

impl X509Certificate {
    /// `new NodeCrypto.X509Certificate(pem)`: the first certificate in the file.
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        CertificateDer::from_pem_slice(pem.as_bytes())
            .ok()
            .and_then(|der| Self::from_der(&der))
            .ok_or_else(|| NOT_A_CERTIFICATE.to_string())
    }

    pub fn from_der(der: &[u8]) -> Option<Self> {
        let (certificate, _, trailing) = der_expect(der, 0x30)?;
        if !trailing.is_empty() {
            return None;
        }
        let (mut fields, tbs, rest) = der_expect(certificate, 0x30)?;
        let (signature_algorithm, _, rest) = der_expect(rest, 0x30)?;
        let (signature, _, trailing) = der_expect(rest, 0x03)?;
        if !trailing.is_empty() {
            return None;
        }
        if let Some((_, _, rest)) = der_expect(fields, 0xa0) {
            fields = rest;
        }
        let (serial, _, rest) = der_expect(fields, 0x02)?;
        let (_, _, rest) = der_expect(rest, 0x30)?; // signature algorithm
        let (_, _, rest) = der_expect(rest, 0x30)?; // issuer
        let (validity, _, rest) = der_expect(rest, 0x30)?;
        let (subject, _, rest) = der_expect(rest, 0x30)?;
        let (_, public_key_spki, rest) = der_expect(rest, 0x30)?;
        let (_, _, _, validity) = der_element(validity)?;
        let (not_after_tag, not_after, _, _) = der_element(validity)?;
        let extensions = der_items(rest)
            .find(|(tag, _)| *tag == 0xa3)
            .and_then(|(_, content)| der_expect(content, 0x30))
            .map_or(&[][..], |(content, _, _)| content);
        let first = serial.iter().position(|byte| *byte != 0);
        Some(Self {
            fingerprint256: Sha256::digest(der)
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
            serial_number: first.map_or_else(
                || "00".to_string(),
                |first| {
                    serial[first..]
                        .iter()
                        .map(|byte| format!("{byte:02X}"))
                        .collect()
                },
            ),
            public_key_spki: public_key_spki.to_vec(),
            tbs: tbs.to_vec(),
            signature_algorithm: signature_algorithm.to_vec(),
            signature: whole_bits(signature)?.to_vec(),
            subject: subject.to_vec(),
            not_after: (not_after_tag, not_after.to_vec()),
            extensions: extensions.to_vec(),
        })
    }

    /// `/CN=([^\n]+)/.exec(x509.subject)?.[1]?.trim()`, or `None` when that is empty.
    pub fn subject_common_name(&self) -> Option<String> {
        let common_name = der_oid(OID_COMMON_NAME);
        der_items(&self.subject)
            .flat_map(|(_, set)| der_items(set))
            .find_map(|(_, attribute)| {
                let (_, _, oid, rest) = der_element(attribute)?;
                let (_, value, _, _) = der_element(rest)?;
                (oid == common_name).then(|| String::from_utf8_lossy(value).trim().to_string())
            })
            .filter(|name| !name.is_empty())
    }

    fn extension(&self, oid: &str) -> Option<&[u8]> {
        let oid = der_oid(oid);
        der_items(&self.extensions).find_map(|(_, extension)| {
            let (_, _, found, rest) = der_element(extension)?;
            // `critical` comes between the OID and the value when it is set.
            let value = der_items(rest).find(|(tag, _)| *tag == 0x04)?.1;
            (found == oid).then_some(value)
        })
    }

    /// `x509.ca`.
    pub fn ca(&self) -> bool {
        self.extension(OID_BASIC_CONSTRAINTS)
            .and_then(|value| der_expect(value, 0x30))
            .and_then(|(content, _, _)| der_expect(content, 0x01))
            .is_some_and(|(value, _, _)| value == [0xff])
    }

    /// `x509.subjectAltName`, for the DNS and IP names this PKI writes.
    pub fn subject_alt_name(&self) -> Option<String> {
        let (names, _, _) = der_expect(self.extension(OID_SUBJECT_ALT_NAME)?, 0x30)?;
        let names: Vec<String> = der_items(names)
            .filter_map(|(tag, value)| match (tag, value) {
                (0x82, name) => Some(format!("DNS:{}", String::from_utf8_lossy(name))),
                (0x87, [a, b, c, d]) => Some(format!("IP Address:{a}.{b}.{c}.{d}")),
                (0x87, address) if address.len() == 16 => Some(format!(
                    "IP Address:{}",
                    address
                        .chunks(2)
                        .map(|pair| format!("{:X}", (u16::from(pair[0]) << 8) | u16::from(pair[1])))
                        .collect::<Vec<_>>()
                        .join(":")
                )),
                _ => None,
            })
            .collect();
        Some(names.join(", "))
    }

    /// `Date.parse(x509.validTo)`.
    pub fn valid_to(&self) -> Option<jiff::Timestamp> {
        let (tag, text) = &self.not_after;
        let text = std::str::from_utf8(text).ok()?.strip_suffix('Z')?;
        if !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let text = match (*tag, text.len()) {
            (0x17, 12) if text < "50" => format!("20{text}"),
            (0x17, 12) => format!("19{text}"),
            (0x18, 14) => text.to_string(),
            _ => return None,
        };
        format!(
            "{}-{}-{}T{}:{}:{}Z",
            &text[..4],
            &text[4..6],
            &text[6..8],
            &text[8..10],
            &text[10..12],
            &text[12..]
        )
        .parse()
        .ok()
    }

    /// `x509.verify(issuerPublicKey)`; an algorithm TLS would not accept counts as not signed.
    pub fn verify(&self, issuer_public_key_spki: &[u8]) -> bool {
        let parse = || {
            let (content, _, _) = der_expect(issuer_public_key_spki, 0x30)?;
            let (algorithm, _, rest) = der_expect(content, 0x30)?;
            let (key, _, _) = der_expect(rest, 0x03)?;
            Some((algorithm, whole_bits(key)?))
        };
        let Some((key_algorithm, key)) = parse() else {
            return false;
        };
        tls_provider()
            .signature_verification_algorithms
            .all
            .iter()
            .any(|algorithm| {
                algorithm.public_key_alg_id().as_ref() == key_algorithm
                    && algorithm.signature_alg_id().as_ref() == self.signature_algorithm.as_slice()
                    && algorithm
                        .verify_signature(key, &self.tbs, &self.signature)
                        .is_ok()
            })
    }
}

/// `NodeCrypto.createPrivateKey(pem)`. No `Debug`, and errors never quote the file.
pub struct PrivateKey(Arc<dyn SigningKey>);

impl PrivateKey {
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let der = PrivateKeyDer::from_pem_slice(pem.as_bytes()).map_err(|_| BAD_KEY.to_string())?;
        tls_provider()
            .key_provider
            .load_private_key(der)
            .map(Self)
            .map_err(|_| BAD_KEY.to_string())
    }

    /// `createPublicKey(privateKey).export({ type: "spki", format: "der" })`.
    pub fn public_key_spki(&self) -> Result<Vec<u8>, String> {
        self.0
            .public_key()
            .map(|spki| spki.as_ref().to_vec())
            .ok_or_else(|| BAD_KEY.to_string())
    }

    /// `NodeCrypto.sign("sha256", data, { key, dsaEncoding: "der" })` for a P-256 key.
    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        self.0
            .choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
            .ok_or_else(|| "The CA private key is not an EC P-256 key.".to_string())?
            .sign(data)
            .map_err(|_| "Could not sign with the CA private key.".to_string())
    }
}

/// `signX509Certificate` with the issuer's private key.
pub fn sign_with_key(
    input: &SignX509CertificateInput<'_>,
    issuer_private_key: &PrivateKey,
) -> Result<SignedCertificate, String> {
    let mut failure = None;
    let signed = sign_x509_certificate(input, |tbs| match issuer_private_key.sign(tbs) {
        Ok(signature) => signature,
        Err(error) => {
            failure = Some(error);
            Vec::new()
        }
    });
    failure.map_or(Ok(signed), Err)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::super::sign_x509_certificate::generate_ec_key_pair;
    use super::*;

    fn signed(sans: &[&str], not_after: &str, is_ca: bool) -> (X509Certificate, Vec<u8>, Vec<u8>) {
        let (_, spki, pem) = generate_ec_key_pair().unwrap();
        let certificate = sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: "Ortres Local CA (local)",
                issuer_common_name: "Ortres Local CA (local)",
                subject_spki_der: &spki,
                issuer_public_key_spki_der: &spki,
                not_before: "2026-01-01T00:00:00Z".parse().unwrap(),
                not_after: not_after.parse().unwrap(),
                is_ca,
                extended_key_usages: None,
                sans: Some(sans),
            },
            &PrivateKey::from_pem(&pem).unwrap(),
        )
        .unwrap();
        let der = CertificateDer::from_pem_slice(certificate.pem.as_bytes()).unwrap();
        let x509 = X509Certificate::from_pem(&certificate.pem).unwrap();
        assert_eq!(x509.fingerprint256, certificate.fingerprint256);
        assert_eq!(
            x509.serial_number.trim_start_matches('0'),
            certificate.serial_number
        );
        (x509, spki, der.to_vec())
    }

    #[test]
    fn reads_the_fields_node_reads() {
        let (x509, spki, _) = signed(
            &["localhost", "10.0.0.42", "::1"],
            "2036-01-02T03:04:05Z",
            true,
        );
        assert!(x509.ca());
        assert_eq!(x509.public_key_spki, spki);
        assert_eq!(
            x509.subject_common_name().as_deref(),
            Some("Ortres Local CA (local)")
        );
        assert_eq!(
            x509.subject_alt_name().as_deref(),
            Some("DNS:localhost, IP Address:10.0.0.42, IP Address:0:0:0:0:0:0:0:1")
        );
        assert_eq!(x509.valid_to().unwrap().to_string(), "2036-01-02T03:04:05Z");
        let (leaf, _, _) = signed(&[], "2051-01-02T03:04:05Z", false);
        assert!(!leaf.ca());
        assert_eq!(leaf.subject_alt_name(), None);
        assert_eq!(leaf.valid_to().unwrap().to_string(), "2051-01-02T03:04:05Z");
    }

    #[test]
    fn verifies_only_the_signing_key_and_untouched_bytes() {
        let (x509, spki, der) = signed(&[], "2036-01-01T00:00:00Z", true);
        let (_, other, _) = signed(&[], "2036-01-01T00:00:00Z", true);
        assert!(x509.verify(&spki));
        assert!(!x509.verify(&other));
        assert!(!x509.verify(b"not a key"));
        let mut changed = der;
        let at = changed
            .windows(6)
            .position(|bytes| bytes == b"Ortres")
            .unwrap();
        changed[at] = b'X';
        assert!(!X509Certificate::from_der(&changed).unwrap().verify(&spki));
    }

    #[test]
    fn truncated_certificates_are_rejected() {
        let (_, _, der) = signed(&["localhost"], "2036-01-01T00:00:00Z", true);
        for length in 0..der.len() {
            assert_eq!(X509Certificate::from_der(&der[..length]), None);
        }
        let mut trailing = der;
        trailing.push(0);
        assert_eq!(X509Certificate::from_der(&trailing), None);
    }

    #[test]
    fn unusable_keys_are_named_without_quoting_them() {
        for pem in ["", "-----BEGIN PRIVATE KEY secret", "not a key"] {
            assert_eq!(PrivateKey::from_pem(pem).err().as_deref(), Some(BAD_KEY));
        }
    }
}
