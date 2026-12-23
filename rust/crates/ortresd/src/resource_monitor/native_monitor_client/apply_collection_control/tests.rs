#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt as _, DuplexStream, Lines};
use tokio::sync::mpsc;

use super::*;

const NOW_MS: i64 = 1_781_697_600_000;

/// Time moves only when a test says so; every sleep is reported to the test.
struct ManualClock {
    now_ms: watch::Sender<i64>,
    sleeps: mpsc::UnboundedSender<Duration>,
}

impl DeviceClock for ManualClock {
    fn now_ms(&self) -> i64 {
        *self.now_ms.borrow()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let deadline = self.now_ms() + to_millis(duration);
        let mut now_ms = self.now_ms.subscribe();
        self.sleeps.send(duration).unwrap();
        async move {
            now_ms.wait_for(|now| *now >= deadline).await.unwrap();
        }
        .boxed()
    }
}

struct FakeProcess {
    exit: watch::Receiver<Option<Result<i32, String>>>,
    closed: watch::Sender<bool>,
}

impl ChildProcess for FakeProcess {
    fn exit_code(&self) -> BoxFuture<'static, Result<i32, String>> {
        let mut exit = self.exit.clone();
        async move {
            let exit = exit.wait_for(Option::is_some).await.unwrap().clone();
            exit.unwrap()
        }
        .boxed()
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        async {
            self.closed.send_replace(true);
        }
        .boxed()
    }
}

/// The test's end of one spawned sidecar.
struct Sidecar {
    path: String,
    commands: Lines<BufReader<DuplexStream>>,
    events: Option<DuplexStream>,
    exit: watch::Sender<Option<Result<i32, String>>>,
    closed: watch::Receiver<bool>,
}

impl Sidecar {
    async fn send(&mut self, event: Value) {
        self.send_text(&format!("{event}\n")).await;
    }

    async fn send_text(&mut self, text: &str) {
        let events = self.events.as_mut().unwrap();
        events.write_all(text.as_bytes()).await.unwrap();
    }

    async fn command(&mut self) -> Value {
        serde_json::from_str(&self.commands.next_line().await.unwrap().unwrap()).unwrap()
    }

    async fn hello(&mut self) {
        self.send(hello()).await;
    }

    async fn wait_closed(&mut self) {
        self.closed.wait_for(|closed| *closed).await.unwrap();
    }
}

struct FakeSpawner {
    spawned: mpsc::UnboundedSender<Sidecar>,
    fails: bool,
}

impl ChildProcessSpawner for FakeSpawner {
    fn spawn(&self, path: &str, cwd: &str) -> Result<SpawnedChildProcess, String> {
        assert_eq!(cwd, "/work");
        if self.fails {
            return Err("spawn ENOENT".to_owned());
        }
        let (commands, stdin) = tokio::io::duplex(64 * 1024);
        let (events, stdout) = tokio::io::duplex(64 * 1024);
        let (exit, exited) = watch::channel(None);
        let (closed, closing) = watch::channel(false);
        self.spawned
            .send(Sidecar {
                path: path.to_owned(),
                commands: BufReader::new(commands).lines(),
                events: Some(events),
                exit,
                closed: closing,
            })
            .unwrap();
        Ok(SpawnedChildProcess {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(tokio::io::empty()),
            process: Box::new(FakeProcess {
                exit: exited,
                closed,
            }),
        })
    }
}

struct Fixture {
    client: Arc<NativeMonitorClient>,
    health: BoxStream<'static, NativeMonitorClientHealth>,
    clock: Arc<ManualClock>,
    sleeps: mpsc::UnboundedReceiver<Duration>,
    spawned: mpsc::UnboundedReceiver<Sidecar>,
}

/// This test's own executable stands in for the sidecar: it exists on every platform.
fn sidecar_path() -> String {
    std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn binary(path: &str) -> ResourceMonitorBinary {
    crate::resource_monitor::resource_monitor_binary::make(
        None,
        "win32",
        "x64",
        None,
        &HashMap::from([("ORTRES_RESOURCE_MONITOR_PATH".to_owned(), path.to_owned())]),
        "",
    )
}

impl Fixture {
    fn new(fails: bool) -> Self {
        let (sleep, sleeps) = mpsc::unbounded_channel();
        let (spawn, spawned) = mpsc::unbounded_channel();
        let clock = Arc::new(ManualClock {
            now_ms: watch::Sender::new(NOW_MS),
            sleeps: sleep,
        });
        let client = make(
            binary(&sidecar_path()),
            Arc::new(FakeSpawner {
                spawned: spawn,
                fails,
            }),
            Arc::clone(&clock) as Arc<dyn DeviceClock>,
            "/work".to_owned(),
        );
        let health = client.subscribe_health().changes;
        Self {
            client: Arc::new(client),
            health,
            clock,
            sleeps,
            spawned,
        }
    }

    /// A fixture whose sidecar has shaken hands and is idle.
    async fn healthy() -> (Self, Sidecar) {
        let mut fixture = Self::new(false);
        let sidecar = fixture.next_healthy_sidecar().await;
        (fixture, sidecar)
    }

    async fn next_healthy_sidecar(&mut self) -> Sidecar {
        let mut sidecar = self.spawned.recv().await.unwrap();
        assert_eq!(self.sleeps.recv().await, Some(HANDSHAKE_TIMEOUT));
        sidecar.hello().await;
        assert_eq!(sidecar.command().await["type"], "configure");
        assert_eq!(sidecar.command().await["type"], "setExternalProcesses");
        assert_eq!(self.client.health().status, "healthy");
        sidecar
    }

    /// Skips to the next published health with this status.
    async fn health(&mut self, status: &str) -> NativeMonitorClientHealth {
        loop {
            let health = self.health.next().await.unwrap();
            if health.status == status {
                return health;
            }
        }
    }

    async fn advance_through_sleep(&mut self, duration: Duration) {
        assert_eq!(self.sleeps.recv().await, Some(duration));
        self.advance(duration);
    }

    fn advance(&self, duration: Duration) {
        self.clock
            .now_ms
            .send_modify(|now| *now += to_millis(duration));
    }
}

fn hello() -> Value {
    json!({
        "version": 3, "type": "hello", "sidecarVersion": "0.1.0", "sidecarPid": 42,
        "platform": "linux", "arch": "x86_64",
        "capabilities": {
            "cumulativeCpuTime": true, "currentCpuPercent": true, "residentMemory": true,
            "virtualMemory": true, "ioBytes": true, "processStartTime": true, "processTree": true,
        },
    })
}

fn snapshot(sequence: i64, request_id: Option<&Value>) -> Value {
    let mut snapshot = json!({
        "version": 3, "type": "snapshot", "sequence": sequence,
        "sampledAtUnixMs": NOW_MS + sequence, "collectionDurationMicros": 300,
        "scannedProcessCount": 80, "retainedProcessCount": 0, "inaccessibleProcessCount": 0,
        "processes": [],
    });
    if let Some(request_id) = request_id {
        snapshot["requestId"] = request_id.clone();
    }
    snapshot
}

fn power(on_battery: BackgroundBooleanState) -> DesktopHostPowerSnapshot {
    DesktopHostPowerSnapshot {
        source: HostPowerSource::ElectronMain,
        idle: BackgroundBooleanState::False,
        idle_seconds: Some(0.0),
        locked: BackgroundBooleanState::False,
        suspended: false,
        on_battery,
        low_power_mode: BackgroundBooleanState::False,
        thermal_state: HostPowerThermalState::Nominal,
        stale: false,
        updated_at: "2026-06-17T12:00:00.000Z".to_owned(),
    }
}

fn set_interval(sample_interval_ms: i64) -> Value {
    json!({ "version": 3, "type": "setSampleInterval", "sampleIntervalMs": sample_interval_ms })
}

#[tokio::test]
async fn shakes_hands_and_configures_the_sidecar() {
    let mut fixture = Fixture::new(false);
    let external = vec![ExternalProcess {
        pid: 7,
        start_time_ms: Some(100),
    }];
    let mut sidecar = fixture.spawned.recv().await.unwrap();
    assert_eq!(sidecar.path, sidecar_path());
    assert_eq!(fixture.client.health().status, "starting");
    assert_eq!(
        fixture.client.capabilities().unwrap_err().message(),
        "Resource monitor is unavailable: handshake is incomplete"
    );
    assert_eq!(
        fixture.client.sample_now().await.unwrap_err().message(),
        "Resource monitor is unavailable: sidecar is not running"
    );
    fixture
        .client
        .set_external_processes(external.clone())
        .await
        .unwrap();

    sidecar.hello().await;
    assert_eq!(
        sidecar.command().await,
        json!({
            "version": 3, "type": "configure", "rootPid": std::process::id(),
            "sampleIntervalMs": 0, "externalProcesses": [{"pid": 7, "startTimeMs": 100}],
        })
    );
    assert_eq!(
        sidecar.command().await,
        json!({
            "version": 3, "type": "setExternalProcesses",
            "processes": [{"pid": 7, "startTimeMs": 100}],
        })
    );
    let health = fixture.health("healthy").await;
    assert_eq!(health.hello, Some(hello()));
    assert_eq!(health.last_error, None);
    assert_eq!(
        fixture.client.capabilities(),
        Ok(hello()["capabilities"].clone())
    );
    assert!(!fixture.client.retry());

    fixture
        .client
        .set_external_processes(vec![ExternalProcess {
            pid: 8,
            start_time_ms: None,
        }])
        .await
        .unwrap();
    assert_eq!(
        sidecar.command().await,
        json!({ "version": 3, "type": "setExternalProcesses", "processes": [{"pid": 8}] })
    );
}

#[tokio::test]
async fn restarts_a_sidecar_that_does_not_shake_hands() {
    let mut fixture = Fixture::new(false);
    let mut silent = fixture.spawned.recv().await.unwrap();
    fixture.advance_through_sleep(HANDSHAKE_TIMEOUT).await;

    let health = fixture.health("degraded").await;
    assert_eq!(
        health.last_error.as_deref(),
        Some("Resource monitor handshake timed out after 5000ms.")
    );
    assert_eq!(health.restart_count, 1);
    silent.wait_closed().await;

    fixture
        .advance_through_sleep(Duration::from_millis(500))
        .await;
    let mut sidecar = fixture.next_healthy_sidecar().await;
    sidecar.send(snapshot(1, None)).await;
    let mut health = fixture.client.health();
    while health.last_sample_at.is_none() {
        tokio::task::yield_now().await;
        health = fixture.client.health();
    }
    assert_eq!(health.status, "healthy");
    assert_eq!(
        health.last_sample_at.as_deref(),
        Some("2026-06-17T12:00:00.001Z")
    );
}

#[tokio::test]
async fn answers_a_sample_request_with_the_snapshot_that_names_it() {
    let (fixture, mut sidecar) = Fixture::healthy().await;
    let client = Arc::clone(&fixture.client);
    let sample = tokio::spawn(async move { client.sample_now().await });
    let command = sidecar.command().await;
    assert_eq!(command["type"], "sampleNow");

    sidecar.send(snapshot(1, None)).await;
    sidecar.send(snapshot(2, Some(&command["requestId"]))).await;
    let sample = sample.await.unwrap().unwrap();
    assert_eq!(sample.generation, 0);
    assert_eq!(sample.snapshot["sequence"], 2);
    assert!(lock(&fixture.client.inner.pending_samples).is_empty());
}

#[tokio::test]
async fn times_out_requests_the_sidecar_does_not_answer() {
    let (mut fixture, mut sidecar) = Fixture::healthy().await;

    let client = Arc::clone(&fixture.client);
    let sample = tokio::spawn(async move { client.sample_now().await });
    assert_eq!(sidecar.command().await["type"], "sampleNow");
    fixture.advance_through_sleep(SAMPLE_REQUEST_TIMEOUT).await;
    assert_eq!(
        sample.await.unwrap().unwrap_err().message(),
        "Resource monitor 'sampleNow' request timed out after 5000ms."
    );

    let client = Arc::clone(&fixture.client);
    let table = tokio::spawn(async move { client.process_table().await });
    assert_eq!(sidecar.command().await["type"], "processTable");
    fixture
        .advance_through_sleep(PROCESS_TABLE_REQUEST_TIMEOUT)
        .await;
    assert_eq!(
        table.await.unwrap().unwrap_err().message(),
        "Resource monitor 'processTable' request timed out after 5000ms."
    );

    let client = Arc::clone(&fixture.client);
    let history = tokio::spawn(async move { client.read_history(-5).await });
    let command = sidecar.command().await;
    assert_eq!(command["type"], "readHistory");
    assert_eq!(command["windowMs"], 0);
    fixture.advance_through_sleep(HISTORY_REQUEST_TIMEOUT).await;
    assert_eq!(
        history.await.unwrap().unwrap_err().message(),
        "Resource monitor 'readHistory' request timed out after 15000ms."
    );

    let inner = &fixture.client.inner;
    assert!(lock(&inner.pending_samples).is_empty());
    assert!(lock(&inner.pending_process_tables).is_empty());
    assert!(lock(&inner.pending_histories).is_empty());
    assert_eq!(fixture.client.health().status, "healthy");
}

#[tokio::test]
async fn joins_history_chunks_and_reads_the_process_table() {
    let (fixture, mut sidecar) = Fixture::healthy().await;
    let client = Arc::clone(&fixture.client);
    let history = tokio::spawn(async move { client.read_history(60_000).await });
    let command = sidecar.command().await;
    assert_eq!(command["windowMs"], 60_000);
    for (done, sequences) in [(false, vec![1, 2]), (true, vec![3])] {
        let snapshots: Vec<Value> = sequences.into_iter().map(|s| snapshot(s, None)).collect();
        sidecar
            .send(json!({
                "version": 3, "type": "historyChunk", "requestId": command["requestId"],
                "done": done, "snapshots": snapshots,
            }))
            .await;
    }
    let sequences: Vec<i64> = history
        .await
        .unwrap()
        .unwrap()
        .iter()
        .map(|snapshot| snapshot.sequence)
        .collect();
    assert_eq!(sequences, vec![1, 2, 3]);
    assert_eq!(
        fixture.client.health().last_sample_at.as_deref(),
        Some("2026-06-17T12:00:00.003Z")
    );

    let client = Arc::clone(&fixture.client);
    let table = tokio::spawn(async move { client.process_table().await });
    let command = sidecar.command().await;
    sidecar
        .send(json!({
            "version": 3, "type": "processTable", "requestId": command["requestId"],
            "processes": [{"pid": 7, "ppid": 1, "name": "codex"}],
        }))
        .await;
    assert_eq!(
        table.await.unwrap(),
        Ok(vec![ResourceMonitorProcessTableEntry {
            pid: 7,
            ppid: 1,
            name: "codex".to_owned(),
        }])
    );
}

#[tokio::test]
async fn samples_on_a_timer_only_while_a_snapshot_stream_is_read() {
    let (fixture, mut sidecar) = Fixture::healthy().await;
    let mut snapshots = fixture.client.snapshots();
    let first = tokio::spawn(async move { (snapshots.next().await, snapshots) });
    assert_eq!(sidecar.command().await, set_interval(1_000));
    assert_eq!(sidecar.command().await, set_streaming_command(true));
    assert_eq!(fixture.client.health().sample_interval_ms, 1_000);

    sidecar.send(snapshot(1, None)).await;
    let (first, snapshots) = first.await.unwrap();
    assert_eq!(first.unwrap().unwrap().snapshot["sequence"], 1);

    fixture
        .client
        .set_host_power_state(power(BackgroundBooleanState::True))
        .await
        .unwrap();
    assert_eq!(sidecar.command().await, set_interval(5_000));

    drop(snapshots);
    assert_eq!(sidecar.command().await, set_interval(0));
    assert_eq!(sidecar.command().await, set_streaming_command(false));
}

#[tokio::test]
async fn gives_back_the_subscriber_of_a_stream_dropped_while_it_starts() {
    let (fixture, mut sidecar) = Fixture::healthy().await;
    let mut snapshots = fixture.client.snapshots();
    assert!(snapshots.next().now_or_never().is_none());
    drop(snapshots);
    assert_eq!(sidecar.command().await, set_interval(1_000));
    assert_eq!(sidecar.command().await, set_streaming_command(true));
    assert_eq!(sidecar.command().await, set_interval(0));
    assert_eq!(sidecar.command().await, set_streaming_command(false));
}

#[tokio::test]
async fn a_restarted_sidecar_gets_the_live_control_state() {
    let (mut fixture, mut sidecar) = Fixture::healthy().await;
    let mut snapshots = fixture.client.snapshots();
    let reader = tokio::spawn(async move { snapshots.next().await });
    assert_eq!(sidecar.command().await, set_interval(1_000));
    assert_eq!(sidecar.command().await, set_streaming_command(true));
    sidecar.exit.send_replace(Some(Ok(3)));
    let health = fixture.health("degraded").await;
    assert_eq!(
        health.last_error.as_deref(),
        Some("Resource monitor exited with code 3.")
    );
    assert_eq!(health.hello, None);
    fixture
        .advance_through_sleep(Duration::from_millis(500))
        .await;

    let mut restarted = fixture.spawned.recv().await.unwrap();
    restarted.hello().await;
    let configure = restarted.command().await;
    assert_eq!(configure["type"], "configure");
    assert_eq!(configure["sampleIntervalMs"], 1_000);
    assert_eq!(restarted.command().await, set_streaming_command(true));
    restarted.send(snapshot(1, None)).await;
    assert_eq!(reader.await.unwrap().unwrap().unwrap().generation, 1);
}

#[tokio::test]
async fn fails_open_requests_when_the_sidecar_ends() {
    let (mut fixture, mut sidecar) = Fixture::healthy().await;
    let client = Arc::clone(&fixture.client);
    let sample = tokio::spawn(async move { client.sample_now().await });
    sidecar.command().await;
    sidecar.events = None;
    assert_eq!(
        sample.await.unwrap().unwrap_err().tag(),
        "NativeMonitorStreamClosed"
    );
    sidecar.wait_closed().await;
    assert_eq!(
        fixture.health("degraded").await.last_error.as_deref(),
        Some("Resource monitor event stream closed unexpectedly.")
    );
    assert_eq!(
        fixture.client.sample_now().await.unwrap_err().message(),
        "Resource monitor is unavailable: Resource monitor event stream closed unexpectedly."
    );
}

#[tokio::test]
async fn restarts_after_output_it_cannot_accept() {
    for (output, message) in [
        (
            json!({"version": 2, "type": "hello"}).to_string(),
            "Resource monitor protocol 2 is incompatible with expected protocol 3.",
        ),
        (
            "not json".to_owned(),
            "Failed to decode resource monitor output.",
        ),
        (
            json!({"version": 3, "type": "snapshot"}).to_string(),
            "Failed to decode resource monitor output.",
        ),
        (
            json!({
                "version": 3, "type": "error", "code": "protocol-mismatch",
                "message": "unsupported protocol version", "recoverable": false,
            })
            .to_string(),
            "Resource monitor command 'protocol-mismatch' failed.",
        ),
    ] {
        let (mut fixture, mut sidecar) = Fixture::healthy().await;
        sidecar.send_text(&format!(" \t\n{output}\n")).await;
        let mut health = fixture.health("degraded").await;
        while health.restart_count == 0 {
            health = fixture.health("degraded").await;
        }
        assert_eq!(health.last_error.as_deref(), Some(message));
        sidecar.wait_closed().await;
    }
}

#[tokio::test]
async fn keeps_the_sidecar_after_a_recoverable_error() {
    let (mut fixture, mut sidecar) = Fixture::healthy().await;
    sidecar
        .send(json!({
            "version": 3, "type": "error", "code": "invalid-command", "message": "bad line",
            "recoverable": true,
        }))
        .await;
    let health = fixture.health("degraded").await;
    assert_eq!(health.last_error.as_deref(), Some("bad line"));
    assert!(!fixture.client.retry());

    sidecar.send(snapshot(1, None)).await;
    let health = fixture.health("healthy").await;
    assert_eq!(health.last_error, None);
    assert_eq!(health.restart_count, 0);
}

#[tokio::test]
async fn gives_up_after_five_failures_until_it_is_retried() {
    let mut fixture = Fixture::new(true);
    for delay_ms in [500, 1_000, 2_000, 4_000] {
        fixture
            .advance_through_sleep(Duration::from_millis(delay_ms))
            .await;
    }
    let health = fixture.health("unavailable").await;
    assert_eq!(health.restart_count, 5);
    assert_eq!(
        health.last_error,
        Some(format!(
            "Failed to start resource monitor '{}'.",
            sidecar_path()
        ))
    );

    assert!(fixture.client.retry());
    assert_eq!(fixture.health("starting").await.last_error, None);
    // The failures are forgotten, so the backoff starts over.
    fixture
        .advance_through_sleep(Duration::from_millis(500))
        .await;
    assert_eq!(
        fixture.sleeps.recv().await,
        Some(Duration::from_millis(1_000))
    );
    assert!(fixture.client.retry());
    assert_eq!(
        fixture.sleeps.recv().await,
        Some(Duration::from_millis(500))
    );
}

#[tokio::test]
async fn forgets_failures_older_than_the_window() {
    let mut fixture = Fixture::new(true);
    for delay_ms in [500, 1_000, 2_000] {
        fixture
            .advance_through_sleep(Duration::from_millis(delay_ms))
            .await;
    }
    assert_eq!(
        fixture.sleeps.recv().await,
        Some(Duration::from_millis(4_000))
    );
    fixture.advance(Duration::from_secs(61));
    assert_eq!(
        fixture.sleeps.recv().await,
        Some(Duration::from_millis(500))
    );
    assert_eq!(fixture.client.health().status, "degraded");
}

#[tokio::test]
async fn closing_stops_the_sidecar_for_good() {
    let (mut fixture, mut sidecar) = Fixture::healthy().await;
    fixture.client.close().await;
    assert!(*sidecar.closed.borrow());
    assert_eq!(sidecar.commands.next_line().await.unwrap(), None);
    assert_eq!(
        fixture.client.sample_now().await.unwrap_err().tag(),
        "NativeMonitorUnavailable"
    );
    assert!(fixture.spawned.recv().now_or_never().is_none());
    fixture.client.close().await;
}

#[tokio::test]
async fn closing_ends_the_wait_for_a_restart() {
    let mut fixture = Fixture::new(true);
    assert_eq!(
        fixture.sleeps.recv().await,
        Some(Duration::from_millis(500))
    );
    fixture.client.close().await;
}

#[tokio::test]
async fn dropping_the_client_stops_the_sidecar() {
    let (fixture, mut sidecar) = Fixture::healthy().await;
    drop(fixture);
    sidecar.wait_closed().await;
}

fn shell_path() -> String {
    if cfg!(windows) {
        std::env::var("ComSpec").unwrap()
    } else {
        "/bin/sh".to_owned()
    }
}

#[tokio::test]
async fn talks_to_a_real_process_and_stops_it() {
    let cwd = std::env::temp_dir().to_string_lossy().into_owned();
    let mut child = NodeChildProcessSpawner.spawn(&shell_path(), &cwd).unwrap();
    child
        .stdin
        .write_all(b"echo ready\nexit 3\n")
        .await
        .unwrap();
    child.stdin.flush().await.unwrap();
    let mut output = String::new();
    child.stdout.read_to_string(&mut output).await.unwrap();
    assert!(output.contains("ready"), "{output}");
    assert_eq!(child.process.exit_code().await, Ok(3));

    // A shell with open input runs until it is stopped.
    let running = NodeChildProcessSpawner.spawn(&shell_path(), &cwd).unwrap();
    let exit = running.process.exit_code();
    running.process.close().await;
    assert_ne!(exit.await, Ok(0));

    let missing = std::env::temp_dir().join("ortres-no-such-resource-monitor");
    assert!(
        NodeChildProcessSpawner
            .spawn(&missing.to_string_lossy(), &cwd)
            .is_err()
    );
}
