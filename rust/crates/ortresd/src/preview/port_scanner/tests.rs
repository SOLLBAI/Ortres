//! The cases of apps/server/src/preview/PortScanner.test.ts, and those of the bridge to Node.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::Failure;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::time::sleep;

use super::discovery::{
    AgentCommand, AgentCommandStopWatcher, CommandStop, GroupSignal, NodeRegistrations,
    OtherServerState, PortDiscovery, SignalError, StopFailure, TerminalProcesses, WebAnswer,
};
use super::parse::{
    self, AGENT_THREAD_ENV, CONFIGURED_URLS_MAX_ITEMS, PREVIEW_URL_MAX_LENGTH, ProcessTable,
    ProcessTableRow, Server, TerminalOwner, Variables,
};
use super::rpc::{self, for_tests as rpc_for_tests};
use super::testkit::{Host, NODE, SERVER, page, printed};

const PORT: u16 = 43_123;
const HTML: &str = "text/html";
/// Just past a poll, or past the time a probe is cached.
const POLL: Duration = Duration::from_millis(3_010);
const PROBE_EXPIRY: Duration = Duration::from_millis(15_010);

fn urls(urls: &[&str]) -> Vec<String> {
    urls.iter().map(|url| (*url).to_owned()).collect()
}

fn listed(servers: &[Server]) -> Vec<&str> {
    servers.iter().map(|server| server.url.as_str()).collect()
}

fn ports(servers: &[Server]) -> Vec<u16> {
    servers.iter().map(|server| server.port).collect()
}

/// A Linux host without `/proc`, where `lsof` lists process 1234 on [`PORT`].
fn lsof_host() -> Host {
    let mut host = Host::new("linux");
    host.on_command = Box::new(|_, _| printed(format!("p1234\ncnode\nn*:{PORT}\n")));
    host
}

fn own(discovery: &PortDiscovery, pids: &[u64]) {
    discovery.register_terminal_processes("scanner-thread", "scanner-terminal", pids);
}

type Snapshots = Arc<Mutex<Vec<Vec<Server>>>>;

fn collect() -> (Snapshots, impl Fn(Vec<Server>) + Send + Sync + 'static) {
    let snapshots = Snapshots::default();
    let into = Arc::clone(&snapshots);
    (snapshots, move |servers| into.lock().unwrap().push(servers))
}

fn last_url(snapshots: &Snapshots) -> Option<String> {
    let snapshots = snapshots.lock().unwrap();
    Some(snapshots.last()?.first()?.url.clone())
}

#[tokio::test(start_paused = true)]
async fn keeps_a_full_configured_url_when_the_server_root_fails() {
    let mut host = lsof_host();
    host.on_page = Box::new(|url| page(if url.ends_with("/docs") { 200 } else { 404 }, HTML));
    let (discovery, host) = host.discover();
    let docs = format!("http://localhost:{PORT}/docs");
    let servers = discovery.scan(&urls(&[&docs])).await;
    assert_eq!(listed(&servers), [&docs]);
    assert_eq!(host.requests(), [docs]);
}

#[tokio::test(start_paused = true)]
async fn probes_configured_ports_through_a_canonical_loopback_host() {
    let mut host = Host::new("linux");
    host.on_page = Box::new(|_| page(200, HTML));
    let (discovery, host) = host.discover();
    let servers = discovery.scan(&urls(&["http://0.0.0.0:43124/docs"])).await;
    assert_eq!(listed(&servers), ["http://localhost:43124/docs"]);
    assert_eq!(
        (servers[0].host.as_str(), servers[0].port),
        ("localhost", 43_124)
    );
    assert_eq!(host.requests(), ["http://localhost:43124/docs"]);
}

#[tokio::test(start_paused = true)]
async fn preserves_explicit_loopback_hosts_and_bounds_wildcard_rewrites() {
    let mut host = Host::new("linux");
    host.on_page = Box::new(|_| page(200, HTML));
    let (discovery, host) = host.discover();
    let prefix = "http://0.0.0.0/";
    let longest = format!(
        "{prefix}{}",
        "a".repeat(PREVIEW_URL_MAX_LENGTH - prefix.len())
    );
    let known = ["https://127.0.0.1:43125/docs", "http://[::1]:43126/docs"];
    let servers = discovery.scan(&urls(&[known[0], known[1], &longest])).await;
    assert_eq!(listed(&servers), known);
    assert_eq!(host.requests(), known);
}

#[tokio::test(start_paused = true)]
async fn projects_configured_paths_for_each_subscriber() {
    let ready = Arc::new(AtomicBool::new(true));
    let mut host = lsof_host();
    let is_ready = Arc::clone(&ready);
    host.on_page = Box::new(move |_| {
        page(
            if is_ready.load(Ordering::SeqCst) {
                200
            } else {
                404
            },
            HTML,
        )
    });
    let (discovery, _host) = host.discover();
    own(&discovery, &[1234]);
    let docs = format!("http://localhost:{PORT}/docs");
    let admin = format!("http://localhost:{PORT}/admin");
    let (docs_seen, on_docs) = collect();
    let (admin_seen, on_admin) = collect();
    let _docs = discovery.subscribe(&urls(&[&docs]), Vec::new(), on_docs);
    let _admin = discovery.subscribe(&urls(&[&admin]), Vec::new(), on_admin);
    let _retained = discovery.retain().await;
    assert_eq!(last_url(&docs_seen).as_ref(), Some(&docs));
    assert_eq!(last_url(&admin_seen).as_ref(), Some(&admin));

    ready.store(false, Ordering::SeqCst);
    sleep(PROBE_EXPIRY).await;
    assert_eq!(last_url(&docs_seen), Some(docs));
    assert_eq!(last_url(&admin_seen), Some(admin));
    assert_eq!(
        docs_seen.lock().unwrap().len(),
        1,
        "an equal list is not sent again"
    );
}

#[tokio::test(start_paused = true)]
async fn keeps_each_subscribers_urls_when_their_union_exceeds_the_cap() {
    let app = |index: usize| format!("http://localhost:{PORT}/app-{index}");
    let first: Vec<String> = (0..CONFIGURED_URLS_MAX_ITEMS).map(app).collect();
    let second = app(CONFIGURED_URLS_MAX_ITEMS);
    let mut host = lsof_host();
    let answers = second.clone();
    host.on_page = Box::new(move |url| page(if url == answers { 200 } else { 404 }, HTML));
    let (discovery, _host) = host.discover();
    let (seen, on_change) = collect();
    let _first = discovery.subscribe(&first, Vec::new(), |_| {});
    let _second = discovery.subscribe(&urls(&[&second]), Vec::new(), on_change);
    let _retained = discovery.retain().await;
    assert_eq!(last_url(&seen), Some(second));
}

#[tokio::test(start_paused = true)]
async fn stops_probing_the_urls_of_a_subscriber_that_left() {
    let mut host = lsof_host();
    host.on_page = Box::new(|_| page(200, HTML));
    let (discovery, host) = host.discover();
    let docs = format!("http://localhost:{PORT}/docs");
    let admin = format!("http://localhost:{PORT}/admin");
    let left = discovery.subscribe(&urls(&[&docs]), Vec::new(), |_| {});
    let _stays = discovery.subscribe(&urls(&[&admin]), Vec::new(), |_| {});
    let _retained = discovery.retain().await;
    drop(left);
    host.requests.lock().unwrap().clear();
    sleep(PROBE_EXPIRY + POLL).await;
    let requests = host.requests();
    assert!(requests.contains(&admin));
    assert!(!requests.contains(&docs));
}

#[tokio::test(start_paused = true)]
async fn skips_scheduled_scans_while_no_client_is_in_the_foreground() {
    let (discovery, host) = lsof_host().discover();
    let url = format!("http://localhost:{PORT}/");
    let _subscribed = discovery.subscribe(&urls(&[&url]), Vec::new(), |_| {});
    let _retained = discovery.retain().await;
    let first = host.ran("lsof");
    assert!(first > 0);
    *host.foreground.lock().unwrap() = false;
    sleep(PROBE_EXPIRY).await;
    assert_eq!(host.ran("lsof"), first);
    *host.foreground.lock().unwrap() = true;
    sleep(POLL).await;
    assert!(host.ran("lsof") > first);
}

#[tokio::test(start_paused = true)]
async fn polls_only_while_retained() {
    let (discovery, host) = lsof_host().discover();
    own(&discovery, &[1234]);
    let (seen, on_change) = collect();
    let _subscribed = discovery.subscribe(&[], Vec::new(), on_change);
    sleep(PROBE_EXPIRY).await;
    assert_eq!(host.ran("lsof"), 0);

    let first = discovery.retain().await;
    let second = discovery.retain().await;
    assert_eq!(
        host.ran("lsof"),
        1,
        "only the first retention polls at once"
    );
    drop(first);
    sleep(POLL).await;
    assert_eq!(host.ran("lsof"), 2);
    drop(second);
    sleep(PROBE_EXPIRY).await;
    assert_eq!(host.ran("lsof"), 2);
    assert_eq!(seen.lock().unwrap().len(), 1);

    let _again = discovery.retain().await;
    sleep(POLL).await;
    assert_eq!(host.ran("lsof"), 4);
}

#[tokio::test(start_paused = true)]
async fn uses_the_current_fragment_when_the_probe_is_cached() {
    let mut host = lsof_host();
    host.on_page = Box::new(|_| page(200, HTML));
    let (discovery, host) = host.discover();
    for fragment in ["old", "new"] {
        let url = format!("http://localhost:{PORT}/docs#{fragment}");
        assert_eq!(listed(&discovery.scan(&urls(&[&url])).await), [url]);
    }
    assert_eq!(host.requests().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_configured_https_url_of_an_owned_listener_whose_check_fails() {
    let answers = Mutex::new(vec![
        None,
        page(503, "text/plain"),
        Some(WebAnswer {
            status: 302,
            location: Some("https://example.com".to_owned()),
            content_type: None,
        }),
    ]);
    let mut host = lsof_host();
    host.on_page = Box::new(move |_| answers.lock().unwrap().pop().flatten());
    let (discovery, host) = host.discover();
    own(&discovery, &[1234]);
    let app = format!("https://localhost:{PORT}/app");
    for _ in 0..3 {
        let servers = discovery.scan(&urls(&[&app])).await;
        assert_eq!(listed(&servers), [&app]);
        assert_eq!(servers[0].pid, Some(1234));
        sleep(PROBE_EXPIRY).await;
    }
    assert_eq!(host.requests(), vec![app; 3]);
}

#[tokio::test(start_paused = true)]
async fn discovers_owned_listeners_without_a_request() {
    let owned = format!("p1234\ncnode\nn[::1]:{PORT}\n");
    let unowned = format!("p5678\ncrpc\nn127.0.0.1:{PORT}\n");
    let output = Arc::new(Mutex::new(unowned.clone()));
    let mut host = Host::new("linux");
    let prints = Arc::clone(&output);
    host.on_command = Box::new(move |_, _| printed(prints.lock().unwrap().clone()));
    let (discovery, host) = host.discover();
    own(&discovery, &[1234]);
    assert!(discovery.scan(&[]).await.is_empty());
    *output.lock().unwrap() = format!("{owned}{unowned}");
    assert!(discovery.scan(&[]).await.is_empty());
    *output.lock().unwrap() = owned;
    assert_eq!(discovery.scan(&[]).await.len(), 1);
    discovery.unregister_terminal("scanner-thread", "scanner-terminal");
    assert!(discovery.scan(&[]).await.is_empty());
    own(&discovery, &[1234]);
    assert_eq!(discovery.scan(&[]).await.len(), 1);
    own(&discovery, &[0]);
    assert!(
        discovery.scan(&[]).await.is_empty(),
        "no process left to register"
    );
    assert!(host.requests().is_empty());
}

#[tokio::test(start_paused = true)]
async fn lists_only_configured_urls_that_answer_with_a_document() {
    let bare = |status| {
        Some(WebAnswer {
            status,
            ..WebAnswer::default()
        })
    };
    let cached = Some(WebAnswer {
        status: 304,
        location: Some("/cached".to_owned()),
        content_type: None,
    });
    for (answer, is_listed) in [
        (page(404, HTML), false),
        (page(200, "application/json"), false),
        (page(200, "text/plain"), false),
        (cached, false),
        (page(204, HTML), false),
        (bare(302), false),
        (bare(200), false),
        (page(200, "application/xhtml+xml; charset=utf-8"), true),
    ] {
        let mut host = lsof_host();
        let answers = answer.clone();
        host.on_page = Box::new(move |_| answers.clone());
        let (discovery, _host) = host.discover();
        let url = format!("http://localhost:{PORT}/");
        let servers = discovery.scan(&urls(&[&url])).await;
        assert_eq!(servers.len(), usize::from(is_listed), "{answer:?}");
    }
}

const TCP_HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";

fn tcp_row(address: &str, state: &str, inode: u32) -> String {
    format!(
        "   0: {address} 00000000:0000 {state} 00000000:00000000 00:00000000 00000000  1000        0 {inode} 1 0000000000000000 100 0 0 10 0\n"
    )
}

/// Port 8765 at loopback (5001), a system port (5002), a connection and a LAN listener.
fn proc_net_tcp() -> String {
    [
        TCP_HEADER.to_owned(),
        tcp_row("0100007F:223D", "0A", 5001),
        tcp_row("00000000:0016", "0A", 5002),
        tcp_row("0100007F:223D", "01", 5003),
        tcp_row("0A00000F:1F90", "0A", 5005),
    ]
    .concat()
}

/// Port 3001 on every address (5004).
fn proc_net_tcp6() -> String {
    format!(
        "{TCP_HEADER}{}",
        tcp_row(&format!("{}:0BB9", "0".repeat(32)), "0A", 5004)
    )
}

#[tokio::test(start_paused = true)]
async fn prefers_proc_over_lsof_and_bounds_repeated_owner_lookups() {
    let mut host = Host::new("linux");
    host.on_command = Box::new(|_, _| printed("p4242\ncpython3\nn*:3001\nn*:8765\n"));
    {
        let mut files = host.files.lock().unwrap();
        // 127.0.1.1 is not shown.
        let other = tcp_row("0101007F:1388", "0A", 5007);
        files.text("/proc/net/tcp", format!("{}{other}", proc_net_tcp()));
        files.text("/proc/net/tcp6", proc_net_tcp6());
        files.text("/proc/4242/comm", "python3\n");
        files.dir("/proc", &["self", "77", "4242"]);
        let sockets = [
            ("0", "/dev/null"),
            ("3", "socket:[5001]"),
            ("4", "socket:[5004]"),
            ("5", "socket:[5007]"),
        ];
        files.fds("4242", &sockets);
        files.fds("77", &[("5", "socket:[9999]")]);
    }
    let (discovery, host) = host.discover();
    own(&discovery, &[4242]);
    let first = discovery.scan(&[]).await;
    let seen: Vec<_> = first
        .iter()
        .map(|server| (server.port, server.pid, server.process_name.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            (3001, Some(4242), Some("python3")),
            (8765, Some(4242), Some("python3"))
        ]
    );
    assert_eq!(
        listed(&first),
        ["http://localhost:3001", "http://localhost:8765"]
    );
    discovery.scan(&[]).await;
    assert_eq!(host.fd_walks(), ["77", "4242", "77", "4242"]);
    discovery.scan(&[]).await;
    discovery.scan(&[]).await;
    assert_eq!(host.fd_walks(), ["77", "4242", "77", "4242", "77", "4242"]);

    {
        let mut files = host.files.lock().unwrap();
        files.fds("77", &[("5", "socket:[9999]"), ("6", "socket:[5006]")]);
        let shared = tcp_row("0100007F:223D", "0A", 5006);
        files.text("/proc/net/tcp6", format!("{}{shared}", proc_net_tcp6()));
    }
    assert_eq!(ports(&discovery.scan(&[]).await), [3001]);
    let walks = host.fd_walks().len();
    {
        let mut files = host.files.lock().unwrap();
        files.text("/proc/net/tcp", TCP_HEADER);
        files.text("/proc/net/tcp6", TCP_HEADER);
    }
    assert!(discovery.scan(&[]).await.is_empty());
    assert_eq!(host.fd_walks().len(), walks);

    {
        let mut files = host.files.lock().unwrap();
        files.text("/proc/net/tcp", proc_net_tcp());
        files.text("/proc/net/tcp6", proc_net_tcp6());
    }
    let pids = |servers: Vec<Server>| servers.iter().map(|server| server.pid).collect::<Vec<_>>();
    assert_eq!(pids(discovery.scan(&[]).await), [Some(4242), Some(4242)]);
    // The last client leaves, and the sockets pass to another process.
    drop(discovery.retain().await);
    {
        let mut files = host.files.lock().unwrap();
        files.dirs.remove("/proc/4242/fd");
        files.fds("77", &[("3", "socket:[5001]"), ("4", "socket:[5004]")]);
        files.text("/proc/77/comm", "python3\n");
    }
    own(&discovery, &[77]);
    let servers = discovery.scan(&[]).await;
    assert_eq!(ports(&servers), [3001, 8765]);
    assert_eq!(pids(servers), [Some(77), Some(77)]);
    assert_eq!(host.ran("lsof"), 0);
    assert!(host.requests().is_empty());
}

#[tokio::test(start_paused = true)]
async fn uses_lsof_only_if_proc_is_unusable() {
    for (mode, expected) in [
        ("missing", vec![PORT]),
        ("denied", vec![PORT]),
        ("invalid", vec![PORT]),
        ("fd-unavailable", vec![PORT]),
        ("fd-budget", vec![PORT]),
        ("fd-budget-no-lsof", vec![8765]),
        ("ipv6-denied", vec![PORT]),
        ("ipv6-absent", vec![]),
        ("empty", vec![]),
        ("darwin", vec![PORT]),
    ] {
        let has_lsof = mode != "fd-budget-no-lsof";
        let mut host = Host::new(if mode == "darwin" { "darwin" } else { "linux" });
        host.on_command = Box::new(move |_, _| {
            let listed = printed(format!("p1234\ncnode\nn*:{PORT}\n"));
            if has_lsof { listed } else { Err("NotFound") }
        });
        {
            let mut files = host.files.lock().unwrap();
            let table = match mode {
                "invalid" => "unusable table".to_owned(),
                mode if mode.starts_with("fd-") => proc_net_tcp(),
                _ => TCP_HEADER.to_owned(),
            };
            let denied = || Err(ErrorKind::PermissionDenied);
            if mode != "missing" {
                let tcp = if mode == "denied" {
                    denied()
                } else {
                    Ok(table.clone())
                };
                files.texts.insert("/proc/net/tcp".to_owned(), tcp);
            }
            match mode {
                "missing" | "ipv6-absent" => {}
                "denied" | "ipv6-denied" => {
                    files.texts.insert("/proc/net/tcp6".to_owned(), denied());
                }
                _ => files.text("/proc/net/tcp6", table),
            }
            if mode.starts_with("fd-budget") {
                files.dir(
                    "/proc",
                    if has_lsof {
                        &["1", "1234"]
                    } else {
                        &["1234", "9999"]
                    },
                );
                let many: Vec<String> = (0..50_000).map(|fd| fd.to_string()).collect();
                for pid in ["1", "1234", "9999"] {
                    files.dirs.insert(format!("/proc/{pid}/fd"), many.clone());
                }
                if !has_lsof {
                    files.fds("1234", &[("3", "socket:[5001]")]);
                }
            }
        }
        let (discovery, host) = host.discover();
        own(&discovery, &[1234]);
        assert_eq!(ports(&discovery.scan(&[]).await), expected, "{mode}");
        if !has_lsof {
            for _ in 0..3 {
                assert_eq!(ports(&discovery.scan(&[]).await), expected, "{mode}");
            }
            let reads = host.reads.lock().unwrap();
            let walks = reads.iter().filter(|path| *path == "dir /proc").count();
            assert_eq!(walks, 4);
        }
        assert_eq!(
            host.ran("lsof"),
            usize::from(!expected.is_empty()),
            "{mode}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn ignores_a_partial_windows_snapshot() {
    let ipv6_fails = Arc::new(AtomicBool::new(true));
    let mut host = Host::new("win32");
    let fails = Arc::clone(&ipv6_fails);
    host.on_command = Box::new(move |command, args| {
        if command == r"C:\Windows\System32\tasklist.exe" {
            return printed("\"node.exe\",\"1234\",\"Console\",\"1\",\"50,000 K\"\r\n");
        }
        assert_eq!(command, "netstat.exe");
        if args.iter().any(|arg| arg == "tcpv6") {
            return Ok((i32::from(fails.load(Ordering::SeqCst)), String::new()));
        }
        printed("  TCP    127.0.0.1:5173         0.0.0.0:0              LISTENING       1234\r\n")
    });
    let (discovery, host) = host.discover();
    own(&discovery, &[1234]);
    assert!(discovery.scan(&[]).await.is_empty());
    ipv6_fails.store(false, Ordering::SeqCst);
    let servers = discovery.scan(&[]).await;
    assert_eq!(listed(&servers), ["http://localhost:5173"]);
    assert_eq!(servers[0].process_name.as_deref(), Some("node"));
    assert_eq!(servers[0].pid, Some(1234));
    assert!(host.requests().is_empty());
    discovery.scan(&[]).await;
    assert_eq!(
        host.ran(r"C:\Windows\System32\tasklist.exe"),
        1,
        "the name is cached"
    );
}

fn environ(thread: &str) -> String {
    format!("PATH=/usr/bin\0{AGENT_THREAD_ENV}={thread}\0")
}

fn agent_threads(servers: &[Server]) -> Vec<(u16, Option<i64>, Option<&str>)> {
    servers
        .iter()
        .map(|server| {
            let agent = server.agent.as_ref().and_then(Option::as_deref);
            (server.port, server.pid, agent)
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn rechecks_the_socket_owner_before_stopping_a_server() {
    let mut host = Host::new("linux");
    host.on_command = Box::new(|command, _| match command {
        "lsof" => Err("NotFound"),
        _ => printed("4242 1 4300\n5000 1 5300\n"),
    });
    {
        let mut files = host.files.lock().unwrap();
        let table = format!("{TCP_HEADER}{}", tcp_row("0100007F:223D", "0A", 5001));
        files.text("/proc/net/tcp", table);
        files.dir("/proc", &["4242", "5000"]);
        for pid in ["4242", "5000"] {
            files.text(format!("/proc/{pid}/comm"), "node\n");
            files.text(format!("/proc/{pid}/environ"), environ("thread-agent"));
        }
        files.fds("4242", &[("3", "socket:[5001]")]);
        files.fds("5000", &[]);
    }
    let (discovery, host) = host.discover();
    let held_by = |pid| [(8765, Some(pid), Some("thread-agent"))];
    assert_eq!(agent_threads(&discovery.scan(&[]).await), held_by(4242));

    // The socket outlives its original holder, whose id now belongs to another agent job.
    {
        let mut files = host.files.lock().unwrap();
        files.fds("4242", &[]);
        files.fds("5000", &[("3", "socket:[5001]")]);
    }
    let refused = discovery.stop_server(4242, 8765).await.unwrap_err();
    assert_eq!(refused.failure, StopFailure::NotFound);
    assert!(host.signals.lock().unwrap().is_empty());
    assert_eq!(agent_threads(&discovery.scan(&[]).await), held_by(5000));
    assert_eq!(discovery.stop_server(5000, 8765).await, Ok(()));
    assert_eq!(
        *host.signals.lock().unwrap(),
        [(5300, GroupSignal::Terminate)]
    );
}

#[tokio::test(start_paused = true)]
async fn reads_no_listeners_while_port_discovery_is_off() {
    for platform in ["linux", "darwin", "win32"] {
        let mut host = Host::new(platform);
        host.environment = HashMap::from([("ORTRES_PORT_DISCOVERY".to_owned(), "0".to_owned())]);
        host.on_page = Box::new(|_| page(200, HTML));
        let (discovery, host) = host.discover();
        own(&discovery, &[1234]);
        let _agent = discovery.track_agent();
        assert!(discovery.scan(&[]).await.is_empty());
        let docs = format!("http://localhost:{PORT}/docs");
        let servers = discovery.scan(&urls(&[&docs])).await;
        assert_eq!(listed(&servers), [&docs]);
        assert_eq!((servers[0].pid, &servers[0].terminal), (None, &None));
        assert_eq!(host.requests(), [docs]);
        assert!(host.commands.lock().unwrap().is_empty());
        assert!(host.reads.lock().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn skips_the_devtools_port_of_a_browser_an_agent_started() {
    for platform in ["linux", "darwin"] {
        let mut host = Host::new(platform);
        host.on_command = Box::new(|command, _| {
            if command == "lsof" {
                return printed(
                    "p4242\ncnode\nn127.0.0.1:43126\np6000\ncchrome\nn127.0.0.1:43127\n",
                );
            }
            printed(format!(
                "  4242 1 node server.js PATH=/usr/bin {AGENT_THREAD_ENV}=thread-agent\n  6000 1 /opt/google/chrome/chrome --remote-debugging-port=0 about:blank PATH=/usr/bin {AGENT_THREAD_ENV}=thread-agent\n"
            ))
        });
        {
            let mut files = host.files.lock().unwrap();
            files.text("/proc/4242/environ", environ("thread-agent"));
            files.text("/proc/4242/cmdline", "node\0server.js\0");
            files.text("/proc/6000/environ", environ("thread-agent"));
            files.text(
                "/proc/6000/cmdline",
                "/opt/google/chrome/chrome\0--remote-debugging-port=0\0about:blank\0",
            );
        }
        let (discovery, _host) = host.discover();
        let servers = discovery.scan(&[]).await;
        assert_eq!(
            agent_threads(&servers),
            [(43_126, Some(4242), Some("thread-agent"))],
            "{platform}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn attributes_listeners_to_their_agent_thread_after_the_agent_exits() {
    const OTHER: &str = "p5000\ncpostgres\nn127.0.0.1:43125\n";
    for platform in ["linux", "darwin"] {
        // The agent CLI has the thread in its environment too; its own port is not a server.
        let agent =
            format!("p4242\ncnode\nn127.0.0.1:43124\np4300\ncagy\nn127.0.0.1:43126\n{OTHER}");
        let output = Arc::new(Mutex::new(Some(OTHER.to_owned())));
        let ps_fails = Arc::new(AtomicBool::new(false));
        let mut host = Host::new(platform);
        let (prints, fails) = (Arc::clone(&output), Arc::clone(&ps_fails));
        host.on_command = Box::new(move |command, args| {
            if command == "lsof" {
                return prints
                    .lock()
                    .unwrap()
                    .clone()
                    .ok_or("Unknown")
                    .and_then(printed);
            }
            // In its agent CLI's process group, so stop refuses it without a signal.
            if args[0] == "-A" {
                return printed(format!("4242 4300 4300\n4300 {SERVER} 4300\n"));
            }
            if fails.load(Ordering::SeqCst) {
                return Err("Unknown");
            }
            printed(format!(
                "  4242 4300 node server.js {AGENT_THREAD_ENV}=thread-agent HOME=/Users/dev\n  4300 {SERVER} agy acp {AGENT_THREAD_ENV}=thread-agent\n  5000     1 postgres -D /data PATH=/usr/bin\n"
            ))
        });
        {
            let mut files = host.files.lock().unwrap();
            files.text("/proc/4242/environ", environ("thread-agent"));
            files.text("/proc/4242/stat", "4242 (node) S 4300 4300 4300 0");
            files.text("/proc/4300/environ", environ("thread-agent"));
            files.text(
                "/proc/4300/stat",
                format!("4300 (agy acp) S {SERVER} 4300 4300 0"),
            );
            files.text("/proc/5000/environ", "PATH=/usr/bin\0");
        }
        let (discovery, host) = host.discover();
        // Startup reads listeners once. With none marked, later scans stay idle.
        assert!(discovery.scan(&[]).await.is_empty());
        assert!(discovery.scan(&[]).await.is_empty());
        assert_eq!(host.ran("lsof"), 1);

        // The agent exits before any client looks, and the first read fails.
        drop(discovery.track_agent());
        *output.lock().unwrap() = None;
        assert!(discovery.scan(&[]).await.is_empty());
        *output.lock().unwrap() = Some(agent);
        if platform == "darwin" {
            ps_fails.store(true, Ordering::SeqCst);
            assert!(discovery.scan(&[]).await.is_empty());
            ps_fails.store(false, Ordering::SeqCst);
        }
        let found = [(43_124, Some(4242), Some("thread-agent"))];
        assert_eq!(
            agent_threads(&discovery.scan(&[]).await),
            found,
            "{platform}"
        );
        let environments = || {
            let reads = host.reads.lock().unwrap();
            let files = reads
                .iter()
                .filter(|path| path.ends_with("4242/environ"))
                .count();
            files + host.ran("ps")
        };
        let read = environments();
        assert_eq!(
            agent_threads(&discovery.scan(&[]).await),
            found,
            "{platform}"
        );
        assert_eq!(environments(), read, "an environment is read once");

        // Stop reads its target's environment again rather than trust the cache.
        let refused = discovery.stop_server(4242, 43_124).await.unwrap_err();
        assert_eq!(refused.failure, StopFailure::SharedGroup);
        // The other read is the process table.
        assert_eq!(environments(), read + 2);

        *output.lock().unwrap() = Some(OTHER.to_owned());
        assert!(discovery.scan(&[]).await.is_empty());
        let ran = host.ran("lsof");
        assert!(discovery.scan(&[]).await.is_empty());
        assert_eq!(host.ran("lsof"), ran);
        assert!(host.requests().is_empty());
        assert!(host.signals.lock().unwrap().is_empty());
    }
}

fn table(rows: &[(i64, i64, i64)]) -> ProcessTable {
    rows.iter()
        .map(|&(pid, ppid, pgid)| (pid, ProcessTableRow { pid, ppid, pgid }))
        .collect()
}

#[test]
fn stops_only_a_jobs_own_process_group() {
    let (server, launcher) = (100, 150);
    let rows = table(&[
        (10, 1, 10),  // `vp run dev`, whose job holds this server
        (20, 10, 10), // the web dev server in the same job
        (server, 10, 10),
        (launcher, server, 10),
        (200, server, 200),   // an agent CLI
        (210, 200, 200),      // a server it spawned without a group of its own
        (250, launcher, 250), // an agent CLI of the launcher
        (260, 250, 250),      // a server in that CLI's group
        (270, 250, 270),      // a job that CLI started
        (300, 200, 300),      // an agent's tool shell
        (400, 300, 400),      // `npm run dev &`
        (401, 400, 400),
        (500, server, 500), // a terminal's shell
        (600, 500, 600),    // a terminal's job
    ]);
    let stoppable = |pid| parse::stoppable_process_group(&rows, pid, &[server, launcher]);
    assert_eq!(
        [401, 600, 270].map(stoppable),
        [Some(400), Some(600), Some(270)]
    );
    for pid in [20, 150, 210, 250, 260, 500, 999] {
        assert_eq!(stoppable(pid), None, "{pid}");
    }

    let named = |command: &str| Variables::from_iter([("COMMAND".to_owned(), command.to_owned())]);
    let variables = HashMap::from([
        (200, Variables::new()),
        (300, named("a")),
        (400, named("a")),
    ]);
    let commands = |pid| parse::agent_commands_in_group(&variables, rows[&pid]);
    assert_eq!(commands(300), named("a"));
    // The tool shell is the command; its `npm run dev &` job only inherited the name.
    assert!(commands(400).is_empty());
    assert!(commands(600).is_empty());
}

#[test]
fn guards_both_servers_and_all_their_ancestors() {
    // The app (5) started ortresd (100), which started Node (110).
    let rows = table(&[
        (5, 4, 5),
        (4, 1, 4),
        (100, 5, 100),
        (110, 100, 100),
        (120, 110, 120),
        (200, 110, 200),
        (210, 100, 210),
        (300, 200, 300),
        (310, 4, 310),
    ]);
    for order in [[100, 110], [110, 100]] {
        let stoppable = |pid| parse::stoppable_process_group(&rows, pid, &order);
        for pid in [5, 4, 100, 110, 120, 200, 210] {
            assert_eq!(stoppable(pid), None, "{pid}");
        }
        assert_eq!([300, 310].map(stoppable), [Some(300), Some(310)]);
    }
}

#[tokio::test(start_paused = true)]
async fn excludes_agent_clis_of_a_launcher_that_restarted() {
    let launcher = Arc::new(AtomicI64::new(9_000));
    let output = Arc::new(Mutex::new(
        "p4300\ncagy\nn127.0.0.1:43200\np4301\ncclaude\nn127.0.0.1:43199\np4242\ncnode\nn127.0.0.1:43201\n".to_owned(),
    ));
    let mut host = Host::new("linux");
    let (prints, current) = (Arc::clone(&output), Arc::clone(&launcher));
    host.on_command = Box::new(move |command, _| {
        if command == "lsof" {
            return printed(prints.lock().unwrap().clone());
        }
        let launcher = current.load(Ordering::SeqCst);
        printed(format!(
            "{launcher} {NODE} {NODE}\n4300 {launcher} 4300\n4242 4300 4300\n"
        ))
    });
    let process = |files: &mut super::testkit::Files, pid: i64, parent: i64, thread: &str| {
        files.text(format!("/proc/{pid}/environ"), environ(thread));
        files.text(
            format!("/proc/{pid}/stat"),
            format!("{pid} (x) S {parent} {pid} {pid} 0"),
        );
    };
    {
        let mut files = host.files.lock().unwrap();
        process(&mut files, 4300, 9_000, "thread-agy");
        process(&mut files, 4301, NODE, "thread-claude");
        process(&mut files, 4242, 4300, "thread-agy");
    }
    let (discovery, host) = host.discover();
    let node_with = |launcher| {
        Some(OtherServerState {
            pids: vec![NODE, launcher],
            command_variables: Vec::new(),
        })
    };
    *host.node.lock().unwrap() = node_with(9_000);
    let servers = discovery.scan(&[]).await;
    assert_eq!(
        agent_threads(&servers),
        [(43_201, Some(4242), Some("thread-agy"))]
    );
    let refused = discovery.stop_server(4242, 43_201).await.unwrap_err();
    assert_eq!(refused.failure, StopFailure::SharedGroup);

    launcher.store(9_001, Ordering::SeqCst);
    *host.node.lock().unwrap() = node_with(9_001);
    {
        let mut files = host.files.lock().unwrap();
        process(&mut files, 4400, 9_001, "thread-agy-2");
        process(&mut files, 4401, 4400, "thread-agy-2");
    }
    *output.lock().unwrap() =
        "p4400\ncagy\nn127.0.0.1:43210\np4401\ncnode\nn127.0.0.1:43202\n".to_owned();
    let servers = discovery.scan(&[]).await;
    assert_eq!(
        agent_threads(&servers),
        [(43_202, Some(4401), Some("thread-agy-2"))]
    );
}

/// A macOS host where agent job 4242 listens on [`PORT`]. `leader` and `parent` are the arguments
/// and the environment `ps` prints.
fn mac_host(leader: (&'static str, &'static str), parent: (&'static str, &'static str)) -> Host {
    let mut host = Host::new("darwin");
    host.on_command = Box::new(move |command, args| {
        if command == "lsof" {
            return printed(format!("p4242\ncnode\nn127.0.0.1:{PORT}\n"));
        }
        if args[0] == "-A" {
            return printed(format!(
                "4242 4300 4242\n4300 4200 4300\n4200 {NODE} 4200\n"
            ));
        }
        let with_environment = args.iter().any(|arg| arg == "-E");
        let with_parent = args.iter().any(|arg| arg == "pid=,ppid=,command=");
        let line = |pid, ppid, (command, variables): (&str, &str)| {
            let ppid = if with_parent {
                format!(" {ppid}")
            } else {
                String::new()
            };
            let variables = if with_environment {
                format!(" PATH=/usr/bin {AGENT_THREAD_ENV}=thread-a {variables}")
            } else {
                String::new()
            };
            format!("  {pid}{ppid} {command}{}\n", variables.trim_end())
        };
        printed(line(4242, 4300, leader) + &line(4300, 4200, parent))
    });
    host
}

const NAMED_JOB: (&str, &str) = ("node server.js", "COMMAND=cmd-a");
const SHELL: (&str, &str) = ("/bin/bash -c node server.js & wait", "");

#[tokio::test(start_paused = true)]
async fn on_macos_a_stop_names_the_command_in_the_leaders_environment() {
    let in_arguments = (
        "/bin/bash -c set -m; COMMAND=cmd-a node server.js & wait",
        "",
    );
    let own_arguments = ("node server.js COMMAND=cmd-a", "");
    for (leader, parent, expected) in [
        (NAMED_JOB, in_arguments, vec!["cmd-a"]),
        (own_arguments, SHELL, vec![]),
    ] {
        let (discovery, host) = mac_host(leader, parent).discover();
        let _agent = discovery.track_agent();
        let stops = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&stops);
        let _watching = discovery.watch_agent_command_stops(AgentCommandStopWatcher {
            variable: "COMMAND".to_owned(),
            on_event: Arc::new(move |event, command| {
                if event == CommandStop::Stopping {
                    told.lock().unwrap().push(command);
                }
                std::future::ready(()).boxed()
            }),
        });
        let servers = discovery.scan(&[]).await;
        assert_eq!(
            agent_threads(&servers),
            [(PORT, Some(4242), Some("thread-a"))]
        );
        assert_eq!(discovery.stop_server(4242, PORT).await, Ok(()));
        assert_eq!(
            *host.signals.lock().unwrap(),
            [(4242, GroupSignal::Terminate)]
        );
        assert_eq!(*stops.lock().unwrap(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn stops_nothing_while_node_does_not_answer() {
    let (discovery, host) = mac_host(NAMED_JOB, SHELL).discover();
    own(&discovery, &[4242]);
    *host.node.lock().unwrap() = None;
    assert_eq!(
        discovery.scan(&[]).await.len(),
        1,
        "a terminal's server is still listed"
    );
    let refused = discovery.stop_server(4242, PORT).await.unwrap_err();
    assert_eq!(refused.failure, StopFailure::SignalFailed);
    assert!(host.signals.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn finds_agent_servers_once_node_answers_again() {
    let (discovery, host) = mac_host(NAMED_JOB, SHELL).discover();
    let node = host.node.lock().unwrap().take();
    assert!(discovery.scan(&[]).await.is_empty());
    let refused = discovery.stop_server(4242, PORT).await.unwrap_err();
    assert_eq!(refused.failure, StopFailure::NotFound);
    *host.node.lock().unwrap() = node;
    assert_eq!(discovery.scan(&[]).await.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn does_not_signal_when_node_did_not_take_the_stop() {
    let (discovery, host) = mac_host(NAMED_JOB, SHELL).discover();
    host.node
        .lock()
        .unwrap()
        .as_mut()
        .unwrap()
        .command_variables = vec!["COMMAND".to_owned()];
    *host.node_takes_stops.lock().unwrap() = false;
    let refused = discovery.stop_server(4242, PORT).await.unwrap_err();
    assert_eq!(refused.failure, StopFailure::SignalFailed);
    assert!(host.signals.lock().unwrap().is_empty());
    let command = || {
        vec![AgentCommand {
            variable: "COMMAND".to_owned(),
            command: "cmd-a".to_owned(),
        }]
    };
    // Node may have taken it and only answered late.
    let told = [
        (CommandStop::Stopping, command()),
        (CommandStop::Abandoned, command()),
    ];
    assert_eq!(*host.node_stops.lock().unwrap(), told);
}

#[tokio::test(start_paused = true)]
async fn a_stopped_server_leaves_the_list_at_once() {
    let listening = Arc::new(AtomicBool::new(true));
    let mut host = mac_host(NAMED_JOB, SHELL);
    let commands = std::mem::replace(&mut host.on_command, Box::new(|_, _| Err("NotFound")));
    let still = Arc::clone(&listening);
    host.on_command = Box::new(move |command, args| {
        let running = still.load(Ordering::SeqCst);
        match (command, args[0].as_str()) {
            ("lsof", _) if !running => printed(""),
            ("ps", "-A") if !running => printed("1 0 1\n"),
            _ => commands(command, args),
        }
    });
    let stops = Arc::clone(&listening);
    host.on_signal = Box::new(move |_, _| {
        stops.store(false, Ordering::SeqCst);
        Ok(())
    });
    let (discovery, host) = host.discover();
    let (seen, on_change) = collect();
    let _retained = discovery.retain().await;
    let _subscribed = discovery.subscribe(&[], discovery.scan(&[]).await, on_change);
    let started = tokio::time::Instant::now();
    assert_eq!(discovery.stop_server(4242, PORT).await, Ok(()));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(*seen.lock().unwrap(), [Vec::new()]);
    assert_eq!(
        *host.signals.lock().unwrap(),
        [(4242, GroupSignal::Terminate)]
    );
}

#[tokio::test(start_paused = true)]
async fn node_registrations_replace_only_nodes_own() {
    let (discovery, host) = lsof_host().discover();
    let node = |pid: Option<i64>, running_agents, ended_agents| NodeRegistrations {
        terminals: pid
            .map(|pid| TerminalProcesses {
                owner: TerminalOwner {
                    thread_id: "node-thread".to_owned(),
                    terminal_id: "node-terminal".to_owned(),
                },
                process_ids: vec![pid],
            })
            .into_iter()
            .collect(),
        running_agents,
        ended_agents,
    };
    let thread = |servers: &[Server]| {
        let terminal = servers.first()?.terminal.as_ref()?;
        Some(terminal.thread_id.clone())
    };
    discovery.set_node_registrations(node(Some(1234), 0, 0));
    assert_eq!(
        thread(&discovery.scan(&[]).await).as_deref(),
        Some("node-thread")
    );
    own(&discovery, &[1234]);
    discovery.set_node_registrations(node(None, 0, 0));
    assert_eq!(
        thread(&discovery.scan(&[]).await).as_deref(),
        Some("scanner-thread")
    );
    discovery.unregister_terminal("scanner-thread", "scanner-terminal");

    let ran = host.ran("lsof");
    discovery.scan(&[]).await;
    assert_eq!(host.ran("lsof"), ran, "nothing can own a listener");
    // An agent that ran and ended between two sends.
    discovery.set_node_registrations(node(None, 0, 1));
    discovery.scan(&[]).await;
    discovery.scan(&[]).await;
    assert_eq!(host.ran("lsof"), ran + 1);
    discovery.set_node_registrations(node(None, 1, 1));
    discovery.scan(&[]).await;
    discovery.scan(&[]).await;
    assert_eq!(host.ran("lsof"), ran + 3);
}

#[test]
fn takes_the_inputs_the_contract_takes() {
    for valid in [
        json!({ "pid": 1, "port": 65_535 }),
        json!({ "pid": 9_007_199_254_740_991_i64, "port": 1.0, "more": true }),
    ] {
        assert!(rpc::is_valid_stop(&valid), "{valid}");
    }
    for refused in [
        json!({ "pid": 0, "port": 1 }),
        json!({ "pid": -5, "port": 1 }),
        json!({ "pid": 1.5, "port": 1 }),
        json!({ "pid": "1", "port": 1 }),
        json!({ "pid": 1, "port": 0 }),
        json!({ "pid": 1, "port": 65_536 }),
        json!({ "pid": 9_007_199_254_740_992_i64, "port": 1 }),
        json!({ "pid": 1 }),
        Value::Null,
    ] {
        assert!(!rpc::is_valid_stop(&refused), "{refused}");
    }
    let longest = "u".repeat(PREVIEW_URL_MAX_LENGTH);
    for valid in [
        json!({}),
        json!({ "configuredUrls": null }),
        json!({ "configuredUrls": [" http://localhost ", "not a url", format!(" {longest}")] }),
        json!({ "configuredUrls": vec!["a"; CONFIGURED_URLS_MAX_ITEMS] }),
    ] {
        assert!(rpc::is_valid_subscribe(&valid), "{valid}");
    }
    for refused in [
        Value::Null,
        json!({ "configuredUrls": "http://localhost" }),
        json!({ "configuredUrls": [""] }),
        json!({ "configuredUrls": ["  "] }),
        json!({ "configuredUrls": [1] }),
        json!({ "configuredUrls": [format!("{longest}u")] }),
        json!({ "configuredUrls": vec!["a"; CONFIGURED_URLS_MAX_ITEMS + 1] }),
    ] {
        assert!(!rpc::is_valid_subscribe(&refused), "{refused}");
    }
}

/// The next list of a subscription, whose time is checked and taken out.
async fn next_list(stream: &mut ortres_protocol::server::ChunkStream) -> Value {
    let mut chunk = stream.next().await.unwrap().unwrap();
    assert_eq!(chunk.len(), 1);
    let mut list = chunk.remove(0);
    let scanned_at = list.as_object_mut().unwrap().remove("scannedAt").unwrap();
    let scanned_at = scanned_at.as_str().unwrap().to_owned();
    assert!(
        scanned_at.len() == 24 && scanned_at.ends_with('Z'),
        "{scanned_at}"
    );
    list
}

#[tokio::test(start_paused = true)]
async fn a_client_gets_the_first_list_and_then_each_change() {
    let (discovery, host) = lsof_host().discover();
    let mut stream = rpc_for_tests::subscribe(Arc::clone(&discovery), &json!({}));
    let empty = json!({ "servers": [], "configuredUrlProbing": true });
    assert_eq!(next_list(&mut stream).await, empty);
    own(&discovery, &[1234]);
    let server = json!({
        "host": "localhost",
        "port": PORT,
        "url": format!("http://localhost:{PORT}"),
        "processName": "node",
        "pid": 1234,
        "terminal": { "threadId": "scanner-thread", "terminalId": "scanner-terminal" },
        "agent": null,
    });
    let listed = json!({ "servers": [server], "configuredUrlProbing": true });
    assert_eq!(next_list(&mut stream).await, listed);
    drop(stream);
    let ran = host.ran("lsof");
    sleep(PROBE_EXPIRY).await;
    assert_eq!(
        host.ran("lsof"),
        ran,
        "a client that left keeps nothing polling"
    );
}

#[tokio::test(start_paused = true)]
async fn a_client_reads_why_a_server_was_not_stopped() {
    let (discovery, host) = mac_host(NAMED_JOB, SHELL).discover();
    let stop =
        |pid: i64| rpc_for_tests::stop(Arc::clone(&discovery), json!({ "pid": pid, "port": PORT }));
    let not_found = json!({ "_tag": "PreviewStopLocalServerError", "reason": "not-found" });
    assert_eq!(stop(1).await, Err(Failure::Fail(not_found)));
    assert_eq!(stop(4242).await, Ok(Value::Null));
    assert_eq!(host.signals.lock().unwrap().len(), 1);
}

/// A client connected to the internal methods over two in-memory pipes.
fn node_client(discovery: &Arc<PortDiscovery>) -> ortres_protocol::Client {
    use futures::channel::mpsc;
    use ortres_protocol::{Client, ClientOptions, ServerOptions, serve_connection};

    let (to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, from_server) = mpsc::unbounded::<String>();
    let router = Arc::new(rpc_for_tests::routes(Arc::clone(discovery)));
    let options = ServerOptions::default();
    tokio::spawn(serve_connection(
        from_client.boxed(),
        Box::pin(to_client),
        router,
        options,
    ));
    let (client, driver) = Client::connect(
        from_server.boxed(),
        Box::pin(to_server),
        ClientOptions::default(),
    );
    tokio::spawn(driver);
    client
}

#[tokio::test(start_paused = true)]
async fn node_reaches_the_same_scanner() {
    let (discovery, host) = lsof_host().discover();
    let client = node_client(&discovery);
    let terminals = json!([{ "threadId": "t", "terminalId": "x", "processIds": [1234] }]);
    let register = json!({ "terminals": terminals, "runningAgents": 0, "endedAgents": 0 });
    let registered = client
        .call("internal.previewPorts.register", register)
        .await;
    assert_eq!(registered, Ok(Value::Null));
    let scanned = client.call(
        "internal.previewPorts.scan",
        json!({ "configuredUrls": [] }),
    );
    let scanned = scanned.await.unwrap();
    assert_eq!(
        scanned[0]["terminal"],
        json!({ "threadId": "t", "terminalId": "x" })
    );

    let mut retained = client.subscribe("internal.previewPorts.retain", json!({}));
    assert_eq!(retained.next().await, Some(Ok(Value::Null)));
    let input = json!({ "configuredUrls": [], "initialSnapshot": scanned });
    let mut changes = client.subscribe("internal.previewPorts.subscribe", input);
    let nothing = json!({ "terminals": [], "runningAgents": 0, "endedAgents": 0 });
    // Subscribed before the next poll, which finds the list unchanged.
    sleep(POLL).await;
    let registered = client.call("internal.previewPorts.register", nothing).await;
    assert_eq!(registered, Ok(Value::Null));
    assert_eq!(changes.next().await, Some(Ok(json!([]))));

    let stop = json!({ "pid": 1234, "port": PORT });
    let refused = client.call("internal.previewPorts.stop", stop).await;
    let error = json!({ "_tag": "PreviewStopLocalServerError", "reason": "not-found" });
    assert_eq!(refused, Err(ortres_protocol::CallError::Fail(error)));
    for (tag, payload) in [
        ("register", json!({ "terminals": [] })),
        ("scan", json!({ "configuredUrls": 1 })),
        ("stop", json!({ "pid": 0, "port": 1 })),
    ] {
        let answer = client
            .call(&format!("internal.previewPorts.{tag}"), payload)
            .await;
        assert!(
            matches!(answer, Err(ortres_protocol::CallError::Die(_))),
            "{tag}"
        );
    }

    drop(changes);
    drop(retained);
    sleep(POLL).await;
    own(&discovery, &[1234]);
    let ran = host.ran("lsof");
    sleep(PROBE_EXPIRY).await;
    assert_eq!(
        host.ran("lsof"),
        ran,
        "Node's streams keep nothing polling once they end"
    );
}

#[test]
fn a_server_survives_its_json() {
    let base = Server {
        host: "[::1]".to_owned(),
        port: 1,
        url: "http://[::1]:1/".to_owned(),
        process_name: None,
        pid: None,
        terminal: None,
        agent: None,
    };
    let owner = TerminalOwner {
        thread_id: "t".to_owned(),
        terminal_id: "x".to_owned(),
    };
    for server in [
        base.clone(),
        Server {
            pid: Some(5),
            process_name: Some("node".to_owned()),
            terminal: Some(owner),
            agent: Some(None),
            ..base.clone()
        },
        Server {
            agent: Some(Some("thread".to_owned())),
            ..base
        },
    ] {
        assert_eq!(Server::from_json(&server.to_json()), Some(server));
    }
    assert_eq!(Server::from_json(&json!({ "host": "localhost" })), None);
}

/// Counts what `signal_group` is asked for, whatever the answer.
#[tokio::test(start_paused = true)]
async fn kills_a_job_that_ignores_the_first_signal_and_only_then() {
    let asked = Arc::new(AtomicUsize::new(0));
    let mut host = mac_host(NAMED_JOB, SHELL);
    let count = Arc::clone(&asked);
    host.on_signal = Box::new(move |group, signal| {
        let expected = [GroupSignal::Terminate, GroupSignal::Kill];
        assert_eq!(
            (group, signal),
            (4242, expected[count.fetch_add(1, Ordering::SeqCst)])
        );
        if signal == GroupSignal::Kill {
            Err(SignalError::NoSuchProcess)
        } else {
            Ok(())
        }
    });
    let (discovery, _host) = host.discover();
    let started = tokio::time::Instant::now();
    assert_eq!(discovery.stop_server(4242, PORT).await, Ok(()));
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert!(started.elapsed() >= Duration::from_secs(3));
}

#[cfg(unix)]
mod live_job {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncBufReadExt as _, BufReader};

    use super::super::discovery::OtherServer;
    use super::*;

    const COMMAND: &str = "ORTRES_TEST_AGENT_COMMAND";
    const SCRIPT: &str = "const s = require('node:http').createServer(); s.listen(0, '127.0.0.1', () => console.log(process.pid + ' ' + s.address().port));";

    struct NoNode;

    impl OtherServer for NoNode {
        fn state(&self) -> futures::future::BoxFuture<'static, Option<OtherServerState>> {
            std::future::ready(Some(OtherServerState::default())).boxed()
        }

        fn command_stop(
            &self,
            _event: CommandStop,
            _commands: Vec<AgentCommand>,
        ) -> futures::future::BoxFuture<'static, bool> {
            std::future::ready(true).boxed()
        }
    }

    fn is_running(pid: i64) -> bool {
        let pid = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw);
        rustix::process::test_kill_process(pid.unwrap()).is_ok()
    }

    /// A server started as an agent's tool shell starts a job: under a shell with job control, in
    /// a group of its own.
    #[tokio::test]
    async fn stops_an_agents_server_through_its_jobs_group() {
        let mut shell = tokio::process::Command::new("bash")
            .args([
                "-c",
                &format!("set -m; {COMMAND}=command-live node -e \"$0\" & wait"),
                SCRIPT,
            ])
            .env(AGENT_THREAD_ENV, "thread-live")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(shell.stdout.take().unwrap()).lines();
        let line = lines
            .next_line()
            .await
            .unwrap()
            .expect("the job reports its port");
        let (pid, port) = line.split_once(' ').unwrap();
        let (pid, port): (i64, u16) = (pid.parse().unwrap(), port.parse().unwrap());

        let foreground: super::super::discovery::ShouldRunOpportunisticWork =
            Arc::new(|| std::future::ready(true).boxed());
        let services = super::super::live::services(Arc::new(NoNode), foreground);
        let discovery = Arc::new(PortDiscovery::new(services));
        let _agent = discovery.track_agent();
        let stops = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&stops);
        let _watching = discovery.watch_agent_command_stops(AgentCommandStopWatcher {
            variable: COMMAND.to_owned(),
            on_event: Arc::new(move |event, command| {
                told.lock().unwrap().push((event, command, is_running(pid)));
                std::future::ready(()).boxed()
            }),
        });
        let servers = discovery.scan(&[]).await;
        let found = servers.iter().find(|server| server.port == port).unwrap();
        assert_eq!(found.pid, Some(pid));
        assert_eq!(found.agent, Some(Some("thread-live".to_owned())));

        let unlisted = discovery
            .stop_server(i64::from(std::process::id()), port)
            .await;
        assert_eq!(unlisted.unwrap_err().failure, StopFailure::NotFound);
        assert!(stops.lock().unwrap().is_empty());

        assert_eq!(discovery.stop_server(pid, port).await, Ok(()));
        let expected = [(CommandStop::Stopping, "command-live".to_owned(), true)];
        assert_eq!(*stops.lock().unwrap(), expected);
        // The shell waits on its job, so it exits once the job has.
        shell.wait().await.unwrap();
        assert!(!is_running(pid));
    }
}
