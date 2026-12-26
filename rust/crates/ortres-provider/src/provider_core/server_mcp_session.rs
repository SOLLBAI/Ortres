use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub const MCP_TOOL_EXPOSURE_HEADER: &str = "t3-tool-exposure";

type PendingWakeFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

#[derive(Clone)]
pub struct McpProviderSessionConfig {
    pub environment_id: String,
    pub thread_id: String,
    pub provider_session_id: String,
    pub provider_instance_id: String,
    pub project_id: Option<String>,
    pub agent_profile_id: Option<String>,
    pub endpoint: String,
    pub authorization_header: String,
    pub browser_tools_available: bool,
    pub capabilities: Option<HashSet<String>>,
    pub agent_device_environment: Option<HashMap<String, String>>,
    pub inference_gateway: Option<InferenceGatewayCredential>,
    pub has_pending_wake: Option<PendingWakeFn>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct InferenceGatewayCredential {
    pub server_id: String,
    pub base_url: String,
    pub token: String,
}

impl fmt::Debug for InferenceGatewayCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InferenceGatewayCredential")
            .field("server_id", &self.server_id)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

pub fn with_agent_device_environment(
    base: HashMap<String, String>,
    config: Option<&McpProviderSessionConfig>,
) -> HashMap<String, String> {
    let Some(extra) = config.and_then(|config| config.agent_device_environment.as_ref()) else {
        return base;
    };
    let separator = extra
        .get("PATH_SEPARATOR")
        .map(String::as_str)
        .unwrap_or(":");
    let base_path = base.get("PATH").or_else(|| base.get("Path")).cloned();
    let shim_dir = extra.get("PATH").filter(|value| !value.is_empty()).cloned();
    let mut environment = base;
    for (key, value) in extra {
        if key == "PATH" || key == "PATH_SEPARATOR" {
            continue;
        }
        environment.insert(key.clone(), value.clone());
    }
    if let Some(shim_dir) = shim_dir {
        let path = match base_path {
            Some(base_path) if !base_path.is_empty() => {
                format!("{shim_dir}{separator}{base_path}")
            }
            _ => shim_dir,
        };
        environment.insert("PATH".to_owned(), path);
    }
    environment
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config_with_device_environment(
        environment: HashMap<String, String>,
    ) -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: String::new(),
            thread_id: String::new(),
            provider_session_id: String::new(),
            provider_instance_id: String::new(),
            project_id: None,
            agent_profile_id: None,
            endpoint: String::new(),
            authorization_header: String::new(),
            browser_tools_available: false,
            capabilities: None,
            agent_device_environment: Some(environment),
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn a_gateway_credential_keeps_its_token_out_of_debug_output() {
        let credential = InferenceGatewayCredential {
            server_id: "server-1".to_owned(),
            base_url: "http://127.0.0.1:9000/inference/server-1/v1".to_owned(),
            token: "fixture-gateway".to_owned(),
        };
        let text = format!("{credential:?}");
        assert!(text.contains("server-1"));
        assert!(!text.contains("fixture-gateway"));
    }

    #[test]
    fn preserves_provider_credentials_and_commands_while_routing_devices_to_the_owned_daemon() {
        let base = map(&[
            ("PATH", "/provider/bin:/usr/bin"),
            ("PROVIDER_KEY", "fixture"),
        ]);
        let config = config_with_device_environment(map(&[
            ("PATH", "/t3/device/bin"),
            ("PATH_SEPARATOR", ":"),
            ("AGENT_DEVICE_DAEMON_BASE_URL", "http://127.0.0.1:9000"),
            ("AGENT_DEVICE_DAEMON_AUTH_TOKEN", "fixture-device"),
        ]));
        assert_eq!(
            with_agent_device_environment(base, Some(&config)),
            map(&[
                ("PATH", "/t3/device/bin:/provider/bin:/usr/bin"),
                ("PROVIDER_KEY", "fixture"),
                ("AGENT_DEVICE_DAEMON_BASE_URL", "http://127.0.0.1:9000"),
                ("AGENT_DEVICE_DAEMON_AUTH_TOKEN", "fixture-device"),
            ])
        );
    }

    #[test]
    fn does_not_grant_cli_access_when_device_access_was_not_supplied() {
        let environment = map(&[("PATH", "/usr/bin"), ("PROVIDER_KEY", "fixture")]);
        assert_eq!(
            with_agent_device_environment(environment.clone(), None),
            environment
        );
        let empty = config_with_device_environment(HashMap::new());
        assert_eq!(
            with_agent_device_environment(environment.clone(), Some(&empty)),
            environment
        );
    }
}
