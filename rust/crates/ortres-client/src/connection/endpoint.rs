//! Endpoint URLs, from `environment/endpoint.ts`, `authorization/remote.ts`,
//! `connection/compatibility.ts` and `connection/routes.ts`.

use crate::supervisor::reducer::{ConnectionRouteKind, ConnectionTargetKind};
use ortres_shared::host_classification::{
    is_local_loopback_host, is_private_network_host, is_shared_address_space_host, is_tailnet_host,
};
use reqwest::Url;

/// `ORCHESTRATION_PROTOCOL_VERSION`
pub(super) const ORCHESTRATION_PROTOCOL_VERSION: u64 = 2;
/// `ORCHESTRATION_PROTOCOL_VERSION_TEXT`
pub(super) const ORCHESTRATION_PROTOCOL_VERSION_TEXT: &str = "2";
/// `ORCHESTRATION_PROTOCOL_HEADER`
pub(super) const ORCHESTRATION_PROTOCOL_HEADER: &str = "x-t3-orchestration-protocol";
const ORCHESTRATION_PROTOCOL_QUERY_PARAM: &str = "orchestrationProtocol";
const CLIENT_CAPABILITIES_QUERY_PARAM: &str = "clientCapabilities";
/// `SETTINGS_SECRET_REFERENCES_CAPABILITY`, `HTTP_USAGE_LIMIT_SOURCES_CAPABILITY`
const CLIENT_CAPABILITIES: &str = "settingsSecretReferences,httpUsageLimitSources";

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EndpointError {
    #[error("The server address is not a valid URL.")]
    Invalid,
    #[error("This server address does not start with a supported scheme.")]
    UnsupportedScheme,
    #[error("The HTTP client could not be started.")]
    Client,
}

/// Where one environment answers.
#[derive(Clone, Debug)]
pub(super) struct Endpoint {
    http_base: Url,
    ws_base: Url,
    pub route: ConnectionRouteKind,
}

impl Endpoint {
    /// Accepts the server's `http://host:port` or `https://host` address. Credentials, query and fragment are
    /// dropped: a pairing link's one-time token must not travel on.
    pub fn parse(address: &str) -> Result<Self, EndpointError> {
        let mut http_base = Url::parse(address.trim()).map_err(|_| EndpointError::Invalid)?;
        let socket_scheme = match http_base.scheme() {
            "http" => "ws",
            "https" => "wss",
            _ => return Err(EndpointError::UnsupportedScheme),
        };
        http_base.set_query(None);
        http_base.set_fragment(None);
        http_base.set_path("/");
        let _ = http_base.set_username("");
        let _ = http_base.set_password(None);
        let route = url_route_kind(&http_base);
        let mut ws_base = http_base.clone();
        ws_base
            .set_scheme(socket_scheme)
            .map_err(|()| EndpointError::Invalid)?;
        Ok(Self {
            http_base,
            ws_base,
            route,
        })
    }

    pub fn is_secure(&self) -> bool {
        self.http_base.scheme() == "https"
    }

    /// A server on this machine keeps connecting while the device reports offline.
    pub fn target(&self) -> ConnectionTargetKind {
        if self.route == ConnectionRouteKind::Loopback {
            ConnectionTargetKind::Primary
        } else {
            ConnectionTargetKind::Bearer
        }
    }

    /// `environmentEndpointUrl`
    pub fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.http_base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.clear().extend(segments);
        }
        url
    }

    /// A WebSocket route of the environment, without a ticket.
    pub(super) fn socket_path(&self, segments: &[&str]) -> Url {
        let mut url = self.ws_base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.clear().extend(segments);
        }
        url
    }

    /// `rpcSocketUrl`, `appendOrchestrationProtocol` and the session's `frameParts` flag. The
    /// result holds the single-use ticket, so it must not reach a log or an error.
    pub fn socket_url(&self, ticket: &str) -> Url {
        let mut url = self.ws_base.clone();
        url.set_path("/ws");
        url.query_pairs_mut()
            .append_pair("wsTicket", ticket)
            .append_pair(
                ORCHESTRATION_PROTOCOL_QUERY_PARAM,
                ORCHESTRATION_PROTOCOL_VERSION_TEXT,
            )
            .append_pair(CLIENT_CAPABILITIES_QUERY_PARAM, CLIENT_CAPABILITIES)
            .append_pair(ortres_protocol::frame::FRAME_PARTS_QUERY_PARAM, "1")
            .append_pair(ortres_protocol::frame::FRAME_COMPRESSION_QUERY_PARAM, "1");
        url
    }
}

/// The kind of route an address is, or `None` when it is not a server address.
pub fn route_kind(address: &str) -> Option<ConnectionRouteKind> {
    Endpoint::parse(address).ok().map(|endpoint| endpoint.route)
}

/// `directAddressKind`
fn url_route_kind(url: &Url) -> ConnectionRouteKind {
    let host = url.host_str().unwrap_or_default();
    if is_local_loopback_host(host) {
        ConnectionRouteKind::Loopback
    } else if is_tailnet_host(host) {
        ConnectionRouteKind::Tailnet
    } else if is_shared_address_space_host(host) {
        ConnectionRouteKind::Vpn
    } else if is_private_network_host(host) {
        ConnectionRouteKind::Lan
    } else {
        ConnectionRouteKind::Public
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn socket_url_carries_only_the_ticket() {
        let endpoint = Endpoint::parse("http://user:pw@127.0.0.1:3773/pair?token=one#x").unwrap();
        assert_eq!(
            endpoint.socket_url("t k").as_str(),
            "ws://127.0.0.1:3773/ws?wsTicket=t+k&orchestrationProtocol=2&clientCapabilities=settingsSecretReferences%2ChttpUsageLimitSources&frameParts=1&compressFrames=1"
        );
        assert_eq!(
            endpoint
                .url(&["api", "orchestration", "threads", "a/b?c"])
                .as_str(),
            "http://127.0.0.1:3773/api/orchestration/threads/a%2Fb%3Fc"
        );
    }

    #[test]
    fn an_https_address_keeps_its_socket_encrypted() {
        let endpoint = Endpoint::parse("https://box.example.com/pair#x").unwrap();
        assert!(endpoint.is_secure());
        assert_eq!(
            endpoint.socket_path(&["api", "x"]).as_str(),
            "wss://box.example.com/api/x"
        );
        assert!(
            endpoint
                .socket_url("t")
                .as_str()
                .starts_with("wss://box.example.com/ws?wsTicket=t&")
        );
    }

    #[test]
    fn classifies_addresses() {
        let kind = |address: &str| Endpoint::parse(address).map(|endpoint| endpoint.route);
        assert_eq!(
            kind("http://localhost:1"),
            Ok(ConnectionRouteKind::Loopback)
        );
        assert_eq!(kind("http://[::1]:1"), Ok(ConnectionRouteKind::Loopback));
        assert_eq!(kind("http://192.168.1.4:1"), Ok(ConnectionRouteKind::Lan));
        assert_eq!(kind("http://100.80.1.4:1"), Ok(ConnectionRouteKind::Vpn));
        assert_eq!(
            kind("http://box.tail1.ts.net"),
            Ok(ConnectionRouteKind::Tailnet)
        );
        assert_eq!(kind("http://example.com"), Ok(ConnectionRouteKind::Public));
        assert_eq!(
            kind("https://box.tail1.ts.net"),
            Ok(ConnectionRouteKind::Tailnet)
        );
        assert_eq!(
            kind("ftp://example.com"),
            Err(EndpointError::UnsupportedScheme)
        );
        assert_eq!(kind("nope"), Err(EndpointError::Invalid));
    }
}
