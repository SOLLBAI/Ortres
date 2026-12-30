//! `apps/server/src/startupAccess.ts`: where other devices reach this server, and what `t3 serve`
//! prints about it.

use ortres_shared::host_classification::{
    format_host_for_url, is_shared_address_space_host, is_wildcard_host,
};
use ortres_shared::qr_code::{QrCode, QrCodeEcc};
use ortres_shared::remote::{build_pairing_app_link, set_pairing_token_on_url};
use reqwest::Url;

use crate::direct_endpoints::{
    NetworkInterfacesMap, is_loopback_host, is_virtual_interface, is_windows_host_adapter_mac,
};
use crate::net::is_private_network_address;

const QR_MARGIN: i32 = 2;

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
    let entries: Vec<_> = interfaces
        .iter()
        .filter(|(name, _)| !(is_private_only && is_virtual_interface(name, platform)))
        .flat_map(|(_, entries)| entries)
        .filter(|entry| !entry.internal)
        .collect();
    let reaches_devices = |address: &str, mac: &str| {
        let is_private = address.parse().is_ok_and(is_private_network_address);
        is_private && !(platform == "win32" && is_windows_host_adapter_mac(mac))
    };
    let ipv4: Vec<_> = entries
        .iter()
        .filter(|entry| entry.family == "IPv4")
        .filter(|entry| !is_private_only || reaches_devices(&entry.address, &entry.mac))
        .collect();
    // A tailnet address reaches fewer devices than the one of the local network.
    let nearest = ipv4
        .iter()
        .find(|entry| is_private_only && !is_shared_address_space_host(&entry.address));
    if let Some(entry) = nearest.or_else(|| ipv4.first()) {
        return entry.address.clone();
    }
    if is_private_only {
        return loopback();
    }
    let ipv6 = entries.iter().find(|entry| entry.family == "IPv6");
    ipv6.map_or_else(loopback, |entry| plain(&entry.address))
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
