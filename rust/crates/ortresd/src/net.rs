//! What the Node server must still see about the client once ortresd sits in
//! front of it: its address (apps/server/src/auth/transportSecurity.ts) and,
//! for `--lan`, the private-network filter (apps/server/src/startupAccess.ts).

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use ortres_shared::host_classification::{format_host_for_url, is_wildcard_host};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub const SIDECAR_HEADER: &str = "x-ortres-sidecar";
/// `SIDECAR_E2EE_HEADER` of apps/server/src/sidecar.ts: ortresd ends this socket's encryption.
pub const SIDECAR_E2EE_HEADER: &str = "x-ortres-sidecar-e2ee";

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Headers the WebSocket client library sets itself on the upstream handshake.
const WEBSOCKET_HANDSHAKE: &[&str] = &[
    "sec-websocket-key",
    "sec-websocket-version",
    "sec-websocket-extensions",
    "sec-websocket-accept",
];

pub fn is_hop_by_hop(name: &HeaderName) -> bool {
    HOP_BY_HOP.contains(&name.as_str())
}

/// Request headers for the Node server. Node trusts `x-forwarded-for` only
/// from a loopback peer, so a remote client's own value is replaced by its
/// address, and a local reverse proxy's value (Tailscale Serve) passes on.
pub fn upstream_headers(
    incoming: &HeaderMap,
    peer: IpAddr,
    secret: &str,
    websocket: bool,
) -> HeaderMap {
    let mut headers = HeaderMap::with_capacity(incoming.len() + 2);
    for (name, value) in incoming {
        let skip = is_hop_by_hop(name)
            || name == SIDECAR_HEADER
            || name == SIDECAR_E2EE_HEADER
            || name == "x-forwarded-for"
            || (websocket && WEBSOCKET_HANDSHAKE.contains(&name.as_str()));
        if !skip {
            headers.append(name.clone(), value.clone());
        }
    }
    let peer = canonical(peer);
    if peer.is_loopback() {
        for value in incoming.get_all("x-forwarded-for") {
            headers.append("x-forwarded-for", value.clone());
        }
    } else if let Ok(value) = HeaderValue::from_str(&peer.to_string()) {
        headers.insert("x-forwarded-for", value);
    }
    if let Ok(value) = HeaderValue::from_str(secret) {
        headers.insert(SIDECAR_HEADER, value);
    }
    headers
}

/// Constant time, so a secret cannot be guessed one byte at a time.
pub fn secret_matches(presented: &[u8], expected: &[u8]) -> bool {
    presented.len() == expected.len()
        && presented
            .iter()
            .zip(expected)
            .fold(0u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

/// `::ffff:1.2.3.4` as `1.2.3.4`, the form Node compares.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// `isPrivateNetworkAddress`: IPv4 only, private ranges, never link-local.
pub fn is_private_network_address(ip: IpAddr) -> bool {
    let IpAddr::V4(v4) = canonical(ip) else {
        return false;
    };
    let [a, b, ..] = v4.octets();
    if a == 169 && b == 254 {
        return false;
    }
    is_private_ipv4(v4)
}

fn is_private_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..=127).contains(&b))
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
        || (a == 198 && (18..=19).contains(&b))
}

/// Both ends must be private: a router port forward hands public clients to a
/// private local address.
pub fn accepts_private_network_connection(local: SocketAddr, peer: SocketAddr) -> bool {
    is_private_network_address(local.ip()) && is_private_network_address(peer.ip())
}

/// `resolveLocalOrigin`: the origin a browser on this machine uses to reach a server bound to
/// `host`. It names an address: `localhost` can resolve to the family the server is not on.
pub fn resolve_local_origin(host: Option<&str>, port: u16) -> String {
    let bare = |host: &str| {
        let inner = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'));
        inner.unwrap_or(host).to_owned()
    };
    let address = match host.filter(|host| !host.is_empty()) {
        Some(host) if !is_wildcard_host(Some(host)) => bare(host),
        Some(host) if bare(host) == "::" => "::1".to_owned(),
        _ => "127.0.0.1".to_owned(),
    };
    format!("http://{}:{port}", format_host_for_url(&address))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn local_origins_name_the_loopback_address_the_server_bound() {
        let origin = |host| resolve_local_origin(host, 3773);
        assert_eq!(origin(None), "http://127.0.0.1:3773");
        assert_eq!(origin(Some("0.0.0.0")), "http://127.0.0.1:3773");
        assert_eq!(origin(Some("[::]")), "http://[::1]:3773");
        assert_eq!(origin(Some("192.168.1.42")), "http://192.168.1.42:3773");
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    }

    #[test]
    fn remote_client_cannot_forge_its_address() {
        let mut incoming = HeaderMap::new();
        incoming.insert("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        incoming.insert(SIDECAR_HEADER, HeaderValue::from_static("guess"));
        incoming.insert(SIDECAR_E2EE_HEADER, HeaderValue::from_static("1"));
        incoming.insert("cookie", HeaderValue::from_static("a=b"));
        let headers = upstream_headers(&incoming, ip("192.168.1.20"), "secret", false);
        assert_eq!(
            headers.get("x-forwarded-for").map(|v| v.as_bytes()),
            Some(&b"192.168.1.20"[..])
        );
        assert_eq!(
            headers.get(SIDECAR_HEADER).map(|v| v.as_bytes()),
            Some(&b"secret"[..])
        );
        assert_eq!(headers.get(SIDECAR_E2EE_HEADER), None);
        assert_eq!(
            headers.get("cookie").map(|v| v.as_bytes()),
            Some(&b"a=b"[..])
        );
    }

    #[test]
    fn local_proxy_address_passes_on() {
        let mut incoming = HeaderMap::new();
        incoming.insert("x-forwarded-for", HeaderValue::from_static("100.101.1.2"));
        let headers = upstream_headers(&incoming, ip("::ffff:127.0.0.1"), "s", false);
        assert_eq!(
            headers.get("x-forwarded-for").map(|v| v.as_bytes()),
            Some(&b"100.101.1.2"[..])
        );
        let direct = upstream_headers(&HeaderMap::new(), ip("127.0.0.1"), "s", false);
        assert!(direct.get("x-forwarded-for").is_none());
    }

    #[test]
    fn mapped_ipv6_is_written_as_ipv4() {
        let headers = upstream_headers(&HeaderMap::new(), ip("::ffff:10.0.0.5"), "s", false);
        assert_eq!(
            headers.get("x-forwarded-for").map(|v| v.as_bytes()),
            Some(&b"10.0.0.5"[..])
        );
    }

    #[test]
    fn websocket_handshake_headers_are_dropped() {
        let mut incoming = HeaderMap::new();
        incoming.insert("sec-websocket-key", HeaderValue::from_static("k"));
        incoming.insert("sec-websocket-protocol", HeaderValue::from_static("p"));
        incoming.insert("upgrade", HeaderValue::from_static("websocket"));
        let headers = upstream_headers(&incoming, ip("127.0.0.1"), "s", true);
        assert!(headers.get("sec-websocket-key").is_none());
        assert!(headers.get("upgrade").is_none());
        assert!(headers.get("sec-websocket-protocol").is_some());
    }

    #[test]
    fn private_network_rule_matches_node() {
        for private in [
            "10.1.2.3",
            "192.168.0.9",
            "172.16.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "::ffff:192.168.1.1",
        ] {
            assert!(is_private_network_address(ip(private)), "{private}");
        }
        for public in ["8.8.8.8", "169.254.1.1", "172.32.0.1", "::1", "fe80::1"] {
            assert!(!is_private_network_address(ip(public)), "{public}");
        }
    }
}
