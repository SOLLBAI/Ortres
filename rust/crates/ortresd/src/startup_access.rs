//! `apps/server/src/startupAccess.ts`: where other devices reach this server, and what `t3 serve`
//! prints about it.

use ortres_shared::host_classification::{
    format_host_for_url, is_shared_address_space_host, is_wildcard_host,
};
use ortres_shared::qr_code::{QrCode, QrCodeEcc};
use ortres_shared::remote::{build_pairing_app_link, set_pairing_token_on_url};
use reqwest::Url;

use crate::direct_endpoints::{
    NetworkInterfaceInfo, NetworkInterfacesMap, is_loopback_host, is_virtual_interface,
    is_windows_host_adapter_mac,
};
use crate::net::is_private_network_address;

const QR_MARGIN: i32 = 2;

fn is_link_local_address(address: &str) -> bool {
    let plain = address
        .strip_prefix('[')
        .and_then(|address| address.strip_suffix(']'))
        .unwrap_or(address);
    match plain.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(address)) => address.is_link_local(),
        Ok(std::net::IpAddr::V6(address)) => address.segments()[0] & 0xffc0 == 0xfe80,
        Err(_) => false,
    }
}

fn is_tunnel_interface(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    ["tun", "utun", "wg", "ppp", "tap", "ipsec", "vpn"]
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
}

/// `resolveHeadlessConnectionHost`: the address that other devices reach this server at.
pub fn resolve_headless_connection_host(
    host: Option<&str>,
    interfaces: &NetworkInterfacesMap,
    is_private_only: bool,
    platform: &str,
) -> String {
    let plain = |host: &str| {
        let inner = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'));
        inner.unwrap_or(host).to_owned()
    };
    let loopback = || match host.map(plain).as_deref() {
        Some("::") => "::1".to_owned(),
        _ => "127.0.0.1".to_owned(),
    };
    let Some(host) = host.filter(|host| !host.is_empty()) else {
        return loopback();
    };
    if !is_wildcard_host(Some(host)) {
        return plain(host);
    }
    let entries: Vec<(&str, &NetworkInterfaceInfo)> = interfaces
        .iter()
        .filter(|(name, _)| !(is_private_only && is_virtual_interface(name, platform)))
        .flat_map(|(name, entries)| entries.iter().map(move |entry| (name.as_str(), entry)))
        .filter(|(_, entry)| !entry.internal)
        .collect();
    let reaches_devices = |address: &str, mac: &str| {
        let is_private = address.parse().is_ok_and(is_private_network_address);
        is_private && !(platform == "win32" && is_windows_host_adapter_mac(mac))
    };
    let ipv4: Vec<_> = entries
        .iter()
        .filter(|(_, entry)| entry.family == "IPv4")
        .filter(|(_, entry)| !is_private_only || reaches_devices(&entry.address, &entry.mac))
        .copied()
        .collect();
    // A listener on an IPv4 wildcard cannot serve an IPv6 address. Link-local addresses do not
    // route off the link, and virtual or tunnel interfaces usually reach fewer devices than the
    // machine's own NIC; both are kept as a last resort rather than dropping to loopback.
    let routable_ipv4: Vec<_> = ipv4
        .iter()
        .filter(|entry| !is_link_local_address(&entry.1.address))
        .copied()
        .collect();
    let external_ipv4 = if routable_ipv4.is_empty() {
        &ipv4
    } else {
        &routable_ipv4
    };
    let nearest = external_ipv4
        .iter()
        .enumerate()
        .min_by_key(|(index, (name, entry))| {
            let virtual_interface =
                is_virtual_interface(name, platform) || is_tunnel_interface(name);
            let shared = is_shared_address_space_host(&entry.address);
            let private = entry.address.parse().is_ok_and(is_private_network_address);
            let rank = if virtual_interface {
                3
            } else if shared {
                2
            } else if private {
                0
            } else {
                1
            };
            (rank, shared, *index)
        });
    if let Some((_, (_, entry))) = nearest {
        return entry.address.clone();
    }
    if is_private_only {
        return loopback();
    }
    let ipv6: Vec<_> = entries
        .iter()
        .filter(|(_, entry)| entry.family == "IPv6")
        .copied()
        .collect();
    let nearest_ipv6 = ipv6
        .iter()
        .enumerate()
        .min_by_key(|(index, (name, entry))| {
            (
                is_link_local_address(&entry.address),
                is_virtual_interface(name, platform) || is_tunnel_interface(name),
                *index,
            )
        });
    nearest_ipv6.map_or_else(loopback, |(_, (_, entry))| plain(&entry.address))
}

/// `resolveHeadlessConnectionString`.
pub fn resolve_headless_connection_string(
    host: Option<&str>,
    port: u16,
    interfaces: &NetworkInterfacesMap,
    is_private_only: bool,
    is_mtls: bool,
    platform: &str,
) -> String {
    let host = resolve_headless_connection_host(host, interfaces, is_private_only, platform);
    let scheme = if is_mtls { "https" } else { "http" };
    format!("{scheme}://{}:{port}", format_host_for_url(&host))
}

/// `renderTerminalQrCode`.
pub fn render_terminal_qr_code(text: &str) -> Result<String, String> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).map_err(|error| error.to_string())?;
    let rows = (-QR_MARGIN..code.size() + QR_MARGIN).step_by(2).map(|y| {
        let cells = (-QR_MARGIN..code.size() + QR_MARGIN).map(|x| {
            match (code.get_module(x, y), code.get_module(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            }
        });
        cells.collect::<String>()
    });
    Ok(rows.collect::<Vec<_>>().join("\n"))
}

/// `formatHeadlessServeOutput`, with `buildPairingUrl`. It holds the token: for stdout only.
pub fn format_headless_serve_output(
    connection_string: &str,
    token: &str,
) -> Result<String, String> {
    let mut url = Url::parse(connection_string).map_err(|error| error.to_string())?;
    let is_https = url.scheme() == "https";
    let is_loopback = is_loopback_host(url.host_str());
    url.set_path("/pair");
    let pairing_url = set_pairing_token_on_url(&url, token).to_string();
    let mut lines = vec![
        "Ortres server is ready.".to_owned(),
        format!("Connection string: {connection_string}"),
        format!("Token: {token}"),
        format!("Pairing URL: {pairing_url}"),
        format!("App link: {}", build_pairing_app_link(&pairing_url)),
    ];
    if is_https {
        lines.extend([
            String::new(),
            "Transport: local mTLS (TLS 1.3 mutual authentication). Issue client certs with `t3 auth mtls issue`.".to_owned(),
        ]);
    } else if !is_loopback {
        lines.extend([
            String::new(),
            "Warning: this address uses plain HTTP. Anyone on the same network can read the"
                .to_owned(),
            "token and control this machine. Use it over a VPN or tailnet you trust.".to_owned(),
        ]);
    }
    lines.extend([
        String::new(),
        render_terminal_qr_code(&pairing_url)?,
        String::new(),
    ]);
    Ok(lines.join("\n"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;
    use crate::direct_endpoints::NetworkInterfaceInfo;

    const NODE: &str = include_str!("../../../fixtures/golden/startup_access/node.json");

    fn interfaces(recorded: &Value) -> NetworkInterfacesMap {
        let entry = |entry: &Value| {
            let text = |name: &str| entry[name].as_str().unwrap().to_owned();
            NetworkInterfaceInfo {
                address: text("address"),
                netmask: String::new(),
                family: text("family"),
                mac: text("mac"),
                internal: entry["internal"].as_bool().unwrap(),
                cidr: None,
                scopeid: None,
            }
        };
        let recorded = recorded.as_object().unwrap().iter();
        recorded
            .map(|(name, entries)| {
                let entries = entries.as_array().unwrap().iter().map(entry).collect();
                (name.clone(), entries)
            })
            .collect()
    }

    fn listed(entries: &[(&str, &str)]) -> NetworkInterfacesMap {
        let mut interfaces = NetworkInterfacesMap::default();
        for (name, address) in entries {
            interfaces
                .entry((*name).to_owned())
                .or_default()
                .push(NetworkInterfaceInfo {
                    address: (*address).to_owned(),
                    netmask: String::new(),
                    family: if address.contains(':') {
                        "IPv6"
                    } else {
                        "IPv4"
                    }
                    .to_owned(),
                    mac: "3c:22:fb:12:34:56".to_owned(),
                    internal: false,
                    cidr: None,
                    scopeid: None,
                });
        }
        interfaces
    }

    #[test]
    fn prefers_routable_physical_addresses_over_link_local_and_tunnels() {
        let host = |interfaces: NetworkInterfacesMap| {
            resolve_headless_connection_host(Some("0.0.0.0"), &interfaces, false, "linux")
        };
        assert_eq!(
            host(listed(&[
                ("link", "169.254.83.10"),
                ("Wi-Fi", "192.168.1.5"),
            ])),
            "192.168.1.5"
        );
        assert_eq!(
            host(listed(&[("utun3", "10.8.0.5"), ("Wi-Fi", "192.168.1.5"),])),
            "192.168.1.5"
        );
        assert_eq!(
            host(listed(&[("tailscale0", "100.101.102.103")])),
            "100.101.102.103"
        );
        assert_eq!(
            resolve_headless_connection_host(
                Some("::"),
                &listed(&[("eth0", "fe80::1c2:3ff:fe04:506"), ("eth0", "2001:db8::5"),]),
                false,
                "linux",
            ),
            "2001:db8::5"
        );
        assert_eq!(
            host(listed(&[
                ("eth0", "169.254.83.10"),
                ("eth0", "2001:db8::5"),
            ])),
            "169.254.83.10"
        );
    }

    #[test]
    fn prints_what_node_prints() {
        let cases: Vec<Value> = serde_json::from_str(NODE).unwrap();
        assert_eq!(cases.len(), 8);
        for case in cases {
            let connection_string = resolve_headless_connection_string(
                case["host"].as_str(),
                u16::try_from(case["port"].as_u64().unwrap()).unwrap(),
                &interfaces(&case["interfaces"]),
                case["privateNetworkOnly"].as_bool().unwrap(),
                case["mtls"].as_bool().unwrap(),
                "linux",
            );
            let token = case["token"].as_str().unwrap();
            let output = format_headless_serve_output(&connection_string, token).unwrap();
            assert_eq!(output, case["output"].as_str().unwrap(), "{}", case["name"]);
        }
    }
}
