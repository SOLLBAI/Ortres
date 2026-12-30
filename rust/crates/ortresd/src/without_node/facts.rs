//! What Node says of its own process and machine, said for this one.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ortres_shared::host_process;
use serde_json::{Value, json};
use sysinfo::Networks;

use super::options::Options;
use crate::direct_endpoints::{NetworkInterfaceInfo, NetworkInterfacesMap};
use crate::forge::tailscale::tailscale::DEFAULT_TAILSCALE_SERVE_PORT;

/// Releases write the version of the app there.
const PACKAGE: &str = include_str!("../../../../../apps/server/package.json");

pub fn app_version() -> Option<String> {
    let package: Value = serde_json::from_str(PACKAGE).ok()?;
    Some(package["version"].as_str()?.to_owned())
}

/// `serverFacts` of OrtresdServerConfig.ts.
pub fn server_facts(options: &Options) -> Value {
    let arguments = host_process::arguments();
    json!({
        "mode": options.mode.name(),
        "development": false,
        "tailscaleServeEnabled": options.tailscale_serve_port.is_some(),
        "tailscaleServePort": options.tailscale_serve_port.unwrap_or(DEFAULT_TAILSCALE_SERVE_PORT),
        // The channel to the desktop app that an update needs is not here.
        "desktopAppUpdate": false,
        // That browser runs in Node. A desktop app then uses its own.
        "serverBrowser": false,
        // So does the engine for speech. The cloud providers are offered beside it.
        "speechEngine": false,
        "version": app_version(),
        "architecture": host_process::architecture(),
        "process": {
            "executablePath": host_process::executable_path(),
            "arguments": arguments.get(..2).unwrap_or(&arguments),
            // As Node's single executable, this program is started without a script.
            "isExecutable": true,
            "invokedAs": host_process::invoked_as(),
            "workingDirectory": host_process::working_directory(),
            "homeDirectory": host_process::home_directory(),
        },
    })
}

/// The locale of `new Intl.Collator()`, which ICU takes from the system.
pub fn collation_locale() -> String {
    #[cfg(windows)]
    let system = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey("Control Panel\\International")
        .and_then(|key| key.get_value::<String, _>("LocaleName"))
        .ok();
    #[cfg(not(windows))]
    let system = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty());
    language_tag(&system.unwrap_or_default())
}

/// `vi_VN.UTF-8` as `vi-VN`. V8 reads no locale, `C` and `POSIX` as American English.
fn language_tag(system: &str) -> String {
    let tag = system.split(['.', '@']).next().unwrap_or_default();
    match tag {
        "" | "C" | "POSIX" => "en-US".to_owned(),
        tag => tag.replace('_', "-"),
    }
}

/// `os.networkInterfaces()`, by name as the system's order is not known here. On Windows those
/// without a hardware address, such as the loopback and Tailscale's, are missing.
pub fn network_interfaces() -> NetworkInterfacesMap {
    let networks = Networks::new_with_refreshed_list();
    let by_name: BTreeMap<_, _> = networks.list().iter().collect();
    by_name
        .into_iter()
        .filter(|(_, network)| !network.ip_networks().is_empty())
        .map(|(name, network)| {
            let mac = network.mac_address().to_string();
            let entries = network.ip_networks().iter();
            let entries = entries.map(|ip| interface(ip.addr, ip.prefix, &mac));
            (name.clone(), entries.collect())
        })
        .collect()
}

fn interface(address: IpAddr, prefix: u8, mac: &str) -> NetworkInterfaceInfo {
    let prefix_bits = u32::from(prefix);
    let (family, netmask) = match address {
        IpAddr::V4(_) => {
            let host_bits = 32_u32.saturating_sub(prefix_bits);
            let mask = u32::MAX.checked_shl(host_bits).unwrap_or(0);
            ("IPv4", Ipv4Addr::from(mask).to_string())
        }
        IpAddr::V6(_) => {
            let host_bits = 128_u32.saturating_sub(prefix_bits);
            let mask = u128::MAX.checked_shl(host_bits).unwrap_or(0);
            ("IPv6", Ipv6Addr::from(mask).to_string())
        }
    };
    NetworkInterfaceInfo {
        address: address.to_string(),
        netmask,
        family: family.to_owned(),
        mac: mac.to_owned(),
        internal: address.is_loopback(),
        cidr: Some(format!("{address}/{prefix}")),
        scopeid: None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn states_the_version_of_the_app() {
        assert!(app_version().unwrap().split('.').count() >= 3);
    }

    #[test]
    fn names_the_locale_as_intl_does() {
        for (system, tag) in [
            ("vi-VN", "vi-VN"),
            ("vi_VN.UTF-8", "vi-VN"),
            ("en_US", "en-US"),
            ("de_DE@euro", "de-DE"),
            ("C.UTF-8", "en-US"),
            ("POSIX", "en-US"),
            ("", "en-US"),
        ] {
            assert_eq!(language_tag(system), tag, "{system}");
        }
    }

    #[test]
    fn describes_an_address_as_node_does() {
        let mac = "02:00:00:00:00:00";
        let lan = interface("192.168.1.7".parse().unwrap(), 24, mac);
        assert_eq!(lan.netmask, "255.255.255.0");
        assert_eq!(lan.cidr.as_deref(), Some("192.168.1.7/24"));
        assert_eq!((lan.family.as_str(), lan.internal), ("IPv4", false));
        let local = interface("::1".parse().unwrap(), 128, mac);
        assert_eq!(local.netmask, "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff");
        assert_eq!((local.family.as_str(), local.internal), ("IPv6", true));
        let link = interface("fe80::1".parse().unwrap(), 64, mac);
        assert_eq!(link.netmask, "ffff:ffff:ffff:ffff::");
        assert_eq!(
            interface("10.0.0.1".parse().unwrap(), 0, mac).netmask,
            "0.0.0.0"
        );
    }
}
