#![allow(dead_code)]

use serde_json::Value;

/// `DeviceHostError` (Schema.TaggedError "DeviceHostError").
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceHostError {
    pub host_id: String,
    pub step: String,
    pub cause: Value,
}

impl DeviceHostError {
    pub fn message(&self) -> String {
        format!("Device host {} failed while {}.", self.host_id, self.step)
    }
}

impl std::fmt::Display for DeviceHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DeviceHostError {}

/// `DeviceHostTimeoutError` (Schema.TaggedError "DeviceHostTimeoutError").
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceHostTimeoutError {
    pub host_id: String,
    pub timeout_ms: f64,
}

impl DeviceHostTimeoutError {
    pub fn message(&self) -> String {
        format!(
            "Device host {} did not start agent tools within {} ms.",
            self.host_id, self.timeout_ms
        )
    }
}

impl std::fmt::Display for DeviceHostTimeoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for DeviceHostTimeoutError {}

/// `AgentDeviceStartError` (Schema.TaggedError "AgentDeviceStartError").
/// `reason` is one of "daemon_lock_not_directory", "daemon_registration_unproven",
/// "daemon_retirement_unconfirmed", or "command_failed".
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDeviceStartError {
    pub host_id: String,
    pub state_dir: String,
    pub exit_code: Option<i64>,
    pub reason: String,
    pub cause: Value,
}

impl AgentDeviceStartError {
    pub fn message(&self) -> String {
        let exit = match self.exit_code {
            None => String::new(),
            Some(exit_code) => format!(" (exit code {exit_code})"),
        };
        let detail = match self.reason.as_str() {
            "daemon_lock_not_directory" => {
                "Daemon registration ownership could not be verified: daemon.lock is not a directory."
            }
            "daemon_registration_unproven" => {
                "Daemon registration ownership could not be verified."
            }
            "daemon_retirement_unconfirmed" => "Daemon replacement could not be confirmed.",
            _ => "The AgentDevice startup command failed.",
        };
        let recovery = match self.reason.as_str() {
            "command_failed" => format!("Inspect daemon diagnostics in {}.", self.state_dir),
            _ => format!(
                "Inspect daemon.lock and daemon diagnostics in {}. Stop older clients and daemons with their original CLI before manually repairing retained state.",
                self.state_dir
            ),
        };
        format!("Agent tools failed to start{exit}. {detail} {recovery}")
    }
}

impl std::fmt::Display for AgentDeviceStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for AgentDeviceStartError {}

/// `DeviceHubEndpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceHubEndpoint {
    pub origin: String,
    pub token: Option<String>,
}

/// `AgentDeviceEndpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDeviceEndpoint {
    pub base_url: String,
    pub token: String,
    pub entry_path: String,
}

/// `DeviceOpenContext`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceOpenContext {
    pub workspace_root: Option<String>,
}

/// `AgentDaemonEndpoint` (Pick<AgentDeviceEndpoint, "baseUrl" | "token">).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDaemonEndpoint {
    pub base_url: String,
    pub token: String,
}

/// `AgentDeviceBinding`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDeviceBinding {
    pub base_url: String,
    pub token: String,
    pub agent_device_id: Option<String>,
    pub session: Option<String>,
    pub state_dir: Option<String>,
    pub install_directory: Option<String>,
}

/// `HubUpstream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubUpstream {
    pub url: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub protocols: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE_DIR: &str = "/tmp/agent-device-state";

    #[test]
    fn device_host_error_message() {
        let error = DeviceHostError {
            host_id: "host-1".to_string(),
            step: "starting".to_string(),
            cause: Value::Null,
        };
        assert_eq!(error.message(), "Device host host-1 failed while starting.");
        assert_eq!(
            error.to_string(),
            "Device host host-1 failed while starting."
        );
    }

    #[test]
    fn device_host_timeout_error_message() {
        let error = DeviceHostTimeoutError {
            host_id: "host-1".to_string(),
            timeout_ms: 5000.0,
        };
        assert_eq!(
            error.message(),
            "Device host host-1 did not start agent tools within 5000 ms."
        );
        let fractional = DeviceHostTimeoutError {
            host_id: "host-2".to_string(),
            timeout_ms: 250.5,
        };
        assert_eq!(
            fractional.message(),
            "Device host host-2 did not start agent tools within 250.5 ms."
        );
    }

    fn start_error(exit_code: Option<i64>, reason: &str) -> AgentDeviceStartError {
        AgentDeviceStartError {
            host_id: "host-1".to_string(),
            state_dir: STATE_DIR.to_string(),
            exit_code,
            reason: reason.to_string(),
            cause: Value::Null,
        }
    }

    #[test]
    fn agent_device_start_error_messages() {
        assert_eq!(
            start_error(Some(1), "command_failed").message(),
            "Agent tools failed to start (exit code 1). The AgentDevice startup command failed. Inspect daemon diagnostics in /tmp/agent-device-state."
        );
        assert_eq!(
            start_error(None, "daemon_lock_not_directory").message(),
            "Agent tools failed to start. Daemon registration ownership could not be verified: daemon.lock is not a directory. Inspect daemon.lock and daemon diagnostics in /tmp/agent-device-state. Stop older clients and daemons with their original CLI before manually repairing retained state."
        );
        assert_eq!(
            start_error(None, "daemon_registration_unproven").message(),
            "Agent tools failed to start. Daemon registration ownership could not be verified. Inspect daemon.lock and daemon diagnostics in /tmp/agent-device-state. Stop older clients and daemons with their original CLI before manually repairing retained state."
        );
        assert_eq!(
            start_error(Some(2), "daemon_retirement_unconfirmed").message(),
            "Agent tools failed to start (exit code 2). Daemon replacement could not be confirmed. Inspect daemon.lock and daemon diagnostics in /tmp/agent-device-state. Stop older clients and daemons with their original CLI before manually repairing retained state."
        );
    }

    #[test]
    fn endpoint_shapes() {
        let hub = DeviceHubEndpoint {
            origin: "http://127.0.0.1:4310".to_string(),
            token: None,
        };
        assert_eq!(hub.origin, "http://127.0.0.1:4310");
        assert_eq!(hub.token, None);
        let endpoint = AgentDeviceEndpoint {
            base_url: "http://127.0.0.1:4311".to_string(),
            token: "t".to_string(),
            entry_path: "/mcp".to_string(),
        };
        assert_eq!(endpoint.base_url, "http://127.0.0.1:4311");
        assert_eq!(endpoint.token, "t");
        assert_eq!(endpoint.entry_path, "/mcp");
        assert_eq!(DeviceOpenContext::default().workspace_root, None);
        let daemon = AgentDaemonEndpoint {
            base_url: endpoint.base_url.clone(),
            token: endpoint.token.clone(),
        };
        assert_eq!(daemon.base_url, "http://127.0.0.1:4311");
        let binding = AgentDeviceBinding {
            base_url: daemon.base_url.clone(),
            token: daemon.token.clone(),
            agent_device_id: Some("dev-1".to_string()),
            session: Some("s".to_string()),
            state_dir: Some("/state".to_string()),
            install_directory: Some("/install".to_string()),
        };
        assert_eq!(binding.agent_device_id.as_deref(), Some("dev-1"));
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("authorization".to_string(), "Bearer t".to_string());
        let upstream = HubUpstream {
            url: "ws://127.0.0.1:4312".to_string(),
            headers,
            protocols: vec!["mcp".to_string()],
        };
        assert_eq!(upstream.url, "ws://127.0.0.1:4312");
        assert_eq!(upstream.headers["authorization"], "Bearer t");
        assert_eq!(upstream.protocols, vec!["mcp".to_string()]);
    }
}
