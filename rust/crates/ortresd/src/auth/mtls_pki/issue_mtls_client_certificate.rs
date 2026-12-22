#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsPki.ts` lines 694–950 (part 3 of 5).
//!
//! Declarations: `issueMtlsClientCertificate`, `listMtlsClientCertificates`,
//! `revokeMtlsClientCertificate`, `isMtlsClientRevoked`,
//! `issueEphemeralLocalCliClientCert`.

use std::pin::Pin;
use std::sync::Arc;

use super::ensure_local_mtls_pki::{EnsureLocalMtlsPkiHost, defect, ensure_for_client};
use super::sign_x509_certificate::{
    SignX509CertificateInput, generate_ec_key_pair, js_trim, read_registry_sync,
    write_file_with_mode, write_secret_file,
};
use super::x509_certificate::{PrivateKey, X509Certificate, sign_with_key};
use super::{
    DEFAULT_CLIENT_TTL_DAYS, IssuedMtlsClientBundle, MtlsClientRecord, MtlsPkiError,
    MtlsRegistryFile, OID_CLIENT_AUTH, encode_registry_json, normalize_cert_fingerprint,
    normalize_cert_serial, resolve_mtls_paths,
};

/// `DateTime.formatIso`: always three fraction digits.
pub(super) fn format_iso(timestamp: jiff::Timestamp) -> String {
    format!("{timestamp:.3}")
}

/// `issueMtlsClientCertificate` input (lines 695–701).
pub struct IssueClientInput<'a> {
    pub mtls_dir: &'a str,
    pub label: &'a str,
    pub ttl_ms: Option<i64>,
    pub out_dir: Option<&'a str>,
    pub environment_id: Option<&'a str>,
}

/// Material-ensure slice.
pub type EnsureMaterialsFn = Arc<
    dyn Fn(
            String,
            Option<String>,
        ) -> Pin<
            Box<
                dyn std::future::Future<Output = Result<super::MtlsServerMaterials, MtlsPkiError>>
                    + Send,
            >,
        > + Send
        + Sync,
>;

/// Key-pair generation slice.
pub type GenerateKeyPairFn =
    Arc<dyn Fn() -> Result<(Vec<u8>, Vec<u8>, String), String> + Send + Sync>;

/// Dependencies for issuing: material ensure, EC generation, clock, randomness.
pub struct IssueDeps {
    pub ensure_materials: EnsureMaterialsFn,
    pub generate_key_pair: GenerateKeyPairFn,
    pub now: Arc<dyn Fn() -> jiff::Timestamp + Send + Sync>,
    pub random_hex6: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
}

impl IssueDeps {
    pub fn live() -> Self {
        Self {
            ensure_materials: ensure_for_client(EnsureLocalMtlsPkiHost::live()),
            generate_key_pair: Arc::new(generate_ec_key_pair),
            now: Arc::new(jiff::Timestamp::now),
            random_hex6: Arc::new(|| {
                let mut bytes = [0u8; 6];
                getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
                Ok(hex::encode(bytes))
            }),
        }
    }
}

/// `issueMtlsClientCertificate` (lines 694–820).
pub async fn issue_mtls_client_certificate(
    deps: &IssueDeps,
    input: &IssueClientInput<'_>,
) -> Result<IssuedMtlsClientBundle, MtlsPkiError> {
    let materials = (deps.ensure_materials)(
        input.mtls_dir.to_string(),
        input.environment_id.map(str::to_string),
    )
    .await?;
    let paths = &materials.paths;
    let ca_x509 = X509Certificate::from_pem(&materials.ca_cert_pem).map_err(defect)?;
    let ca_private_key = std::fs::read_to_string(&paths.ca_key_path)
        .map_err(|error| error.to_string())
        .and_then(|pem| PrivateKey::from_pem(&pem))
        .map_err(defect)?;
    let now_dt = (deps.now)();
    let now_ms = now_dt.as_millisecond();
    let not_before = jiff::Timestamp::from_millisecond(now_ms - 5 * 60 * 1000).unwrap_or(now_dt);
    let ttl_ms = input
        .ttl_ms
        .unwrap_or((DEFAULT_CLIENT_TTL_DAYS * 24 * 60 * 60 * 1000) as i64);
    let not_after_dt = jiff::Timestamp::from_millisecond(now_ms + ttl_ms).unwrap_or(now_dt);
    let client_id = format!("mtls-{}", (deps.random_hex6)().map_err(defect)?);
    let label = {
        let trimmed = js_trim(input.label);
        if trimmed.is_empty() {
            client_id.clone()
        } else {
            trimmed.to_string()
        }
    };
    let (_, client_public_spki, client_private_pem) = (deps.generate_key_pair)().map_err(defect)?;
    let signed_client = sign_with_key(
        &SignX509CertificateInput {
            subject_common_name: &label,
            issuer_common_name: &issuer_common_name(&ca_x509),
            subject_spki_der: &client_public_spki,
            issuer_public_key_spki_der: &ca_x509.public_key_spki,
            not_before,
            not_after: not_after_dt,
            is_ca: false,
            extended_key_usages: Some(&[OID_CLIENT_AUTH]),
            sans: None,
        },
        &ca_private_key,
    )
    .map_err(defect)?;

    let record = MtlsClientRecord {
        id: client_id.clone(),
        label: label.clone(),
        serial_number: signed_client.serial_number.clone(),
        fingerprint256: signed_client.fingerprint256.clone(),
        created_at: format_iso(now_dt),
        expires_at: format_iso(not_after_dt),
        revoked_at: None,
    };

    let target_dir = input
        .out_dir
        .map(resolve_path)
        .unwrap_or_else(|| paths.clients_dir.clone());
    std::fs::create_dir_all(&target_dir).map_err(|error| MtlsPkiError {
        operation: "create-client-out-dir".to_string(),
        detail: format!("Could not create directory {target_dir}."),
        cause: Some(serde_json::json!({ "message": error.to_string() })),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target_dir, std::fs::Permissions::from_mode(0o700));
    }

    let cert_path = join_path(&target_dir, &format!("{client_id}.cert.pem"));
    let key_path = join_path(&target_dir, &format!("{client_id}.key.pem"));
    let ca_cert_path = if input.out_dir.is_some() {
        join_path(&target_dir, "ca-cert.pem")
    } else {
        paths.ca_cert_path.clone()
    };

    write_file_with_mode(&cert_path, &signed_client.pem, 0o644).map_err(|cause| MtlsPkiError {
        operation: "write-client-cert".to_string(),
        detail: format!("Could not write {cert_path}."),
        cause: Some(serde_json::json!({ "message": cause })),
    })?;
    write_secret_file(&key_path, &client_private_pem).map_err(|cause| MtlsPkiError {
        operation: "write-client-key".to_string(),
        detail: format!("Could not write {key_path}."),
        cause: Some(serde_json::json!({ "message": cause })),
    })?;
    if input.out_dir.is_some() {
        write_file_with_mode(&ca_cert_path, &materials.ca_cert_pem, 0o644).map_err(|cause| {
            MtlsPkiError {
                operation: "copy-ca-cert".to_string(),
                detail: format!("Could not write {ca_cert_path}."),
                cause: Some(serde_json::json!({ "message": cause })),
            }
        })?;
    }

    let updated = read_registry_sync(&paths.registry_path).map(|mut registry| {
        registry.clients.push(record.clone());
        registry
    });
    write_registry(&paths.registry_path, updated).map_err(|cause| MtlsPkiError {
        operation: "write-registry".to_string(),
        detail: format!("Could not update {}.", paths.registry_path),
        cause: Some(serde_json::json!({ "message": cause })),
    })?;

    Ok(IssuedMtlsClientBundle {
        record,
        cert_pem: signed_client.pem,
        key_pem: client_private_pem,
        ca_cert_pem: materials.ca_cert_pem.clone(),
        cert_path,
        key_path,
        ca_cert_path,
    })
}

fn join_path(directory: &str, child: &str) -> String {
    std::path::Path::new(directory)
        .join(child)
        .to_string_lossy()
        .into_owned()
}

fn resolve_path(path: &str) -> String {
    let candidate = std::path::Path::new(path);
    if candidate.is_absolute() {
        candidate.to_string_lossy().into_owned()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join(candidate)
            .to_string_lossy()
            .into_owned()
    }
}

fn write_registry(
    registry_path: &str,
    registry: Result<MtlsRegistryFile, String>,
) -> Result<(), String> {
    let encoded = encode_registry_json(&registry?).map_err(|error| error.to_string())?;
    write_secret_file(registry_path, &format!("{encoded}\n"))
}

fn issuer_common_name(ca_x509: &X509Certificate) -> String {
    ca_x509
        .subject_common_name()
        .unwrap_or_else(|| "Ortres Local CA".to_string())
}

/// `listMtlsClientCertificates` (lines 822–825).
pub fn list_mtls_client_certificates(mtls_dir: &str) -> Result<Vec<MtlsClientRecord>, String> {
    let paths = resolve_mtls_paths(mtls_dir);
    read_registry_sync(&paths.registry_path).map(|registry| registry.clients)
}

/// `revokeMtlsClientCertificate` (lines 831–876).
pub fn revoke_mtls_client_certificate(
    mtls_dir: &str,
    identifier: &str,
    now_iso: &str,
) -> Result<Option<MtlsClientRecord>, MtlsPkiError> {
    let paths = resolve_mtls_paths(mtls_dir);
    let failed = |cause: String| MtlsPkiError {
        operation: "revoke-client".to_string(),
        detail: format!("Could not update {}.", paths.registry_path),
        cause: Some(serde_json::json!({ "message": cause })),
    };
    let registry = read_registry_sync(&paths.registry_path).map_err(failed)?;
    let needle = js_trim(identifier);
    let needle_serial = normalize_cert_serial(needle);
    let needle_fingerprint = normalize_cert_fingerprint(needle);

    let mut revoked_record: Option<MtlsClientRecord> = None;
    let mut updated_clients: Vec<MtlsClientRecord> = Vec::new();
    for client in &registry.clients {
        if client.revoked_at.is_none() && revoked_record.is_none() {
            let matches = client.id == needle
                || (!needle_serial.is_empty()
                    && normalize_cert_serial(&client.serial_number) == needle_serial)
                || (!needle_fingerprint.is_empty()
                    && normalize_cert_fingerprint(&client.fingerprint256) == needle_fingerprint);
            if matches {
                let mut revoked = client.clone();
                revoked.revoked_at = Some(now_iso.to_string());
                revoked_record = Some(revoked.clone());
                updated_clients.push(revoked);
                continue;
            }
        }
        updated_clients.push(client.clone());
    }
    let Some(revoked_record) = revoked_record else {
        return Ok(None);
    };
    let updated = MtlsRegistryFile {
        version: 1,
        clients: updated_clients,
    };
    write_registry(&paths.registry_path, Ok(updated)).map_err(failed)?;
    Ok(Some(revoked_record))
}

/// `isMtlsClientRevoked` (lines 883–911).
pub fn is_mtls_client_revoked(
    mtls_dir: &str,
    peer_serial: Option<&str>,
    peer_fingerprint: Option<&str>,
) -> bool {
    let paths = resolve_mtls_paths(mtls_dir);
    // Fail closed if an existing revocation registry cannot be read or parsed.
    let Ok(registry) = read_registry_sync(&paths.registry_path) else {
        return true;
    };
    let peer_serial_normalized = peer_serial.map(normalize_cert_serial).unwrap_or_default();
    let peer_fingerprint_normalized = peer_fingerprint
        .map(normalize_cert_fingerprint)
        .unwrap_or_default();
    registry.clients.iter().any(|client| {
        if client.revoked_at.is_none() {
            return false;
        }
        (!peer_serial_normalized.is_empty()
            && normalize_cert_serial(&client.serial_number) == peer_serial_normalized)
            || (!peer_fingerprint_normalized.is_empty()
                && normalize_cert_fingerprint(&client.fingerprint256)
                    == peer_fingerprint_normalized)
    })
}

/// `issueEphemeralLocalCliClientCert` (lines 917–950): in-memory CLI cert, no disk writes.
/// `None` when this machine has no local CA; an unusable one is an error.
pub fn issue_ephemeral_local_cli_client_cert(
    mtls_dir: &str,
    generate: &GenerateKeyPairFn,
    now: jiff::Timestamp,
) -> Result<Option<EphemeralCliCert>, String> {
    let paths = resolve_mtls_paths(mtls_dir);
    if !std::path::Path::new(&paths.ca_cert_path).exists()
        || !std::path::Path::new(&paths.ca_key_path).exists()
    {
        return Ok(None);
    }
    let read = |path: &str| std::fs::read_to_string(path).map_err(|error| error.to_string());
    let ca_cert_pem = read(&paths.ca_cert_path)?;
    let ca_key_pem = read(&paths.ca_key_path)?;
    let ca_x509 = X509Certificate::from_pem(&ca_cert_pem)?;
    let ca_private_key = PrivateKey::from_pem(&ca_key_pem)?;
    let (_, client_public_spki, client_private_pem) = generate()?;
    let at = |offset_ms: i64| {
        jiff::Timestamp::from_millisecond(now.as_millisecond() + offset_ms)
            .map_err(|error| error.to_string())
    };
    let signed = sign_with_key(
        &SignX509CertificateInput {
            subject_common_name: "Ortres Local CLI",
            issuer_common_name: &issuer_common_name(&ca_x509),
            subject_spki_der: &client_public_spki,
            issuer_public_key_spki_der: &ca_x509.public_key_spki,
            not_before: at(-5 * 60 * 1000)?,
            not_after: at(10 * 60 * 1000)?,
            is_ca: false,
            extended_key_usages: Some(&[OID_CLIENT_AUTH]),
            sans: None,
        },
        &ca_private_key,
    )?;
    Ok(Some(EphemeralCliCert {
        ca_cert_pem,
        cert_pem: signed.pem,
        key_pem: client_private_pem,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EphemeralCliCert {
    pub ca_cert_pem: String,
    pub cert_pem: String,
    pub key_pem: String,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn record(
        id: &str,
        serial: &str,
        fingerprint: &str,
        revoked: Option<&str>,
    ) -> MtlsClientRecord {
        MtlsClientRecord {
            id: id.to_string(),
            label: "device".to_string(),
            serial_number: serial.to_string(),
            fingerprint256: fingerprint.to_string(),
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            expires_at: "2026-04-01T00:00:00.000Z".to_string(),
            revoked_at: revoked.map(str::to_string),
        }
    }

    /// Writes a real CA and returns its certificate.
    fn write_ca(dir: &str) -> String {
        let paths = resolve_mtls_paths(dir);
        let (_, spki, key_pem) = generate_ec_key_pair().unwrap();
        let ca = sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: "Ortres Local CA (local)",
                issuer_common_name: "Ortres Local CA (local)",
                subject_spki_der: &spki,
                issuer_public_key_spki_der: &spki,
                not_before: "2026-01-01T00:00:00Z".parse().unwrap(),
                not_after: "2036-01-01T00:00:00Z".parse().unwrap(),
                is_ca: true,
                extended_key_usages: None,
                sans: None,
            },
            &PrivateKey::from_pem(&key_pem).ok().unwrap(),
        )
        .unwrap();
        std::fs::create_dir_all(&paths.dir).unwrap();
        std::fs::write(&paths.ca_cert_path, &ca.pem).unwrap();
        std::fs::write(&paths.ca_key_path, key_pem).unwrap();
        ca.pem
    }

    fn seed_registry(dir: &str, clients: Vec<MtlsClientRecord>) {
        let paths = resolve_mtls_paths(dir);
        let encoded = encode_registry_json(&MtlsRegistryFile {
            version: 1,
            clients,
        })
        .expect("encode");
        write_secret_file(&paths.registry_path, &format!("{encoded}\n")).expect("write");
    }

    // TS branch cases (no TS test exists): list/revoke/revoked-check/ephemeral shapes
    #[test]
    fn list_reads_registry_clients() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().to_string_lossy().into_owned();
        assert!(list_mtls_client_certificates(&dir).unwrap().is_empty());
        seed_registry(
            &dir,
            vec![
                record("mtls-1", "AB", "FF", None),
                record("mtls-2", "CD", "EE", Some("2026-02-01T00:00:00.000Z")),
            ],
        );
        let listed = list_mtls_client_certificates(&dir).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "mtls-1");
        assert_eq!(
            listed[1].revoked_at.as_deref(),
            Some("2026-02-01T00:00:00.000Z")
        );
    }

    #[test]
    fn revoke_matches_by_id_serial_or_fingerprint_once() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().to_string_lossy().into_owned();
        seed_registry(
            &dir,
            vec![
                record("mtls-1", "00ab", "ff:00", None),
                record("mtls-2", "CD", "EE", None),
            ],
        );
        // By serial (case/colon-insensitive via normalization).
        let revoked = revoke_mtls_client_certificate(&dir, "ab", "2026-03-01T00:00:00.000Z")
            .expect("revoke")
            .expect("record");
        assert_eq!(revoked.id, "mtls-1");
        assert_eq!(
            revoked.revoked_at.as_deref(),
            Some("2026-03-01T00:00:00.000Z")
        );
        // Already revoked: no second match.
        assert_eq!(
            revoke_mtls_client_certificate(&dir, "mtls-1", "2026-03-02T00:00:00.000Z")
                .expect("revoke"),
            None
        );
        // By fingerprint.
        let by_fingerprint = revoke_mtls_client_certificate(&dir, "ee", "2026-03-03T00:00:00.000Z")
            .expect("revoke")
            .expect("record");
        assert_eq!(by_fingerprint.id, "mtls-2");
        assert_eq!(
            revoke_mtls_client_certificate(&dir, "nope", "2026-03-04T00:00:00.000Z")
                .expect("revoke"),
            None
        );
    }

    #[test]
    fn revoked_check_is_fail_closed_on_unreadable_registry() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().to_string_lossy().into_owned();
        assert!(!is_mtls_client_revoked(&dir, Some("AB"), None));
        seed_registry(
            &dir,
            vec![record(
                "mtls-1",
                "AB",
                "FF",
                Some("2026-02-01T00:00:00.000Z"),
            )],
        );
        assert!(is_mtls_client_revoked(&dir, Some("ab"), None));
        assert!(is_mtls_client_revoked(&dir, None, Some("ff")));
        assert!(!is_mtls_client_revoked(&dir, Some("CD"), None));
        assert!(!is_mtls_client_revoked(&dir, None, None));

        let paths = resolve_mtls_paths(&dir);
        std::fs::write(&paths.registry_path, "not json").expect("corrupt");
        assert!(
            is_mtls_client_revoked(&dir, Some("AB"), None),
            "fail closed"
        );
    }

    #[tokio::test]
    async fn issue_writes_bundle_registry_and_out_dir_copy() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mtls_dir = directory.path().to_string_lossy().into_owned();
        let out_dir = directory.path().join("out").to_string_lossy().into_owned();
        let now: jiff::Timestamp = "2026-01-01T00:00:00Z".parse().expect("ts");
        let ca_cert_pem = write_ca(&mtls_dir);
        let deps = IssueDeps {
            ensure_materials: Arc::new(move |dir, _| {
                let ca_cert_pem = ca_cert_pem.clone();
                Box::pin(async move {
                    let paths = resolve_mtls_paths(&dir);
                    Ok(super::super::MtlsServerMaterials {
                        ca_cert_pem,
                        ca_fingerprint256: "FF".into(),
                        server_cert_pem: "server-cert".into(),
                        server_key_pem: "server-key".into(),
                        server_fingerprint256: "EE".into(),
                        server_expires_at: "2027-01-01T00:00:00.000Z".into(),
                        sans: vec!["localhost".into()],
                        paths,
                    })
                })
            }),
            generate_key_pair: Arc::new(|| {
                Ok((
                    vec![1u8; 32],
                    b"spki-client".to_vec(),
                    "client-key-pem".into(),
                ))
            }),
            now: Arc::new(move || now),
            random_hex6: Arc::new(|| Ok("abc123abc123".to_string())),
        };
        let bundle = issue_mtls_client_certificate(
            &deps,
            &IssueClientInput {
                mtls_dir: &mtls_dir,
                label: "  ",
                ttl_ms: Some(60_000),
                out_dir: Some(&out_dir),
                environment_id: None,
            },
        )
        .await
        .expect("issue");
        assert_eq!(bundle.record.id, "mtls-abc123abc123");
        assert_eq!(
            bundle.record.label, "mtls-abc123abc123",
            "blank label falls back to id"
        );
        assert!(
            bundle.cert_path.ends_with("mtls-abc123abc123.cert.pem"),
            "{}",
            bundle.cert_path
        );
        assert!(
            bundle.ca_cert_path.ends_with("ca-cert.pem"),
            "{}",
            bundle.ca_cert_path
        );
        assert!(std::path::Path::new(&bundle.cert_path).exists());
        assert!(std::path::Path::new(&bundle.key_path).exists());
        assert!(std::path::Path::new(&bundle.ca_cert_path).exists());
        let listed = list_mtls_client_certificates(&mtls_dir).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label, "mtls-abc123abc123");
        assert_eq!(bundle.key_pem, "client-key-pem");
        assert_eq!(bundle.record.created_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(bundle.record.expires_at, "2026-01-01T00:01:00.000Z");
    }

    #[test]
    fn a_damaged_registry_is_never_overwritten() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().to_string_lossy().into_owned();
        let registry = resolve_mtls_paths(&dir).registry_path;
        std::fs::write(&registry, "{corrupted-json").unwrap();
        assert!(list_mtls_client_certificates(&dir).is_err());
        let error =
            revoke_mtls_client_certificate(&dir, "x", "2026-03-01T00:00:00.000Z").unwrap_err();
        assert_eq!(error.operation, "revoke-client");
        assert_eq!(
            std::fs::read_to_string(&registry).unwrap(),
            "{corrupted-json"
        );
    }

    #[test]
    fn ephemeral_cert_requires_existing_ca_and_writes_nothing() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().to_string_lossy().into_owned();
        let generate: GenerateKeyPairFn =
            Arc::new(super::super::sign_x509_certificate::generate_ec_key_pair);
        let now: jiff::Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
        let issue = || issue_ephemeral_local_cli_client_cert(&dir, &generate, now);
        assert_eq!(issue().unwrap(), None);
        let paths = resolve_mtls_paths(&dir);
        let ca = X509Certificate::from_pem(&write_ca(&dir)).unwrap();
        let cert = issue().unwrap().expect("cert");
        assert!(
            X509Certificate::from_pem(&cert.cert_pem)
                .unwrap()
                .verify(&ca.public_key_spki)
        );
        assert!(cert.cert_pem.contains("BEGIN CERTIFICATE"));
        assert_eq!(
            PrivateKey::from_pem(&cert.key_pem)
                .unwrap()
                .public_key_spki()
                .unwrap(),
            X509Certificate::from_pem(&cert.cert_pem)
                .unwrap()
                .public_key_spki
        );
        std::fs::write(&paths.ca_key_path, "ca-key").unwrap();
        assert!(issue().is_err());
        // No registry was written.
        assert!(!std::path::Path::new(&paths.registry_path).exists());
    }
}
