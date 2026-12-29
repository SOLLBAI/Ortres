//! The cases of `apps/server/src/device/DeviceService.test.ts` on the live service, and what they
//! leave out of `make`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use futures::future::{BoxFuture, FutureExt as _, ready};
use futures::stream::BoxStream;
use ortres_shared::node_runtime::HostProcess;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::DeviceService;
use super::make::{DeviceServiceServices, LiveDeviceService, configured_hosts, make, state_stream};
use super::test_hosts::{Command, Commands, in_time, output, ready_host, steady_host, summary};
use crate::device::agent_device_target::{agent_device_config_path, agent_device_session};
use crate::device::device_host::{DeviceHost, DeviceOperations};
use crate::device::expo_api::{self, HttpClientResponse};
use crate::device::local_device_host::scope;
use crate::device::ssh_device_host::{SshDeviceHostConfig, SshServices, SshWindowsHostError};
use crate::device_eas_account::tests::golden_cases;
use crate::device_eas_account::{self, DEVICE_EAS_ACCOUNT};
use crate::device_simlock_identity::{self, DEVICE_SIMLOCK_IDENTITY, gateway_http};
use crate::device_test_host::DeviceTestHost;
use crate::process_runner::{self, ChildProcessHandle, ChildProcessSpawner};
use crate::server_secret_resolver;

struct Finished {
    stdout: String,
    stderr: String,
    exit_code: i32,
}

impl ChildProcessHandle for Finished {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        futures::stream::iter([Ok(self.stdout.clone().into_bytes())]).boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        futures::stream::iter([Ok(self.stderr.clone().into_bytes())]).boxed()
    }

    fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        ready(Ok(())).boxed()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        ready(Ok(self.exit_code)).boxed()
    }
}

/// Answers a command with its exit code, stdout and stderr, or why it did not start.
type Answer = Box<dyn Fn(&str, &[String]) -> Result<Command, Value> + Send + Sync>;

struct Spawner(Answer);

impl ChildProcessSpawner for Spawner {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        _cwd: Option<String>,
        _env: Option<HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let answer = (self.0)(&command, &args);
        let handle = answer.map(|(exit_code, stdout, stderr)| {
            Arc::new(Finished {
                stdout,
                stderr,
                exit_code,
            }) as Arc<dyn ChildProcessHandle>
        });
        ready(handle).boxed()
    }
}

fn spawner(
    answer: impl Fn(&str, &[String]) -> Result<Command, Value> + Send + Sync + 'static,
) -> Arc<dyn ChildProcessSpawner> {
    Arc::new(Spawner(Box::new(answer)))
}

pub(super) fn no_devices() -> DeviceOperations {
    DeviceOperations {
        list: Arc::new(|| Box::pin(async { panic!("Unexpected listing") })),
        boot: Arc::new(|_, _| Box::pin(async { panic!("Unexpected boot") })),
        attach: Arc::new(|_| Box::pin(async { panic!("Unexpected attach") })),
        shutdown: Arc::new(|_| Box::pin(async { panic!("Unexpected shutdown") })),
        screenshot: Arc::new(|_| Box::pin(async { panic!("Unexpected screenshot") })),
        agent_endpoint: None,
        ends_devices: false,
    }
}

fn host(id: &str, kind: &str) -> DeviceHost {
    let commands: Commands = Arc::new(|_, _| output(0, "", ""));
    let summary = summary(id, kind, "Test server", &[]);
    steady_host(
        id,
        "This machine",
        summary,
        ready_host(no_devices(), commands),
    )
}

/// The live service's surroundings: nothing in them starts a program or reaches the network.
pub(super) fn services(state_dir: &Path, settings: Value) -> DeviceServiceServices {
    let unexpected = || spawner(|command, _| panic!("Unexpected command: {command}"));
    let settings = Arc::new(Mutex::new(settings));
    let state = state_dir.to_string_lossy().into_owned();
    DeviceServiceServices {
        local_host: host("local", "local"),
        base_dir: state.clone(),
        state_dir: state_dir.to_path_buf(),
        process: HostProcess {
            executable_path: "node-fixture".to_owned(),
            is_executable: false,
            arguments: Vec::new(),
            platform: "linux".to_owned(),
            environment: HashMap::new(),
        },
        own_launcher: None,
        home: state.clone(),
        runner: Arc::new(process_runner::make(
            unexpected(),
            "linux",
            HashMap::new(),
            None,
        )),
        get_settings: Arc::new(move || ready(Ok(settings.lock().unwrap().clone())).boxed()),
        update_settings: Arc::new(|_| Box::pin(async { panic!("Unexpected settings change") })),
        settings_changes: futures::stream::pending().boxed(),
        secrets: Arc::new(server_secret_resolver::make(Vec::new(), HashMap::new)),
        ssh: DeviceTestHost {
            ssh: SshServices {
                platform: "linux".to_owned(),
                environment_id_path: state_dir.join("environment-id"),
                state_dir: state,
                spawner: unexpected(),
            },
            local_addresses: Arc::new(|| vec!["127.0.0.1".to_owned()]),
        },
        http: Arc::new(|_| Box::pin(async { panic!("Unexpected HTTP request") })),
        expo_http: Arc::new(|_| Box::pin(async { panic!("Unexpected HTTP request") })),
        wait_for_http_ready: scope::wait_for_http_ready(),
        release_agent_device_session: scope::release_agent_device_session(),
        clock: Arc::new(scope::SystemClock),
    }
}

async fn live(services: DeviceServiceServices) -> LiveDeviceService {
    make(services).await.unwrap()
}

/// `ssh` whose host is another machine, which answers with `exit_code` and `stderr`.
fn failing_ssh(exit_code: i32, stderr: &'static str) -> Arc<dyn ChildProcessSpawner> {
    spawner(move |_, args| {
        let has = |text: &str| args.iter().any(|arg| arg == text);
        Ok(if has("-G") {
            output(0, "hostname 192.0.2.1\nport 22\n", stderr)
        } else if has("echo %OS% $env:OS") {
            output(0, "Windows_NT\r\n", stderr)
        } else {
            output(exit_code, "", stderr)
        })
    })
}

/// `DeviceService.test.ts:759`.
#[tokio::test]
async fn test_connection_preserves_guidance_across_the_wire() {
    in_time(async {
    let windows = SshWindowsHostError { cause: Value::Null }.message();
    let private = "private SSH diagnostics";
    for (exit_code, stderr, reason) in [
        (1, private, windows),
        (9009, private, windows),
        (
            255,
            "Host key verification failed.\r\n",
            "SSH encountered an untrusted host key while connecting to probe.test from the machine running this Ortres server. Connect once with ssh from there to identify the host and verify its key before accepting it.",
        ),
        (255, private, "Could not connect to this host over SSH."),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut services = services(directory.path(), json!({}));
        services.ssh.ssh.spawner = failing_ssh(exit_code, stderr);
        let live = live(services).await;
        let config = SshDeviceHostConfig {
            id: "probe".to_owned(),
            label: "Probe test".to_owned(),
            target: "probe.test".to_owned(),
            identity_file: None,
            port: Some(2222),
        };
        let error = live.service().test_host(config).await.unwrap_err();
        assert_eq!(error.tag(), "DeviceHostUnavailableError");
        assert_eq!(error.0["hostId"], "probe");
        assert_eq!(error.0["hostLabel"], "Probe test");
        assert_eq!(error.0["reason"], reason);
        let decoded = super::DeviceError(serde_json::from_str(&error.0.to_string()).unwrap());
        let message = decoded.message();
        assert_eq!(message, format!("Probe test is unavailable: {reason}"));
        assert!(!message.contains(private));
        live.close().await;
    }
    })
    .await;
}

/// Two names for one machine must not become two hosts, so its own summary is the answer.
#[tokio::test]
async fn test_connection_to_this_machine_answers_with_its_own_summary() {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let mut services = services(directory.path(), json!({}));
        services.ssh.ssh.spawner = spawner(|_, args| {
            assert!(args.iter().any(|arg| arg == "-G"), "{args:?}");
            Ok(output(0, "hostname 127.0.0.1\nport 22\n", ""))
        });
        let live = live(services).await;
        let config = SshDeviceHostConfig {
            id: "probe".to_owned(),
            label: "Probe test".to_owned(),
            target: "probe.test".to_owned(),
            identity_file: None,
            port: None,
        };
        let answer = live.service().test_host(config).await.unwrap();
        assert_eq!(answer, summary("local", "local", "Test server", &[]));
        live.close().await;
    })
    .await;
}

type Change = (Value, oneshot::Sender<()>);

/// Acknowledges each change once the service asks for the next, so no-ops are observable.
fn acknowledged(changes: mpsc::UnboundedReceiver<Change>) -> BoxStream<'static, Value> {
    let start = (changes, None::<oneshot::Sender<()>>);
    futures::stream::unfold(start, |(mut changes, done)| async move {
        if let Some(done) = done {
            let _ = done.send(());
        }
        let (value, done) = changes.recv().await?;
        Some((value, (changes, Some(done))))
    })
    .boxed()
}

async fn change(changes: &mpsc::UnboundedSender<Change>, settings: Value) {
    let (done, applied) = oneshot::channel();
    changes.send((settings, done)).unwrap();
    applied.await.unwrap();
}

fn host_ids(state: &Value) -> Vec<&str> {
    let hosts = state["hosts"].as_array().unwrap().iter();
    hosts.map(|host| host["id"].as_str().unwrap()).collect()
}

/// `DeviceService.test.ts:1835`.
#[tokio::test]
async fn reconciles_ssh_host_settings_without_publishing_no_op_changes() {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let (changes, receiver) = mpsc::unbounded_channel();
        let mut services = services(directory.path(), json!({}));
        services.settings_changes = acknowledged(receiver);
        services.ssh.ssh.spawner =
            spawner(|_, _| Ok(output(0, "hostname 192.0.2.1\nport 22\n", "")));
        let live = live(services).await;
        let service = live.service();

        let initial = service.state();
        change(&changes, json!({ "deviceHosts": [] })).await;
        assert_eq!(service.state(), initial);

        let host = json!({ "id": "remote", "label": "Remote", "target": "remote-fixture" });
        change(&changes, json!({ "deviceHosts": [host] })).await;
        let added = service.state();
        assert_eq!(host_ids(&added), ["local", "remote"]);
        change(&changes, json!({ "deviceHosts": [host] })).await;
        assert_eq!(service.state(), added);

        let removed_file = agent_device_config_path(directory.path(), "remote", None);
        let kept_file = agent_device_config_path(directory.path(), "local", None);
        std::fs::create_dir_all(removed_file.parent().unwrap()).unwrap();
        for file in [&removed_file, &kept_file] {
            std::fs::write(file, "{}").unwrap();
        }
        service
            .set_host_status("remote", "failed", Some("stale"))
            .await;
        change(&changes, json!({ "deviceHosts": [] })).await;
        let removed = service.state();
        assert_eq!(host_ids(&removed), ["local"]);
        assert_eq!(removed["hostStatuses"].get("remote"), None);
        assert!(!removed_file.exists() && kept_file.exists());
        live.close().await;
    })
    .await;
}

/// `DeviceService.test.ts:1951`.
#[tokio::test]
async fn a_failed_tool_update_reports_a_safe_failure() {
    in_time(async {
    let npm_error =
        "npm error EACCES https://private:credential@registry.example.test/expo-device-hub";
    for (is_missing, reason, message) in [
        (
            false,
            "command_failed",
            "Device update device tool failed: The device command failed (exit code 243).",
        ),
        (
            true,
            "package_manager_missing",
            "Device update device tool failed: Device support needs npm, which is not on the Ortres server's PATH. Install npm (it comes with Node.js from nodejs.org), restart Ortres, then retry.",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let npm = spawner(move |_, _| {
            if is_missing {
                Err(json!({ "_tag": "NotFound", "description": "private diagnostic text" }))
            } else {
                Ok(output(243, "", npm_error))
            }
        });
        let mut services = services(directory.path(), json!({ "enableDeviceSupport": true }));
        services.runner = Arc::new(process_runner::make(npm, "linux", HashMap::new(), None));
        let live = live(services).await;
        let error = live.service().update_tool("hub").await.unwrap_err();
        assert_eq!(error.tag(), "DeviceOperationError");
        assert_eq!(error.0["reason"], reason);
        assert_eq!(error.message(), message);
        live.close().await;
    }
    })
    .await;
}

#[test]
fn an_id_two_lists_share_stays_the_first_ones_and_simlock_hosts_need_their_switch() {
    let mut settings = json!({
        "deviceHosts": [{ "id": "a" }],
        "easDeviceHosts": [{ "id": "a" }, { "id": "b" }],
        "simlockDeviceHosts": [{ "id": "b" }, { "id": "c" }],
    });
    let ssh = json!({ "id": "a", "kind": "ssh" });
    let eas = json!({ "id": "b", "kind": "eas" });
    assert_eq!(configured_hosts(&settings), [ssh.clone(), eas.clone()]);
    settings["simlockDeviceHostsEnabled"] = json!(true);
    let simlock = json!({ "id": "c", "kind": "simlock" });
    assert_eq!(configured_hosts(&settings), [ssh, eas, simlock]);
}

/// Expo's API and its sessions' preview host. `stopped` gets the sessions it is asked to stop.
fn fake_expo(stopped: &Arc<Mutex<Vec<String>>>) -> expo_api::HttpClientFn {
    let (stopped, created) = (Arc::clone(stopped), AtomicUsize::new(0));
    Arc::new(move |request| {
        let query = request.body.as_ref().map(|body| body["query"].to_string());
        let query = query.unwrap_or_default();
        let id = request
            .body
            .as_ref()
            .map(|body| body["variables"]["id"].clone());
        let answer = if request.url.starts_with("https://preview.test") {
            json!({ "device": "UDID-1" })
        } else if query.contains("T3CreateEasSimulatorSession") {
            let created = created.fetch_add(1, Ordering::SeqCst) + 1;
            let session = json!({ "id": format!("session-{created}") });
            json!({ "data": { "deviceRunSession": { "createDeviceRunSession": session } } })
        } else if query.contains("T3StopEasSimulatorSession") {
            let id = id.unwrap();
            stopped
                .lock()
                .unwrap()
                .push(id.as_str().unwrap().to_owned());
            let session = json!({ "id": id, "status": "STOPPED" });
            json!({ "data": { "deviceRunSession": { "ensureDeviceRunSessionStopped": session } } })
        } else if query.contains("T3ActiveEasSimulatorSessions") {
            let sessions = json!({ "edges": [] });
            json!({ "data": { "app": { "byId": { "deviceRunSessionsPaginated": sessions } } } })
        } else {
            let session = json!({
                "id": id,
                "status": "IN_PROGRESS",
                "remoteConfig": {
                    "__typename": "AgentDeviceRunSessionRemoteConfig",
                    "agentDeviceRemoteSessionUrl": "https://agent.test",
                    "agentDeviceRemoteSessionToken": "agent-token",
                    "webPreviewToken": "preview-token",
                    "previewApiUrl": "https://preview.test?token=preview-token",
                },
            });
            json!({ "data": { "deviceRunSessions": { "byId": session } } })
        };
        let body = answer.to_string().into_bytes();
        Box::pin(async move { Ok(HttpClientResponse { status: 200, body }) })
    })
}

#[tokio::test]
async fn an_expo_host_stops_its_sessions_when_its_settings_change_and_when_the_service_closes() {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let (changes, receiver) = mpsc::unbounded_channel();
        let settings = |label: &str| {
            let host = json!({
                "id": "expo",
                "label": label,
                "appId": "app",
                "accessToken": "expo-token",
            });
            json!({ "enableDeviceSupport": true, "easDeviceHosts": [host] })
        };
        let stopped = Arc::default();
        let mut services = services(directory.path(), settings("One"));
        services.settings_changes = acknowledged(receiver);
        services.expo_http = fake_expo(&stopped);
        let live = live(services).await;
        let service = live.service();
        assert_eq!(host_ids(&service.state()), ["local", "expo"]);
        let open = || {
            let input = json!({
                "threadId": "thread",
                "hostId": "expo",
                "deviceId": "eas-ios",
                "platform": "ios",
            });
            service.open(input, None)
        };
        let stops = || stopped.lock().unwrap().clone();
        assert_eq!(open().await.unwrap()["deviceId"], "session-1");
        change(&changes, settings("One")).await;
        assert!(stops().is_empty());

        change(&changes, settings("Two")).await;
        assert_eq!(stops(), ["session-1"]);
        assert_eq!(service.state()["sessions"], json!([]));

        assert_eq!(open().await.unwrap()["deviceId"], "session-2");
        live.close().await;
        assert_eq!(stops(), ["session-1", "session-2"]);
    })
    .await;
}

#[tokio::test]
async fn launchers_install_the_agent_cli_and_end_their_session_through_it() {
    launch_and_close(None).await;
    launch_and_close(Some("ortresd-fixture")).await;
}

/// `own` runs the launchers in place of Node.
async fn launch_and_close(own: Option<&str>) {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let commands: Arc<Mutex<Vec<(String, Vec<String>)>>> = Arc::default();
        let seen = Arc::clone(&commands);
        let runner = spawner(move |command, args| {
            seen.lock()
                .unwrap()
                .push((command.to_owned(), args.to_vec()));
            if command == "npm" {
                let prefix = args.iter().position(|arg| arg == "--prefix").unwrap();
                let bin = Path::new(&args[prefix + 1]).join("node_modules/agent-device/bin");
                std::fs::create_dir_all(&bin).unwrap();
                std::fs::write(bin.join("agent-device.mjs"), "").unwrap();
            }
            Ok(output(0, "", ""))
        });
        let settings = json!({ "enableDeviceSupport": true });
        let mut services = services(directory.path(), settings);
        services.own_launcher = own.map(str::to_owned);
        services.runner = Arc::new(process_runner::make(runner, "linux", HashMap::new(), None));
        let phone = json!({
            "id": "phone",
            "name": "Phone",
            "platform": "ios",
            "version": "26",
            "booted": true,
            "physical": false,
        });
        let mut devices = no_devices();
        devices.list = Arc::new(move || {
            let listed = json!({ "devices": [&phone] });
            Box::pin(async move { Ok(listed) })
        });
        devices.attach = Arc::new(|_| Box::pin(async { Ok(()) }));
        let ready = ready_host(devices, Arc::new(|_, _| output(0, "", "")));
        let summary = summary("local", "local", "Test server", &["ios"]);
        services.local_host = steady_host("local", "This machine", summary, ready);
        let live = live(services).await;
        let service = live.service();
        let input = json!({ "threadId": "thread", "deviceId": "phone", "platform": "ios" });
        service.open(input, None).await.unwrap();
        let launcher = service.agent_launcher("thread", "local", "phone", &["--flag".to_owned()]);
        let launcher = launcher.await.unwrap().unwrap();
        let session = agent_device_session("thread", "local", "phone");
        let folder = directory.path().join("device/targets").join(session);
        assert_eq!(Path::new(&launcher).parent().unwrap(), folder);
        let script = match own {
            Some(_) => "agent-device-launcher.json",
            None => "agent-device-launcher.mjs",
        };
        let script = folder.join(script);
        assert!(
            std::fs::read_to_string(&script)
                .unwrap()
                .contains(r#"["--flag"]"#)
        );
        assert!(directory.path().join("device/bin/agent-device").exists());

        service
            .close(json!({ "threadId": "thread" }))
            .await
            .unwrap();
        assert!(!folder.exists());
        let commands = commands.lock().unwrap().clone();
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].0, "npm");
        let (command, args) = &commands[1];
        assert_eq!(command, own.unwrap_or("node-fixture"));
        let script = script.to_string_lossy();
        let helper = own.map(|_| "__agent-device-launcher");
        let expected: Vec<&str> = helper.into_iter().chain([&*script, "close"]).collect();
        assert_eq!(*args, expected);
        live.close().await;
    })
    .await;
}

/// The recording script's hosts, and one whose secret provider is not configured.
fn account_settings() -> Value {
    let gateway = "https://pool.test:4700";
    json!({
        "easDeviceHosts": [
            { "id": "expo", "accessToken": "saved-fixture" },
            { "id": "bare", "accessToken": "" },
            { "id": "vault", "accessToken": { "provider": "op", "reference": "op://a/b" } },
        ],
        "simlockDeviceHosts": [
            { "id": "pool", "gatewayUrl": format!("{gateway}/"), "agentToken": "saved-fixture" },
            { "id": "bare", "gatewayUrl": gateway, "agentToken": "" },
            {
                "id": "vault",
                "gatewayUrl": gateway,
                "agentToken": { "provider": "op", "reference": "op://a/b" },
            },
        ],
    })
}

#[tokio::test]
async fn account_checks_answer_every_recorded_case_like_node() {
    in_time(async {
        for method in [DEVICE_EAS_ACCOUNT, DEVICE_SIMLOCK_IDENTITY] {
            for (case, line) in golden_cases(method) {
                let name = format!("{method}: {}", case["name"]);
                let directory = tempfile::tempdir().unwrap();
                for (file, contents) in case["home"].as_object().into_iter().flatten() {
                    let file = directory.path().join(file);
                    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                    std::fs::write(file, contents.as_str().unwrap()).unwrap();
                }
                let replies = case["http"].as_array().cloned().unwrap_or_default();
                let replies = Mutex::new(replies.into_iter());
                let http: expo_api::HttpClientFn = Arc::new(move |_| {
                    let reply = replies.lock().unwrap().next();
                    Box::pin(async move {
                        let refused = || Arc::new(std::io::Error::other("connection refused"));
                        let reply = reply.ok_or_else(|| refused() as expo_api::BoxError)?;
                        Ok(HttpClientResponse {
                            status: u16::try_from(reply["status"].as_u64().unwrap()).unwrap(),
                            body: reply["body"].as_str().unwrap().as_bytes().to_vec(),
                        })
                    })
                });
                let mut services = services(directory.path(), account_settings());
                services.http = gateway_http(Arc::clone(&http));
                services.expo_http = http;
                let environment = case["env"].as_object().into_iter().flatten();
                services.process.environment = environment
                    .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_owned()))
                    .collect();
                let live = live(services).await;
                let payload = case["payload"].clone();
                let answer = if method == DEVICE_EAS_ACCOUNT {
                    assert!(device_eas_account::is_valid_input(&payload));
                    live.service().eas_account(payload).await
                } else {
                    assert!(device_simlock_identity::is_valid_input(&payload));
                    live.service().simlock_identity(payload).await
                };
                let exit = match answer {
                    Ok(account) => json!({ "ok": account }),
                    Err(error) => json!({ "err": error }),
                };
                assert_eq!(exit, line["exit"], "{name}");
                live.close().await;
            }
        }
    })
    .await;
}

#[tokio::test]
async fn account_checks_name_a_secret_provider_that_cannot_be_read() {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let services = services(directory.path(), account_settings());
        let live = live(services).await;
        let reason = "Could not read the credential from the secret provider \"op\". \
        Unlock or fix it in Settings, then try again.";
        let eas = live
            .service()
            .eas_account(json!({ "hostId": "vault" }))
            .await;
        assert_eq!(
            eas,
            Err(json!({ "_tag": "DeviceEasAccountError", "reason": reason }))
        );
        let input = json!({ "hostId": "vault", "gatewayUrl": "https://pool.test:4700" });
        let simlock = live.service().simlock_identity(input).await;
        let error = json!({ "_tag": "DeviceSimlockIdentityError", "reason": reason });
        assert_eq!(simlock, Err(error));
        live.close().await;
    })
    .await;
}

#[tokio::test]
async fn the_state_stream_starts_with_the_state_and_follows_its_changes() {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let live = live(services(directory.path(), json!({}))).await;
        let service = live.service();
        let mut states = state_stream(service);
        let initial = service.state();
        service
            .set_host_status("local", "failed", Some("offline"))
            .await;
        assert_eq!(states.next().await, Some(initial));
        let changed = states.next().await.unwrap();
        assert_eq!(changed["hostStatusDetail"], "offline");
        assert_eq!(changed["revision"], 1);
        // An unknown host changes nothing.
        service.set_host_status("gone", "failed", None).await;
        assert_eq!(service.state(), changed);
        live.close().await;
    })
    .await;
}
