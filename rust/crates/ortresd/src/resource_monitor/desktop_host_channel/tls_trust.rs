#![allow(dead_code)]
//! Node's default CA list, as `tls.getCACertificates` and `tls.setDefaultCACertificates` keep it
//! for `makeApplyDesktopShellEnvironmentSnapshot`.

use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use tokio_rustls::rustls::client::WebPkiServerVerifier;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::crypto::{
    CryptoProvider, verify_tls12_signature, verify_tls13_signature,
};
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
};

use super::{CaCertificate, TlsCertificateStore, parse_pem_certificates};
use crate::auth_mtls_pki::x509_certificate::tls_provider;

struct Trust {
    certificates: Vec<CaCertificate>,
    /// `None` trusts no server: an empty list has no verifier.
    verifier: Option<Arc<WebPkiServerVerifier>>,
}

impl Trust {
    fn of(
        certificates: Vec<CaCertificate>,
        provider: &Arc<CryptoProvider>,
    ) -> Result<Self, String> {
        let mut roots = RootCertStore::empty();
        for certificate in &certificates {
            match certificate {
                CaCertificate::Bundled(anchor) => roots.roots.push(anchor.clone()),
                CaCertificate::Pem(pem) => {
                    let der = CertificateDer::from_pem_slice(pem.as_bytes())
                        .map_err(|error| error.to_string())?;
                    roots.add(der).map_err(|error| error.to_string())?;
                }
            }
        }
        let verifier = if roots.is_empty() {
            None
        } else {
            Some(
                WebPkiServerVerifier::builder_with_provider(Arc::new(roots), Arc::clone(provider))
                    .build()
                    .map_err(|error| error.to_string())?,
            )
        };
        Ok(Self {
            certificates,
            verifier,
        })
    }
}

struct Inner {
    provider: Arc<CryptoProvider>,
    extra: Vec<CaCertificate>,
    trust: RwLock<Trust>,
}

/// Clones share one list, and a changed list applies to the next handshake of every client built
/// from [`TlsTrust::client_config`].
#[derive(Clone)]
pub struct TlsTrust(Arc<Inner>);

impl TlsTrust {
    /// `bundled` is the root list compiled into this binary; `extra_file` is the
    /// `NODE_EXTRA_CA_CERTS` this process started with. Like Node, a file that cannot be used
    /// only warns.
    pub fn new(
        bundled: Vec<TrustAnchor<'static>>,
        extra_file: Option<&str>,
    ) -> Result<Self, String> {
        let provider = Arc::new(tls_provider());
        let bundled: Vec<_> = bundled.into_iter().map(CaCertificate::Bundled).collect();
        let with_extra = extra_file.filter(|file| !file.is_empty()).and_then(|file| {
            let read = std::fs::read_to_string(file)
                .map_err(|error| error.to_string())
                .and_then(|bundle| {
                    let extra: Vec<_> = parse_pem_certificates(&bundle)
                        .into_iter()
                        .map(CaCertificate::Pem)
                        .collect();
                    let trust = Trust::of([bundled.clone(), extra.clone()].concat(), &provider)?;
                    Ok((extra, trust))
                });
            read.inspect_err(|error| {
                eprintln!("Ignoring extra certs from `{file}`, load failed: {error}");
            })
            .ok()
        });
        let (extra, trust) = match with_extra {
            Some(loaded) => loaded,
            None => (Vec::new(), Trust::of(bundled, &provider)?),
        };
        Ok(Self(Arc::new(Inner {
            provider,
            extra,
            trust: RwLock::new(trust),
        })))
    }

    /// For `reqwest::ClientBuilder::use_preconfigured_tls`. Offers HTTP/1.1 only, as
    /// `keepOutboundFetchOnHttp1` does.
    pub fn client_config(&self) -> Result<ClientConfig, String> {
        let mut config = ClientConfig::builder_with_provider(Arc::clone(&self.0.provider))
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(self.clone()))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    }
}

impl TlsCertificateStore for TlsTrust {
    fn get_extra_certificates(&self) -> Vec<CaCertificate> {
        self.0.extra.clone()
    }

    fn get_default_certificates(&self) -> Vec<CaCertificate> {
        let trust = self.0.trust.read().unwrap_or_else(PoisonError::into_inner);
        trust.certificates.clone()
    }

    fn set_default_certificates(&self, certificates: &[CaCertificate]) -> Result<(), String> {
        let trust = Trust::of(certificates.to_vec(), &self.0.provider)?;
        *self.0.trust.write().unwrap_or_else(PoisonError::into_inner) = trust;
        Ok(())
    }
}

impl fmt::Debug for TlsTrust {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("TlsTrust").finish_non_exhaustive()
    }
}

/// Every check is rustls's own; only the root list is looked up per handshake.
impl ServerCertVerifier for TlsTrust {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let verifier = {
            let trust = self.0.trust.read().unwrap_or_else(PoisonError::into_inner);
            trust.verifier.clone()
        };
        verifier
            .ok_or(Error::InvalidCertificate(CertificateError::UnknownIssuer))?
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.0.provider.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.0.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0
            .provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;

    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::pki_types::PrivateKeyDer;
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    use super::super::make_apply_desktop_shell_environment_snapshot;
    use super::super::record_desktop_host_sample_health::DesktopShellEnvironmentSnapshot;
    use super::*;
    use crate::auth_mtls_pki::sign_x509_certificate::{
        SignX509CertificateInput, generate_ec_key_pair,
    };
    use crate::auth_mtls_pki::x509_certificate::{PrivateKey, sign_with_key};

    const EXTRA_CERTS: &str = "NODE_EXTRA_CA_CERTS";

    struct Authority {
        name: &'static str,
        spki: Vec<u8>,
        key: String,
        pem: String,
    }

    impl Authority {
        fn new(name: &'static str) -> Self {
            let (_, spki, key) = generate_ec_key_pair().unwrap();
            let pem = sign(name, &spki, name, &spki, &key, true);
            Self {
                name,
                spki,
                key,
                pem,
            }
        }

        fn certificate(&self) -> CaCertificate {
            // The store keeps a bundle's certificates without the line end after them.
            CaCertificate::Pem(self.pem.trim().to_string())
        }

        fn anchor(&self) -> TrustAnchor<'static> {
            let mut roots = RootCertStore::empty();
            let der = CertificateDer::from_pem_slice(self.pem.as_bytes()).unwrap();
            roots.add(der).unwrap();
            roots.roots.remove(0)
        }

        /// A server for `localhost` this authority vouches for.
        fn server(&self) -> TlsAcceptor {
            let (_, spki, key) = generate_ec_key_pair().unwrap();
            let pem = sign("localhost", &spki, self.name, &self.spki, &self.key, false);
            let config = ServerConfig::builder_with_provider(Arc::new(tls_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()],
                    PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
                )
                .unwrap();
            TlsAcceptor::from(Arc::new(config))
        }
    }

    fn sign(
        subject: &str,
        subject_spki: &[u8],
        issuer: &str,
        issuer_spki: &[u8],
        issuer_key: &str,
        is_ca: bool,
    ) -> String {
        sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: subject,
                issuer_common_name: issuer,
                subject_spki_der: subject_spki,
                issuer_public_key_spki_der: issuer_spki,
                not_before: "2026-01-01T00:00:00Z".parse().unwrap(),
                not_after: "2126-01-01T00:00:00Z".parse().unwrap(),
                is_ca,
                extended_key_usages: None,
                sans: (!is_ca).then_some(&["localhost"]),
            },
            &PrivateKey::from_pem(issuer_key).ok().unwrap(),
        )
        .unwrap()
        .pem
    }

    /// Whether a client built once from the store accepts `server` now.
    async fn accepts(client: &TlsConnector, server: &TlsAcceptor) -> bool {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let name = ServerName::try_from("localhost").unwrap();
        let (connected, _) = tokio::join!(client.connect(name, ours), server.accept(theirs));
        connected.is_ok()
    }

    fn snapshot(file: Option<&str>) -> DesktopShellEnvironmentSnapshot {
        DesktopShellEnvironmentSnapshot {
            version: 1,
            discovered: true,
            platform: "darwin".to_string(),
            environment: [(EXTRA_CERTS.to_string(), file.map(str::to_string))]
                .into_iter()
                .collect(),
        }
    }

    // TS: "updates live TLS trust when shell certificates arrive after startup"
    #[tokio::test]
    async fn a_shell_snapshot_changes_the_trust_of_a_client_already_built() {
        let [baseline, extra, replacement] =
            ["baseline", "extra", "replacement"].map(Authority::new);
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("extra-ca.pem");
        let path = file.to_str().unwrap();
        let bundled = CaCertificate::Bundled(baseline.anchor());
        let tls = TlsTrust::new(vec![baseline.anchor()], None).unwrap();
        let client = TlsConnector::from(Arc::new(tls.client_config().unwrap()));
        let servers = [baseline.server(), extra.server(), replacement.server()];
        let trusted = async || {
            let mut trusted = Vec::new();
            for server in &servers {
                trusted.push(accepts(&client, server).await);
            }
            trusted
        };
        let mut environment = HashMap::new();
        let mut apply = make_apply_desktop_shell_environment_snapshot(
            "darwin".to_string(),
            Box::new(tls.clone()),
        );
        assert_eq!(trusted().await, [true, false, false]);

        std::fs::write(&file, format!("{}\n{}", extra.pem, replacement.pem)).unwrap();
        apply(&mut environment, &snapshot(Some(path)));
        assert_eq!(trusted().await, [true, true, true]);
        assert_eq!(
            tls.get_default_certificates(),
            [
                bundled.clone(),
                extra.certificate(),
                replacement.certificate()
            ]
        );

        std::fs::write(&file, &replacement.pem).unwrap();
        apply(&mut environment, &snapshot(Some(path)));
        assert_eq!(trusted().await, [true, false, true]);

        let invalid = "-----BEGIN CERTIFICATE-----\ninvalid\n-----END CERTIFICATE-----";
        std::fs::write(&file, invalid).unwrap();
        apply(&mut environment, &snapshot(Some(path)));
        assert_eq!(trusted().await, [true, false, true]);

        apply(&mut environment, &snapshot(None));
        assert_eq!(trusted().await, [true, false, false]);
        assert_eq!(tls.get_default_certificates(), [bundled]);

        tls.set_default_certificates(&[]).unwrap();
        assert_eq!(trusted().await, [false, false, false]);
    }

    // TS: "preserves system and bundled roots when the first snapshot withdraws overlapping extras"
    #[tokio::test]
    async fn withdrawing_the_startup_extras_keeps_an_overlapping_bundled_root() {
        let [bundled, extra] = ["bundled", "extra"].map(Authority::new);
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("startup-extra-ca.pem");
        std::fs::write(&file, format!("{}\n{}", bundled.pem, extra.pem)).unwrap();
        let tls = TlsTrust::new(vec![bundled.anchor()], file.to_str()).unwrap();
        assert_eq!(
            tls.get_extra_certificates(),
            [bundled.certificate(), extra.certificate()]
        );
        let client = TlsConnector::from(Arc::new(tls.client_config().unwrap()));
        assert!(accepts(&client, &extra.server()).await);

        make_apply_desktop_shell_environment_snapshot("darwin".to_string(), Box::new(tls.clone()))(
            &mut HashMap::new(),
            &snapshot(None),
        );
        assert_eq!(
            tls.get_default_certificates(),
            [CaCertificate::Bundled(bundled.anchor())]
        );
        assert!(accepts(&client, &bundled.server()).await);
        assert!(!accepts(&client, &extra.server()).await);
    }

    #[test]
    fn an_unusable_startup_file_leaves_the_bundled_roots() {
        let bundled = Authority::new("bundled").anchor();
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.pem");
        let tls = TlsTrust::new(vec![bundled.clone()], missing.to_str()).unwrap();
        assert!(tls.get_extra_certificates().is_empty());
        assert_eq!(
            tls.get_default_certificates(),
            [CaCertificate::Bundled(bundled)]
        );
    }
}
