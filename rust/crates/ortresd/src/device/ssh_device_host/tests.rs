//! Port of `apps/server/src/device/SshDeviceHost.test.ts`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use pretty_assertions::assert_eq;
use tokio::sync::{Notify, oneshot, watch};

use super::unhealthy::make;
use super::*;
use crate::device::device_host::DeviceHost;
use crate::device::device_hub_operations::HttpClientResponse;
use crate::device::local_device_host::scope::SystemClock;

/// What a fake ssh process printed and returned.
struct Reply {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

fn reply(stdout: impl Into<String>) -> Reply {
    Reply {
        stdout: stdout.into(),
        stderr: String::new(),
        exit_code: 0,
    }
}

type Respond = Arc<dyn Fn(&[String], &str) -> Reply + Send + Sync>;

/// Answers commands with `respond` (arguments, stdin) and keeps forwards open until dropped.
struct FakeSsh {
    respond: Respond,
    forwards: Arc<AtomicUsize>,
    forward_args: Mutex<Vec<Vec<String>>>,
    command_args: Mutex<Vec<Vec<String>>>,
    fail_next_forward: AtomicBool,
    on_forward: Arc<dyn Fn(usize) + Send + Sync>,
}

impl FakeSsh {
    fn new(respond: Respond) -> Self {
        Self {
            respond,
            forwards: Arc::default(),
            forward_args: Mutex::default(),
            command_args: Mutex::default(),
            fail_next_forward: AtomicBool::new(false),
            on_forward: Arc::new(|_| {}),
        }
    }

    fn open_forwards(&self) -> usize {
        self.forwards.load(Ordering::SeqCst)
    }

    fn forward_spawns(&self) -> usize {
        lock(&self.forward_args).len()
    }
}

impl ChildProcessSpawner for FakeSsh {
    fn spawn(
        &self,
        _command: String,
        args: Vec<String>,
        _cwd: Option<String>,
        _env: Option<HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        if args.iter().any(|arg| arg == "-L") {
            let spawns = {
                let mut forward_args = lock(&self.forward_args);
                forward_args.push(args);
                forward_args.len()
            };
            if self.fail_next_forward.swap(false, Ordering::SeqCst) {
                return Box::pin(async { Err(json!({ "message": "Port already bound" })) });
            }
            (self.on_forward)(spawns);
            self.forwards.fetch_add(1, Ordering::SeqCst);
            let forward = FakeForward {
                open: Arc::clone(&self.forwards),
                exited: watch::channel(false).0,
            };
            return Box::pin(async move { Ok(Arc::new(forward) as Arc<dyn ChildProcessHandle>) });
        }
        lock(&self.command_args).push(args.clone());
        let (answer, answered) = oneshot::channel();
        let command = FakeCommand {
            args,
            respond: Arc::clone(&self.respond),
            answer: Mutex::new(Some(answer)),
            stdout: Mutex::new(Some(answered)),
            stderr: watch::channel(None).0,
        };
        Box::pin(async move { Ok(Arc::new(command) as Arc<dyn ChildProcessHandle>) })
    }
}

struct FakeForward {
    open: Arc<AtomicUsize>,
    exited: watch::Sender<bool>,
}

impl Drop for FakeForward {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ChildProcessHandle for FakeForward {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        futures::stream::empty().boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        futures::stream::empty().boxed()
    }

    fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        panic!("Writing to a forward would end its stdin");
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let mut exited = self.exited.subscribe();
        Box::pin(async move {
            // The sender goes with the forward.
            let _ = exited.wait_for(|exited| *exited).await;
            Ok(0)
        })
    }
}

struct FakeCommand {
    args: Vec<String>,
    respond: Respond,
    answer: Mutex<Option<oneshot::Sender<String>>>,
    stdout: Mutex<Option<oneshot::Receiver<String>>>,
    stderr: watch::Sender<Option<(String, i32)>>,
}

impl ChildProcessHandle for FakeCommand {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        let answered = lock(&self.stdout).take().unwrap();
        futures::stream::once(async move { Ok(answered.await.unwrap().into_bytes()) }).boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        let mut answered = self.stderr.subscribe();
        futures::stream::once(async move {
            let answer = answered.wait_for(Option::is_some).await.unwrap().clone();
            Ok(answer.unwrap().0.into_bytes())
        })
        .boxed()
    }

    fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        let reply = (self.respond)(&self.args, &String::from_utf8(input).unwrap());
        self.stderr
            .send_replace(Some((reply.stderr, reply.exit_code)));
        let _ = lock(&self.answer).take().unwrap().send(reply.stdout);
        Box::pin(async { Ok(()) })
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let mut answered = self.stderr.subscribe();
        Box::pin(async move {
            let answer = answered.wait_for(Option::is_some).await.unwrap().clone();
            Ok(answer.unwrap().1)
        })
    }
}

/// The value of `const <name> = "…"` in the bootstrap script.
fn script_const(script: &str, name: &str) -> String {
    let start = format!("const {name} = \"");
    script
        .split_once(&start)
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(value, _)| value.to_string())
        .unwrap_or_default()
}

fn started() -> Value {
    json!({
        "nodePath": "/node",
        "platforms": [{ "platform": "ios", "available": true }],
        "hubPort": 1234,
        "hubToken": "hub-token",
        "helpers": { "serveSimAxSettings": null, "serveSimCli": null },
    })
}

fn config() -> SshDeviceHostConfig {
    serde_json::from_value(json!({
        "kind": "ssh",
        "id": "test",
        "label": "Test",
        "target": "test.example",
    }))
    .unwrap()
}

fn services(home: &tempfile::TempDir, ssh: &Arc<FakeSsh>) -> SshServices {
    let state_dir = home.path().join("userdata");
    SshServices {
        platform: "linux".to_string(),
        environment_id_path: state_dir.join("environment-id"),
        state_dir: state_dir.to_string_lossy().into_owned(),
        spawner: Arc::clone(ssh) as Arc<dyn ChildProcessSpawner>,
    }
}

fn response(body: &str) -> HttpClientResponse {
    HttpClientResponse {
        status: 200,
        body: body.as_bytes().to_vec(),
    }
}

fn options(services: SshServices, http: HttpClientFn) -> SshDeviceHostOptions {
    let readiness = Arc::clone(&http);
    SshDeviceHostOptions {
        services,
        http,
        wait_for_http_ready: Arc::new(move |base_url, path, _timeout_ms| {
            let request =
                crate::device::local_device_host::scope::get_request(format!("{base_url}{path}"));
            let response = readiness(request);
            Box::pin(async move {
                response
                    .await
                    .map(|_| ())
                    .map_err(|error| json!(error.to_string()))
            })
        }),
        release_agent_device_session: Arc::new(|_, _| Box::pin(async { Ok(()) })),
        clock: Arc::new(SystemClock),
        on_ready: Arc::new(|_| Box::pin(async { Ok(()) })),
        on_status: Arc::new(|_, _| Box::pin(async {})),
    }
}

fn answering_http() -> HttpClientFn {
    Arc::new(|_| Box::pin(async { Ok(response("ok")) }))
}

fn no_phase() -> PhaseCallback {
    Arc::new(|_, _| Box::pin(async {}))
}

#[tokio::test]
async fn preserves_installed_status_after_probes_and_cleans_failed_agent_activation() {
    let home = tempfile::tempdir().unwrap();
    let modes = Arc::new(Mutex::new(Vec::<String>::new()));
    let owners = Arc::new(Mutex::new(Vec::<String>::new()));
    let ssh = Arc::new({
        let (modes, owners) = (Arc::clone(&modes), Arc::clone(&owners));
        FakeSsh::new(Arc::new(move |_, script| {
            let mode = script_const(script, "mode");
            lock(&modes).push(mode.clone());
            if mode.is_empty() {
                return Reply {
                    stdout: format!(
                        "{}PANIC: emulator SDK is broken\n",
                        "verbose-prefix ".repeat(400)
                    ),
                    stderr: String::new(),
                    exit_code: 1,
                };
            }
            lock(&owners).push(script_const(script, "owner"));
            let mut output = started();
            if mode == "agent-start" {
                output["daemonPort"] = json!(1235);
                output["token"] = json!("fixture");
                output["entryPath"] = json!("/agent.mjs");
            }
            reply(output.to_string())
        }))
    });
    ssh.fail_next_forward.store(true, Ordering::SeqCst);
    let reject_config = Arc::new(AtomicBool::new(true));
    let releases = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut options = options(services(&home, &ssh), answering_http());
    options.on_ready = {
        let reject_config = Arc::clone(&reject_config);
        Arc::new(move |_| {
            let rejected = reject_config.load(Ordering::SeqCst);
            Box::pin(async move {
                if rejected {
                    return Err(DeviceHostError {
                        host_id: "test".to_string(),
                        step: "configuring agent access".to_string(),
                        cause: json!({ "message": "fixture failure" }),
                    });
                }
                Ok(())
            })
        })
    };
    options.release_agent_device_session = {
        let releases = Arc::clone(&releases);
        Arc::new(move |endpoint, session| {
            assert_eq!(session, "t3-session");
            lock(&releases).push(format!("Bearer {}", endpoint.token));
            Box::pin(async { Ok(()) })
        })
    };
    let host = make(config(), options);
    host.ensure_ready(no_phase()).await.unwrap();
    probe(&services(&home, &ssh), &config(), None)
        .await
        .unwrap();
    {
        let owners = lock(&owners);
        assert!(owners.iter().all(|owner| *owner == owners[0]));
        assert_eq!(owners[0].len(), 24);
        assert!(
            owners[0]
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        );
    }
    assert_eq!(ssh.open_forwards(), 1);
    assert_eq!(
        lock(&modes).iter().filter(|mode| *mode == "start").count(),
        2
    );
    let ready = host.current().await.unwrap();
    let failed = ready
        .run("emulator", vec!["-list-avds".to_string()], None)
        .await
        .unwrap();
    assert_eq!(failed["code"], 1);
    let (stdout, stderr) = (
        failed["stdout"].as_str().unwrap(),
        failed["stderr"].as_str().unwrap(),
    );
    assert!(stdout.starts_with("[truncated]"));
    assert_eq!(stderr, stdout.trim());
    assert!(stderr.ends_with("PANIC: emulator SDK is broken"));
    host.platform_availability("ios").await;
    assert_eq!(host.summary().await.unwrap()["hubInstalled"], true);
    assert!(host.ensure_agent_ready(no_phase()).await.is_err());
    assert_eq!(ssh.open_forwards(), 0);
    assert_eq!(lock(&modes).last().unwrap(), "stop-agent");
    assert!(host.current().await.is_none());
    reject_config.store(false, Ordering::SeqCst);
    host.ensure_agent_ready(no_phase()).await.unwrap();
    host.platform_availability("ios").await;
    assert_eq!(host.summary().await.unwrap()["agentDeviceInstalled"], true);
    // Close releases agent sessions through the forwarded daemon.
    let agent_ready = host.current().await.unwrap();
    agent_ready
        .release_agent_session("t3-session", "device")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(*lock(&releases), ["Bearer fixture"]);
    host.stop_agent().await;
    assert_eq!(ssh.open_forwards(), 1);
    let multiplexing_off = ["ControlMaster=no", "ControlPath=none", "ControlPersist=no"];
    {
        let forward_args = lock(&ssh.forward_args);
        assert!(!forward_args.is_empty());
        for args in forward_args.iter() {
            for option in multiplexing_off {
                let index = args.iter().position(|arg| arg == option).unwrap();
                assert_eq!(args[index - 1], "-o");
            }
            // The tunnel lives only as long as the server holds the write end of its stdin.
            assert!(!args.contains(&"-N".to_string()));
            let target = args.iter().position(|arg| arg == "test.example").unwrap();
            assert_eq!(args[target + 1..], ["sh", "-c", "'exec cat >/dev/null'"]);
        }
        assert_eq!(forward_spawner().stdin, StdioOption::Pipe);
        let command_args = lock(&ssh.command_args);
        assert!(!command_args.is_empty());
        for args in command_args.iter() {
            for option in multiplexing_off {
                assert!(!args.contains(&option.to_string()));
            }
        }
    }
    host.stop().await;
    assert_eq!(ssh.open_forwards(), 0);
}

async fn interrupt<T: Send + 'static>(task: tokio::task::JoinHandle<T>) {
    task.abort();
    assert!(task.await.err().unwrap().is_cancelled());
}

fn ensure_ready(host: &DeviceHost) -> tokio::task::JoinHandle<bool> {
    let host = host.clone();
    tokio::spawn(async move { host.ensure_ready(no_phase()).await.is_ok() })
}

#[tokio::test]
async fn releases_the_forward_of_a_bootstrap_interrupted_before_its_hub_answered() {
    let home = tempfile::tempdir().unwrap();
    let ssh = Arc::new(FakeSsh::new(Arc::new(|_, _| reply(started().to_string()))));
    let hold_readiness = Arc::new(AtomicBool::new(true));
    let probing = Arc::new(Notify::new());
    let http: HttpClientFn = {
        let (hold, probing) = (Arc::clone(&hold_readiness), Arc::clone(&probing));
        Arc::new(move |_| {
            let (hold, probing) = (hold.load(Ordering::SeqCst), Arc::clone(&probing));
            Box::pin(async move {
                if hold {
                    probing.notify_one();
                    std::future::pending::<()>().await;
                }
                Ok(response("ok"))
            })
        })
    };
    let hold_ready_status = Arc::new(AtomicBool::new(false));
    let publishing = Arc::new(Notify::new());
    let mut options = options(services(&home, &ssh), http);
    options.on_status = {
        let (hold, publishing) = (Arc::clone(&hold_ready_status), Arc::clone(&publishing));
        Arc::new(move |status, _| {
            let hold = status == "ready" && hold.load(Ordering::SeqCst);
            let publishing = Arc::clone(&publishing);
            Box::pin(async move {
                if hold {
                    publishing.notify_one();
                    std::future::pending::<()>().await;
                }
            })
        })
    };
    let host = make(config(), options);
    let first = ensure_ready(&host);
    probing.notified().await;
    interrupt(first).await;
    assert_eq!(ssh.open_forwards(), 0);
    hold_readiness.store(false, Ordering::SeqCst);
    host.ensure_ready(no_phase()).await.unwrap();
    host.stop().await;
    assert_eq!(ssh.open_forwards(), 0);
    hold_ready_status.store(true, Ordering::SeqCst);
    let second = ensure_ready(&host);
    publishing.notified().await;
    interrupt(second).await;
    hold_ready_status.store(false, Ordering::SeqCst);
    host.ensure_ready(no_phase()).await.unwrap();
    assert_eq!(ssh.open_forwards(), 1);
    host.stop().await;
    assert_eq!(ssh.open_forwards(), 0);
}

async fn android_names(ready: &DeviceHostReady) -> Vec<String> {
    let list = ready.devices.list().await.unwrap();
    list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|device| device["platform"] == "android")
        .map(|device| device["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn lists_android_devices_without_probing_the_host_again_once_it_reports_android() {
    let home = tempfile::tempdir().unwrap();
    let modes = Arc::new(Mutex::new(Vec::<String>::new()));
    let android_installed = Arc::new(AtomicBool::new(false));
    let ssh = Arc::new({
        let (modes, android) = (Arc::clone(&modes), Arc::clone(&android_installed));
        FakeSsh::new(Arc::new(move |_, script| {
            let mode = script_const(script, "mode");
            lock(&modes).push(mode.clone());
            if mode.is_empty() {
                return reply("Pixel_8\n");
            }
            let mut output = started();
            output["platforms"] = json!([
                { "platform": "ios", "available": true },
                { "platform": "android", "available": android.load(Ordering::SeqCst) },
            ]);
            reply(output.to_string())
        }))
    });
    let http: HttpClientFn = Arc::new(|request| {
        let body = if request.url.ends_with("/api/devices") {
            r#"{"simulators":[],"emulators":[]}"#
        } else {
            "ok"
        };
        Box::pin(async move { Ok(response(body)) })
    });
    let host = make(config(), options(services(&home, &ssh), http));
    let ready = host.ensure_ready(no_phase()).await.unwrap();
    let take_modes = || std::mem::take(&mut *lock(&modes));
    let none: [&str; 0] = [];
    take_modes();

    assert_eq!(android_names(&ready).await, none);
    assert_eq!(take_modes(), ["probe"]);
    assert_eq!(android_names(&ready).await, none);
    assert_eq!(take_modes(), ["probe"]);

    // The SDK appears after connecting, so the next listing still probes the host.
    android_installed.store(true, Ordering::SeqCst);
    assert_eq!(android_names(&ready).await, ["Pixel_8"]);
    assert_eq!(take_modes(), ["probe", ""]);

    // Android is now known to be available, so listing only runs `emulator -list-avds`.
    assert_eq!(android_names(&ready).await, ["Pixel_8"]);
    assert_eq!(take_modes(), [""]);

    android_installed.store(false, Ordering::SeqCst);
    assert_eq!(
        host.platform_availability("android").await["available"],
        false
    );
    assert_eq!(take_modes(), ["probe"]);
    assert_eq!(android_names(&ready).await, none);
    assert_eq!(take_modes(), ["probe"]);

    android_installed.store(true, Ordering::SeqCst);
    host.inspect().await.unwrap().unwrap();
    assert_eq!(take_modes(), ["probe"]);
    assert_eq!(android_names(&ready).await, ["Pixel_8"]);
    assert_eq!(take_modes(), [""]);
    host.stop().await;
}

/// Effect's `TestClock`: time moves only through `adjust`.
#[derive(Default)]
struct TestClock {
    state: Mutex<(Duration, Vec<(Duration, oneshot::Sender<()>)>)>,
}

impl DeviceClock for TestClock {
    fn now_ms(&self) -> i64 {
        i64::try_from(lock(&self.state).0.as_millis()).unwrap()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let (wake, woken) = oneshot::channel();
        let mut state = lock(&self.state);
        let deadline = state.0 + duration;
        state.1.push((deadline, wake));
        Box::pin(async move {
            let _ = woken.await;
        })
    }
}

impl TestClock {
    async fn adjust(&self, duration: Duration) {
        let target = lock(&self.state).0 + duration;
        loop {
            // The fakes never wait for I/O, so every task blocks on this clock within a few polls.
            for _ in 0..200 {
                tokio::task::yield_now().await;
            }
            let mut state = lock(&self.state);
            state.1.retain(|(_, wake)| !wake.is_closed());
            let next = state.1.iter().map(|(deadline, _)| *deadline).min();
            let Some(next) = next.filter(|next| *next <= target) else {
                state.0 = target;
                return;
            };
            state.0 = next;
            let (due, waiting) = std::mem::take(&mut state.1)
                .into_iter()
                .partition(|(deadline, _)| *deadline <= next);
            state.1 = waiting;
            let due: Vec<(Duration, oneshot::Sender<()>)> = due;
            for (_, wake) in due {
                let _ = wake.send(());
            }
        }
    }
}

#[tokio::test]
async fn keeps_the_forward_through_slow_probes_and_reconnects_once_the_hub_stays_down() {
    let home = tempfile::tempdir().unwrap();
    let hub_answers = Arc::new(AtomicBool::new(true));
    let mut ssh = FakeSsh::new(Arc::new(|_, _| reply(started().to_string())));
    ssh.on_forward = {
        let hub_answers = Arc::clone(&hub_answers);
        Arc::new(move |spawns| {
            // A fresh forward reaches a working hub again.
            if spawns > 1 {
                hub_answers.store(true, Ordering::SeqCst);
            }
        })
    };
    let ssh = Arc::new(ssh);
    let http: HttpClientFn = {
        let hub_answers = Arc::clone(&hub_answers);
        Arc::new(move |_| {
            let answers = hub_answers.load(Ordering::SeqCst);
            Box::pin(async move {
                if !answers {
                    std::future::pending::<()>().await;
                }
                Ok(response("ok"))
            })
        })
    };
    let clock = Arc::new(TestClock::default());
    let mut options = options(services(&home, &ssh), http);
    options.clock = Arc::clone(&clock) as Arc<dyn DeviceClock>;
    let host = make(config(), options);
    host.ensure_ready(no_phase()).await.unwrap();
    assert_eq!(ssh.forward_spawns(), 1);

    // A loaded host can miss a probe or two without being gone; the forward stays up.
    hub_answers.store(false, Ordering::SeqCst);
    clock.adjust(Duration::from_secs(30)).await;
    hub_answers.store(true, Ordering::SeqCst);
    clock.adjust(Duration::from_secs(120)).await;
    assert_eq!(ssh.forward_spawns(), 1);

    // A hub that keeps missing probes is still replaced.
    hub_answers.store(false, Ordering::SeqCst);
    // Recovery reset the miss count, so two new misses do not reconnect yet.
    clock.adjust(Duration::from_secs(30)).await;
    assert_eq!(ssh.forward_spawns(), 1);
    clock.adjust(Duration::from_secs(30)).await;
    assert_eq!(ssh.forward_spawns(), 2);
    host.stop().await;
}

struct ProbeFailure {
    name: &'static str,
    exit_code: i32,
    stderr: &'static str,
    shell_echo: &'static str,
    node_platform: Option<&'static str>,
    windows: bool,
    connect: Option<(&'static str, &'static str)>,
}

const CHANGED_HOST_KEY: &str = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\nIT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\nHost key verification failed.\n";

const PROBE_FAILURES: [ProbeFailure; 13] = [
    ProbeFailure {
        name: "a Windows PowerShell login shell",
        exit_code: 1,
        stderr: "sh : The term 'sh' is not recognized as the name of a cmdlet\r\n",
        shell_echo: "%OS%\r\nWindows_NT\r\n",
        node_platform: None,
        windows: true,
        connect: None,
    },
    ProbeFailure {
        name: "a Windows cmd login shell",
        exit_code: 1,
        stderr: "'sh' is not recognized as an internal or external command,\r\n",
        shell_echo: "Windows_NT $env:OS\r\n",
        node_platform: None,
        windows: true,
        connect: None,
    },
    ProbeFailure {
        name: "a Windows cmd login shell returning 9009",
        exit_code: 9009,
        stderr: "'sh' is not recognized as an internal or external command,\r\n",
        shell_echo: "Windows_NT $env:OS\r\n",
        node_platform: None,
        windows: true,
        connect: None,
    },
    ProbeFailure {
        name: "a Windows Git Bash login shell without a spawnable npm",
        exit_code: 1,
        stderr: "npm is missing from the non-interactive SSH PATH\n",
        shell_echo: "%OS% :OS\n",
        node_platform: Some("win32"),
        windows: true,
        connect: None,
    },
    ProbeFailure {
        name: "a Linux host without npm",
        exit_code: 1,
        stderr: "npm is missing from the non-interactive SSH PATH\n",
        shell_echo: "%OS% :OS\n",
        node_platform: Some("linux"),
        windows: false,
        connect: None,
    },
    ProbeFailure {
        name: "a POSIX host without Node",
        exit_code: 1,
        stderr: "Node is missing from the non-interactive SSH PATH\n",
        shell_echo: "%OS% :OS\n",
        node_platform: None,
        windows: false,
        connect: None,
    },
    ProbeFailure {
        name: "an unrecognized SSH failure",
        exit_code: 255,
        stderr: "Connection refused\n",
        shell_echo: "Windows_NT\n",
        node_platform: Some("win32"),
        windows: false,
        connect: None,
    },
    ProbeFailure {
        name: "a ProxyCommand permission error",
        exit_code: 255,
        stderr: "bash: /usr/local/bin/proxy: Permission denied\n",
        shell_echo: "",
        node_platform: None,
        windows: false,
        connect: None,
    },
    ProbeFailure {
        name: "an untrusted host key",
        exit_code: 255,
        stderr: "Host key verification failed.\r\n",
        shell_echo: "Windows_NT\n",
        node_platform: Some("win32"),
        windows: false,
        connect: Some(("host_key_unknown", "Host key verification failed.")),
    },
    ProbeFailure {
        name: "a changed host key",
        exit_code: 255,
        stderr: CHANGED_HOST_KEY,
        shell_echo: "",
        node_platform: None,
        windows: false,
        connect: Some((
            "host_key_changed",
            "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
        )),
    },
    ProbeFailure {
        name: "a rejected login",
        exit_code: 255,
        stderr: "me@test.example: Permission denied (publickey).\n",
        shell_echo: "",
        node_platform: None,
        windows: false,
        connect: Some(("auth", "me@test.example: Permission denied (publickey).")),
    },
    ProbeFailure {
        name: "an unresolvable host name",
        exit_code: 255,
        stderr: "ssh: Could not resolve hostname test.example: Name or service not known\n",
        shell_echo: "",
        node_platform: None,
        windows: false,
        connect: Some((
            "resolve",
            "ssh: Could not resolve hostname test.example: Name or service not known",
        )),
    },
    ProbeFailure {
        name: "a refused connection",
        exit_code: 255,
        stderr: "ssh: connect to host test.example port 22: Connection refused\n",
        shell_echo: "",
        node_platform: None,
        windows: false,
        connect: Some((
            "connect",
            "ssh: connect to host test.example port 22: Connection refused",
        )),
    },
];

#[tokio::test]
async fn probe_failures_keep_the_ssh_cause() {
    for case in PROBE_FAILURES {
        let name = case.name;
        let home = tempfile::tempdir().unwrap();
        let shell_checks = Arc::new(Mutex::new(Vec::<String>::new()));
        let ssh = Arc::new({
            let shell_checks = Arc::clone(&shell_checks);
            FakeSsh::new(Arc::new(move |args, _| {
                let target = args.iter().position(|arg| arg == "test.example").unwrap();
                let remote = args[target + 1..].join(" ");
                match remote.as_str() {
                    "echo %OS% $env:OS" => {
                        lock(&shell_checks).push(remote);
                        reply(case.shell_echo)
                    }
                    "node -p process.platform" => {
                        lock(&shell_checks).push(remote);
                        Reply {
                            exit_code: i32::from(case.node_platform.is_none()),
                            ..reply(format!("{}\n", case.node_platform.unwrap_or_default()))
                        }
                    }
                    _ => Reply {
                        stdout: String::new(),
                        stderr: case.stderr.to_string(),
                        exit_code: case.exit_code,
                    },
                }
            }))
        });
        let failure = probe(&services(&home, &ssh), &config(), None)
            .await
            .unwrap_err();
        assert_eq!(failure.step, "probe", "{name}");
        let mut cause = &failure.cause;
        assert_eq!(is_ssh_windows_host_error(cause), case.windows, "{name}");
        assert_eq!(
            is_ssh_connect_error(cause),
            case.connect.is_some(),
            "{name}"
        );
        if let Some((reason, detail)) = case.connect {
            assert_eq!(cause["reason"], reason, "{name}");
            assert_eq!(cause["detail"], detail, "{name}");
            assert_eq!(cause["target"], "test.example", "{name}");
        }
        if case.windows || case.connect.is_some() {
            cause = &cause["cause"];
        }
        assert_eq!(cause["_tag"], "SshCommandError", "{name}");
        assert_eq!(cause["exitCode"], case.exit_code, "{name}");
        assert_eq!(cause["stderr"], case.stderr, "{name}");
        // A transport failure has no remote shell to ask.
        if case.exit_code == 255 {
            assert!(lock(&shell_checks).is_empty(), "{name}");
        }
    }
}
