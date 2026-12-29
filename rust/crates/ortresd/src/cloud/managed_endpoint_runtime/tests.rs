#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/cloud/ManagedEndpointRuntime.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pretty_assertions::assert_eq;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;

use super::*;

const PATH_CLIENT: &str = "cloudflared";
const OLDER_PATH: &str = "/managed/2025.9.0/cloudflared";
const PINNED_PATH: &str = "/managed/pinned/cloudflared";
const QUIC_DIAL_WARNING: &str = "2026-10-16T20:29:43Z ERR Failed to dial a quic connection error=\"failed to dial to edge with quic: timeout: no recent network activity\" connIndex=1\n";
const QUIC_DATAGRAM_WARNING: &str = "2026-10-16T20:29:41Z ERR Connection terminated error=\"datagram manager error: timeout: no recent network activity\" connIndex=1\n";

/// Lets the tasks of the current-thread test runtime run until they all wait.
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// `Deferred`.
#[derive(Clone)]
struct Gate(Arc<watch::Sender<bool>>);

impl Gate {
    fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    fn open(&self) {
        self.0.send_replace(true);
    }

    fn is_open(&self) -> bool {
        *self.0.borrow()
    }

    fn wait(&self) -> BoxFuture<'static, ()> {
        let mut opened = self.0.subscribe();
        let keep = Arc::clone(&self.0);
        async move {
            let _keep = keep;
            opened.wait_for(|opened| *opened).await.unwrap();
        }
        .boxed()
    }
}

/// A queue a test reads without owning the writing side.
struct Events<T> {
    sender: UnboundedSender<T>,
    receiver: tokio::sync::Mutex<UnboundedReceiver<T>>,
}

impl<T> Events<T> {
    fn new() -> Arc<Self> {
        let (sender, receiver) = unbounded_channel();
        Arc::new(Self {
            sender,
            receiver: tokio::sync::Mutex::new(receiver),
        })
    }

    fn offer(&self, value: T) {
        self.sender.send(value).unwrap();
    }

    async fn take(&self) -> T {
        self.receiver.lock().await.recv().await.unwrap()
    }
}

type Output = BoxStream<'static, Result<Vec<u8>, String>>;
type Exit = watch::Sender<Option<i32>>;
type Probe = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

fn output_channel() -> (UnboundedSender<Vec<u8>>, Output) {
    let (sender, receiver) = unbounded_channel::<Vec<u8>>();
    let output = stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|chunk| (Ok(chunk), receiver))
    })
    .boxed();
    (sender, output)
}

struct FakeHandle {
    pid: u32,
    on_kill: Box<dyn Fn() + Send + Sync>,
    exit: Exit,
    is_running: Probe,
    output: Mutex<Option<Output>>,
}

fn handle(pid: u32, on_kill: impl Fn() + Send + Sync + 'static) -> FakeHandle {
    FakeHandle {
        pid,
        on_kill: Box::new(on_kill),
        exit: watch::Sender::new(None),
        is_running: Arc::new(|| futures::future::ready(true).boxed()),
        output: Mutex::new(None),
    }
}

impl ChildProcessHandle for FakeHandle {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, String>> {
        let mut exit = self.exit.subscribe();
        async move {
            let code = exit.wait_for(Option::is_some).await.map(|code| *code);
            match code {
                Ok(Some(code)) => Ok(code),
                _ => std::future::pending().await,
            }
        }
        .boxed()
    }

    fn is_running(&self) -> BoxFuture<'static, Result<bool, String>> {
        (self.is_running)().map(Ok).boxed()
    }

    fn kill(&self) -> BoxFuture<'static, Result<(), String>> {
        (self.on_kill)();
        futures::future::ready(Ok(())).boxed()
    }

    fn all(&self) -> Output {
        lock(&self.output)
            .take()
            .unwrap_or_else(|| stream::empty().boxed())
    }
}

type Spawned = BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>>;
type Spawn = Arc<dyn Fn(ConnectorCommand) -> Spawned + Send + Sync>;

struct FakeSpawner(Spawn);

impl ChildProcessSpawner for FakeSpawner {
    fn spawn(&self, command: ConnectorCommand) -> Spawned {
        (self.0)(command)
    }
}

fn spawned(handle: FakeHandle) -> Result<Arc<dyn ChildProcessHandle>, String> {
    Ok(Arc::new(handle))
}

fn spawner(spawn: impl Fn(ConnectorCommand) -> Spawned + Send + Sync + 'static) -> Spawn {
    Arc::new(spawn)
}

fn unused_spawner() -> Spawn {
    spawner(|_| panic!("unused"))
}

fn available(path: &str, source: RelayClientExecutableSource, version: &str) -> RelayClientStatus {
    RelayClientStatus::Available {
        executable_path: path.to_owned(),
        source,
        version: version.to_owned(),
    }
}

fn pinned_client() -> AvailableRelayClient {
    AvailableRelayClient {
        executable_path: PINNED_PATH.to_owned(),
        source: RelayClientExecutableSource::Managed,
        version: CLOUDFLARED_VERSION.to_owned(),
    }
}

fn status_of(client: &AvailableRelayClient) -> RelayClientStatus {
    available(&client.executable_path, client.source, &client.version)
}

struct FakeRelayClient {
    resolve: Box<dyn Fn() -> RelayClientStatus + Send + Sync>,
    install: Box<
        dyn Fn() -> BoxFuture<'static, Result<AvailableRelayClient, RelayClientInstallError>>
            + Send
            + Sync,
    >,
    pruned: Gate,
}

impl RelayClient for FakeRelayClient {
    fn resolve(&self) -> BoxFuture<'static, RelayClientStatus> {
        futures::future::ready((self.resolve)()).boxed()
    }

    fn install(&self) -> BoxFuture<'static, Result<AvailableRelayClient, RelayClientInstallError>> {
        (self.install)()
    }

    fn prune_managed_versions(&self) -> BoxFuture<'static, ()> {
        self.pruned.open();
        futures::future::ready(()).boxed()
    }
}

fn path_client() -> FakeRelayClient {
    FakeRelayClient {
        resolve: Box::new(|| {
            available(
                PATH_CLIENT,
                RelayClientExecutableSource::Path,
                CLOUDFLARED_VERSION,
            )
        }),
        install: Box::new(|| panic!("unused")),
        pruned: Gate::new(),
    }
}

struct NoopLedger;

impl RelayClientLedger for NoopLedger {
    fn track(&self, _pid: u32) -> BoxFuture<'static, ForgetRelayClient> {
        let forget: ForgetRelayClient = Box::new(|| {});
        futures::future::ready(forget).boxed()
    }
}

#[derive(Default)]
struct FakeSecrets {
    get: Option<Result<Option<Vec<u8>>, String>>,
    refuse_set: bool,
}

impl ServerSecretStore for FakeSecrets {
    fn get(&self, _name: &str) -> Result<Option<Vec<u8>>, String> {
        self.get.clone().unwrap_or(Ok(None))
    }

    fn set(&self, _name: &str, _value: &[u8]) -> Result<(), String> {
        if self.refuse_set {
            Err("read-only".to_owned())
        } else {
            Ok(())
        }
    }
}

type Logs = Arc<Mutex<Vec<(LogLevel, String, Option<Value>)>>>;

/// The dependencies the TS suite layers, with a temp logs folder and the tokio clock.
struct Setup {
    dir: tempfile::TempDir,
    logs: Logs,
    log_added: Arc<Notify>,
    shutdown: watch::Sender<bool>,
    start: Instant,
    deps: Option<CloudManagedEndpointRuntimeDependencies>,
}

fn clock(start: Instant) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    Arc::new(move || i64::try_from(start.elapsed().as_millis()).unwrap())
}

fn setup(spawn: Spawn) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let logs = Logs::default();
    let log_added = Arc::new(Notify::new());
    let shutdown = watch::Sender::new(false);
    let start = Instant::now();
    let logger: Logger = {
        let (logs, added) = (Arc::clone(&logs), Arc::clone(&log_added));
        Arc::new(move |level, message, attributes| {
            // The suite's minimum level is Info.
            if level != LogLevel::Debug {
                lock(&logs).push((level, message.to_owned(), attributes.cloned()));
                added.notify_one();
            }
        })
    };
    let deps = CloudManagedEndpointRuntimeDependencies {
        spawner: Arc::new(FakeSpawner(spawn)),
        relay_client: Arc::new(path_client()),
        relay_client_ledger: Arc::new(NoopLedger),
        secrets: Arc::new(FakeSecrets::default()),
        http_client: Arc::new(|_| panic!("unused")),
        connect_allowed: true,
        env: HashMap::new(),
        logs_dir: dir.path().to_string_lossy().into_owned(),
        logger,
        debug_logging: false,
        current_time_millis: clock(start),
        shutdown_signal_received: shutdown.subscribe(),
    };
    Setup {
        dir,
        logs,
        log_added,
        shutdown,
        start,
        deps: Some(deps),
    }
}

impl Setup {
    fn deps(&mut self) -> &mut CloudManagedEndpointRuntimeDependencies {
        self.deps.as_mut().unwrap()
    }

    fn make(&mut self) -> Arc<CloudManagedEndpointRuntime> {
        make(self.deps.take().unwrap())
    }
}

fn config(token: &str, tunnel_id: Option<&str>) -> RelayManagedEndpointRuntimeConfig {
    RelayManagedEndpointRuntimeConfig {
        provider_kind: "cloudflare_tunnel".to_owned(),
        connector_token: token.to_owned(),
        tunnel_id: tunnel_id.map(str::to_owned),
        tunnel_name: None,
    }
}

fn tunnel_config() -> RelayManagedEndpointRuntimeConfig {
    config("token", Some("tunnel-1"))
}

fn running_pid(status: &CloudManagedEndpointRuntimeStatus) -> u32 {
    match status {
        CloudManagedEndpointRuntimeStatus::Running { pid, .. } => *pid,
        other => panic!("not running: {other:?}"),
    }
}

async fn connected(runtime: &Arc<CloudManagedEndpointRuntime>) {
    runtime.tunnel_connected().next().await.unwrap();
}

async fn recovery(runtime: &Arc<CloudManagedEndpointRuntime>) -> RelayManagedEndpointRuntimeConfig {
    runtime.recovery_requests().next().await.unwrap()
}

#[derive(Default)]
struct TransportOptions {
    fail_spawn: Option<usize>,
    is_running: Option<Probe>,
}

#[derive(Clone)]
struct Transport {
    spawn: Spawn,
    spawned: Arc<Mutex<Vec<ConnectorCommand>>>,
    killed: Arc<Mutex<Vec<u32>>>,
    outputs: Arc<Mutex<HashMap<usize, UnboundedSender<Vec<u8>>>>>,
    exits: Arc<Mutex<HashMap<usize, Exit>>>,
    started: Arc<Events<usize>>,
}

/// `makeTransportSpawner`.
fn transport(options: TransportOptions) -> Transport {
    let commands = Arc::<Mutex<Vec<ConnectorCommand>>>::default();
    let killed = Arc::<Mutex<Vec<u32>>>::default();
    let outputs = Arc::<Mutex<HashMap<usize, UnboundedSender<Vec<u8>>>>>::default();
    let exits = Arc::<Mutex<HashMap<usize, Exit>>>::default();
    let started = Events::new();
    let spawn = {
        let (commands, killed) = (Arc::clone(&commands), Arc::clone(&killed));
        let (outputs, exits) = (Arc::clone(&outputs), Arc::clone(&exits));
        let started = Arc::clone(&started);
        spawner(move |command| {
            let index = {
                let mut commands = lock(&commands);
                commands.push(command);
                commands.len() - 1
            };
            if options.fail_spawn == Some(index) {
                let error = "cloudflared temporarily unavailable".to_owned();
                return futures::future::ready(Err(error)).boxed();
            }
            let pid = 800 + u32::try_from(index).unwrap();
            let (output_sender, output) = output_channel();
            let exit = watch::Sender::new(None);
            let (killed, on_exit) = (Arc::clone(&killed), exit.clone());
            let mut child = handle(pid, move || {
                lock(&killed).push(pid);
                on_exit.send_if_modified(|code| {
                    let first = code.is_none();
                    if first {
                        *code = Some(143);
                    }
                    first
                });
            });
            child.exit = exit.clone();
            child.output = Mutex::new(Some(output));
            if let Some(is_running) = &options.is_running {
                child.is_running = Arc::clone(is_running);
            }
            lock(&outputs).insert(index, output_sender);
            lock(&exits).insert(index, exit);
            started.offer(index);
            futures::future::ready(spawned(child)).boxed()
        })
    };
    Transport {
        spawn,
        spawned: commands,
        killed,
        outputs,
        exits,
        started,
    }
}

impl Transport {
    fn emit(&self, index: usize, lines: &str) {
        let _ = lock(&self.outputs)[&index].send(lines.as_bytes().to_vec());
    }

    async fn observe(&self, runtime: &Arc<CloudManagedEndpointRuntime>, index: usize, lines: &str) {
        self.emit(
            index,
            &format!("{lines}2026-10-16T20:30:00Z INF Registered tunnel connection connIndex=0\n"),
        );
        connected(runtime).await;
    }

    fn spawned(&self) -> usize {
        lock(&self.spawned).len()
    }

    fn args(&self, index: usize) -> Vec<String> {
        lock(&self.spawned)[index].args.clone()
    }

    fn env(&self, index: usize, name: &str) -> Option<String> {
        lock(&self.spawned)[index].env.get(name).cloned()
    }

    fn uses_http2(&self, index: usize) -> bool {
        self.args(index).ends_with(&[
            "--protocol".to_owned(),
            "http2".to_owned(),
            "run".to_owned(),
        ])
    }

    fn names_protocol(&self, index: usize) -> bool {
        self.args(index).iter().any(|arg| arg == "--protocol")
    }

    fn killed(&self) -> Vec<u32> {
        lock(&self.killed).clone()
    }
}

/// An `isRunning` probe that reports it was asked and answers once released.
fn held_probe() -> (Gate, Gate, Probe) {
    let (checking, release) = (Gate::new(), Gate::new());
    let probe: Probe = {
        let (checking, release) = (checking.clone(), release.clone());
        Arc::new(move || {
            checking.open();
            release.wait().map(|()| true).boxed()
        })
    };
    (checking, release, probe)
}

fn apply(
    runtime: &Arc<CloudManagedEndpointRuntime>,
    config: Option<RelayManagedEndpointRuntimeConfig>,
) -> tokio::task::JoinHandle<CloudManagedEndpointRuntimeStatus> {
    let runtime = Arc::clone(runtime);
    tokio::spawn(async move { runtime.apply_config(config).await })
}

#[tokio::test]
async fn serializes_updates_to_persisted_cloud_link_state() {
    let runtime = setup(unused_spawner()).make();
    let (first_entered, release_first, second_entered) = (Gate::new(), Gate::new(), Gate::new());
    let first = {
        let runtime = Arc::clone(&runtime);
        let (entered, release) = (first_entered.clone(), release_first.clone());
        tokio::spawn(async move {
            runtime
                .with_link_state_lock(async move {
                    entered.open();
                    release.wait().await;
                })
                .await;
        })
    };
    first_entered.wait().await;
    let second = {
        let runtime = Arc::clone(&runtime);
        let entered = second_entered.clone();
        tokio::spawn(async move {
            runtime
                .with_link_state_lock(async move { entered.open() })
                .await;
        })
    };
    settle().await;
    assert!(!second_entered.is_open());
    release_first.open();
    first.await.unwrap();
    second.await.unwrap();
    assert!(second_entered.is_open());
}

#[test]
fn classifies_cloudflare_connection_and_warning_output() {
    let classify = classify_relay_client_output;
    assert_eq!(
        classify("2026-06-17T02:00:00Z INF Registered tunnel connection connIndex=0"),
        "connected"
    );
    assert_eq!(
        classify("2026-06-17T02:00:00Z ERR Failed to serve tunnel connection"),
        "warning"
    );
    assert_eq!(
        classify("2026-06-17T02:00:00Z INF Starting metrics server"),
        "debug"
    );
    assert_eq!(
        classify("2026-06-17T02:00:00Z FTL Cannot determine default origin certificate path"),
        "warning"
    );
    assert_eq!(
        classify("2026-06-17T02:00:00Z PNC runtime panic"),
        "warning"
    );
    for prefix in ["", "Request failed "] {
        let line = format!(
            "2026-06-17T02:00:00Z ERR {prefix}error=\"Incoming request ended abruptly: context canceled\" connIndex=0"
        );
        assert_eq!(classify(&line), "debug");
    }
    for line in [
        "2026-06-17T02:00:00Z ERR error=\"Incoming request ended abruptly: context deadline exceeded\" connIndex=0",
        "2026-06-17T02:00:00Z ERR Failed to serve tunnel connection error=\"context canceled\"",
        "2026-06-17T02:00:00Z FTL error=\"Incoming request ended abruptly: context canceled\"",
        "2026-06-17T02:00:00Z PNC error=\"Incoming request ended abruptly: context canceled\"",
    ] {
        assert_eq!(classify(line), "warning");
    }
}

#[test]
fn classifies_connection_unregistration_apart_from_registration_and_routine_output() {
    let classify = classify_relay_client_output;
    assert_eq!(
        classify(
            "2026-10-06T00:00:00Z INF Unregistered tunnel connection connIndex=0 event=0 ip=198.41.200.23"
        ),
        "unregistered"
    );
    for level in ["ERR", "WRN", "FTL", "PNC"] {
        let line =
            format!("2026-10-06T00:00:00Z {level} Unregistered tunnel connection connIndex=0");
        assert_eq!(classify(&line), "warning");
    }
    for line in [
        "2026-10-06T00:00:00Z INF Initiating graceful shutdown due to signal terminated ...",
        "2026-10-06T00:00:00Z INF Starting metrics server on 127.0.0.1:20241/metrics",
        "2026-10-06T00:00:00Z DBG Unregistered tunnel connection connIndex=0",
    ] {
        assert_eq!(classify(line), "debug");
    }
}

#[test]
fn recognizes_tunnel_authorization_failures_without_matching_ordinary_transport_errors() {
    for (line, rejected) in [
        (
            "2026-09-15T06:30:43Z ERR Register tunnel error from server side error=\"Failed to get tunnel\" connIndex=0 event=0 ip=198.41.200.23",
            true,
        ),
        (
            "2026-06-17T02:00:00Z ERR Register tunnel error from server side error=\"Unauthorized: Record for tunnel not found\" connIndex=0",
            true,
        ),
        (
            "2026-06-17T02:00:00Z ERR Register tunnel error from server side error=\"Unauthorized: Invalid tunnel secret\" connIndex=0",
            true,
        ),
        (
            "2026-10-06T12:00:00Z ERR Register tunnel error from server side error=\"Unauthorized: Tunnel not found\" connIndex=0 event=0 ip=198.41.200.23",
            true,
        ),
        (
            "2026-10-06T12:00:00Z ERR Register tunnel error from server side error=\"Tunnel not found\" connIndex=0",
            true,
        ),
        (
            "2026-06-17T02:00:00Z ERR Register tunnel error from server side error=\"connection timed out\" connIndex=0",
            false,
        ),
        (
            "2026-06-17T02:00:00Z ERR Failed to serve tunnel connection error=\"Unauthorized: Tunnel not found\" connIndex=0",
            false,
        ),
    ] {
        assert_eq!(
            is_rejected_relay_client_tunnel_output(line),
            rejected,
            "{line}"
        );
    }
}

#[tokio::test]
async fn keeps_recovery_requests_sent_before_the_server_starts_consuming_them() {
    let runtime = setup(unused_spawner()).make();
    runtime.request_recovery(tunnel_config());
    assert_eq!(recovery(&runtime).await, tunnel_config());
}

#[tokio::test]
async fn starts_no_connector_for_a_link_that_ends_after_the_server() {
    let runtime = setup(unused_spawner()).make();
    runtime.shutdown().await;
    let status = runtime.apply_config(Some(tunnel_config())).await;
    assert_eq!(status, CloudManagedEndpointRuntimeStatus::Disabled);
}

#[tokio::test(start_paused = true)]
async fn reads_the_public_hostname_and_its_origin_from_cloudflareds_remote_config() {
    let ingress = Arc::new(Mutex::new(Some(json!([
        { "hostname": "env.example.t3.codes", "service": "http://127.0.0.1:3773" },
        { "service": "http_status:404" },
    ]))));
    let (sender, output) = output_channel();
    let output = Mutex::new(Some(output));
    let mut test = setup(spawner(move |_| {
        let mut child = handle(702, || {});
        child.output = Mutex::new(lock(&output).take());
        futures::future::ready(spawned(child)).boxed()
    }));
    let served = Arc::clone(&ingress);
    test.deps().http_client = Arc::new(move |url| {
        let body = if url.ends_with("/config") {
            match lock(&served).clone() {
                Some(ingress) => json!({ "config": { "ingress": ingress } }),
                None => json!({ "config": {} }),
            }
        } else {
            json!({ "readyConnections": 4 })
        };
        futures::future::ready(Ok((200, body.to_string().into_bytes()))).boxed()
    });
    let runtime = test.make();
    runtime
        .apply_config(Some(config("connector-token", Some("tunnel-1"))))
        .await;
    sender
        .send(
            b"2026-10-06T00:00:01Z INF Starting metrics server on 127.0.0.1:20241/metrics\n2026-10-06T00:00:01Z INF Registered tunnel connection connIndex=0\n"
                .to_vec(),
        )
        .unwrap();
    connected(&runtime).await;

    let facts = runtime.inspect_connector().await.unwrap();
    assert_eq!(facts.ready_connections, Some(4.0));
    assert_eq!(facts.hostname.as_deref(), Some("env.example.t3.codes"));
    assert_eq!(facts.origin.as_deref(), Some("http://127.0.0.1:3773"));
    // Before the edge pushes a config, the origin is unknown rather than wrong.
    for missing in [Some(Value::Null), None] {
        *lock(&ingress) = missing;
        let facts = runtime.inspect_connector().await.unwrap();
        assert_eq!((facts.hostname, facts.origin), (None, None));
    }
}

#[tokio::test(start_paused = true)]
async fn logs_a_connection_unregistration_at_info_with_the_connector_token_redacted() {
    let config = config("secret-connector-token", Some("tunnel-1"));
    let (sender, output) = output_channel();
    let output = Mutex::new(Some(output));
    let mut test = setup(spawner(move |_| {
        let mut child = handle(701, || {});
        child.output = Mutex::new(lock(&output).take());
        futures::future::ready(spawned(child)).boxed()
    }));
    let runtime = test.make();
    runtime.apply_config(Some(config.clone())).await;
    sender
        .send(
            b"2026-10-06T00:00:00Z INF Unregistered tunnel connection connIndex=0 token=secret-connector-token\n"
                .to_vec(),
        )
        .unwrap();
    while !lock(&test.logs)
        .iter()
        .any(|entry| entry.1 == "Relay client tunnel connection unregistered")
    {
        test.log_added.notified().await;
    }

    // An unregistration is not a registration, so the registration timeout still recovers.
    tokio::time::sleep(Duration::from_secs(180)).await;
    assert_eq!(recovery(&runtime).await, config);

    sender
        .send(
            b"2026-10-06T00:00:01Z INF Starting metrics server on 127.0.0.1:20241/metrics\n2026-10-06T00:00:01Z INF Registered tunnel connection connIndex=0\n"
                .to_vec(),
        )
        .unwrap();
    connected(&runtime).await;

    let logs = lock(&test.logs).clone();
    let relay: Vec<_> = logs
        .iter()
        .filter(|entry| entry.1.starts_with("Relay client tunnel"))
        .collect();
    assert_eq!(
        relay
            .iter()
            .map(|entry| (entry.0, entry.1.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                LogLevel::Info,
                "Relay client tunnel connection unregistered"
            ),
            (LogLevel::Info, "Relay client tunnel connection registered"),
        ]
    );
    assert_eq!(
        relay[0].2.as_ref().unwrap()["output"],
        "2026-10-06T00:00:00Z INF Unregistered tunnel connection connIndex=0 token=<redacted>"
    );
    let logged = format!("{logs:?}");
    assert!(!logged.contains("secret-connector-token"));
    assert!(!logged.contains("Starting metrics server"));
}

#[tokio::test]
async fn restarts_only_the_inspected_connector_and_supervises_its_replacement() {
    let fixture = transport(TransportOptions::default());
    let runtime = setup(Arc::clone(&fixture.spawn)).make();
    assert!(!runtime.restart_connector(800, async { true }).await);
    runtime.apply_config(Some(tunnel_config())).await;
    fixture.observe(&runtime, 0, "").await;
    assert_eq!(runtime.inspect_connector().await.unwrap().pid, 800);
    assert!(!runtime.restart_connector(799, async { true }).await);
    // A newer check saw the tunnel recover while this one waited for the lock.
    assert!(!runtime.restart_connector(800, async { false }).await);
    assert_eq!(fixture.killed(), Vec::<u32>::new());
    assert!(runtime.restart_connector(800, async { true }).await);
    assert_eq!(fixture.started.take().await, 0);
    assert_eq!(fixture.started.take().await, 1);
    fixture.observe(&runtime, 1, "").await;
    assert!(fixture.killed().contains(&800));
    assert!(!runtime.restart_connector(800, async { true }).await);
    assert_eq!(runtime.inspect_connector().await.unwrap().pid, 801);
}

struct HeldLedger {
    recording: Gate,
    recorded: Gate,
}

impl RelayClientLedger for HeldLedger {
    fn track(&self, _pid: u32) -> BoxFuture<'static, ForgetRelayClient> {
        self.recording.open();
        let recorded = self.recorded.wait();
        async move {
            recorded.await;
            let forget: ForgetRelayClient = Box::new(|| {});
            forget
        }
        .boxed()
    }
}

#[tokio::test]
async fn still_owns_a_relay_client_when_activation_is_interrupted_while_recording_it() {
    let fixture = transport(TransportOptions::default());
    let (recording, recorded) = (Gate::new(), Gate::new());
    let mut test = setup(Arc::clone(&fixture.spawn));
    test.deps().relay_client_ledger = Arc::new(HeldLedger {
        recording: recording.clone(),
        recorded: recorded.clone(),
    });
    let runtime = test.make();

    let activation = apply(&runtime, Some(tunnel_config()));
    recording.wait().await;
    activation.abort();
    recorded.open();
    assert!(activation.await.unwrap_err().is_cancelled());

    // The handed-over connector is supervised: its exit starts a replacement.
    assert_eq!(fixture.started.take().await, 0);
    settle().await;
    lock(&fixture.exits)[&0].send_replace(Some(1));
    assert_eq!(fixture.started.take().await, 1);

    runtime.apply_config(None).await;
    assert_eq!(fixture.killed(), [800, 801]);
}

#[tokio::test]
async fn preserves_an_explicit_transport_choice_despite_repeated_quic_stalls() {
    let fixture = transport(TransportOptions::default());
    let mut test = setup(Arc::clone(&fixture.spawn));
    test.deps().env = HashMap::from([("TUNNEL_TRANSPORT_PROTOCOL".to_owned(), "quic".to_owned())]);
    let runtime = test.make();
    runtime.apply_config(Some(tunnel_config())).await;
    fixture
        .observe(&runtime, 0, &QUIC_DIAL_WARNING.repeat(30))
        .await;
    fixture
        .observe(&runtime, 0, &QUIC_DATAGRAM_WARNING.repeat(30))
        .await;
    settle().await;
    assert_eq!(fixture.spawned(), 1);
    assert_eq!(fixture.killed(), Vec::<u32>::new());
    assert!(!fixture.names_protocol(0));
    assert_eq!(
        fixture.env(0, "TUNNEL_TRANSPORT_PROTOCOL").as_deref(),
        Some("quic")
    );
}

/// A runtime over `secrets` that shares `start`'s clock with the earlier ones.
fn restarted(
    fixture: &Transport,
    secrets: &Arc<server_secret_store::ServerSecretStore>,
    start: Instant,
    choice: Option<&str>,
) -> (Setup, Arc<CloudManagedEndpointRuntime>) {
    let mut test = setup(Arc::clone(&fixture.spawn));
    let deps = test.deps();
    deps.secrets = Arc::clone(secrets) as Arc<dyn ServerSecretStore>;
    deps.current_time_millis = clock(start);
    if let Some(choice) = choice {
        deps.env = HashMap::from([("TUNNEL_TRANSPORT_PROTOCOL".to_owned(), choice.to_owned())]);
    }
    let runtime = test.make();
    (test, runtime)
}

fn secret_store() -> (
    tempfile::TempDir,
    Arc<server_secret_store::ServerSecretStore>,
) {
    let dir = tempfile::tempdir().unwrap();
    let store = server_secret_store::ServerSecretStore::open(dir.path().join("secrets")).unwrap();
    (dir, Arc::new(store))
}

#[tokio::test(start_paused = true)]
async fn retains_automatic_http2_fallback_across_restarts_until_expiry_and_respects_overrides() {
    let (_dir, secrets) = secret_store();
    let start = Instant::now();
    let fixture = transport(TransportOptions::default());
    {
        let (_test, runtime) = restarted(&fixture, &secrets, start, None);
        runtime.apply_config(Some(tunnel_config())).await;
        assert_eq!(fixture.started.take().await, 0);
        assert!(!fixture.names_protocol(0));
        fixture.emit(0, &QUIC_DIAL_WARNING.repeat(30));
        assert_eq!(fixture.started.take().await, 1);
        fixture.observe(&runtime, 1, "").await;
        assert!(fixture.uses_http2(1));
        runtime.shutdown().await;
    }

    tokio::time::advance(Duration::from_secs(3600)).await;
    for choice in [None, Some("quic"), Some("http2"), Some("auto"), None] {
        let next = transport(TransportOptions::default());
        let (_test, runtime) = restarted(&next, &secrets, start, choice);
        runtime.apply_config(Some(tunnel_config())).await;
        match choice {
            None => assert!(next.uses_http2(0)),
            Some(choice) => {
                assert!(!next.names_protocol(0));
                assert_eq!(
                    next.env(0, "TUNNEL_TRANSPORT_PROTOCOL").as_deref(),
                    Some(choice)
                );
                next.observe(&runtime, 0, &QUIC_DIAL_WARNING.repeat(30))
                    .await;
                settle().await;
                assert_eq!(next.spawned(), 1);
            }
        }
        runtime.shutdown().await;
    }

    // Reusing the hint one hour later must not extend its original lifetime.
    tokio::time::advance(Duration::from_secs(23 * 3600)).await;
    let next = transport(TransportOptions::default());
    let (_test, runtime) = restarted(&next, &secrets, start, None);
    runtime.apply_config(Some(tunnel_config())).await;
    assert!(!next.names_protocol(0));
    assert_eq!(next.started.take().await, 0);
    next.emit(0, &QUIC_DATAGRAM_WARNING.repeat(30));
    assert_eq!(next.started.take().await, 1);
    assert!(next.uses_http2(1));
    runtime.shutdown().await;
}

#[tokio::test]
async fn remembers_an_http2_fallback_the_relay_client_made_on_its_own() {
    let (_dir, secrets) = secret_store();
    let start = Instant::now();
    let registered = |protocol: &str| {
        format!(
            "2026-11-10T01:43:17Z INF Registered tunnel connection connIndex=0 connection=c1 event=0 ip=198.41.192.7 location=fra08 protocol={protocol}\n"
        )
    };
    {
        let fixture = transport(TransportOptions::default());
        let (_test, runtime) = restarted(&fixture, &secrets, start, None);
        runtime.apply_config(Some(tunnel_config())).await;
        fixture.emit(0, &registered("quic"));
        connected(&runtime).await;
        runtime.shutdown().await;
    }
    {
        let fixture = transport(TransportOptions::default());
        let (_test, runtime) = restarted(&fixture, &secrets, start, None);
        runtime.apply_config(Some(tunnel_config())).await;
        assert!(!fixture.names_protocol(0));
        // cloudflared, started with `auto`, gave up on QUIC itself.
        fixture.emit(0, &registered("http2"));
        connected(&runtime).await;
        settle().await;
        // The connector already runs on HTTP/2, so it is not restarted.
        assert_eq!(fixture.spawned(), 1);
        assert_eq!(fixture.killed(), Vec::<u32>::new());
        runtime.shutdown().await;
    }
    let fixture = transport(TransportOptions::default());
    let (_test, runtime) = restarted(&fixture, &secrets, start, None);
    runtime.apply_config(Some(tunnel_config())).await;
    assert!(fixture.uses_http2(0));
    runtime.shutdown().await;
}

#[tokio::test]
async fn ignores_invalid_or_unreadable_fallback_state_and_still_falls_back_if_persistence_fails() {
    for cached in [
        Some("not json"),
        Some(r#"{"fellBackAt":"invalid"}"#),
        Some(r#"{"fellBackAt":9007199254740991}"#),
        None,
    ] {
        let fixture = transport(TransportOptions::default());
        let mut test = setup(Arc::clone(&fixture.spawn));
        test.deps().secrets = Arc::new(FakeSecrets {
            get: Some(match cached {
                Some(cached) => Ok(Some(cached.as_bytes().to_vec())),
                None => Err("unreadable".to_owned()),
            }),
            refuse_set: true,
        });
        let runtime = test.make();
        runtime.apply_config(Some(tunnel_config())).await;
        assert_eq!(fixture.started.take().await, 0);
        assert!(!fixture.names_protocol(0));
        fixture.emit(0, &QUIC_DIAL_WARNING.repeat(30));
        assert_eq!(fixture.started.take().await, 1);
        assert!(fixture.uses_http2(1));
        runtime.shutdown().await;
    }
}

#[tokio::test]
async fn requests_recovery_after_a_failed_http2_spawn_and_retries_with_http2() {
    let fixture = transport(TransportOptions {
        fail_spawn: Some(1),
        ..TransportOptions::default()
    });
    let runtime = setup(Arc::clone(&fixture.spawn)).make();
    runtime.apply_config(Some(tunnel_config())).await;
    assert_eq!(fixture.started.take().await, 0);
    fixture.emit(0, &QUIC_DIAL_WARNING.repeat(30));

    let requested = recovery(&runtime).await;
    assert_eq!(requested, tunnel_config());
    assert_eq!(fixture.killed(), [800]);
    assert_eq!(fixture.spawned(), 2);
    assert!(fixture.uses_http2(1));
    let status = runtime.apply_config(Some(requested)).await;
    assert_eq!(running_pid(&status), 802);
    fixture.observe(&runtime, 2, "").await;
    assert!(fixture.uses_http2(2));
}

#[tokio::test]
async fn decides_a_restart_only_once_it_holds_the_reconcile_lock() {
    let (checking, release, probe) = held_probe();
    let fixture = transport(TransportOptions {
        is_running: Some(probe),
        ..TransportOptions::default()
    });
    let runtime = setup(Arc::clone(&fixture.spawn)).make();
    runtime.apply_config(Some(tunnel_config())).await;
    fixture.observe(&runtime, 0, "").await;

    // Hold reconciliation in a process probe so the restart waits for the lock.
    let probing = apply(&runtime, Some(tunnel_config()));
    checking.wait().await;
    let still_dead = Arc::new(AtomicBool::new(true));
    let restart = {
        let (runtime, still_dead) = (Arc::clone(&runtime), Arc::clone(&still_dead));
        tokio::spawn(async move {
            runtime
                .restart_connector(800, async move { still_dead.load(Ordering::SeqCst) })
                .await
        })
    };
    settle().await;
    still_dead.store(false, Ordering::SeqCst);
    release.open();
    probing.await.unwrap();

    assert!(!restart.await.unwrap());
    assert_eq!(fixture.killed(), Vec::<u32>::new());
}

fn log_lines(contents: &str) -> Vec<(String, String)> {
    contents
        .trim()
        .split('\n')
        .map(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            (
                entry["level"].as_str().unwrap().to_owned(),
                entry["message"][0].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn keeps_redacted_connector_logs_bounded_even_when_rotation_fails() {
    for rotation_blocked in [false, true] {
        let base = tempfile::tempdir().unwrap();
        let logs_dir = base.path().join("userdata").join("logs");
        let log_path = logs_dir.join("relay-client.ndjson");
        let existing = "x".repeat(1024 * 1024);
        if rotation_blocked {
            let blocked = logs_dir.join("relay-client.ndjson.2");
            std::fs::create_dir_all(&blocked).unwrap();
            std::fs::write(blocked.join("blocked"), "blocks rotation").unwrap();
            std::fs::write(&log_path, &existing).unwrap();
        }
        let start_runtime = |fixture: &Transport| {
            let mut test = setup(Arc::clone(&fixture.spawn));
            test.deps().logs_dir = logs_dir.to_string_lossy().into_owned();
            let runtime = test.make();
            (test, runtime)
        };
        let fixture = transport(TransportOptions::default());
        let (test, runtime) = start_runtime(&fixture);
        runtime
            .apply_config(Some(config("connector-secret", Some("tunnel-1"))))
            .await;
        fixture
            .observe(
                &runtime,
                0,
                "2026-10-16T20:29:40Z ERR Failed to serve tunnel connection error=\"rejected connector-secret\" connIndex=0\n",
            )
            .await;
        runtime.shutdown().await;

        let log = std::fs::read_to_string(&log_path).unwrap();
        if rotation_blocked {
            assert_eq!(log.len(), existing.len());
            let warnings = lock(&test.logs)
                .iter()
                .filter(|entry| entry.1 == "Relay client log unavailable")
                .count();
            assert_eq!(warnings, 1);
            continue;
        }
        assert_eq!(
            log_lines(&log),
            [
                (
                    "INFO",
                    "Relay client process started; waiting for tunnel connection"
                ),
                ("WARN", "Relay client reported a transport warning"),
                ("INFO", "Relay client tunnel connection registered"),
                ("INFO", "Relay client stopped"),
            ]
            .map(|(level, message)| (level.to_owned(), message.to_owned()))
        );
        assert!(log.contains("rejected <redacted>"));
        assert!(!log.contains("connector-secret"));

        let oversized = transport(TransportOptions::default());
        let (_test, runtime) = start_runtime(&oversized);
        runtime.apply_config(Some(tunnel_config())).await;
        oversized
            .observe(&runtime, 0, &format!("ERR {}\n", "界".repeat(1024 * 1024)))
            .await;
        runtime.shutdown().await;
        let mut entries = Vec::new();
        for file in std::fs::read_dir(&logs_dir).unwrap() {
            let file = file.unwrap();
            if !file
                .file_name()
                .to_string_lossy()
                .starts_with("relay-client.ndjson")
            {
                continue;
            }
            let contents = std::fs::read_to_string(file.path()).unwrap();
            assert!(contents.len() <= 1024 * 1024);
            entries.extend(log_lines(&contents));
        }
        assert!(
            entries
                .iter()
                .any(|entry| entry.1 == "Relay client log entry omitted: exceeds 1 MiB")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn discards_a_pending_fallback_when_its_connector_is_replaced_or_removed() {
    for next_config in [Some(config("replacement", Some("tunnel-1"))), None] {
        let (checking, release, probe) = held_probe();
        let fixture = transport(TransportOptions {
            is_running: Some(probe),
            ..TransportOptions::default()
        });
        let runtime = setup(Arc::clone(&fixture.spawn)).make();
        runtime.apply_config(Some(tunnel_config())).await;
        fixture.observe(&runtime, 0, "").await;

        // Hold reconciliation in a process probe so config changes queue before fallback.
        let probing = apply(&runtime, Some(tunnel_config()));
        checking.wait().await;
        let change = apply(&runtime, next_config.clone());
        settle().await;
        fixture
            .observe(&runtime, 0, &QUIC_DIAL_WARNING.repeat(30))
            .await;
        settle().await;
        release.open();
        probing.await.unwrap();
        change.await.unwrap();
        settle().await;

        let spawned = if next_config.is_some() { 2 } else { 1 };
        assert_eq!(fixture.killed(), [800]);
        assert_eq!(fixture.spawned(), spawned);
        if next_config.is_some() {
            assert_eq!(
                fixture.env(1, "TUNNEL_TOKEN").as_deref(),
                Some("replacement")
            );
            assert!(!fixture.names_protocol(1));
        }
        runtime.apply_config(None).await;
        // Buffered output and the old exit cannot revive a removed configuration.
        fixture.emit(0, &QUIC_DIAL_WARNING.repeat(30));
        tokio::time::sleep(Duration::from_secs(5 * 60)).await;
        assert_eq!(fixture.spawned(), spawned);
        let killed: &[u32] = if next_config.is_some() {
            &[800, 801]
        } else {
            &[800]
        };
        assert_eq!(fixture.killed(), killed);
    }
}

#[tokio::test(start_paused = true)]
async fn recovers_a_rejected_tunnel_without_waiting_for_the_connector_to_exit() {
    let (first_batch, second_batch) = (Gate::new(), Gate::new());
    let (sender, output) = output_channel();
    let output = {
        let (first_batch, second_batch) = (first_batch.clone(), second_batch.clone());
        output
            .inspect(move |chunk| match chunk.as_deref() {
                Ok(b"first checkpoint\n") => first_batch.open(),
                Ok(b"second checkpoint\n") => second_batch.open(),
                _ => {}
            })
            .boxed()
    };
    let output = Mutex::new(Some(output));
    let spawns = Arc::<Mutex<Vec<u32>>>::default();
    let recorded = Arc::clone(&spawns);
    let mut test = setup(spawner(move |_| {
        lock(&recorded).push(600);
        let mut child = handle(600, || {});
        child.output = Mutex::new(lock(&output).take());
        futures::future::ready(spawned(child)).boxed()
    }));
    let runtime = test.make();
    let config = config("token", Some("deleted-tunnel"));
    let rejected = "2026-09-15T06:30:43Z ERR Register tunnel error from server side error=\"Failed to get tunnel\" connIndex=0 event=0 ip=198.41.200.23\n";
    let emit = |text: String| sender.send(text.into_bytes()).unwrap();

    let requests = Events::new();
    let consumer = {
        let requests = Arc::clone(&requests);
        let mut stream = runtime.recovery_requests();
        tokio::spawn(async move {
            while let Some(requested) = stream.next().await {
                requests.offer(requested);
            }
        })
    };
    runtime.apply_config(Some(config.clone())).await;

    emit(rejected.repeat(3));
    emit("first checkpoint\n".to_owned());
    first_batch.wait().await;
    settle().await;
    assert!(requests.receiver.lock().await.try_recv().is_err());

    emit(format!(
        "2026-06-17T02:00:00Z INF Registered tunnel connection connIndex=0\n{}",
        rejected.repeat(3)
    ));
    emit("second checkpoint\n".to_owned());
    second_batch.wait().await;
    settle().await;
    assert!(requests.receiver.lock().await.try_recv().is_err());

    emit(rejected.to_owned());
    assert_eq!(requests.take().await, config);
    emit(rejected.repeat(4));
    assert_eq!(requests.take().await, config);
    assert_eq!(*lock(&spawns), [600]);
    consumer.abort();
}

/// Records every command and killed pid; pids count up from `first`.
fn counting_spawner(
    first: u32,
) -> (
    Spawn,
    Arc<Mutex<Vec<ConnectorCommand>>>,
    Arc<Mutex<Vec<u32>>>,
) {
    let commands = Arc::<Mutex<Vec<ConnectorCommand>>>::default();
    let killed = Arc::<Mutex<Vec<u32>>>::default();
    let spawn = {
        let (commands, killed) = (Arc::clone(&commands), Arc::clone(&killed));
        spawner(move |command| {
            let mut commands = lock(&commands);
            let pid = first + u32::try_from(commands.len()).unwrap();
            commands.push(command);
            let killed = Arc::clone(&killed);
            let child = handle(pid, move || lock(&killed).push(pid));
            futures::future::ready(spawned(child)).boxed()
        })
    };
    (spawn, commands, killed)
}

#[tokio::test]
async fn starts_deduplicates_rotates_and_stops_the_cloudflare_connector() {
    let (spawn, commands, killed) = counting_spawner(100);
    let runtime = setup(spawn).make();
    let named = |token: &str| RelayManagedEndpointRuntimeConfig {
        tunnel_name: Some("t3-code-env-1".to_owned()),
        ..config(token, Some("tunnel-1"))
    };
    runtime.apply_config(Some(named("token-1"))).await;
    runtime.apply_config(Some(named("token-1"))).await;
    runtime.apply_config(Some(named("token-2"))).await;
    let stopped = runtime.apply_config(None).await;

    let commands = lock(&commands);
    let args = [
        "tunnel",
        "--no-autoupdate",
        "--loglevel",
        "info",
        "--output",
        "default",
        "--metrics",
        "127.0.0.1:0",
        "run",
    ];
    assert_eq!(commands.len(), 2);
    for (command, token) in commands.iter().zip(["token-1", "token-2"]) {
        assert_eq!(command.command, "cloudflared");
        assert_eq!(command.args, args);
        assert_eq!(command.env["TUNNEL_TOKEN"], token);
        assert_eq!((command.stdout, command.stderr), ("pipe", "pipe"));
        assert!(!command.detached);
        assert!(!command.shell);
    }
    assert_eq!(*lock(&killed), [100, 101]);
    assert_eq!(stopped, CloudManagedEndpointRuntimeStatus::Disabled);
}

/// Pids 400 and up; the first can be made to exit.
fn exiting_spawner() -> (Spawn, Exit, Arc<Events<u32>>, Arc<Events<u32>>) {
    let first_exit: Exit = watch::Sender::new(None);
    let (spawns, killed) = (Events::new(), Events::new());
    let spawn = {
        let (first_exit, spawns, killed) =
            (first_exit.clone(), Arc::clone(&spawns), Arc::clone(&killed));
        let count = Mutex::new(0);
        spawner(move |_| {
            let pid = {
                let mut count = lock(&count);
                *count += 1;
                399 + *count
            };
            spawns.offer(pid);
            let killed = Arc::clone(&killed);
            let mut child = handle(pid, move || killed.offer(pid));
            if pid == 400 {
                child.exit = first_exit.clone();
            }
            futures::future::ready(spawned(child)).boxed()
        })
    };
    (spawn, first_exit, spawns, killed)
}

#[tokio::test]
async fn supervises_the_active_connector_and_restarts_it_after_process_exit() {
    let (spawn, first_exit, spawns, killed) = exiting_spawner();
    let runtime = setup(spawn).make();
    let started = runtime.apply_config(Some(tunnel_config())).await;
    settle().await;
    first_exit.send_replace(Some(1));
    assert_eq!(spawns.take().await, 400);
    assert_eq!(spawns.take().await, 401);
    assert_eq!(running_pid(&started), 400);
    settle().await;
    assert_eq!(killed.take().await, 400);
    assert!(killed.receiver.lock().await.try_recv().is_err());
}

// SIGINT and SIGTERM reach the runtime through one flag.
#[tokio::test]
async fn does_not_restart_a_connector_that_exits_after_the_server_receives_a_shutdown_signal() {
    let (spawn, first_exit, spawns, killed) = exiting_spawner();
    let mut test = setup(spawn);
    let runtime = test.make();
    runtime.apply_config(Some(tunnel_config())).await;
    settle().await;
    test.shutdown.send_replace(true);
    // The process group receives the signal too, so the connector exits cleanly.
    first_exit.send_replace(Some(0));
    assert_eq!(killed.take().await, 400);
    // Holding the reconcile lock waits out the supervisor's restart decision.
    runtime.restart_connector(400, async { true }).await;
    assert_eq!(spawns.take().await, 400);
    assert!(spawns.receiver.lock().await.try_recv().is_err());
}

#[tokio::test]
async fn serializes_concurrent_connector_config_changes() {
    let (entered, release) = (Gate::new(), Gate::new());
    let spawns = Arc::<Mutex<Vec<u32>>>::default();
    let killed = Arc::<Mutex<Vec<u32>>>::default();
    let spawn = {
        let (spawns, killed) = (Arc::clone(&spawns), Arc::clone(&killed));
        let (entered, release) = (entered.clone(), release.clone());
        spawner(move |_| {
            let pid = {
                let mut spawns = lock(&spawns);
                let pid = 500 + u32::try_from(spawns.len()).unwrap();
                spawns.push(pid);
                pid
            };
            let killed = Arc::clone(&killed);
            let (entered, release) = (entered.clone(), release.clone());
            async move {
                if pid == 500 {
                    entered.open();
                    release.wait().await;
                }
                spawned(handle(pid, move || lock(&killed).push(pid)))
            }
            .boxed()
        })
    };
    let runtime = setup(spawn).make();
    let first = apply(&runtime, Some(config("token-1", None)));
    entered.wait().await;
    let second = apply(&runtime, Some(config("token-2", None)));
    release.open();

    first.await.unwrap();
    assert_eq!(running_pid(&second.await.unwrap()), 501);
    assert_eq!(*lock(&spawns), [500, 501]);
    assert_eq!(*lock(&killed), [500]);
}

type Install = Box<
    dyn Fn() -> BoxFuture<'static, Result<AvailableRelayClient, RelayClientInstallError>>
        + Send
        + Sync,
>;

/// Installs the pin once `release` opens, after which `installed` is set.
fn install_once(release: &Gate, installed: &Arc<AtomicBool>) -> Install {
    let (release, installed) = (release.clone(), Arc::clone(installed));
    Box::new(move || {
        let (release, installed) = (release.wait(), Arc::clone(&installed));
        async move {
            release.await;
            installed.store(true, Ordering::SeqCst);
            Ok(pinned_client())
        }
        .boxed()
    })
}

/// Resolves to `before` until the pin is installed.
fn upgrading(before: RelayClientStatus, release: &Gate, pruned: &Gate) -> FakeRelayClient {
    let installed = Arc::new(AtomicBool::new(false));
    let install = install_once(release, &installed);
    FakeRelayClient {
        resolve: Box::new(move || {
            if installed.load(Ordering::SeqCst) {
                status_of(&pinned_client())
            } else {
                before.clone()
            }
        }),
        install,
        pruned: pruned.clone(),
    }
}

fn older_client() -> RelayClientStatus {
    available(OLDER_PATH, RelayClientExecutableSource::Managed, "2025.9.0")
}

#[tokio::test]
async fn runs_an_older_relay_client_while_the_pinned_one_installs_then_hands_off_to_it_and_prunes()
{
    let (release, pruned, older_stopped) = (Gate::new(), Gate::new(), Gate::new());
    let spawns = Events::new();
    let (sender, output) = output_channel();
    let spawn = {
        let (spawns, older_stopped) = (Arc::clone(&spawns), older_stopped.clone());
        let output = Mutex::new(Some(output));
        spawner(move |command| {
            spawns.offer(command.command.clone());
            let pinned = command.command == PINNED_PATH;
            let older_stopped = older_stopped.clone();
            let mut child = handle(if pinned { 2 } else { 1 }, move || {
                if !pinned {
                    older_stopped.open();
                }
            });
            if pinned {
                child.output = Mutex::new(lock(&output).take());
            }
            futures::future::ready(spawned(child)).boxed()
        })
    };
    let mut test = setup(spawn);
    test.deps().relay_client = Arc::new(upgrading(older_client(), &release, &pruned));
    let runtime = test.make();

    let status = runtime.apply_config(Some(config("token", None))).await;
    assert_eq!(running_pid(&status), 1);
    assert_eq!(spawns.take().await, OLDER_PATH);

    release.open();
    assert_eq!(spawns.take().await, PINNED_PATH);
    settle().await;
    assert!(!older_stopped.is_open());

    sender
        .send(b"2026-10-08T00:00:00Z INF Registered tunnel connection connIndex=0\n".to_vec())
        .unwrap();
    older_stopped.wait().await;
    pruned.wait().await;
}

#[tokio::test]
async fn installs_a_missing_relay_client_in_the_background_and_then_starts_it() {
    let (release, pruned) = (Gate::new(), Gate::new());
    release.open();
    let spawns = Events::new();
    let recorded = Arc::clone(&spawns);
    let mut test = setup(spawner(move |command| {
        recorded.offer(command.command);
        futures::future::ready(spawned(handle(3, || {}))).boxed()
    }));
    let missing = RelayClientStatus::Missing {
        version: CLOUDFLARED_VERSION.to_owned(),
    };
    test.deps().relay_client = Arc::new(upgrading(missing, &release, &pruned));
    let runtime = test.make();

    let status = runtime.apply_config(Some(config("token", None))).await;
    assert!(matches!(
        status,
        CloudManagedEndpointRuntimeStatus::Failed {
            failure: "not-installed",
            ..
        }
    ));
    assert_eq!(spawns.take().await, PINNED_PATH);
}

#[tokio::test]
async fn keeps_the_older_connector_when_the_updated_relay_client_fails_to_start() {
    let (release, pruned, attempted, older_killed) =
        (Gate::new(), Gate::new(), Gate::new(), Gate::new());
    let spawn = {
        let (attempted, older_killed) = (attempted.clone(), older_killed.clone());
        spawner(move |command| {
            if command.command == PINNED_PATH {
                attempted.open();
                return futures::future::ready(Err("PermissionDenied".to_owned())).boxed();
            }
            let older_killed = older_killed.clone();
            futures::future::ready(spawned(handle(6, move || older_killed.open()))).boxed()
        })
    };
    let mut test = setup(spawn);
    test.deps().relay_client = Arc::new(upgrading(older_client(), &release, &pruned));
    let runtime = test.make();
    let config = config("token", None);
    let status = runtime.apply_config(Some(config.clone())).await;
    assert_eq!(running_pid(&status), 6);

    release.open();
    attempted.wait().await;
    let status = runtime.apply_config(Some(config)).await;
    assert_eq!(running_pid(&status), 6);
    assert!(!older_killed.is_open());
}

#[tokio::test]
async fn requests_recovery_when_the_older_connector_exited_during_a_failed_swap() {
    let (release, pruned) = (Gate::new(), Gate::new());
    let spawn = {
        let release = release.clone();
        spawner(move |command| {
            if command.command == PINNED_PATH {
                return futures::future::ready(Err("PermissionDenied".to_owned())).boxed();
            }
            let release = release.clone();
            let mut child = handle(12, || {});
            // It has exited by the time the install is done.
            child.is_running = Arc::new(move || futures::future::ready(!release.is_open()).boxed());
            futures::future::ready(spawned(child)).boxed()
        })
    };
    let mut test = setup(spawn);
    test.deps().relay_client = Arc::new(upgrading(older_client(), &release, &pruned));
    let runtime = test.make();
    let config = config("token", None);
    let status = runtime.apply_config(Some(config.clone())).await;
    assert_eq!(running_pid(&status), 12);

    release.open();
    assert_eq!(recovery(&runtime).await, config);
}

#[tokio::test]
async fn restarts_a_self_updated_pinned_folder_connector_once_the_pin_is_reinstalled() {
    let version = Arc::new(Mutex::new("2026.9.3".to_owned()));
    let release = Gate::new();
    let spawns = Events::new();
    let spawn = {
        let (spawns, version) = (Arc::clone(&spawns), Arc::clone(&version));
        spawner(move |_| {
            spawns.offer(lock(&version).clone());
            futures::future::ready(spawned(handle(7, || {}))).boxed()
        })
    };
    let current = {
        let version = Arc::clone(&version);
        move || AvailableRelayClient {
            version: lock(&version).clone(),
            ..pinned_client()
        }
    };
    let resolve = current.clone();
    let gate = release.clone();
    let mut test = setup(spawn);
    test.deps().relay_client = Arc::new(FakeRelayClient {
        resolve: Box::new(move || status_of(&resolve())),
        install: Box::new(move || {
            let (gate, version, current) = (gate.wait(), Arc::clone(&version), current.clone());
            async move {
                gate.await;
                *lock(&version) = CLOUDFLARED_VERSION.to_owned();
                Ok(current())
            }
            .boxed()
        }),
        pruned: Gate::new(),
    });
    let runtime = test.make();

    runtime.apply_config(Some(config("token", None))).await;
    assert_eq!(spawns.take().await, "2026.9.3");
    release.open();
    assert_eq!(spawns.take().await, CLOUDFLARED_VERSION);
}
