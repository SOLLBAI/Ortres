//! The cases of `apps/server/src/device/SimlockDeviceHost.test.ts` (13 of 13), and one for a
//! caller that goes away.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;

use super::*;
use crate::device::device_hub_operations::HttpClientResponse;
use crate::settings_secret_value::{self, SecretReference};

const GATEWAY: &str = "https://simlock.test:4700";
const AGENT_DEVICE: &str = "https://simlock.test:4700/v1/agent-device";

/// Fails a test that waits for ever, instead of holding up the whole run.
async fn in_time(test: impl Future<Output = ()>) {
    let limit = Duration::from_secs(120);
    tokio::time::timeout(limit, test)
        .await
        .expect("the test hangs");
}

fn literal(token: &str) -> SettingsSecretValue {
    SettingsSecretValue::Literal(token.to_owned())
}

fn token_source() -> SettingsSecretValue {
    SettingsSecretValue::Reference(SecretReference {
        provider: "homelab".to_owned(),
        reference: "simlock#token".to_owned(),
    })
}

fn config() -> SimlockDeviceHostConfig {
    SimlockDeviceHostConfig {
        id: "pool".to_owned(),
        label: "Device pool".to_owned(),
        gateway_url: format!("{GATEWAY}/"),
        agent_token: literal("agent-token"),
        max_leases: 2,
        max_lease_minutes: 60,
    }
}

fn catalog() -> Value {
    json!({
        "platforms": [
            {
                "platform": "ios",
                "modelRuntimes": {
                    "iPhone 17 Pro": ["27.0"], "Apple TV 4K": ["27.0"], "iPhone 12": [],
                },
                "modelClasses": {
                    "iPhone 17 Pro": "phone", "Apple TV 4K": "tv", "iPhone 12": "phone",
                },
            },
            {
                "platform": "android",
                "modelRuntimes": { "Pixel 9": ["36"], "Pixel 8": ["36"] },
                "modelWorkers": { "Pixel 9": ["worker-a"], "Pixel 8": [] },
            },
        ],
    })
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
    async fn adjust(&self, seconds: u64) {
        let target = lock(&self.state).0 + Duration::from_secs(seconds);
        loop {
            // The fakes never wait for I/O, so every task blocks on this clock within a few
            // polls.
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
            let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut state.1)
                .into_iter()
                .partition(|(deadline, _)| *deadline <= next);
            state.1 = waiting;
            for (_, wake) in due {
                let _ = wake.send(());
            }
        }
    }
}

struct Command {
    args: Vec<String>,
    cwd: Option<String>,
    env: HashMap<String, String>,
}

impl Command {
    fn option(&self, name: &str) -> &str {
        let at = self.args.iter().position(|arg| arg == name).unwrap();
        &self.args[at + 1]
    }
}

struct Hold {
    entered: oneshot::Sender<()>,
    proceed: oneshot::Receiver<()>,
}

/// The gateway's HTTP API and T3's agent-device CLI, recording what was asked of them.
struct Pool {
    state_dir: tempfile::TempDir,
    clock: TestClock,
    requests: Mutex<Vec<String>>,
    commands: Mutex<Vec<Command>>,
    leases: AtomicU32,
    suffixes: AtomicU32,
    renew_status: Mutex<u16>,
    catalog: Mutex<Value>,
    lease_deadline: Mutex<i64>,
    /// What the agent-device CLI prints before exiting 1 from `open`.
    fail_open: Option<Value>,
    hold_open: Mutex<Option<Hold>>,
    /// The gateway's `lease.maxTtlMs`: leases expire one TTL after their last renewal.
    max_ttl_ms: Option<i64>,
    secrets: HashMap<String, String>,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            state_dir: tempfile::tempdir().unwrap(),
            clock: TestClock::default(),
            requests: Mutex::default(),
            commands: Mutex::default(),
            leases: AtomicU32::new(0),
            suffixes: AtomicU32::new(0),
            renew_status: Mutex::new(200),
            catalog: Mutex::new(catalog()),
            lease_deadline: Mutex::new(i64::MAX),
            fail_open: None,
            hold_open: Mutex::default(),
            max_ttl_ms: None,
            secrets: HashMap::new(),
        }
    }
}

struct PoolClock(Arc<Pool>);

impl DeviceClock for PoolClock {
    fn now_ms(&self) -> i64 {
        self.0.clock.now_ms()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        self.0.clock.sleep(duration)
    }
}

struct Secrets(HashMap<String, String>);

impl settings_secret_value::SecretResolver for Secrets {
    async fn read(&self, references: &[SecretReference]) -> Vec<Option<String>> {
        references
            .iter()
            .map(|reference| self.0.get(&reference.reference).cloned())
            .collect()
    }

    async fn label(&self, provider: &str) -> String {
        provider.to_owned()
    }
}

impl Pool {
    fn answer(&self, request: &HttpClientRequest) -> (u16, Value) {
        let path = request.url.strip_prefix(GATEWAY).unwrap();
        lock(&self.requests).push(format!("{} {path}", request.method));
        if request.bearer_token.as_deref() != Some("agent-token") {
            let error = json!({ "code": "UNAUTHENTICATED", "message": "Unknown bearer token" });
            return (401, json!({ "error": error }));
        }
        if path == "/v1/catalog" {
            return (200, lock(&self.catalog).clone());
        }
        if path.ends_with("/renew") {
            let Some(max) = self.max_ttl_ms else {
                return (*lock(&self.renew_status), json!({}));
            };
            let mut deadline = lock(&self.lease_deadline);
            let now = self.clock.now_ms();
            if now >= *deadline {
                return (404, json!({}));
            }
            let ttl = request
                .body
                .as_ref()
                .and_then(|body| body["ttlMs"].as_i64());
            if ttl.unwrap_or(0) > max {
                return (
                    400,
                    json!({ "error": { "message": "ttlMs exceeds maxTtlMs" } }),
                );
            }
            *deadline = now + ttl.unwrap_or(max);
            return (200, json!({}));
        }
        if request.method == "DELETE" {
            return (202, json!({}));
        }
        (404, json!({}))
    }

    async fn run(&self, input: ProcessRunInput) -> ProcessRunOutput {
        let mut output = ProcessRunOutput {
            stdout: "{}".to_owned(),
            stderr: String::new(),
            code: Some(0),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: false,
            stderr_invalid_utf8: false,
        };
        assert_eq!(input.command, "node");
        assert_eq!(input.args[0], "/tools/agent-device.mjs");
        let command = Command {
            args: input.args[1..].to_vec(),
            cwd: input.cwd,
            env: input.env.unwrap(),
        };
        let name = command.args[0].clone();
        let session = command.option("--session").to_owned();
        let config = std::fs::read_to_string(command.option("--config")).unwrap();
        let config: Value = serde_json::from_str(&config).unwrap();
        let state_dir = PathBuf::from(config["stateDir"].as_str().unwrap());
        let file = command.args[1].clone();
        lock(&self.commands).push(command);
        if name == "open" {
            if let Some(failure) = &self.fail_open {
                output.stdout = failure.to_string();
                output.code = Some(1);
                return output;
            }
            let hold = lock(&self.hold_open).take();
            if let Some(hold) = hold {
                let _ = hold.entered.send(());
                let _ = hold.proceed.await;
            }
            let dir = state_dir.join("remote-connections");
            std::fs::create_dir_all(&dir).unwrap();
            let lease = self.leases.fetch_add(1, Ordering::SeqCst) + 1;
            let record = json!({ "leaseId": format!("lease-{lease}") }).to_string();
            std::fs::write(dir.join(format!("{session}.json")), record).unwrap();
            if let Some(max) = self.max_ttl_ms {
                *lock(&self.lease_deadline) = self.clock.now_ms() + max;
            }
        }
        if name == "screenshot" {
            std::fs::write(file, [1, 2, 3]).unwrap();
        }
        output
    }

    fn ran(&self, command: &str) -> usize {
        let commands = lock(&self.commands);
        commands.iter().filter(|run| run.args[0] == command).count()
    }

    fn set_catalog(&self, next: Value) {
        *lock(&self.catalog) = next;
    }

    fn host(self: &Arc<Self>, config: SimlockDeviceHostConfig) -> DeviceHost {
        self.host_on(config, HashMap::new())
    }

    fn host_on(
        self: &Arc<Self>,
        config: SimlockDeviceHostConfig,
        environment: HashMap<String, String>,
    ) -> DeviceHost {
        let (http, run, random) = (Arc::clone(self), Arc::clone(self), Arc::clone(self));
        let secrets = Arc::new(Secrets(self.secrets.clone()));
        let saved = SavedSimlockToken {
            gateway_url: config.gateway_url.clone(),
            agent_token: config.agent_token.clone(),
        };
        let token_environment = environment.clone();
        let services = SimlockServices {
            http: Arc::new(move |request| {
                let (status, body) = http.answer(&request);
                let body = body.to_string().into_bytes();
                Box::pin(async move { Ok(HttpClientResponse { status, body }) })
            }),
            run: Arc::new(move |input| {
                let pool = Arc::clone(&run);
                Box::pin(async move { Ok(pool.run(input).await) })
            }),
            state_dir: self.state_dir.path().to_path_buf(),
            environment,
            resolve_token: Arc::new(move || {
                let (secrets, saved) = (Arc::clone(&secrets), saved.clone());
                let environment = token_environment.clone();
                Box::pin(async move {
                    let gateway = saved.gateway_url.clone();
                    resolve_simlock_token(&*secrets, &gateway, Some(saved), &environment).await
                })
            }),
            agent_device_cli: Arc::new(|| {
                Box::pin(async {
                    Ok(AgentDeviceCli {
                        node_path: "node".to_owned(),
                        entry_path: "/tools/agent-device.mjs".to_owned(),
                    })
                })
            }),
            clock: Arc::new(PoolClock(Arc::clone(self))),
            random: Arc::new(move || random.suffixes.fetch_add(1, Ordering::SeqCst)),
        };
        make(config, services)
    }
}

fn no_phase() -> PhaseCallback {
    Arc::new(|_, _| Box::pin(async {}))
}

async fn ready(host: &DeviceHost) -> DeviceHostReady {
    host.ensure_ready(no_phase()).await.unwrap()
}

async fn devices(ready: &DeviceHostReady) -> Vec<Value> {
    let listed = ready.devices.list().await.unwrap();
    listed["devices"].as_array().unwrap().clone()
}

async fn lists(ready: &DeviceHostReady, id: &str) -> bool {
    devices(ready).await.iter().any(|device| device["id"] == id)
}

fn host_device(value: &Value) -> HostDevice {
    let text = |key: &str| value[key].as_str().unwrap().to_owned();
    HostDevice {
        id: text("id"),
        name: text("name"),
        version: text("version"),
        platform: text("platform"),
        booted: value["booted"].as_bool().unwrap(),
        physical: value["physical"].as_bool().unwrap(),
    }
}

async fn first_device(ready: &DeviceHostReady) -> HostDevice {
    host_device(&devices(ready).await[0])
}

fn device_error(error: &BoxError) -> &Value {
    &error.downcast_ref::<DeviceError>().unwrap().0
}

fn searching(device: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("device".to_owned(), device.to_owned())])
}

fn machine(base_url: &str) -> HashMap<String, String> {
    HashMap::from([
        (
            "AGENT_DEVICE_DAEMON_BASE_URL".to_owned(),
            base_url.to_owned(),
        ),
        (
            "AGENT_DEVICE_DAEMON_AUTH_TOKEN".to_owned(),
            "agent-token".to_owned(),
        ),
    ])
}

// SimlockDeviceHost.test.ts:197
#[tokio::test]
async fn leases_a_pool_device_for_agents_and_serves_its_screen_and_input_to_the_panel() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let workspace = tempfile::tempdir().unwrap();
        let workspace_root = workspace.path().to_string_lossy().into_owned();
        let real_workspace = real_path(&workspace_root).await.unwrap();
        let mut environment = machine("https://elsewhere.example/v1/agent-device");
        environment.insert("PATH".to_owned(), "/bin".to_owned());
        let host = pool.host_on(config(), environment);
        let ready = ready(&host).await;

        let catalog = devices(&ready).await;
        // Only models a worker can make right now, and only phones and tablets.
        let named: Vec<_> = catalog
            .iter()
            .map(|device| {
                (
                    device["id"].as_str().unwrap(),
                    device["version"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            named,
            [
                ("simlock:ios:iPhone 17 Pro", "iOS 27.0"),
                ("simlock:android:Pixel 9", "Android 36"),
            ]
        );

        let pixel = host_device(&catalog[1]);
        let context = DeviceOpenContext {
            workspace_root: Some(workspace_root),
        };
        let lease_id = ready.devices.boot(&pixel, Some(context)).await.unwrap();
        assert_eq!(lease_id, "lease-1");
        let session = {
            let commands = lock(&pool.commands);
            let (connect, open) = (&commands[0], &commands[1]);
            assert_eq!(
                open.args[..5],
                ["open", "--platform", "android", "--device", "Pixel 9"]
            );
            assert_eq!(open.cwd.as_deref(), Some(&*real_workspace));
            assert_eq!(connect.args[0], "connect");
            assert_eq!(connect.option("--daemon-base-url"), AGENT_DEVICE);
            // The user's own agent-device setup does not reach T3's CLI.
            assert_eq!(open.env["PATH"], "/bin");
            assert_eq!(open.env["ELECTRON_RUN_AS_NODE"], "1");
            assert!(!open.env.contains_key("AGENT_DEVICE_DAEMON_BASE_URL"));
            open.option("--session").to_owned()
        };

        let binding = ready
            .devices
            .agent_endpoint(&lease_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(binding.base_url, AGENT_DEVICE);
        assert_eq!(binding.token, "agent-token");
        assert_eq!(binding.agent_device_id, None);
        assert_eq!(binding.session, Some(session));
        assert_eq!(binding.install_directory, Some(real_workspace));
        let listed = devices(&ready).await;
        let last = listed.last().unwrap();
        assert_eq!(last["id"], "lease-1");
        assert_eq!(last["name"], "Pixel 9");
        assert_eq!(last["booted"], true);

        let routed = |route: &str| {
            Some(HubUpstream {
                url: format!("{GATEWAY}/v1/leases/lease-1/{route}"),
                headers: BTreeMap::from([(
                    "authorization".to_owned(),
                    "Bearer agent-token".to_owned(),
                )]),
                protocols: Vec::new(),
            })
        };
        for (path, search, expected) in [
            (
                "/vendor/serve-sim/helper/lease-1/stream.avcc",
                BTreeMap::new(),
                routed("stream"),
            ),
            (
                "/vendor/serve-sim/helper/ws",
                searching("lease-1"),
                routed("input"),
            ),
            (
                "/vendor/serve-sim/helper/lease-1/config",
                BTreeMap::new(),
                None,
            ),
            ("/vendor/serve-sim/helper/ws", searching("lease-2"), None),
            (
                "/vendor/serve-sim/helper/%zz/stream.avcc",
                BTreeMap::new(),
                None,
            ),
        ] {
            let upstream = ready.upstream(path, search).await.unwrap().unwrap();
            assert_eq!(upstream, expected, "{path}");
        }
        let leased = HostDevice {
            id: lease_id.clone(),
            ..pixel
        };
        assert_eq!(ready.devices.screenshot(&leased).await.unwrap(), [1, 2, 3]);

        let shut = json!({ "id": lease_id, "platform": "android" });
        ready.devices.shutdown(shut).await.unwrap();
        assert_eq!(pool.ran("close"), 1);
        assert!(
            devices(&ready)
                .await
                .iter()
                .all(|device| device["booted"] == false)
        );
        host.stop().await;
        assert_eq!(pool.ran("close"), 1);
    })
    .await;
}

// SimlockDeviceHost.test.ts:281
#[tokio::test]
async fn caps_leases_at_the_limit() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let host = pool.host(SimlockDeviceHostConfig {
            max_leases: 1,
            ..config()
        });
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        ready.devices.boot(&iphone, None).await.unwrap();

        let refused = ready.devices.boot(&iphone, None).await.unwrap_err();
        let refused = device_error(&refused);
        assert_eq!(refused["_tag"], "DeviceHostUnavailableError");
        let reason = refused["reason"].as_str().unwrap();
        assert!(reason.contains("limited to 1 device"), "{reason}");
        assert_eq!(pool.ran("open"), 1);
        host.stop().await;
        assert_eq!(pool.ran("close"), 1);
    })
    .await;
}

// SimlockDeviceHost.test.ts:298
#[tokio::test]
async fn reports_its_platforms_unavailable_when_the_gateway_refuses_the_agent_token() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let host = pool.host(SimlockDeviceHostConfig {
            agent_token: literal("revoked"),
            ..config()
        });
        assert_eq!(
            host.platform_availability("ios").await,
            json!({
                "platform": "ios",
                "available": false,
                "reason": "The Simlock gateway refused the agent token for Device pool.",
            })
        );
        let summary = host.summary().await.unwrap();
        let platforms = summary["platforms"].as_array().unwrap();
        assert_eq!(platforms.len(), 2);
        assert!(
            platforms
                .iter()
                .all(|platform| platform["available"] == false)
        );
        host.stop().await;
    })
    .await;
}

// SimlockDeviceHost.test.ts:313
#[tokio::test]
async fn sends_saved_and_machine_tokens_only_to_the_gateway_each_belongs_to() {
    in_time(async {
        let elsewhere = "https://elsewhere.example:4700";
        let saved = SavedSimlockToken {
            gateway_url: config().gateway_url,
            agent_token: literal("saved-token"),
        };
        let secrets = Secrets(HashMap::new());
        let resolved =
            resolve_simlock_token(&secrets, elsewhere, Some(saved), &HashMap::new()).await;
        assert_eq!(resolved, Ok(None));

        let pool = Arc::new(Pool::default());
        let availability = async |base_url: &str| {
            let config = SimlockDeviceHostConfig {
                agent_token: literal(""),
                ..config()
            };
            let host = pool.host_on(config, machine(base_url));
            let result = host.platform_availability("ios").await;
            host.stop().await;
            result
        };
        assert_eq!(
            availability(AGENT_DEVICE).await,
            json!({ "platform": "ios", "available": true })
        );
        let requests = lock(&pool.requests).len();
        assert_eq!(
            availability(&format!("{elsewhere}/v1/agent-device")).await,
            json!({
                "platform": "ios",
                "available": false,
                "reason": "Add an agent token for Device pool in Settings.",
            })
        );
        assert_eq!(lock(&pool.requests).len(), requests);
    })
    .await;
}

// SimlockDeviceHost.test.ts:353
#[tokio::test]
async fn reads_its_agent_token_from_the_secret_provider_the_setting_names() {
    in_time(async {
        let secret = ("simlock#token".to_owned(), "agent-token".to_owned());
        let pool = Arc::new(Pool {
            secrets: HashMap::from([secret]),
            ..Pool::default()
        });
        let host = pool.host(SimlockDeviceHostConfig {
            agent_token: token_source(),
            ..config()
        });
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        let lease_id = ready.devices.boot(&iphone, None).await.unwrap();
        let binding = ready
            .devices
            .agent_endpoint(&lease_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(binding.token, "agent-token");
        host.stop().await;
        assert_eq!(pool.ran("close"), 1);
    })
    .await;
}

// SimlockDeviceHost.test.ts:370
#[tokio::test]
async fn fails_instead_of_using_this_machines_token_when_its_secret_cannot_be_read() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let config = SimlockDeviceHostConfig {
            agent_token: token_source(),
            ..config()
        };
        let host = pool.host_on(config, machine(AGENT_DEVICE));
        let availability = host.platform_availability("ios").await;
        assert_eq!(availability["available"], false);
        let reason = availability["reason"].as_str().unwrap();
        assert!(reason.contains("secret provider \"homelab\""), "{reason}");
        assert!(lock(&pool.requests).is_empty());
        host.stop().await;
    })
    .await;
}

// SimlockDeviceHost.test.ts:388
#[tokio::test]
async fn lists_a_platform_again_as_soon_as_its_workers_return() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let host = pool.host(config());
        let ready = ready(&host).await;
        pool.set_catalog(json!({ "platforms": [] }));
        assert!(devices(&ready).await.is_empty());
        // Mid-reconnect, the gateway knows the Android models but no worker that makes them.
        let mut reconnecting = catalog();
        reconnecting["platforms"][1]["modelWorkers"] = json!({ "Pixel 9": [], "Pixel 8": [] });
        pool.set_catalog(reconnecting);
        let android = |devices: Vec<Value>| devices.iter().any(|it| it["platform"] == "android");
        assert!(!android(devices(&ready).await));
        pool.set_catalog(catalog());
        assert!(android(devices(&ready).await));
        host.stop().await;
    })
    .await;
}

// SimlockDeviceHost.test.ts:412
#[tokio::test]
async fn closes_the_session_of_a_failed_open_so_no_lease_is_left_behind() {
    in_time(async {
        let pool = Arc::new(Pool {
            fail_open: Some(json!({
                "error": { "message": "No device matches.", "hint": "Retry." },
            })),
            ..Pool::default()
        });
        let host = pool.host(SimlockDeviceHostConfig {
            max_leases: 1,
            ..config()
        });
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        let failure = ready.devices.boot(&iphone, None).await.unwrap_err();
        let failure = device_error(&failure);
        assert_eq!(failure["_tag"], "DeviceBootError");
        assert_eq!(failure["cause"]["message"], "No device matches. Retry.");
        assert_eq!(pool.ran("close"), 1);
        // The failed open freed its slot.
        let again = ready.devices.boot(&iphone, None).await.unwrap_err();
        assert_eq!(device_error(&again)["_tag"], "DeviceBootError");
        host.stop().await;
    })
    .await;
}

// SimlockDeviceHost.test.ts:430
#[tokio::test]
async fn tells_the_user_what_agent_device_reported_when_a_device_fails_to_open() {
    in_time(async {
    for (failure, expected) in [
        (
            json!({
                "success": false,
                "error": {
                    "code": "COMMAND_FAILED",
                    "message": "Invalid daemon response",
                    "cause": {
                        "message": "Unexpected non-whitespace character after JSON at position 4",
                    },
                    "hint": "Retry with --debug and inspect diagnostics log for details.",
                    "details": { "requestId": "22a6bf10a567b2a1", "line": "404 Not Found" },
                },
            }),
            vec!["Invalid daemon response", "404 Not Found"],
        ),
        // A details bag without a usable response line still keeps agent-device's message.
        (
            json!({ "error": { "message": "Invalid daemon response", "details": { "line": 17 } } }),
            vec!["Invalid daemon response"],
        ),
    ] {
        let pool = Arc::new(Pool {
            fail_open: Some(failure),
            ..Pool::default()
        });
        let host = pool.host(config());
        let ready = ready(&host).await;
        let device = first_device(&ready).await;
        let error = ready.devices.boot(&device, None).await.unwrap_err();
        let diagnostics = device_error(&error)["diagnostics"].as_str().unwrap();
        for part in expected {
            assert!(diagnostics.contains(part), "{diagnostics}");
        }
        host.stop().await;
    }
    })
    .await;
}

// SimlockDeviceHost.test.ts:471
#[tokio::test]
async fn keeps_a_watched_lease_renewed_and_stops_listing_it_once_simlock_ends_it() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let host = pool.host(config());
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        let lease_id = ready.devices.boot(&iphone, None).await.unwrap();

        pool.clock.adjust(120).await;
        let renewal = format!("POST /v1/leases/{lease_id}/renew");
        assert!(lock(&pool.requests).contains(&renewal));
        assert!(lists(&ready, &lease_id).await);

        *lock(&pool.renew_status) = 404;
        pool.clock.adjust(120).await;
        assert!(!lists(&ready, &lease_id).await);
        host.stop().await;
        assert_eq!(pool.ran("close"), 0);
    })
    .await;
}

// SimlockDeviceHost.test.ts:496
#[tokio::test]
async fn keeps_a_watched_lease_renewed_when_the_gateway_caps_lease_ttls() {
    in_time(async {
        let pool = Arc::new(Pool {
            max_ttl_ms: Some(5 * 60_000),
            ..Pool::default()
        });
        let host = pool.host(config());
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        let lease_id = ready.devices.boot(&iphone, None).await.unwrap();
        pool.clock.adjust(6 * 60).await;
        assert!(lists(&ready, &lease_id).await);
        host.stop().await;
    })
    .await;
}

fn holding_pool() -> (Arc<Pool>, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (entered, has_entered) = oneshot::channel();
    let (proceed, may_proceed) = oneshot::channel();
    let hold = Hold {
        entered,
        proceed: may_proceed,
    };
    let pool = Pool {
        hold_open: Mutex::new(Some(hold)),
        ..Pool::default()
    };
    (Arc::new(pool), has_entered, proceed)
}

// SimlockDeviceHost.test.ts:511
#[tokio::test]
async fn returns_a_lease_whose_open_finishes_after_the_host_stopped() {
    in_time(async {
        let (pool, has_entered, proceed) = holding_pool();
        let host = pool.host(config());
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        let opening = {
            let ready = ready.clone();
            tokio::spawn(async move { ready.devices.boot(&iphone, None).await })
        };
        has_entered.await.unwrap();
        host.stop().await;
        proceed.send(()).unwrap();
        assert!(opening.await.unwrap().is_err());
        assert_eq!(pool.ran("close"), 1);
        assert!(
            devices(&ready)
                .await
                .iter()
                .all(|device| device["booted"] == false)
        );
    })
    .await;
}

// SimlockDeviceHost.test.ts:531
#[tokio::test]
async fn holds_a_lease_for_its_full_maximum_age_then_returns_it() {
    in_time(async {
        let pool = Arc::new(Pool::default());
        let host = pool.host(SimlockDeviceHostConfig {
            max_lease_minutes: 5,
            ..config()
        });
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        ready.devices.boot(&iphone, None).await.unwrap();
        pool.clock.adjust(299).await;
        assert_eq!(pool.ran("close"), 0);
        pool.clock.adjust(1).await;
        assert_eq!(pool.ran("close"), 1);
    })
    .await;
}

#[tokio::test]
async fn a_caller_that_goes_away_still_closes_the_session_and_frees_its_slot() {
    in_time(async {
        let (pool, has_entered, _proceed) = holding_pool();
        let host = pool.host(SimlockDeviceHostConfig {
            max_leases: 1,
            ..config()
        });
        let ready = ready(&host).await;
        let iphone = first_device(&ready).await;
        let opening = {
            let (ready, iphone) = (ready.clone(), iphone.clone());
            tokio::spawn(async move { ready.devices.boot(&iphone, None).await })
        };
        has_entered.await.unwrap();
        opening.abort();
        assert!(opening.await.unwrap_err().is_cancelled());
        // The cleanup removes the session's folder last, before its slot is free.
        let lease_id = loop {
            match ready.devices.boot(&iphone, None).await {
                Ok(lease_id) => break lease_id,
                Err(_) => tokio::task::yield_now().await,
            }
        };
        assert_eq!(pool.ran("close"), 1);
        assert!(lists(&ready, &lease_id).await);
        host.stop().await;
        assert_eq!(pool.ran("close"), 2);
    })
    .await;
}
