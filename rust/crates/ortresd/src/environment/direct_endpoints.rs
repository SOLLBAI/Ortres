#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/environment/DirectEndpoints.ts` (245 lines).
//!
//! Declarations: `NetworkInterfacesMap`, `TAILSCALE_ENDPOINT_TIMEOUT`, `DirectEndpoints`,
//! `isAdvertisableAddress`, `isTailscaleInterface`, `resolveBoundEndpoints`, `SYSFS_NET`,
//! `readIsolatedLinuxBridges`, `CLOUD_METADATA_ADDRESS`, `CLOUD_METADATA_TIMEOUT_MS`,
//! `probeCloudMetadata`, `make`, `layer`.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::host_classification::{format_host_for_url, is_tailnet_host, is_wildcard_host};
use ortres_types::server::{
    ServerGetConfigSuccessDirectEndpointsItem,
    ServerGetConfigSuccessDirectEndpointsItemVariant0Kind,
};
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

use crate::auth::mtls_server::is_mtls_enabled;
use crate::forge::tailscale::dialed_host_port::{HttpProbeFn, probe_tailscale_https_endpoint};
use crate::forge::tailscale::read_tailscale_status::{
    build_tailscale_https_base_url, read_tailscale_status,
};
use crate::forge::tailscale::tailscale::TAILSCALE_PROBE_TIMEOUT;
use crate::net::is_private_network_address;
use crate::process_runner::ChildProcessSpawner;

/// `NodeOS.NetworkInterfaceInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkInterfaceInfo {
    pub address: String,
    pub netmask: String,
    pub family: String,
    pub mac: String,
    pub internal: bool,
    pub cidr: Option<String>,
    pub scopeid: Option<u32>,
}

/// `NetworkInterfacesMap`: `NodeOS.networkInterfaces()`.
pub type NetworkInterfacesMap = IndexMap<String, Vec<NetworkInterfaceInfo>>;

/// `TAILSCALE_ENDPOINT_TIMEOUT`.
pub const TAILSCALE_ENDPOINT_TIMEOUT: Duration = Duration::from_secs(3);

/// `SYSFS_NET`.
pub const SYSFS_NET: &str = "/sys/class/net";

/// `CLOUD_METADATA_ADDRESS`.
pub const CLOUD_METADATA_ADDRESS: &str = "169.254.169.254";
/// `CLOUD_METADATA_TIMEOUT_MS`.
pub const CLOUD_METADATA_TIMEOUT_MS: u64 = 300;

const VIRTUAL_INTERFACE_PREFIXES: [&str; 13] = [
    "docker",
    "br-",
    "veth",
    "virbr",
    "vmnet",
    "vboxnet",
    "vEthernet",
    "podman",
    "cni",
    "flannel",
    "cali",
    "lxcbr",
    "lxdbr",
];
const LINUX_CONTAINER_INTERFACE_PREFIXES: [&str; 3] = ["ve-", "vb-", "vz-"];

/// The `ServerConfig` fields `DirectEndpoints` reads (`apps/server/src/config.ts`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: Option<String>,
    pub port: u16,
    pub private_network_only: bool,
    pub tailscale_serve_enabled: bool,
    pub tailscale_serve_port: u16,
    pub mtls_enabled: Option<bool>,
    pub tls_cert_path: Option<String>,
    pub tls_key_path: Option<String>,
    pub tls_ca_path: Option<String>,
}

/// The Effect services and host calls `make` reads, passed in explicitly.
#[derive(Clone)]
pub struct DirectEndpointsHost {
    pub platform: String,
    pub environment_id: String,
    pub spawner: Arc<dyn ChildProcessSpawner>,
    pub http_probe: HttpProbeFn,
    pub network_interfaces: Arc<dyn Fn() -> NetworkInterfacesMap + Send + Sync>,
}

pub(crate) fn is_loopback_host(host: Option<&str>) -> bool {
    match host {
        None => true,
        Some("") => true,
        Some(host) => {
            host == "localhost"
                || host == "127.0.0.1"
                || host == "::1"
                || host == "[::1]"
                || host.starts_with("127.")
        }
    }
}

fn matches_bridge_interface(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("bridge") else {
        return false;
    };
    let bytes = rest.as_bytes();
    bytes.len() >= 3
        && (b'1'..=b'9').contains(&bytes[0])
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
}

pub(crate) fn is_virtual_interface(name: &str, platform: &str) -> bool {
    VIRTUAL_INTERFACE_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(*prefix))
        || matches_bridge_interface(name)
        || (platform == "linux"
            && LINUX_CONTAINER_INTERFACE_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(*prefix)))
}

pub(crate) fn is_windows_host_adapter_mac(mac: &str) -> bool {
    let mac = mac.to_lowercase();
    mac.starts_with("0a:00:27:") || mac.starts_with("00:50:56:c0:00:")
}

/// `isAdvertisableAddress`.
pub fn is_advertisable_address(address: &str) -> bool {
    let Ok(ipv4) = address.parse::<Ipv4Addr>() else {
        return false;
    };
    if address.starts_with("127.") {
        return false;
    }
    is_private_network_address(IpAddr::V4(ipv4))
}

/// `isTailscaleInterface`.
pub fn is_tailscale_interface(name: &str, entries: &[NetworkInterfaceInfo]) -> bool {
    name.to_lowercase().starts_with("tailscale")
        || entries
            .iter()
            .any(|entry| entry.family == "IPv6" && is_tailnet_host(&entry.address))
}

/// `resolveBoundEndpoints` input.
pub struct ResolveBoundEndpointsInput<'a> {
    pub platform: &'a str,
    pub host: Option<&'a str>,
    pub port: u16,
    pub interfaces: &'a NetworkInterfacesMap,
    pub on_cloud_vm: Option<bool>,
    pub isolated_bridges: Option<&'a HashSet<String>>,
    pub mtls_enabled: Option<bool>,
}

fn direct_endpoint(
    kind: ServerGetConfigSuccessDirectEndpointsItemVariant0Kind,
    http_base_url: String,
) -> ServerGetConfigSuccessDirectEndpointsItem {
    ServerGetConfigSuccessDirectEndpointsItem::Variant0 {
        http_base_url,
        kind,
        extra: serde_json::Map::new(),
    }
}

/// `resolveBoundEndpoints`.
pub fn resolve_bound_endpoints(
    input: &ResolveBoundEndpointsInput<'_>,
) -> Vec<ServerGetConfigSuccessDirectEndpointsItem> {
    if is_loopback_host(input.host) {
        return Vec::new();
    }
    let mut tailscale_addresses: HashSet<String> = HashSet::new();
    for (name, entries) in input.interfaces {
        if is_tailscale_interface(name, entries) {
            tailscale_addresses.extend(entries.iter().map(|entry| entry.address.clone()));
        }
    }
    let addresses: Vec<String> = if is_wildcard_host(input.host) {
        let mut addresses = Vec::new();
        for (name, entries) in input.interfaces {
            let isolated = input
                .isolated_bridges
                .is_some_and(|bridges| bridges.contains(name));
            if is_virtual_interface(name, input.platform) || isolated {
                continue;
            }
            for entry in entries {
                if entry.internal
                    || entry.family != "IPv4"
                    || !is_advertisable_address(&entry.address)
                    || (input.platform == "win32" && is_windows_host_adapter_mac(&entry.mac))
                {
                    continue;
                }
                addresses.push(entry.address.clone());
            }
        }
        addresses
    } else {
        input
            .host
            .and_then(|address| {
                (is_advertisable_address(address)
                    || (address.parse::<Ipv6Addr>().is_ok() && is_tailnet_host(address)))
                .then(|| address.to_owned())
            })
            .into_iter()
            .collect()
    };
    let scheme = if input.mtls_enabled.unwrap_or(false) {
        "https"
    } else {
        "http"
    };
    let mut seen = HashSet::new();
    addresses
        .into_iter()
        .filter(|address| seen.insert(address.clone()))
        .filter(|address| {
            !input.on_cloud_vm.unwrap_or(false) || tailscale_addresses.contains(address)
        })
        .map(|address| {
            let kind = if tailscale_addresses.contains(&address) {
                ServerGetConfigSuccessDirectEndpointsItemVariant0Kind::Tailnet
            } else {
                ServerGetConfigSuccessDirectEndpointsItemVariant0Kind::Lan
            };
            let host = format_host_for_url(&address);
            let port = input.port;
            direct_endpoint(kind, format!("{scheme}://{host}:{port}/"))
        })
        .collect()
}

async fn path_exists(path: &str) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false)
}

async fn read_directory(path: &str) -> Vec<String> {
    let Ok(mut entries) = tokio::fs::read_dir(path).await else {
        return Vec::new();
    };
    let mut names = Vec::new();
    loop {
        match entries.next_entry().await {
            Ok(Some(entry)) => names.push(entry.file_name().to_string_lossy().into_owned()),
            Ok(None) => break,
            Err(_) => return Vec::new(),
        }
    }
    names
}

fn reaches_hardware(root: String, name: String, depth: u8) -> BoxFuture<'static, bool> {
    Box::pin(async move {
        if path_exists(&format!("{root}/{name}/device")).await {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let mut lowers = Vec::new();
        for entry in read_directory(&format!("{root}/{name}")).await {
            if let Some(lower) = entry.strip_prefix("lower_") {
                lowers.push(lower.to_owned());
            }
        }
        for lower in lowers {
            if reaches_hardware(root.clone(), lower, depth - 1).await {
                return true;
            }
        }
        false
    })
}

/// `readIsolatedLinuxBridges`.
pub async fn read_isolated_linux_bridges(names: &[String], root: &str) -> HashSet<String> {
    let mut isolated = HashSet::new();
    for name in names {
        if !path_exists(&format!("{root}/{name}/bridge")).await {
            continue;
        }
        let mut uplinked = false;
        for port in read_directory(&format!("{root}/{name}/brif")).await {
            if reaches_hardware(root.to_owned(), port, 3).await {
                uplinked = true;
                break;
            }
        }
        if !uplinked {
            isolated.insert(name.clone());
        }
    }
    isolated
}

/// `probeCloudMetadata`.
pub async fn probe_cloud_metadata() -> bool {
    let connect = TcpStream::connect((CLOUD_METADATA_ADDRESS, 80));
    matches!(
        tokio::time::timeout(Duration::from_millis(CLOUD_METADATA_TIMEOUT_MS), connect).await,
        Ok(Ok(_stream))
    )
}

struct DirectEndpointsState {
    config: ServerConfig,
    host: DirectEndpointsHost,
    on_cloud_vm: Option<Arc<OnceCell<bool>>>,
    served_endpoint: Mutex<Option<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// `DirectEndpoints`.
#[derive(Clone)]
pub struct DirectEndpoints {
    state: Arc<DirectEndpointsState>,
}

impl DirectEndpoints {
    async fn resolve_tailscale_serve_endpoint(&self) -> Option<String> {
        let state = &self.state;
        let status = read_tailscale_status(Arc::clone(&state.host.spawner), &state.host.platform)
            .await
            .ok()?;
        let magic_dns_name = status.magic_dns_name?;
        let http_base_url = build_tailscale_https_base_url(
            &magic_dns_name,
            Some(state.config.tailscale_serve_port),
        );
        let reachable = probe_tailscale_https_endpoint(
            &state.host.http_probe,
            &http_base_url,
            &state.host.environment_id,
            TAILSCALE_PROBE_TIMEOUT,
        )
        .await;
        reachable.then_some(http_base_url)
    }

    /// `resolveAvailable`.
    pub async fn resolve_available(&self) -> Vec<ServerGetConfigSuccessDirectEndpointsItem> {
        let state = &self.state;
        let interfaces = (state.host.network_interfaces)();
        let isolated_bridges =
            if state.host.platform == "linux" && is_wildcard_host(state.config.host.as_deref()) {
                let names: Vec<String> = interfaces.keys().cloned().collect();
                Some(read_isolated_linux_bridges(&names, SYSFS_NET).await)
            } else {
                None
            };
        let on_cloud_vm = match &state.on_cloud_vm {
            Some(cell) => *cell.get_or_init(probe_cloud_metadata).await,
            None => false,
        };
        let mtls_enabled = is_mtls_enabled(
            state.config.mtls_enabled,
            state.config.tls_cert_path.as_deref(),
            state.config.tls_key_path.as_deref(),
            state.config.tls_ca_path.as_deref(),
        );
        let input = ResolveBoundEndpointsInput {
            platform: &state.host.platform,
            host: state.config.host.as_deref(),
            port: state.config.port,
            interfaces: &interfaces,
            on_cloud_vm: Some(on_cloud_vm),
            isolated_bridges: isolated_bridges.as_ref(),
            mtls_enabled: Some(mtls_enabled),
        };
        let mut endpoints = resolve_bound_endpoints(&input);
        let served_url = lock(&state.served_endpoint).clone();
        if let Some(url) = served_url {
            endpoints.push(direct_endpoint(
                ServerGetConfigSuccessDirectEndpointsItemVariant0Kind::Tailnet,
                url,
            ));
        }
        endpoints
    }

    /// `resolve`.
    pub async fn resolve(&self) -> Vec<ServerGetConfigSuccessDirectEndpointsItem> {
        let state = &self.state;
        if state.config.tailscale_serve_enabled {
            let served_url = tokio::time::timeout(
                TAILSCALE_ENDPOINT_TIMEOUT,
                self.resolve_tailscale_serve_endpoint(),
            )
            .await
            .unwrap_or_default();
            *lock(&state.served_endpoint) = served_url;
        }
        self.resolve_available().await
    }
}

/// `make`.
pub async fn make(config: ServerConfig, host: DirectEndpointsHost) -> DirectEndpoints {
    let on_cloud_vm = if config.private_network_only {
        let cell = Arc::new(OnceCell::new());
        let probe_cell = Arc::clone(&cell);
        tokio::spawn(async move {
            let _ = probe_cell.get_or_init(probe_cloud_metadata).await;
        });
        Some(cell)
    } else {
        None
    };
    DirectEndpoints {
        state: Arc::new(DirectEndpointsState {
            config,
            host,
            on_cloud_vm,
            served_endpoint: Mutex::new(None),
        }),
    }
}

/// `layer`.
pub async fn layer(config: ServerConfig, host: DirectEndpointsHost) -> DirectEndpoints {
    make(config, host).await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::collections::HashMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU16, Ordering};

    use futures::stream::{self, BoxStream, StreamExt};
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};
    use tokio::sync::watch;

    use super::*;
    use crate::process_runner::ChildProcessHandle;

    type ProbeFuture = Pin<Box<dyn Future<Output = Result<(u16, Vec<u8>), String>> + Send>>;

    fn entry(
        address: &str,
        netmask: &str,
        family: &str,
        mac: &str,
        internal: bool,
        cidr: &str,
        scopeid: Option<u32>,
    ) -> NetworkInterfaceInfo {
        NetworkInterfaceInfo {
            address: address.to_string(),
            netmask: netmask.to_string(),
            family: family.to_string(),
            mac: mac.to_string(),
            internal,
            cidr: Some(cidr.to_string()),
            scopeid,
        }
    }

    fn base_interfaces() -> NetworkInterfacesMap {
        let mut interfaces = NetworkInterfacesMap::new();
        interfaces.insert(
            "lo0".to_string(),
            vec![entry(
                "127.0.0.1",
                "255.0.0.0",
                "IPv4",
                "00:00:00:00:00:00",
                true,
                "127.0.0.1/8",
                None,
            )],
        );
        interfaces.insert(
            "en0".to_string(),
            vec![
                entry(
                    "192.168.1.10",
                    "255.255.255.0",
                    "IPv4",
                    "aa:bb:cc:dd:ee:ff",
                    false,
                    "192.168.1.10/24",
                    None,
                ),
                entry(
                    "fe80::1",
                    "ffff:ffff:ffff:ffff::",
                    "IPv6",
                    "aa:bb:cc:dd:ee:ff",
                    false,
                    "fe80::1/64",
                    Some(4),
                ),
            ],
        );
        interfaces.insert(
            "en1".to_string(),
            vec![entry(
                "203.0.113.20",
                "255.255.255.0",
                "IPv4",
                "aa:bb:cc:dd:ee:00",
                false,
                "203.0.113.20/24",
                None,
            )],
        );
        interfaces.insert(
            "utun4".to_string(),
            vec![
                entry(
                    "100.101.102.103",
                    "255.255.255.255",
                    "IPv4",
                    "00:00:00:00:00:00",
                    false,
                    "100.101.102.103/32",
                    None,
                ),
                entry(
                    "fd7a:115c:a1e0::1",
                    "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
                    "IPv6",
                    "00:00:00:00:00:00",
                    false,
                    "fd7a:115c:a1e0::1/128",
                    Some(0),
                ),
            ],
        );
        interfaces
    }

    fn vpn_interface(address: &str) -> Vec<NetworkInterfaceInfo> {
        vec![entry(
            address,
            "255.255.255.255",
            "IPv4",
            "00:00:00:00:00:00",
            false,
            &format!("{address}/32"),
            None,
        )]
    }

    fn virtual_interface_with_mac(address: &str, mac: &str) -> Vec<NetworkInterfaceInfo> {
        vec![entry(
            address,
            "255.255.0.0",
            "IPv4",
            mac,
            false,
            &format!("{address}/16"),
            None,
        )]
    }

    fn virtual_interface(address: &str) -> Vec<NetworkInterfaceInfo> {
        virtual_interface_with_mac(address, "02:42:ac:11:00:01")
    }

    fn summarize(endpoints: &[ServerGetConfigSuccessDirectEndpointsItem]) -> Vec<Value> {
        endpoints
            .iter()
            .map(|endpoint| match endpoint {
                ServerGetConfigSuccessDirectEndpointsItem::Variant0 {
                    kind,
                    http_base_url,
                    ..
                } => {
                    let kind = match kind {
                        ServerGetConfigSuccessDirectEndpointsItemVariant0Kind::Lan => "lan",
                        ServerGetConfigSuccessDirectEndpointsItemVariant0Kind::Tailnet => "tailnet",
                    };
                    json!({ "kind": kind, "httpBaseUrl": http_base_url })
                }
                ServerGetConfigSuccessDirectEndpointsItem::Variant1(value) => value.clone(),
            })
            .collect()
    }

    fn resolve_for(
        platform: &str,
        host: &str,
        interfaces: &NetworkInterfacesMap,
        on_cloud_vm: Option<bool>,
        isolated_bridges: Option<&HashSet<String>>,
    ) -> Vec<Value> {
        let input = ResolveBoundEndpointsInput {
            platform,
            host: Some(host),
            port: 3773,
            interfaces,
            on_cloud_vm,
            isolated_bridges,
            mtls_enabled: None,
        };
        summarize(&resolve_bound_endpoints(&input))
    }

    #[test]
    fn reports_https_when_mtls_is_enabled() {
        let interfaces = NetworkInterfacesMap::new();
        let input = ResolveBoundEndpointsInput {
            platform: "darwin",
            host: Some("192.168.1.20"),
            port: 3773,
            interfaces: &interfaces,
            on_cloud_vm: None,
            isolated_bridges: None,
            mtls_enabled: Some(true),
        };
        assert_eq!(
            summarize(&resolve_bound_endpoints(&input)),
            vec![json!({ "kind": "lan", "httpBaseUrl": "https://192.168.1.20:3773/" })]
        );
    }

    #[test]
    fn lists_every_external_ipv4_address_for_a_wildcard_bind_tagging_the_tailnet_one() {
        let interfaces = base_interfaces();
        assert_eq!(
            resolve_for("linux", "0.0.0.0", &interfaces, None, None),
            vec![
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" }),
                json!({ "kind": "tailnet", "httpBaseUrl": "http://100.101.102.103:3773/" }),
            ]
        );
    }

    #[test]
    fn skips_container_and_vm_networks_which_only_this_machine_reaches() {
        let mut interfaces = base_interfaces();
        interfaces.insert("docker0".to_string(), virtual_interface("172.17.0.1"));
        interfaces.insert("br-3f2a1b".to_string(), virtual_interface("172.18.0.1"));
        interfaces.insert("virbr0".to_string(), virtual_interface("192.168.122.1"));
        interfaces.insert(
            "vEthernet (WSL)".to_string(),
            virtual_interface("172.24.0.1"),
        );
        interfaces.insert("bridge100".to_string(), virtual_interface("192.168.64.1"));
        interfaces.insert("vmbr0".to_string(), virtual_interface("192.168.1.20"));
        interfaces.insert("fhciowner".to_string(), virtual_interface("10.221.0.1"));
        let isolated_bridges = HashSet::from(["fhciowner".to_string()]);
        assert_eq!(
            resolve_for(
                "linux",
                "0.0.0.0",
                &interfaces,
                None,
                Some(&isolated_bridges)
            ),
            vec![
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" }),
                json!({ "kind": "tailnet", "httpBaseUrl": "http://100.101.102.103:3773/" }),
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.20:3773/" }),
            ]
        );
    }

    #[test]
    fn skips_nixos_container_and_systemd_nspawn_veths_which_only_this_machine_reaches() {
        let mut interfaces = base_interfaces();
        interfaces.insert(
            "ve-jellyfin".to_string(),
            virtual_interface("192.168.53.193"),
        );
        interfaces.insert(
            "ve-qbittorrent".to_string(),
            virtual_interface("192.168.55.225"),
        );
        interfaces.insert(
            "vb-jellyfin".to_string(),
            virtual_interface("192.168.100.1"),
        );
        interfaces.insert("vz-machine".to_string(), virtual_interface("192.168.101.1"));
        assert_eq!(
            resolve_for("linux", "0.0.0.0", &interfaces, None, None),
            vec![
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" }),
                json!({ "kind": "tailnet", "httpBaseUrl": "http://100.101.102.103:3773/" }),
            ]
        );
    }

    #[test]
    fn keeps_a_windows_alias_matching_a_linux_container_prefix_eligible() {
        let mut interfaces = base_interfaces();
        interfaces.insert("ve-office".to_string(), virtual_interface("192.168.1.30"));
        assert_eq!(
            resolve_for("win32", "0.0.0.0", &interfaces, None, None),
            vec![
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" }),
                json!({ "kind": "tailnet", "httpBaseUrl": "http://100.101.102.103:3773/" }),
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.30:3773/" }),
            ]
        );
    }

    #[test]
    fn omits_windows_host_only_adapters_without_excluding_guest_nics_or_explicit_binds() {
        let mut interfaces = base_interfaces();
        interfaces.insert(
            "VirtualBox-Host-Only-Netzwerk".to_string(),
            virtual_interface_with_mac("192.168.56.1", "0A:00:27:00:01:01"),
        );
        interfaces.insert(
            "Ethernet 2".to_string(),
            virtual_interface_with_mac("192.168.150.1", "00:50:56:c0:00:01"),
        );
        interfaces.insert(
            "Renamed network".to_string(),
            virtual_interface_with_mac("192.168.151.1", "00:50:56:c0:00:08"),
        );
        interfaces.insert(
            "guest1".to_string(),
            virtual_interface_with_mac("192.168.1.30", "08:00:27:5e:1a:22"),
        );
        interfaces.insert(
            "guest2".to_string(),
            virtual_interface_with_mac("192.168.1.31", "00:50:56:2b:8c:01"),
        );
        interfaces.insert(
            "guest3".to_string(),
            virtual_interface_with_mac("192.168.1.32", "00:0c:29:4f:8e:35"),
        );
        interfaces.insert(
            "guest4".to_string(),
            virtual_interface_with_mac("192.168.1.33", "00:50:56:80:8c:01"),
        );
        let retained = vec![
            json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" }),
            json!({ "kind": "tailnet", "httpBaseUrl": "http://100.101.102.103:3773/" }),
            json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.30:3773/" }),
            json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.31:3773/" }),
            json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.32:3773/" }),
            json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.33:3773/" }),
        ];
        assert_eq!(
            resolve_for("win32", "0.0.0.0", &interfaces, None, None),
            retained
        );
        for platform in ["linux", "darwin"] {
            assert_eq!(
                resolve_for(platform, "0.0.0.0", &interfaces, None, None).len(),
                retained.len() + 3
            );
        }
        for host in ["192.168.56.1", "192.168.150.1", "192.168.151.1"] {
            assert_eq!(
                resolve_for("win32", host, &interfaces, None, None),
                vec![json!({ "kind": "lan", "httpBaseUrl": format!("http://{host}:3773/") })]
            );
        }
    }

    #[test]
    fn tags_only_addresses_on_tailscales_interface_as_tailnet_not_other_vpns_in_its_range() {
        let mut base = base_interfaces();
        let en0 = base.shift_remove("en0").expect("en0");
        let mut interfaces = NetworkInterfacesMap::new();
        interfaces.insert("en0".to_string(), en0);
        interfaces.insert("tailscale0".to_string(), vpn_interface("100.70.1.2"));
        interfaces.insert("CloudflareWARP".to_string(), vpn_interface("100.96.0.1"));
        interfaces.insert("utun7".to_string(), vpn_interface("100.85.0.1"));
        assert_eq!(
            resolve_for("linux", "0.0.0.0", &interfaces, None, None),
            vec![
                json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" }),
                json!({ "kind": "tailnet", "httpBaseUrl": "http://100.70.1.2:3773/" }),
                json!({ "kind": "lan", "httpBaseUrl": "http://100.96.0.1:3773/" }),
                json!({ "kind": "lan", "httpBaseUrl": "http://100.85.0.1:3773/" }),
            ]
        );
    }

    #[test]
    fn never_reports_a_host_name_which_can_resolve_to_another_machine_per_client() {
        let interfaces = base_interfaces();
        for host in ["server.local", "devbox", "devbox.home.arpa"] {
            assert_eq!(
                resolve_for("linux", host, &interfaces, None, None),
                Vec::<Value>::new()
            );
        }
    }

    #[test]
    fn never_reports_a_public_address_which_would_carry_the_credential_over_plain_http() {
        let interfaces = base_interfaces();
        assert_eq!(
            resolve_for("linux", "203.0.113.20", &interfaces, None, None),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn reports_only_the_tailnet_address_on_a_cloud_vm_whose_private_network_no_client_shares() {
        let interfaces = base_interfaces();
        assert_eq!(
            resolve_for("linux", "0.0.0.0", &interfaces, Some(true), None),
            vec![json!({ "kind": "tailnet", "httpBaseUrl": "http://100.101.102.103:3773/" })]
        );
    }

    #[test]
    fn reports_an_explicit_bind_to_tailscales_ipv6_address_as_the_tailnet_route() {
        let interfaces = base_interfaces();
        assert_eq!(
            resolve_for("linux", "fd7a:115c:a1e0::1", &interfaces, None, None),
            vec![json!({ "kind": "tailnet", "httpBaseUrl": "http://[fd7a:115c:a1e0::1]:3773/" })]
        );
    }

    #[test]
    fn never_reports_an_ipv4_mapped_host_which_can_name_the_clients_own_loopback() {
        let interfaces = base_interfaces();
        assert_eq!(
            resolve_for("linux", "::ffff:127.0.0.1", &interfaces, None, None),
            Vec::<Value>::new()
        );
    }

    #[tokio::test]
    async fn finds_bridges_whose_ports_never_reach_a_nic_under_any_name() {
        let root = tempfile::Builder::new()
            .prefix("t3-sysfs-")
            .tempdir()
            .expect("temp dir");
        let root_path = root.path().to_string_lossy().into_owned();
        let dirs = [
            "eth0/device",
            "eth1/device",
            "bond0/lower_eth1",
            "veth1",
            "br0/bridge",
            "br0/brif/eth0",
            "vmbr0/bridge",
            "vmbr0/brif/bond0",
            "fhciowner/bridge",
            "fhciowner/brif/veth1",
            "virbr0/bridge",
        ];
        for dir in dirs {
            std::fs::create_dir_all(format!("{root_path}/{dir}")).expect("create dir");
        }
        let names: Vec<String> = [
            "eth0",
            "bond0",
            "veth1",
            "br0",
            "vmbr0",
            "fhciowner",
            "virbr0",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut isolated: Vec<String> = read_isolated_linux_bridges(&names, &root_path)
            .await
            .into_iter()
            .collect();
        isolated.sort();
        assert_eq!(
            isolated,
            vec!["fhciowner".to_string(), "virbr0".to_string()]
        );
    }

    const TAILSCALE_STATUS_JSON: &str =
        r#"{"Self":{"DNSName":"bb-1.tail1234.ts.net.","TailscaleIPs":["100.64.1.2"]}}"#;
    const T3_DESCRIPTOR_BODY: &str = r#"{"environmentId":"serve-test","label":"Serve test","platform":{"os":"darwin","arch":"arm64"},"serverVersion":"0.0.0-test","capabilities":{"repositoryIdentity":true}}"#;

    struct FakeTailscaleHandle {
        stdout: Vec<u8>,
    }

    impl ChildProcessHandle for FakeTailscaleHandle {
        fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::iter(vec![Ok::<Vec<u8>, Value>(self.stdout.clone())]).boxed()
        }

        fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
            stream::empty::<Result<Vec<u8>, Value>>().boxed()
        }

        fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
            Box::pin(async { Ok(0) })
        }
    }

    struct TailscaleUpSpawner;

    impl ChildProcessSpawner for TailscaleUpSpawner {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            let handle = Arc::new(FakeTailscaleHandle {
                stdout: TAILSCALE_STATUS_JSON.as_bytes().to_vec(),
            });
            Box::pin(async move { Ok(handle as Arc<dyn ChildProcessHandle>) })
        }
    }

    fn serve_config(host: &str) -> ServerConfig {
        ServerConfig {
            host: Some(host.to_string()),
            port: 3773,
            private_network_only: false,
            tailscale_serve_enabled: true,
            tailscale_serve_port: 443,
            mtls_enabled: None,
            tls_cert_path: None,
            tls_key_path: None,
            tls_ca_path: None,
        }
    }

    #[allow(clippy::redundant_closure)]
    fn serve_host(http_probe: HttpProbeFn) -> DirectEndpointsHost {
        DirectEndpointsHost {
            platform: "darwin".to_string(),
            environment_id: "serve-test".to_string(),
            spawner: Arc::new(TailscaleUpSpawner),
            http_probe,
            network_interfaces: Arc::new(|| NetworkInterfacesMap::new()),
        }
    }

    fn serve_probe(status: u16) -> HttpProbeFn {
        Arc::new(move |_url: String| -> ProbeFuture {
            let body = if status == 200 {
                T3_DESCRIPTOR_BODY.as_bytes().to_vec()
            } else {
                Vec::new()
            };
            Box::pin(async move { Ok((status, body)) })
        })
    }

    async fn resolve_with_serve(
        probe_status: u16,
    ) -> Vec<ServerGetConfigSuccessDirectEndpointsItem> {
        let service = make(
            serve_config("127.0.0.1"),
            serve_host(serve_probe(probe_status)),
        )
        .await;
        service.resolve().await
    }

    async fn wait_for_flag(receiver: &mut watch::Receiver<bool>) {
        let _ = receiver.wait_for(|value| *value).await;
    }

    #[tokio::test]
    async fn lists_the_tailnet_name_once_serve_answers_for_this_server() {
        assert_eq!(
            summarize(&resolve_with_serve(200).await),
            vec![json!({ "kind": "tailnet", "httpBaseUrl": "https://bb-1.tail1234.ts.net/" })]
        );
    }

    #[tokio::test]
    async fn returns_bound_endpoints_during_validation_and_reuses_only_a_completed_serve_result() {
        let (probe_started_tx, mut probe_started_rx) = watch::channel(false);
        let (finish_probe_tx, finish_probe_rx) = watch::channel(false);
        let (revalidation_started_tx, mut revalidation_started_rx) = watch::channel(false);
        let (finish_revalidation_tx, finish_revalidation_rx) = watch::channel(false);
        let status = Arc::new(AtomicU16::new(200));
        let probe: HttpProbeFn = {
            let status = Arc::clone(&status);
            Arc::new(move |_url| -> ProbeFuture {
                let status = Arc::clone(&status);
                let probe_started = probe_started_tx.clone();
                let mut finish_probe = finish_probe_rx.clone();
                let revalidation_started = revalidation_started_tx.clone();
                let mut finish_revalidation = finish_revalidation_rx.clone();
                Box::pin(async move {
                    probe_started.send_replace(true);
                    let _ = finish_probe.wait_for(|value| *value).await;
                    let current = status.load(Ordering::SeqCst);
                    if current == 502 {
                        revalidation_started.send_replace(true);
                        let _ = finish_revalidation.wait_for(|value| *value).await;
                    }
                    let body = if current == 200 {
                        T3_DESCRIPTOR_BODY.as_bytes().to_vec()
                    } else {
                        Vec::new()
                    };
                    Ok((current, body))
                })
            })
        };
        let service = make(serve_config("192.168.1.10"), serve_host(probe)).await;
        let bound = json!({ "kind": "lan", "httpBaseUrl": "http://192.168.1.10:3773/" });
        let resolving = {
            let service = service.clone();
            tokio::spawn(async move { service.resolve().await })
        };
        wait_for_flag(&mut probe_started_rx).await;
        assert_eq!(
            summarize(&service.resolve_available().await),
            vec![bound.clone()]
        );
        finish_probe_tx.send_replace(true);
        let validated = resolving.await.expect("resolving task");
        assert_eq!(
            summarize(&validated),
            vec![
                bound.clone(),
                json!({ "kind": "tailnet", "httpBaseUrl": "https://bb-1.tail1234.ts.net/" }),
            ]
        );
        assert_eq!(
            summarize(&service.resolve_available().await),
            summarize(&validated)
        );
        status.store(502, Ordering::SeqCst);
        let revalidating = {
            let service = service.clone();
            tokio::spawn(async move { service.resolve().await })
        };
        wait_for_flag(&mut revalidation_started_rx).await;
        assert_eq!(
            summarize(&service.resolve_available().await),
            summarize(&validated)
        );
        finish_revalidation_tx.send_replace(true);
        let revalidated = revalidating.await.expect("revalidating task");
        assert_eq!(summarize(&revalidated), vec![bound.clone()]);
        assert_eq!(summarize(&service.resolve_available().await), vec![bound]);
    }

    #[tokio::test]
    async fn leaves_the_tailnet_name_out_when_serve_is_not_forwarding() {
        assert_eq!(
            summarize(&resolve_with_serve(502).await),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn is_loopback_host_matches_the_typescript_exact_checks() {
        assert!(is_loopback_host(None));
        assert!(is_loopback_host(Some("")));
        assert!(is_loopback_host(Some("localhost")));
        assert!(is_loopback_host(Some("127.0.0.1")));
        assert!(is_loopback_host(Some("::1")));
        assert!(is_loopback_host(Some("[::1]")));
        assert!(is_loopback_host(Some("127.1.2.3")));
        assert!(!is_loopback_host(Some("LOCALHOST")));
        assert!(!is_loopback_host(Some("LocalHost")));
        assert!(!is_loopback_host(Some("localhost.")));
        assert!(!is_loopback_host(Some("localhost.localdomain")));
        assert!(!is_loopback_host(Some("::ffff:127.0.0.1")));
    }
}
