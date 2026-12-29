//! `fixture` of `apps/server/src/device/DeviceService.test.ts`: a host over a fake hub, and the
//! service on it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, ready};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::Notify;

use super::closing::DeviceServiceWithHosts;
use super::{
    AgentDeviceLaunchers, BoxError, ConfigureAgent, InstallTool, MakeWithHostsInput, UpdateSettings,
};
use crate::device::agent_device_target::{
    AgentDaemonEndpoint, release_agent_device_session as post_agent_close,
};
use crate::device::device_host::{
    AgentDeviceEndpoint, DeviceHost, DeviceHostAgentReady, DeviceHostError, DeviceHostReady,
    DeviceHubEndpoint, DeviceOperations,
};
use crate::device::device_hub_operations::{
    HttpClientRequest, HttpClientResponse, make_device_hub_operations,
};
use crate::device::local_device_host::scope::{HttpClientFn, device_operations};

pub type Command = (i32, String, String);
pub type Commands = Arc<dyn Fn(&str, &[String]) -> Command + Send + Sync>;
pub type Hook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

pub const AVD: &str = "Pixel_API_35";
pub const EMULATOR: &str = "emulator-5554";

/// Keeps everything is logged.
#[derive(Clone, Default)]
pub struct Logged(pub Arc<Mutex<String>>);

impl tracing::field::Visit for Logged {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        super::ready::locked(&self.0).push_str(&format!("{field}={value:?}\n"));
    }
}

impl tracing::Subscriber for Logged {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut self.clone());
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut self.clone());
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

/// Fails a test that waits for ever, instead of holding up the whole run.
pub async fn in_time(test: impl Future<Output = ()>) {
    let limit = Duration::from_secs(120);
    tokio::time::timeout(limit, test)
        .await
        .expect("the test hangs");
}

pub fn output(code: i32, stdout: &str, stderr: &str) -> Command {
    (code, stdout.to_owned(), stderr.to_owned())
}

pub fn answer(status: u16, body: &Value) -> HttpClientResponse {
    let body = body.to_string().into_bytes();
    HttpClientResponse { status, body }
}

pub fn device(id: &str, name: &str, platform: &str, version: &str, booted: bool) -> Value {
    json!({
        "id": id,
        "name": name,
        "platform": platform,
        "version": version,
        "booted": booted,
        "physical": false,
    })
}

fn png_chunk(kind: &str, length: u8) -> Vec<u8> {
    let mut chunk = vec![0, 0, 0, length];
    chunk.extend(kind.as_bytes());
    chunk.extend(vec![0; 4 + usize::from(length)]);
    chunk
}

pub fn minimal_png() -> Vec<u8> {
    let signature = vec![137, 80, 78, 71, 13, 10, 26, 10];
    [signature, png_chunk("IHDR", 13), png_chunk("IEND", 0)].concat()
}

/// The hub's operations, as a host has them.
pub fn hub_operations(
    host_id: &str,
    http: HttpClientFn,
    commands: Commands,
    available: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> DeviceOperations {
    device_operations(make_device_hub_operations(
        host_id.to_owned(),
        "http://device.test".to_owned(),
        None,
        http,
        Arc::new(move |command, args, _| {
            let result = commands(command, args);
            Box::pin(async move { Ok(result) })
        }),
        Arc::new(move |platform| {
            let available = available(platform);
            Box::pin(async move { available })
        }),
    ))
}

pub fn ready_host(devices: DeviceOperations, commands: Commands) -> DeviceHostReady {
    DeviceHostReady {
        node_path: "node".to_owned(),
        release_agent_session: None,
        hub: DeviceHubEndpoint {
            origin: "http://device.test".to_owned(),
            token: None,
        },
        devices,
        run: Arc::new(move |command, args, _| {
            let (code, stdout, stderr) = commands(&command, &args);
            let result = json!({ "code": code, "stdout": stdout, "stderr": stderr });
            Box::pin(async move { Ok(result) })
        }),
        helpers: json!({ "serveSimAxSettings": null, "serveSimCli": null }),
        upstream: None,
    }
}

pub fn agent_ready(
    ready: DeviceHostReady,
    agent_device: Option<AgentDeviceEndpoint>,
) -> DeviceHostAgentReady {
    DeviceHostAgentReady {
        node_path: ready.node_path,
        release_agent_session: ready.release_agent_session,
        hub: ready.hub,
        devices: ready.devices,
        run: ready.run,
        helpers: ready.helpers,
        upstream: ready.upstream,
        agent_device,
    }
}

/// A host that is always ready and has no agent.
pub fn steady_host(id: &str, label: &str, summary: Value, ready: DeviceHostReady) -> DeviceHost {
    let current = ready.clone();
    DeviceHost {
        id: id.to_owned(),
        label: label.to_owned(),
        summary: Arc::new(move || {
            let summary = summary.clone();
            Box::pin(async move { Ok(summary) })
        }),
        inspect: None,
        platform_availability: Arc::new(|platform| {
            Box::pin(async move { json!({ "platform": platform, "available": true }) })
        }),
        ensure_ready: Arc::new(move |_| {
            let ready = ready.clone();
            Box::pin(async move { Ok(ready) })
        }),
        ensure_agent_ready: Arc::new(|_| {
            Box::pin(async { panic!("Agent access is not used in this test") })
        }),
        current: Arc::new(move || {
            let current = current.clone();
            Box::pin(async move { Some(current) })
        }),
        stop_agent: Arc::new(|| Box::pin(async {})),
        stop: Arc::new(|| Box::pin(async {})),
    }
}

pub fn summary(id: &str, kind: &str, label: &str, platforms: &[&str]) -> Value {
    let platforms = platforms.iter();
    let platforms: Vec<Value> = platforms
        .map(|platform| json!({ "platform": platform, "available": true }))
        .collect();
    json!({
        "id": id,
        "kind": kind,
        "label": label,
        "platforms": platforms,
        "hubInstalled": true,
        "agentDeviceInstalled": false,
    })
}

/// Settings in memory.
pub fn settings_input(
    settings: &Arc<Mutex<Value>>,
    hosts: impl IntoIterator<Item = DeviceHost>,
) -> MakeWithHostsInput {
    let (read, write) = (Arc::clone(settings), Arc::clone(settings));
    let update_settings: UpdateSettings = Arc::new(move |patch| {
        for (key, value) in patch.as_object().unwrap() {
            write.lock().unwrap()[key] = value.clone();
        }
        ready(Ok(())).boxed()
    });
    let hosts = hosts.into_iter().map(|host| (host.id.clone(), host));
    MakeWithHostsInput {
        get_settings: Arc::new(move || ready(Ok(read.lock().unwrap().clone())).boxed()),
        update_settings,
        hosts: Arc::new(Mutex::new(hosts.collect())),
        test_host: None,
        configure_agent: None,
        install_tool: None,
        launchers: None,
        eas_account: None,
        simlock_identity: None,
        is_without_node: false,
    }
}

/// `makeWithHosts` over settings that never change.
pub async fn service_on(
    settings: Value,
    hosts: impl IntoIterator<Item = DeviceHost>,
    configure_agent: Option<ConfigureAgent>,
    launchers: Option<Arc<dyn AgentDeviceLaunchers>>,
) -> DeviceServiceWithHosts {
    let settings = Arc::new(Mutex::new(settings));
    let input = MakeWithHostsInput {
        configure_agent,
        launchers,
        ..settings_input(&settings, hosts)
    };
    DeviceServiceWithHosts::make(input).await.unwrap()
}

#[derive(Default)]
pub struct Options {
    pub on_boot: Option<Hook>,
    /// What the hub's boot answers besides `ok: false`.
    pub boot_error: Option<Value>,
    pub fail_list_after_shutdown: bool,
    pub runtime_failure: Option<Arc<dyn Fn() -> BoxError + Send + Sync>>,
    pub inspect_error: bool,
    pub install_tool: Option<InstallTool>,
    pub ends_devices: bool,
    pub routes_streams: bool,
    pub is_without_node: bool,
    /// What agent-device answers a close with.
    pub on_close: Option<Arc<dyn Fn() -> BoxFuture<'static, &'static str> + Send + Sync>>,
    pub on_platform_availability: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// A pause a test ends.
#[derive(Default)]
pub struct Gate {
    pub entered: Notify,
    pub proceed: Notify,
}

impl Gate {
    pub async fn pass(&self) {
        self.entered.notify_one();
        self.proceed.notified().await;
    }
}

/// What the test sees and changes of the fake host.
pub struct Fake {
    pub settings: Arc<Mutex<Value>>,
    pub starts: Mutex<Vec<&'static str>>,
    pub agent_starts: AtomicUsize,
    pub agent_stops: AtomicUsize,
    pub requests: Mutex<Vec<String>>,
    pub closed_sessions: Mutex<Vec<Value>>,
    pub devices: Mutex<Vec<Value>>,
    pub discovery_errors: Mutex<Value>,
    pub android_available: AtomicBool,
    pub ios_available: AtomicBool,
    pub encoder_result: Mutex<Command>,
    /// Each command that `encoder_result` answered, with its first argument.
    pub encoder_commands: Mutex<Vec<(String, String)>>,
    pub screenshot_body: Mutex<Vec<u8>>,
    /// The hub does not answer listings: they end as after its 40 seconds, without the wait.
    pub listing_hangs: AtomicBool,
    pub booted: AtomicBool,
    shut_down: AtomicBool,
    pub online: AtomicBool,
    pub kind: Mutex<&'static str>,
    pub fail_shutdown: AtomicBool,
    pub adb_devices: Mutex<Option<Command>>,
    /// Holds a shutdown until the test lets it go.
    pub shutdown_gate: Mutex<Option<Arc<Gate>>>,
    agent_url: String,
    options: Options,
}

impl Fake {
    pub fn enable(&self, agent_access: bool) {
        let mut settings = self.settings.lock().unwrap();
        settings["enableDeviceSupport"] = json!(true);
        settings["enableAgentDeviceAccess"] = json!(agent_access);
    }

    pub fn requested(&self, suffix: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|url| url.ends_with(suffix)).count()
    }

    fn commands(self: &Arc<Self>) -> Commands {
        let fake = Arc::clone(self);
        Arc::new(
            move |command, args| match (command, args.join(" ").as_str()) {
                ("emulator", _) => output(0, "Pixel_API_35\n", ""),
                ("adb", "devices") => {
                    fake.adb_devices.lock().unwrap().clone().unwrap_or_else(|| {
                        let booted = fake.booted.load(Ordering::SeqCst);
                        let listed = if booted {
                            "emulator-5554\tdevice\n"
                        } else {
                            ""
                        };
                        output(0, &format!("List of devices attached\n{listed}"), "")
                    })
                }
                _ => {
                    let first = args.first().cloned().unwrap_or_default();
                    let mut asked = fake.encoder_commands.lock().unwrap();
                    asked.push((command.to_owned(), first));
                    fake.encoder_result.lock().unwrap().clone()
                }
            },
        )
    }

    async fn hub(self: Arc<Self>, request: HttpClientRequest) -> HttpClientResponse {
        let url = request.url;
        self.requests.lock().unwrap().push(url.clone());
        if url.contains("/api/screenshot") {
            let body = self.screenshot_body.lock().unwrap().clone();
            return HttpClientResponse { status: 200, body };
        }
        if url.ends_with("/shutdown") {
            let gate = self.shutdown_gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.pass().await;
            }
            if self.fail_shutdown.load(Ordering::SeqCst) {
                return answer(200, &json!({ "ok": false }));
            }
            self.shut_down.store(true, Ordering::SeqCst);
            self.booted.store(false, Ordering::SeqCst);
            return answer(200, &json!({ "ok": true }));
        }
        if self.shut_down.load(Ordering::SeqCst) && self.options.fail_list_after_shutdown {
            return HttpClientResponse {
                status: 503,
                body: b"Discovery busy".to_vec(),
            };
        }
        if url.ends_with("/boot") {
            if let Some(on_boot) = &self.options.on_boot {
                on_boot().await;
            }
            self.booted.store(true, Ordering::SeqCst);
            let mut result = json!({ "ok": true, "serial": EMULATOR });
            if let Some(error) = &self.options.boot_error {
                result = error.clone();
                result["ok"] = json!(false);
            }
            return answer(200, &result);
        }
        if url.ends_with("/grid/api/start") {
            return answer(200, &json!({ "ok": true }));
        }
        let devices = self.devices.lock().unwrap().clone();
        let of = |platform: &str| -> Vec<Value> {
            let devices = devices.iter();
            devices
                .filter(|device| device["platform"] == platform)
                .cloned()
                .collect()
        };
        let mut emulators = of("android");
        if self.booted.load(Ordering::SeqCst) {
            emulators.push(device(EMULATOR, AVD, "android", "Android 15", true));
        }
        let errors = self.discovery_errors.lock().unwrap().clone();
        let list = json!({ "errors": errors, "simulators": of("ios"), "emulators": emulators });
        answer(200, &list)
    }

    fn ready(self: &Arc<Self>) -> DeviceHostReady {
        let (hub, platforms) = (Arc::clone(self), Arc::clone(self));
        let http: HttpClientFn = Arc::new(move |request| {
            let answer = Arc::clone(&hub).hub(request);
            Box::pin(async move { Ok(answer.await) })
        });
        let mut devices = hub_operations("local", http, self.commands(), move |platform| {
            platforms.is_available(platform)
        });
        devices.ends_devices = self.options.ends_devices;
        let (fake, list) = (Arc::clone(self), devices.list);
        devices.list = Arc::new(move || {
            if !fake.listing_hangs.load(Ordering::SeqCst) {
                return list();
            }
            let platforms = ["ios", "android"].into_iter();
            let incomplete = platforms.filter(|platform| fake.is_available(platform));
            let timed_out = json!({
                "devices": [],
                "detail": "The device hub did not answer within 40 seconds.",
                "incompletePlatforms": incomplete.collect::<Vec<_>>(),
            });
            Box::pin(async move { Ok(timed_out) })
        });
        let mut ready = ready_host(devices, self.commands());
        if self.options.routes_streams {
            ready.upstream = Some(Arc::new(|_, _| Box::pin(async { Ok(None) })));
        }
        ready
    }

    fn is_available(&self, platform: &str) -> bool {
        let available = if platform == "ios" {
            &self.ios_available
        } else {
            &self.android_available
        };
        available.load(Ordering::SeqCst)
    }

    fn current(self: &Arc<Self>) -> Option<DeviceHostReady> {
        if !self.online.load(Ordering::SeqCst) {
            return None;
        }
        let mut ready = self.ready();
        let has_agent =
            self.agent_starts.load(Ordering::SeqCst) > self.agent_stops.load(Ordering::SeqCst);
        if has_agent {
            let endpoint = AgentDaemonEndpoint {
                base_url: self.agent_url.clone(),
                token: "test".to_owned(),
                state_dir: None,
            };
            ready.release_agent_session = Some(Arc::new(move |session, _| {
                let endpoint = endpoint.clone();
                Box::pin(async move {
                    let released = post_agent_close(&endpoint, &session).await;
                    released.map_err(|error| Box::new(error) as BoxError)
                })
            }));
        }
        Some(ready)
    }

    fn host(self: &Arc<Self>) -> DeviceHost {
        let [
            summaries,
            availability,
            starting,
            agents,
            current,
            stopping,
            stops,
        ] = std::array::from_fn(|_| Arc::clone(self));
        let mut host = steady_host("local", "This machine", Value::Null, self.ready());
        host.summary = Arc::new(move || {
            let kind = *summaries.kind.lock().unwrap();
            let summary = summary("local", kind, "Test server", &["android", "ios"]);
            Box::pin(async move { Ok(summary) })
        });
        if self.options.inspect_error {
            host.inspect = Some(Arc::new(|| {
                let error = DeviceHostError {
                    host_id: "local".to_owned(),
                    step: "probe".to_owned(),
                    cause: json!({ "message": "offline" }),
                };
                Box::pin(async move { Err(error) })
            }));
        }
        host.platform_availability = Arc::new(move |platform| {
            if let Some(hook) = &availability.options.on_platform_availability {
                hook();
            }
            Box::pin(async move { json!({ "platform": platform, "available": true }) })
        });
        host.ensure_ready = Arc::new(move |on_phase| {
            let fake = Arc::clone(&starting);
            Box::pin(async move {
                if let Some(failure) = &fake.options.runtime_failure {
                    return Err(failure());
                }
                fake.starts.lock().unwrap().push("start");
                let detail = "Updating device hub from 0.9.0 to 0.10.1…";
                on_phase("installing", Some(detail)).await;
                Ok(fake.ready())
            })
        });
        host.ensure_agent_ready = Arc::new(move |on_phase| {
            let fake = Arc::clone(&agents);
            Box::pin(async move {
                if let Some(failure) = &fake.options.runtime_failure {
                    return Err(failure());
                }
                fake.agent_starts.fetch_add(1, Ordering::SeqCst);
                on_phase("starting", None).await;
                let agent_device = AgentDeviceEndpoint {
                    base_url: "http://agent.test".to_owned(),
                    token: "test".to_owned(),
                    entry_path: "/agent".to_owned(),
                };
                Ok(agent_ready(fake.ready(), Some(agent_device)))
            })
        });
        host.current = Arc::new(move || {
            let current = current.current();
            Box::pin(async move { current })
        });
        host.stop_agent = Arc::new(move || {
            stopping.agent_stops.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        });
        host.stop = Arc::new(move || {
            stops.starts.lock().unwrap().push("stop");
            Box::pin(async {})
        });
        host
    }

    /// How agent-device's daemon answers a close.
    async fn close_agent(self: Arc<Self>, request: Value) -> (u16, String) {
        self.closed_sessions.lock().unwrap().push(request);
        let outcome = match &self.options.on_close {
            Some(on_close) => on_close().await,
            None => "ok",
        };
        match outcome {
            "ok" => (200, json!({ "result": { "ok": true } }).to_string()),
            "missing" => {
                let data = json!({ "code": "SESSION_NOT_FOUND" });
                let error = json!({ "code": -32000, "message": "No active session", "data": data });
                (404, json!({ "error": error }).to_string())
            }
            "http_error" => (503, "Offline".to_owned()),
            "malformed" => (200, "not JSON".to_owned()),
            _ => {
                let error = json!({ "code": -32000, "message": "offline" });
                (200, json!({ "error": error }).to_string())
            }
        }
    }
}

/// agent-device's daemon, which only answers closes: `answer` gets each request.
pub async fn serve_agent(
    listener: tokio::net::TcpListener,
    token: &'static str,
    answer: impl Fn(Value) -> BoxFuture<'static, (u16, String)> + Send + Sync + 'static,
) {
    let answer = Arc::new(answer);
    while let Ok((mut socket, _)) = listener.accept().await {
        let answer = Arc::clone(&answer);
        tokio::spawn(async move {
            let mut request = Vec::new();
            let body = loop {
                let mut chunk = [0; 4096];
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0, "the close request ended early");
                request.extend(&chunk[..read]);
                let text = String::from_utf8_lossy(&request).into_owned();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let head = head.to_lowercase();
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "));
                if body.len() == length.unwrap().parse::<usize>().unwrap() {
                    let authorization = format!("authorization: bearer {token}");
                    assert!(head.contains(&authorization), "{head}");
                    break serde_json::from_str(body).unwrap();
                }
            };
            let (status, body) = answer(body).await;
            let length = body.len();
            let response = format!(
                "HTTP/1.1 {status} Test\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
    }
}

pub async fn fixture(mut options: Options) -> (DeviceServiceWithHosts, Arc<Fake>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent_url = format!("http://{}", listener.local_addr().unwrap());
    let install_tool = options.install_tool.take();
    let is_without_node = options.is_without_node;
    let settings = json!({
        "enableDeviceSupport": false,
        "enableAgentDeviceAccess": false,
        "deviceOnboardingCompleted": false,
    });
    let fake = Arc::new(Fake {
        settings: Arc::new(Mutex::new(settings)),
        starts: Mutex::default(),
        agent_starts: AtomicUsize::new(0),
        agent_stops: AtomicUsize::new(0),
        requests: Mutex::default(),
        closed_sessions: Mutex::default(),
        devices: Mutex::default(),
        discovery_errors: Mutex::new(json!([])),
        android_available: AtomicBool::new(true),
        ios_available: AtomicBool::new(true),
        encoder_result: Mutex::new(output(0, " V....D libx264", "")),
        encoder_commands: Mutex::default(),
        screenshot_body: Mutex::new(minimal_png()),
        listing_hangs: AtomicBool::new(false),
        booted: AtomicBool::new(false),
        shut_down: AtomicBool::new(false),
        online: AtomicBool::new(true),
        kind: Mutex::new("local"),
        fail_shutdown: AtomicBool::new(false),
        adb_devices: Mutex::default(),
        shutdown_gate: Mutex::default(),
        agent_url,
        options,
    });
    let agent = Arc::clone(&fake);
    tokio::spawn(serve_agent(listener, "test", move |request| {
        Arc::clone(&agent).close_agent(request).boxed()
    }));
    let configure_agent: ConfigureAgent =
        Arc::new(|_, _, _| ready(Ok("/host.json".to_owned())).boxed());
    let input = MakeWithHostsInput {
        configure_agent: Some(configure_agent),
        install_tool,
        is_without_node,
        ..settings_input(&fake.settings, [fake.host()])
    };
    (DeviceServiceWithHosts::make(input).await.unwrap(), fake)
}
