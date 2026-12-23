#![allow(dead_code)]

//! `EnvironmentAuthPolicy`, ported from `apps/server/src/auth/EnvironmentAuthPolicy.ts`
//! (#1137): the auth policy a server runs under and the `ServerAuthDescriptor` it advertises.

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

/// `ServerAuthSessionMethod`s, all always on.
pub const SESSION_METHODS: [&str; 3] = [
    "browser-session-cookie",
    "bearer-access-token",
    "dpop-access-token",
];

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

/// `EnvironmentAuthPolicy.getDescriptor()`, with Node's key order.
pub fn server_auth_descriptor(config: &AuthPolicyConfig<'_>) -> Value {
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
            let descriptor = server_auth_descriptor(&AuthPolicyConfig {
                mode,
                host,
                port,
                state_dir: case["stateDir"].as_str().unwrap_or(""),
                environment_id: case["environmentId"].as_str().unwrap_or(""),
                development: case["development"] == true,
            });
            assert_eq!(descriptor, case["descriptor"], "{case}");
            // Same key order as Node, so the serialized JSON is byte-identical.
            assert_eq!(
                serde_json::to_string(&descriptor).unwrap_or_default(),
                serde_json::to_string(&case["descriptor"]).unwrap_or_default(),
                "{case}"
            );
        }
    }
}
