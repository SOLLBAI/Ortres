#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! `terminal.*` of ws.ts and the other side of apps/server/src/ortresd/OrtresdTerminals.test.ts,
//! over a fake PTY and a fake Node.

use crate::node_calls::test_link::FakeLink as _;
use std::sync::Mutex;

use futures::channel::mpsc as frames;
use ortres_protocol::{
    CallError, Client, ClientOptions, Exit, ServerOptions, Subscription as Values, serve_connection,
};
use pretty_assertions::assert_eq;

use super::*;
use crate::terminal_host::{LaunchHooks, TerminalPorts};
use crate::terminal_launch::RESTORE_WORKTREE;
use crate::terminal_pty::{PtyEvent, PtyProcess, PtySignal, PtySink, PtySpawn};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

#[derive(Default)]
struct FakeProcess {
    writes: Mutex<Vec<Vec<u8>>>,
    resizes: Mutex<Vec<(u16, u16)>>,
    sink: Mutex<Option<PtySink>>,
    /// Shared with its adapter.
    done: Arc<Mutex<Vec<Value>>>,
}

impl FakeProcess {
    fn emit(&self, data: &str) {
        if let Some(sink) = lock(&self.sink).as_mut() {
            sink(PtyEvent::Data(data.to_owned()));
        }
    }

    fn exit(&self, exit_code: Option<i64>, signal: Option<i64>) {
        if let Some(sink) = lock(&self.sink).as_mut() {
            sink(PtyEvent::Exit { exit_code, signal });
        }
    }
}

impl PtyProcess for FakeProcess {
    fn pid(&self) -> u32 {
        9000
    }

    fn write(&self, data: &[u8]) -> std::io::Result<()> {
        lock(&self.writes).push(data.to_vec());
        let bytes = data.iter().map(|byte| json!(byte));
        let write = std::iter::once(json!("write")).chain(bytes).collect();
        lock(&self.done).push(write);
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> std::io::Result<()> {
        lock(&self.resizes).push((cols, rows));
        lock(&self.done).push(json!(["resize", cols, rows]));
        Ok(())
    }

    fn kill(&self, _signal: PtySignal) -> std::io::Result<()> {
        self.exit(Some(0), None);
        Ok(())
    }

    fn listen(&self, sink: PtySink) {
        *lock(&self.sink) = Some(sink);
    }
}

#[derive(Default)]
struct FakePty {
    spawns: Mutex<Vec<PtySpawn>>,
    processes: Mutex<Vec<Arc<FakeProcess>>>,
    /// What its shells were asked, as the recordings in rust/fixtures/golden write it.
    done: Arc<Mutex<Vec<Value>>>,
}

impl FakePty {
    fn process(&self) -> Arc<FakeProcess> {
        lock(&self.processes).last().unwrap().clone()
    }

    fn spawned(&self) -> usize {
        lock(&self.spawns).len()
    }
}

impl PtyAdapter for FakePty {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn spawn(&self, spawn: &PtySpawn) -> Result<Arc<dyn PtyProcess>, String> {
        lock(&self.spawns).push(spawn.clone());
        let golden = spawn.env.iter().find(|(name, _)| name == "GOLDEN");
        let golden = golden.map(|(_, value)| value);
        lock(&self.done).push(json!(["spawn", spawn.cols, spawn.rows, golden]));
        let process = Arc::new(FakeProcess {
            done: self.done.clone(),
            ..FakeProcess::default()
        });
        lock(&self.processes).push(process.clone());
        Ok(process)
    }
}

type Asked = Arc<Mutex<Vec<(String, Value)>>>;
type Answer = Box<dyn Fn(&str, &Value) -> Option<Exit> + Send>;

/// Node. A request `answer` leaves out succeeds with `null`, as its leases and port scanner do.
fn fake_node(answer: Answer) -> (Arc<NodeCalls>, Asked) {
    node_that(move |tag, payload| Some(answer(tag, payload).unwrap_or(Exit::Success(Value::Null))))
}

/// Node, while something else uses every workspace.
fn busy_node() -> (Arc<NodeCalls>, Asked) {
    node_that(|tag, _| (tag != "vcsWriteLease").then_some(Exit::Success(Value::Null)))
}

/// `None` leaves a request unanswered.
fn node_that(
    answer: impl Fn(&str, &Value) -> Option<Exit> + Send + 'static,
) -> (Arc<NodeCalls>, Asked) {
    let node = Arc::new(NodeCalls::default());
    let asked = Asked::default();
    let mut requests = node.subscribe();
    let (answers, log) = (Arc::downgrade(&node), asked.clone());
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                let exit = answer(&tag, &request["payload"]);
                lock(&log).push((tag, request["payload"].clone()));
                if let (Some(node), Some(exit)) = (answers.upgrade(), exit) {
                    node.answer(request["id"].as_u64().unwrap(), exit);
                }
            }
        }
    });
    (node, asked)
}

fn asked_for(asked: &Asked, tag: &str) -> Vec<Value> {
    let asked = lock(asked);
    let of_tag = asked.iter().filter(|(asked, _)| asked == tag);
    of_tag.map(|(_, payload)| payload.clone()).collect()
}

struct Fixture {
    dir: tempfile::TempDir,
    pty: Arc<FakePty>,
    node: Arc<NodeCalls>,
    asked: Asked,
    terminals: &'static Terminals,
}

impl Fixture {
    fn cwd(&self) -> String {
        self.dir.path().to_string_lossy().into_owned()
    }

    fn terminal(&self) -> Value {
        json!({ "threadId": "thread-1", "terminalId": "term-1", "cwd": self.cwd() })
    }

    fn host(&self) -> &Arc<TerminalHost> {
        self.terminals.host.get().unwrap()
    }

    fn client(&self, scopes: &[&str]) -> Client {
        let scopes = scopes.iter().map(|scope| (*scope).to_owned()).collect();
        let router = client_routes(Router::new(), self.terminals, &Arc::new(scopes), &self.node);
        connect(router)
    }

    fn operator(&self) -> Client {
        self.client(&["terminal:operate", "terminal:read"])
    }

    fn node_client(&self) -> Client {
        connect(node_routes(Router::new(), self.terminals, &self.node, None))
    }
}

fn connect(router: Router) -> Client {
    let (to_server, from_client) = frames::unbounded::<String>();
    let (to_client, from_server) = frames::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client,
        Arc::new(router),
        ServerOptions::default(),
    ));
    let (client, driver) = Client::connect(from_server, to_server, ClientOptions::default());
    tokio::spawn(driver);
    client
}

fn fixture(answer: impl Fn(&str, &Value) -> Option<Exit> + Send + 'static) -> Fixture {
    let (node, asked) = fake_node(Box::new(answer));
    over(node, asked)
}

fn over(node: Arc<NodeCalls>, asked: Asked) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let pty = Arc::new(FakePty::default());
    let mut options = HostOptions::new(
        dir.path().join("logs"),
        pty.clone() as Arc<dyn PtyAdapter>,
        Arc::new(NodeLaunch::new(node.clone())) as Arc<dyn LaunchHooks>,
        Arc::new(NodePorts::new(node.clone())) as Arc<dyn TerminalPorts>,
        Arc::new(SystemProcesses::new("linux", String::new())),
    );
    options.shell = Some("fake-shell".to_owned());
    options.resolve_shell = Arc::new(|_, _, shell, _| Some(shell.to_owned()));
    // No test here is about what runs in a terminal.
    options.poll_interval = Duration::from_secs(60 * 60 * 24);
    let host = TerminalHost::start(options).unwrap();
    Fixture {
        dir,
        pty,
        node,
        asked,
        terminals: Box::leak(Box::new(Terminals::with_host(host))),
    }
}

fn quiet() -> Fixture {
    fixture(|_, _| None)
}

async fn soon<T>(work: impl Future<Output = T>) -> T {
    let limit = Duration::from_secs(20);
    tokio::time::timeout(limit, work).await.expect("too slow")
}

async fn next(values: &mut Values) -> Value {
    soon(values.next()).await.unwrap().unwrap()
}

async fn first(values: &mut Values) -> Result<Value, CallError> {
    soon(values.next()).await.unwrap()
}

/// Lets everything that is ready run.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

fn with(mut value: Value, fields: Value) -> Value {
    let fields = fields.as_object().unwrap().clone();
    value.as_object_mut().unwrap().extend(fields);
    value
}

fn missing_scope(scope: &str, parent: &str) -> CallError {
    CallError::Fail(json!({
        "_tag": "EnvironmentAuthorizationError",
        "message": format!("The authenticated token is missing required scope: {scope}."),
        "requiredScope": parent,
        "requiredPermission": scope,
    }))
}

#[test]
fn takes_only_inputs_node_keeps_as_they_are() {
    let ids = json!({ "threadId": "thread-1", "terminalId": "term-1" });
    let launch = with(ids.clone(), json!({ "cwd": "/repo" }));
    let taken = [
        (OPEN, launch.clone()),
        (
            OPEN,
            with(
                launch.clone(),
                json!({
                    "worktreePath": null, "cols": 1000, "rows": 500, "env": { "_A1": "" },
                    "providerInstanceId": "codex_personal-2", "stopOnSettle": true,
                }),
            ),
        ),
        (ATTACH, ids.clone()),
        (
            ATTACH,
            with(
                launch.clone(),
                json!({ "resume": true, "restartIfNotRunning": false, "maxHistoryBytes": 0 }),
            ),
        ),
        (OBSERVE, ids.clone()),
        (CLEAR, ids.clone()),
        (
            WRITE,
            with(
                ids.clone(),
                json!({ "data": "x".repeat(65_536), "reply": true }),
            ),
        ),
        (RESIZE, with(ids.clone(), json!({ "cols": 1, "rows": 1 }))),
        (CLOSE, json!({ "threadId": "thread-1" })),
        (CLOSE, with(ids.clone(), json!({ "deleteHistory": true }))),
        (SUBSCRIBE_METADATA, json!({})),
    ];
    for (tag, input) in &taken {
        assert!(is_client_method(tag));
        assert!(is_valid_input(tag, input), "{tag} {input}");
    }
    let many: Map<String, Value> = (0..129).map(|i| (format!("K{i}"), json!(""))).collect();
    let left = [
        (OPEN, ids.clone()),
        (OPEN, with(launch.clone(), json!({ "cwd": " /repo" }))),
        (OPEN, with(launch.clone(), json!({ "threadId": "" }))),
        (
            OPEN,
            with(launch.clone(), json!({ "terminalId": "t".repeat(129) })),
        ),
        (OPEN, with(launch.clone(), json!({ "cols": 1001 }))),
        (OPEN, with(launch.clone(), json!({ "rows": 501 }))),
        (OPEN, with(launch.clone(), json!({ "cols": 80.5 }))),
        (OPEN, with(launch.clone(), json!({ "cols": null }))),
        (OPEN, with(launch.clone(), json!({ "env": { "1A": "" } }))),
        (OPEN, with(launch.clone(), json!({ "env": { "A": 1 } }))),
        (
            OPEN,
            with(launch.clone(), json!({ "env": { "A": "v".repeat(8_193) } })),
        ),
        (OPEN, with(launch.clone(), json!({ "env": many }))),
        (
            OPEN,
            with(launch.clone(), json!({ "providerInstanceId": "2codex" })),
        ),
        (OPEN, with(launch, json!({ "stopOnSettle": null }))),
        (ATTACH, with(ids.clone(), json!({ "maxHistoryBytes": -1 }))),
        (WRITE, with(ids.clone(), json!({ "data": "" }))),
        // One more UTF-16 unit than a write may carry.
        (
            WRITE,
            with(
                ids.clone(),
                json!({ "data": format!("{}x", "😀".repeat(32_768)) }),
            ),
        ),
        (RESIZE, with(ids.clone(), json!({ "cols": 80 }))),
        (RESIZE, with(ids.clone(), json!({ "cols": 0, "rows": 24 }))),
        (CLOSE, with(ids.clone(), json!({ "terminalId": null }))),
        (CLEAR, json!({ "threadId": "thread-1" })),
        ("terminal.other", ids),
    ];
    for (tag, input) in &left {
        assert!(!is_valid_input(tag, input), "{tag} {input}");
    }
}

#[tokio::test]
async fn a_client_opens_uses_and_closes_a_terminal() {
    let fixture = quiet();
    let client = fixture.operator();
    let terminal = fixture.terminal();
    let opened = soon(client.call(OPEN, terminal.clone())).await.unwrap();
    assert_eq!(opened["status"], "running");
    assert_eq!(opened["cwd"], json!(fixture.cwd()));
    assert_eq!(
        asked_for(&fixture.asked, PREPARE_LAUNCH),
        [json!({ "threadId": "thread-1", "cwd": fixture.cwd() })]
    );

    let ids = json!({ "threadId": "thread-1", "terminalId": "term-1" });
    let write = with(ids.clone(), json!({ "data": "ls\r" }));
    assert_eq!(soon(client.call(WRITE, write)).await, Ok(Value::Null));
    assert_eq!(*lock(&fixture.pty.process().writes), [b"ls\r".to_vec()]);
    let resize = with(ids.clone(), json!({ "cols": 101, "rows": 31 }));
    assert_eq!(soon(client.call(RESIZE, resize)).await, Ok(Value::Null));
    assert_eq!(
        lock(&fixture.pty.process().resizes).last(),
        Some(&(101, 31))
    );
    assert_eq!(soon(client.call(CLEAR, ids.clone())).await, Ok(Value::Null));
    assert_eq!(soon(client.call(CLOSE, ids.clone())).await, Ok(Value::Null));
    let error = CallError::Fail(json!({
        "_tag": "TerminalSessionLookupError", "threadId": "thread-1", "terminalId": "term-1",
    }));
    assert_eq!(soon(client.call(CLEAR, ids)).await, Err(error));
}

#[tokio::test]
async fn needs_the_scopes_ws_ts_asks_for() {
    let fixture = quiet();
    let reader = fixture.client(&["terminal:read"]);
    let refused = missing_scope("terminal:operate", "terminal:operate");
    for tag in [OPEN, WRITE, RESIZE, CLEAR, CLOSE] {
        let answer = soon(reader.call(tag, fixture.terminal())).await;
        assert_eq!(answer, Err(refused.clone()), "{tag}");
    }
    let mut attached = reader.subscribe(ATTACH, fixture.terminal());
    assert_eq!(first(&mut attached).await, Err(refused));
    assert_eq!(fixture.pty.spawned(), 0);
    let mut terminals = reader.subscribe(SUBSCRIBE_METADATA, json!({}));
    assert_eq!(next(&mut terminals).await["type"], "snapshot");

    let stranger = fixture.client(&[]);
    let refused = missing_scope("terminal:read", "terminal:operate");
    for tag in [OBSERVE, SUBSCRIBE_METADATA] {
        let mut values = stranger.subscribe(tag, fixture.terminal());
        assert_eq!(first(&mut values).await, Err(refused.clone()), "{tag}");
    }
}

#[tokio::test]
async fn a_launch_belongs_to_the_worktree_node_names() {
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().to_string_lossy().into_owned();
    let answer = json!({ "worktreePath": worktree });
    let fixture =
        fixture(move |tag, _| (tag == PREPARE_LAUNCH).then(|| Exit::Success(answer.clone())));
    let opened = soon(fixture.operator().call(OPEN, fixture.terminal())).await;
    let worktree = root.path().to_string_lossy().into_owned();
    assert_eq!(opened.unwrap()["worktreePath"], json!(worktree));
    // The lease covers the worktree root, not the folder the terminal opens in.
    assert_eq!(
        asked_for(&fixture.asked, "vcsWriteLease")[0]["cwd"],
        json!(worktree)
    );
}

#[tokio::test]
async fn restores_a_missing_worktree_once_and_starts_again() {
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("idle");
    let (path, prepared) = (worktree.clone(), worktree.to_string_lossy().into_owned());
    let fixture = fixture(move |tag, _| match tag {
        PREPARE_LAUNCH => Some(Exit::Success(json!({ "worktreePath": prepared }))),
        RESTORE_WORKTREE => {
            std::fs::create_dir(&path).unwrap();
            Some(Exit::Success(json!(true)))
        }
        _ => None,
    });
    let input = with(
        fixture.terminal(),
        json!({ "cwd": worktree.to_string_lossy() }),
    );
    let client = fixture.operator();
    let opened = soon(client.call(OPEN, input.clone())).await.unwrap();
    assert_eq!(opened["status"], "running");
    let launch = json!({
        "threadId": "thread-1", "cwd": input["cwd"], "worktreePath": input["cwd"],
    });
    assert_eq!(asked_for(&fixture.asked, RESTORE_WORKTREE), [launch]);

    std::fs::remove_dir(&worktree).unwrap();
    let mut attached = client.subscribe(ATTACH, with(input, json!({ "terminalId": "term-2" })));
    assert_eq!(next(&mut attached).await["type"], "snapshot");
    assert_eq!(asked_for(&fixture.asked, RESTORE_WORKTREE).len(), 2);
}

#[tokio::test]
async fn a_folder_node_does_not_restore_stays_missing() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("gone").to_string_lossy().into_owned();
    let error = CallError::Fail(json!({ "_tag": "TerminalCwdNotFoundError", "cwd": missing }));
    for (worktree, restored, restores) in [(None, true, 0), (Some(missing.clone()), false, 1)] {
        let fixture = fixture(move |tag, _| match tag {
            PREPARE_LAUNCH => worktree
                .as_ref()
                .map(|path| Exit::Success(json!({ "worktreePath": path }))),
            RESTORE_WORKTREE => Some(Exit::Success(json!(restored))),
            _ => None,
        });
        let input = with(fixture.terminal(), json!({ "cwd": missing }));
        let opened = soon(fixture.operator().call(OPEN, input)).await;
        assert_eq!(opened, Err(error.clone()));
        assert_eq!(asked_for(&fixture.asked, RESTORE_WORKTREE).len(), restores);
        assert_eq!(fixture.pty.spawned(), 0);
    }
}

#[tokio::test]
async fn starts_no_shell_without_node() {
    let fixture = fixture(|_, _| Some(Exit::die("not registered yet")));
    let opened = soon(fixture.operator().call(OPEN, fixture.terminal())).await;
    let unprepared = CallError::Die(json!("Node did not prepare the terminal's launch"));
    assert_eq!(opened, Err(unprepared));

    // Prepared, but without the lease.
    let fixture = self::fixture(|tag, _| (tag == "vcsWriteLease").then(|| Exit::die("no")));
    let opened = soon(fixture.operator().call(OPEN, fixture.terminal())).await;
    assert!(matches!(opened, Err(CallError::Die(_))), "{opened:?}");
    assert_eq!(fixture.pty.spawned(), 0);
}

#[tokio::test]
async fn an_attached_client_sees_output_and_only_the_history_it_keeps() {
    let fixture = quiet();
    let client = fixture.operator();
    let mut attached = client.subscribe(ATTACH, fixture.terminal());
    assert_eq!(next(&mut attached).await["type"], "snapshot");
    fixture.pty.process().emit("0123456789");
    let output = next(&mut attached).await;
    assert_eq!(
        (&output["type"], &output["data"]),
        (&json!("output"), &json!("0123456789"))
    );

    let bounded = with(fixture.terminal(), json!({ "maxHistoryBytes": 4 }));
    let mut bounded = client.subscribe(ATTACH, bounded);
    assert_eq!(next(&mut bounded).await["snapshot"]["history"], "6789");
    let mut observed = client.subscribe(OBSERVE, fixture.terminal());
    assert_eq!(
        next(&mut observed).await["snapshot"]["history"],
        "0123456789"
    );
    assert_eq!(fixture.pty.spawned(), 1);
}

#[tokio::test]
async fn each_connection_is_one_viewer_and_the_smallest_sizes_the_terminal() {
    let fixture = quiet();
    let (wide, narrow) = (fixture.operator(), fixture.operator());
    let sized = |cols: u16| with(fixture.terminal(), json!({ "cols": cols, "rows": 40 }));
    let mut first = wide.subscribe(ATTACH, sized(120));
    next(&mut first).await;
    let mut second = narrow.subscribe(ATTACH, sized(80));
    next(&mut second).await;
    settle().await;
    let process = fixture.pty.process();
    assert_eq!(lock(&process.resizes).last(), Some(&(80, 40)));

    let resize = |cols: u16| json!({ "threadId": "thread-1", "terminalId": "term-1", "cols": cols, "rows": 40 });
    soon(wide.call(RESIZE, resize(200))).await.unwrap();
    assert_eq!(lock(&process.resizes).last(), Some(&(80, 40)));
    drop(second);
    drop(narrow);
    let grown = async {
        while lock(&process.resizes).last() != Some(&(200, 40)) {
            tokio::task::yield_now().await;
        }
    };
    soon(grown).await;
}

#[tokio::test]
async fn node_uses_the_same_terminals_without_preparing_them_again() {
    let fixture = quiet();
    let node = fixture.node_client();
    let tag = |method: &str| format!("internal.terminal.{method}");
    let terminal = fixture.terminal();
    let open = json!({ "input": terminal, "restores": false });
    let opened = soon(node.call(&tag("open"), open)).await;
    assert_eq!(opened.unwrap()["status"], "running");
    assert_eq!(
        asked_for(&fixture.asked, PREPARE_LAUNCH),
        Vec::<Value>::new()
    );
    assert_eq!(
        soon(node.call(&tag("getShell"), terminal.clone())).await,
        Ok(json!("fake-shell"))
    );

    let input = with(terminal.clone(), json!({ "maxHistoryBytes": 2 }));
    let attach = json!({ "input": input, "viewerId": "viewer-1" });
    let mut attached = node.subscribe(&tag("attach"), attach);
    assert_eq!(next(&mut attached).await["type"], "snapshot");
    let resize = with(terminal.clone(), json!({ "cols": 90, "rows": 20 }));
    let resize = json!({ "input": resize, "viewerId": "viewer-1" });
    assert_eq!(
        soon(node.call(&tag("resize"), resize)).await,
        Ok(Value::Null)
    );
    assert_eq!(lock(&fixture.pty.process().resizes).last(), Some(&(90, 20)));
    let write = json!({ "input": with(terminal.clone(), json!({ "data": "x" })) });
    assert_eq!(soon(node.call(&tag("write"), write)).await, Ok(Value::Null));

    // A client of ortresd meets the same shell.
    let mut observed = fixture.operator().subscribe(OBSERVE, terminal.clone());
    assert_eq!(next(&mut observed).await["snapshot"]["pid"], 9000);
    assert_eq!(fixture.pty.spawned(), 1);

    let thread = json!({ "threadId": "thread-2" });
    let busy = soon(node.call(&tag("hasActiveSubprocess"), thread.clone())).await;
    assert_eq!(busy, Ok(json!(false)));
    for method in ["closeOnSettle", "closeIdle"] {
        assert_eq!(
            soon(node.call(&tag(method), thread.clone())).await,
            Ok(Value::Null)
        );
    }
    assert_eq!(
        soon(node.call(&tag("close"), terminal.clone())).await,
        Ok(Value::Null)
    );
    let closed = soon(node.call(&tag("clear"), terminal)).await;
    assert!(matches!(closed, Err(CallError::Fail(_))), "{closed:?}");
}

#[tokio::test]
async fn node_hears_the_events_of_the_terminal_it_names() {
    let fixture = quiet();
    let node = fixture.node_client();
    let ids = json!({ "threadId": "thread-1", "terminalId": "term-1" });
    let mut events = node.subscribe("internal.terminal.events", ids.clone());
    assert_eq!(next(&mut events).await, Value::Null);
    let mut terminals = node.subscribe("internal.terminal.metadata", json!({}));
    assert_eq!(next(&mut terminals).await["type"], "snapshot");

    let other = with(fixture.terminal(), json!({ "terminalId": "term-2" }));
    for terminal in [other, fixture.terminal()] {
        soon(node.call("internal.terminal.open", json!({ "input": terminal })))
            .await
            .unwrap();
    }
    fixture.pty.process().emit("hello");
    loop {
        let event = next(&mut events).await;
        assert_eq!(event["terminalId"], "term-1");
        if event["type"] == "output" {
            assert_eq!(event["data"], "hello");
            break;
        }
    }
    let upsert = next(&mut terminals).await;
    assert_eq!(upsert["type"], "upsert");
    assert_eq!(upsert["terminal"]["terminalId"], "term-2");
}

#[tokio::test]
async fn a_client_that_leaves_ends_its_stream_and_not_the_shell() {
    let fixture = quiet();
    let client = fixture.operator();
    let mut attached = client.subscribe(ATTACH, fixture.terminal());
    next(&mut attached).await;
    drop(attached);
    drop(client);
    settle().await;
    fixture.pty.process().emit("still here");
    let client = fixture.operator();
    let opened = soon(client.call(OPEN, fixture.terminal())).await.unwrap();
    assert_eq!(opened["history"], "still here");
    assert_eq!(fixture.pty.spawned(), 1);
}

#[tokio::test]
async fn the_terminals_stay_in_node_without_an_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let folder = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    let folders = json!({
        "logsDir": folder("logs"), "managedBinaryCacheDir": folder("cache"),
        "managedBinaryToolsDir": folder("tools"),
    });
    let start = "internal.terminal.start";
    let (node, _) = fake_node(Box::new(|_, _| None));
    let terminals: &'static Terminals = Box::leak(Box::default());
    let without = connect(node_routes(Router::new(), terminals, &node, None));
    assert_eq!(
        soon(without.call(start, folders.clone())).await,
        Ok(json!(false))
    );
    assert!(!terminals.are_here());
    assert!(!dir.path().join("logs").exists());
    let died = soon(without.call("internal.terminal.clear", json!({}))).await;
    assert_eq!(died, Err(CallError::Die(json!("ortresd has no terminals"))));

    let pty: Arc<dyn PtyAdapter> = Arc::new(FakePty::default());
    let with_pty = connect(node_routes(Router::new(), terminals, &node, Some(pty)));
    let incomplete = soon(with_pty.call(start, json!({}))).await;
    assert!(
        matches!(incomplete, Err(CallError::Die(_))),
        "{incomplete:?}"
    );
    // Node asks again after it lost its connection.
    for _ in 0..2 {
        assert_eq!(
            soon(with_pty.call(start, folders.clone())).await,
            Ok(json!(true))
        );
    }
    assert!(terminals.are_here());
    assert!(dir.path().join("logs").is_dir());
    terminals.shutdown().await;
}

#[tokio::test]
async fn stopping_ortresd_ends_the_shells_and_keeps_their_history() {
    let fixture = quiet();
    soon(fixture.operator().call(OPEN, fixture.terminal()))
        .await
        .unwrap();
    fixture.pty.process().emit("saved");
    soon(fixture.terminals.shutdown()).await;
    assert!(!fixture.host().has_active_subprocess("thread-1").await);
    let logs = std::fs::read_dir(fixture.dir.path().join("logs")).unwrap();
    let saved: Vec<String> = logs
        .map(|file| std::fs::read_to_string(file.unwrap().path()).unwrap())
        .collect();
    assert_eq!(saved, ["saved"]);
}

#[tokio::test]
async fn node_s_own_launch_restores_only_with_a_recovery() {
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("idle");
    let path = worktree.clone();
    let fixture = fixture(move |tag, _| {
        (tag == RESTORE_WORKTREE).then(|| {
            std::fs::create_dir(&path).unwrap();
            Exit::Success(json!(true))
        })
    });
    let node = fixture.node_client();
    let cwd = json!(worktree.to_string_lossy());
    let input = with(
        fixture.terminal(),
        json!({ "cwd": cwd, "worktreePath": cwd }),
    );
    let open = |restores: bool| {
        let payload = json!({ "input": input, "restores": restores });
        soon(node.call("internal.terminal.open", payload))
    };
    let missing = CallError::Fail(json!({ "_tag": "TerminalCwdNotFoundError", "cwd": cwd }));
    assert_eq!(open(false).await, Err(missing));
    assert_eq!(asked_for(&fixture.asked, RESTORE_WORKTREE).len(), 0);
    assert_eq!(open(true).await.unwrap()["status"], "running");
    assert_eq!(asked_for(&fixture.asked, RESTORE_WORKTREE).len(), 1);
}

#[tokio::test]
async fn closing_deleting_or_stopping_ends_a_launch_that_waits_for_the_workspace() {
    let gone = CallError::Fail(json!({
        "_tag": "TerminalSessionLookupError", "threadId": "thread-1", "terminalId": "term-1",
    }));
    let stopping = CallError::Die(json!("The server is stopping."));
    for (how, error) in [("close", &gone), ("delete", &gone), ("stop", &stopping)] {
        // The rest of this fake Node answers; the workspace stays busy.
        let (node, asked) = busy_node();
        let fixture = over(node, asked);
        let client = fixture.operator();
        let call = client.call(OPEN, fixture.terminal());
        let end = async {
            while asked_for(&fixture.asked, "vcsWriteLease").is_empty() {
                tokio::task::yield_now().await;
            }
            match how {
                "close" => {
                    let ids = json!({ "threadId": "thread-1", "terminalId": "term-1" });
                    client.call(CLOSE, ids).await.unwrap();
                }
                // `ResourceCleanupService.cleanupTerminals`
                "delete" => {
                    let thread = json!({ "threadId": "thread-1", "deleteHistory": true });
                    let node = fixture.node_client();
                    node.call("internal.terminal.close", thread).await.unwrap();
                }
                _ => fixture.terminals.shutdown().await,
            }
        };
        let (opened, ()) = soon(async { tokio::join!(call, end) }).await;
        assert_eq!(opened, Err(error.clone()), "{how}");
        assert_eq!(fixture.pty.spawned(), 0);
        settle().await;
        assert_eq!(
            asked_for(&fixture.asked, "vcsWriteRelease").len(),
            1,
            "{how}"
        );
        assert_eq!(asked_for(&fixture.asked, "vcsWriteLease").len(), 1, "{how}");
    }
}

#[tokio::test]
async fn a_stalled_metadata_reader_gets_each_terminal_once() {
    let fixture = quiet();
    let host = fixture.host().clone();
    let mut changes = metadata(host.clone());
    let first = changes.next().await.unwrap().unwrap();
    assert_eq!(first[0]["type"], "snapshot");
    let open = |terminal_id: &str| {
        let input = with(fixture.terminal(), json!({ "terminalId": terminal_id }));
        host.open(OpenInput::from_json(&input).unwrap())
    };
    for _ in 0..20 {
        for terminal_id in ["term-1", "term-2"] {
            open(terminal_id).await.unwrap();
            fixture.pty.process().kill(PtySignal::Terminate).unwrap();
        }
    }
    host.close("thread-1", Some("term-1"), false).await.unwrap();
    let mut seen = Vec::new();
    while let Some(Some(batch)) = changes.next().now_or_never() {
        seen.extend(batch.unwrap());
    }
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0]["terminal"]["terminalId"], "term-2");
    assert_eq!(seen[0]["terminal"]["status"], "exited");
    let removed = json!({ "type": "remove", "threadId": "thread-1", "terminalId": "term-1" });
    assert_eq!(seen[1], removed);
}

async fn until(log: &Mutex<Vec<Value>>, count: usize) {
    let arrived = async {
        while lock(log).len() < count {
            tokio::task::yield_now().await;
        }
    };
    soon(arrived).await;
}

/// As the recording writes it.
fn recorded(value: Value, dir: &str) -> Value {
    match value {
        Value::Object(fields) => {
            let fields = fields.into_iter().map(|(key, value)| {
                let value = match key.as_str() {
                    "updatedAt" => json!("<time>"),
                    "managerId" => json!("<id>"),
                    _ => recorded(value, dir),
                };
                (key, value)
            });
            Value::Object(fields.collect())
        }
        Value::Array(values) => values
            .into_iter()
            .map(|value| recorded(value, dir))
            .collect(),
        Value::String(text) => match text.strip_prefix(dir) {
            Some(rest) => json!(format!("<dir>{}", rest.replace('\\', "/"))),
            None => Value::String(text),
        },
        value => value,
    }
}

/// The recorded input, with this test's folder.
fn placed(value: &Value, dir: &str) -> Value {
    match value {
        Value::Object(fields) => {
            let fields = fields.iter();
            Value::Object(
                fields
                    .map(|(key, value)| (key.clone(), placed(value, dir)))
                    .collect(),
            )
        }
        Value::String(text) => json!(text.replace("<dir>", dir)),
        value => value.clone(),
    }
}

/// A stream as it is read: its name, what came so far, and its reader.
type Reading = (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>);

fn read(name: &str, mut values: Values) -> Reading {
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let reader = tokio::spawn(async move {
        while let Some(value) = values.next().await {
            lock(&seen).push(match value {
                Ok(value) => value,
                Err(CallError::Fail(error)) => json!({ "error": error }),
                Err(other) => panic!("{other:?}"),
            });
        }
    });
    (name.to_owned(), log, reader)
}

/// Repeats the steps Node's terminals were recorded with, on the client socket.
async fn replay(golden: &str) {
    // One input has half an emoji, which only a frame may.
    for case in ortres_protocol::frame::decode_frame(golden).unwrap() {
        replay_case(&case).await;
    }
}

async fn replay_case(case: &Value) {
    let name = case["name"].as_str().unwrap();
    let fixture = quiet();
    let dir = fixture.cwd();
    let clients = [fixture.operator(), fixture.operator()];
    let mut readings: Vec<Reading> = Vec::new();
    for (index, step) in case["steps"].as_array().unwrap().iter().enumerate() {
        let at = format!("{name}, step {index}");
        lock(&fixture.pty.done).clear();
        let client = &clients[usize::from(step["client"] == "b")];
        let input = placed(&step["input"], &dir);
        if let Some(file) = step["file"].as_str() {
            std::fs::write(fixture.dir.path().join(file), "").unwrap();
        }
        if let Some(data) = step["emit"].as_str() {
            fixture.pty.process().emit(data);
        }
        if let Some(exit) = step.get("exit") {
            let process = fixture.pty.process();
            process.exit(exit[0].as_i64(), exit[1].as_i64());
        }
        if let Some(left) = step["leave"].as_str() {
            let reading = readings.iter().find(|(name, ..)| name == left);
            reading.unwrap().2.abort();
        }
        if let Some(stream) = step["stream"].as_str() {
            let method = step["method"].as_str().unwrap();
            assert!(is_valid_input(method, &input), "{at}");
            readings.push(read(stream, client.subscribe(method, input.clone())));
        }
        if let Some(method) = step["call"].as_str() {
            assert!(is_valid_input(method, &input), "{at}");
            let answer = match soon(client.call(method, input)).await {
                Ok(value) => json!({ "ok": value }),
                Err(CallError::Fail(error)) => json!({ "error": error }),
                Err(other) => panic!("{at}: {other:?}"),
            };
            let expected = match step.get("error") {
                Some(error) => json!({ "error": error }),
                None => json!({ "ok": step["ok"] }),
            };
            assert_eq!(recorded(answer, &dir), expected, "{at}");
        }
        for (name, log, _) in &readings {
            let count = step["seen"][name].as_u64().unwrap();
            until(log, usize::try_from(count).unwrap()).await;
        }
        until(&fixture.pty.done, step["pty"].as_array().unwrap().len()).await;
        settle().await;
        let done = Value::Array(lock(&fixture.pty.done).clone());
        assert_eq!(done, step["pty"], "{at}");
    }
    for (stream, log, _) in &readings {
        let seen = recorded(Value::Array(lock(log).clone()), &dir);
        assert_eq!(seen, case["streams"][stream], "{name}, {stream}");
    }
}

macro_rules! golden {
    ($($test:ident: $method:literal,)*) => {$(
        #[tokio::test]
        async fn $test() {
            replay(include_str!(concat!(
                "../../../../fixtures/golden/", $method, "/node.json"
            )))
            .await;
        }
    )*};
}

golden! {
    opens_as_node_does: "terminal.open",
    attaches_as_node_does: "terminal.attach",
    observes_as_node_does: "terminal.observe",
    writes_as_node_does: "terminal.write",
    resizes_as_node_does: "terminal.resize",
    clears_as_node_does: "terminal.clear",
    closes_as_node_does: "terminal.close",
    follows_the_metadata_as_node_does: "subscribeTerminalMetadata",
}

/// What a socket answers to `frames`, up to the exit of request `last`.
async fn answers(router: Router, frames: &[String], last: &str) -> Vec<Value> {
    let (to_server, from_client) = frames::unbounded::<String>();
    let (to_client, mut from_server) = frames::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client,
        Arc::new(router),
        ServerOptions::default(),
    ));
    for frame in frames {
        to_server.unbounded_send(frame.clone()).unwrap();
    }
    let mut answers = Vec::new();
    loop {
        let frame = soon(from_server.next()).await.unwrap();
        let answer: Value = serde_json::from_str(&frame).unwrap();
        let ended = answer["_tag"] == "Exit" && answer["requestId"] == last;
        answers.push(answer);
        if ended {
            return answers;
        }
    }
}

#[tokio::test]
async fn a_write_that_cuts_an_emoji_reaches_the_shell_and_ends_no_request() {
    let ids = r#""threadId":"thread-1","terminalId":"term-1""#;
    for from_node in [false, true] {
        let fixture = quiet();
        soon(fixture.operator().call(OPEN, fixture.terminal()))
            .await
            .unwrap();
        let scopes = ["terminal:operate", "terminal:read"].map(str::to_owned);
        let (router, events, write) = if from_node {
            let router = node_routes(Router::new(), fixture.terminals, &fixture.node, None);
            (
                router,
                "internal.terminal.events",
                "internal.terminal.write",
            )
        } else {
            let scopes = Arc::new(scopes.into_iter().collect());
            let router = client_routes(Router::new(), fixture.terminals, &scopes, &fixture.node);
            (router, SUBSCRIBE_METADATA, WRITE)
        };
        let request = |id: u32, tag: &str, payload: &str| {
            format!(
                r#"{{"_tag":"Request","id":"{id}","tag":"{tag}","payload":{payload},"headers":[]}}"#
            )
        };
        let written = |data: &str| {
            let input = format!(r#"{{{ids},"data":"{data}"}}"#);
            if from_node {
                format!(r#"{{"input":{input},"viewerId":"viewer"}}"#)
            } else {
                input
            }
        };
        let frames = [
            request(1, events, "{}"),
            request(2, write, &written(r"a\ud83d")),
            request(3, write, &written(r"\ude00b")),
        ];
        let answers = answers(router, &frames, "3").await;
        assert!(answers.iter().all(|answer| answer["_tag"] != "Defect"));
        let mut exits = answers.iter().filter(|answer| answer["_tag"] == "Exit");
        assert!(exits.all(|answer| answer["requestId"] != "1"));
        // Node encodes each half for itself too (rust/fixtures/golden/terminal.write).
        let writes = lock(&fixture.pty.process().writes).clone();
        let expected = ["a\u{fffd}", "\u{fffd}b"].map(|text| text.as_bytes().to_vec());
        assert_eq!(writes, expected, "from Node: {from_node}");
    }
}

#[tokio::test]
async fn half_an_emoji_in_the_environment_or_the_folder_ends_no_request() {
    let fixture = quiet();
    let dir = json!(fixture.cwd()).to_string();
    let open = |id: u32, cwd: &str, value: &str| {
        format!(
            r#"{{"_tag":"Request","id":"{id}","tag":"terminal.open","payload":{{"threadId":"thread-1","terminalId":"term-{id}","cwd":{cwd},"env":{{"GOLDEN":"{value}"}}}},"headers":[]}}"#
        )
    };
    let missing = format!(r#"{}/\ud83d""#, &dir[..dir.len() - 1]);
    let frames = [open(1, &dir, r"\ud83d"), open(2, &missing, "x")];
    let scopes = Arc::new(["terminal:operate".to_owned()].into_iter().collect());
    let router = client_routes(Router::new(), fixture.terminals, &scopes, &fixture.node);
    let answers = answers(router, &frames, "2").await;
    assert!(
        answers.iter().all(|answer| answer["_tag"] == "Exit"),
        "{answers:?}"
    );
    until(&fixture.pty.done, 1).await;
    let spawn = json!(["spawn", 120, 30, "\u{fffd}"]);
    assert_eq!(*lock(&fixture.pty.done), [spawn]);
}
