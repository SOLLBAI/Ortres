//! Port of `apps/server/src/htmlRender/publicProxy.ts`: the SOCKS5 proxy the preview browser must
//! go through. It connects only to public addresses, and only to the ones it checked.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs as _};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
#[cfg(windows)]
use tokio::net::TcpSocket;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::{AbortHandle, JoinSet};
#[cfg(any(test, not(windows)))]
use tokio::time::Instant;

// The blocked ranges of TypeScript. They are not those of the webhook check.
const LOCAL_V4: [([u8; 4], u32); 10] = [
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    // Azure's platform endpoint.
    ([168, 63, 129, 16], 32),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([224, 0, 0, 0], 3),
];
/// IPv4-carrying IPv6 ranges that translators may route without checking, and local ones.
const LOCAL_V6: [([u16; 3], u32); 7] = [
    ([0, 0, 0], 96),
    ([0x64, 0xff9b, 1], 48),
    ([0x2001, 0, 0], 32),
    ([0xfc00, 0, 0], 7),
    ([0xfe80, 0, 0], 10),
    ([0xfec0, 0, 0], 10),
    ([0xff00, 0, 0], 8),
];
const MAX_FAKE_IP_HOSTS: usize = 3;
const MAX_EARLY_BYTES: usize = 64 * 1024;
/// What Node gives each address but the last before it tries the next.
const ATTEMPT_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_CONNECTIONS: usize = 128;
/// `getaddrinfo` holds a blocking thread until it answers, and the whole process has few.
const MAX_LOOKUPS: usize = 2;
#[cfg(any(test, not(windows)))]
const OWN_ADDRESSES_AGE: Duration = Duration::from_secs(1);

fn in_v4(address: Ipv4Addr, (network, prefix): ([u8; 4], u32)) -> bool {
    (u32::from(address) ^ u32::from(Ipv4Addr::from(network))) >> (32 - prefix) == 0
}

fn in_v6(address: Ipv6Addr, (network, prefix): ([u16; 3], u32)) -> bool {
    let network = (u128::from(network[0]) << 112)
        | (u128::from(network[1]) << 96)
        | (u128::from(network[2]) << 80);
    (u128::from(address) ^ network) >> (128 - prefix) == 0
}

/// Fake-IP DNS of Clash and Mihomo answers from here.
fn is_fake_ip(address: IpAddr) -> bool {
    matches!(address, IpAddr::V4(address) if in_v4(address, ([198, 18, 0, 0], 15)))
}

/// The translated IPv4 of a NAT64 or 6to4 address.
fn embedded_ipv4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let groups = address.segments();
    let at = if groups[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        6
    } else if groups[0] == 0x2002 {
        1
    } else {
        return None;
    };
    let [a, b] = groups[at].to_be_bytes();
    let [c, d] = groups[at + 1].to_be_bytes();
    Some(Ipv4Addr::new(a, b, c, d))
}

/// Each of `addresses` as [`is_local`] compares it with those of this machine, with the IPv4
/// addresses that they carry.
fn compared(addresses: &[IpAddr]) -> Vec<IpAddr> {
    let forms = addresses.iter().flat_map(|address| {
        let carried = match address {
            IpAddr::V4(_) => None,
            IpAddr::V6(address) => embedded_ipv4(*address).map(IpAddr::V4),
        };
        [Some(address.to_canonical()), carried]
    });
    forms.flatten().collect()
}

/// `isLocal`. As `net.BlockList` does, an IPv4-mapped address also meets the IPv4 rules.
fn is_local(address: IpAddr, own: &[IpAddr]) -> bool {
    let canonical = address.to_canonical();
    if own.iter().any(|own| own.to_canonical() == canonical) {
        return true;
    }
    match address {
        IpAddr::V4(address) => LOCAL_V4.iter().any(|&range| in_v4(address, range)),
        IpAddr::V6(address) => {
            LOCAL_V6.iter().any(|&range| in_v6(address, range))
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| is_local(IpAddr::V4(mapped), own))
                || embedded_ipv4(address)
                    .is_some_and(|embedded| is_local(IpAddr::V4(embedded), own))
        }
    }
}

/// The names that fake-IP DNS answered for, each with its first address, in the order met.
pub type FakeIpHosts = Arc<Mutex<IndexMap<String, String>>>;

/// What the proxy asks of the machine.
pub trait ProxyHost: Send + Sync + 'static {
    /// `dns.lookup(host, { all: true, verbatim: true })`.
    fn lookup(&self, host: String) -> BoxFuture<'static, io::Result<Vec<IpAddr>>>;
    /// `os.networkInterfaces()`: the addresses this machine holds, at least those of `asked`. An
    /// empty list refuses all.
    fn own_addresses(&self, asked: Vec<IpAddr>) -> BoxFuture<'static, Vec<IpAddr>>;
    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<TcpStream>>;
}

pub struct SystemProxyHost;

/// Dropped while it waits for a permit, the lookup never starts.
async fn bounded_lookup(
    permits: Arc<Semaphore>,
    resolve: impl FnOnce() -> io::Result<Vec<IpAddr>> + Send + 'static,
) -> io::Result<Vec<IpAddr>> {
    let permit = permits.acquire_owned().await.map_err(io::Error::other)?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        resolve()
    })
    .await
    .map_err(io::Error::other)?
}

/// When the machine's addresses were last read, and what they were.
#[cfg(any(test, not(windows)))]
type OwnAddresses = Arc<tokio::sync::Mutex<Option<(Instant, Vec<IpAddr>)>>>;

/// One read serves every request for a while, and only one runs at a time.
#[cfg(any(test, not(windows)))]
async fn recent_addresses(
    last: OwnAddresses,
    read: impl FnOnce() -> Vec<IpAddr> + Send + 'static,
) -> Vec<IpAddr> {
    // A task of its own, so a dropped caller does not let a second read start beside this one.
    tokio::spawn(async move {
        let mut last = last.lock_owned().await;
        if let Some((at, own)) = &*last
            && at.elapsed() < OWN_ADDRESSES_AGE
        {
            return own.clone();
        }
        let own = tokio::task::spawn_blocking(read).await.unwrap_or_default();
        *last = Some((Instant::now(), own.clone()));
        own
    })
    .await
    .unwrap_or_default()
}

/// Whether this machine may hold `address`: a socket can be given only such a one. Without
/// `listen`, so that no firewall asks the user about it.
#[cfg(windows)]
fn may_be_held(address: IpAddr) -> bool {
    /// This machine has no IPv6 at all.
    const WSAEAFNOSUPPORT: i32 = 10047;
    let socket = match address {
        IpAddr::V4(_) => TcpSocket::new_v4(),
        IpAddr::V6(_) => TcpSocket::new_v6(),
    };
    let given = socket.and_then(|socket| socket.bind(SocketAddr::new(address, 0)));
    !given.is_err_and(|error| {
        error.kind() == io::ErrorKind::AddrNotAvailable
            || error.raw_os_error() == Some(WSAEAFNOSUPPORT)
    })
}

/// Windows lists its addresses only to `unsafe` calls, or in `ipconfig`'s words in the language of
/// the user. Loopback is in the answer, unless it cannot be told what this machine holds.
#[cfg(windows)]
fn held_among(asked: &[IpAddr]) -> Vec<IpAddr> {
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    if !may_be_held(loopback) {
        return Vec::new();
    }
    let held = asked
        .iter()
        .copied()
        .filter(|address| may_be_held(*address));
    std::iter::once(loopback).chain(held).collect()
}

impl ProxyHost for SystemProxyHost {
    fn lookup(&self, host: String) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        static LOOKUPS: LazyLock<Arc<Semaphore>> =
            LazyLock::new(|| Arc::new(Semaphore::new(MAX_LOOKUPS)));
        bounded_lookup(Arc::clone(&LOOKUPS), move || {
            let addresses = (host.as_str(), 0).to_socket_addrs()?;
            Ok(addresses.map(|address| address.ip()).collect())
        })
        .boxed()
    }

    #[cfg(windows)]
    fn own_addresses(&self, asked: Vec<IpAddr>) -> BoxFuture<'static, Vec<IpAddr>> {
        std::future::ready(held_among(&asked)).boxed()
    }

    #[cfg(not(windows))]
    fn own_addresses(&self, _asked: Vec<IpAddr>) -> BoxFuture<'static, Vec<IpAddr>> {
        static LAST: LazyLock<OwnAddresses> = LazyLock::new(OwnAddresses::default);
        recent_addresses(Arc::clone(&LAST), || {
            ortres_shared::host_process::interface_addresses()
                .iter()
                .filter_map(|address| address.parse().ok())
                .collect()
        })
        .boxed()
    }

    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<TcpStream>> {
        TcpStream::connect(address).boxed()
    }
}

/// The addresses to connect to, only when none of them is local.
async fn public_addresses(
    host: &str,
    machine: &dyn ProxyHost,
    fake_ip_hosts: &FakeIpHosts,
) -> Option<Vec<IpAddr>> {
    let literal = host.parse::<IpAddr>().ok();
    let addresses = match literal {
        Some(address) => vec![address],
        None => machine.lookup(host.to_owned()).await.unwrap_or_default(),
    };
    let first = *addresses.first()?;
    let local = |own: &[IpAddr]| addresses.iter().any(|address| is_local(*address, own));
    // The fixed ranges first: what they refuse needs no list of this machine's addresses.
    if !local(&[]) {
        let own = machine.own_addresses(compared(&addresses)).await;
        // Not knowing what this machine holds is not knowing what is safe.
        if own.is_empty() {
            return None;
        }
        if !local(&own) {
            return Some(addresses);
        }
    }
    if literal.is_none() && addresses.iter().all(|address| is_fake_ip(*address)) {
        let mut hosts = fake_ip_hosts.lock().unwrap_or_else(PoisonError::into_inner);
        if hosts.len() < MAX_FAKE_IP_HOSTS && !hosts.contains_key(host) {
            hosts.insert(host.to_owned(), first.to_string());
        }
    }
    None
}

/// Tries every checked address, so a broken IPv6 route does not block IPv4.
async fn connect_any(
    addresses: &[IpAddr],
    port: u16,
    machine: &dyn ProxyHost,
) -> Option<TcpStream> {
    for (index, address) in addresses.iter().enumerate() {
        let attempt = machine.connect(SocketAddr::new(*address, port));
        let connected = if index + 1 < addresses.len() {
            tokio::time::timeout(ATTEMPT_TIMEOUT, attempt).await.ok()
        } else {
            Some(attempt.await)
        };
        if let Some(Ok(stream)) = connected {
            return Some(stream);
        }
    }
    None
}

/// SOCKS5 (RFC 1928) replies: success, refused by rule, command unsupported.
const fn reply(code: u8) -> [u8; 10] {
    [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
}

struct Request {
    command: u8,
    host: String,
    port: u16,
    /// Where the bytes after the request start.
    end: usize,
}

enum Read {
    Short,
    Malformed,
    Request(Request),
}

fn read_request(data: &[u8]) -> Read {
    if data.len() < 5 {
        return Read::Short;
    }
    if data[0] != 5 || data[2] != 0 {
        return Read::Malformed;
    }
    let kind = data[3];
    let end = match kind {
        1 => 10,
        3 => 7 + usize::from(data[4]),
        4 => 22,
        _ => return Read::Malformed,
    };
    if data.len() < end {
        return Read::Short;
    }
    let host = match kind {
        1 => Ipv4Addr::new(data[4], data[5], data[6], data[7]).to_string(),
        // `toString("latin1")`.
        3 => data[5..5 + usize::from(data[4])]
            .iter()
            .map(|byte| char::from(*byte))
            .collect(),
        _ => {
            let mut groups = [0_u8; 16];
            groups.copy_from_slice(&data[4..20]);
            Ipv6Addr::from(groups).to_string()
        }
    };
    Read::Request(Request {
        command: data[1],
        host,
        port: u16::from_be_bytes([data[end - 2], data[end - 1]]),
        end,
    })
}

/// Appends what the client sends next; `false` when it is gone.
async fn receive(client: &mut TcpStream, data: &mut Vec<u8>) -> bool {
    let mut chunk = [0_u8; 4096];
    match client.read(&mut chunk).await {
        Ok(0) | Err(_) => false,
        Ok(length) => {
            data.extend_from_slice(&chunk[..length]);
            true
        }
    }
}

async fn end_with(client: &mut TcpStream, answer: &[u8]) {
    if client.write_all(answer).await.is_ok() {
        let _ = client.shutdown().await;
    }
}

/// Runs `work` while the client stays, holding what it sends meanwhile. `None` when it left or
/// sent too much, which drops `work`.
async fn while_open<T>(
    client: &mut TcpStream,
    early: &mut Vec<u8>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            done = &mut work => return Some(done),
            received = receive(client, early) => {
                if !received || early.len() > MAX_EARLY_BYTES {
                    return None;
                }
            }
        }
    }
}

async fn serve(mut client: TcpStream, machine: Arc<dyn ProxyHost>, fake_ip_hosts: FakeIpHosts) {
    let mut data = Vec::new();
    loop {
        if data.len() >= 2 && data.len() >= 2 + usize::from(data[1]) {
            break;
        }
        if !receive(&mut client, &mut data).await {
            return;
        }
    }
    let methods = 2 + usize::from(data[1]);
    if data[0] != 5 || !data[2..methods].contains(&0) {
        return end_with(&mut client, &[5, 0xff]).await;
    }
    data.drain(..methods);
    if client.write_all(&[5, 0]).await.is_err() {
        return;
    }
    let request = loop {
        match read_request(&data) {
            Read::Request(request) if request.command == 1 && request.port != 0 => break request,
            Read::Request(_) | Read::Malformed => {
                return end_with(&mut client, &reply(7)).await;
            }
            Read::Short => {
                if !receive(&mut client, &mut data).await {
                    return;
                }
            }
        }
    };
    let mut early = data.split_off(request.end);
    let resolving = public_addresses(&request.host, machine.as_ref(), &fake_ip_hosts);
    let Some(addresses) = while_open(&mut client, &mut early, resolving).await else {
        return;
    };
    let Some(addresses) = addresses else {
        return end_with(&mut client, &reply(2)).await;
    };
    let connecting = connect_any(&addresses, request.port, machine.as_ref());
    let Some(Some(mut upstream)) = while_open(&mut client, &mut early, connecting).await else {
        return;
    };
    if client.write_all(&reply(0)).await.is_err() || upstream.write_all(&early).await.is_err() {
        return;
    }
    let (mut client_read, mut client_write) = client.split();
    let (mut upstream_read, mut upstream_write) = upstream.split();
    // Either side ending ends both, as Node's sockets do.
    tokio::select! {
        _ = tokio::io::copy(&mut client_read, &mut upstream_write) => {}
        _ = tokio::io::copy(&mut upstream_read, &mut client_write) => {}
    }
}

/// `publicProxy`. Dropping it closes the listener and every connection.
pub struct PublicProxy {
    pub port: u16,
    pub fake_ip_hosts: FakeIpHosts,
    accepting: AbortHandle,
}

impl Drop for PublicProxy {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

pub async fn public_proxy(machine: Arc<dyn ProxyHost>) -> io::Result<PublicProxy> {
    proxy_holding(MAX_CONNECTIONS, machine).await
}

async fn proxy_holding(
    max_connections: usize,
    machine: Arc<dyn ProxyHost>,
) -> io::Result<PublicProxy> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let fake_ip_hosts = FakeIpHosts::default();
    let hosts = Arc::clone(&fake_ip_hosts);
    let accepting = tokio::spawn(async move {
        // Aborting this task drops the set, which aborts every connection.
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept(), if connections.len() < max_connections => match accepted {
                    Ok((client, _)) => {
                        connections.spawn(serve(client, Arc::clone(&machine), Arc::clone(&hosts)));
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                },
                Some(_) = connections.join_next() => {}
            }
        }
    })
    .abort_handle();
    Ok(PublicProxy {
        port,
        fake_ip_hosts,
        accepting,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "public_proxy_tests.rs"]
mod tests;
