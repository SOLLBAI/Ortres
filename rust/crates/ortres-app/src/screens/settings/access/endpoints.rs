//! The addresses other devices can use (`DesktopServerExposure.getAdvertisedEndpoints`), from
//! what the server says it is bound to.

use serde_json::Value;

use crate::app::local_server::{DEFAULT_SERVE_PORT, Exposure};

use super::copy;

/// `endpointDefaultPreferenceKey`
const LOOPBACK_KEY: &str = "desktop-core:loopback:http";
const LAN_KEY: &str = "desktop-core:lan:http";
const TAILSCALE_IP_KEY: &str = "tailscale:ip:http";
const HTTPS_KEY: &str = "tailscale:magicdns:https";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Loopback,
    Lan,
    TailscaleIp,
    TailscaleHttps,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub kind: Kind,
    pub key: String,
    pub url: String,
    pub available: bool,
}

impl Endpoint {
    pub fn label(&self) -> &'static str {
        match self.kind {
            Kind::Loopback => copy::THIS_MACHINE_ENDPOINT,
            Kind::Lan => copy::LOCAL_NETWORK,
            Kind::TailscaleIp => copy::TAILSCALE_IP,
            Kind::TailscaleHttps => copy::TAILSCALE_HTTPS,
        }
    }
}

/// `buildTailscaleHttpsBaseUrl`
pub fn https_url(dns_name: &str, port: u16) -> String {
    if port == DEFAULT_SERVE_PORT {
        format!("https://{dns_name}")
    } else {
        format!("https://{dns_name}:{port}")
    }
}

/// `direct` is the server's `directEndpoints`, `local` the address this app uses.
pub fn endpoints(
    exposure: Exposure,
    local: Option<&str>,
    direct: &Value,
    dns_name: Option<&str>,
) -> Vec<Endpoint> {
    let direct: Vec<(&str, &str)> = direct
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|it| {
            let url = it["httpBaseUrl"].as_str()?.trim_end_matches('/');
            Some((it["kind"].as_str()?, url))
        })
        .collect();
    let mut found = Vec::new();
    let mut add = |kind, key: String, url: String, available| {
        found.push(Endpoint {
            kind,
            key,
            url,
            available,
        });
    };
    if exposure.network {
        if let Some(local) = local {
            let local = local.trim_end_matches('/').to_owned();
            add(Kind::Loopback, LOOPBACK_KEY.to_owned(), local, true);
        }
        let mut seen = [false; 2];
        for (kind, url) in direct.iter().filter(|(_, url)| url.starts_with("http://")) {
            let (kind, first, slot) = if *kind == "tailnet" {
                (Kind::TailscaleIp, TAILSCALE_IP_KEY, 1)
            } else {
                (Kind::Lan, LAN_KEY, 0)
            };
            // One key names the first of a kind, as in the web app; each further one its own.
            let key = if std::mem::replace(&mut seen[slot], true) {
                format!("{first}:{url}")
            } else {
                first.to_owned()
            };
            add(kind, key, (*url).to_owned(), true);
        }
    }
    if let Some(dns_name) = dns_name {
        let url = https_url(dns_name, exposure.serve_port);
        // The server lists it only once it answers there.
        let available = exposure.serve
            && direct
                .iter()
                .any(|(_, known)| known.eq_ignore_ascii_case(&url));
        add(Kind::TailscaleHttps, HTTPS_KEY.to_owned(), url, available);
    }
    found
}

/// `selectPairingEndpoint`, network addresses before the Tailscale HTTPS one.
pub fn default_of<'a>(endpoints: &'a [Endpoint], saved: Option<&str>) -> Option<&'a Endpoint> {
    let pick = |https: bool| {
        let mut found = endpoints
            .iter()
            .filter(move |it| it.available && (it.kind == Kind::TailscaleHttps) == https);
        let saved = found.clone().find(|it| Some(it.key.as_str()) == saved);
        saved
            .or_else(|| found.clone().find(|it| it.kind == Kind::Lan))
            .or_else(|| found.find(|it| it.kind != Kind::Loopback))
    };
    pick(false).or_else(|| pick(true))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    fn direct() -> Value {
        json!([
            { "kind": "lan", "httpBaseUrl": "http://192.168.1.7:3773/" },
            { "kind": "tailnet", "httpBaseUrl": "http://100.64.0.2:3773/" },
            { "kind": "tailnet", "httpBaseUrl": "https://desk.tail.ts.net:8443/" },
        ])
    }

    #[test]
    fn lists_what_the_server_is_bound_to() {
        let exposure = Exposure {
            network: true,
            serve: true,
            serve_port: 8443,
        };
        let local = Some("http://127.0.0.1:3773");
        let found = endpoints(exposure, local, &direct(), Some("desk.tail.ts.net"));
        let urls: Vec<&str> = found.iter().map(|it| it.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "http://127.0.0.1:3773",
                "http://192.168.1.7:3773",
                "http://100.64.0.2:3773",
                "https://desk.tail.ts.net:8443",
            ]
        );
        assert!(found.iter().all(|it| it.available));
        let chosen = |saved| default_of(&found, saved).map(|it| it.url.as_str());
        assert_eq!(chosen(None), Some("http://192.168.1.7:3773"));
        assert_eq!(
            chosen(Some(TAILSCALE_IP_KEY)),
            Some("http://100.64.0.2:3773")
        );
        // As on the web, a network address comes first.
        assert_eq!(chosen(Some(HTTPS_KEY)), Some("http://192.168.1.7:3773"));
    }

    #[test]
    fn a_local_server_offers_only_a_working_https_address() {
        let local = Some("http://127.0.0.1:1");
        let none = Exposure::default();
        assert_eq!(endpoints(none, local, &direct(), None), []);
        let off = endpoints(none, local, &direct(), Some("desk.tail.ts.net"));
        assert!(!off[0].available);
        assert_eq!(default_of(&off, None), None);
        let serve = Exposure {
            serve: true,
            serve_port: 8443,
            ..none
        };
        let on = endpoints(serve, local, &direct(), Some("desk.tail.ts.net"));
        assert_eq!(on.len(), 1);
        assert_eq!(
            default_of(&on, None).unwrap().url,
            "https://desk.tail.ts.net:8443"
        );
    }
}
