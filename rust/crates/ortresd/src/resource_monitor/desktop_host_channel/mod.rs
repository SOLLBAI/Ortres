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
//! `makeApplyDesktopShellEnvironmentSnapshot`, plus the message codecs and
//! staleness helpers. Depends on the `config` (#1021), `serverSettings`
//! (#1134), `subscribeBeforeSnapshot` (#1869), `HostProcess` (#1944),
//! `backgroundActivitySettings` (#1952), `shell` (#2120–#2191),
//! `NativeMonitorClient` (#2664/#2256/#2257), and contracts ports; the
//! remaining declarations (lines 305–814) belong to parts 2–4.
//!
//! The `@ortres/contracts` desktop-host types are not generated into
//! `ortres-types` yet, so the fields this part returns are modelled locally.

pub mod record_desktop_host_sample_health;

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// `DesktopShellEnvironmentSnapshot` (fields this part reads).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DesktopShellEnvironmentSnapshot {
    pub platform: String,
    pub environment: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered: Option<bool>,
}

/// Node's TLS entry points used by the snapshot applier (injected in tests).
pub trait TlsCertificateStore: Send + Sync {
    fn get_extra_certificates(&self) -> Vec<String>;
    fn get_default_certificates(&self) -> Vec<String>;
    fn set_default_certificates(&self, certificates: &[String]);
}

/// no-op TLS store for the default wiring.
pub struct NoopTlsStore;

impl TlsCertificateStore for NoopTlsStore {
    fn get_extra_certificates(&self) -> Vec<String> {
        Vec::new()
    }
    fn get_default_certificates(&self) -> Vec<String> {
        Vec::new()
    }
    fn set_default_certificates(&self, _certificates: &[String]) {}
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

/**
 * `makeApplyDesktopShellEnvironmentSnapshot` (lines 219–272): applies a shell
 * environment snapshot, capturing Node's default CAs before the first patch
 * and updating the default CA list from `NODE_EXTRA_CA_CERTS` bundles.
 */
pub fn make_apply_desktop_shell_environment_snapshot<'a>(
    environment: &'a mut HashMap<String, String>,
    platform: &'a str,
    tls: &'a dyn TlsCertificateStore,
) -> impl FnMut(&DesktopShellEnvironmentSnapshot) + 'a {
    let mut base_certificates: Option<Vec<String>> = None;
    move |message: &DesktopShellEnvironmentSnapshot| {
        if message.platform != platform {
            return;
        }
        // Node's first default-CA enumeration consults process.env, so capture it before the patch.
        if message.environment.contains_key("NODE_EXTRA_CA_CERTS") && base_certificates.is_none() {
            // Remove only the startup extras, preserving duplicates from bundled or system trust.
            let mut extras = tls.get_extra_certificates();
            let mut base: Vec<String> = Vec::new();
            for certificate in tls.get_default_certificates() {
                if let Some(index) = extras.iter().position(|extra| extra == &certificate) {
                    extras.remove(index);
                } else {
                    base.push(certificate);
                }
            }
            base_certificates = Some(base);
        }
        apply_shell_environment(environment, &message.environment, platform);
        if message.environment.contains_key("NODE_EXTRA_CA_CERTS") {
            let certificates = base_certificates.clone();
            // --use-openssl-ca roots are not enumerable; replacing the list would discard them.
            if certificates
                .as_ref()
                .is_none_or(|certificates| certificates.is_empty())
            {
                eprintln!(
                    "Preserving non-enumerable TLS trust. Restart to apply updated desktop shell certificates."
                );
            } else {
                let certificates = certificates.unwrap_or_default();
                let file = message
                    .environment
                    .get("NODE_EXTRA_CA_CERTS")
                    .cloned()
                    .unwrap_or_default();
                let bundle = if file.is_empty() {
                    None
                } else {
                    std::fs::read_to_string(&file).ok()
                };
                let extras = bundle
                    .as_deref()
                    .map(parse_pem_certificates)
                    .unwrap_or_default();
                let result: Result<(), DesktopShellCertificatesUpdateFailed> = (|| {
                    if bundle
                        .as_deref()
                        .is_some_and(|text| !text.trim().is_empty())
                        && extras.is_empty()
                    {
                        return Err(DesktopShellCertificatesUpdateFailed {
                            cause: "No PEM certificates found.".to_string(),
                        });
                    }
                    let mut updated = certificates;
                    updated.extend(extras);
                    tls.set_default_certificates(&updated);
                    Ok(())
                })();
                if let Err(error) = result {
                    eprintln!(
                        "Failed to update desktop shell TLS certificates: {}",
                        error.cause
                    );
                }
            }
        }
        if message.discovered == Some(true) {
            environment.remove("ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING");
        }
    }
}

/// Minimal `applyShellEnvironment` subset this part needs (PATH edits live in `@ortres/shared/shell`, #2120).
pub fn apply_shell_environment(
    environment: &mut HashMap<String, String>,
    snapshot_environment: &HashMap<String, String>,
    platform: &str,
) {
    let _ = platform;
    for (key, value) in snapshot_environment {
        environment.insert(key.clone(), value.clone());
    }
}

/// `decodeMessage` (`Schema.decodeUnknownEffect(DesktopHostChannelMessage)`).
pub fn decode_message(value: &Value) -> Result<DesktopHostChannelMessage, String> {
    serde_json::from_value(value.clone()).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DesktopHostChannelMessage {
    #[serde(rename = "host.hello")]
    HostHello(Value),
    #[serde(rename = "snapshot")]
    Snapshot(Value),
    #[serde(other)]
    Other,
}

/// `encodeControlMessage` (`Schema.encodeEffect(fromJsonString(DesktopHostControlMessage))`).
pub fn encode_control_message(message: &DesktopHostControlMessage) -> Result<String, String> {
    serde_json::to_string(message).map_err(|e| e.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum DesktopHostControlMessage {
    #[serde(rename = "setDiagnosticsDemand")]
    SetDiagnosticsDemand { enabled: bool },
    #[serde(rename = "serverReady")]
    ServerReady,
    #[serde(rename = "requestDesktopUpdate")]
    RequestDesktopUpdate {
        #[serde(rename = "requestId")]
        request_id: String,
        #[serde(
            rename = "trackSwitch",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        track_switch: Option<DesktopTrackSwitch>,
    },
    #[serde(rename = "commitDesktopUpdate")]
    CommitDesktopUpdate {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    #[serde(rename = "cancelDesktopUpdate")]
    CancelDesktopUpdate {
        #[serde(rename = "requestId")]
        request_id: String,
    },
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
    use super::*;

    struct FakeTls {
        extra: Vec<String>,
        default_certs: Vec<String>,
        set: std::sync::Mutex<Vec<String>>,
    }

    impl TlsCertificateStore for FakeTls {
        fn get_extra_certificates(&self) -> Vec<String> {
            self.extra.clone()
        }
        fn get_default_certificates(&self) -> Vec<String> {
            self.default_certs.clone()
        }
        fn set_default_certificates(&self, certificates: &[String]) {
            *self.set.lock().expect("lock") = certificates.to_vec();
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

    #[test]
    fn shell_snapshot_applies_environment_and_certificates() {
        let directory = tempfile::tempdir().expect("tempdir");
        let bundle_path = directory.path().join("ca.pem");
        std::fs::write(
            &bundle_path,
            "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n",
        )
        .expect("bundle");
        let tls = FakeTls {
            extra: vec!["extra-cert".to_string(), "default-cert".to_string()],
            default_certs: vec![
                "default-cert".to_string(),
                "system-cert".to_string(),
                "extra-cert".to_string(),
            ],
            set: std::sync::Mutex::new(Vec::new()),
        };
        let mut environment: HashMap<String, String> = HashMap::new();
        environment.insert(
            "ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING".to_string(),
            "1".to_string(),
        );
        {
            let mut apply =
                make_apply_desktop_shell_environment_snapshot(&mut environment, "linux", &tls);
            apply(&DesktopShellEnvironmentSnapshot {
                platform: "linux".to_string(),
                environment: HashMap::from([
                    (
                        "NODE_EXTRA_CA_CERTS".to_string(),
                        bundle_path.to_string_lossy().into_owned(),
                    ),
                    ("PATH".to_string(), "/usr/bin".to_string()),
                ]),
                discovered: Some(true),
            });
            // Platform mismatch is a no-op.
            apply(&DesktopShellEnvironmentSnapshot {
                platform: "win32".to_string(),
                environment: HashMap::from([("PATH".to_string(), "/other".to_string())]),
                discovered: Some(false),
            });
        }
        assert_eq!(
            environment.get("PATH").map(String::as_str),
            Some("/usr/bin")
        );
        assert!(!environment.contains_key("ORTRES_DESKTOP_SHELL_DISCOVERY_PENDING"));
        // Startup extras removed once (both records), system certs kept, bundle appended.
        assert_eq!(
            tls.set.lock().expect("lock").as_slice(),
            [
                "system-cert".to_string(),
                "-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----".to_string(),
            ]
        );
    }

    #[test]
    fn control_message_encoding_and_channel_decoding() {
        let message = DesktopHostControlMessage::SetDiagnosticsDemand { enabled: true };
        let encoded = encode_control_message(&message).expect("encode");
        assert_eq!(encoded, r#"{"type":"setDiagnosticsDemand","enabled":true}"#);
        let decoded =
            decode_message(&serde_json::json!({ "type": "snapshot", "x": 1 })).expect("decode");
        assert!(matches!(decoded, DesktopHostChannelMessage::Snapshot(_)));
        let certs = parse_pem_certificates(
            "junk -----BEGIN CERTIFICATE-----\nA\n-----END CERTIFICATE----- mid -----BEGIN CERTIFICATE-----\nB\n-----END CERTIFICATE----- tail",
        );
        assert_eq!(certs.len(), 2);
        assert!(certs[0].contains("A"));
    }
}
