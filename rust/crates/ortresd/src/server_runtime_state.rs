#![allow(dead_code)]

//! The server's runtime record, ported from `apps/server/src/serverRuntimeState.ts`.

use std::fmt;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::host_classification::{format_host_for_url, is_wildcard_host};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::auth::mtls_server::is_mtls_enabled;

/// The managed policy a server loaded at startup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedManagedPolicy {
    pub source: String,
    pub organization: String,
    pub fingerprint: String,
}

/// `PersistedServerRuntimeState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedServerRuntimeState {
    #[serde(deserialize_with = "version_one")]
    pub version: i64,
    #[serde(deserialize_with = "schema_int")]
    pub pid: i64,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub host: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub private_network_only: Option<bool>,
    #[serde(deserialize_with = "schema_int")]
    pub port: i64,
    pub origin: String,
    /// Dev is single-origin: browsers must pair through this URL, not `origin`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub dev_url: Option<String>,
    pub started_at: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub service_managed: Option<bool>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub server_version: Option<String>,
    /// `Some(None)` is a server without a policy; `None` is an older server that did not say.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub managed_policy: Option<Option<PersistedManagedPolicy>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_id: Option<String>,
}

/// `Schema.optional` takes a missing key but not `null`, which serde would read as missing.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// `Schema.Int`: a safe integer, which JSON may also write as `1.0`.
fn schema_int<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
    let number = f64::deserialize(deserializer)?;
    if number.fract() == 0.0 && number.abs() <= MAX_SAFE_INTEGER {
        Ok(number as i64)
    } else {
        Err(D::Error::custom("Expected an integer"))
    }
}

fn version_one<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    match schema_int(deserializer)? {
        1 => Ok(1),
        _ => Err(D::Error::custom("Expected 1")),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerRuntimeStateOperation {
    Persist,
    Read,
    Decode,
    Clear,
}

impl ServerRuntimeStateOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Persist => "persist",
            Self::Read => "read",
            Self::Decode => "decode",
            Self::Clear => "clear",
        }
    }
}

/// `ServerRuntimeStateError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerRuntimeStateError {
    pub operation: ServerRuntimeStateOperation,
    pub state_path: String,
    pub cause: String,
}

impl ServerRuntimeStateError {
    fn new(
        operation: ServerRuntimeStateOperation,
        state_path: &Path,
        cause: impl fmt::Display,
    ) -> Self {
        Self {
            operation,
            state_path: state_path.to_string_lossy().into_owned(),
            cause: cause.to_string(),
        }
    }

    fn log_warning(&self) {
        tracing::warn!(
            operation = self.operation.as_str(),
            state_path = %self.state_path,
            cause = %self.cause,
            "{self}"
        );
    }
}

impl fmt::Display for ServerRuntimeStateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Failed to {} server runtime state at {}.",
            self.operation.as_str(),
            self.state_path
        )
    }
}

impl std::error::Error for ServerRuntimeStateError {}

fn decode_persisted_server_runtime_state(
    text: &str,
) -> Result<PersistedServerRuntimeState, serde_json::Error> {
    // Through `Value`, so a repeated key takes its last value as in `JSON.parse`.
    serde_json::from_value(serde_json::from_str::<Value>(text)?)
}

/// The `ServerConfig` fields the runtime record is made from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeStateConfig {
    pub host: Option<String>,
    pub private_network_only: bool,
    /// As `URL.toString()` writes it.
    pub dev_url: Option<String>,
    pub mtls_enabled: Option<bool>,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,
    pub tls_ca_path: Option<String>,
}

fn runtime_origin_for_config(config: &RuntimeStateConfig, port: u16) -> String {
    let hostname = match config.host.as_deref() {
        Some(host) if !host.is_empty() && !is_wildcard_host(Some(host)) => {
            format_host_for_url(host)
        }
        _ => "127.0.0.1".to_string(),
    };
    let scheme = if is_mtls_enabled(
        config.mtls_enabled,
        config.tls_cert_path.as_deref(),
        config.tls_key_path.as_deref(),
        config.tls_ca_path.as_deref(),
    ) {
        "https"
    } else {
        "http"
    };
    format!("{scheme}://{hostname}:{port}")
}

pub struct MakePersistedServerRuntimeStateInput<'a> {
    pub config: &'a RuntimeStateConfig,
    pub port: u16,
    /// The `version` of `apps/server/package.json`; this crate's own version is a different one.
    pub server_version: String,
    pub service_managed: bool,
    pub managed_policy: Option<Option<PersistedManagedPolicy>>,
}

/// `makePersistedServerRuntimeState`.
pub fn make_persisted_server_runtime_state(
    input: MakePersistedServerRuntimeStateInput<'_>,
) -> PersistedServerRuntimeState {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64);
    PersistedServerRuntimeState {
        version: 1,
        pid: i64::from(std::process::id()),
        host: input.config.host.clone().filter(|host| !host.is_empty()),
        private_network_only: input.config.private_network_only.then_some(true),
        port: i64::from(input.port),
        origin: runtime_origin_for_config(input.config, input.port),
        dev_url: input.config.dev_url.clone(),
        started_at: crate::iso::format(now).unwrap_or_default(),
        service_managed: input.service_managed.then_some(true),
        server_version: Some(input.server_version),
        managed_policy: input.managed_policy,
        owner_id: None,
    }
}

/// `persistServerRuntimeState`.
pub fn persist_server_runtime_state(
    path: &Path,
    state: &PersistedServerRuntimeState,
) -> Result<(), ServerRuntimeStateError> {
    let failed = |cause: &dyn fmt::Display| {
        ServerRuntimeStateError::new(ServerRuntimeStateOperation::Persist, path, cause)
    };
    let json = serde_json::to_string(state).map_err(|cause| failed(&cause))?;
    write_file_string_atomically(path, &format!("{json}\n")).map_err(|cause| failed(&cause))
}

/// `clearPersistedServerRuntimeState`: a failure is only logged.
pub fn clear_persisted_server_runtime_state(path: &Path) {
    if let Err(cause) = std::fs::remove_file(path)
        && cause.kind() != ErrorKind::NotFound
    {
        ServerRuntimeStateError::new(ServerRuntimeStateOperation::Clear, path, cause).log_warning();
    }
}

/// `isProcessAlive`: signal 0 only probes existence; EPERM still means alive.
pub fn is_process_alive(pid: i64) -> bool {
    // `/proc` can hide another user's process, so Linux sends the signal itself.
    #[cfg(target_os = "linux")]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 0)
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        match rustix::process::test_kill_process(pid) {
            Ok(()) => true,
            Err(error) => error == rustix::io::Errno::PERM,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        ortres_store::initialize_v2_database::is_process_alive(pid)
    }
}

fn try_read_persisted_server_runtime_state(
    path: &Path,
) -> Result<Option<PersistedServerRuntimeState>, ServerRuntimeStateError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(cause) if cause.kind() == ErrorKind::NotFound => return Ok(None),
        Err(cause) => {
            return Err(ServerRuntimeStateError::new(
                ServerRuntimeStateOperation::Read,
                path,
                cause,
            ));
        }
    };
    let raw = String::from_utf8_lossy(&bytes);
    let trimmed = crate::auth_utils::js_trim(&raw);
    if trimmed.is_empty() {
        return Ok(None);
    }
    decode_persisted_server_runtime_state(trimmed)
        .map(Some)
        .map_err(|cause| {
            ServerRuntimeStateError::new(ServerRuntimeStateOperation::Decode, path, cause)
        })
}

/// `readPersistedServerRuntimeState`: an unreadable record is logged and reads as none.
pub fn read_persisted_server_runtime_state(path: &Path) -> Option<PersistedServerRuntimeState> {
    try_read_persisted_server_runtime_state(path).unwrap_or_else(|error| {
        error.log_warning();
        None
    })
}

/// `readLiveServerRuntimeState`: the runtime record, only while its server process is alive.
/// Read this before sending credentials to the recorded origin: a killed server leaves its record
/// behind, and another process may own its port by now.
pub fn read_live_server_runtime_state(path: &Path) -> Option<PersistedServerRuntimeState> {
    read_persisted_server_runtime_state(path).filter(|state| is_process_alive(state.pid))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn make_state(config: &RuntimeStateConfig) -> PersistedServerRuntimeState {
        make_persisted_server_runtime_state(MakePersistedServerRuntimeStateInput {
            config,
            port: 3773,
            server_version: "1.1.0".to_string(),
            service_managed: false,
            managed_policy: None,
        })
    }

    // The record half of "refuses beside a live pre-lock server and ignores a stale record".
    #[test]
    fn reads_a_live_record_and_ignores_a_stale_one() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        let state = PersistedServerRuntimeState {
            started_at: "2100-01-01T00:00:00.000Z".to_string(),
            ..make_state(&RuntimeStateConfig::default())
        };
        persist_server_runtime_state(&path, &state).unwrap();
        assert_eq!(read_live_server_runtime_state(&path), Some(state.clone()));

        let stale = PersistedServerRuntimeState { pid: 0, ..state };
        persist_server_runtime_state(&path, &stale).unwrap();
        assert_eq!(read_live_server_runtime_state(&path), None);
        assert_eq!(read_persisted_server_runtime_state(&path), Some(stale));
    }

    // The record half of "never removes a runtime record another server published".
    #[test]
    fn keeps_the_owner_another_server_published() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        let state = PersistedServerRuntimeState {
            owner_id: Some("other-owner".to_string()),
            ..make_state(&RuntimeStateConfig::default())
        };
        persist_server_runtime_state(&path, &state).unwrap();
        let remaining = read_persisted_server_runtime_state(&path).unwrap();
        assert_eq!(remaining.owner_id.as_deref(), Some("other-owner"));
    }

    #[test]
    fn writes_only_the_fields_that_apply() {
        let mut state = make_state(&RuntimeStateConfig {
            host: Some(String::new()),
            ..RuntimeStateConfig::default()
        });
        assert!(crate::iso::parse(&state.started_at).is_some());
        state.pid = 7;
        state.started_at = "2100-01-01T00:00:00.000Z".to_string();
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            r#"{"version":1,"pid":7,"port":3773,"origin":"http://127.0.0.1:3773","startedAt":"2100-01-01T00:00:00.000Z","serverVersion":"1.1.0"}"#
        );
        let policy = PersistedManagedPolicy {
            source: "/etc/policy.json".to_string(),
            organization: "Example Corp".to_string(),
            fingerprint: "abc".to_string(),
        };
        let full = PersistedServerRuntimeState {
            pid: 7,
            started_at: state.started_at.clone(),
            ..make_persisted_server_runtime_state(MakePersistedServerRuntimeStateInput {
                config: &RuntimeStateConfig {
                    host: Some("::1".to_string()),
                    private_network_only: true,
                    dev_url: Some("http://localhost:5733/".to_string()),
                    mtls_enabled: Some(true),
                    ..RuntimeStateConfig::default()
                },
                port: 3773,
                server_version: "1.1.0".to_string(),
                service_managed: true,
                managed_policy: Some(Some(policy)),
            })
        };
        assert_eq!(
            serde_json::to_value(&full).unwrap(),
            json!({
                "version": 1,
                "pid": 7,
                "host": "::1",
                "privateNetworkOnly": true,
                "port": 3773,
                "origin": "https://[::1]:3773",
                "devUrl": "http://localhost:5733/",
                "startedAt": "2100-01-01T00:00:00.000Z",
                "serviceManaged": true,
                "serverVersion": "1.1.0",
                "managedPolicy": {
                    "source": "/etc/policy.json",
                    "organization": "Example Corp",
                    "fingerprint": "abc",
                },
            })
        );
    }

    #[test]
    fn origin_uses_loopback_for_a_wildcard_host_and_https_for_a_tls_path() {
        for (host, cert, origin) in [
            (None, None, "http://127.0.0.1:3773"),
            (Some("0.0.0.0"), None, "http://127.0.0.1:3773"),
            (Some("::"), None, "http://127.0.0.1:3773"),
            (Some("192.168.1.2"), None, "http://192.168.1.2:3773"),
            (Some("::1"), Some("/cert.pem"), "https://[::1]:3773"),
        ] {
            let config = RuntimeStateConfig {
                host: host.map(str::to_string),
                tls_cert_path: cert.map(str::to_string),
                ..RuntimeStateConfig::default()
            };
            assert_eq!(runtime_origin_for_config(&config, 3773), origin);
        }
    }

    #[test]
    fn decodes_as_the_schema_does() {
        let base = json!({
            "version": 1, "pid": 7, "port": 3773, "origin": "http://127.0.0.1:3773",
            "startedAt": "2100-01-01T00:00:00.000Z",
        });
        let decode = |key: &str, value: Value| {
            let mut record = base.clone();
            record[key] = value;
            decode_persisted_server_runtime_state(&record.to_string()).ok()
        };
        let absent = decode_persisted_server_runtime_state(&base.to_string()).unwrap();
        assert_eq!(absent.managed_policy, None);
        assert_eq!(
            decode("managedPolicy", Value::Null).map(|state| state.managed_policy),
            Some(Some(None))
        );
        assert_eq!(decode("pid", json!(7.0)).map(|state| state.pid), Some(7));
        assert_eq!(decode("unknown", json!(true)), Some(absent));
        for (key, value) in [
            ("version", json!(2)),
            ("pid", json!(7.5)),
            ("ownerId", Value::Null),
            ("host", Value::Null),
        ] {
            assert_eq!(decode(key, value), None, "{key}");
        }
    }

    #[test]
    fn a_missing_blank_or_broken_record_reads_as_none() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("server-runtime.json");
        assert_eq!(try_read_persisted_server_runtime_state(&path), Ok(None));
        std::fs::write(&path, " \n").unwrap();
        assert_eq!(try_read_persisted_server_runtime_state(&path), Ok(None));
        std::fs::write(&path, "{").unwrap();
        assert_eq!(
            try_read_persisted_server_runtime_state(&path)
                .unwrap_err()
                .to_string(),
            format!(
                "Failed to decode server runtime state at {}.",
                path.display()
            )
        );
        assert_eq!(read_persisted_server_runtime_state(&path), None);
        clear_persisted_server_runtime_state(&path);
        assert!(!path.exists());
        clear_persisted_server_runtime_state(&path);
    }

    #[test]
    fn only_a_running_process_is_alive() {
        assert!(is_process_alive(i64::from(std::process::id())));
        assert!(!is_process_alive(0));
        assert!(!is_process_alive(-1));
        assert!(!is_process_alive(i64::MAX));
    }
}
