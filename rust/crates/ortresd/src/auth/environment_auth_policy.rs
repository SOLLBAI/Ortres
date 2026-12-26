#![allow(dead_code)]

//! Port of `apps/server/src/auth/EnvironmentAuthPolicy.ts`: the auth policy a server runs
//! under and the `ServerAuthDescriptor` it advertises.

use ortres_store::auth_sessions::SESSION_METHODS;
use serde_json::{Value, json};

use crate::auth_utils::{is_remote_reachable_host, resolve_session_cookie_name};

/// `AuthEnvironmentMaintainScope`.
pub const AUTH_ENVIRONMENT_MAINTAIN_SCOPE: &str = "environment:maintain";

/// `ServerAuthPolicy`. No server resolves to `UnsafeNoAuth`; a managed policy still names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerAuthPolicy {
    DesktopManagedLocal,
    LoopbackBrowser,
    RemoteReachable,
    UnsafeNoAuth,
}

impl ServerAuthPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DesktopManagedLocal => "desktop-managed-local",
            Self::LoopbackBrowser => "loopback-browser",
            Self::RemoteReachable => "remote-reachable",
            Self::UnsafeNoAuth => "unsafe-no-auth",
        }
    }
}

/// `resolveServerAuthPolicy`: the policy a server started in `mode` and bound to `host` runs
/// under.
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

/// `ServerAuthBootstrapMethod`s accepted under `policy`.
pub fn bootstrap_methods(mode: &str, policy: ServerAuthPolicy) -> &'static [&'static str] {
    match policy {
        ServerAuthPolicy::DesktopManagedLocal => &["desktop-bootstrap"],
        ServerAuthPolicy::RemoteReachable if mode == "desktop" => {
            &["desktop-bootstrap", "one-time-token"]
        }
        _ => &["one-time-token"],
    }
}

/// The `ServerConfig` fields the descriptor reads.
#[derive(Clone, Copy, Debug)]
pub struct AuthPolicyConfig<'a> {
    pub mode: &'a str,
    pub host: Option<&'a str>,
    pub port: u16,
    /// `config.stateDir`, the cookie's instance key.
    pub state_dir: &'a str,
    pub environment_id: &'a str,
    /// `config.devUrl !== undefined`.
    pub development: bool,
}

/// `EnvironmentAuthPolicy`.
#[derive(Clone, Debug)]
pub struct EnvironmentAuthPolicy {
    descriptor: Value,
}

impl EnvironmentAuthPolicy {
    /// The `ServerAuthDescriptor`, with Node's key order.
    pub fn get_descriptor(&self) -> &Value {
        &self.descriptor
    }
}

/// `make`: the policy is fixed for as long as the server runs.
pub fn make(config: &AuthPolicyConfig<'_>) -> EnvironmentAuthPolicy {
    EnvironmentAuthPolicy {
        descriptor: server_auth_descriptor(config),
    }
}

fn server_auth_descriptor(config: &AuthPolicyConfig<'_>) -> Value {
    let policy = resolve_server_auth_policy(config.mode, config.host);
    json!({
        "policy": policy.as_str(),
        "bootstrapMethods": bootstrap_methods(config.mode, policy),
        "sessionMethods": SESSION_METHODS,
        "serverUpdateScope": AUTH_ENVIRONMENT_MAINTAIN_SCOPE,
        "sessionCookieName": resolve_session_cookie_name(
            config.mode,
            config.port,
            config.host,
            config.state_dir,
            config.environment_id,
            config.development,
        ),
    })
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn matches_node_for_every_recorded_config() {
        let raw = include_str!("../../../../fixtures/auth/environment-auth.json");
        let fixture: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        let cases = fixture["policy"].as_array().cloned().unwrap_or_default();
        assert!(cases.len() > 70, "fixture has {} cases", cases.len());
        for case in &cases {
            let mode = case["mode"].as_str().unwrap_or("");
            let host = case["host"].as_str();
            let Ok(port) = u16::try_from(case["port"].as_u64().unwrap_or(0)) else {
                panic!("bad port in {case}");
            };
            assert_eq!(
                resolve_server_auth_policy(mode, host).as_str(),
                case["resolved"].as_str().unwrap_or(""),
                "{case}"
            );
            let policy = make(&AuthPolicyConfig {
                mode,
                host,
                port,
                state_dir: case["stateDir"].as_str().unwrap_or(""),
                environment_id: case["environmentId"].as_str().unwrap_or(""),
                development: case["development"] == true,
            });
            let descriptor = policy.get_descriptor();
            assert_eq!(*descriptor, case["descriptor"], "{case}");
            // Same key order as Node, so the serialized JSON is byte-identical.
            assert_eq!(
                serde_json::to_string(descriptor).unwrap_or_default(),
                serde_json::to_string(&case["descriptor"]).unwrap_or_default(),
                "{case}"
            );
        }
    }
    fn descriptor(mode: &str, host: Option<&str>, port: u16) -> Value {
        make(&AuthPolicyConfig {
            mode,
            host,
            port,
            state_dir: "/tmp/t3-auth-policy-test/userdata",
            environment_id: "environment-1",
            development: false,
        })
        .get_descriptor()
        .clone()
    }

    #[test]
    fn keeps_desktop_cookies_port_scoped_on_the_port_a_second_instance_lands_on() {
        let descriptor = descriptor("desktop", None, 3774);
        assert_eq!(descriptor["sessionCookieName"], "t3_session_3774");
    }

    #[test]
    fn uses_remote_reachable_policy_for_desktop_mode_when_bound_beyond_loopback() {
        let descriptor = descriptor("desktop", Some("0.0.0.0"), 0);
        assert_eq!(descriptor["policy"], "remote-reachable");
        assert_eq!(
            descriptor["bootstrapMethods"],
            json!(["desktop-bootstrap", "one-time-token"])
        );
    }

    #[test]
    fn uses_loopback_browser_policy_for_loopback_web_hosts() {
        let descriptor = descriptor("web", Some("127.0.0.1"), 3773);
        assert_eq!(descriptor["policy"], "loopback-browser");
        assert_eq!(descriptor["bootstrapMethods"], json!(["one-time-token"]));
        assert_eq!(descriptor["serverUpdateScope"], "environment:maintain");
        let cookie = descriptor["sessionCookieName"].as_str().unwrap_or_default();
        let instance = cookie.strip_prefix("t3_session_3773_").unwrap_or_default();
        assert!(
            instance.len() == 12
                && instance
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "{cookie}"
        );
    }
}
