#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsServer.ts`: local TLS 1.3 mutual-TLS (mTLS) HTTPS server and
//! client helpers.
//!
//! This crate has no TLS server library, so `MtlsHttpsServer` holds the options a listener must
//! apply and the peer check it must run; binding the listener itself is not ported.

use std::fmt;

use sha2::{Digest, Sha256};

use crate::auth_mtls_pki::MtlsPkiError;
use crate::auth_mtls_pki::issue_mtls_client_certificate::{
    EnsureMaterialsFn, is_mtls_client_revoked, issue_ephemeral_local_cli_client_cert,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MtlsServerOptionsInput {
    pub enabled: bool,
    pub mtls_dir: String,
    pub host: Option<String>,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub ca_path: Option<String>,
}

/// `NodeHttps.ServerOptions`. `key` is a private key, so there is no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpsServerOptions {
    pub cert: String,
    pub key: String,
    pub ca: String,
    pub min_version: &'static str,
    pub request_cert: bool,
    pub reject_unauthorized: bool,
}

impl HttpsServerOptions {
    fn mutual_tls(cert: String, key: String, ca: String) -> Self {
        Self {
            cert,
            key,
            ca,
            min_version: "TLSv1.3",
            request_cert: true,
            reject_unauthorized: true,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedMtlsServerConfig {
    pub https_options: HttpsServerOptions,
    pub ca_fingerprint256: String,
    pub server_fingerprint256: String,
    pub mtls_dir: String,
    pub is_managed_pki: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtlsConfigError {
    pub detail: String,
    pub cause: Option<String>,
}

impl fmt::Display for MtlsConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invalid mTLS configuration: {}", self.detail)
    }
}

impl std::error::Error for MtlsConfigError {}

/// What `resolve_mtls_server_config` fails with.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolveMtlsServerConfigError {
    Config(MtlsConfigError),
    Pki(MtlsPkiError),
}

impl fmt::Display for ResolveMtlsServerConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(f),
            Self::Pki(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ResolveMtlsServerConfigError {}

pub fn is_mtls_enabled(
    mtls_enabled: Option<bool>,
    tls_cert_path: Option<&str>,
    tls_key_path: Option<&str>,
    tls_ca_path: Option<&str>,
) -> bool {
    mtls_enabled == Some(true)
        || tls_cert_path.is_some()
        || tls_key_path.is_some()
        || tls_ca_path.is_some()
}

/// `createPublicKey(createPrivateKey(pem)).export({ type: "spki", format: "der" })`: the SPKI DER
/// of a PEM private key's public half, or why the key is unusable.
pub type PublicKeySpkiFn<'a> = &'a (dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync);

/// The fields of a `NodeCrypto.X509Certificate` used here.
struct X509Certificate {
    fingerprint256: String,
    public_key_spki: Vec<u8>,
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

fn der_sequence_content(input: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (tag, content, whole, rest) = der_element(input)?;
    (tag == 0x30).then_some((content, whole, rest))
}

fn certificate_spki(der: &[u8]) -> Option<Vec<u8>> {
    let (certificate, _, trailing) = der_sequence_content(der)?;
    if !trailing.is_empty() {
        return None;
    }
    let (mut tbs, _, signature_part) = der_sequence_content(certificate)?;
    let (_, _, signature) = der_sequence_content(signature_part)?;
    let (signature_tag, _, _, trailing) = der_element(signature)?;
    if signature_tag != 0x03 || !trailing.is_empty() {
        return None;
    }
    let (tag, _, _, rest) = der_element(tbs)?;
    if tag == 0xa0 {
        tbs = rest;
    }
    let (serial_tag, _, _, mut rest) = der_element(tbs)?;
    if serial_tag != 0x02 {
        return None;
    }
    // signature algorithm, issuer, validity, subject
    for _ in 0..4 {
        rest = der_sequence_content(rest)?.2;
    }
    let (_, spki, _) = der_sequence_content(rest)?;
    Some(spki.to_vec())
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let compact: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let data = compact
        .strip_suffix(b"==")
        .or_else(|| compact.strip_suffix(b"="))
        .unwrap_or(&compact);
    if !compact.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0u32);
    for byte in data {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = ((bits << 6) | u32::from(value)) & 0xffff;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// `new NodeCrypto.X509Certificate(pem)`: the first certificate in the file.
fn parse_x509_certificate(pem: &str) -> Result<X509Certificate, String> {
    let parse = || {
        let body = pem
            .split_once("-----BEGIN CERTIFICATE-----")?
            .1
            .split_once("-----END CERTIFICATE-----")?
            .0;
        let der = base64_decode(body)?;
        Some(X509Certificate {
            public_key_spki: certificate_spki(&der)?,
            fingerprint256: Sha256::digest(&der)
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(":"),
        })
    };
    parse().ok_or_else(|| "The file does not hold a PEM certificate.".to_string())
}

fn custom_config(
    mtls_dir: &str,
    (cert_path, key_path, ca_path): (&str, &str, &str),
    public_key_spki: PublicKeySpkiFn<'_>,
) -> Result<ResolvedMtlsServerConfig, String> {
    let read = |path: &str| std::fs::read_to_string(path).map_err(|error| error.to_string());
    let cert_pem = read(cert_path)?;
    let key_pem = read(key_path)?;
    let ca_pem = read(ca_path)?;
    let server_x509 = parse_x509_certificate(&cert_pem)?;
    let ca_x509 = parse_x509_certificate(&ca_pem)?;
    if public_key_spki(&key_pem)? != server_x509.public_key_spki {
        return Err("--tls-key does not match the public key in --tls-cert.".to_string());
    }
    Ok(ResolvedMtlsServerConfig {
        https_options: HttpsServerOptions::mutual_tls(cert_pem, key_pem, ca_pem),
        ca_fingerprint256: ca_x509.fingerprint256,
        server_fingerprint256: server_x509.fingerprint256,
        mtls_dir: mtls_dir.to_string(),
        is_managed_pki: false,
    })
}

/// `ensure_local_mtls_pki` is `ensureLocalMtlsPki`; its second argument is the extra SAN.
pub async fn resolve_mtls_server_config(
    input: &MtlsServerOptionsInput,
    ensure_local_mtls_pki: &EnsureMaterialsFn,
    public_key_spki: PublicKeySpkiFn<'_>,
) -> Result<ResolvedMtlsServerConfig, ResolveMtlsServerConfigError> {
    let has_custom_any =
        input.cert_path.is_some() || input.key_path.is_some() || input.ca_path.is_some();
    if has_custom_any {
        let given = |path: &Option<String>| path.clone().filter(|path| !path.is_empty());
        let (Some(cert_path), Some(key_path), Some(ca_path)) = (
            given(&input.cert_path),
            given(&input.key_path),
            given(&input.ca_path),
        ) else {
            return Err(ResolveMtlsServerConfigError::Config(MtlsConfigError {
                detail: "Custom mTLS requires all three of --tls-cert, --tls-key, and --tls-ca (or use --mtls for automatic local PKI).".to_string(),
                cause: None,
            }));
        };
        return custom_config(
            &input.mtls_dir,
            (&cert_path, &key_path, &ca_path),
            public_key_spki,
        )
        .map_err(|cause| {
            ResolveMtlsServerConfigError::Config(MtlsConfigError {
                detail: "Failed to read, parse, or match --tls-cert, --tls-key, and --tls-ca."
                    .to_string(),
                cause: Some(cause),
            })
        });
    }

    let host = input.host.clone().filter(|host| !host.is_empty());
    let materials = ensure_local_mtls_pki(input.mtls_dir.clone(), host)
        .await
        .map_err(ResolveMtlsServerConfigError::Pki)?;
    Ok(ResolvedMtlsServerConfig {
        https_options: HttpsServerOptions::mutual_tls(
            materials.server_cert_pem,
            materials.server_key_pem,
            materials.ca_cert_pem,
        ),
        ca_fingerprint256: materials.ca_fingerprint256,
        server_fingerprint256: materials.server_fingerprint256,
        mtls_dir: input.mtls_dir.clone(),
        is_managed_pki: true,
    })
}

/// `tlsSocket.getPeerCertificate(false)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerCertificate {
    pub serial_number: Option<String>,
    pub fingerprint256: Option<String>,
}

pub type OnRevokedClient = Box<dyn Fn(&PeerCertificate) + Send + Sync>;

/// A TLS 1.3 mutual-TLS HTTPS server's options and peer check.
pub struct MtlsHttpsServer {
    resolved: ResolvedMtlsServerConfig,
    on_revoked_client: Option<OnRevokedClient>,
}

/// The listener must reject unauthenticated peers during the TLS handshake with
/// [`MtlsHttpsServer::https_options`], and drop the connection when
/// [`MtlsHttpsServer::reject_if_revoked`] says so.
pub fn create_mtls_https_server(
    resolved: ResolvedMtlsServerConfig,
    on_revoked_client: Option<OnRevokedClient>,
) -> MtlsHttpsServer {
    MtlsHttpsServer {
        resolved,
        on_revoked_client,
    }
}

impl MtlsHttpsServer {
    pub fn https_options(&self) -> &HttpsServerOptions {
        &self.resolved.https_options
    }

    /// Whether the connection must be destroyed without serving it. Run it after the handshake and
    /// again before every request or upgrade reaches a handler, so a revoked client on an
    /// already-open keep-alive socket can never trigger side effects.
    #[must_use]
    pub fn reject_if_revoked(&self, authorized: bool, peer: Option<&PeerCertificate>) -> bool {
        if !authorized {
            return true;
        }
        let Some(peer) = peer else { return true };
        let fingerprint = peer
            .fingerprint256
            .as_deref()
            .filter(|fingerprint| !fingerprint.is_empty());
        if fingerprint.is_none() {
            return true;
        }
        if self.resolved.is_managed_pki
            && is_mtls_client_revoked(
                &self.resolved.mtls_dir,
                peer.serial_number.as_deref(),
                fingerprint,
            )
        {
            if let Some(on_revoked_client) = &self.on_revoked_client {
                on_revoked_client(peer);
            }
            return true;
        }
        false
    }
}

/// `createLocalCliMtlsFetch`'s mTLS-authenticated client. Dropping it closes its connections.
/// `None` when this machine has no local PKI. `generate`, `sign` and `now_ms` are what
/// `issue_ephemeral_local_cli_client_cert` needs.
pub fn create_local_cli_mtls_fetch<Generate, Sign>(
    mtls_dir: &str,
    generate: Generate,
    sign: Sign,
    now_ms: i64,
) -> Result<Option<reqwest::Client>, reqwest::Error>
where
    Generate: FnOnce() -> (Vec<u8>, Vec<u8>, String),
    Sign: FnOnce(&[u8]) -> Vec<u8>,
{
    let Some(bundle) = issue_ephemeral_local_cli_client_cert(mtls_dir, generate, sign, now_ms)
    else {
        return Ok(None);
    };
    let identity =
        reqwest::Identity::from_pem(format!("{}\n{}", bundle.cert_pem, bundle.key_pem).as_bytes())?;
    let ca = reqwest::Certificate::from_pem(bundle.ca_cert_pem.as_bytes())?;
    reqwest::Client::builder()
        .use_rustls_tls()
        // Only this machine's own CA vouches for the server.
        .tls_built_in_root_certs(false)
        .add_root_certificate(ca)
        .identity(identity)
        .min_tls_version(reqwest::tls::Version::TLS_1_3)
        .http1_only()
        // undici's Agent ignores proxy variables.
        .no_proxy()
        .build()
        .map(Some)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::{Signature, SigningKey};

    use super::*;
    use crate::auth_mtls_pki::sign_x509_certificate::{
        SignX509CertificateInput, sign_x509_certificate,
    };
    use crate::auth_mtls_pki::{
        MtlsServerMaterials, OID_CLIENT_AUTH, OID_SERVER_AUTH, der_bit_string, der_explicit,
        der_integer, der_octet_string, der_oid, der_sequence, der_to_pem, resolve_mtls_paths,
    };

    const OID_EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";
    const OID_P256: &str = "1.2.840.10045.3.1.7";

    struct Key(SigningKey);
    impl Key {
        fn new(seed: u8) -> Self {
            Self(SigningKey::from_slice(&[seed; 32]).unwrap())
        }
        fn point(&self) -> Vec<u8> {
            self.0
                .verifying_key()
                .to_encoded_point(false)
                .as_bytes()
                .to_vec()
        }
        fn algorithm() -> Vec<u8> {
            der_sequence(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_P256)])
        }
        fn spki(&self) -> Vec<u8> {
            der_sequence(&[Self::algorithm(), der_bit_string(&self.point(), 0)])
        }
        fn pem(&self) -> String {
            let sec1 = der_sequence(&[
                der_integer(1),
                der_octet_string(&self.0.to_bytes()),
                der_explicit(1, &der_bit_string(&self.point(), 0)),
            ]);
            der_to_pem(
                "PRIVATE KEY",
                &der_sequence(&[der_integer(0), Self::algorithm(), der_octet_string(&sec1)]),
            )
        }
        fn sign(&self, data: &[u8]) -> Vec<u8> {
            let signature: Signature = self.0.sign(data);
            signature.to_der().as_bytes().to_vec()
        }
    }

    fn certificate(subject: &Key, issuer: &Key, is_ca: bool, usage: &str) -> String {
        sign_x509_certificate(
            &SignX509CertificateInput {
                subject_common_name: "Ortres Local CA",
                issuer_common_name: "Ortres Local CA",
                subject_spki_der: &subject.spki(),
                issuer_public_key_spki_der: &issuer.spki(),
                not_before: "2026-01-01T00:00:00Z".parse().unwrap(),
                not_after: "2036-01-01T00:00:00Z".parse().unwrap(),
                is_ca,
                extended_key_usages: Some(&[usage]),
                sans: None,
            },
            |tbs| issuer.sign(tbs),
        )
        .pem
    }

    /// Derives the public half of the keys these tests write.
    fn public_key_spki(pem: &str) -> Result<Vec<u8>, String> {
        [1, 2, 3]
            .map(Key::new)
            .iter()
            .find(|key| key.pem() == pem)
            .map(Key::spki)
            .ok_or_else(|| "unsupported key".to_string())
    }

    fn no_pki() -> EnsureMaterialsFn {
        Arc::new(|_, _| panic!("custom TLS files must not create a local PKI"))
    }

    fn write(dir: &Path, name: &str, contents: &str) -> Option<String> {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        Some(path.to_string_lossy().into_owned())
    }

    fn resolved(mtls_dir: &str, is_managed_pki: bool) -> ResolvedMtlsServerConfig {
        ResolvedMtlsServerConfig {
            https_options: HttpsServerOptions::mutual_tls("c".into(), "k".into(), "a".into()),
            ca_fingerprint256: String::new(),
            server_fingerprint256: String::new(),
            mtls_dir: mtls_dir.to_string(),
            is_managed_pki,
        }
    }

    #[test]
    fn any_tls_path_enables_mtls() {
        assert!(is_mtls_enabled(Some(true), None, None, None));
        assert!(is_mtls_enabled(None, Some("c"), None, None));
        assert!(is_mtls_enabled(Some(false), None, Some("k"), None));
        assert!(is_mtls_enabled(None, None, None, Some("")));
        assert!(!is_mtls_enabled(Some(false), None, None, None));
    }

    // TS: "rejects partial custom TLS flag sets, mismatched cert/key pairs, and invalid SANs"
    #[tokio::test]
    async fn rejects_partial_custom_tls_flag_sets_and_mismatched_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, server, client) = (Key::new(1), Key::new(2), Key::new(3));
        let mut input = MtlsServerOptionsInput {
            enabled: true,
            mtls_dir: dir.path().to_string_lossy().into_owned(),
            cert_path: write(
                dir.path(),
                "server.pem",
                &certificate(&server, &ca, false, OID_SERVER_AUTH),
            ),
            ..MtlsServerOptionsInput::default()
        };
        let resolve = |input: MtlsServerOptionsInput| async move {
            resolve_mtls_server_config(&input, &no_pki(), &public_key_spki).await
        };
        let detail_of = |result: Result<_, ResolveMtlsServerConfigError>| match result {
            Err(ResolveMtlsServerConfigError::Config(error)) => error,
            Err(ResolveMtlsServerConfigError::Pki(error)) => panic!("{error}"),
            Ok(ResolvedMtlsServerConfig { .. }) => panic!("expected a config error"),
        };
        let partial = detail_of(resolve(input.clone()).await);
        assert!(partial.detail.starts_with("Custom mTLS requires all three"));
        assert!(
            partial
                .to_string()
                .starts_with("Invalid mTLS configuration: ")
        );

        input.ca_path = write(
            dir.path(),
            "ca.pem",
            &certificate(&ca, &ca, true, OID_SERVER_AUTH),
        );
        input.key_path = Some(String::new());
        assert_eq!(detail_of(resolve(input.clone()).await).cause, None);

        input.key_path = write(dir.path(), "client-key.pem", &client.pem());
        let mismatch = detail_of(resolve(input.clone()).await);
        assert_eq!(
            mismatch.cause.as_deref(),
            Some("--tls-key does not match the public key in --tls-cert.")
        );

        input.key_path = write(dir.path(), "bad-key.pem", "not a key");
        assert_eq!(
            detail_of(resolve(input.clone()).await).cause.as_deref(),
            Some("unsupported key")
        );

        input.key_path = write(dir.path(), "server-key.pem", &server.pem());
        let config = resolve(input.clone()).await.ok().unwrap();
        assert!(!config.is_managed_pki);
        assert_eq!(config.https_options.min_version, "TLSv1.3");
        assert!(config.https_options.request_cert && config.https_options.reject_unauthorized);
        assert_eq!(config.server_fingerprint256.split(':').count(), 32);
        assert_ne!(config.server_fingerprint256, config.ca_fingerprint256);

        input.cert_path = write(dir.path(), "server.pem", "not a certificate");
        assert!(detail_of(resolve(input).await).cause.is_some());
    }

    #[test]
    fn truncated_certificates_are_rejected() {
        let key = Key::new(1);
        let pem = certificate(&key, &key, true, OID_SERVER_AUTH);
        let der = base64_decode(
            &pem.lines()
                .filter(|l| !l.starts_with('-'))
                .collect::<String>(),
        )
        .unwrap();
        assert_eq!(certificate_spki(&der), Some(key.spki()));
        for length in 0..der.len() {
            assert_eq!(certificate_spki(&der[..length]), None);
        }
        let mut trailing = der;
        trailing.push(0);
        assert_eq!(certificate_spki(&trailing), None);
    }

    #[tokio::test]
    async fn without_custom_files_the_local_pki_is_used() {
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let sink = Arc::clone(&seen);
        let ensure: EnsureMaterialsFn = Arc::new(move |dir, host| {
            sink.lock().unwrap().push(host);
            Box::pin(async move {
                Ok(MtlsServerMaterials {
                    ca_cert_pem: "ca".into(),
                    ca_fingerprint256: "CA".into(),
                    server_cert_pem: "cert".into(),
                    server_key_pem: "key".into(),
                    server_fingerprint256: "SERVER".into(),
                    server_expires_at: "2036-01-01T00:00:00Z".into(),
                    sans: vec![],
                    paths: resolve_mtls_paths(&dir),
                })
            })
        });
        for host in [Some("box.local"), Some(""), None] {
            let config = resolve_mtls_server_config(
                &MtlsServerOptionsInput {
                    enabled: true,
                    mtls_dir: "/mtls".into(),
                    host: host.map(str::to_string),
                    ..MtlsServerOptionsInput::default()
                },
                &ensure,
                &public_key_spki,
            )
            .await
            .ok()
            .unwrap();
            assert!(config.is_managed_pki);
            assert_eq!(config.https_options.key, "key");
            assert_eq!(config.ca_fingerprint256, "CA");
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [Some("box.local".to_string()), None, None]
        );
    }

    #[test]
    fn revoked_and_unidentified_peers_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mtls_dir = dir.path().to_string_lossy().into_owned();
        let revoked: Arc<Mutex<Vec<PeerCertificate>>> = Arc::default();
        let sink = Arc::clone(&revoked);
        let server = create_mtls_https_server(
            resolved(&mtls_dir, true),
            Some(Box::new(move |peer| {
                sink.lock().unwrap().push(peer.clone())
            })),
        );
        let peer = PeerCertificate {
            serial_number: Some("0A1B".into()),
            fingerprint256: Some("AA:BB".into()),
        };
        assert!(server.reject_if_revoked(false, Some(&peer)));
        assert!(server.reject_if_revoked(true, None));
        assert!(server.reject_if_revoked(
            true,
            Some(&PeerCertificate {
                fingerprint256: None,
                ..peer.clone()
            })
        ));
        assert!(!server.reject_if_revoked(true, Some(&peer)));

        // The registry is read again each time, so a revocation reaches open connections.
        let registry = resolve_mtls_paths(&mtls_dir).registry_path;
        std::fs::write(
            &registry,
            r#"{"version":1,"clients":[{"id":"1","label":"l","serialNumber":"a1b","fingerprint256":"CC","createdAt":"t","expiresAt":"t","revokedAt":"t"}]}"#,
        )
        .unwrap();
        assert!(server.reject_if_revoked(true, Some(&peer)));
        assert_eq!(*revoked.lock().unwrap(), std::slice::from_ref(&peer));

        std::fs::write(&registry, "unreadable").unwrap();
        assert!(server.reject_if_revoked(true, Some(&peer)), "fails closed");

        // Revocation is for certificates this server's own PKI issued.
        let custom = create_mtls_https_server(resolved(&mtls_dir, false), None);
        assert!(!custom.reject_if_revoked(true, Some(&peer)));
    }

    #[test]
    fn local_cli_fetch_needs_the_local_ca() {
        let dir = tempfile::tempdir().unwrap();
        let mtls_dir = dir.path().to_string_lossy().into_owned();
        let (ca, client) = (Key::new(1), Key::new(3));
        let create = || {
            create_local_cli_mtls_fetch(
                &mtls_dir,
                || (vec![], client.spki(), client.pem()),
                |tbs| ca.sign(tbs),
                1_780_000_000_000,
            )
        };
        assert!(create().unwrap().is_none());
        write(
            dir.path(),
            "ca-cert.pem",
            &certificate(&ca, &ca, true, OID_CLIENT_AUTH),
        );
        write(dir.path(), "ca-key.pem", &ca.pem());
        assert!(create().unwrap().is_some());
    }
}
