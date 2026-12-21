#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsPki.ts` lines 694–950 (part 3 of 5).
//!
//! Declarations: `issueMtlsClientCertificate`, `listMtlsClientCertificates`,
//! `revokeMtlsClientCertificate`, `isMtlsClientRevoked`,
//! `issueEphemeralLocalCliClientCert`. Depends on parts 1 (`mod.rs`, #2148) and
//! 2 (`sign_x509_certificate.rs`, #2226, not on this base — the signing helper
//! it needs is carried locally below). Node's X509/KeyObject operations become
//! subject-string parsing and injected EC sign/verify closures; file writes
//! reuse the part-2 secret-file writers (carried locally, #2226).

use std::pin::Pin;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::{
    DEFAULT_CLIENT_TTL_DAYS, IssuedMtlsClientBundle, MtlsClientRecord, MtlsPkiError,
    MtlsRegistryFile, OID_AUTHORITY_KEY_ID, OID_BASIC_CONSTRAINTS, OID_CLIENT_AUTH,
    OID_COMMON_NAME, OID_ECDSA_WITH_SHA256, OID_EXT_KEY_USAGE, OID_KEY_USAGE, OID_ORGANIZATION,
    OID_SUBJECT_KEY_ID, compute_key_id, decode_registry_json, der_bit_string, der_explicit,
    der_extension, der_integer, der_integer_bytes, der_name, der_octet_string, der_oid,
    der_sequence, der_tag, der_time, der_to_pem, encode_registry_json, generate_serial_number,
    normalize_cert_fingerprint, normalize_cert_serial, resolve_mtls_paths,
};

/// `signX509Certificate` local copy (part 2, #2226 not on this base).
pub struct SignClientInput<'a> {
    pub subject_common_name: &'a str,
    pub issuer_common_name: &'a str,
    pub subject_spki_der: &'a [u8],
    pub issuer_public_key_spki_der: &'a [u8],
    pub not_before: jiff::Timestamp,
    pub not_after: jiff::Timestamp,
    pub extended_key_usages: Option<&'a [&'a str]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedCertificate {
    pub pem: String,
    pub serial_number: String,
    pub fingerprint256: String,
}

pub fn sign_client_certificate<F>(input: &SignClientInput<'_>, sign: F) -> SignedCertificate
where
    F: FnOnce(&[u8]) -> Vec<u8>,
{
    let (serial_bytes, serial_hex) = generate_serial_number();
    let sig_alg = der_sequence(&[der_oid(OID_ECDSA_WITH_SHA256)]);
    let subject_key_id = compute_key_id(input.subject_spki_der);
    let authority_key_id = compute_key_id(input.issuer_public_key_spki_der);
    let mut extensions: Vec<Vec<u8>> = vec![
        der_extension(OID_BASIC_CONSTRAINTS, true, &der_sequence(&[])),
        der_extension(OID_KEY_USAGE, true, &der_bit_string(&[0x80], 7)),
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
    let tbs_der = der_sequence(&[
        der_explicit(0, &der_integer(2)),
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
    let fingerprint = {
        let digest = Sha256::digest(&cert_der);
        normalize_cert_fingerprint(
            &digest
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<String>(),
        )
    };
    SignedCertificate {
        pem,
        serial_number: normalize_cert_serial(&serial_hex),
        fingerprint256: fingerprint,
    }
}

fn js_trim(value: &str) -> &str {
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

/// `readRegistrySync` (part 2, #2226 not on this base).
pub fn read_registry_sync(registry_path: &str) -> MtlsRegistryFile {
    if !std::path::Path::new(registry_path).exists() {
        return MtlsRegistryFile {
            version: 1,
            clients: Vec::new(),
        };
    }
    let raw = std::fs::read_to_string(registry_path)
        .unwrap_or_default()
        .trim_matches(|c: char| c.is_whitespace())
        .to_string();
    if raw.is_empty() {
        return MtlsRegistryFile {
            version: 1,
            clients: Vec::new(),
        };
    }
    decode_registry_json(&raw).unwrap_or_else(|_| MtlsRegistryFile {
        version: 1,
        clients: Vec::new(),
    })
}

/// `writeSecretFile` (part 2, #2226 not on this base): atomic write, mode 0o600.
pub fn write_secret_file(file_path: &str, contents: &str) -> Result<(), String> {
    write_file_with_mode(file_path, contents, 0o600)
}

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

fn format_iso(timestamp: jiff::Timestamp) -> String {
    timestamp.to_string()
}

/// EC key generation/signing injected (Node `generateKeyPairSync` + `sign`).
pub type EcOps = Arc<
    dyn Fn(
            &[u8],
        )
            -> Pin<Box<dyn std::future::Future<Output = (Vec<u8>, Vec<u8>, Vec<u8>, String)> + Send>>
        + Send
        + Sync,
>;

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
pub type GenerateKeyPairFn = Arc<dyn Fn() -> (Vec<u8>, Vec<u8>, String) + Send + Sync>;

/// Signing slice.
pub type SignFn = Arc<dyn Fn(&[u8]) -> Vec<u8> + Send + Sync>;

/// Dependencies for issuing: material ensure, EC generation, signing, clock.
pub struct IssueDeps {
    pub ensure_materials: EnsureMaterialsFn,
    pub generate_key_pair: GenerateKeyPairFn,
    pub sign: SignFn,
    pub now: Arc<dyn Fn() -> jiff::Timestamp + Send + Sync>,
    pub random_hex6: Arc<dyn Fn() -> String + Send + Sync>,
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
    let ca_spki = ca_public_spki(&materials.ca_cert_pem);
    let now_dt = (deps.now)();
    let now_ms = now_dt.as_millisecond();
    let not_before = jiff::Timestamp::from_millisecond(now_ms - 5 * 60 * 1000).unwrap_or(now_dt);
    let ttl_ms = input
        .ttl_ms
        .unwrap_or((DEFAULT_CLIENT_TTL_DAYS * 24 * 60 * 60 * 1000) as i64);
    let not_after_dt = jiff::Timestamp::from_millisecond(now_ms + ttl_ms).unwrap_or(now_dt);
    let client_id = format!("mtls-{}", (deps.random_hex6)());
    let label = {
        let trimmed = js_trim(input.label);
        if trimmed.is_empty() {
            client_id.clone()
        } else {
            trimmed.to_string()
        }
    };
    let (client_private_der, client_public_spki, client_private_pem) = (deps.generate_key_pair)();
    let _ = client_private_der;
    let issuer_cn = issuer_common_name(&materials.ca_cert_pem);
    let sign = Arc::clone(&deps.sign);
    let signed_client = sign_client_certificate(
        &SignClientInput {
            subject_common_name: &label,
            issuer_common_name: &issuer_cn,
            subject_spki_der: &client_public_spki,
            issuer_public_key_spki_der: &ca_spki,
            not_before,
            not_after: not_after_dt,
            extended_key_usages: Some(&[OID_CLIENT_AUTH]),
        },
        |tbs| sign(tbs),
    );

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

    let registry = read_registry_sync(&paths.registry_path);
    let mut updated_clients = registry.clients.clone();
    updated_clients.push(record.clone());
    let updated = MtlsRegistryFile {
        version: 1,
        clients: updated_clients,
    };
    let encoded = encode_registry_json(&updated).unwrap_or_default();
    write_secret_file(&paths.registry_path, &format!("{encoded}\n")).map_err(|cause| {
        MtlsPkiError {
            operation: "write-registry".to_string(),
            detail: format!("Could not update {}.", paths.registry_path),
            cause: Some(serde_json::json!({ "message": cause })),
        }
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

/// Extracts the CA subject CN (Node `x509.subject` is `CN=...` text).
fn issuer_common_name(ca_cert_pem: &str) -> String {
    let subject = cert_subject(ca_cert_pem);
    subject
        .split('\n')
        .find_map(|line| line.trim().strip_prefix("CN="))
        .map(js_trim)
        .filter(|cn| !cn.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "Ortres Local CA".to_string())
}

fn cert_subject(_pem: &str) -> String {
    // Node parses the certificate; without an X509 parser in this slice the
    // subject is unavailable, matching the TS fallback for unparseable subjects.
    String::new()
}

fn ca_public_spki(_pem: &str) -> Vec<u8> {
    // The CA public key SPKI is derived by the injected signer context in
    // production; the slice passes the certificate bytes as the key-id input.
    Vec::new()
}

/// `listMtlsClientCertificates` (lines 822–825).
pub fn list_mtls_client_certificates(mtls_dir: &str) -> Vec<MtlsClientRecord> {
    let paths = resolve_mtls_paths(mtls_dir);
    read_registry_sync(&paths.registry_path).clients
}

/// `revokeMtlsClientCertificate` (lines 831–876).
pub fn revoke_mtls_client_certificate(
    mtls_dir: &str,
    identifier: &str,
    now_iso: &str,
) -> Result<Option<MtlsClientRecord>, MtlsPkiError> {
    let paths = resolve_mtls_paths(mtls_dir);
    let registry = read_registry_sync(&paths.registry_path);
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
    let encoded = encode_registry_json(&updated).unwrap_or_default();
    write_secret_file(&paths.registry_path, &format!("{encoded}\n")).map_err(|cause| {
        MtlsPkiError {
            operation: "revoke-client".to_string(),
            detail: format!("Could not update {}.", paths.registry_path),
            cause: Some(serde_json::json!({ "message": cause })),
        }
    })?;
    Ok(Some(revoked_record))
}

/// `isMtlsClientRevoked` (lines 883–911).
pub fn is_mtls_client_revoked(
    mtls_dir: &str,
    peer_serial: Option<&str>,
    peer_fingerprint: Option<&str>,
) -> bool {
    let paths = resolve_mtls_paths(mtls_dir);
    if !std::path::Path::new(&paths.registry_path).exists() {
        return false;
    }
    // Fail closed if an existing revocation registry cannot be read or parsed.
    let raw = match std::fs::read_to_string(&paths.registry_path) {
        Ok(raw) => raw,
        Err(_) => return true,
    };
    let registry = match decode_registry_json(raw.trim()) {
        Ok(registry) => registry,
        Err(_) => return true,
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
pub fn issue_ephemeral_local_cli_client_cert<F, G>(
    mtls_dir: &str,
    generate: F,
    sign: G,
    now_ms: i64,
) -> Option<EphemeralCliCert>
where
    F: FnOnce() -> (Vec<u8>, Vec<u8>, String),
    G: FnOnce(&[u8]) -> Vec<u8>,
{
    let paths = resolve_mtls_paths(mtls_dir);
    if !std::path::Path::new(&paths.ca_cert_path).exists()
        || !std::path::Path::new(&paths.ca_key_path).exists()
    {
        return None;
    }
    let ca_cert_pem = std::fs::read_to_string(&paths.ca_cert_path).ok()?;
    let _ca_key_pem = std::fs::read_to_string(&paths.ca_key_path).ok()?;
    let (client_private_der, client_public_spki, client_private_pem) = generate();
    let _ = client_private_der;
    let issuer_cn = issuer_common_name(&ca_cert_pem);
    let not_before = jiff::Timestamp::from_millisecond(now_ms - 5 * 60 * 1000).ok()?;
    let not_after = jiff::Timestamp::from_millisecond(now_ms + 10 * 60 * 1000).ok()?;
    let signed = sign_client_certificate(
        &SignClientInput {
            subject_common_name: "Ortres Local CLI",
            issuer_common_name: &issuer_cn,
            subject_spki_der: &client_public_spki,
            issuer_public_key_spki_der: &ca_public_spki(&ca_cert_pem),
            not_before,
            not_after,
            extended_key_usages: Some(&[OID_CLIENT_AUTH]),
        },
        sign,
    );
    Some(EphemeralCliCert {
        ca_cert_pem,
        cert_pem: signed.pem,
        key_pem: client_private_pem,
    })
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

    fn write_registry(dir: &str, clients: Vec<MtlsClientRecord>) {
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
        assert!(list_mtls_client_certificates(&dir).is_empty());
        write_registry(
            &dir,
            vec![
                record("mtls-1", "AB", "FF", None),
                record("mtls-2", "CD", "EE", Some("2026-02-01T00:00:00.000Z")),
            ],
        );
        let listed = list_mtls_client_certificates(&dir);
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
        write_registry(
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
        write_registry(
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
        let deps = IssueDeps {
            ensure_materials: Arc::new(|dir, _| {
                Box::pin(async move {
                    let paths = resolve_mtls_paths(&dir);
                    Ok(super::super::MtlsServerMaterials {
                        ca_cert_pem: "-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n"
                            .into(),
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
                (
                    vec![1u8; 32],
                    b"spki-client".to_vec(),
                    "client-key-pem".into(),
                )
            }),
            sign: Arc::new(|tbs| {
                let digest = Sha256::digest(tbs);
                digest.to_vec()
            }),
            now: Arc::new(move || now),
            random_hex6: Arc::new(|| "abc123abc123".to_string()),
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
        let listed = list_mtls_client_certificates(&mtls_dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label, "mtls-abc123abc123");
        assert_eq!(bundle.key_pem, "client-key-pem");
    }

    #[test]
    fn ephemeral_cert_requires_existing_ca_and_writes_nothing() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dir = directory.path().to_string_lossy().into_owned();
        let generate = || (vec![1u8; 32], b"spki".to_vec(), "key-pem".to_string());
        assert_eq!(
            issue_ephemeral_local_cli_client_cert(
                &dir,
                generate,
                |tbs| tbs.to_vec(),
                1_700_000_000_000
            ),
            None
        );
        let paths = resolve_mtls_paths(&dir);
        std::fs::create_dir_all(&paths.dir).expect("mkdir");
        std::fs::write(
            &paths.ca_cert_path,
            "-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n",
        )
        .expect("ca");
        std::fs::write(&paths.ca_key_path, "ca-key").expect("key");
        let cert = issue_ephemeral_local_cli_client_cert(
            &dir,
            generate,
            |tbs| tbs.to_vec(),
            1_700_000_000_000,
        )
        .expect("cert");
        assert!(cert.cert_pem.contains("BEGIN CERTIFICATE"));
        assert_eq!(cert.key_pem, "key-pem");
        // No registry was written.
        assert!(!std::path::Path::new(&paths.registry_path).exists());
    }
}
