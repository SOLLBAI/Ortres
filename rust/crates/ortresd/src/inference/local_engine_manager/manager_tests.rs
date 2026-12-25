#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! There is no TypeScript test. The golden cases are Node's own answers with fake processes,
//! network and hardware; the others run real processes in place of an engine.

use pretty_assertions::assert_eq;
use tempfile::TempDir;

use futures::future::BoxFuture;

use super::command::{Command, CommandOutput, HttpReply, HttpRequest};
use super::control::{LocalEngineControlAction, LocalEngineModelAction};
use super::settings::{EngineSettings, ServerUpdate};
use super::*;
use crate::local_engine_adapters::LocalEngineLaunchSpec;
use crate::resource_monitor::host_resources::CpuTimes;
use ortres_protocol::Failure;

struct TestOs;

impl NodeOs for TestOs {
    fn cpus(&self) -> Vec<CpuTimes> {
        let cpu = CpuTimes {
            user: 0.0,
            nice: 0.0,
            sys: 0.0,
            idle: 0.0,
            irq: 0.0,
        };
        vec![cpu; 16]
    }
    fn totalmem(&self) -> u64 {
        68_719_476_736
    }
    fn freemem(&self) -> u64 {
        34_359_738_368
    }
}

/// What the fakes answer, and what they were asked.
#[derive(Default)]
struct World {
    path: String,
    commands: Value,
    http: Value,
    servers: Map<String, Value>,
    settings_fail: bool,
    ran: Vec<String>,
    requests: Vec<Value>,
    updates: Vec<Value>,
    refreshes: Vec<String>,
}

type Shared = Arc<Mutex<World>>;

struct FakeSettings(Shared);

impl LocalEngineSettings for FakeSettings {
    fn get_settings(&self) -> BoxFuture<'static, EngineSettings> {
        let world = locked(&self.0);
        let servers = world.servers.iter().map(|(id, server)| RegisteredServer {
            id: id.clone(),
            base_url: server["baseUrl"].as_str().unwrap().to_owned(),
            enabled: server["enabled"].as_bool().unwrap(),
        });
        let settings = EngineSettings {
            environment: vec![("PATH".to_owned(), world.path.clone())],
            inference_servers: (!world.settings_fail).then(|| servers.collect()),
        };
        Box::pin(async { settings })
    }

    fn update_settings(&self, update: ServerUpdate) -> BoxFuture<'static, ()> {
        let mut world = locked(&self.0);
        let (id, server) = match update {
            ServerUpdate::Add { id, server } => (id, server),
            ServerUpdate::Enable { id } => {
                let mut server = world.servers[&id].clone();
                server["enabled"] = true.into();
                (id, server)
            }
        };
        let entry = Map::from_iter([(id.clone(), server.clone())]);
        world.updates.push(json!({ "inferenceServers": entry }));
        world.servers.insert(id, server);
        Box::pin(async {})
    }

    fn refresh(&self, id: String) -> BoxFuture<'static, ()> {
        locked(&self.0).refreshes.push(id);
        Box::pin(async {})
    }
}

fn fake_run_command(world: Shared) -> RunCommand {
    Arc::new(move |command: Command| {
        let name = Path::new(&command.command).file_name().unwrap();
        let mut line = name.to_str().unwrap().to_owned();
        for arg in &command.args {
            line = format!("{line} {arg}");
        }
        let mut world = locked(&world);
        let answer = (world.commands.get(&line)).or_else(|| world.commands.get("*"));
        let output = match answer {
            Some(answer) => CommandOutput {
                exit_code: answer["code"].as_i64().unwrap() as i32,
                stdout: answer["stdout"].as_str().unwrap().to_owned(),
                stderr: answer["stderr"].as_str().unwrap().to_owned(),
            },
            None => CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("spawn {line} ENOENT"),
            },
        };
        world.ran.push(line);
        Box::pin(async { output })
    })
}

fn fake_http(world: Shared) -> HttpSend {
    Arc::new(move |request: HttpRequest| {
        let mut world = locked(&world);
        let reply = world.http.get(&request.url).map(|reply| HttpReply {
            status: reply["status"].as_u64().unwrap() as u16,
            body: reply["body"].as_str().unwrap().to_owned(),
        });
        world.requests.push(match request.body {
            Some(body) => json!({
                "method": "POST",
                "url": request.url,
                "body": body,
                "contentType": "application/json",
            }),
            None => json!({ "method": "GET", "url": request.url }),
        });
        Box::pin(async { reply })
    })
}

struct Fixture {
    base: TempDir,
    world: Shared,
    manager: Arc<LocalEngineManager>,
}

impl Fixture {
    fn with(change: impl FnOnce(&mut LocalEngineManager)) -> Self {
        let base = tempfile::tempdir().unwrap();
        let world = Shared::default();
        let bin = base.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        locked(&world).path = bin.to_str().unwrap().to_owned();
        let mut manager = LocalEngineManager::make(
            &base.path().join("userdata"),
            Host {
                platform: "linux",
                arch: "x64",
                home: base.path().to_str().unwrap().to_owned(),
                extra_search_dirs: Vec::new(),
                cpu_model: OnceLock::from(Some("  Test CPU  ".to_owned())),
                os: Arc::new(TestOs),
            },
            Arc::new(FakeSettings(Arc::clone(&world))),
            fake_http(Arc::clone(&world)),
            fake_run_command(Arc::clone(&world)),
        );
        change(&mut manager);
        Self {
            base,
            world,
            manager: Arc::new(manager),
        }
    }

    fn install(&self, name: &str) {
        let path = self.base.path().join("bin").join(name);
        std::fs::write(&path, "").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
    }

    fn set_up(&self, setup: &Value) {
        if let Some(bins) = setup["bins"].as_array() {
            let bin = self.base.path().join("bin");
            std::fs::remove_dir_all(&bin).unwrap();
            std::fs::create_dir(&bin).unwrap();
            for name in bins {
                self.install(name.as_str().unwrap());
            }
        }
        for name in setup["cache"].as_array().into_iter().flatten() {
            let hub = self.base.path().join(".cache/huggingface/hub");
            std::fs::create_dir_all(hub.join(name.as_str().unwrap())).unwrap();
        }
        let mut world = locked(&self.world);
        if let Some(commands) = setup.get("commands") {
            world.commands = commands.clone();
        }
        if let Some(http) = setup.get("http") {
            world.http = http.clone();
        }
        if let Some(servers) = setup.get("servers") {
            world.servers = servers.as_object().unwrap().clone();
        }
    }

    /// The answer as Node's recorder masks it.
    fn mask(&self, answer: &Value) -> String {
        let base = Value::from(self.base.path().to_str().unwrap()).to_string();
        let base = base.trim_matches('"');
        let mut text = String::new();
        for (index, part) in answer.to_string().split(base).enumerate() {
            if index == 0 {
                text.push_str(part);
                continue;
            }
            let end = part.find('"').unwrap();
            text.push_str("<base>");
            text.push_str(&part[..end].replace("\\\\", "/"));
            text.push_str(&part[end..]);
        }
        text
    }
}

#[tokio::test]
async fn answers_as_node_does() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/localEngines");
    let read = |name: &str| std::fs::read_to_string(folder.join(name)).unwrap();
    let cases: Vec<Value> = serde_json::from_str(&read("cases.json")).unwrap();
    let answers = read("node.ndjson");
    let answers: Vec<Value> = (answers.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!((cases.len(), answers.len()), (60, 60));
    let fixture = Fixture::with(|_| {});
    for (case, expected) in cases.iter().zip(&answers) {
        let name = &case["name"];
        assert_eq!(name, &expected["name"]);
        if let Some(setup) = case.get("setup") {
            fixture.set_up(setup);
        }
        let (tag, payload) = (case["method"].as_str().unwrap(), &case["payload"]);
        assert!(rpc::is_valid_input(tag, payload), "{name}");
        let exit = match rpc::answer(tag, &fixture.manager, payload).await {
            Ok(mut answer) => {
                if let Some(checked_at) = answer.get_mut("checkedAt") {
                    *checked_at = "<time>".into();
                }
                json!({ "ok": answer })
            }
            Err(Failure::Fail(error)) => json!({ "err": error }),
            Err(Failure::Die(defect)) => panic!("{name}: {defect}"),
        };
        assert_eq!(fixture.mask(&exit), expected["exit"].to_string(), "{name}");
        let mut world = locked(&fixture.world);
        let mut ran = std::mem::take(&mut world.ran);
        ran.sort();
        assert_eq!(json!(ran), expected["commands"], "{name}");
        let mut requests = std::mem::take(&mut world.requests);
        requests.sort_by_key(|request| request["url"].to_string());
        assert_eq!(json!(requests), expected["requests"], "{name}");
        let updates = json!(std::mem::take(&mut world.updates));
        assert_eq!(updates, expected["updates"], "{name}");
        let refreshes = json!(std::mem::take(&mut world.refreshes));
        assert_eq!(refreshes, expected["refreshes"], "{name}");
        let file = std::fs::read_to_string(&fixture.manager.config_path).ok();
        assert_eq!(json!(file), expected["file"], "{name}");
    }
}

/// Lines 180–200: Apple's memory is the GPU's too.
#[tokio::test]
async fn unified_memory_counts_as_the_gpus() {
    for (model, name) in [
        (Some("Apple M4 Max"), "Apple M4 Max (Unified Memory)"),
        (Some("  "), "Apple Silicon (Unified Memory)"),
    ] {
        let fixture = Fixture::with(|manager| {
            manager.host.platform = "darwin";
            manager.host.arch = "arm64";
            manager.host.cpu_model = OnceLock::from(model.map(str::to_owned));
        });
        let hardware = &fixture.manager.list(false).await["hardware"];
        assert_eq!(hardware["gpuName"], name);
        assert_eq!(hardware["vramTotalBytes"], 68_719_476_736_u64);
        assert_eq!(hardware["vramUsedBytes"], 34_359_738_368_u64);
        assert_eq!(hardware["unifiedMemory"], true);
        assert!(locked(&fixture.world).ran.is_empty());
    }
}

fn shell(windows: &str, unix: &str) -> LocalEngineLaunchSpec {
    let (command, flag, line) = if cfg!(windows) {
        ("cmd", "/c", windows)
    } else {
        ("/bin/sh", "-c", unix)
    };
    LocalEngineLaunchSpec {
        command: command.to_owned(),
        args: vec![flag.to_owned(), line.to_owned()],
        env: None,
    }
}

/// A fixture whose vLLM is `build_start`'s process.
fn engine(
    start_grace: Duration,
    build_start: fn(&str, &Value) -> LocalEngineLaunchSpec,
) -> Fixture {
    let fixture = Fixture::with(|manager| {
        manager.start_grace = start_grace;
        let mut adapters = manager.adapters.iter_mut();
        let vllm = adapters.find(|adapter| adapter.kind == "vllm");
        vllm.unwrap().build_start = build_start;
    });
    fixture.install("vllm");
    fixture
}

/// The engine's PATH holds only the fixture's folder.
fn runs(_: &str, _: &Value) -> LocalEngineLaunchSpec {
    let system = std::env::var("SystemRoot").unwrap_or_default();
    let ping = format!("{system}\\System32\\ping.exe -n 60 127.0.0.1 >nul");
    shell(&ping, "exec /bin/sleep 60")
}

fn process(fixture: &Fixture) -> Arc<ManagedProcess> {
    Arc::clone(&locked(&fixture.manager.managed)["vllm"])
}

const RUNS_GRACE: Duration = Duration::from_millis(50);
/// Only as long as the engine takes to end.
const ENDS_GRACE: Duration = Duration::from_secs(120);

#[tokio::test]
async fn starts_restarts_and_stops_an_engine() {
    use LocalEngineControlAction::{Restart, Start, Stop};
    let fixture = engine(RUNS_GRACE, runs);
    let manager = &fixture.manager;
    let port = json!({ "port": 8123 });
    let started = manager.control("vllm", Start, port.as_object()).await;
    let started = started.unwrap();
    let first = process(&fixture);
    assert_eq!(started["message"], "Started vLLM on port 8123.");
    let status = &started["engine"];
    assert_eq!(status["running"], true);
    assert_eq!(status["managedByServer"], true);
    assert_eq!(status["pid"], first.pid);
    assert_eq!(status["registeredServerId"], "local-vllm");
    let spec = runs("", &Value::Null);
    let args = spec.args.join(" ");
    let line = format!("[m3] started {} {args} (pid {})", spec.command, first.pid);
    assert_eq!(status["recentLogs"][0], line);
    assert_eq!(
        manager.get_logs("vllm", Some(0))["lines"][0],
        line,
        "0 keeps every line",
    );
    assert_eq!(locked(&fixture.world).refreshes, ["local-vllm"]);

    for (action, message) in [
        (Start, "Started vLLM on port 8123."),
        (Restart, "Restarted vLLM on port 8123."),
    ] {
        let before = process(&fixture);
        let again = manager.control("vllm", action, None).await.unwrap();
        assert_eq!(again["message"], message);
        assert!(!before.scope.is_running());
        assert!(process(&fixture).scope.is_running());
    }

    let last = process(&fixture);
    let stopped = manager.control("vllm", Stop, None).await.unwrap();
    assert_eq!(stopped["message"], "Stopped vLLM.");
    assert!(!last.scope.is_running());
    assert_eq!(stopped["engine"]["running"], false);
    assert_eq!(stopped["engine"].get("pid"), None);
    assert_eq!(stopped["engine"]["recentLogs"], json!([]));
}

#[tokio::test]
async fn an_engine_that_ends_at_once_fails_with_its_last_lines() {
    let fixture = engine(ENDS_GRACE, |_, _| {
        shell(
            "echo one& echo two& echo three& echo boom>&2& exit 3",
            "echo one; echo two; echo three; echo boom >&2; exit 3",
        )
    });
    let start = LocalEngineControlAction::Start;
    let failed = fixture.manager.control("vllm", start, None).await;
    let failed = failed.unwrap_err();
    assert_eq!(failed.kind, "vllm");
    assert_eq!(failed.message.lines().count(), 4);
    // The engine keeps its logs, but did not register.
    assert!(locked(&fixture.world).refreshes.is_empty());
    let engines = fixture.manager.list(false).await;
    let engines = engines["engines"].as_array().unwrap();
    let vllm = engines.iter().find(|engine| engine["kind"] == "vllm");
    let vllm = vllm.unwrap();
    assert_eq!(vllm["lastError"], "Exited with code 3");
    assert_eq!(vllm["managedByServer"], false);
    let logs = vllm["recentLogs"].as_array().unwrap().iter();
    let mut logs: Vec<_> = logs.map(|line| line.as_str().unwrap().trim_end()).collect();
    assert!(logs.remove(0).starts_with("[m3] started "));
    // The pipes and the exit arrive in any order.
    logs.sort_unstable();
    let exited = "[m3] exited (code=3, signal=null)";
    assert_eq!(logs, [exited, "boom", "one", "three", "two"]);
    let logs = fixture.manager.get_logs("vllm", Some(2));
    assert_eq!(logs["lines"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn an_engine_that_ends_well_did_start() {
    let fixture = engine(ENDS_GRACE, |_, _| shell("exit 0", "exit 0"));
    let start = LocalEngineControlAction::Start;
    let started = fixture.manager.control("vllm", start, None).await.unwrap();
    assert_eq!(started["message"], "Started vLLM on port 8000.");
    assert_eq!(started["engine"]["running"], false);
    assert_eq!(started["engine"].get("lastError"), None);
}

#[tokio::test]
async fn an_engine_that_cannot_run_fails() {
    let fixture = engine(ENDS_GRACE, |_, _| LocalEngineLaunchSpec {
        command: "ortres-no-such-engine".to_owned(),
        args: Vec::new(),
        env: None,
    });
    let start = LocalEngineControlAction::Start;
    let failed = fixture.manager.control("vllm", start, None).await;
    assert_eq!(
        failed.unwrap_err().message,
        "Failed to spawn ortres-no-such-engine"
    );
    assert!(locked(&fixture.manager.managed).is_empty());
}

/// The layer's finalizer: no engine outlives the server that started it.
#[tokio::test]
async fn closing_ends_the_engines() {
    let fixture = engine(RUNS_GRACE, runs);
    let start = LocalEngineControlAction::Start;
    fixture.manager.control("vllm", start, None).await.unwrap();
    let process = process(&fixture);
    fixture.manager.close().await;
    assert!(!process.scope.is_running());
    assert!(locked(&fixture.manager.managed).is_empty());
}

#[tokio::test]
async fn a_control_waits_for_the_one_before_it() {
    let fixture = engine(RUNS_GRACE, runs);
    let control = |action| fixture.manager.control("vllm", action, None);
    control(LocalEngineControlAction::Start).await.unwrap();
    let running = process(&fixture);
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let mut other = Box::pin(fixture.manager.controls.with_lock("vllm", released));
    assert!(futures::poll!(&mut other).is_pending());
    let mut stopping = Box::pin(control(LocalEngineControlAction::Stop));
    assert!(futures::poll!(&mut stopping).is_pending());
    assert!(!running.killed.load(Ordering::SeqCst));
    release.send(()).unwrap();
    other.await.unwrap();
    assert_eq!(stopping.await.unwrap()["message"], "Stopped vLLM.");
}

#[tokio::test]
async fn controls_at_the_same_time_leave_what_the_last_one_asked_for() {
    use LocalEngineControlAction::{Restart, Start, Stop};
    let fixture = engine(RUNS_GRACE, runs);
    let control = |action| fixture.manager.control("vllm", action, None);
    let message = |action| match action {
        Restart => "Restarted vLLM on port 8000.",
        Start => "Started vLLM on port 8000.",
        Stop => "Stopped vLLM.",
    };
    for (one, two) in [
        (Restart, Stop),
        (Stop, Restart),
        (Restart, Restart),
        (Start, Start),
    ] {
        control(Start).await.unwrap();
        let before = process(&fixture);
        let (first, second) = futures::join!(control(one), control(two));
        assert_eq!(first.unwrap()["message"], message(one), "{one:?} {two:?}");
        assert_eq!(second.unwrap()["message"], message(two), "{one:?} {two:?}");
        assert!(!before.scope.is_running(), "{one:?} {two:?}");
        let left = locked(&fixture.manager.managed).get("vllm").cloned();
        assert_eq!(left.is_some(), two != Stop, "{one:?} {two:?}");
        assert!(left.is_none_or(|left| left.is_alive() && left.scope.is_running()));
    }
    fixture.manager.close().await;
}

#[tokio::test]
async fn close_does_not_wait_for_a_restart_and_leaves_it_nothing_to_start() {
    let fixture = engine(ENDS_GRACE, runs);
    let start = || {
        fixture
            .manager
            .control("vllm", LocalEngineControlAction::Start, None)
    };
    // Its grace is two minutes, so it holds the engine's turn until its engine ends.
    let mut slow = Box::pin(start());
    assert!(futures::poll!(&mut slow).is_pending());
    let running = process(&fixture);
    let restart = LocalEngineControlAction::Restart;
    let mut restarting = Box::pin(fixture.manager.control("vllm", restart, None));
    assert!(futures::poll!(&mut restarting).is_pending());
    fixture.manager.close().await;
    assert!(!running.scope.is_running());
    let _ = slow.await;
    assert_eq!(
        restarting.await.unwrap_err().message,
        "The server is stopping."
    );
    assert!(locked(&fixture.manager.managed).is_empty());
}

#[tokio::test]
async fn no_engine_starts_once_the_manager_closed() {
    let fixture = engine(RUNS_GRACE, runs);
    fixture.manager.close().await;
    let start = LocalEngineControlAction::Start;
    let refused = fixture.manager.control("vllm", start, None).await;
    assert_eq!(refused.unwrap_err().message, "The server is stopping.");
    assert!(locked(&fixture.manager.managed).is_empty());
}

#[tokio::test]
async fn settings_that_cannot_be_read_register_nothing() {
    let fixture = engine(RUNS_GRACE, runs);
    locked(&fixture.world).settings_fail = true;
    let start = LocalEngineControlAction::Start;
    fixture.manager.control("vllm", start, None).await.unwrap();
    let (updates, refreshes) = {
        let world = locked(&fixture.world);
        (world.updates.clone(), world.refreshes.clone())
    };
    assert!(updates.is_empty(), "{updates:?}");
    assert!(refreshes.is_empty(), "{refreshes:?}");
    fixture.manager.close().await;
}

#[tokio::test]
async fn asking_again_joins_the_work_under_way() {
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let waiting = Arc::clone(&release);
    let fixture = Fixture::with(|manager| {
        manager.run_command = Arc::new(move |command: Command| {
            let (started, waiting) = (started.clone(), Arc::clone(&waiting));
            Box::pin(async move {
                if command.args.first().is_some_and(|arg| arg == "pull") {
                    started.send(command.args).unwrap();
                    waiting.acquire().await.unwrap().forget();
                }
                CommandOutput::default()
            })
        });
    });
    fixture.install("ollama");
    let pull = || {
        let manager = Arc::clone(&fixture.manager);
        tokio::spawn(async move {
            let payload = json!({ "kind": "ollama", "action": "pull", "model": "m" });
            rpc::answer(rpc::LOCAL_ENGINES_MANAGE_MODEL, &manager, &payload).await
        })
    };
    let first = pull();
    starts.recv().await.unwrap();
    let again = pull();
    // Held by the manager, by the first request, and then by the second.
    let holders = || {
        let running = locked(&fixture.manager.running);
        running
            .values()
            .next()
            .and_then(futures::future::Shared::strong_count)
    };
    while holders() < Some(3) {
        assert!(starts.try_recv().is_err(), "a second pull ran");
        tokio::task::yield_now().await;
    }
    release.add_permits(1);
    for answered in [first, again] {
        let answer = answered.await.unwrap().unwrap();
        assert_eq!(answer["message"], "pull succeeded for m.");
    }
    assert!(starts.try_recv().is_err(), "a second pull ran");
    assert!(locked(&fixture.manager.running).is_empty());
}

#[tokio::test]
async fn stop_ends_the_engine_a_killed_server_left() {
    let left = engine(RUNS_GRACE, runs);
    let start = LocalEngineControlAction::Start;
    left.manager.control("vllm", start, None).await.unwrap();
    let process = process(&left);
    let saved = std::fs::read_to_string(&left.manager.processes_path).unwrap();

    let next = engine(RUNS_GRACE, runs);
    std::fs::create_dir_all(next.manager.processes_path.parent().unwrap()).unwrap();
    let stop = || {
        next.manager
            .control("vllm", LocalEngineControlAction::Stop, None)
    };
    // The pid now belongs to a process that started at another time.
    let mut other: Value = serde_json::from_str(&saved).unwrap();
    let started_at = other["vllm"]["startedAt"].as_u64().unwrap();
    other["vllm"]["startedAt"] = (started_at - 60).into();
    std::fs::write(&next.manager.processes_path, other.to_string()).unwrap();
    let refused = stop().await.unwrap();
    let refused = refused["message"].as_str().unwrap();
    assert!(refused.contains("running externally"), "{refused}");
    assert!(process.scope.is_running());

    std::fs::write(&next.manager.processes_path, saved).unwrap();
    assert_eq!(stop().await.unwrap()["message"], "Stopped vLLM.");
    let _ = process.scope.exit_code().await;
    assert!(!process.scope.is_running());
}

#[tokio::test]
async fn start_ends_the_engine_a_killed_server_left_before_it_starts_its_own() {
    let left = engine(RUNS_GRACE, runs);
    let start = LocalEngineControlAction::Start;
    left.manager.control("vllm", start, None).await.unwrap();
    let old = process(&left);
    let next = engine(RUNS_GRACE, runs);
    std::fs::create_dir_all(next.manager.processes_path.parent().unwrap()).unwrap();
    std::fs::copy(&left.manager.processes_path, &next.manager.processes_path).unwrap();

    next.manager.control("vllm", start, None).await.unwrap();
    let _ = old.scope.exit_code().await;
    assert!(!old.scope.is_running());
    let new = process(&next);
    assert!(new.scope.is_running());
    let saved = || -> Value {
        let saved = std::fs::read(&next.manager.processes_path).unwrap();
        serde_json::from_slice(&saved).unwrap()
    };
    assert_eq!(saved()["vllm"]["pid"], new.pid);
    next.manager.close().await;
    assert_eq!(saved(), json!({}));
}

#[tokio::test]
async fn an_engine_that_ended_by_itself_is_forgotten() {
    // The grace ends with the engine, and with it the task that forgets it.
    let fixture = engine(ENDS_GRACE, |_, _| shell("exit 0", "exit 0"));
    let start = LocalEngineControlAction::Start;
    fixture.manager.control("vllm", start, None).await.unwrap();
    let path = &fixture.manager.processes_path;
    // A process that ends before it can be looked up is never written down.
    if let Ok(saved) = std::fs::read_to_string(path) {
        assert_eq!(saved, "{}");
    }
    let mut mine = Map::new();
    mine.insert("vllm".to_owned(), json!({ "pid": 7, "startedAt": 1 }));
    let mine = Value::Object(mine).to_string();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, &mine).unwrap();
    left_behind::forget(path, "vllm", 8);
    assert_eq!(std::fs::read_to_string(path).unwrap(), mine);
    left_behind::forget(path, "vllm", 7);
    assert_eq!(std::fs::read_to_string(path).unwrap(), "{}");
}

#[tokio::test]
async fn an_engine_this_app_did_not_start_is_external() {
    let fixture = engine(RUNS_GRACE, runs);
    let models = json!({ "http://127.0.0.1:8000/v1/models": { "status": 200, "body": "" } });
    locked(&fixture.world).http = models;
    let stop = LocalEngineControlAction::Stop;
    let stopped = fixture.manager.control("vllm", stop, None).await.unwrap();
    assert_eq!(
        stopped["message"],
        "vLLM is running externally (not started by Ortres): stop it from its own service manager.",
    );
    assert_eq!(stopped["engine"]["running"], true);
    assert_eq!(stopped["engine"]["managedByServer"], false);
}

#[tokio::test]
async fn an_update_names_both_versions() {
    let fixture = engine(RUNS_GRACE, runs);
    let run = Arc::clone(&fixture.world);
    // The update command changes what `--version` prints.
    let manager = {
        let answers = fake_run_command(Arc::clone(&run));
        let host = Host {
            platform: "linux",
            arch: "x64",
            home: String::new(),
            extra_search_dirs: Vec::new(),
            cpu_model: OnceLock::new(),
            os: Arc::new(TestOs),
        };
        let state_dir = fixture.base.path().join("userdata");
        let settings = Arc::new(FakeSettings(Arc::clone(&run)));
        let http = fake_http(Arc::clone(&run));
        let updating: RunCommand = Arc::new(move |command: Command| {
            let updates = command.args.first().is_some_and(|arg| arg == "install");
            let answer = answers(command);
            if updates {
                locked(&run).commands["vllm --version"]["stdout"] = "0.7.0".into();
            }
            answer
        });
        LocalEngineManager::make(&state_dir, host, settings, http, updating)
    };
    for (version, message) in [
        ("0.6.1", "Updated vLLM from 0.6.1 to 0.7.0."),
        ("", "Updated vLLM from unknown to 0.7.0."),
    ] {
        locked(&fixture.world).commands = json!({
            "vllm --version": { "code": 0, "stdout": version, "stderr": "" },
            "*": { "code": 0, "stdout": "", "stderr": "" },
        });
        let updated = manager.update("vllm").await.unwrap();
        assert_eq!(updated["message"], message);
        assert_eq!(updated["newVersion"], "0.7.0");
    }
}

#[tokio::test]
async fn saved_configurations_survive_a_restart() {
    let fixture = Fixture::with(|_| {});
    let config = json!({ "port": 9000 });
    let config = config.as_object().unwrap();
    fixture.manager.save_config("omega", config).await;
    let path = &fixture.manager.config_path;
    assert_eq!(
        load_saved_configs_from_disk(path)["omega"],
        json!({ "port": 9000 })
    );
    for broken in ["[1]", "null", "{"] {
        std::fs::write(path, broken).unwrap();
        assert!(load_saved_configs_from_disk(path).is_empty());
    }
}

#[tokio::test]
async fn an_empty_lm_studio_id_is_left_out() {
    let fixture = Fixture::with(|_| {});
    fixture.install("lms");
    let list = r#"[{"modelKey":"","path":"x"},{"modelKey":"a","sizeBytes":5.0}]"#;
    locked(&fixture.world).commands = json!({
        "lms ls --json": { "code": 0, "stdout": list, "stderr": "" },
        "*": { "code": 0, "stdout": "", "stderr": "" },
    });
    let load = LocalEngineModelAction::Load;
    let loaded = fixture.manager.manage_model("lm-studio", load, "a").await;
    let models = &loaded.unwrap()["engine"]["localModels"];
    assert_eq!(models.as_array().unwrap().len(), 1);
    assert_eq!(models[0]["id"], "a");
}

#[tokio::test]
async fn trims_and_drops_as_the_contract_does() {
    let fixture = Fixture::with(|_| {});
    let payload = json!({
        "kind": "vllm",
        "launchConfig": {
            "extra": 1,
            "memoryLimitGb": 24.0,
            "host": " ::1 ",
            "model": " m ",
            "port": 8001.0,
        },
    });
    let tag = rpc::LOCAL_ENGINES_SAVE_CONFIG;
    rpc::answer(tag, &fixture.manager, &payload).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(&fixture.manager.config_path).unwrap(),
        r#"{"vllm":{"port":8001,"host":"::1","model":" m ","memoryLimitGb":24}}"#,
    );
}

#[test]
fn only_inputs_the_contract_refuses_go_to_node() {
    let refused = [
        ("localEngines.list", json!(null)),
        ("localEngines.list", json!({ "fresh": "yes" })),
        (
            "localEngines.control",
            json!({ "kind": "nope", "action": "start" }),
        ),
        (
            "localEngines.control",
            json!({ "kind": "omega", "action": "pull" }),
        ),
        (
            "localEngines.control",
            json!({ "kind": "omega", "action": "start", "launchConfig": null }),
        ),
        ("localEngines.update", json!({})),
        (
            "localEngines.manageModel",
            json!({ "kind": "ollama", "action": "pull", "model": "  " }),
        ),
        ("localEngines.saveConfig", json!({ "kind": "omega" })),
        (
            "localEngines.getLogs",
            json!({ "kind": "omega", "limit": -1 }),
        ),
        (
            "localEngines.getLogs",
            json!({ "kind": "omega", "limit": 1.5 }),
        ),
    ];
    for (tag, payload) in refused {
        assert!(!rpc::is_valid_input(tag, &payload), "{tag} {payload}");
    }
    let refused = [
        json!({ "port": -1 }),
        json!({ "port": 1.5 }),
        json!({ "port": 9_007_199_254_740_992_u64 }),
        json!({ "host": " " }),
        json!({ "kvCacheQuant": "q2" }),
        json!({ "memoryLimitGb": "8" }),
        json!({ "autoRegister": 1 }),
        json!({ "model": null }),
    ];
    for launch_config in refused {
        let payload = json!({ "kind": "omega", "launchConfig": launch_config });
        assert!(
            !rpc::is_valid_input("localEngines.saveConfig", &payload),
            "{payload}"
        );
    }
    let every_field = json!({
        "port": 1, "host": "a", "model": "", "contextLength": 0, "gpuLayers": 999,
        "kvCacheQuant": "fp8", "memoryLimitGb": -1e300, "parallelSlots": 4,
        "flashAttention": false, "extraArgs": "", "autoRegister": true,
    });
    for kind in [
        "ollama",
        "llama-cpp",
        "mlx",
        "lm-studio",
        "vllm",
        "sglang",
        "omega",
    ] {
        let payload = json!({ "kind": kind, "action": "start", "launchConfig": every_field });
        assert!(rpc::is_valid_input("localEngines.control", &payload));
    }
}
