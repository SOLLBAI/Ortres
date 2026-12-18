#![allow(dead_code)]

//! How a request reached this server, ported from `apps/server/src/auth/transportSecurity.ts`
//! (#1137).
//!
//! A `private-e2ee-only` server answers only loopback and Tailscale requests. The kind comes
//! from the peer address and, for a loopback peer, from the client a local proxy (Tailscale
//! Serve, cloudflared) says it forwards for. SSH port-forwards present as loopback traffic, so
//! they count as `loopback`.

use axum::http::HeaderMap;
use ortres_shared::host_classification::{
    is_local_loopback_host, is_shared_address_space_host, is_tailnet_host,
};

use crate::auth_utils::js_trim;

/// `RequestTransportKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestTransportKind {
    Loopback,
    Tailscale,
    Tunnel,
    LanOrProxy,
}

impl RequestTransportKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Loopback => "loopback",
            Self::Tailscale => "tailscale",
            Self::Tunnel => "tunnel",
            Self::LanOrProxy => "lan-or-proxy",
        }
    }
}

/// `RemoteTransportPolicy` from `packages/contracts/src/settings.ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteTransportPolicy {
    Any,
    PrivateE2eeOnly,
}

impl RemoteTransportPolicy {
    /// Decodes the setting. Anything else is `None`; a caller must not treat it as `any`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "any" => Some(Self::Any),
            "private-e2ee-only" => Some(Self::PrivateE2eeOnly),
            _ => None,
        }
    }
}

/// Headers whose presence alone marks a Cloudflare tunnel.
const TUNNEL_HEADERS: [&str; 2] = ["cf-connecting-ip", "cf-ray"];

/// The request facts the classification reads, in the form Node's `req.headers` gives them.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransportRequest<'a> {
    /// The socket peer address, as Node's `remoteAddress` reports it.
    pub remote_address: Option<&'a str>,
    /// Whether `cf-connecting-ip` or `cf-ray` is present, even empty.
    pub has_tunnel_header: bool,
    /// The `x-forwarded-for` value. Node joins repeated headers with `", "`, so only the
    /// first header's value matters for the first hop. `Some` but unreadable (not UTF-8) is
    /// passed as `Some(None)`.
    pub forwarded_for: Option<Option<&'a str>>,
}

impl<'a> TransportRequest<'a> {
    pub fn from_headers(remote_address: Option<&'a str>, headers: &'a HeaderMap) -> Self {
        Self {
            remote_address,
            has_tunnel_header: TUNNEL_HEADERS
                .iter()
                .any(|name| headers.contains_key(*name)),
            forwarded_for: headers
                .get("x-forwarded-for")
                .map(|value| value.to_str().ok()),
        }
    }
}

/// `firstForwardedFor`: the first comma-separated entry, trimmed, with one leading `[` and one
/// trailing `]` removed.
fn first_forwarded_for(forwarded: &str) -> String {
    let first = forwarded.split(',').next().unwrap_or_default();
    let trimmed = js_trim(first);
    let without_leading = trimmed.strip_prefix('[').unwrap_or(trimmed);
    without_leading
        .strip_suffix(']')
        .unwrap_or(without_leading)
        .to_string()
}

fn is_tailscale_address(address: &str) -> bool {
    is_shared_address_space_host(address) || is_tailnet_host(address)
}

/// `/^::ffff:/i`.
fn strip_ipv4_mapped_prefix(peer: &str) -> &str {
    match peer.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("::ffff:") => &peer[7..],
        _ => peer,
    }
}

/// `classifyRequestTransport`.
pub fn classify_request_transport(request: &TransportRequest<'_>) -> RequestTransportKind {
    if request.has_tunnel_header {
        return RequestTransportKind::Tunnel;
    }
    let Some(peer) = request.remote_address else {
        return RequestTransportKind::LanOrProxy;
    };
    let normalized_peer = strip_ipv4_mapped_prefix(peer);
    if is_tailscale_address(normalized_peer) {
        return RequestTransportKind::Tailscale;
    }
    if is_local_loopback_host(normalized_peer) {
        let forwarded = match request.forwarded_for {
            None => return RequestTransportKind::Loopback,
            // Node would read the bytes as Latin-1; such a value is never a loopback or
            // Tailscale address worth trusting, so it is a proxied request.
            Some(None) => return RequestTransportKind::LanOrProxy,
            Some(Some(value)) => first_forwarded_for(value),
        };
        if is_tailscale_address(&forwarded) {
            return RequestTransportKind::Tailscale;
        }
        if is_local_loopback_host(&forwarded) {
            return RequestTransportKind::Loopback;
        }
        return RequestTransportKind::LanOrProxy;
    }
    RequestTransportKind::LanOrProxy
}

/// `isPrivateTransport`: transports a `private-e2ee-only` server answers.
pub fn is_private_transport(kind: RequestTransportKind) -> bool {
    matches!(
        kind,
        RequestTransportKind::Loopback | RequestTransportKind::Tailscale
    )
}

/// `transportAllowedByPolicy`.
pub fn transport_allowed_by_policy(
    kind: RequestTransportKind,
    policy: RemoteTransportPolicy,
) -> bool {
    policy == RemoteTransportPolicy::Any || is_private_transport(kind)
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests {
    use axum::http::HeaderValue;
    use serde_json::Value;

    use super::*;

    fn fixture() -> Value {
        let raw = include_str!("../../../../fixtures/auth/environment-auth.json");
        serde_json::from_str(raw).unwrap_or(Value::Null)
    }

    #[test]
    fn matches_node_for_every_recorded_request() {
        let fixture = fixture();
        let cases = fixture["transport"].as_array().cloned().unwrap_or_default();
        assert!(cases.len() > 700, "fixture has {} cases", cases.len());
        for case in &cases {
            let headers = &case["headers"];
            // Node's test passes header strings as they are; feed the same strings here.
            let request = TransportRequest {
                remote_address: case["peer"].as_str(),
                has_tunnel_header: TUNNEL_HEADERS
                    .iter()
                    .any(|name| headers.get(*name).is_some()),
                forwarded_for: headers.get("x-forwarded-for").map(Value::as_str),
            };
            let kind = classify_request_transport(&request);
            assert_eq!(kind.as_str(), case["kind"].as_str().unwrap_or(""), "{case}");
            assert_eq!(
                is_private_transport(kind),
                case["private"] == true,
                "{case}"
            );
            assert_eq!(
                transport_allowed_by_policy(kind, RemoteTransportPolicy::Any),
                case["allowedAny"] == true,
                "{case}"
            );
            assert_eq!(
                transport_allowed_by_policy(kind, RemoteTransportPolicy::PrivateE2eeOnly),
                case["allowedPrivate"] == true,
                "{case}"
            );
        }
    }

    #[test]
    fn reads_the_headers_node_reads() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-ray", HeaderValue::from_static(""));
        let request = TransportRequest::from_headers(Some("127.0.0.1"), &headers);
        assert_eq!(
            classify_request_transport(&request),
            RequestTransportKind::Tunnel
        );

        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("100.72.10.4"));
        let request = TransportRequest::from_headers(Some("::ffff:127.0.0.1"), &headers);
        assert_eq!(
            classify_request_transport(&request),
            RequestTransportKind::Tailscale
        );

        let headers = HeaderMap::new();
        let request = TransportRequest::from_headers(None, &headers);
        assert_eq!(
            classify_request_transport(&request),
            RequestTransportKind::LanOrProxy
        );
    }

    #[test]
    fn refuses_a_forwarded_for_that_is_not_utf8() {
        let mut headers = HeaderMap::new();
        let Ok(value) = HeaderValue::from_bytes(b"127.0.0.1\xff") else {
            panic!("header value");
        };
        headers.insert("x-forwarded-for", value);
        let request = TransportRequest::from_headers(Some("127.0.0.1"), &headers);
        assert_eq!(
            classify_request_transport(&request),
            RequestTransportKind::LanOrProxy
        );
    }

    #[test]
    fn repeated_forwarded_for_headers_use_the_first() {
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", HeaderValue::from_static("203.0.113.9"));
        headers.append("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        let request = TransportRequest::from_headers(Some("127.0.0.1"), &headers);
        assert_eq!(
            classify_request_transport(&request),
            RequestTransportKind::LanOrProxy
        );
    }

    #[test]
    fn parses_only_known_policies() {
        assert_eq!(
            RemoteTransportPolicy::parse("any"),
            Some(RemoteTransportPolicy::Any)
        );
        assert_eq!(
            RemoteTransportPolicy::parse("private-e2ee-only"),
            Some(RemoteTransportPolicy::PrivateE2eeOnly)
        );
        assert_eq!(RemoteTransportPolicy::parse("ANY"), None);
        assert_eq!(RemoteTransportPolicy::parse(""), None);
    }
}
