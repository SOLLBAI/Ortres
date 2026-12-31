//! Connections to `https` servers. This crate brings no root certificates; the application says
//! which ones it trusts.

use super::endpoint::{Endpoint, EndpointError};
use reqwest::Url;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};
use std::sync::{Arc, OnceLock};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as SocketError, error::UrlError};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

static LOAD: OnceLock<fn() -> Vec<CertificateDer<'static>>> = OnceLock::new();
static CONFIG: OnceLock<Option<Arc<ClientConfig>>> = OnceLock::new();

/// Lets connections use `https`, trusting the certificates that `load` returns. It is called
/// once, for the first such address.
pub fn trust_certificates(load: fn() -> Vec<CertificateDer<'static>>) {
    let _ = LOAD.set(load);
}

fn config() -> Option<Arc<ClientConfig>> {
    let load = LOAD.get()?;
    CONFIG.get_or_init(|| client_config(load())).clone()
}

#[expect(
    deprecated,
    reason = "ring is the approved provider; it has no post-quantum key exchange"
)]
fn tls_provider() -> CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Without protocols to negotiate, both the requests and the socket stay with HTTP/1.1.
fn client_config(certificates: Vec<CertificateDer<'static>>) -> Option<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(certificates);
    let provider = Arc::new(tls_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(Arc::new(config))
}

/// The client for requests to `endpoint`.
pub(super) fn http_client(endpoint: &Endpoint) -> Result<reqwest::Client, EndpointError> {
    // A proxy would see the bearer token of a plain-HTTP server.
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if endpoint.is_secure() {
        let config = config().ok_or(EndpointError::UnsupportedScheme)?;
        builder = builder.use_preconfigured_tls(ClientConfig::clone(&config));
    }
    builder.build().map_err(|_| EndpointError::Client)
}

/// Opens a WebSocket. The address may hold a ticket, so callers must not show the error.
pub(super) async fn open_socket(
    url: &Url,
    config: Option<WebSocketConfig>,
    disable_nagle: bool,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, SocketError> {
    let connector = if url.scheme() == "wss" {
        let tls = self::config().ok_or(SocketError::Url(UrlError::TlsFeatureNotEnabled))?;
        Connector::Rustls(tls)
    } else {
        Connector::Plain
    };
    tokio_tungstenite::connect_async_tls_with_config(
        url.as_str(),
        config,
        disable_nagle,
        Some(connector),
    )
    .await
    .map(|(socket, _)| socket)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn an_https_address_needs_trusted_certificates() {
        let plain = Endpoint::parse("http://127.0.0.1:1").unwrap();
        assert!(http_client(&plain).is_ok());
        let secure = Endpoint::parse("https://example.com").unwrap();
        assert_eq!(
            http_client(&secure).err(),
            Some(EndpointError::UnsupportedScheme)
        );
        trust_certificates(Vec::new);
        assert!(http_client(&secure).is_ok());
    }
}
