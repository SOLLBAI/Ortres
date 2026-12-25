#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuthPolicy.ts`.

use serde_json::{Value, json};

use crate::auth_policy::{AUTH_ENVIRONMENT_MAINTAIN_SCOPE, SESSION_METHODS, ServerAuthPolicy};
use crate::auth_utils::{is_remote_reachable_host, resolve_session_cookie_name};
use crate::server_environment::ServerEnvironmentIdentity;

/// The `ServerConfig.ServerConfig["Service"]` fields the policy reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentAuthPolicyConfig {
    pub mode: String,
    pub host: Option<String>,
    pub port: u16,
    pub state_dir: String,
    pub dev_url: Option<String>,
}

/// `EnvironmentAuthPolicy`: the auth policy and `ServerAuthDescriptor` a server advertises.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvironmentAuthPolicy {
    descriptor: Value,
}

impl EnvironmentAuthPolicy {
    /// `getDescriptor`.
    pub fn get_descriptor(&self) -> Value {
        self.descriptor.clone()
    }
}

/// `resolveServerAuthPolicy`: the policy a server started with `mode` and `host` runs under.
pub fn resolve_server_auth_policy(mode: &str, host: Option<&str>) -> ServerAuthPolicy {
    if is_remote_reachable_host(host) {
        return ServerAuthPolicy::RemoteReachable;
    }
    if mode == "desktop" {
        ServerAuthPolicy::DesktopManagedLocal
    } else {
        ServerAuthPolicy::LoopbackBrowser
    }
}

/// `make`: the auth policy service for `config` and the server's environment identity.
pub fn make(
    config: &EnvironmentAuthPolicyConfig,
    identity: &ServerEnvironmentIdentity,
) -> EnvironmentAuthPolicy {
    let policy = resolve_server_auth_policy(&config.mode, config.host.as_deref());
    let bootstrap_methods: Vec<&str> = match policy {
        ServerAuthPolicy::DesktopManagedLocal => vec!["desktop-bootstrap"],
        ServerAuthPolicy::RemoteReachable if config.mode == "desktop" => {
            vec!["desktop-bootstrap", "one-time-token"]
        }
        _ => vec!["one-time-token"],
    };
    let environment_id = identity.get_environment_id();
    let descriptor = json!({
        "policy": policy.as_str(),
        "bootstrapMethods": bootstrap_methods,
        "sessionMethods": SESSION_METHODS,
        "serverUpdateScope": AUTH_ENVIRONMENT_MAINTAIN_SCOPE,
        "sessionCookieName": resolve_session_cookie_name(
            &config.mode,
            config.port,
            config.host.as_deref(),
            &config.state_dir,
            &environment_id,
            config.dev_url.is_some(),
        ),
    });
    EnvironmentAuthPolicy { descriptor }
}

/// `layer`: the service value of [`make`].
pub fn layer(
    config: &EnvironmentAuthPolicyConfig,
    identity: &ServerEnvironmentIdentity,
) -> EnvironmentAuthPolicy {
    make(config, identity)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::server_environment::{ServerConfig as ServerEnvironmentConfig, layer_identity};

    async fn environment_auth_policy(
        mode: &str,
        host: Option<&str>,
        port: u16,
    ) -> EnvironmentAuthPolicy {
        let base_dir = tempfile::Builder::new()
            .prefix("t3-auth-policy-test-")
            .tempdir()
            .expect("temp dir");
        let state_dir_path = base_dir.path().join("userdata");
        std::fs::create_dir_all(&state_dir_path).expect("state dir");
        let state_dir = state_dir_path.to_string_lossy().into_owned();
        let server_environment_config = ServerEnvironmentConfig {
            environment_id_path: format!("{state_dir}/environment-id"),
            state_dir: state_dir.clone(),
            cwd: std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            mode: mode.to_owned(),
            db_path: format!("{state_dir}/statev2.sqlite"),
            desktop_app_update: None,
            desktop_host_control_fd: None,
        };
        let identity = layer_identity(&server_environment_config)
            .await
            .expect("environment identity");
        layer(
            &EnvironmentAuthPolicyConfig {
                mode: mode.to_owned(),
                host: host.map(str::to_owned),
                port,
                state_dir,
                dev_url: None,
            },
            &identity,
        )
    }

    #[tokio::test]
    async fn keeps_desktop_cookies_port_scoped_on_the_port_a_second_instance_lands_on() {
        let policy = environment_auth_policy("desktop", None, 3774).await;
        let descriptor = policy.get_descriptor();

        assert_eq!(
            descriptor["sessionCookieName"],
            json!("t3_session_3774"),
            "descriptor: {descriptor}"
        );
    }

    #[tokio::test]
    async fn uses_remote_reachable_policy_for_desktop_mode_when_bound_beyond_loopback() {
        let policy = environment_auth_policy("desktop", Some("0.0.0.0"), 0).await;
        let descriptor = policy.get_descriptor();

        assert_eq!(descriptor["policy"], json!("remote-reachable"));
        assert_eq!(
            descriptor["bootstrapMethods"],
            json!(["desktop-bootstrap", "one-time-token"])
        );
    }

    #[tokio::test]
    async fn uses_loopback_browser_policy_for_loopback_web_hosts() {
        let policy = environment_auth_policy("web", Some("127.0.0.1"), 3773).await;
        let descriptor = policy.get_descriptor();

        assert_eq!(descriptor["policy"], json!("loopback-browser"));
        assert_eq!(descriptor["bootstrapMethods"], json!(["one-time-token"]));
        assert_eq!(
            descriptor["serverUpdateScope"],
            json!("environment:maintain")
        );
        let cookie = descriptor["sessionCookieName"]
            .as_str()
            .expect("sessionCookieName");
        let suffix = cookie
            .strip_prefix("t3_session_3773_")
            .expect("loopback cookie prefix");
        assert_eq!(suffix.len(), 12, "cookie: {cookie}");
        assert!(
            suffix
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "cookie: {cookie}"
        );
    }
}
