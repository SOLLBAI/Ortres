#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsPki.ts`, `tryReadReusableServerCert`, `ensureMtlsDirectories`
//! and `ensureLocalMtlsPki`.

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;

use super::issue_mtls_client_certificate::{EnsureMaterialsFn, GenerateKeyPairFn, format_iso};
use super::sign_x509_certificate::{
    NetworkInterfaceEntry, SignX509CertificateInput, canonical_san_key,
    collect_default_server_sans, generate_ec_key_pair, parse_certificate_sans,
    write_file_with_mode, write_secret_file,
};
use super::x509_certificate::{PrivateKey, X509Certificate, sign_with_key};
use super::{
    DEFAULT_CA_TTL_DAYS, DEFAULT_SERVER_TTL_DAYS, MtlsPaths, MtlsPkiError, MtlsServerMaterials,
    OID_SERVER_AUTH, SERVER_RENEWAL_LEAD_MS, resolve_mtls_paths,
};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnsureLocalMtlsPkiInput<'a> {
    pub mtls_dir: &'a str,
    pub environment_id: Option<&'a str>,
    pub extra_sans: &'a [&'a str],
    pub force_regenerate: bool,
}

/// What `ensure_local_mtls_pki` reads from this machine.
#[derive(Clone)]
pub struct EnsureLocalMtlsPkiHost {
    pub generate_key_pair: GenerateKeyPairFn,
    pub now: Arc<dyn Fn() -> jiff::Timestamp + Send + Sync>,
    pub hostname: Arc<dyn Fn() -> String + Send + Sync>,
    pub network_interfaces: Arc<dyn Fn() -> Vec<NetworkInterfaceEntry> + Send + Sync>,
}

impl EnsureLocalMtlsPkiHost {
    pub fn live() -> Self {
        Self {
            generate_key_pair: Arc::new(generate_ec_key_pair),
            now: Arc::new(jiff::Timestamp::now),
            hostname: Arc::new(ortres_shared::host_process::hostname),
            network_interfaces: Arc::new(|| {
                ortres_shared::host_process::interface_addresses()
                    .into_iter()
                    .filter_map(|address| {
                        let internal = address.parse::<Ipv4Addr>().ok()?.is_loopback();
                        Some(NetworkInterfaceEntry {
                            address,
                            family: "IPv4".to_string(),
                            internal,
                        })
                    })
                    .collect()
            }),
        }
    }
}

struct ReusableServerCert {
    cert_pem: String,
    key_pem: String,
    x509: X509Certificate,
}

fn try_read_reusable_server_cert(
    paths: &MtlsPaths,
    ca_x509: &X509Certificate,
    desired_sans: &[String],
    now_ms: i64,
) -> Option<ReusableServerCert> {
    let cert_pem = std::fs::read_to_string(&paths.server_cert_path).ok()?;
    let key_pem = std::fs::read_to_string(&paths.server_key_path).ok()?;
    let x509 = X509Certificate::from_pem(&cert_pem).ok()?;
    let existing_sans: HashSet<String> = parse_certificate_sans(x509.subject_alt_name().as_deref())
        .iter()
        .map(|san| canonical_san_key(san))
        .collect();
    let covers_sans = desired_sans
        .iter()
        .all(|san| existing_sans.contains(&canonical_san_key(san)));
    let remaining_ms = x509.valid_to()?.as_millisecond() - now_ms;
    (x509.verify(&ca_x509.public_key_spki)
        && covers_sans
        && remaining_ms > SERVER_RENEWAL_LEAD_MS as i64)
        .then_some(ReusableServerCert {
            cert_pem,
            key_pem,
            x509,
        })
}

fn ensure_mtls_directories(paths: &MtlsPaths) -> Result<(), MtlsPkiError> {
    for directory in [&paths.dir, &paths.clients_dir] {
        std::fs::create_dir_all(directory).map_err(|cause| {
            failure(
                "init-dirs",
                format!("Could not create mTLS directory {}.", paths.dir),
                cause.to_string(),
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

fn failure(operation: &str, detail: String, cause: String) -> MtlsPkiError {
    MtlsPkiError {
        operation: operation.to_string(),
        detail,
        cause: Some(serde_json::json!({ "message": cause })),
    }
}

/// Where TS throws outside its typed error: the CA on disk is unreadable, or signing fails.
pub(super) fn defect(cause: String) -> MtlsPkiError {
    MtlsPkiError {
        operation: "ensureLocalMtlsPki".to_string(),
        detail: cause,
        cause: None,
    }
}

fn at(ms: i64) -> Result<jiff::Timestamp, MtlsPkiError> {
    jiff::Timestamp::from_millisecond(ms).map_err(|error| defect(error.to_string()))
}

/// Ensure a local CA and server certificate exist under `mtls_dir`, rotating the server cert if it
/// is near expiry, not signed by the current CA, or missing any requested SANs.
pub fn ensure_local_mtls_pki(
    host: &EnsureLocalMtlsPkiHost,
    input: &EnsureLocalMtlsPkiInput<'_>,
) -> Result<MtlsServerMaterials, MtlsPkiError> {
    let paths = resolve_mtls_paths(input.mtls_dir);
    ensure_mtls_directories(&paths)?;

    let now_ms = (host.now)().as_millisecond();
    // Backdate notBefore by 5 minutes to tolerate minor LAN clock skew.
    let not_before = at(now_ms - 5 * 60 * 1000)?;
    let env_tag: String = match input.environment_id {
        Some(id) if !id.is_empty() => id.chars().take(8).collect(),
        _ => "local".to_string(),
    };
    let ca_common_name = format!("Ortres Local CA ({env_tag})");

    let has_existing_ca = !input.force_regenerate
        && Path::new(&paths.ca_cert_path).exists()
        && Path::new(&paths.ca_key_path).exists();
    let (ca_cert_pem, ca_x509, ca_private_key) = if has_existing_ca {
        let read =
            |path: &str| std::fs::read_to_string(path).map_err(|error| defect(error.to_string()));
        let cert_pem = read(&paths.ca_cert_path)?;
        let key_pem = read(&paths.ca_key_path)?;
        let x509 = X509Certificate::from_pem(&cert_pem).map_err(defect)?;
        let key = PrivateKey::from_pem(&key_pem).map_err(defect)?;
        (cert_pem, x509, key)
    } else {
        let (_, spki, key_pem) = (host.generate_key_pair)().map_err(defect)?;
        let key = PrivateKey::from_pem(&key_pem).map_err(defect)?;
        let signed = sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: &ca_common_name,
                issuer_common_name: &ca_common_name,
                subject_spki_der: &spki,
                issuer_public_key_spki_der: &spki,
                not_before,
                not_after: at(now_ms + (DEFAULT_CA_TTL_DAYS * DAY_MS) as i64)?,
                is_ca: true,
                extended_key_usages: None,
                sans: None,
            },
            &key,
        )
        .map_err(defect)?;
        write_file_with_mode(&paths.ca_cert_path, &signed.pem, 0o644).map_err(|cause| {
            failure(
                "write-ca-cert",
                format!("Could not write {}.", paths.ca_cert_path),
                cause,
            )
        })?;
        write_secret_file(&paths.ca_key_path, &key_pem).map_err(|cause| {
            failure(
                "write-ca-key",
                format!("Could not write {}.", paths.ca_key_path),
                cause,
            )
        })?;
        let x509 = X509Certificate::from_pem(&signed.pem).map_err(defect)?;
        (signed.pem, x509, key)
    };

    let desired_sans = collect_default_server_sans(
        Some(input.extra_sans),
        &(host.hostname)(),
        &(host.network_interfaces)(),
    )?;
    let reusable = if input.force_regenerate {
        None
    } else {
        try_read_reusable_server_cert(&paths, &ca_x509, &desired_sans, now_ms)
    };
    let server = match reusable {
        Some(server) => server,
        None => {
            let (_, spki, key_pem) = (host.generate_key_pair)().map_err(defect)?;
            let sans: Vec<&str> = desired_sans.iter().map(String::as_str).collect();
            let signed = sign_with_key(
                &SignX509CertificateInput {
                    subject_common_name: "Ortres Local Server",
                    issuer_common_name: &ca_x509.subject_common_name().unwrap_or(ca_common_name),
                    subject_spki_der: &spki,
                    issuer_public_key_spki_der: &ca_x509.public_key_spki,
                    not_before,
                    not_after: at(now_ms + (DEFAULT_SERVER_TTL_DAYS * DAY_MS) as i64)?,
                    is_ca: false,
                    extended_key_usages: Some(&[OID_SERVER_AUTH]),
                    sans: Some(&sans),
                },
                &ca_private_key,
            )
            .map_err(defect)?;
            write_file_with_mode(&paths.server_cert_path, &signed.pem, 0o644).map_err(|cause| {
                failure(
                    "write-server-cert",
                    format!("Could not write {}.", paths.server_cert_path),
                    cause,
                )
            })?;
            write_secret_file(&paths.server_key_path, &key_pem).map_err(|cause| {
                failure(
                    "write-server-key",
                    format!("Could not write {}.", paths.server_key_path),
                    cause,
                )
            })?;
            ReusableServerCert {
                x509: X509Certificate::from_pem(&signed.pem).map_err(defect)?,
                cert_pem: signed.pem,
                key_pem,
            }
        }
    };

    let expires_at = server
        .x509
        .valid_to()
        .ok_or_else(|| defect("The server certificate has no expiry date.".to_string()))?;
    Ok(MtlsServerMaterials {
        ca_cert_pem,
        ca_fingerprint256: ca_x509.fingerprint256,
        server_cert_pem: server.cert_pem,
        server_key_pem: server.key_pem,
        server_expires_at: format_iso(expires_at),
        sans: parse_certificate_sans(server.x509.subject_alt_name().as_deref()),
        server_fingerprint256: server.x509.fingerprint256,
        paths,
    })
}

/// `ensureLocalMtlsPki({ mtlsDir, extraSans: [host] })`, as `resolveMtlsServerConfig` calls it.
pub fn ensure_for_server(host: EnsureLocalMtlsPkiHost) -> EnsureMaterialsFn {
    Arc::new(move |mtls_dir, extra_san| {
        let extra_sans: Vec<&str> = extra_san.as_deref().into_iter().collect();
        let result = ensure_local_mtls_pki(
            &host,
            &EnsureLocalMtlsPkiInput {
                mtls_dir: &mtls_dir,
                extra_sans: &extra_sans,
                ..EnsureLocalMtlsPkiInput::default()
            },
        );
        Box::pin(std::future::ready(result))
    })
}

/// `ensureLocalMtlsPki({ mtlsDir, environmentId })`, as `issueMtlsClientCertificate` calls it.
pub fn ensure_for_client(host: EnsureLocalMtlsPkiHost) -> EnsureMaterialsFn {
    Arc::new(move |mtls_dir, environment_id| {
        let result = ensure_local_mtls_pki(
            &host,
            &EnsureLocalMtlsPkiInput {
                mtls_dir: &mtls_dir,
                environment_id: environment_id.as_deref(),
                ..EnsureLocalMtlsPkiInput::default()
            },
        );
        Box::pin(std::future::ready(result))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::super::issue_mtls_client_certificate::{
        IssueClientInput, IssueDeps, is_mtls_client_revoked, issue_mtls_client_certificate,
        list_mtls_client_certificates, revoke_mtls_client_certificate,
    };
    use super::*;

    fn host() -> EnsureLocalMtlsPkiHost {
        EnsureLocalMtlsPkiHost {
            hostname: Arc::new(|| "test-host".to_string()),
            network_interfaces: Arc::new(Vec::new),
            ..EnsureLocalMtlsPkiHost::live()
        }
    }

    // TS: "generates a valid CA, server cert with SANs, and client certs, and enforces revocation"
    #[tokio::test]
    async fn generates_a_valid_ca_server_cert_and_client_certs_and_enforces_revocation() {
        let directory = tempfile::tempdir().unwrap();
        let mtls_dir = directory.path().to_string_lossy().into_owned();
        let ensure = |environment_id, extra_sans: &[&str]| {
            ensure_local_mtls_pki(
                &host(),
                &EnsureLocalMtlsPkiInput {
                    mtls_dir: &mtls_dir,
                    environment_id,
                    extra_sans,
                    force_regenerate: false,
                },
            )
            .unwrap()
        };
        let first = ensure(
            Some("env-local-test-1234"),
            &["workstation.local", "10.0.0.42"],
        );
        let ca = X509Certificate::from_pem(&first.ca_cert_pem).unwrap();
        let server = X509Certificate::from_pem(&first.server_cert_pem).unwrap();
        assert!(ca.ca());
        assert_eq!(
            ca.subject_common_name().as_deref(),
            Some("Ortres Local CA (env-loca)")
        );
        assert!(!server.ca());
        assert!(server.verify(&ca.public_key_spki));
        for san in ["localhost", "127.0.0.1", "workstation.local", "10.0.0.42"] {
            assert!(first.sans.iter().any(|found| found == san), "{san}");
        }

        // Second call reuses the exact same CA and server certificate.
        let second = ensure(None, &["workstation.local"]);
        assert_eq!(second.ca_fingerprint256, first.ca_fingerprint256);
        assert_eq!(second.server_fingerprint256, first.server_fingerprint256);

        // Requesting a new SAN rotates the server cert under the same CA.
        let rotated = ensure(None, &["192.168.1.55"]);
        assert_eq!(rotated.ca_fingerprint256, first.ca_fingerprint256);
        assert_ne!(rotated.server_fingerprint256, first.server_fingerprint256);
        assert!(rotated.sans.iter().any(|san| san == "192.168.1.55"));
        assert!(
            X509Certificate::from_pem(&rotated.server_cert_pem)
                .unwrap()
                .verify(&ca.public_key_spki)
        );

        // Issue and revoke a client certificate.
        let bundle = issue_mtls_client_certificate(
            &IssueDeps {
                ensure_materials: ensure_for_client(host()),
                ..IssueDeps::live()
            },
            &IssueClientInput {
                mtls_dir: &mtls_dir,
                label: "my-laptop",
                ttl_ms: None,
                out_dir: None,
                environment_id: None,
            },
        )
        .await
        .unwrap();
        let client = X509Certificate::from_pem(&bundle.cert_pem).unwrap();
        assert!(!client.ca());
        assert!(client.verify(&ca.public_key_spki));
        assert_eq!(list_mtls_client_certificates(&mtls_dir).unwrap().len(), 1);
        let is_revoked = || {
            is_mtls_client_revoked(
                &mtls_dir,
                Some(&bundle.record.serial_number),
                Some(&bundle.record.fingerprint256),
            )
        };
        assert!(!is_revoked());
        let revoked = revoke_mtls_client_certificate(
            &mtls_dir,
            &bundle.record.id,
            "2026-03-01T00:00:00.000Z",
        )
        .unwrap()
        .unwrap();
        assert_eq!(revoked.id, bundle.record.id);
        assert!(revoked.revoked_at.is_some());
        assert!(is_revoked());
    }

    // TS: the SAN part of "rejects partial custom TLS flag sets, mismatched cert/key pairs, and
    // invalid SANs"
    #[test]
    fn an_invalid_san_is_a_pki_error() {
        let directory = tempfile::tempdir().unwrap();
        let error = ensure_local_mtls_pki(
            &host(),
            &EnsureLocalMtlsPkiInput {
                mtls_dir: &directory.path().to_string_lossy(),
                extra_sans: &["bad host\nname"],
                ..EnsureLocalMtlsPkiInput::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.operation, "validate-san");
    }

    #[test]
    fn a_server_cert_near_expiry_or_from_another_ca_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let mtls_dir = directory.path().to_string_lossy().into_owned();
        let ensure = |now: &str, force_regenerate| {
            let now: jiff::Timestamp = now.parse().unwrap();
            ensure_local_mtls_pki(
                &EnsureLocalMtlsPkiHost {
                    now: Arc::new(move || now),
                    ..host()
                },
                &EnsureLocalMtlsPkiInput {
                    mtls_dir: &mtls_dir,
                    force_regenerate,
                    ..EnsureLocalMtlsPkiInput::default()
                },
            )
            .unwrap()
        };
        let first = ensure("2026-01-01T00:00:00Z", false);
        assert_eq!(first.server_expires_at, "2027-01-01T00:00:00.000Z");
        let early = ensure("2026-12-01T00:00:00Z", false);
        assert_eq!(early.server_fingerprint256, first.server_fingerprint256);
        let renewed = ensure("2026-12-03T00:00:00Z", false);
        assert_eq!(renewed.ca_fingerprint256, first.ca_fingerprint256);
        assert_ne!(renewed.server_fingerprint256, first.server_fingerprint256);

        // A server certificate the CA on disk did not sign is not reused.
        std::fs::remove_file(&first.paths.ca_key_path).unwrap();
        let other_ca = ensure("2026-12-03T00:00:00Z", false);
        assert_ne!(other_ca.ca_fingerprint256, first.ca_fingerprint256);
        assert_ne!(
            other_ca.server_fingerprint256,
            renewed.server_fingerprint256
        );
        let forced = ensure("2026-12-03T00:00:00Z", true);
        assert_ne!(forced.ca_fingerprint256, other_ca.ca_fingerprint256);

        std::fs::write(&first.paths.ca_key_path, "damaged").unwrap();
        let error = ensure_local_mtls_pki(
            &host(),
            &EnsureLocalMtlsPkiInput {
                mtls_dir: &mtls_dir,
                ..EnsureLocalMtlsPkiInput::default()
            },
        )
        .unwrap_err();
        assert!(!error.to_string().contains("damaged"));
    }
}
