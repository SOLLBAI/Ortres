#![allow(dead_code)]
//! Port of `apps/server/src/device/localSshDeviceHost.ts`.
//!
//! `LocalDeviceHostAddresses` (an Effect `Context.Reference`) is an injected `&HashSet<String>`;
//! its default (the machine's interface addresses) is the caller's to collect.
//! The `ssh -G` run (`runSshCommand`) and the DNS lookup are injected closures, so the caller
//! supplies the target, port and identity file. A failed `-G` or lookup counts as "not local".
//! `remote_ssh_device_hosts` filters sequentially; TS runs up to 4 checks at once, with the same result.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

/// `unmapIPv4`: unwraps an IPv4-mapped IPv6 address (`::ffff:127.0.0.1`, `::ffff:7f00:1`).
pub fn unmap_ipv4(address: &str) -> String {
    match address.parse::<Ipv6Addr>() {
        Ok(ipv6) => match ipv6.to_ipv4_mapped() {
            Some(ipv4) => ipv4.to_string(),
            None => address.to_string(),
        },
        Err(_) => address.to_string(),
    }
}

/// The `key value` lines of `ssh -G` as a map. A line without a space keeps TS's `slice` rule:
/// the key is the line minus its last character.
fn parse_ssh_config(stdout: &str) -> HashMap<String, String> {
    stdout
        .split('\n')
        .map(|line| match line.find(' ') {
            Some(separator) => (
                line[..separator].to_string(),
                line[separator + 1..].trim().to_string(),
            ),
            None => {
                let key_end = line
                    .char_indices()
                    .next_back()
                    .map_or(0, |(index, _)| index);
                (line[..key_end].to_string(), line.trim().to_string())
            }
        })
        .collect()
}

/// `isLocalSshDeviceHost`. `fetch_ssh_config` runs `ssh -G` and yields its stdout, or `None` on
/// failure. `lookup` resolves a hostname to all its addresses, or `None` on error; it is cut off
/// after 2 seconds.
pub async fn is_local_ssh_device_host<Fetch, FetchFuture, Lookup, LookupFuture>(
    fetch_ssh_config: Fetch,
    lookup: Lookup,
    local_addresses: &HashSet<String>,
) -> bool
where
    Fetch: FnOnce() -> FetchFuture,
    FetchFuture: Future<Output = Option<String>>,
    Lookup: FnOnce(String) -> LookupFuture,
    LookupFuture: Future<Output = Option<Vec<String>>>,
{
    let Some(stdout) = fetch_ssh_config().await else {
        return false;
    };
    let config = parse_ssh_config(&stdout);
    // A local forwarded port or a proxy can lead to a different machine.
    if config.get("port").map(String::as_str) != Some("22")
        || ["proxycommand", "proxyjump"]
            .iter()
            .any(|key| config.get(*key).is_some_and(|value| value != "none"))
    {
        return false;
    }
    let Some(hostname) = config
        .get("hostname")
        .map(|value| value.strip_prefix('[').unwrap_or(value))
        .map(|value| value.strip_suffix(']').unwrap_or(value))
        .filter(|hostname| !hostname.is_empty())
        .map(str::to_string)
    else {
        return false;
    };
    let addresses: Vec<String> = if hostname.parse::<IpAddr>().is_ok() {
        vec![hostname]
    } else {
        match tokio::time::timeout(Duration::from_secs(2), lookup(hostname)).await {
            Ok(Some(addresses)) => addresses,
            _ => Vec::new(),
        }
    };
    !addresses.is_empty()
        && addresses
            .iter()
            .map(|address| unmap_ipv4(address))
            .all(|address| {
                local_addresses.contains(&address)
                    || address == "::1"
                    || address.starts_with("127.")
            })
}

/// `remoteSshDeviceHosts`: keeps every host that is not an SSH host resolving to this machine.
/// `is_ssh` tells SSH hosts apart; `is_local` is `isLocalSshDeviceHost` for one host.
pub async fn remote_ssh_device_hosts<T, IsSsh, IsLocal, LocalFuture>(
    hosts: Vec<T>,
    is_ssh: IsSsh,
    is_local: IsLocal,
) -> Vec<T>
where
    IsSsh: Fn(&T) -> bool,
    IsLocal: Fn(&T) -> LocalFuture,
    LocalFuture: Future<Output = bool>,
{
    let mut remote = Vec::with_capacity(hosts.len());
    for host in hosts {
        let keep = if is_ssh(&host) {
            !is_local(&host).await
        } else {
            true
        };
        if keep {
            remote.push(host);
        }
    }
    remote
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn unmaps_ipv4_mapped_addresses_in_both_spellings() {
        assert_eq!(unmap_ipv4("::ffff:127.0.0.1"), "127.0.0.1");
        assert_eq!(unmap_ipv4("::ffff:7f00:1"), "127.0.0.1");
        assert_eq!(unmap_ipv4("::1"), "::1");
        assert_eq!(unmap_ipv4("10.0.0.2"), "10.0.0.2");
    }

    fn config(lines: &[&str]) -> String {
        lines.join("\n")
    }

    #[tokio::test]
    async fn a_host_that_resolves_to_a_local_address_is_local() {
        let local: HashSet<String> = ["192.168.1.5".to_string()].into_iter().collect();
        let stdout = config(&["port 22", "hostname devbox"]);
        let is_local = is_local_ssh_device_host(
            || async move { Some(stdout) },
            |_| async { Some(vec!["::ffff:192.168.1.5".to_string()]) },
            &local,
        )
        .await;
        assert!(is_local);
    }

    #[tokio::test]
    async fn a_proxied_or_non_22_port_host_is_not_local() {
        let local: HashSet<String> = HashSet::new();
        let proxied = config(&["port 22", "hostname 127.0.0.1", "proxyjump bastion"]);
        assert!(
            !is_local_ssh_device_host(|| async move { Some(proxied) }, |_| async { None }, &local)
                .await
        );
        let other_port = config(&["port 2222", "hostname 127.0.0.1"]);
        assert!(
            !is_local_ssh_device_host(
                || async move { Some(other_port) },
                |_| async { None },
                &local
            )
            .await
        );
    }

    #[tokio::test]
    async fn a_failed_config_read_or_lookup_is_not_local() {
        let local: HashSet<String> = HashSet::new();
        assert!(!is_local_ssh_device_host(|| async { None }, |_| async { None }, &local).await);
        let stdout = config(&["port 22", "hostname devbox"]);
        assert!(
            !is_local_ssh_device_host(|| async move { Some(stdout) }, |_| async { None }, &local)
                .await
        );
    }

    #[tokio::test]
    async fn loopback_addresses_count_as_local_without_an_interface_match() {
        let local: HashSet<String> = HashSet::new();
        let stdout = config(&["port 22", "hostname [::1]"]);
        assert!(
            is_local_ssh_device_host(|| async move { Some(stdout) }, |_| async { None }, &local)
                .await
        );
    }

    #[tokio::test]
    async fn keeps_non_ssh_hosts_and_drops_local_ssh_hosts() {
        let kept = remote_ssh_device_hosts(
            vec!["ssh-local", "ssh-remote", "eas"],
            |host| host.starts_with("ssh"),
            |host| {
                let local = *host == "ssh-local";
                async move { local }
            },
        )
        .await;
        assert_eq!(kept, vec!["ssh-remote", "eas"]);
    }
}
