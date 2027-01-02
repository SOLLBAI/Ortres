//! The cases of `terminal/Manager.test.ts`, against a fake PTY and a made-up process table.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use super::{HostOptions, LaunchHooks, Listener, Subscription, TerminalHost, TerminalPorts};
use crate::terminal_process::{InspectResult, ProcessTable, process_table_from_processes};
use crate::terminal_processes::{Inspection, Inspector, InspectorSource, SystemProcesses};
use crate::terminal_pty::{PtyAdapter, PtyEvent, PtyProcess, PtySignal, PtySink, PtySpawn};
use crate::terminal_session::{AttachInput, OpenInput, TerminalError, WriteInput};
use crate::terminal_wire::base64url;

type Log<T> = Arc<Mutex<Vec<T>>>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

struct FakeProcess {
    pid: u32,
    writes: Mutex<Vec<Vec<u8>>>,
    resizes: Mutex<Vec<(u16, u16)>>,
    signals: Mutex<Vec<PtySignal>>,
    /// Answers every signal as the system does for another user's process.
    refuses: AtomicBool,
    closed: AtomicBool,
    sink: Mutex<Option<PtySink>>,
    exit_on_listen: Option<i64>,
}

impl FakeProcess {
    fn send(&self, event: PtyEvent) {
        if let Some(sink) = lock(&self.sink).as_mut() {
            sink(event);
        }
    }

    fn emit(&self, data: &str) {
        self.send(PtyEvent::Data(data.to_owned()));
    }

    fn exit(&self, code: i64) {
        self.send(PtyEvent::Exit {
            exit_code: Some(code),
            signal: Some(0),
        });
    }

    fn killed(&self) -> bool {
        !lock(&self.signals).is_empty()
    }

    fn last_grid(&self) -> Option<(u16, u16)> {
        lock(&self.resizes).last().copied()
    }

    fn written(&self) -> Vec<Vec<u8>> {
        lock(&self.writes).clone()
    }
}

impl PtyProcess for FakeProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn write(&self, data: &[u8]) -> std::io::Result<()> {
        lock(&self.writes).push(data.to_vec());
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        lock(&self.resizes).push((cols, rows));
        Ok(())
    }

    fn kill(&self, signal: PtySignal) -> std::io::Result<()> {
        lock(&self.signals).push(signal);
        if self.refuses.load(Ordering::SeqCst) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn listen(&self, mut sink: PtySink) {
        if let Some(code) = self.exit_on_listen {
            sink(PtyEvent::Exit {
                exit_code: Some(code),
                signal: None,
            });
        }
        *lock(&self.sink) = Some(sink);
    }
}

#[derive(Default)]
struct FakePty {
    spawns: Mutex<Vec<PtySpawn>>,
    processes: Mutex<Vec<Arc<FakeProcess>>>,
    failures: Mutex<VecDeque<String>>,
    exit_on_listen: Mutex<Option<i64>>,
    /// Holds `wait_closed` until it is sent to.
    closing_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    closing: Notify,
    /// Which processes had been killed at each `wait_closed`.
    waited: Mutex<Vec<Vec<bool>>>,
    limits: Mutex<Vec<Duration>>,
}

impl FakePty {
    fn fail(&self, message: &str) {
        lock(&self.failures).push_back(message.to_owned());
    }

    fn spawns(&self) -> Vec<PtySpawn> {
        lock(&self.spawns).clone()
    }

    fn process(&self, index: usize) -> Arc<FakeProcess> {
        Arc::clone(&lock(&self.processes)[index])
    }

    fn killed(&self) -> Vec<bool> {
        lock(&self.processes)
            .iter()
            .map(|process| process.killed())
            .collect()
    }

    fn env(&self, index: usize) -> HashMap<String, String> {
        self.spawns()[index].env.iter().cloned().collect()
    }
}

impl PtyAdapter for FakePty {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn spawn(&self, spawn: &PtySpawn) -> Result<Arc<dyn PtyProcess>, String> {
        lock(&self.spawns).push(spawn.clone());
        if let Some(message) = lock(&self.failures).pop_front() {
            return Err(message);
        }
        let mut processes = lock(&self.processes);
        let process = Arc::new(FakeProcess {
            pid: 9000 + u32::try_from(processes.len()).unwrap(),
            writes: Mutex::default(),
            resizes: Mutex::default(),
            signals: Mutex::default(),
            refuses: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            sink: Mutex::default(),
            exit_on_listen: *lock(&self.exit_on_listen),
        });
        processes.push(Arc::clone(&process));
        Ok(process)
    }

    fn wait_closed(&self, limit: Duration) -> bool {
        lock(&self.limits).push(limit);
        lock(&self.waited).push(self.killed());
        self.closing.notify_one();
        if let Some(gate) = lock(&self.closing_gate).take() {
            return gate.recv().is_ok();
        }
        true
    }
}

type ProviderEnv = Box<
    dyn Fn(&str, &[(String, String)]) -> Result<Vec<(String, String)>, TerminalError> + Send + Sync,
>;

#[derive(Default)]
struct FakeLaunch {
    leases: Mutex<Vec<String>>,
    gate: Mutex<Option<oneshot::Receiver<()>>>,
    waiting: Notify,
    restores: Mutex<Vec<String>>,
    restored: Mutex<Option<oneshot::Receiver<bool>>>,
    provider: Mutex<Option<ProviderEnv>>,
}

impl LaunchHooks for FakeLaunch {
    fn lease<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Box<dyn Send>, String>> {
        Box::pin(async move {
            lock(&self.leases).push(path.to_owned());
            let gate = lock(&self.gate).take();
            if let Some(gate) = gate {
                self.waiting.notify_one();
                let _ = gate.await;
            }
            Ok(Box::new(()) as Box<dyn Send>)
        })
    }

    fn restore<'a>(&'a self, input: &'a OpenInput) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            lock(&self.restores).push(input.cwd.clone());
            let restored = lock(&self.restored).take();
            self.waiting.notify_one();
            match restored {
                Some(restored) => restored.await.unwrap_or(false),
                None => false,
            }
        })
    }

    fn provider_env<'a>(
        &'a self,
        provider_instance_id: &'a str,
        env: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<Vec<(String, String)>, TerminalError>> {
        Box::pin(async move {
            match lock(&self.provider).as_ref() {
                Some(resolve) => resolve(provider_instance_id, env),
                None => Ok(env.to_vec()),
            }
        })
    }
}

#[derive(Default)]
struct FakePorts(Mutex<HashMap<(String, String), Vec<u64>>>);

impl TerminalPorts for FakePorts {
    fn register(&self, thread_id: &str, terminal_id: &str, process_ids: &[u64]) {
        let key = (thread_id.to_owned(), terminal_id.to_owned());
        lock(&self.0).insert(key, process_ids.to_vec());
    }

    fn unregister(&self, thread_id: &str, terminal_id: &str) {
        lock(&self.0).remove(&(thread_id.to_owned(), terminal_id.to_owned()));
    }
}

/// The process table the fixture answers with, and how often it was asked.
#[derive(Default)]
struct Table {
    rows: Mutex<Vec<(u64, u64, String)>>,
    queries: AtomicU32,
}

impl Table {
    fn set(&self, rows: &[(u64, u64, &str)]) {
        let rows = rows
            .iter()
            .map(|(pid, parent, name)| (*pid, *parent, (*name).to_owned()));
        *lock(&self.rows) = rows.collect();
    }

    fn table(&self) -> ProcessTable {
        process_table_from_processes(&lock(&self.rows))
    }
}

/// Which foreground group a shell has; `Own` is a shell idle at its prompt.
#[derive(Clone, Copy)]
enum Foreground {
    Own,
    Group(Option<u64>),
}

fn source(platform: &str, table: &Arc<Table>, foreground: Foreground) -> Arc<SystemProcesses> {
    let table = Arc::clone(table);
    let processes = SystemProcesses::new(platform, "powershell.exe".to_owned())
        .with_table(Arc::new(move || {
            table.queries.fetch_add(1, Ordering::SeqCst);
            let listed = table.table();
            Box::pin(async move { Ok(listed) })
        }))
        .with_foreground(Arc::new(move |pid| match foreground {
            Foreground::Own => Some(u64::from(pid)),
            Foreground::Group(group) => group,
        }));
    Arc::new(processes)
}

struct Fixture {
    dir: tempfile::TempDir,
    logs: PathBuf,
    pty: Arc<FakePty>,
    launch: Arc<FakeLaunch>,
    table: Arc<Table>,
    host: Arc<TerminalHost>,
    events: Log<Value>,
    _events: Subscription,
}

fn recorder() -> (Listener, Log<Value>) {
    let log: Log<Value> = Log::default();
    let seen = Arc::clone(&log);
    (
        Arc::new(move |event: &Value| lock(&seen).push(event.clone())),
        log,
    )
}

fn types(events: &Log<Value>) -> Vec<String> {
    let events = lock(events);
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap().to_owned())
        .collect()
}

fn owned(env: &[(&str, &str)]) -> Vec<(String, String)> {
    env.iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// Lets the tasks the host started finish; the clock is paused, so this takes no time.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(10)).await;
}

fn fixture() -> Fixture {
    build(|_| {})
}

fn build(configure: impl FnOnce(&mut Setup)) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let pty = Arc::new(FakePty::default());
    let launch = Arc::new(FakeLaunch::default());
    let ports = Arc::new(FakePorts::default());
    let table = Arc::new(Table::default());
    let clock = AtomicU32::new(0);
    let mut options = HostOptions::new(
        logs.clone(),
        Arc::clone(&pty) as Arc<dyn PtyAdapter>,
        Arc::clone(&launch) as Arc<dyn LaunchHooks>,
        Arc::clone(&ports) as Arc<dyn TerminalPorts>,
        source("linux", &table, Foreground::Own),
    );
    options.platform = "linux".to_owned();
    options.home = "/home/test".to_owned();
    options.env = Arc::new(Vec::new);
    options.history_line_limit = 5;
    options.kill_grace = Duration::from_millis(1);
    // Tests of the poll set their own.
    options.poll_interval = Duration::from_secs(60 * 60 * 24);
    options.resolve_shell = Arc::new(|_, _, shell, _| Some(shell.to_owned()));
    options.now = Arc::new(move || {
        let tick = clock.fetch_add(1, Ordering::SeqCst);
        format!(
            "2026-01-01T{:02}:{:02}:{:02}.000Z",
            tick / 3600,
            tick / 60 % 60,
            tick % 60
        )
    });
    let mut setup = Setup {
        options,
        table: Arc::clone(&table),
        root: dir.path().to_owned(),
    };
    configure(&mut setup);
    let host = TerminalHost::start(setup.options).unwrap();
    let (listener, events) = recorder();
    let subscription = host.subscribe(listener);
    Fixture {
        dir,
        logs,
        pty,
        launch,
        table,
        host,
        events,
        _events: subscription,
    }
}

struct Setup {
    options: HostOptions,
    table: Arc<Table>,
    root: PathBuf,
}

impl Setup {
    fn env(&mut self, env: &[(&str, &str)]) {
        let env = owned(env);
        self.options.env = Arc::new(move || env.clone());
    }

    fn platform(&mut self, platform: &str) {
        self.options.platform = platform.to_owned();
        self.options.processes = source(platform, &self.table, Foreground::Own);
    }
}

impl Fixture {
    fn cwd(&self) -> String {
        self.dir.path().to_string_lossy().into_owned()
    }

    fn input(&self) -> OpenInput {
        OpenInput {
            thread_id: "thread-1".to_owned(),
            terminal_id: "term-1".to_owned(),
            cwd: self.cwd(),
            cols: Some(100),
            rows: Some(24),
            ..OpenInput::default()
        }
    }

    fn on(&self, thread_id: &str, terminal_id: &str) -> OpenInput {
        OpenInput {
            thread_id: thread_id.to_owned(),
            terminal_id: terminal_id.to_owned(),
            ..self.input()
        }
    }

    fn attach_input(&self) -> AttachInput {
        attach_of(self.input())
    }

    async fn open(&self, input: OpenInput) -> Value {
        self.host.open(input).await.unwrap()
    }

    async fn attach(&self, input: AttachInput, viewer: Option<&str>) -> (Subscription, Log<Value>) {
        let (listener, log) = recorder();
        let subscription = self.host.attach(input, viewer, listener).await.unwrap();
        (subscription, log)
    }

    async fn close(&self, terminal_id: Option<&str>, delete_history: bool) {
        self.host
            .close("thread-1", terminal_id, delete_history)
            .await
            .unwrap();
    }

    fn write(&self, terminal_id: &str, data: &str) {
        let input = write_input(terminal_id, data);
        self.host.write(&input, None).unwrap();
    }

    fn log_path(&self, thread_id: &str) -> PathBuf {
        self.logs
            .join(format!("terminal_{}.log", base64url(thread_id.as_bytes())))
    }

    fn log_names(&self) -> Vec<String> {
        let entries = std::fs::read_dir(&self.logs).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// What a later viewer is shown of the output: `open`, close, and open again.
    async fn restored(&self, output: &[&str]) -> String {
        self.open(self.input()).await;
        let process = self.pty.process(0);
        for data in output {
            process.emit(data);
        }
        self.close(None, false).await;
        history(&self.open(self.input()).await)
    }
}

fn history(snapshot: &Value) -> String {
    snapshot["history"].as_str().unwrap().to_owned()
}

fn attach_of(input: OpenInput) -> AttachInput {
    AttachInput {
        thread_id: input.thread_id,
        terminal_id: input.terminal_id,
        cwd: Some(input.cwd),
        cols: input.cols,
        rows: input.rows,
        env: input.env,
        provider_instance_id: input.provider_instance_id,
        ..AttachInput::default()
    }
}

fn resumed(input: OpenInput) -> AttachInput {
    AttachInput {
        resume: true,
        restart_if_not_running: true,
        ..attach_of(input)
    }
}

fn sized(input: OpenInput, cols: u16, rows: u16) -> OpenInput {
    OpenInput {
        cols: Some(cols),
        rows: Some(rows),
        ..input
    }
}

fn write_input(terminal_id: &str, data: &str) -> WriteInput {
    WriteInput {
        thread_id: "thread-1".to_owned(),
        terminal_id: terminal_id.to_owned(),
        data: data.to_owned(),
        ..WriteInput::default()
    }
}

#[tokio::test(start_paused = true)]
async fn spawns_lazily_and_reuses_the_running_terminal() {
    let t = fixture();
    let (first, second) = tokio::join!(t.open(t.input()), t.open(t.input()));
    let third = t.open(t.input()).await;
    for snapshot in [first, second, third] {
        assert_eq!(snapshot["threadId"], "thread-1");
    }
    assert_eq!(t.pty.spawns().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn attach_streams_live_on_when_a_terminal_is_closed_and_reopened() {
    let t = fixture();
    let (_stream, events) = t.attach(t.attach_input(), None).await;
    t.close(Some("term-1"), true).await;
    t.open(t.input()).await;
    assert_eq!(types(&events), ["snapshot", "closed", "snapshot"]);
    assert_eq!(lock(&events)[2]["snapshot"]["status"], "running");
    assert_eq!(t.pty.spawns().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn every_attached_stream_learns_the_shared_size() {
    let t = fixture();
    let (_wide, wide) = t.attach(attach_of(sized(t.input(), 130, 15)), None).await;
    let (_narrow, narrow) = t.attach(attach_of(sized(t.input(), 54, 15)), None).await;
    let spawn = &t.pty.spawns()[0];
    let grid = t
        .pty
        .process(0)
        .last_grid()
        .unwrap_or((spawn.cols, spawn.rows));
    let reported = |events: &Log<Value>| {
        lock(events).iter().rev().find_map(|event| {
            let source = if event["type"] == "snapshot" {
                &event["snapshot"]
            } else {
                event
            };
            Some((source["cols"].as_u64()?, source["rows"].as_u64()?))
        })
    };
    let expected = Some((u64::from(grid.0), u64::from(grid.1)));
    assert_eq!(grid, (54, 15));
    assert_eq!(reported(&wide), expected);
    assert_eq!(reported(&narrow), expected);
}

#[tokio::test(start_paused = true)]
async fn the_remaining_viewer_gets_the_grid_back() {
    let t = fixture();
    let (_wide, _) = t
        .attach(attach_of(sized(t.input(), 130, 15)), Some("wide"))
        .await;
    let (narrow, _) = t
        .attach(attach_of(sized(t.input(), 54, 15)), Some("narrow"))
        .await;
    let process = t.pty.process(0);
    t.host
        .resize("thread-1", "term-1", 80, 12, Some("narrow"))
        .await
        .unwrap();
    // A caller with no attached stream cannot override attached viewers.
    t.host
        .resize("thread-1", "term-1", 200, 50, None)
        .await
        .unwrap();
    assert_eq!(process.last_grid(), Some((80, 12)));
    drop(narrow);
    settle().await;
    assert_eq!(process.last_grid(), Some((130, 15)));
}

#[tokio::test(start_paused = true)]
async fn a_viewer_keeps_its_resized_grid_when_it_attaches_again() {
    let t = fixture();
    let (_wide, _) = t
        .attach(attach_of(sized(t.input(), 130, 15)), Some("wide"))
        .await;
    let (first, _) = t
        .attach(attach_of(sized(t.input(), 54, 15)), Some("phone"))
        .await;
    let process = t.pty.process(0);
    t.host
        .resize("thread-1", "term-1", 100, 15, Some("phone"))
        .await
        .unwrap();
    let mut again = attach_of(sized(t.input(), 54, 15));
    again.resume = true;
    let (retry, _) = t.attach(again, Some("phone")).await;
    assert_eq!(process.last_grid(), Some((100, 15)));
    drop(retry);
    drop(first);
    settle().await;
    assert_eq!(process.last_grid(), Some((130, 15)));
    assert_eq!(t.pty.spawns().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn one_attached_viewer_answers_terminal_queries() {
    let t = fixture();
    let other = attach_of(t.on("thread-1", "other"));
    let (first, _) = t.attach(t.attach_input(), Some("first")).await;
    let (_second, _) = t.attach(t.attach_input(), Some("second")).await;
    let (_other, _) = t.attach(other, Some("second")).await;
    let reply = "\x1b[?12;2$y";
    let write = |terminal: &str, viewer: &str, data: &str| {
        let mut input = write_input(terminal, data);
        input.reply = data == reply;
        t.host.write(&input, Some(viewer)).unwrap();
    };
    write("term-1", "first", reply);
    write("term-1", "second", reply);
    write("term-1", "second", "iHELLO");
    write("other", "second", reply);
    let bytes = |texts: &[&str]| {
        texts
            .iter()
            .map(|text| text.as_bytes().to_vec())
            .collect::<Vec<_>>()
    };
    assert_eq!(t.pty.process(0).written(), bytes(&[reply, "iHELLO"]));
    assert_eq!(t.pty.process(1).written(), bytes(&[reply]));
    drop(first);
    settle().await;
    write("term-1", "first", reply);
    write("term-1", "second", reply);
    write("term-1", "first", reply);
    assert_eq!(t.pty.process(0).written(), bytes(&[reply, "iHELLO", reply]));
}

#[tokio::test(start_paused = true)]
async fn a_stalled_viewer_hands_query_replies_to_another_viewer() {
    let t = fixture();
    let (first, _) = t.attach(t.attach_input(), Some("first")).await;
    let (_second, _) = t.attach(t.attach_input(), Some("second")).await;
    let reply = "\x1b[1;1R";
    let write = |viewer: &str| {
        let mut input = write_input("term-1", reply);
        input.reply = true;
        t.host.write(&input, Some(viewer)).unwrap();
    };

    // The first viewer to answer owns replies; the other's duplicate is dropped.
    write("first");
    write("second");
    // Once the owner falls behind, the other viewer takes over.
    t.host
        .set_viewer_behind("thread-1", "term-1", "first", true);
    write("first");
    write("second");
    // While the new owner is ahead, the caught-up old owner still does not answer.
    t.host
        .set_viewer_behind("thread-1", "term-1", "first", false);
    write("first");
    write("second");
    drop(first);
    assert_eq!(
        t.pty.process(0).written(),
        [reply.as_bytes().to_vec(), reply.as_bytes().to_vec()]
    );
}

#[tokio::test(start_paused = true)]
async fn resumed_attaches_do_not_respawn_a_closed_terminal() {
    let t = fixture();
    t.open(t.input()).await;
    t.close(Some("term-1"), false).await;
    let (_stream, events) = t.attach(resumed(t.input()), None).await;
    assert_eq!(types(&events), ["closed"]);
    assert_eq!(t.pty.spawns().len(), 1);
    t.open(t.input()).await;
    assert_eq!(types(&events), ["closed", "snapshot"]);
    assert_eq!(t.pty.spawns().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn resumed_attaches_respect_a_close_of_a_terminal_never_seen() {
    let t = fixture();
    t.close(Some("term-1"), false).await;
    let (_stream, events) = t.attach(resumed(t.input()), None).await;
    assert_eq!(types(&events), ["closed"]);
    assert_eq!(t.pty.spawns().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn resumed_attaches_leave_exited_and_evicted_terminals_stopped() {
    let t = build(|setup| setup.options.max_inactive_sessions = 1);
    t.open(t.input()).await;
    t.pty.process(0).exit(0);
    let (_stream, events) = t.attach(resumed(t.input()), None).await;
    assert_eq!(types(&events), ["snapshot"]);
    assert_eq!(lock(&events)[0]["snapshot"]["status"], "exited");
    assert_eq!(t.pty.spawns().len(), 1);
    // A second ended terminal evicts the older one.
    t.open(t.on("thread-2", "term-1")).await;
    t.pty.process(1).exit(0);
    let (_evicted, evicted) = t.attach(resumed(t.input()), None).await;
    assert_eq!(types(&evicted), ["closed"]);
    assert_eq!(t.pty.spawns().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn resumed_attaches_recreate_terminals_never_seen() {
    let t = fixture();
    let mut input = t.attach_input();
    input.resume = true;
    let (_stream, events) = t.attach(input, None).await;
    assert_eq!(lock(&events)[0]["snapshot"]["status"], "running");
    assert_eq!(t.pty.spawns().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_exit_replayed_on_subscription_follows_the_startup() {
    let t = fixture();
    *lock(&t.pty.exit_on_listen) = Some(7);
    t.open(t.input()).await;
    assert_eq!(types(&t.events), ["started", "exited"]);
    assert_eq!(lock(&t.events)[1]["exitCode"], 7);
    let (_stream, events) = t.attach(t.attach_input(), None).await;
    assert_eq!(lock(&events)[0]["snapshot"]["status"], "exited");
    assert_eq!(lock(&events)[0]["snapshot"]["exitCode"], 7);
}

#[tokio::test(start_paused = true)]
async fn terminals_of_one_thread_are_independent() {
    let t = fixture();
    t.open(t.on("thread-1", "default")).await;
    t.open(t.on("thread-1", "term-2")).await;
    t.write("default", "pwd\n");
    t.write("term-2", "ls\n");
    let mut binary = write_input("term-2", "\x1b[M \u{80}(");
    binary.binary = true;
    t.host.write(&binary, None).unwrap();
    assert_eq!(t.pty.process(0).written(), [b"pwd\n".to_vec()]);
    let mouse = vec![0x1b, 0x5b, 0x4d, 0x20, 0x80, 0x28];
    assert_eq!(t.pty.process(1).written(), [b"ls\n".to_vec(), mouse]);
}

#[tokio::test(start_paused = true)]
async fn settlement_closes_idle_shells_and_opted_in_actions_only() {
    let t = fixture();
    t.table.set(&[
        (9000, 1, "zsh"),
        (100, 9000, "zsh"),
        (9001, 1, "zsh"),
        (200, 9001, "node"),
        (9002, 1, "zsh"),
        (300, 9002, "zsh"),
        (301, 300, "sleep"),
        (9003, 1, "zsh"),
        (9004, 1, "zsh"),
        (400, 9004, "node"),
    ]);
    let stops = |input: OpenInput, stop| OpenInput {
        stop_on_settle: Some(stop),
        ..input
    };
    t.open(t.on("thread-1", "idle")).await;
    t.open(t.on("thread-1", "dev-server")).await;
    t.open(t.on("thread-1", "subshell")).await;
    t.open(stops(t.on("thread-2", "term-1"), true)).await;
    t.open(stops(t.on("thread-1", "managed-dev"), true)).await;
    t.host.close_idle("thread-1", None).await;
    settle().await;
    assert_eq!(t.pty.killed(), [true, false, false, false, false]);
    t.open(stops(t.on("thread-1", "managed-dev"), false)).await;
    t.host.close_on_settle("thread-1").await;
    settle().await;
    assert_eq!(t.pty.killed(), [true, false, false, false, false]);
    t.open(stops(t.on("thread-1", "managed-dev"), true)).await;
    t.host.close_on_settle("thread-1").await;
    settle().await;
    assert_eq!(t.pty.killed(), [true, false, false, false, true]);
}

#[tokio::test(start_paused = true)]
async fn reports_an_active_subprocess_of_any_terminal_of_a_thread() {
    let t = fixture();
    t.table.set(&[
        (9000, 1, "zsh"),
        (100, 9000, "zsh"),
        (9001, 1, "zsh"),
        (200, 9001, "node"),
        (9002, 1, "zsh"),
        (300, 9002, "node"),
    ]);
    t.open(t.on("thread-idle", "idle")).await;
    t.open(t.on("thread-active", "dev-server")).await;
    let mut managed = t.on("thread-managed", "managed-dev");
    managed.stop_on_settle = Some(true);
    t.open(managed).await;
    assert!(!t.host.has_active_subprocess("thread-none").await);
    assert!(!t.host.has_active_subprocess("thread-managed").await);
    assert!(!t.host.has_active_subprocess("thread-idle").await);
    assert!(t.host.has_active_subprocess("thread-active").await);
}

#[tokio::test(start_paused = true)]
async fn closing_hangs_up_the_jobs_of_the_shell() {
    for (platform, expected) in [
        (
            "linux",
            vec![PtySignal::Hangup, PtySignal::Terminate, PtySignal::Kill],
        ),
        ("win32", vec![PtySignal::Terminate, PtySignal::Kill]),
    ] {
        let t = build(|setup| setup.platform(platform));
        t.open(t.input()).await;
        t.close(None, false).await;
        settle().await;
        assert_eq!(*lock(&t.pty.process(0).signals), expected, "{platform}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_shell_replaced_by_exec_stays_open_on_settlement() {
    let t = build(|setup| setup.options.shell = Some("/bin/bash".to_owned()));
    t.table.set(&[(9000, 1, "node")]);
    t.open(t.input()).await;
    t.host.close_on_settle("thread-1").await;
    assert_eq!(t.pty.killed(), [false]);
}

#[tokio::test(start_paused = true)]
async fn the_foreground_group_decides_about_a_childless_shell_named_child() {
    for (platform, group, killed) in [
        ("linux", Some(9000), true),
        ("linux", Some(100), false),
        ("linux", None, false),
        ("darwin", Some(9000), true),
        ("darwin", Some(100), false),
    ] {
        let t = build(|setup| {
            setup.options.platform = platform.to_owned();
            setup.options.shell = Some("/bin/bash".to_owned());
            setup.options.processes = source(platform, &setup.table, Foreground::Group(group));
        });
        t.table.set(&[(9000, 1, "bash"), (100, 9000, "bash")]);
        t.open(t.input()).await;
        t.host.close_on_settle("thread-1").await;
        settle().await;
        assert_eq!(t.pty.killed(), [killed], "{platform} {group:?}");
    }
}

fn polling(setup: &mut Setup) {
    setup.options.poll_interval = Duration::from_secs(1);
    setup.options.kill_grace = Duration::ZERO;
}

fn activity(events: &Log<Value>) -> Vec<Option<String>> {
    (lock(events).iter())
        .filter(|event| event["type"] == "activity")
        .map(|event| {
            let running = event["hasRunningSubprocess"] == true;
            running.then(|| event["label"].as_str().unwrap().to_owned())
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn labels_a_command_by_its_whole_name() {
    let t = build(|setup| {
        setup.platform("darwin");
        polling(setup);
    });
    t.table
        .set(&[(9000, 1, "zsh"), (200, 9000, "Google Chrome")]);
    t.open(t.input()).await;
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert_eq!(activity(&t.events), [Some("Google Chrome".to_owned())]);
}

#[tokio::test(start_paused = true)]
async fn polls_a_steady_command_less_often_and_still_sees_it_exit() {
    let t = build(polling);
    let shell = (9000, 1, "zsh");
    t.table.set(&[shell, (200, 9000, "node")]);
    t.open(t.input()).await;
    let queries = |t: &Fixture| t.table.queries.swap(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(600) + Duration::from_millis(100)).await;
    assert_eq!(activity(&t.events), [Some("node".to_owned())]);
    let count = queries(&t);
    assert!((115..=125).contains(&count), "{count}");
    t.table
        .set(&[shell, (200, 9000, "node"), (201, 200, "esbuild")]);
    t.pty.process(0).emit("rebuilt\r\n");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(queries(&t), 1);
    tokio::time::sleep(Duration::from_secs(60)).await;
    t.table.set(&[shell]);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(activity(&t.events), [Some("node".to_owned()), None]);
    t.close(None, false).await;
}

/// A process query that answers after `duration`, unless the caller stops waiting first.
struct SlowSource {
    duration: Duration,
    table: Arc<Table>,
    /// When each query started and ended, and how long it was allowed.
    queries: Mutex<Vec<(tokio::time::Instant, tokio::time::Instant, Duration)>>,
}

impl InspectorSource for SlowSource {
    fn acquire(&self, timeout: Duration) -> BoxFuture<'_, Inspection> {
        Box::pin(async move {
            let start = tokio::time::Instant::now();
            let taken = self.duration.min(timeout);
            tokio::time::sleep(taken).await;
            lock(&self.queries).push((start, tokio::time::Instant::now(), timeout));
            let inspector = if self.duration <= timeout {
                Ok(Arc::new(TableAnswer(self.table.table())) as Arc<dyn Inspector>)
            } else {
                Err("timed out".to_owned())
            };
            Inspection {
                inspector,
                snapshot_succeeded: false,
                query_elapsed_ms: u64::try_from(taken.as_millis()).unwrap(),
            }
        })
    }
}

struct TableAnswer(ProcessTable);

impl Inspector for TableAnswer {
    fn inspect<'a>(
        &'a self,
        terminal_pid: u32,
        shell: Option<&'a str>,
    ) -> BoxFuture<'a, Result<InspectResult, String>> {
        let pid = u64::from(terminal_pid);
        let result = crate::terminal_process::derive_subprocess_inspect_result(
            &self.0, pid, shell, false, None,
        );
        Box::pin(async move { Ok(result) })
    }
}

fn slow(duration: Duration) -> (Fixture, Arc<SlowSource>) {
    let table = Arc::new(Table::default());
    table.set(&[(100, 9000, "node")]);
    let source = Arc::new(SlowSource {
        duration,
        table,
        queries: Mutex::default(),
    });
    let used = Arc::clone(&source);
    let t = build(|setup| {
        polling(setup);
        setup.options.processes = used;
    });
    (t, source)
}

#[tokio::test(start_paused = true)]
async fn reports_activity_from_a_slow_query_and_idles_as_long_before_the_next() {
    let (t, source) = slow(Duration::from_secs(5));
    t.open(t.input()).await;
    tokio::time::sleep(Duration::from_secs(40)).await;
    assert_eq!(activity(&t.events), [Some("node".to_owned())]);
    let queries = lock(&source.queries).clone();
    assert_eq!(queries[1].0 - queries[0].1, Duration::from_secs(20));
    t.close(None, false).await;
}

#[tokio::test(start_paused = true)]
async fn ends_a_hung_query_and_paces_the_retry() {
    let (t, source) = slow(Duration::from_secs(60 * 60 * 24));
    t.open(t.input()).await;
    tokio::time::sleep(Duration::from_secs(240)).await;
    let queries = lock(&source.queries).clone();
    assert_eq!(queries[0].2, Duration::from_secs(15));
    assert_eq!(queries[1].0 - queries[0].1, Duration::from_secs(60));
    t.close(None, false).await;
}

#[tokio::test(start_paused = true)]
async fn close_idle_bounds_its_query_so_the_thread_goes_on() {
    for (platform, budget) in [("linux", 1_000), ("win32", 1_500)] {
        let (_, source) = slow(Duration::from_secs(60 * 60 * 24));
        let used = Arc::clone(&source);
        let t = build(|setup| {
            setup.options.platform = platform.to_owned();
            setup.options.processes = used;
        });
        t.open(t.input()).await;
        let started = tokio::time::Instant::now();
        let ((), resized) = tokio::join!(
            t.host.close_idle("thread-1", None),
            t.host.resize("thread-1", "term-1", 80, 30, None),
        );
        resized.unwrap();
        assert_eq!(started.elapsed(), Duration::from_millis(budget));
        assert_eq!(lock(&t.pty.process(0).resizes).clone(), [(80, 30)]);
        assert_eq!(t.pty.killed(), [false]);
    }
}

/// Runs something while a terminal is being looked at.
struct Meddling(Mutex<Option<Meddle>>);

type Meddle = Box<dyn Fn(u32) + Send + Sync>;

struct MeddlingAnswer(Option<Meddle>);

impl Inspector for MeddlingAnswer {
    fn inspect<'a>(
        &'a self,
        terminal_pid: u32,
        _shell: Option<&'a str>,
    ) -> BoxFuture<'a, Result<InspectResult, String>> {
        if let Some(meddle) = &self.0 {
            meddle(terminal_pid);
        }
        let idle = InspectResult {
            has_running_subprocess: false,
            child_command: None,
            process_ids: Vec::new(),
        };
        Box::pin(async move { Ok(idle) })
    }
}

impl InspectorSource for Meddling {
    fn acquire(&self, _timeout: Duration) -> BoxFuture<'_, Inspection> {
        let meddle = lock(&self.0).take();
        Box::pin(async move {
            Inspection {
                inspector: Ok(Arc::new(MeddlingAnswer(meddle)) as Arc<dyn Inspector>),
                snapshot_succeeded: true,
                query_elapsed_ms: 0,
            }
        })
    }
}

#[tokio::test(start_paused = true)]
async fn close_idle_keeps_terminals_used_while_it_looks() {
    let meddling = Arc::new(Meddling(Mutex::default()));
    let used = Arc::clone(&meddling);
    let t = build(|setup| setup.options.processes = used);
    t.open(t.on("thread-1", "typed")).await;
    t.open(t.on("thread-1", "echoed")).await;
    let host = Arc::clone(&t.host);
    let echoed = t.pty.process(1);
    *lock(&meddling.0) = Some(Box::new(move |pid| {
        if pid == 9000 {
            host.write(&write_input("typed", "make build\r"), None)
                .unwrap();
        } else {
            echoed.emit("make build\r\n");
        }
    }));
    t.host.close_idle("thread-1", None).await;
    assert_eq!(t.pty.killed(), [false, false]);
}

#[tokio::test(start_paused = true)]
async fn caps_appended_history_keeping_partial_and_empty_lines() {
    let t = build(|setup| setup.options.history_line_limit = 3);
    let output = ["line1\n", "\n", "line3", "-continued\nline4"];
    assert_eq!(t.restored(&output).await, "\nline3-continued\nline4");
}

#[tokio::test(start_paused = true)]
async fn bounds_saved_history_without_cutting_live_output() {
    let t = build(|setup| setup.options.history_byte_limit = 10);
    let (_stream, events) = t.attach(t.attach_input(), None).await;
    let writes = ["a".repeat(32), "😀\rEND".to_owned()];
    for data in &writes {
        t.pty.process(0).emit(data);
    }
    t.close(None, false).await;
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        "aa😀\rEND"
    );
    let reopened = t.open(t.input()).await;
    let events = lock(&events);
    let live: Vec<&str> = (events.iter())
        .filter(|event| event["type"] == "output")
        .map(|event| event["data"].as_str().unwrap())
        .collect();
    assert_eq!(live, writes);
    let snapshot = events
        .iter()
        .rev()
        .find(|event| event["type"] == "snapshot")
        .unwrap();
    assert_eq!(snapshot["snapshot"]["history"], "aa😀\rEND");
    assert_eq!(snapshot["snapshot"]["sequence"], reopened["sequence"]);
}

#[tokio::test(start_paused = true)]
async fn clears_a_terminal_that_keeps_printing() {
    let t = fixture();
    t.open(t.input()).await;
    let process = t.pty.process(0);
    process.emit("before\n");
    t.host.clear("thread-1", "term-1").await.unwrap();
    process.emit("tick\n");
    assert!(types(&t.events).contains(&"cleared".to_owned()));
    t.close(None, false).await;
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        "tick\n"
    );
}

#[tokio::test(start_paused = true)]
async fn restores_a_tail_that_starts_inside_a_control_sequence() {
    for (saved, restored) in [
        ("\u{1b}]0;x\u{7}ABCD", "ABCD"),
        ("名\u{1b}]0;名\u{7}ABCD", "ABCD"),
        ("\u{1b}]0;x\u{7}\u{1b}[31mABCD", "ABCD"),
    ] {
        let t = build(|setup| setup.options.history_byte_limit = 8);
        std::fs::write(t.log_path("thread-1"), saved).unwrap();
        assert_eq!(history(&t.open(t.input()).await), restored);
        assert_eq!(
            std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
            restored
        );
    }
}

async fn saved(t: &Fixture) {
    t.host
        .persist
        .drain_key(crate::terminal_wire::session_key("thread-1", "term-1"))
        .await;
}

#[tokio::test(start_paused = true)]
async fn appends_small_updates_instead_of_rewriting() {
    const MAX: usize = 64 * 1024;
    let t = build(|setup| {
        setup.options.history_byte_limit = MAX;
        setup.options.history_line_limit = 5_000;
    });
    t.open(t.input()).await;
    let process = t.pty.process(0);
    process.emit(&"a".repeat(MAX));
    saved(&t).await;
    for _ in 0..16 {
        process.emit(&"b".repeat(1024));
        saved(&t).await;
    }
    let file = std::fs::read(t.log_path("thread-1")).unwrap();
    assert_eq!(file.len(), MAX + 16 * 1024);
    t.close(None, false).await;
    let expected = format!("{}{}", "a".repeat(MAX - 16 * 1024), "b".repeat(16 * 1024));
    assert_eq!(history(&t.open(t.input()).await), expected);
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        expected
    );
}

#[tokio::test(start_paused = true)]
async fn rewrites_history_after_an_append_failed() {
    let t = fixture();
    t.open(t.input()).await;
    let process = t.pty.process(0);
    let path = t.log_path("thread-1");
    process.emit("start:");
    saved(&t).await;
    // A folder in the file's place makes the append fail.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    process.emit("middle");
    saved(&t).await;
    std::fs::remove_dir(&path).unwrap();
    process.emit(":end");
    saved(&t).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "start:middle:end");
}

#[tokio::test(start_paused = true)]
async fn keeps_plain_unicode_and_controls_around_a_split_query() {
    let t = fixture();
    let before = "café\t界🙂\u{7}\u{9c}\u{85} â€\u{9d} Ð\u{90} \u{9e}\u{9f}\u{9b}6n";
    let after = "e\u{301}\r\n";
    let restored = t
        .restored(&[before, "\u{1b}[5", &format!("n{after}")])
        .await;
    assert_eq!(restored, format!("{before}{after}"));
}

#[tokio::test(start_paused = true)]
async fn strips_replayable_traffic_and_keeps_setters() {
    let t = fixture();
    let long = format!("\u{1b}[{}", "0".repeat(5000));
    let restored = t
        .restored(&[
            "prompt ",
            "\u{1b}[?2026$p\u{1b}[?2026;2$y\u{1b}[>q\u{1b}[?u\u{1b}[?31u",
            "\u{1b}[=c\u{1b}[=0c\u{1b}Z",
            "\u{1b}P$q m\u{1b}\\\u{1b}P1$r0m\u{1b}\\",
            "\u{1b}P+q544e\u{1b}\\\u{1b}P1+r544e=1b\u{1b}\\",
            "\u{1b}P$qm\u{7}hidden\u{1b}\\\u{1b}P+q544e\u{7}hidden\u{1b}\\",
            "\u{1b}[!p\u{1b}[\"p\u{1b}[4 q\u{1b}[u",
            "\u{1b}]11;rgb:44/55/66\u{7}\u{1b}]12;rgb:A/BC/def\u{1b}\\",
            "\u{1b}]11;rgb:ffff/ffff/ffff\u{7}\u{1b}]10;rgb:1/2/3\n;?\u{7}",
            "\u{1b}]4;1;red;2;?\u{7}\u{1b}]0;t\u{1b}]\n4;1;?;;2;?;3\u{18}\u{1b}]4;3;?",
            "\u{1b}]0;x\u{1b}\u{1b}[?2026$p",
            &long,
            "31mX",
            "done\n",
        ])
        .await;
    let expected = format!(
        "prompt \u{1b}[!p\u{1b}[\"p\u{1b}[4 q\u{1b}[u\u{1b}]11;rgb:44/55/66\u{7}\u{1b}]12;rgb:A/BC/def\u{1b}\\\u{1b}]4;1;red;2;?\u{7}\u{1b}]0;t\u{1b}\\\u{1b}]4;3;?\u{1b}]0;x\u{1b}{long}31mXdone\n"
    );
    assert!(restored.starts_with(&expected), "{restored:?}");
}

#[tokio::test(start_paused = true)]
async fn strips_a_query_with_an_embedded_control() {
    for (data, expected) in [
        ("A\u{1b}[0\0cB", "AB"),
        ("A\u{1b}[0\u{7f}cB", "AB"),
        ("A\u{1b}[?2026\0$pB", "AB"),
        ("AB\u{1b}[5\rnC", "AB\rC"),
        ("AB\u{1b}[5\u{10}nC", "ABC"),
        ("A\u{1b}[0écB", "AB"),
        ("A\u{1b}[嚠B", "A\u{fffd}B"),
        ("A\u{1b}[\u{90}\u{9b}6nB", "A\u{1b}P\u{9c}B"),
        ("A\u{1b}[5\u{1b}[6nB", "AB"),
        ("A\u{1b}[界nB", "A\u{1b}[界nB"),
    ] {
        let restored = fixture().restored(&[data]).await.replace('\0', "");
        let shown = restored.split("\u{1b}[?1049h").next().unwrap();
        assert_eq!(shown, expected, "{data:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn keeps_output_after_a_cancelled_sequence() {
    for sequence in [
        "\u{1b}]0;unfinished",
        "\u{1b}Punfinished",
        "\u{1b}^unfinished",
        "\u{1b}_unfinished",
        "\u{1b}[5",
    ] {
        let t = build(|setup| setup.options.history_line_limit = 10);
        let both = |cancel: &str| format!("{sequence}{cancel}next line\n");
        let output: Vec<String> = ["\u{18}", "\u{1a}", "\u{1b}[0m"]
            .iter()
            .flat_map(|cancel| {
                [
                    sequence.to_owned(),
                    (*cancel).to_owned(),
                    "next line\n".to_owned(),
                    both(cancel),
                ]
            })
            .collect();
        let output: Vec<&str> = output.iter().map(String::as_str).collect();
        let restored = t.restored(&output).await;
        assert_eq!(restored.matches("next line").count(), 6, "{sequence:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn handles_queries_split_across_chunks() {
    let output = [
        "before ",
        "\u{1b}[?2026$",
        "pafter ",
        "\u{1b}P$q ",
        "m\u{1b}",
        "\\after ",
        "\u{1b}[?3",
        "1uafter ",
        "\u{1b}P+q544e",
        "\u{1b}\\after\n",
    ];
    assert_eq!(
        fixture().restored(&output).await,
        "before after after after after\n"
    );
}

#[tokio::test(start_paused = true)]
async fn keeps_a_decoded_u009c_inside_a_stripped_osc_query_out_of_history() {
    let output = [
        "A\u{1b}]11;?\u{9c}HIDDEN\u{1b}\\B\n",
        "C\u{1b}P$qm\u{9c}SHOWN\u{1b}\\D\n",
    ];
    let restored = fixture().restored(&output).await;
    assert!(
        restored.starts_with("AB\nCSHOWN\u{1b}\\D\n"),
        "{restored:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_starts_inside_the_unfinished_sequence() {
    let t = fixture();
    t.open(t.input()).await;
    let process = t.pty.process(0);
    let after = async |data: &str| {
        process.emit(data);
        history(&t.open(t.input()).await)
    };
    assert_eq!(after("A\u{1b}]0;ti").await, "A\u{1b}]0;ti");
    // A long string would push history out of the client's budget, so its payload is left out.
    assert_eq!(after(&"x".repeat(4_096)).await, "A\u{1b}]");
    let long = "x".repeat(crate::terminal_sequence::DEFAULT_MAX_TERMINAL_BUFFER_BYTES);
    assert_eq!(after(&long).await, "A\u{1b}\\\u{1b}]");
    assert_eq!(after("\u{7}B").await, "A\u{1b}\\B");
    // Saved history has no live output to finish the sequence.
    process.emit("\u{1b}]0;open");
    t.close(None, false).await;
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        "A\u{1b}\\B"
    );
}

#[tokio::test(start_paused = true)]
async fn keeps_large_chunked_strings_across_reopen() {
    let t = fixture();
    t.open(t.input()).await;
    let process = t.pty.process(0);
    let sequences = [
        (format!("\u{1b}]52;c;{}\u{1b}", "YWJj".repeat(16_384)), "\\"),
        (format!("\u{1b}Pq{}", "?".repeat(65_536)), "\u{1b}\\"),
    ];
    let stripped = "\u{1b}]11;?\u{7}\u{1b}P$q m\u{1b}\\";
    let preserved = "\u{1b}[31m\u{1b}]52;c;YWJj\u{7}";
    let mut expected = String::new();
    for (prefix, terminator) in &sequences {
        expected = format!("{expected}{prefix}{terminator}{preserved}");
        let mut rest = prefix.as_str();
        while !rest.is_empty() {
            let (chunk, tail) = rest.split_at(rest.len().min(4_096));
            process.emit(chunk);
            rest = tail;
        }
        process.emit(&format!("{terminator}{stripped}{preserved}"));
    }
    process.emit("done\n");
    expected.push_str("done\n");
    t.close(None, false).await;
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        expected
    );
    assert!(history(&t.open(t.input()).await).starts_with(&expected));
}

#[tokio::test(start_paused = true)]
async fn keeps_split_escapes_with_intermediate_bytes() {
    let restored = fixture()
        .restored(&["before ", "\u{1b}(", "Bafter\n"])
        .await;
    assert!(
        restored.starts_with("before \u{1b}(Bafter\n"),
        "{restored:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn saves_history_of_a_thread_id_too_long_for_a_file_name() {
    let subagent = "thread:provider:claudeAgent:native-thread:provider-thread%3Aprovider%3AclaudeAgent%3Anative-thread%3Apending%253Arun%253Athread%253A9175fb53-52d7-4d4d-9be7-25a76cf84b91%253Aordinal%253A7%3Aad899ae84c7a131b0";
    for thread in [subagent.to_owned(), "x".repeat(300)] {
        let t = fixture();
        let long = "t".repeat(128);
        t.open(t.on(&thread, "term-1")).await;
        t.open(t.on(&thread, &long)).await;
        t.pty.process(0).emit("default\n");
        t.pty.process(1).emit("long\n");
        t.host.close(&thread, None, false).await.unwrap();
        assert_eq!(history(&t.open(t.on(&thread, "term-1")).await), "default\n");
        assert_eq!(history(&t.open(t.on(&thread, &long)).await), "long\n");
        t.host.close(&thread, None, true).await.unwrap();
        assert_eq!(t.log_names(), Vec::<String>::new());
    }
}

#[tokio::test(start_paused = true)]
async fn never_reads_another_threads_file_through_a_legacy_name() {
    for prefix in ["terminal_", "Terminal_"] {
        let t = fixture();
        let thread = format!("{prefix}{}", base64url(b"a"));
        let other = t.logs.join(format!("{thread}.log"));
        std::fs::write(&other, "thread a\n").unwrap();
        assert_eq!(history(&t.open(t.on(&thread, "term-1")).await), "");
        t.host.close(&thread, Some("term-1"), true).await.unwrap();
        t.host.close(&thread, None, true).await.unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "thread a\n");
    }
}

#[tokio::test(start_paused = true)]
async fn reads_and_deletes_history_at_an_encoded_path_that_fit() {
    let t = fixture();
    let thread = "x".repeat(48);
    let path = t.log_path(&thread);
    std::fs::write(&path, "before upgrade\n").unwrap();
    assert_eq!(
        history(&t.open(t.on(&thread, "term-1")).await),
        "before upgrade\n"
    );
    t.open(t.on(&thread, &"t".repeat(128))).await;
    t.host.close(&thread, None, true).await.unwrap();
    assert!(!path.exists());
    assert_eq!(t.log_names(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn history_file_names_stay_within_143_bytes() {
    let delegated = "thread:delegated-task:command%3Amcp%3A00000000-0000-4000-8000-000000000000%3Adelegate-task%3Aexample-r4-workspace-prepare-engine3";
    for (thread, terminal) in [
        (delegated.to_owned(), "setup-setup-worktree-2".to_owned()),
        ("t".repeat(400), "term-1".to_owned()),
        ("项目😀".repeat(60), "setup".to_owned()),
        ("short".to_owned(), "t".repeat(128)),
        ("t".repeat(48), "s".repeat(48)),
        ("t".repeat(49), "s".repeat(48)),
    ] {
        let t = fixture();
        t.open(t.on(&thread, &terminal)).await;
        t.pty.process(0).emit("setup output\n");
        t.host.close(&thread, Some(&terminal), false).await.unwrap();
        let names = t.log_names();
        assert_eq!(names.len(), 1);
        assert!(names[0].len() <= 143);
        assert_eq!(
            history(&t.open(t.on(&thread, &terminal)).await),
            "setup output\n"
        );
        let other = format!("{thread}-other");
        assert_eq!(history(&t.open(t.on(&other, &terminal)).await), "");
        t.pty.process(2).emit("other output\n");
        t.host.close(&other, Some(&terminal), false).await.unwrap();
        assert_eq!(t.log_names().len(), 2);
        t.host.close(&thread, Some(&terminal), true).await.unwrap();
        assert_eq!(t.log_names().len(), 1);
        t.host.close(&other, None, true).await.unwrap();
        assert_eq!(t.log_names(), Vec::<String>::new());
    }
}

fn encoded_name(thread: &str, terminal: &str) -> String {
    let terminal = if terminal == "term-1" {
        String::new()
    } else {
        format!("_{}", base64url(terminal.as_bytes()))
    };
    format!("terminal_{}{terminal}.log", base64url(thread.as_bytes()))
}

#[tokio::test(start_paused = true)]
async fn migrates_history_saved_under_a_name_too_long() {
    let thread = "m".repeat(100);
    for (encoded, terminal) in [
        (true, "term-1"),
        (true, "setup-setup-worktree-2"),
        (false, "term-1"),
    ] {
        let t = fixture();
        let old = if encoded {
            encoded_name(&thread, terminal)
        } else {
            format!("{thread}.log")
        };
        let old = t.logs.join(old);
        std::fs::write(&old, "old output\n").unwrap();
        assert_eq!(
            history(&t.open(t.on(&thread, terminal)).await),
            "old output\n"
        );
        let names = t.log_names();
        assert_eq!(names.len(), 1);
        assert!(names[0].len() <= 143);
        assert!(!old.exists());
        assert_eq!(
            std::fs::read_to_string(t.logs.join(&names[0])).unwrap(),
            "old output\n"
        );
        t.host.close(&thread, Some(terminal), true).await.unwrap();
        assert_eq!(t.log_names(), Vec::<String>::new());
    }
}

#[tokio::test(start_paused = true)]
async fn deletes_compact_and_older_encoded_history() {
    let thread = "d".repeat(100);
    let terminal = "setup-setup-worktree-2";
    for whole_thread in [false, true] {
        let t = fixture();
        t.open(t.on(&thread, terminal)).await;
        t.host.close(&thread, Some(terminal), false).await.unwrap();
        std::fs::write(t.logs.join(encoded_name(&thread, terminal)), "stale copy\n").unwrap();
        std::fs::write(t.logs.join("unrelated.log"), "keep\n").unwrap();
        let only = (!whole_thread).then_some(terminal);
        t.host.close(&thread, only, true).await.unwrap();
        assert_eq!(t.log_names(), ["unrelated.log"]);
    }
}

#[tokio::test(start_paused = true)]
async fn prefers_the_bounded_name_over_a_stale_encoded_copy() {
    let t = fixture();
    let thread = "p".repeat(100);
    t.open(t.on(&thread, "term-1")).await;
    t.pty.process(0).emit("current\n");
    t.host.close(&thread, None, false).await.unwrap();
    std::fs::write(t.log_path(&thread), "stale\n").unwrap();
    assert_eq!(history(&t.open(t.on(&thread, "term-1")).await), "current\n");
    t.host.close(&thread, Some("term-1"), true).await.unwrap();
    assert_eq!(t.log_names(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn migrates_a_legacy_file_name_on_open() {
    let t = fixture();
    let legacy = t.logs.join("thread-1.log");
    std::fs::write(&legacy, "legacy-line\n").unwrap();
    assert_eq!(history(&t.open(t.input()).await), "legacy-line\n");
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        "legacy-line\n"
    );
    assert!(!legacy.exists());
}

#[tokio::test(start_paused = true)]
async fn a_startup_failure_stays_in_every_later_snapshot() {
    let t = fixture();
    t.pty.fail("forkpty(3) failed.");
    let (creating, first) = t.attach(t.attach_input(), None).await;
    drop(creating);
    let mut again = t.attach_input();
    again.resume = true;
    let (_resumed, second) = t.attach(again, None).await;
    let (listener, third) = recorder();
    let _observed = t
        .host
        .observe("thread-1", "term-1", listener)
        .await
        .unwrap();
    for events in [first, second, third] {
        let snapshot = lock(&events)[0]["snapshot"].clone();
        assert_eq!(snapshot["status"], "error");
        assert!(
            snapshot["error"]
                .as_str()
                .unwrap()
                .contains("Failed to spawn PTY process")
        );
    }
    let restarted = t.open(t.input()).await;
    assert_eq!(restarted["status"], "running");
    assert!(restarted.get("error").is_none());
}

fn shells(t: &Fixture) -> Vec<String> {
    t.pty
        .spawns()
        .into_iter()
        .map(|spawn| spawn.shell)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn tries_the_next_shell_when_the_preferred_one_is_missing() {
    let t = build(|setup| {
        setup.options.shell = Some("/definitely/missing-shell -l".to_owned());
    });
    t.pty.fail("posix_spawnp failed.");
    assert_eq!(t.open(t.input()).await["status"], "running");
    assert_eq!(shells(&t)[0], "/definitely/missing-shell");
    assert_ne!(shells(&t)[1], "/definitely/missing-shell");
    // What a setup script reads to choose its syntax.
    assert_eq!(
        t.host.shell("thread-1", "term-1").unwrap(),
        "/bin/zsh -o nopromptsp"
    );
}

#[tokio::test(start_paused = true)]
async fn keeps_quoted_and_missing_shell_paths_with_spaces() {
    for (shell, expected) in [
        (
            "/Users/Jane Doe/.local/bin/fish",
            "/Users/Jane Doe/.local/bin/fish",
        ),
        ("\"/opt/my -shell/fish\" -l", "/opt/my -shell/fish"),
    ] {
        let t = build(|setup| {
            setup.platform("darwin");
            setup.env(&[("SHELL", shell)]);
        });
        t.open(t.input()).await;
        assert_eq!(shells(&t), [expected]);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn starts_an_existing_shell_whose_path_has_spaces_before_a_dash() {
    let shell = tempfile::tempdir().unwrap();
    let bin = shell.path().join("Jane -Doe Smith");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("fish"), "").unwrap();
    let fish = bin.join("fish").to_string_lossy().into_owned();
    let value = format!("{fish} -l");
    let t = build(|setup| {
        setup.platform("darwin");
        setup.env(&[("SHELL", &value)]);
    });
    t.open(t.input()).await;
    assert_eq!(shells(&t), [fish]);
}

#[tokio::test(start_paused = true)]
async fn prefers_the_configured_terminal_shell() {
    for (platform, shell) in [
        ("win32", r"C:\Program Files\Git\bin\bash.exe"),
        ("linux", "/opt/custom shell/bin/bash"),
    ] {
        let configured = format!(" {shell} ");
        let t = build(|setup| {
            setup.platform(platform);
            setup.env(&[
                ("ORTRES_TERMINAL_SHELL", &configured),
                ("SHELL", "/bin/zsh"),
            ]);
        });
        t.open(t.input()).await;
        assert_eq!(shells(&t)[0], shell);
    }
}

#[tokio::test(start_paused = true)]
async fn a_script_terminal_can_keep_the_default_shell() {
    let git_bash = r"C:\Program Files\Git\bin\bash.exe";
    let t = build(|setup| {
        setup.platform("win32");
        setup.env(&[("ORTRES_TERMINAL_SHELL", git_bash)]);
    });
    let mut script = t.input();
    script.env = Some(owned(&[("ORTRES_TERMINAL_SHELL", "")]));
    t.open(script).await;
    t.open(t.on("thread-1", "interactive")).await;
    assert_eq!(shells(&t), ["pwsh.exe", git_bash]);
}

const POWERSHELL_ARGS: [&str; 4] = [
    "-NoLogo",
    "-NoExit",
    "-Command",
    "[Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new()",
];

#[tokio::test(start_paused = true)]
async fn falls_back_to_the_built_in_powershell_by_absolute_path() {
    let t = build(|setup| {
        setup.platform("win32");
        setup.env(&[
            ("ORTRES_TERMINAL_SHELL", "C:\\missing\\custom-shell.exe"),
            ("ComSpec", "C:\\Windows\\System32\\cmd.exe"),
            ("PATH", "C:\\Windows\\System32"),
            ("SystemRoot", "C:\\Windows"),
        ]);
    });
    t.pty.fail("spawn custom-shell.exe ENOENT");
    t.pty.fail("spawn pwsh.exe ENOENT");
    t.open(t.input()).await;
    assert_eq!(
        shells(&t),
        [
            "C:\\missing\\custom-shell.exe",
            "pwsh.exe",
            "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        ]
    );
    assert_eq!(t.pty.spawns()[1].args, POWERSHELL_ARGS);
    assert_eq!(t.pty.spawns()[2].args, POWERSHELL_ARGS);
}

#[tokio::test(start_paused = true)]
async fn bash_is_a_login_shell_on_macos_and_windows() {
    for (platform, shell, args) in [
        ("darwin", "/bin/bash", &["-l"][..]),
        ("darwin", "/opt/homebrew/bin/bash", &["-l"]),
        ("linux", "/bin/bash", &[]),
        (
            "win32",
            "C:\\Program Files\\Git\\bin\\bash.exe",
            &["--login", "-i"],
        ),
        ("darwin", "/bin/zsh", &["-o", "nopromptsp"]),
        ("linux", "/bin/zsh", &["-o", "nopromptsp"]),
        ("win32", "pwsh.exe", &POWERSHELL_ARGS),
    ] {
        let t = build(|setup| {
            setup.platform(platform);
            setup.options.shell = Some(shell.to_owned());
        });
        t.open(t.input()).await;
        assert_eq!(t.pty.spawns()[0].args, args, "{platform} {shell}");
    }
}

#[tokio::test(start_paused = true)]
async fn managed_programs_join_the_windows_path_under_its_own_name() {
    let t = build(|setup| {
        setup.platform("win32");
        setup.options.architecture = "x64".to_owned();
        let cache = setup.root.join("cache");
        let tools = cache.join("tools");
        let bin = tools
            .join("example-agent")
            .join("1.2.3")
            .join("windows-x86_64")
            .join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(cache.join("acp-registry")).unwrap();
        let registry = json!({ "version": "1.0.0", "agents": [{
            "id": "example-agent", "name": "Example Agent", "version": "1.2.3",
            "description": "ACP Registry test agent",
            "distribution": { "binary": { "windows-x86_64": {
                "archive": "https://registry.test/example-agent.zip",
                "cmd": "bin/example-agent.exe",
            } } },
        }] });
        let path = cache.join("acp-registry").join("registry.json");
        std::fs::write(path, registry.to_string()).unwrap();
        setup.options.managed_binaries = Some((
            cache.to_string_lossy().into_owned(),
            tools.to_string_lossy().into_owned(),
        ));
        setup.env(&[("Path", "C:\\Windows\\System32")]);
    });
    t.open(t.input()).await;
    let env = t.pty.env(0);
    assert!(!env.contains_key("PATH"));
    let path = &env["Path"];
    assert!(path.starts_with("C:\\Windows\\System32;"), "{path}");
    assert!(
        path.contains("windows-x86_64") && path.ends_with("bin"),
        "{path}"
    );
}

#[tokio::test(start_paused = true)]
async fn turns_off_fish_queries_unless_the_user_chose_them() {
    for (platform, env, runtime, name, expected) in [
        ("linux", "", "", "fish_features", "no-query-term"),
        (
            "linux",
            "qmark-noglob",
            "",
            "fish_features",
            "qmark-noglob,no-query-term",
        ),
        (
            "linux",
            "query-term",
            "qmark-noglob",
            "fish_features",
            "qmark-noglob,no-query-term",
        ),
        (
            "win32",
            "qmark-noglob",
            "",
            "FISH_FEATURES",
            "qmark-noglob,no-query-term",
        ),
    ] {
        let t = build(|setup| {
            setup.platform(platform);
            if !env.is_empty() {
                setup.env(&[(name, env)]);
            }
        });
        let mut input = t.input();
        input.env = (!runtime.is_empty()).then(|| owned(&[("fish_features", runtime)]));
        t.open(input).await;
        assert_eq!(t.pty.env(0)[name], expected, "{platform} {env} {runtime}");
    }
}

#[tokio::test(start_paused = true)]
async fn names_itself_and_drops_the_apps_own_variables() {
    let t = build(|setup| {
        setup.env(&[
            ("PORT", "5173"),
            ("ORTRES_PORT", "3773"),
            ("ORTRES_THREAD_ID", "server-thread"),
            ("VITE_DEV_SERVER_URL", "http://localhost:5173"),
            ("TEST_TERMINAL_KEEP", "keep-me"),
            ("TMUX", "/tmp/tmux-1000/default,1234,0"),
            ("TMUX_PANE", "%3"),
            ("ZELLIJ_SESSION_NAME", "work"),
            ("ZELLIJ_CONFIG_DIR", "/home/user/.config/zellij"),
        ]);
    });
    t.open(t.input()).await;
    let mut explicit = t.on("thread-1", "explicit");
    explicit.env = Some(owned(&[
        ("TMUX_PANE", "%9"),
        ("ORTRES_THREAD_ID", "client-thread"),
    ]));
    t.open(explicit).await;
    let env = t.pty.env(0);
    for name in [
        "PORT",
        "ORTRES_PORT",
        "VITE_DEV_SERVER_URL",
        "TMUX",
        "TMUX_PANE",
        "ZELLIJ_SESSION_NAME",
    ] {
        assert!(!env.contains_key(name), "{name}");
    }
    assert_eq!(env["ORTRES_THREAD_ID"], "thread-1");
    assert_eq!(env["TEST_TERMINAL_KEEP"], "keep-me");
    assert_eq!(env["ZELLIJ_CONFIG_DIR"], "/home/user/.config/zellij");
    assert_eq!(env["TERM_PROGRAM"], "t3code");
    assert!(!env["TERM_PROGRAM_VERSION"].is_empty());
    assert_eq!(t.pty.env(1)["ORTRES_THREAD_ID"], "thread-1");
    assert_eq!(t.pty.env(1)["TMUX_PANE"], "%9");
}

#[tokio::test(start_paused = true)]
async fn strips_the_app_image_environment() {
    let app = "/tmp/.mount_T3Codeabc123";
    let t = build(|setup| {
        setup.env(&[
            ("APPIMAGE", "/home/user/T3-Code.AppImage"),
            ("APPDIR", app),
            ("ARGV0", "/home/user/T3-Code.AppImage"),
            ("OWD", "/home/user/project"),
            (
                "PATH",
                &format!("{app}/usr/bin:{app}:/usr/local/bin:/usr/bin:/bin"),
            ),
            (
                "LD_LIBRARY_PATH",
                &format!("{app}/usr/lib:/home/user/.local/lib"),
            ),
            (
                "GSETTINGS_SCHEMA_DIR",
                &format!("{app}/usr/share/glib-2.0/schemas"),
            ),
        ]);
    });
    t.open(t.input()).await;
    let env = t.pty.env(0);
    for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "GSETTINGS_SCHEMA_DIR"] {
        assert!(!env.contains_key(name), "{name}");
    }
    assert_eq!(env["PATH"], "/usr/local/bin:/usr/bin:/bin");
    assert_eq!(env["LD_LIBRARY_PATH"], "/home/user/.local/lib");
}

fn with_provider(mut input: OpenInput) -> OpenInput {
    input.provider_instance_id = Some("codex_work".to_owned());
    input
}

fn provide(t: &Fixture, resolve: ProviderEnv) {
    *lock(&t.launch.provider) = Some(resolve);
}

#[tokio::test(start_paused = true)]
async fn resolves_the_provider_environment_before_spawning() {
    let t = build(|setup| setup.env(&[("ORTRES_SECRET", "server-only")]));
    provide(
        &t,
        Box::new(|id, env| {
            let mut env = env.to_vec();
            env.extend(owned(&[
                ("PROVIDER_ID", id),
                ("CODEX_HOME", "/accounts/codex-work"),
            ]));
            Ok(env)
        }),
    );
    let mut input = with_provider(t.input());
    input.env = Some(owned(&[("CLIENT_FLAG", "1")]));
    let snapshot = t.open(input).await;
    let env = t.pty.env(0);
    assert_eq!(env["PROVIDER_ID"], "codex_work");
    assert_eq!(env["CODEX_HOME"], "/accounts/codex-work");
    assert_eq!(env["CLIENT_FLAG"], "1");
    assert!(!env.contains_key("ORTRES_SECRET"));
    assert!(snapshot.get("env").is_none() && snapshot.get("providerInstanceId").is_none());
}

#[tokio::test(start_paused = true)]
async fn expands_a_provider_home_named_in_any_case_on_windows() {
    let t = build(|setup| {
        setup.platform("win32");
        setup.env(&[("GROK_HOME", "C:\\inherited-grok")]);
    });
    let mut input = t.input();
    input.env = Some(owned(&[("grok_home", "~/.grok-work")]));
    t.open(input).await;
    let home = &t.pty.env(0)["GROK_HOME"];
    // Joined with the separator of the machine that runs the test.
    assert_eq!(home.replace('\\', "/"), "/home/test/.grok-work");
}

fn missing_instance() -> ProviderEnv {
    Box::new(|id, _| {
        Err(TerminalError::ProviderInstanceNotFound {
            provider_instance_id: id.to_owned(),
        })
    })
}

#[tokio::test(start_paused = true)]
async fn fails_closed_when_the_provider_instance_is_missing() {
    let t = fixture();
    provide(&t, missing_instance());
    let error = t.host.open(with_provider(t.input())).await.unwrap_err();
    assert_eq!(
        error,
        TerminalError::ProviderInstanceNotFound {
            provider_instance_id: "codex_work".to_owned()
        }
    );
    assert_eq!(t.pty.spawns().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn restarts_when_the_provider_environment_changed() {
    let t = fixture();
    let secret = |value: &'static str| -> ProviderEnv {
        Box::new(move |_, _| Ok(owned(&[("PROVIDER_SECRET", value)])))
    };
    provide(&t, secret("first-secret"));
    t.open(with_provider(t.input())).await;
    provide(&t, secret("second-secret"));
    t.open(with_provider(t.input())).await;
    settle().await;
    assert!(t.pty.process(0).killed());
    assert_eq!(t.pty.env(1)["PROVIDER_SECRET"], "second-secret");
}

#[tokio::test(start_paused = true)]
async fn attaches_to_a_running_terminal_without_resolving_the_provider() {
    let t = fixture();
    t.open(with_provider(t.input())).await;
    provide(&t, missing_instance());
    let mut input = attach_of(with_provider(t.input()));
    input.restart_if_not_running = true;
    let (_stream, events) = t.attach(input, None).await;
    assert_eq!(types(&events), ["snapshot"]);
    assert_eq!(t.pty.killed(), [false]);
    assert_eq!(t.pty.spawns().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn shutdown_ends_a_closed_terminal_that_ignores_the_request() {
    let t = build(|setup| setup.options.kill_grace = Duration::from_secs(1));
    t.open(t.input()).await;
    t.open(t.on("thread-2", "term-1")).await;
    t.pty.process(1).emit("unsaved\n");
    t.close(None, false).await;
    t.host.shutdown().await;
    let all = [PtySignal::Hangup, PtySignal::Terminate, PtySignal::Kill];
    assert_eq!(*lock(&t.pty.process(0).signals), all);
    assert_eq!(*lock(&t.pty.process(1).signals), all);
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-2")).unwrap(),
        "unsaved\n"
    );
    let error = t.host.open(t.input()).await.unwrap_err();
    assert!(matches!(error, TerminalError::Unavailable(_)), "{error:?}");
    assert_eq!(t.pty.spawns().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn metadata_follows_the_terminals() {
    let t = fixture();
    t.open(t.on("existing-thread", "term-1")).await;
    let (listener, seen) = recorder();
    let subscription = t.host.subscribe_metadata(listener);
    t.open(t.input()).await;
    t.pty.process(1).emit("noise\n");
    t.close(None, false).await;
    assert_eq!(types(&seen), ["snapshot", "upsert", "remove"]);
    assert_eq!(
        lock(&seen)[0]["terminals"][0]["threadId"],
        "existing-thread"
    );
    drop(subscription);
    t.open(t.input()).await;
    assert_eq!(lock(&seen).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn evicted_terminals_publish_closed_and_leave_metadata() {
    let t = build(|setup| setup.options.max_inactive_sessions = 1);
    t.open(t.on("first", "term-1")).await;
    let (listener, seen) = recorder();
    let subscription = t.host.subscribe_metadata(listener);
    t.open(t.on("second", "term-1")).await;
    t.pty.process(0).exit(0);
    t.pty.process(1).exit(0);
    assert!(lock(&seen).iter().any(|event| {
        event["type"] == "remove" && event["threadId"] == "first" && event["terminalId"] == "term-1"
    }));
    let closed = lock(&t.events)
        .iter()
        .rev()
        .find(|event| event["type"] == "closed" && event["threadId"] == "first")
        .cloned()
        .expect("a closed event for the evicted terminal");
    assert!(closed["sequence"].as_u64().is_some());

    let (fresh_listener, fresh) = recorder();
    let fresh_subscription = t.host.subscribe_metadata(fresh_listener);
    let snapshot = lock(&fresh)
        .iter()
        .find(|event| event["type"] == "snapshot")
        .cloned()
        .expect("a snapshot");
    let listed: Vec<String> = snapshot["terminals"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|terminal| terminal["threadId"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(listed, ["second"]);
    drop(subscription);
    drop(fresh_subscription);
}

#[tokio::test(start_paused = true)]
async fn finishes_the_shell_startup_when_its_attach_is_cancelled() {
    let t = fixture();
    let (release, gate) = oneshot::channel();
    *lock(&t.launch.gate) = Some(gate);
    let (listener, _) = recorder();
    let host = Arc::clone(&t.host);
    let input = t.attach_input();
    let attaching = tokio::spawn(async move { host.attach(input, None, listener).await.map(drop) });
    t.launch.waiting.notified().await;
    attaching.abort();
    assert!(attaching.await.unwrap_err().is_cancelled());
    release.send(()).unwrap();
    let (_stream, events) = t.attach(t.attach_input(), None).await;
    assert_eq!(lock(&events)[0]["snapshot"]["status"], "running");
    assert_eq!(lock(&events)[0]["snapshot"]["pid"], 9000);
    assert_eq!(t.pty.spawns().len(), 1);
}

fn not_there(terminal_id: &str) -> TerminalError {
    TerminalError::SessionLookup {
        thread_id: "thread-1".to_owned(),
        terminal_id: terminal_id.to_owned(),
    }
}

/// A launch that waits for a workspace nobody gives back while the sender lives.
async fn waiting_launch(
    t: &Fixture,
) -> (
    oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<Value, TerminalError>>,
) {
    let (release, gate) = oneshot::channel();
    *lock(&t.launch.gate) = Some(gate);
    let (host, input) = (Arc::clone(&t.host), t.input());
    let opening = tokio::spawn(async move { host.open(input).await });
    t.launch.waiting.notified().await;
    (release, opening)
}

#[tokio::test(start_paused = true)]
async fn closing_a_terminal_or_its_thread_ends_the_wait_for_the_workspace() {
    for terminal_id in [Some("term-1"), None] {
        let t = fixture();
        let (_busy, opening) = waiting_launch(&t).await;
        t.close(terminal_id, true).await;
        assert_eq!(opening.await.unwrap(), Err(not_there("term-1")));
        assert_eq!(t.pty.spawns().len(), 0);
        // The close is over: a launch after it starts as ever.
        t.open(t.input()).await;
        assert_eq!(t.pty.spawns().len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn stopping_the_server_ends_the_wait_for_the_workspace() {
    let t = fixture();
    let (_busy, opening) = waiting_launch(&t).await;
    t.host.shutdown().await;
    let stopping = TerminalError::Unavailable("The server is stopping.".to_owned());
    assert_eq!(opening.await.unwrap(), Err(stopping));
    assert_eq!(t.pty.spawns().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn other_closes_leave_a_waiting_launch_alone() {
    let t = fixture();
    let (release, opening) = waiting_launch(&t).await;
    t.host.close("thread-2", None, false).await.unwrap();
    let host = Arc::clone(&t.host);
    let closing = tokio::spawn(async move { host.close("thread-1", Some("term-2"), false).await });
    settle().await;
    assert!(!opening.is_finished());
    release.send(()).unwrap();
    assert_eq!(opening.await.unwrap().unwrap()["status"], "running");
    closing.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_restored_folder_opens_before_the_next_launch_of_the_thread() {
    let t = fixture();
    let folder = t.dir.path().join("worktree");
    let cwd = folder.to_string_lossy().into_owned();
    let input = |terminal_id: &str| OpenInput {
        cwd: cwd.clone(),
        restorable: true,
        ..t.on("thread-1", terminal_id)
    };
    let (restored, waiting) = oneshot::channel();
    *lock(&t.launch.restored) = Some(waiting);
    let open = |input: OpenInput| {
        let host = Arc::clone(&t.host);
        tokio::spawn(async move { host.open(input).await })
    };
    let first = open(input("term-1"));
    t.launch.waiting.notified().await;
    let second = open(input("term-2"));
    settle().await;
    assert_eq!(t.pty.spawns().len(), 0);
    std::fs::create_dir(&folder).unwrap();
    restored.send(true).unwrap();
    assert_eq!(first.await.unwrap().unwrap()["pid"], 9000);
    assert_eq!(second.await.unwrap().unwrap()["pid"], 9001);
    assert_eq!(*lock(&t.launch.restores), std::slice::from_ref(&cwd));
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_is_not_restored_stays_missing() {
    let t = fixture();
    let cwd = t.dir.path().join("gone").to_string_lossy().into_owned();
    let missing = Err(TerminalError::CwdNotFound { cwd: cwd.clone() });
    for (restorable, asked) in [(false, 0), (true, 1)] {
        let mut input = attach_of(OpenInput {
            cwd: cwd.clone(),
            ..t.input()
        });
        input.restorable = restorable;
        let (listener, _) = recorder();
        let attached = t.host.attach(input, None, listener).await.map(drop);
        assert_eq!(attached, missing);
        assert_eq!(lock(&t.launch.restores).len(), asked);
    }
}

#[tokio::test(start_paused = true)]
async fn a_terminal_closed_during_the_restore_does_not_start() {
    let t = fixture();
    let folder = t.dir.path().join("worktree");
    let input = OpenInput {
        cwd: folder.to_string_lossy().into_owned(),
        restorable: true,
        ..t.input()
    };
    let (_restored, waiting) = oneshot::channel();
    *lock(&t.launch.restored) = Some(waiting);
    let host = Arc::clone(&t.host);
    let opening = tokio::spawn(async move { host.open(input).await });
    t.launch.waiting.notified().await;
    t.close(Some("term-1"), false).await;
    std::fs::create_dir(&folder).unwrap();
    assert_eq!(opening.await.unwrap(), Err(not_there("term-1")));
    settle().await;
    assert_eq!(t.pty.spawns().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_resync_follows_close_and_reopen() {
    let t = fixture();
    t.open(t.input()).await;
    t.pty.process(0).emit("last\n");
    let (listener, resynced) = recorder();
    let _stream = t.host.resync("thread-1", "term-1", listener).await.unwrap();
    assert_eq!(lock(&resynced)[0]["snapshot"]["history"], "last\n");
    t.close(None, false).await;
    let (listener, closed) = recorder();
    let _closed = t.host.resync("thread-1", "term-1", listener).await.unwrap();
    assert_eq!(types(&closed), ["closed"]);
    t.open(t.input()).await;
    assert_eq!(types(&closed), ["closed", "snapshot"]);
}

#[tokio::test(start_paused = true)]
async fn a_retained_viewer_keeps_its_size_between_streams() {
    let t = fixture();
    let (_wide, _) = t
        .attach(attach_of(sized(t.input(), 130, 15)), Some("wide"))
        .await;
    let (stream, _) = t
        .attach(attach_of(sized(t.input(), 54, 15)), Some("narrow"))
        .await;
    let kept = t.host.retain_viewer("thread-1", "term-1", "narrow");
    drop(stream);
    settle().await;
    let process = t.pty.process(0);
    t.host
        .resize("thread-1", "term-1", 50, 12, Some("narrow"))
        .await
        .unwrap();
    assert_eq!(process.last_grid(), Some((50, 12)));
    drop(kept);
    settle().await;
    assert_eq!(process.last_grid(), Some((130, 15)));
}

#[tokio::test(start_paused = true)]
async fn observing_changes_nothing() {
    let t = fixture();
    let mut input = t.input();
    input.env = Some(owned(&[("OBSERVER_TEST", "original")]));
    let opened = t.open(input).await;
    let process = t.pty.process(0);
    process.emit("existing history\n");
    let (listener, observed) = recorder();
    let _stream = t
        .host
        .observe("thread-1", "term-1", listener)
        .await
        .unwrap();
    process.emit("live output\n");
    assert_eq!(types(&observed), ["snapshot", "output"]);
    let snapshot = lock(&observed)[0]["snapshot"].clone();
    for field in ["cwd", "worktreePath", "pid"] {
        assert_eq!(snapshot[field], opened[field], "{field}");
    }
    assert_eq!(snapshot["history"], "existing history\n");
    assert_eq!(lock(&observed)[1]["data"], "live output\n");
    assert!(lock(&process.resizes).is_empty() && process.written().is_empty());
    assert!(!process.killed());
}

#[tokio::test(start_paused = true)]
async fn observes_exited_terminals_and_rejects_missing_ones() {
    let t = fixture();
    let (listener, missing) = recorder();
    let error = t
        .host
        .observe("thread-1", "term-1", listener)
        .await
        .map(drop)
        .unwrap_err();
    assert!(matches!(error, TerminalError::SessionLookup { .. }));
    assert!(lock(&missing).is_empty());
    assert_eq!(t.pty.spawns().len(), 0);
    t.open(t.input()).await;
    t.pty.process(0).exit(7);
    let (listener, events) = recorder();
    drop(
        t.host
            .observe("thread-1", "term-1", listener)
            .await
            .unwrap(),
    );
    let snapshot = lock(&events)[0]["snapshot"].clone();
    assert_eq!(snapshot["status"], "exited");
    assert_eq!(snapshot["exitCode"], 7);
    assert_eq!(snapshot["pid"], Value::Null);
    assert_eq!(t.pty.spawns().len(), 1);
    assert!(!t.pty.process(0).killed());
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_waits_for_the_killed_terminals_to_close() {
    let t = fixture();
    t.open(t.input()).await;
    let (release, gate) = std::sync::mpsc::channel();
    *lock(&t.pty.closing_gate) = Some(gate);
    let host = Arc::clone(&t.host);
    let stopping = tokio::spawn(async move { host.shutdown().await });
    t.pty.closing.notified().await;
    assert_eq!(*lock(&t.pty.waited), [[true]]);
    // Under ortresd's ten seconds for everything it closes.
    assert!(lock(&t.pty.limits)[0] <= Duration::from_secs(8));
    tokio::task::yield_now().await;
    assert!(!stopping.is_finished());
    release.send(()).unwrap();
    stopping.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn stopping_at_once_cuts_a_shutdown_short_and_saves_the_history() {
    let t = build(|setup| {
        setup.platform("linux");
        setup.options.kill_grace = Duration::from_secs(60 * 60);
    });
    t.open(t.input()).await;
    t.pty.process(0).emit("last words\n");
    let host = Arc::clone(&t.host);
    let stopping = tokio::spawn(async move { host.shutdown().await });
    settle().await;
    let asked = vec![PtySignal::Hangup, PtySignal::Terminate];
    assert_eq!(*lock(&t.pty.process(0).signals), asked);
    let started = tokio::time::Instant::now();
    t.host.stop_now().await;
    assert!(started.elapsed() < Duration::from_secs(2));
    let ended = [PtySignal::Hangup, PtySignal::Kill];
    assert_eq!(lock(&t.pty.process(0).signals)[asked.len()..], ended);
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        "last words\n"
    );
    stopping.abort();
}

#[tokio::test(start_paused = true)]
async fn stopping_at_once_kills_and_saves_without_a_shutdown() {
    let t = fixture();
    t.open(t.input()).await;
    t.pty.process(0).emit("last words\n");
    t.host.stop_now().await;
    let ended = [PtySignal::Hangup, PtySignal::Kill];
    assert_eq!(*lock(&t.pty.process(0).signals), ended);
    assert_eq!(
        std::fs::read_to_string(t.log_path("thread-1")).unwrap(),
        "last words\n"
    );
    // A shutdown after it finds nothing left to end.
    t.host.shutdown().await;
    assert_eq!(*lock(&t.pty.process(0).signals), ended);
}

#[tokio::test(start_paused = true)]
async fn closes_the_terminal_of_a_shell_that_refuses_signals() {
    let t = fixture();
    t.open(t.input()).await;
    let shell = t.pty.process(0);
    shell.refuses.store(true, Ordering::SeqCst);
    t.close(None, false).await;
    settle().await;
    assert!(shell.closed.load(Ordering::SeqCst));
}
