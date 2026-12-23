#![allow(dead_code)]

//! Port of `apps/server/src/resourceMonitor/DesktopHostChannel.ts` lines 1–304 (part 1 of 4).
//!
//! Shared constants, tagged errors, channel/health types, and the shell
//! environment snapshot applier: `INITIAL_SAMPLE_DEADLINE_MS`,
//! `MIN_SNAPSHOT_STALE_AFTER_MS`, `STALE_GRACE_MS`,
//! `DEFAULT_HOST_POWER_ACTIVE_INTERVAL_MS`, `DEFAULT_HOST_POWER_IDLE_INTERVAL_MS`,
//! `STALE_CHECK_INTERVAL`, `DesktopHostDescriptorUnavailable`,
//! `DesktopHostProtocolMismatch`, `DesktopHostDecodeFailed`,
//! `DesktopHostStreamFailed`, `DesktopHostStreamClosed`, `DesktopHostStale`,
//! `DesktopHostChannelError`, `DesktopHostControlFailed`,
//! `DesktopHostControlStalled`, `DesktopHostControlError`,
//! `DesktopHostChannelHealth`, `DesktopTrackSwitch`, `DesktopHostChannel`,
//! `DesktopShellCertificatesUpdateFailed`,
//! `makeApplyDesktopShellEnvironmentSnapshot`, plus the staleness helpers. The
//! wire messages are part 2's. Depends on the `config` (#1021), `serverSettings`
//! (#1134), `subscribeBeforeSnapshot` (#1869), `HostProcess` (#1944),
//! `backgroundActivitySettings` (#1952), `shell` (#2120–#2191),
//! `NativeMonitorClient` (#2664/#2256/#2257), and contracts ports; the
//! remaining declarations (lines 305–814) belong to parts 2–4.

pub mod host_descriptor;
pub mod record_desktop_host_sample_health;
pub mod tls_trust;

use std::time::Duration;

use ortres_shared::js_text::js_trim;
use ortres_shared::shell::is_command_available::apply_shell_environment;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_rustls::rustls::pki_types::TrustAnchor;

use record_desktop_host_sample_health::ApplyShellEnvironment;
#[cfg(test)]
use record_desktop_host_sample_health::DesktopShellEnvironmentSnapshot;

pub const INITIAL_SAMPLE_DEADLINE_MS: u64 = 90_000;
pub const MIN_SNAPSHOT_STALE_AFTER_MS: u64 = 90_000;
pub const STALE_GRACE_MS: u64 = 30_000;
pub const DEFAULT_HOST_POWER_ACTIVE_INTERVAL_MS: u64 = 30_000;
pub const DEFAULT_HOST_POWER_IDLE_INTERVAL_MS: u64 = 120_000;
pub const STALE_CHECK_INTERVAL: Duration = Duration::from_secs(30);

/// `DesktopHostDescriptorUnavailable`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostDescriptorUnavailable {
    pub mode: String,
}

impl DesktopHostDescriptorUnavailable {
    pub fn message(&self) -> String {
        format!(
            "Desktop host channel descriptor is unavailable in '{}' mode.",
            self.mode
        )
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostDescriptorUnavailable"
    }
}

/// `DesktopHostProtocolMismatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostProtocolMismatch {
    #[serde(rename = "expectedVersion")]
    pub expected_version: i64,
    #[serde(rename = "receivedVersion")]
    pub received_version: i64,
}

impl DesktopHostProtocolMismatch {
    pub fn message(&self) -> String {
        format!(
            "Desktop host channel protocol {} is incompatible with expected protocol {}.",
            self.received_version, self.expected_version
        )
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostProtocolMismatch"
    }
}

/// `DesktopHostDecodeFailed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostDecodeFailed {
    pub cause: String,
}

impl DesktopHostDecodeFailed {
    pub fn message(&self) -> &'static str {
        "Failed to decode desktop host channel."
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostDecodeFailed"
    }
}

/// `DesktopHostStreamFailed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostStreamFailed {
    pub fd: i64,
    pub cause: String,
}

impl DesktopHostStreamFailed {
    pub fn message(&self) -> String {
        format!("Desktop host channel stream on fd {} failed.", self.fd)
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostStreamFailed"
    }
}

/// `DesktopHostStreamClosed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostStreamClosed {
    pub fd: i64,
}

impl DesktopHostStreamClosed {
    pub fn message(&self) -> String {
        format!("Desktop host channel stream on fd {} closed.", self.fd)
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostStreamClosed"
    }
}

/// `DesktopHostStale`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostStale {
    pub fd: i64,
    #[serde(rename = "staleAfterMs")]
    pub stale_after_ms: i64,
}

impl DesktopHostStale {
    pub fn message(&self) -> String {
        format!(
            "Desktop host channel on fd {} has not updated for {}ms.",
            self.fd, self.stale_after_ms
        )
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostStale"
    }
}

/// `DesktopHostChannelError` (lines 114–119).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopHostChannelError {
    DescriptorUnavailable(DesktopHostDescriptorUnavailable),
    ProtocolMismatch(DesktopHostProtocolMismatch),
    DecodeFailed(DesktopHostDecodeFailed),
    StreamFailed(DesktopHostStreamFailed),
    StreamClosed(DesktopHostStreamClosed),
}

impl DesktopHostChannelError {
    pub fn message(&self) -> String {
        match self {
            Self::DescriptorUnavailable(error) => error.message(),
            Self::ProtocolMismatch(error) => error.message(),
            Self::DecodeFailed(error) => error.message().to_string(),
            Self::StreamFailed(error) => error.message(),
            Self::StreamClosed(error) => error.message(),
        }
    }
    pub fn tag(&self) -> &'static str {
        match self {
            Self::DescriptorUnavailable(error) => error.tag(),
            Self::ProtocolMismatch(error) => error.tag(),
            Self::DecodeFailed(error) => error.tag(),
            Self::StreamFailed(error) => error.tag(),
            Self::StreamClosed(error) => error.tag(),
        }
    }
}

impl std::fmt::Display for DesktopHostChannelError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for DesktopHostChannelError {}

/// `DesktopHostControlFailed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostControlFailed {
    pub fd: i64,
    pub operation: String,
    pub cause: String,
}

impl DesktopHostControlFailed {
    pub fn message(&self) -> String {
        format!(
            "Desktop host channel control '{}' failed on fd {}.",
            self.operation, self.fd
        )
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostControlFailed"
    }
}

/// `DesktopHostControlStalled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostControlStalled {
    pub fd: i64,
    #[serde(rename = "remainingBytes")]
    pub remaining_bytes: i64,
}

impl DesktopHostControlStalled {
    pub fn message(&self) -> String {
        format!(
            "Desktop host channel control stalled on fd {} with {} bytes remaining.",
            self.fd, self.remaining_bytes
        )
    }
    pub fn tag(&self) -> &'static str {
        "DesktopHostControlStalled"
    }
}

/// `DesktopHostControlError` (line 146).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopHostControlError {
    Failed(DesktopHostControlFailed),
    Stalled(DesktopHostControlStalled),
}

impl DesktopHostControlError {
    pub fn message(&self) -> String {
        match self {
            Self::Failed(error) => error.message(),
            Self::Stalled(error) => error.message(),
        }
    }
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Failed(error) => error.tag(),
            Self::Stalled(error) => error.tag(),
        }
    }
}

/// `ResourceMonitorSourceStatus` literals used by the health mapping.
pub const SOURCE_STATUS_OK: &str = "ok";
pub const SOURCE_STATUS_WARNING: &str = "warning";
pub const SOURCE_STATUS_ERROR: &str = "error";
pub const SOURCE_STATUS_DEGRADED: &str = "degraded";

/// `DesktopHostChannelHealth` (lines 148–152).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHostChannelHealth {
    pub status: String,
    #[serde(
        rename = "lastSampleAt",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_sample_at: Option<Option<String>>,
    #[serde(rename = "lastError", default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<Option<String>>,
}

/// `DesktopTrackSwitch` (lines 155–158).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopTrackSwitch {
    pub channel: String,
    #[serde(rename = "targetVersion")]
    pub target_version: String,
}

/// `DesktopShellCertificatesUpdateFailed` (lines 210–217).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopShellCertificatesUpdateFailed {
    pub cause: String,
}

impl DesktopShellCertificatesUpdateFailed {
    pub fn message(&self) -> &'static str {
        "Failed to update desktop shell TLS certificates."
    }
    pub fn tag(&self) -> &'static str {
        "DesktopShellCertificatesUpdateFailed"
    }
}

/// One entry of the default CA list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaCertificate {
    /// A root compiled into this binary, which has no PEM text.
    Bundled(TrustAnchor<'static>),
    Pem(String),
}

/// Node's TLS entry points used by the snapshot applier (injected in tests).
pub trait TlsCertificateStore: Send + Sync {
    fn get_extra_certificates(&self) -> Vec<CaCertificate>;
    fn get_default_certificates(&self) -> Vec<CaCertificate>;
    /// Fails without changing the list when a certificate cannot be parsed.
    fn set_default_certificates(&self, certificates: &[CaCertificate]) -> Result<(), String>;
}

pub fn parse_pem_certificates(bundle: &str) -> Vec<String> {
    // /-----BEGIN CERTIFICATE-----[\s\S]*?-----END CERTIFICATE-----/g
    let mut certificates = Vec::new();
    let mut rest = bundle;
    while let Some(start) = rest.find("-----BEGIN CERTIFICATE-----") {
        let after_start = &rest[start..];
        if let Some(end_offset) = after_start.find("-----END CERTIFICATE-----") {
            let end = end_offset + "-----END CERTIFICATE-----".len();
            certificates.push(after_start[..end].to_string());
            rest = &after_start[end..];
        } else {
            break;
        }
    }
    certificates
}

/// `makeApplyDesktopShellEnvironmentSnapshot` (lines 219–272): applies a shell
/// environment snapshot, capturing Node's default CAs before the first patch
/// and updating the default CA list from `NODE_EXTRA_CA_CERTS` bundles.
pub fn make_apply_desktop_shell_environment_snapshot(
    platform: String,
    tls: Box<dyn TlsCertificateStore>,
) -> ApplyShellEnvironment {
    let mut base_certificates: Option<Vec<CaCertificate>> = None;
    Box::new(move |environment, message| {
        if message.platform != platform {
            return;
        }
        let bundle_file = message.environment.get("NODE_EXTRA_CA_CERTS");
        // Node's first default-CA enumeration consults process.env, so capture it before the patch.
        if bundle_file.is_some() && base_certificates.is_none() {
            // Remove only the startup extras, preserving duplicates from bundled or system trust.
            let mut extras = tls.get_extra_certificates();
            let mut base: Vec<CaCertificate> = Vec::new();
            for certificate in tls.get_default_certificates() {
                if let Some(index) = extras.iter().position(|extra| extra == &certificate) {
                    extras.remove(index);
                } else {
                    base.push(certificate);
                }
            }
            base_certificates = Some(base);
        }
        apply_shell_environment(environment, &message.environment, &platform);
        if let Some(file) = bundle_file {
            // --use-openssl-ca roots are not enumerable; replacing the list would discard them.
            match base_certificates
                .as_ref()
                .filter(|certificates| !certificates.is_empty())
            {
                None => eprintln!(
                    "Preserving non-enumerable TLS trust. Restart to apply updated desktop shell certificates."
                ),
                Some(certificates) => {
                    if let Err(error) =
                        update_certificates(tls.as_ref(), certificates, file.as_deref())
                    {
                        eprintln!("{} {}", error.message(), error.cause);
                    }
                }
            }
        }
        if message.discovered {
            environment.remove("ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING");
        }
    })
}

fn update_certificates(
    tls: &dyn TlsCertificateStore,
    certificates: &[CaCertificate],
    file: Option<&str>,
) -> Result<(), DesktopShellCertificatesUpdateFailed> {
    let bundle = match file.filter(|file| !file.is_empty()) {
        Some(file) => Some(std::fs::read_to_string(file).map_err(|error| {
            DesktopShellCertificatesUpdateFailed {
                cause: error.to_string(),
            }
        })?),
        None => None,
    };
    let extras = bundle
        .as_deref()
        .map(parse_pem_certificates)
        .unwrap_or_default();
    if bundle
        .as_deref()
        .is_some_and(|text| !js_trim(text).is_empty())
        && extras.is_empty()
    {
        return Err(DesktopShellCertificatesUpdateFailed {
            cause: "No PEM certificates found.".to_string(),
        });
    }
    let mut updated = certificates.to_vec();
    updated.extend(extras.into_iter().map(CaCertificate::Pem));
    tls.set_default_certificates(&updated)
        .map_err(|cause| DesktopShellCertificatesUpdateFailed { cause })
}

/// The service interface (`DesktopHostChannel`, lines 160–208).
pub trait DesktopHostChannelService: Send + Sync {
    fn latest(&self) -> Option<Value>;
    fn health(&self) -> DesktopHostChannelHealth;
}

pub fn is_desktop_host_contact_stale(last_contact_at_ms: Option<i64>, now_ms: i64) -> bool {
    last_contact_at_ms
        .is_some_and(|last_contact| now_ms - last_contact >= INITIAL_SAMPLE_DEADLINE_MS as i64)
}

pub fn resolve_desktop_host_snapshot_stale_after_ms(
    active_interval_ms: i64,
    idle_interval_ms: i64,
) -> i64 {
    i64::max(
        MIN_SNAPSHOT_STALE_AFTER_MS as i64,
        i64::max(active_interval_ms, idle_interval_ms) + STALE_GRACE_MS as i64,
    )
}

pub fn initial_desktop_host_contact_at(desktop_host_fd: Option<i64>, now_ms: i64) -> Option<i64> {
    desktop_host_fd.map(|_| now_ms)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::*;

    struct FakeTls {
        extra: Vec<CaCertificate>,
        default_certs: Vec<CaCertificate>,
        set: Arc<Mutex<Vec<CaCertificate>>>,
    }

    impl TlsCertificateStore for FakeTls {
        fn get_extra_certificates(&self) -> Vec<CaCertificate> {
            self.extra.clone()
        }
        fn get_default_certificates(&self) -> Vec<CaCertificate> {
            self.default_certs.clone()
        }
        fn set_default_certificates(&self, certificates: &[CaCertificate]) -> Result<(), String> {
            *self.set.lock().expect("lock") = certificates.to_vec();
            Ok(())
        }
    }

    // TS error-message branches (part-1 slice)
    #[test]
    fn tagged_error_messages_match_the_ts_source() {
        assert_eq!(
            DesktopHostDescriptorUnavailable {
                mode: "desktop".to_string()
            }
            .message(),
            "Desktop host channel descriptor is unavailable in 'desktop' mode."
        );
        assert_eq!(
            DesktopHostProtocolMismatch {
                expected_version: 1,
                received_version: 2
            }
            .message(),
            "Desktop host channel protocol 2 is incompatible with expected protocol 1."
        );
        assert_eq!(
            DesktopHostDecodeFailed { cause: "x".into() }.message(),
            "Failed to decode desktop host channel."
        );
        assert_eq!(
            DesktopHostStreamFailed {
                fd: 3,
                cause: "x".into()
            }
            .message(),
            "Desktop host channel stream on fd 3 failed."
        );
        assert_eq!(
            DesktopHostStreamClosed { fd: 3 }.message(),
            "Desktop host channel stream on fd 3 closed."
        );
        assert_eq!(
            DesktopHostStale {
                fd: 3,
                stale_after_ms: 90_000
            }
            .message(),
            "Desktop host channel on fd 3 has not updated for 90000ms."
        );
        assert_eq!(
            DesktopHostControlFailed {
                fd: 3,
                operation: "setDiagnosticsDemand".into(),
                cause: "x".into()
            }
            .message(),
            "Desktop host channel control 'setDiagnosticsDemand' failed on fd 3."
        );
        assert_eq!(
            DesktopHostControlStalled {
                fd: 3,
                remaining_bytes: 12
            }
            .message(),
            "Desktop host channel control stalled on fd 3 with 12 bytes remaining."
        );
        assert_eq!(
            DesktopShellCertificatesUpdateFailed { cause: "x".into() }.message(),
            "Failed to update desktop shell TLS certificates."
        );
        assert_eq!(INITIAL_SAMPLE_DEADLINE_MS, 90_000);
        assert_eq!(MIN_SNAPSHOT_STALE_AFTER_MS, 90_000);
        assert_eq!(STALE_GRACE_MS, 30_000);
        assert_eq!(DEFAULT_HOST_POWER_ACTIVE_INTERVAL_MS, 30_000);
        assert_eq!(DEFAULT_HOST_POWER_IDLE_INTERVAL_MS, 120_000);
        assert_eq!(STALE_CHECK_INTERVAL, Duration::from_secs(30));
    }

    #[test]
    fn staleness_and_contact_helpers() {
        assert!(is_desktop_host_contact_stale(Some(0), 90_000));
        assert!(!is_desktop_host_contact_stale(Some(0), 89_999));
        assert!(!is_desktop_host_contact_stale(None, 9_999_999));
        assert_eq!(
            resolve_desktop_host_snapshot_stale_after_ms(30_000, 120_000),
            150_000
        );
        assert_eq!(
            resolve_desktop_host_snapshot_stale_after_ms(1_000, 2_000),
            90_000
        );
        assert_eq!(initial_desktop_host_contact_at(Some(3), 123), Some(123));
        assert_eq!(initial_desktop_host_contact_at(None, 123), None);
    }

    fn snapshot(
        platform: &str,
        discovered: bool,
        environment: &[(&str, Option<&str>)],
    ) -> DesktopShellEnvironmentSnapshot {
        DesktopShellEnvironmentSnapshot {
            version: 1,
            discovered,
            platform: platform.to_string(),
            environment: environment
                .iter()
                .map(|(key, value)| (key.to_string(), value.map(str::to_string)))
                .collect(),
        }
    }

    fn pem(text: &str) -> CaCertificate {
        CaCertificate::Pem(text.to_string())
    }

    #[test]
    fn shell_snapshot_applies_environment_and_certificates() {
        let directory = tempfile::tempdir().expect("tempdir");
        let bundle_path = directory.path().join("ca.pem");
        std::fs::write(
            &bundle_path,
            "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n",
        )
        .expect("bundle");
        let set = Arc::new(Mutex::new(Vec::new()));
        let tls = FakeTls {
            extra: vec![pem("extra-cert"), pem("default-cert")],
            default_certs: vec![pem("default-cert"), pem("system-cert"), pem("extra-cert")],
            set: Arc::clone(&set),
        };
        let mut environment: HashMap<String, String> = HashMap::from([
            (
                "ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING".to_string(),
                "1".to_string(),
            ),
            ("DISPLAY".to_string(), ":0".to_string()),
        ]);
        let mut apply =
            make_apply_desktop_shell_environment_snapshot("linux".to_string(), Box::new(tls));
        let bundle = bundle_path.to_string_lossy().into_owned();
        apply(
            &mut environment,
            &snapshot(
                "linux",
                true,
                &[
                    ("NODE_EXTRA_CA_CERTS", Some(&bundle)),
                    ("PATH", Some("/usr/bin")),
                    ("DISPLAY", None),
                ],
            ),
        );
        // Platform mismatch is a no-op.
        apply(
            &mut environment,
            &snapshot("win32", false, &[("PATH", Some("/other"))]),
        );
        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/usr/bin")
        );
        assert!(!environment.contains_key("DISPLAY"));
        assert!(!environment.contains_key("ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING"));
        // Startup extras removed once (both records), system certs kept, bundle appended.
        let expected = [
            pem("system-cert"),
            pem("-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----"),
        ];
        assert_eq!(set.lock().expect("lock").as_slice(), expected);

        // A bundle that cannot be read leaves the trust list alone.
        let missing = directory
            .path()
            .join("missing.pem")
            .to_string_lossy()
            .into_owned();
        apply(
            &mut environment,
            &snapshot("linux", false, &[("NODE_EXTRA_CA_CERTS", Some(&missing))]),
        );
        assert_eq!(set.lock().expect("lock").as_slice(), expected);
    }

    #[test]
    fn pem_bundles_split_into_certificates() {
        let certs = parse_pem_certificates(
            "junk -----BEGIN CERTIFICATE-----\nA\n-----END CERTIFICATE----- mid -----BEGIN CERTIFICATE-----\nB\n-----END CERTIFICATE----- tail",
        );
        assert_eq!(certs.len(), 2);
        assert!(certs[0].contains('A'));
    }
}
