//! Who may reach the app's own server: the choice on the Access page
//! (apps/desktop/src/backend/DesktopServerExposure.ts).

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The names the Electron app gives these choices.
pub const MODE_PREFERENCE: &str = "serverExposureMode";
pub const SERVE_PREFERENCE: &str = "tailscaleServeEnabled";
pub const SERVE_PORT_PREFERENCE: &str = "tailscaleServePort";
const NETWORK: &str = "network-accessible";
const LOCAL: &str = "local-only";
pub const DEFAULT_SERVE_PORT: u16 = 443;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Exposure {
    /// Other devices on the network may connect.
    pub network: bool,
    pub serve: bool,
    pub serve_port: u16,
}

impl Default for Exposure {
    fn default() -> Self {
        Self {
            network: false,
            serve: false,
            serve_port: DEFAULT_SERVE_PORT,
        }
    }
}

impl Exposure {
    /// Anything that is not exactly what this app saves leaves the server to this computer.
    pub fn saved(preferences: &Value) -> Self {
        let network = preferences[MODE_PREFERENCE] == NETWORK;
        let port = match &preferences[SERVE_PORT_PREFERENCE] {
            Value::Null => Some(DEFAULT_SERVE_PORT),
            port => port.as_u64().and_then(|port| u16::try_from(port).ok()),
        };
        let port = port.filter(|port| *port > 0);
        Self {
            network,
            serve: preferences[SERVE_PREFERENCE] == true && port.is_some(),
            serve_port: port.unwrap_or(DEFAULT_SERVE_PORT),
        }
    }

    pub fn preferences(self) -> [(&'static str, Value); 3] {
        let mode = if self.network { NETWORK } else { LOCAL };
        [
            (MODE_PREFERENCE, mode.into()),
            (SERVE_PREFERENCE, self.serve.into()),
            (SERVE_PORT_PREFERENCE, self.serve_port.into()),
        ]
    }

    /// Where the server listens. The app itself always talks to it over loopback.
    pub fn host(self) -> Ipv4Addr {
        if self.network {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        }
    }

    /// Other devices save the address, so it should stay the same over starts.
    pub fn wants_fixed_port(self) -> bool {
        self.network || self.serve
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::{Map, json};

    use super::*;

    #[test]
    fn a_saved_choice_comes_back() {
        for exposure in [
            Exposure::default(),
            Exposure {
                network: true,
                serve: false,
                serve_port: 443,
            },
            Exposure {
                network: true,
                serve: true,
                serve_port: 8443,
            },
            Exposure {
                network: false,
                serve: true,
                serve_port: 10_000,
            },
        ] {
            let saved: Map<String, Value> = exposure
                .preferences()
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect();
            let text = Value::Object(saved).to_string();
            let read: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(Exposure::saved(&read), exposure);
        }
    }

    #[test]
    fn a_damaged_choice_is_local_only() {
        let local = Exposure::default();
        for damaged in [
            Value::Null,
            json!({}),
            json!({ "serverExposureMode": true }),
            json!({ "serverExposureMode": "Network-Accessible" }),
            json!({ "tailscaleServeEnabled": "true" }),
            json!({ "tailscaleServeEnabled": true, "tailscaleServePort": 0 }),
            json!({ "tailscaleServeEnabled": true, "tailscaleServePort": 70_000 }),
            json!({ "tailscaleServeEnabled": true, "tailscaleServePort": "443" }),
        ] {
            assert_eq!(Exposure::saved(&damaged), local, "{damaged}");
        }
    }
}
