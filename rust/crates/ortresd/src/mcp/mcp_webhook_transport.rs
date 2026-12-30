#![allow(dead_code)]

//! Port of `apps/server/src/mcp/McpWebhookTransport.ts`.

use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;

/// Hosts that may receive webhooks although they are private or plain `http:`, for testing against
/// a local receiver. Comma-separated host names or addresses; unset denies them all.
pub const ALLOWED_HOSTS_ENV: &str = "ORTRES_MCP_WEBHOOK_ALLOWED_HOSTS";

const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

/// `allowedHosts`, from the value of [`ALLOWED_HOSTS_ENV`].
pub fn allowed_hosts(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .filter(|host| !js_trim(host).is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookAddressRejected {
    pub message: String,
}

impl fmt::Display for WebhookAddressRejected {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for WebhookAddressRejected {}

// The IANA special-purpose ranges that are not globally reachable.
const NOT_GLOBAL_V4: [([u8; 4], u32); 15] = [
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 88, 99, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];
// An IPv6 address must also be in global unicast, which leaves out every form that embeds an IPv4
// address.
const GLOBAL_UNICAST_V6: ([u16; 2], u32) = ([0x2000, 0], 3);
const NOT_GLOBAL_V6: [([u16; 2], u32); 4] = [
    ([0x2001, 0], 23),
    ([0x2001, 0x0db8], 32),
    ([0x2002, 0], 16),
    ([0x3fff, 0], 20),
];

fn in_v6(address: Ipv6Addr, (network, prefix): ([u16; 2], u32)) -> bool {
    let network = (u128::from(network[0]) << 112) | (u128::from(network[1]) << 96);
    (u128::from(address) ^ network) >> (128 - prefix) == 0
}

fn is_global(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => !NOT_GLOBAL_V4.iter().any(|&(network, prefix)| {
            (u32::from(address) ^ u32::from(Ipv4Addr::from(network))) >> (32 - prefix) == 0
        }),
        IpAddr::V6(address) => {
            in_v6(address, GLOBAL_UNICAST_V6)
                && !NOT_GLOBAL_V6.iter().any(|&range| in_v6(address, range))
        }
    }
}

/// `isGloballyRoutable`. Anything that is not an address is not.
pub fn is_globally_routable(address: &str) -> bool {
    address.parse().is_ok_and(is_global)
}

/// `dns.lookup(host, { all: true })`.
pub trait HostResolver: Send + Sync + 'static {
    fn resolve(&self, host: String) -> BoxFuture<'static, io::Result<Vec<IpAddr>>>;
}

/// The system resolver, off the runtime thread.
pub struct SystemResolver;

impl HostResolver for SystemResolver {
    fn resolve(&self, host: String) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        async move {
            let addresses = tokio::net::lookup_host((host, 0)).await?;
            Ok(addresses.map(|address| address.ip()).collect())
        }
        .boxed()
    }
}

/// `make`: the webhook address check and the client deliveries go through.
#[derive(Clone)]
pub struct McpWebhookTransport {
    allowed: Arc<HashSet<String>>,
    resolver: Arc<dyn HostResolver>,
}

fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
        .to_lowercase()
}

impl McpWebhookTransport {
    pub fn new(hosts: &[String]) -> Self {
        Self::with_resolver(hosts, Arc::new(SystemResolver))
    }

    pub fn with_resolver(hosts: &[String], resolver: Arc<dyn HostResolver>) -> Self {
        Self {
            allowed: Arc::new(
                hosts
                    .iter()
                    .map(|host| js_trim(host).to_lowercase())
                    .collect(),
            ),
            resolver,
        }
    }

    /// `check`.
    pub async fn check(&self, url: &Url) -> Result<(), WebhookAddressRejected> {
        let host = host_of(url);
        if self.allowed.contains(&host) {
            return Ok(());
        }
        let addresses = match host.parse::<IpAddr>() {
            Ok(address) => vec![address],
            // A subscribe holds its slot while this runs, and a delivery's request timeout does
            // not cover it, so a slow resolver counts as no answer.
            Err(_) => {
                match tokio::time::timeout(RESOLVE_TIMEOUT, self.resolver.resolve(host.clone()))
                    .await
                {
                    Ok(Ok(addresses)) => addresses,
                    _ => {
                        return Err(WebhookAddressRejected {
                            message: format!("{host} could not be resolved"),
                        });
                    }
                }
            }
        };
        if addresses.is_empty() || !addresses.into_iter().all(is_global) {
            return Err(WebhookAddressRejected {
                message: format!("{host} is not a public address"),
            });
        }
        Ok(())
    }

    /// `allowsPlaintext`.
    pub fn allows_plaintext(&self, url: &Url) -> bool {
        self.allowed.contains(&host_of(url))
    }

    /// `layerClient`. It resolves again as it connects and connects only to what it checked, so
    /// DNS rebinding cannot reach a private address; TLS still sees the host name. It follows no
    /// redirect, and takes no proxy, which would resolve the name itself. A URL that holds an
    /// address is not resolved, so [`Self::check`] must pass before each request.
    pub fn client(&self) -> reqwest::Result<reqwest::Client> {
        ortres_provider::outbound_client::trusting(reqwest::Client::builder())
            .dns_resolver(Arc::new(self.clone()))
            .redirect(Policy::none())
            .no_proxy()
            .build()
    }
}

impl Resolve for McpWebhookTransport {
    fn resolve(&self, name: Name) -> Resolving {
        let transport = self.clone();
        async move {
            let hostname = name.as_str().to_owned();
            let addresses = transport.resolver.resolve(hostname.clone()).await?;
            if !transport.allowed.contains(&hostname.to_lowercase())
                && (addresses.is_empty() || !addresses.iter().copied().all(is_global))
            {
                let refused = io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    format!("{hostname} is not a public address"),
                );
                return Err(Box::new(refused) as Box<dyn Error + Send + Sync>);
            }
            let addresses: Addrs = Box::new(
                addresses
                    .into_iter()
                    .map(|address| SocketAddr::new(address, 0)),
            );
            Ok(addresses)
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn treats_each_address_as_globally_routable_or_not() {
        for (address, routable) in [
            ("127.0.0.1", false),
            ("10.1.2.3", false),
            ("172.16.0.1", false),
            ("192.168.1.1", false),
            ("169.254.169.254", false),
            ("100.64.0.1", false),
            ("0.0.0.0", false),
            ("::1", false),
            ("fc00::1", false),
            ("fe80::1", false),
            ("::ffff:127.0.0.1", false),
            ("fec0::1", false),
            ("5f00::1", false),
            ("::ffff:0:102:304", false),
            ("8.8.8.8", true),
            ("2606:4700:4700::1111", true),
        ] {
            assert_eq!(is_globally_routable(address), routable, "{address}");
        }
    }

    #[tokio::test]
    async fn refuses_private_callbacks_unless_allowlisted_and_the_client_never_reaches_them() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 302 Found\r\nlocation: /target\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        let guard = McpWebhookTransport::new(&["127.0.0.1".to_owned()]);
        let url = |text: &str| Url::parse(text).unwrap();
        for refused in [
            "https://10.0.0.1/hook",
            "https://[::1]/hook",
            "https://localhost/hook",
        ] {
            assert!(guard.check(&url(refused)).await.is_err(), "{refused}");
        }
        guard
            .check(&url(&format!("http://127.0.0.1:{port}/hook")))
            .await
            .unwrap();
        assert!(guard.allows_plaintext(&url("http://127.0.0.1/hook")));
        assert!(!guard.allows_plaintext(&url("http://localhost/hook")));

        // A redirect comes back as it is, never followed.
        let client = guard.client().unwrap();
        let redirected = client
            .post(format!("http://127.0.0.1:{port}/redirect"))
            .send()
            .await
            .unwrap();
        assert_eq!(redirected.status().as_u16(), 302);
        server.await.unwrap();
        // The client resolves again when it connects, so a name for a private address fails there.
        let pinned = client
            .post(format!("http://localhost:{port}/target"))
            .send()
            .await
            .unwrap_err();
        assert!(format!("{pinned:?}").contains("localhost is not a public address"));
    }
}
