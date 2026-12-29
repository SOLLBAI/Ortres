use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use pretty_assertions::assert_eq;
use tokio::sync::oneshot;

use super::*;

/// A machine with fixed names and addresses, whose connections all reach a local target.
struct Machine {
    own: Vec<IpAddr>,
    target: SocketAddr,
    dialed: Mutex<Vec<SocketAddr>>,
    own_asked: AtomicUsize,
    /// Set, connections never answer; it fires when one is given up.
    stalled: Mutex<Option<oneshot::Sender<()>>>,
}

impl Machine {
    fn new(own: &[&str], target: SocketAddr) -> Arc<Self> {
        Arc::new(Self {
            own: own.iter().map(|address| address.parse().unwrap()).collect(),
            target,
            dialed: Mutex::default(),
            own_asked: AtomicUsize::new(0),
            stalled: Mutex::default(),
        })
    }
}

impl ProxyHost for Machine {
    fn lookup(&self, host: String) -> BoxFuture<'static, io::Result<Vec<IpAddr>>> {
        let addresses: &[&str] = match host.as_str() {
            "localhost" => &["::1", "127.0.0.1"],
            "cdn.fake-ip.test" => &["198.18.2.40"],
            "mixed.fake-ip.test" => &["198.18.2.41", "10.0.0.1"],
            "public.test" => &["93.184.215.14"],
            "half.test" => &["93.184.215.14", "192.168.1.9"],
            _ => &[],
        };
        let addresses = addresses.iter().map(|a| a.parse().unwrap()).collect();
        async move { Ok(addresses) }.boxed()
    }

    fn own_addresses(&self, _asked: Vec<IpAddr>) -> BoxFuture<'static, Vec<IpAddr>> {
        self.own_asked.fetch_add(1, Ordering::SeqCst);
        let own = self.own.clone();
        async move { own }.boxed()
    }

    fn connect(&self, address: SocketAddr) -> BoxFuture<'static, io::Result<TcpStream>> {
        self.dialed.lock().unwrap().push(address);
        if let Some(given_up) = self.stalled.lock().unwrap().take() {
            return async move {
                let _given_up = GivenUp(Some(given_up));
                std::future::pending().await
            }
            .boxed();
        }
        TcpStream::connect(self.target).boxed()
    }
}

struct GivenUp(Option<oneshot::Sender<()>>);

impl Drop for GivenUp {
    fn drop(&mut self) {
        if let Some(given_up) = self.0.take() {
            let _ = given_up.send(());
        }
    }
}

const OWN: [&str; 3] = ["127.0.0.1", "203.0.114.7", "2a00:1450::7"];

fn nowhere() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 9))
}

fn ipv4_target(address: &str, port: u16) -> Vec<u8> {
    let mut target = vec![1];
    target.extend(address.parse::<Ipv4Addr>().unwrap().octets());
    target.extend(port.to_be_bytes());
    target
}

fn ipv6_target(address: &str, port: u16) -> Vec<u8> {
    let mut target = vec![4];
    target.extend(address.parse::<Ipv6Addr>().unwrap().octets());
    target.extend(port.to_be_bytes());
    target
}

fn domain_target(host: &str, port: u16) -> Vec<u8> {
    let mut target = vec![3, u8::try_from(host.len()).unwrap()];
    target.extend(host.bytes());
    target.extend(port.to_be_bytes());
    target
}

/// The reply code, and the connection.
async fn connect_through(port: u16, target: &[u8]) -> (u8, TcpStream) {
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    client.write_all(&[5, 1, 0, 5, 1, 0]).await.unwrap();
    client.write_all(target).await.unwrap();
    let mut answer = [0_u8; 12];
    client.read_exact(&mut answer).await.unwrap();
    (answer[3], client)
}

#[tokio::test]
async fn refuses_loopback_and_private_targets_by_address_or_by_name() {
    let machine = Machine::new(&OWN, nowhere());
    let proxy = public_proxy(machine.clone()).await.unwrap();
    for target in [
        ipv4_target("127.0.0.1", 80),
        ipv4_target("10.1.2.3", 80),
        ipv4_target("169.254.169.254", 80),
        ipv4_target("198.18.0.1", 80),
        domain_target("localhost", 80),
        domain_target("half.test", 80),
        domain_target("unknown.test", 80),
        ipv6_target("64:ff9b::7f00:1", 80),
        ipv6_target("64:ff9b::a00:1", 80),
        ipv6_target("2002:7f00:1::1", 80),
        ipv6_target("2001::1", 80),
        ipv6_target("::7f00:1", 80),
        ipv6_target("::ffff:10.0.0.1", 80),
        ipv6_target("fd00::1", 80),
        ipv6_target("fec0::1", 80),
        ipv4_target("168.63.129.16", 80),
    ] {
        assert_eq!(
            connect_through(proxy.port, &target).await.0,
            2,
            "{target:?}"
        );
    }
    // The fixed ranges refused all of these, without the machine's addresses.
    assert_eq!(machine.own_asked.load(Ordering::SeqCst), 0);
    let (code, _) = connect_through(proxy.port, &ipv4_target("1.1.1.1", 0)).await;
    assert_eq!(code, 7);
    assert_eq!(*machine.dialed.lock().unwrap(), []);
}

#[tokio::test]
async fn refuses_fake_ip_names_and_records_hosts_whose_every_address_is_fake() {
    let proxy = public_proxy(Machine::new(&OWN, nowhere())).await.unwrap();
    for host in ["cdn.fake-ip.test", "mixed.fake-ip.test"] {
        let (code, _) = connect_through(proxy.port, &domain_target(host, 443)).await;
        assert_eq!(code, 2);
    }
    let hosts = proxy.fake_ip_hosts.lock().unwrap().clone();
    assert_eq!(
        hosts.into_iter().collect::<Vec<_>>(),
        [("cdn.fake-ip.test".to_owned(), "198.18.2.40".to_owned())]
    );
}

#[tokio::test]
async fn refuses_every_address_this_machine_holds_even_a_public_one() {
    let proxy = public_proxy(Machine::new(&OWN, nowhere())).await.unwrap();
    for target in [
        ipv4_target("203.0.114.7", 80),
        ipv6_target("::ffff:203.0.114.7", 80),
        ipv6_target("64:ff9b::cb00:7207", 80),
        ipv6_target("2a00:1450::7", 80),
    ] {
        assert_eq!(
            connect_through(proxy.port, &target).await.0,
            2,
            "{target:?}"
        );
    }
    // Not knowing its own addresses, it lets nothing through.
    let proxy = public_proxy(Machine::new(&[], nowhere())).await.unwrap();
    let (code, _) = connect_through(proxy.port, &ipv4_target("1.1.1.1", 80)).await;
    assert_eq!(code, 2);
}

#[test]
fn asks_about_every_form_of_an_address() {
    let addresses = [
        "1.1.1.1",
        "::ffff:203.0.114.7",
        "64:ff9b::cb00:7207",
        "2002:cb00:7207::1",
        "2a00:1450::7",
    ];
    let addresses: Vec<IpAddr> = addresses.iter().map(|text| text.parse().unwrap()).collect();
    let asked: Vec<String> = compared(&addresses)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        asked,
        [
            "1.1.1.1",
            "203.0.114.7",
            "64:ff9b::cb00:7207",
            "203.0.114.7",
            "2002:cb00:7207::1",
            "203.0.114.7",
            "2a00:1450::7",
        ]
    );
}

#[cfg(windows)]
#[tokio::test]
async fn knows_the_addresses_of_this_machine() {
    let elsewhere: Vec<IpAddr> = ["1.1.1.1", "192.0.2.1", "2606:4700::1111"]
        .iter()
        .map(|text| text.parse().unwrap())
        .collect();
    // What the way out of this machine starts from; no packet is sent.
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).unwrap();
    let own = socket.local_addr().unwrap().ip();

    let mut asked = elsewhere.clone();
    asked.push(own);
    let held = SystemProxyHost.own_addresses(asked).await;

    assert_eq!(held, [IpAddr::V4(Ipv4Addr::LOCALHOST), own]);
    assert!(is_local(own, &held));
    assert!(!elsewhere.iter().any(|address| is_local(*address, &held)));
}

#[tokio::test]
async fn connects_to_the_address_it_checked_and_passes_the_bytes() {
    let target = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = target.local_addr().unwrap();
    let (served, done) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = target.accept().await.unwrap();
        let mut request = [0_u8; 4];
        stream.read_exact(&mut request).await.unwrap();
        stream.write_all(b"pong").await.unwrap();
        served.send(request).unwrap();
    });
    let machine = Machine::new(&OWN, address);
    let proxy = public_proxy(machine.clone()).await.unwrap();
    let (code, mut client) = connect_through(proxy.port, &domain_target("public.test", 8080)).await;
    assert_eq!(code, 0);
    client.write_all(b"ping").await.unwrap();
    let mut answer = [0_u8; 4];
    client.read_exact(&mut answer).await.unwrap();
    assert_eq!((&done.await.unwrap(), &answer), (b"ping", b"pong"));
    assert_eq!(
        *machine.dialed.lock().unwrap(),
        ["93.184.215.14:8080".parse().unwrap()]
    );
}

#[tokio::test]
async fn closes_every_connection_when_its_scope_closes() {
    let proxy = public_proxy(Machine::new(&OWN, nowhere())).await.unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port))
        .await
        .unwrap();
    client.write_all(&[5, 1, 0]).await.unwrap();
    let mut answer = [0_u8; 2];
    client.read_exact(&mut answer).await.unwrap();
    drop(proxy);
    let closed = tokio::time::timeout(Duration::from_secs(10), client.read(&mut answer)).await;
    assert!(matches!(closed, Ok(Ok(0) | Err(_))));
}

/// A runtime with three blocking threads, of which lookups may hold two.
#[test]
fn names_that_never_answer_leave_the_blocking_pool_free() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(MAX_LOOKUPS + 1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let permits = Arc::new(Semaphore::new(MAX_LOOKUPS));
        let started = Arc::new(AtomicUsize::new(0));
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let mut lookups = Vec::new();
        for _ in 0..MAX_LOOKUPS + 3 {
            let (started, released) = (Arc::clone(&started), Arc::clone(&released));
            lookups.push(tokio::spawn(bounded_lookup(
                Arc::clone(&permits),
                move || {
                    started.fetch_add(1, Ordering::SeqCst);
                    // Until the sender is dropped.
                    let _ = released.lock().unwrap().recv();
                    Ok(Vec::new())
                },
            )));
        }
        tokio::task::yield_now().await;
        tokio::task::spawn_blocking(|| {}).await.unwrap();
        // Those that wait are dropped, as with their connections.
        for waiting in lookups.drain(MAX_LOOKUPS..) {
            waiting.abort();
            assert!(waiting.await.unwrap_err().is_cancelled());
        }
        drop(release);
        for lookup in lookups {
            lookup.await.unwrap().unwrap();
        }
        let _all = permits
            .acquire_many(u32::try_from(MAX_LOOKUPS).unwrap())
            .await
            .unwrap();
        assert_eq!(started.load(Ordering::SeqCst), MAX_LOOKUPS);
    });
}

#[tokio::test(start_paused = true)]
async fn requests_share_one_read_of_the_addresses_for_a_second() {
    let last = OwnAddresses::default();
    let reads = Arc::new(AtomicUsize::new(0));
    let read = || {
        let reads = Arc::clone(&reads);
        recent_addresses(Arc::clone(&last), move || {
            reads.fetch_add(1, Ordering::SeqCst);
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]
        })
    };
    let (first, second) = tokio::join!(read(), read());
    assert_eq!(first, second);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    tokio::time::advance(OWN_ADDRESSES_AGE).await;
    assert_eq!(read().await, first);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn gives_up_connecting_when_the_client_leaves() {
    let machine = Machine::new(&OWN, nowhere());
    let (given_up, gave_up) = oneshot::channel();
    *machine.stalled.lock().unwrap() = Some(given_up);
    let proxy = public_proxy(machine.clone()).await.unwrap();
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port))
        .await
        .unwrap();
    client.write_all(&[5, 1, 0, 5, 1, 0]).await.unwrap();
    client
        .write_all(&domain_target("public.test", 80))
        .await
        .unwrap();
    client.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), gave_up)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn accepts_no_more_while_it_holds_its_limit() {
    let proxy = proxy_holding(2, Machine::new(&OWN, nowhere()))
        .await
        .unwrap();
    let greet = || async {
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port))
            .await
            .unwrap();
        client.write_all(&[5, 1, 0]).await.unwrap();
        client
    };
    let mut answer = [0_u8; 2];
    let mut first = greet().await;
    first.read_exact(&mut answer).await.unwrap();
    let mut second = greet().await;
    second.read_exact(&mut answer).await.unwrap();
    let mut third = greet().await;
    let waits = tokio::time::timeout(Duration::from_millis(200), third.read_exact(&mut answer));
    assert!(waits.await.is_err());
    drop(first);
    tokio::time::timeout(Duration::from_secs(10), third.read_exact(&mut answer))
        .await
        .unwrap()
        .unwrap();
}
