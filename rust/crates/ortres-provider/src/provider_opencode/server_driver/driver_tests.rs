//! Port of `packages/provider-opencode/src/server/driver.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::provider_core::server_driver_snapshot::DriverSnapshot;
use crate::provider_core::server_driver_snapshot_test_support::{create_input, snapshot_services};
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::BoxFuture as MaintenanceFuture;
use crate::server_mcp_provider_sessions;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireSession, last_item, last_turn, selection,
};
use crate::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy,
};
use crate::provider_core::server_driver::ProviderInstance;
use crate::provider_core::server_provider_continuation_requests;
use crate::provider_core::server_snapshot::ManagedServerProvider;
use crate::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput as AskedThreadTitle;
use crate::provider_opencode::server_adapter::OPEN_CODE_PROVIDER_CAPABILITIES_V2;
use crate::provider_opencode::server_adapter::active_open_code_turn::OPENCODE_FLAVOR;
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_adapter::task_session_id::{
    OpenCodeProviderHost,
};
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::tests::{
    Script, runtime,
};
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    ChildProcessCommand, ChildProcessHandle, ChildProcessSpawner,
};
use crate::provider_opencode::server_open_code_sdk_client::create_opencode_client;
use crate::provider_opencode::server_open_code_sdk_client::tests::{SdkRequest, read_request};
use crate::provider_opencode::server_v2_open_code2_client::{
    HttpMethod, HttpRequest, HttpResponse, HttpSendFn, basic_authorization, reqwest_http,
};
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::Services;
#[cfg(unix)]
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::HostResolverServices;
use crate::provider_opencode::server_v2_open_code2_service::ServiceFuture;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the fake server answers; `None` never answers.
pub(crate) type Reply = Arc<dyn Fn(&str, &str) -> Option<(u16, String)> + Send + Sync>;

/// A local HTTP server; `reply` gets the path and the query.
pub(crate) async fn serve(reply: Reply) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let reply = Arc::clone(&reply);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut chunk = [0_u8; 4096];
                while !head.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(read) if read > 0 => head.extend_from_slice(&chunk[..read]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let target = head.split_whitespace().nth(1).unwrap_or_default();
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let Some((status, body)) = reply(path, query) else {
                    std::future::pending::<()>().await;
                    return;
                };
                let response = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    url
}

/// The `--version` answer of the fake CLI, and every server it was asked to start.
#[derive(Clone, Default)]
pub(crate) struct Cli {
    pub(crate) version: Arc<Mutex<Option<String>>>,
    /// A mise shim that cannot install offline.
    needs_network: bool,
    /// The url a started server prints; without one the start fails.
    pub(crate) server: Option<String>,
    pub(crate) starts: Arc<Mutex<Vec<&'static str>>>,
    probes: Arc<Mutex<Vec<Option<String>>>>,
    binaries: Arc<Mutex<Vec<String>>>,
    /// The environment of every server it was asked to start.
    server_environments: Arc<Mutex<Vec<HashMap<String, String>>>>,
}

impl Cli {
    pub(crate) fn printing(version: &str) -> Self {
        let cli = Self::default();
        *lock(&cli.version) = Some(version.to_owned());
        cli
    }

    fn script(&self, command: &ChildProcessCommand) -> Script {
        lock(&self.binaries).push(command.command.clone());
        let variable = |name: &str| {
            command
                .env
                .as_ref()
                .and_then(|env| env.get(name))
                .cloned()
                .flatten()
        };
        if command.args.iter().any(|arg| arg == "--version") {
            let offline = variable("MISE_OFFLINE");
            lock(&self.probes).push(offline.clone());
            let refused = self.needs_network && offline.as_deref() == Some("1");
            return match lock(&self.version).clone() {
                Some(version) if !refused => Script {
                    stdout: vec![format!("{version}\n").into_bytes()],
                    exit: Some(0),
                    ..Script::default()
                },
                _ => Script {
                    stderr: vec![b"mise ERROR Failed to install opencode@latest".to_vec()],
                    exit: Some(1),
                    ..Script::default()
                },
            };
        }
        let environment = command.env.iter().flatten();
        let environment =
            environment.filter_map(|(name, value)| Some((name.clone(), value.clone()?)));
        lock(&self.server_environments).push(environment.collect());
        // Only OpenCode 2 is started with its password in this variable.
        lock(&self.starts).push(if variable("OPENCODE_PASSWORD").is_some() {
            "start"
        } else {
            "start-1.x"
        });
        match &self.server {
            Some(url) => Script {
                stdout: vec![format!("opencode server listening on {url}\n").into_bytes()],
                ..Script::default()
            },
            None => Script {
                spawn_error: Some("reached a server path".to_owned()),
                ..Script::default()
            },
        }
    }
}

impl ChildProcessSpawner for Cli {
    fn spawn(
        &self,
        command: ChildProcessCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>> {
        runtime("linux", vec![self.script(&command)])
            .1
            .spawn(command)
    }
}

/// Answers no version lookup.
struct NoVersions;

impl RegistryClient for NoVersions {
    fn get(
        &self,
        _url: String,
        _accept: &'static str,
    ) -> MaintenanceFuture<Result<(u16, String), String>> {
        Box::pin(std::future::ready(Err("no network".to_owned())))
    }
}

/// No OpenCode service is registered.
struct NoService;

impl OpenCodeService for NoService {
    fn discover(&self, _file: String, _version: Option<String>) -> ServiceFuture<Option<String>> {
        Box::pin(std::future::ready(None))
    }

    fn stop(&self, _file: String) -> ServiceFuture<Result<(), String>> {
        Box::pin(std::future::ready(Ok(())))
    }

    fn ensure(
        &self,
        _file: String,
        _command: Vec<String>,
        _env: ProcessEnv,
    ) -> ServiceFuture<Result<(), String>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Stands where the OpenCode 2 adapter will: the real one does not exist in Rust.
struct TestV2Adapter {
    instance_id: String,
    supports_native_goals: Option<bool>,
    opened: Arc<Mutex<Vec<String>>>,
}

impl ProviderAdapterV2 for TestV2Adapter {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn driver(&self) -> &str {
        "opencode"
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        let mut capabilities = OPEN_CODE_PROVIDER_CAPABILITIES_V2.clone();
        capabilities["turns"]["supportsNativeGoals"] = json!(self.supports_native_goals);
        async move { Ok(capabilities) }.boxed()
    }

    fn plan_selection_transition(
        &self,
        _input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        panic!("no transition is planned")
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        lock(&self.opened).push(input.thread_id.clone());
        let error = ProviderAdapterV2Error::OpenSession {
            driver: "opencode".to_owned(),
            provider_session_id: input.provider_session_id,
            requires_sign_in: None,
            cause: None,
        };
        async move { Err(error) }.boxed()
    }
}

#[derive(Clone, Default)]
pub(crate) struct Setup {
    pub(crate) cli: Cli,
    pub(crate) config: OpenCodeSettings,
    disabled: bool,
    home: Option<String>,
    pub(crate) environment: Vec<Value>,
    with_v2: bool,
    v2_native_goals: Option<bool>,
    opened: Arc<Mutex<Vec<String>>>,
    go_usage_url: String,
    /// Answers OpenCode 2 in process, so that virtual time is safe.
    http: Option<HttpSendFn>,
    host_settings: Option<Value>,
    background: bool,
    maintenance: Option<Services>,
    logs: Arc<Mutex<Vec<String>>>,
    virtual_deadlines: bool,
}

impl Setup {
    /// OpenCode 2.0.18 installed, no configured server.
    pub(crate) fn v2() -> Self {
        Self {
            cli: Cli::printing("opencode v2.0.18"),
            config: OpenCodeSettings::default(),
            ..Self::default()
        }
    }

    fn external(url: &str) -> Self {
        let mut setup = Self::v2();
        setup.config.server_url = url.to_owned();
        setup.config.server_password = json!("secret");
        setup
    }

    async fn create(&self) -> (ProviderInstance, DriverSnapshot<OpenCodeSettings>) {
        let mut input = create_input("opencode-test", self.config.clone());
        input.enabled = !self.disabled;
        input.environment = self.environment.clone();
        create_open_code_provider_instance(OPENCODE_FLAVOR.clone(), input, self.env())
            .await
            .expect("instance")
    }

    pub(crate) fn env(&self) -> OpenCodeDriverEnv {
        let directory = std::env::temp_dir().to_string_lossy().into_owned();
        let (mut open_code, _, _) = runtime(ortres_shared::host_process::platform(), Vec::new());
        open_code.spawner = Arc::new(self.cli.clone());
        open_code.create_opencode_client = Arc::new(|config| create_opencode_client(&config));
        let mut services = snapshot_services(Arc::new(|_, _, _, _| {
            panic!("the driver spawns through OpenCode's runtime")
        }));
        services.http_client = Arc::new(NoVersions);
        let logs = Arc::clone(&self.logs);
        services.log_error = Arc::new(move |line| lock(&logs).push(line.to_owned()));
        if let Some(settings) = self.host_settings.clone() {
            services.get_settings = Arc::new(move || Ok(settings.clone()));
        }
        let background = self.background;
        services.should_run_background_work = Arc::new(move |_| background);
        if let Some(maintenance) = &self.maintenance {
            services.maintenance = Arc::clone(maintenance);
        }
        // The version probe and the 2.x client share one transport, as they share `HttpClient`.
        let send = self
            .http
            .clone()
            .unwrap_or_else(|| reqwest_http(reqwest::Client::new()));
        let probed = Arc::clone(&send);
        let virtual_deadlines = self.virtual_deadlines;
        OpenCodeDriverEnv {
            adapter: OpenCodeAdapterV2DriverServices {
                id_allocator: Arc::default(),
                runtime: Arc::new(open_code),
                host: OpenCodeProviderHost {
                    cwd: directory.clone(),
                    base_dir: directory.clone(),
                    compatibility: Arc::new(|_, _| None),
                    resolve_attachment_path: Arc::new(|_| None),
                    resolve_extracted_text_path: None,
                },
                mcp_sessions: server_mcp_provider_sessions::layer(),
                continuation_requests: server_provider_continuation_requests::layer(),
                log_warning: Arc::new(|_, _| {}),
                native_event_logger: None,
                gateway_access: None,
                server_owner: None,
                host_environment: HashMap::new(),
                home: self.home.clone().unwrap_or_else(|| directory.clone()),
                platform: ortres_shared::host_process::platform().to_owned(),
            },
            snapshot: services,
            http_get: Arc::new(move |url, authorization| {
                let response = probed(HttpRequest {
                    method: HttpMethod::Get,
                    url,
                    params: Vec::new(),
                    headers: authorization
                        .map(|value| ("authorization".to_owned(), value))
                        .into_iter()
                        .collect(),
                    body: None,
                });
                Box::pin(async move {
                    let response = response.await?;
                    let status = response.status;
                    let content_type = response.headers.get("content-type").cloned();
                    let body = response.bytes().await.map_err(|error| error.to_string())?;
                    Ok((
                        status,
                        content_type,
                        String::from_utf8_lossy(&body).into_owned(),
                    ))
                })
            }),
            open_code2_client: OpenCode2Client::make(send),
            open_code2_adapter: self.with_v2.then(|| {
                let (supports_native_goals, opened) =
                    (self.v2_native_goals, Arc::clone(&self.opened));
                Arc::new(move |instance_id: &str, _server| {
                    Arc::new(TestV2Adapter {
                        instance_id: instance_id.to_owned(),
                        supports_native_goals,
                        opened: Arc::clone(&opened),
                    }) as Arc<dyn ProviderAdapterV2>
                }) as OpenCode2AdapterFactory
            }),
            id_allocator: Arc::default(),
            log_info: Arc::new(|_, _| {}),
            service: Arc::new(NoService),
            go_usage_url: self.go_usage_url.clone(),
            // Settling pauses pass at once and deadlines never do, unless the test's own paused
            // clock is to run them.
            keep_owner: Arc::new(|_| {}),
            sleep: Arc::new(move |duration| {
                async move {
                    if virtual_deadlines {
                        tokio::time::sleep(duration).await;
                    } else if duration < Duration::from_secs(2) {
                        tokio::task::yield_now().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }
                .boxed()
            }),
        }
    }
}

async fn refreshed(snapshot: &DriverSnapshot<OpenCodeSettings>) -> Value {
    json!(snapshot.refresh().await)
}

fn model_info(provider: &str, id: &str) -> Value {
    json!({
        "id": id,
        "modelID": id,
        "providerID": provider,
        "name": id,
        "package": "@opencode/ai/providers/openai-compatible",
        "settings": {},
        "compatibility": {},
        "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
        "variants": [],
        "time": { "released": 1_789_516_800_000_i64 },
        "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }],
        "status": "active",
        "enabled": true,
        "limit": { "context": 1_000_000, "output": 65536 },
    })
}

fn info_body() -> String {
    let paths = json!({ "tmp": "/tmp" });
    json!({ "version": "2.0.18", "pid": 1, "urls": [], "paths": paths }).to_string()
}

fn located(data: Value) -> Option<(u16, String)> {
    Some((
        200,
        json!({ "location": { "directory": "/work" }, "data": data }).to_string(),
    ))
}

/// An OpenCode 2 server with one model, and `models` more for the project.
fn open_code2(unavailable: &'static str) -> Reply {
    Arc::new(move |path, query| {
        let project = query.contains("project-with-config");
        match path {
            "/api/info" => Some((200, info_body())),
            "/api/model" | "/api/provider" if project && path == unavailable => {
                Some((503, "{}".to_owned()))
            }
            "/api/provider" => located(json!([])),
            "/api/model" if project => located(json!([
                model_info("opencode", "big-pickle"),
                model_info("uni", "medium-gpt"),
            ])),
            "/api/model" => located(json!([model_info("opencode", "big-pickle")])),
            "/api/skill" => located(json!([
                { "id": "plum", "name": "plum", "path": "/work/.opencode/skills/plum/SKILL.md" },
            ])),
            "/api/command" => located(json!([{ "name": "init", "description": "setup" }])),
            _ => Some((404, "{}".to_owned())),
        }
    })
}

fn slugs(snapshot: &Value) -> Vec<&str> {
    let mut slugs: Vec<&str> = snapshot["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["slug"].as_str())
        .collect();
    slugs.sort_unstable();
    slugs
}

async fn open_session(
    instance: &ProviderInstance,
) -> Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error> {
    let adapter = &instance.orchestration_adapter;
    let policy: ProviderAdapterV2RuntimePolicy = serde_json::from_value(json!({
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "cwd": null,
    }))
    .expect("policy");
    adapter
        .open_session(ProviderAdapterV2OpenSessionInput {
            thread_id: "thread".to_owned(),
            provider_session_id: "session".to_owned(),
            model_selection: serde_json::from_value(
                json!({ "instanceId": "opencode-test", "model": "opencode/big-pickle" }),
            )
            .expect("selection"),
            runtime_policy: policy,
            prompt_suggestions: None,
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
        })
        .await
}

async fn native_goals(instance: &ProviderInstance) -> Option<bool> {
    let capabilities = instance
        .orchestration_adapter
        .get_capabilities()
        .await
        .expect("capabilities");
    capabilities["turns"]["supportsNativeGoals"].as_bool()
}

async fn title(instance: &ProviderInstance) -> bool {
    let generation = &instance.text_generation;
    let selection = serde_json::from_value(
        json!({ "instanceId": "opencode-test", "model": "opencode/big-pickle" }),
    )
    .expect("selection");
    generation
        .generate_thread_title(
            &std::env::temp_dir().to_string_lossy(),
            &selection,
            AskedThreadTitle {
                message: "hello".to_owned(),
                linked_context: None,
                project_title: None,
                previous_title: None,
                fork_source: None,
                attachments: None,
                instructions: None,
            },
        )
        .await
        .is_ok()
}

// driver.test.ts:49
#[test]
fn only_probes_a_locally_configured_open_code_servers_installed_cli() {
    for local in [
        "http://127.0.0.1:35768",
        "http://127.255.255.254:4096",
        "http://localhost:4096",
        "http://[::1]:4096",
    ] {
        assert!(is_local_open_code_server_url(local), "{local}");
    }
    for remote in [
        "http://127.example.com:4096",
        "http://128.0.0.1:4096",
        "https://remote.example.com:4096",
        "",
        "file:///tmp/opencode",
    ] {
        assert!(!is_local_open_code_server_url(remote), "{remote}");
    }
}

// driver.test.ts:282
#[tokio::test]
async fn discovers_models_through_a_home_relative_open_code_wrapper() {
    let url = serve(Arc::new(|path, _| {
        let body = match path {
            "/global/health" => json!({ "healthy": true, "version": "1.18.32" }),
            "/provider" => json!({
                "connected": ["opencode"],
                "default": {},
                "all": [{ "id": "opencode", "name": "OpenCode", "models": {
                    "big-pickle": { "id": "big-pickle", "name": "Big Pickle" },
                } }],
            }),
            _ => json!([]),
        };
        Some((200, body.to_string()))
    }))
    .await;
    let home = tempfile::tempdir().expect("home");
    let mut setup = Setup {
        cli: Cli::printing("1.18.32"),
        home: Some(home.path().to_string_lossy().into_owned()),
        ..Setup::default()
    };
    setup.cli.server = Some(url);
    setup.config.binary_path = "~/opencode".to_owned();
    let (_instance, snapshot) = setup.create().await;
    let checked = refreshed(&snapshot).await;
    assert_eq!(checked["status"], "ready");
    assert_eq!(checked["version"], "1.18.32");
    assert_eq!(slugs(&checked), ["opencode/big-pickle"]);
    let expanded = ortres_paths::expand_home_path("~/opencode", &setup.home.clone().expect("home"));
    assert!(
        lock(&setup.cli.binaries)
            .iter()
            .all(|binary| *binary == expanded)
    );
}

// driver.test.ts:373
#[tokio::test]
async fn never_starts_a_1x_server_for_an_open_code_2_instance() {
    let setup = Setup::v2();
    let (instance, _snapshot) = setup.create().await;
    assert!(!title(&instance).await);
    assert_eq!(*lock(&setup.cli.starts), ["start"]);
}

// driver.test.ts:388
#[tokio::test]
async fn reports_the_installed_cli_version_independently_of_the_loopback_server() {
    for installed in [Some("2.1.2"), None] {
        let url = serve(open_code2("")).await;
        let mut setup = Setup::external(&url);
        setup.cli = Cli::printing(
            &installed.map_or_else(|| "unrecognized".to_owned(), |v| format!("opencode v{v}")),
        );
        let (_instance, snapshot) = setup.create().await;
        let checked = refreshed(&snapshot).await;
        assert_eq!(checked["version"], "2.0.18");
        assert_eq!(checked["installedVersion"].as_str(), installed);
        let maintenance = snapshot.resolve_maintenance(true).await;
        assert_eq!(maintenance.package_name.as_deref(), Some("@opencode/cli"));
        let probes = lock(&setup.cli.probes).clone();
        assert!(!probes.is_empty());
        assert!(probes.iter().all(|offline| offline.as_deref() == Some("1")));
    }
}

// driver.test.ts:421
#[tokio::test]
async fn skips_the_installed_cli_probe_when_a_localhost_provider_is_disabled() {
    let mut setup = Setup::external("http://127.0.0.1:4096");
    setup.disabled = true;
    let (_instance, snapshot) = setup.create().await;
    let checked = refreshed(&snapshot).await;
    assert_eq!(checked["enabled"], false);
    assert!(lock(&setup.cli.probes).is_empty());
}

fn lazy_mise_shim() -> Setup {
    let mut setup = Setup::v2();
    setup.cli.needs_network = true;
    setup.with_v2 = true;
    setup
}

// driver.test.ts:442; the test adapter stands in.
#[tokio::test]
async fn opens_a_session_through_open_code_2_that_a_lazy_mise_shim_installs_on_first_use() {
    let setup = lazy_mise_shim();
    let (instance, _snapshot) = setup.create().await;
    assert!(open_session(&instance).await.is_err());
    assert_eq!(*lock(&setup.opened), ["thread"]);
    assert!(lock(&setup.cli.starts).is_empty());
    // The session's probe went online and its result is what hot reads use.
    assert_eq!(lock(&setup.cli.probes).last(), Some(&None));
    assert_eq!(native_goals(&instance).await, Some(false));
}

// driver.test.ts:465
#[tokio::test]
async fn does_not_scan_a_workspace_through_a_1x_server_it_could_not_probe_offline() {
    let setup = lazy_mise_shim();
    let (instance, _snapshot) = setup.create().await;
    let scan = instance.snapshot_for_cwd.as_ref().expect("workspaces");
    assert!(scan(".").await.is_err());
    assert!(lock(&setup.cli.starts).is_empty());
}

// driver.test.ts:477
#[tokio::test]
async fn advertises_native_goal_support_only_for_supported_open_code_versions() {
    for version in [
        "1.18.32",
        "opencode v2.0.18",
        "opencode v2.2.4",
        "opencode v2.2.5",
        "opencode v2.2.6",
    ] {
        let mut setup = Setup::v2();
        setup.cli = Cli::printing(version);
        setup.with_v2 = true;
        let (instance, snapshot) = setup.create().await;
        snapshot.resolve_maintenance(true).await;
        assert_eq!(
            native_goals(&instance).await == Some(true),
            version.ends_with("2.2.5") || version.ends_with("2.2.6"),
            "{version}"
        );
    }
}

// driver.test.ts:513; the test adapter stands in, so the connected version is its answer.
#[tokio::test]
async fn uses_the_connected_open_code_version_for_goal_support_after_an_upgrade() {
    let mut setup = Setup::v2();
    setup.cli = Cli::printing("opencode v2.2.4");
    setup.with_v2 = true;
    let (instance, snapshot) = setup.create().await;
    snapshot.resolve_maintenance(true).await;
    assert_eq!(native_goals(&instance).await, Some(false));

    let mut connected = setup.clone();
    connected.v2_native_goals = Some(true);
    let (instance, snapshot) = connected.create().await;
    snapshot.resolve_maintenance(true).await;
    assert_eq!(native_goals(&instance).await, Some(true));
}

// driver.test.ts:588
#[tokio::test]
async fn answers_capability_reads_without_waiting_on_an_unreachable_server() {
    let url = serve(Arc::new(|_, _| None)).await;
    let (instance, _snapshot) = Setup::external(&url).create().await;
    assert_eq!(native_goals(&instance).await, Some(false));
}

// driver.test.ts:602
#[tokio::test]
async fn lists_workspace_skills_from_an_external_server_whose_event_stream_never_answers() {
    for silent in ["/api/debug/location", "/api/event"] {
        let answers = open_code2("");
        let url = serve(Arc::new(move |path, query| {
            if path == silent {
                None
            } else {
                answers(path, query)
            }
        }))
        .await;
        let (instance, _snapshot) = Setup::external(&url).create().await;
        let scan = instance.snapshot_for_cwd.as_ref().expect("workspaces");
        let project = scan("/work/project-with-config").await.expect("snapshot");
        assert_eq!(project["skills"][0]["name"], "plum", "{silent}");
    }
}

// driver.test.ts:842
#[tokio::test]
async fn lists_models_from_an_external_server_that_lacks_the_hosts_directory() {
    let answers = open_code2("");
    let host = std::env::temp_dir().to_string_lossy().into_owned();
    let url = serve(Arc::new(move |path, query| {
        // The host's directory is not on this server, so naming it fails.
        if path == "/api/model" && query.contains("location") {
            Some((404, "{}".to_owned()))
        } else {
            answers(path, query)
        }
    }))
    .await;
    assert!(!host.is_empty());
    let (_instance, snapshot) = Setup::external(&url).create().await;
    assert_eq!(slugs(&refreshed(&snapshot).await), ["opencode/big-pickle"]);
}

// driver.test.ts:933
#[tokio::test]
async fn lists_a_projects_own_models_in_that_projects_snapshot() {
    let url = serve(open_code2("")).await;
    let (instance, snapshot) = Setup::external(&url).create().await;
    refreshed(&snapshot).await;
    let scan = instance.snapshot_for_cwd.as_ref().expect("workspaces");
    let project = scan("/work/project-with-config").await.expect("snapshot");
    assert_eq!(slugs(&project), ["opencode/big-pickle", "uni/medium-gpt"]);
    let other = scan("/work/other-project").await.expect("snapshot");
    assert_eq!(slugs(&other), ["opencode/big-pickle"]);
    assert_eq!(other.get("workspaceModels"), None);
    assert_eq!(other.get("workspaceModelsPending"), None);
}

// driver.test.ts:982
#[tokio::test]
async fn reports_a_projects_catalog_unknown_when_its_read_fails() {
    for unavailable in ["/api/model", "/api/provider"] {
        let url = serve(open_code2(unavailable)).await;
        let (instance, snapshot) = Setup::external(&url).create().await;
        refreshed(&snapshot).await;
        let scan = instance.snapshot_for_cwd.as_ref().expect("workspaces");
        let project = scan("/work/project-with-config").await.expect("snapshot");
        assert_eq!(slugs(&project), ["opencode/big-pickle"], "{unavailable}");
        assert_eq!(project.get("workspaceModels"), None);
        assert_eq!(project["workspaceModelsPending"], true);
    }
}

// driver.test.ts:998
#[tokio::test(start_paused = true)]
async fn does_not_retry_a_rejected_server_password_in_the_background() {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let mut setup = Setup::external("http://127.0.0.1:4096");
    setup.background = true;
    setup.config.server_password = json!("wrong");
    setup.http = Some(in_process(Arc::new(move |_, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        Some((
            401,
            r#"{"_tag":"UnauthorizedError","message":"Authentication required"}"#.to_owned(),
        ))
    })));
    let (_instance, snapshot) = setup.create().await;
    let rejected = wait_for(&snapshot, |snapshot| snapshot["status"] == "error").await;
    assert_eq!(rejected["version"], Value::Null);
    assert_eq!(rejected["auth"]["status"], "unauthenticated");
    // Startup also runs the maintenance enrichment, which probes.
    elapse(5).await;
    let after_rejection = reads.load(Ordering::SeqCst);
    elapse(15 * 60).await;
    assert_eq!(reads.load(Ordering::SeqCst), after_rejection);
}

// driver.test.ts:1030
#[tokio::test]
async fn reads_external_workspace_usage_without_local_credentials() {
    let workspace = json!({
        "workspace": {
            "id": "remote-workspace",
            "name": "Remote workspace",
            "usageURL": "https://opencode.ai/console/remote-workspace",
        },
        "budgets": [{
            "id": "all", "limit": 20, "spent": 15, "scope": "combined", "per": "set",
            "coverage": "all", "models": [], "shared": true, "resetsAt": 1_793_491_200_000_i64,
        }],
    });
    for (status, data, reason) in [
        (200, Value::Null, Some("unsupported")),
        (404, Value::Null, Some("unsupported")),
        (503, Value::Null, Some("probeFailed")),
        (200, workspace.clone(), None),
    ] {
        let answers = open_code2("");
        let url = serve(Arc::new(move |path, query| {
            if path == "/api/experimental/usage/limits" {
                located(data.clone()).map(|(_, body)| (status, body))
            } else {
                answers(path, query)
            }
        }))
        .await;
        let mut setup = Setup::external(&url);
        setup.go_usage_url = format!("{url}/go-usage");
        let (_instance, snapshot) = setup.create().await;
        let usage = refreshed(&snapshot).await["usageLimits"].clone();
        assert_eq!(usage["unavailable"]["reason"].as_str(), reason, "{status}");
        match reason {
            Some(_) => assert_eq!(usage["windows"], json!([])),
            None => {
                assert_eq!(usage["windows"][0]["usedPercent"].as_f64(), Some(75.0));
                assert_eq!(usage["externalUsage"]["label"], "Remote workspace");
                assert_eq!(usage["windows"][0]["providerIds"], json!([]));
            }
        }
    }
}

// driver.test.ts:1280
#[tokio::test]
async fn reads_go_usage_from_a_stored_key_when_the_local_server_has_no_console_workspace() {
    let url = serve(Arc::new(|path, _| match path {
        "/go-usage" => {
            let window = json!({ "percent": 10, "resetsAt": "2026-11-01T00:00:00.000Z" });
            Some((
                200,
                json!({ "usage": { "rolling": window, "weekly": window, "monthly": window } })
                    .to_string(),
            ))
        }
        "/api/info" => Some((200, info_body())),
        _ => located(Value::Null),
    }))
    .await;
    let mut setup = Setup::v2();
    setup.cli.server = Some(url.clone());
    setup.go_usage_url = format!("{url}/go-usage");
    setup.environment = vec![
        json!({
            "name": "OPENCODE_AUTH_CONTENT",
            "sensitive": true,
            "value": r#"{"opencode-go":{"type":"api","key":"test-go-key"}}"#,
        }),
        json!({ "name": "OPENCODE_API_KEY", "sensitive": true, "value": "" }),
    ];
    let (_instance, snapshot) = setup.create().await;
    let usage = refreshed(&snapshot).await["usageLimits"].clone();
    assert_eq!(usage.get("unavailable"), None);
    let kinds: Vec<_> = usage["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|window| window["kind"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(kinds, ["session", "weekly", "monthly"]);
}

// driver.test.ts:1509
#[tokio::test]
async fn lists_a_projects_own_opencode_jsonc_models_on_open_code_1() {
    let url = serve(Arc::new(|path, query| {
        let provider = |id: &str, model: &str| {
            json!({ "id": id, "name": id, "models": {
                model: { "id": model, "name": model, "release_date": "2026-01-01" },
            } })
        };
        if path == "/provider" && query.contains("unreadable") {
            return Some((500, "{}".to_owned()));
        }
        let body = match path {
            "/global/health" => json!({ "healthy": true, "version": "1.18.18" }),
            "/provider" => {
                let mut all = vec![provider("opencode", "big-pickle")];
                if query.contains("project-with-config") {
                    all.push(provider("uni", "medium-gpt"));
                }
                let connected: Vec<_> = all.iter().map(|one| one["id"].clone()).collect();
                json!({ "all": all, "connected": connected, "default": {} })
            }
            _ => json!([]),
        };
        Some((200, body.to_string()))
    }))
    .await;
    let mut setup = Setup {
        cli: Cli::printing("1.18.18"),
        ..Setup::default()
    };
    setup.cli.server = Some(url);
    let (instance, snapshot) = setup.create().await;
    assert_eq!(refreshed(&snapshot).await["status"], "ready");
    let scan = instance.snapshot_for_cwd.as_ref().expect("workspaces");
    let project = scan("/work/project-with-config").await.expect("snapshot");
    assert_eq!(slugs(&project), ["opencode/big-pickle", "uni/medium-gpt"]);
    let other = scan("/work/other-project").await.expect("snapshot");
    assert_eq!(slugs(&other), ["opencode/big-pickle"]);
    assert_eq!(other.get("workspaceModels"), None);
    assert_eq!(other.get("workspaceModelsPending"), None);
    let unreadable = scan("/work/unreadable-project").await.expect("snapshot");
    assert_eq!(slugs(&unreadable), ["opencode/big-pickle"]);
    assert_eq!(unreadable.get("workspaceModels"), None);
    assert_eq!(unreadable["workspaceModelsPending"], true);
}

// driver.test.ts:1541
#[tokio::test]
async fn offers_no_package_update_for_an_unknown_version_and_follows_a_changed_one() {
    let setup = Setup {
        cli: Cli::default(),
        ..Setup::default()
    };
    let (_instance, snapshot) = setup.create().await;
    let unknown = snapshot.resolve_maintenance(true).await;
    assert!(unknown.update.is_none());
    assert_eq!(unknown.package_name, None);
    *lock(&setup.cli.version) = Some("1.18.32".to_owned());
    let v1 = snapshot.resolve_maintenance(true).await;
    assert_eq!(v1.package_name.as_deref(), Some("opencode-ai"));
    *lock(&setup.cli.version) = Some("opencode v2.0.18".to_owned());
    let v2 = snapshot.resolve_maintenance(true).await;
    assert_eq!(v2.package_name.as_deref(), Some("@opencode/cli"));
    assert!(v2.update.is_none());
}

// driver.test.ts:1573; the test adapter stands in.
#[tokio::test]
async fn opens_sessions_through_open_code_2_after_the_binary_is_upgraded_in_place_from_1x() {
    let mut setup = Setup {
        cli: Cli::printing("1.18.18"),
        with_v2: true,
        ..Setup::default()
    };
    setup.config = OpenCodeSettings::default();
    let (instance, snapshot) = setup.create().await;
    // Let the startup status check claim the refresh permit, then wait behind it.
    tokio::task::yield_now().await;
    refreshed(&snapshot).await;
    lock(&setup.cli.starts).clear();
    assert!(open_session(&instance).await.is_err());
    assert_eq!(*lock(&setup.cli.starts), ["start-1.x"]);
    assert!(lock(&setup.opened).is_empty());

    *lock(&setup.cli.version) = Some("opencode v2.2.4".to_owned());
    lock(&setup.cli.starts).clear();
    assert!(open_session(&instance).await.is_err());
    assert_eq!(*lock(&setup.opened), ["thread"]);
    assert!(lock(&setup.cli.starts).is_empty());
}

/// The server of `reply`, without a socket. The event stream is accepted and stays silent.
fn in_process(reply: Reply) -> HttpSendFn {
    Arc::new(move |request| {
        let reply = Arc::clone(&reply);
        async move {
            let (path, query) = target(&request);
            if path == "/api/event" {
                return Ok(silent_events());
            }
            match reply(&path, &query) {
                Some((status, body)) => Ok(response(status, body)),
                None => std::future::pending().await,
            }
        }
        .boxed()
    })
}

fn target(request: &HttpRequest) -> (String, String) {
    let path = reqwest::Url::parse(&request.url)
        .expect("url")
        .path()
        .to_owned();
    let query: Vec<_> = request
        .params
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    (path, query.join("&"))
}

fn response(status: u16, body: String) -> HttpResponse {
    HttpResponse {
        status,
        headers: HashMap::from([("content-type".to_owned(), "application/json".to_owned())]),
        body: futures::stream::iter([Ok(body.into_bytes())]).boxed(),
    }
}

fn silent_events() -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: HashMap::from([("content-type".to_owned(), "text/event-stream".to_owned())]),
        body: futures::stream::pending().boxed(),
    }
}

/// The first snapshot `wanted` accepts, the current one included.
async fn wait_for(
    snapshot: &DriverSnapshot<OpenCodeSettings>,
    wanted: impl Fn(&Value) -> bool,
) -> Value {
    let mut changes = snapshot.stream_changes();
    let mut current = json!(snapshot.get_snapshot().await);
    while !wanted(&current) {
        let next = tokio::time::timeout(Duration::from_secs(3600), changes.next()).await;
        current = match next {
            Ok(next) => json!(next.expect("a published snapshot")),
            Err(_) => panic!("no wanted snapshot; the last one was {current}"),
        };
    }
    current
}

/// `TestClock.adjust`; the test's clock must be paused.
async fn elapse(seconds: u64) {
    tokio::time::sleep(Duration::from_secs(seconds)).await;
}

/// Lets every ready task run without moving the clock.
async fn settle() {
    for _ in 0..500 {
        tokio::task::yield_now().await;
    }
}

// driver.test.ts:643
#[tokio::test(start_paused = true)]
async fn caches_a_cold_directorys_skills_only_after_its_scan_ends() {
    let (scan_ended, scanning) = tokio::sync::watch::channel(false);
    let mut setup = Setup::external("http://127.0.0.1:4096");
    setup.virtual_deadlines = true;
    setup.http = Some(Arc::new(move |request: HttpRequest| {
        let mut scanning = scanning.clone();
        async move {
            let (path, _) = target(&request);
            let skill = |name: &str| {
                json!({ "id": name, "name": name,
                    "path": format!("/work/.opencode/skills/{name}/SKILL.md") })
            };
            let reply = match path.as_str() {
                "/api/info" => Some((200, info_body().replace("2.0.18", "2.2.7"))),
                "/api/event" => return Ok(silent_events()),
                "/api/debug/location" => Some((200, r#"[{"directory":"/work"}]"#.to_owned())),
                "/api/provider" | "/api/model" => {
                    let _ = scanning.wait_for(|ended| *ended).await;
                    located(json!([]))
                }
                "/api/command" => located(json!([{ "name": "init", "description": "setup" }])),
                "/api/skill" if *scanning.borrow() => {
                    located(json!([skill("built-in"), skill("plum")]))
                }
                "/api/skill" => located(json!([skill("built-in")])),
                _ => Some((404, "{}".to_owned())),
            };
            let (status, body) = reply.expect("a reply");
            Ok(response(status, body))
        }
        .boxed()
    }));
    let (instance, _snapshot) = setup.create().await;
    let scan = instance.snapshot_for_cwd.as_ref().expect("workspaces");
    let listed = scan("/work");
    // The event stream says nothing, so the scan wait ends at its own deadline.
    let (listed, ()) = tokio::join!(listed, async {
        elapse(1).await;
        let _ = scan_ended.send(true);
    });
    let listed = listed.expect("snapshot");
    let names: Vec<_> = listed["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|skill| skill["name"].as_str())
        .collect();
    assert!(names.contains(&"plum"), "{names:?}");
}

// driver.test.ts:710
#[tokio::test(start_paused = true)]
async fn recovers_discovery_without_a_manual_refresh() {
    for initial in ["probe", "error", "empty"] {
        let available = Arc::new(AtomicBool::new(false));
        let model_reads = Arc::new(AtomicUsize::new(0));
        let (ready_now, reads) = (Arc::clone(&available), Arc::clone(&model_reads));
        let mut setup = Setup::external("http://127.0.0.1:4096");
        setup.background = true;
        setup.virtual_deadlines = true;
        setup.http = Some(in_process(Arc::new(move |path, _| {
            let ready = ready_now.load(Ordering::SeqCst);
            let internal = |status, message: &str| {
                let body = json!({ "_tag": "InternalServerError", "message": message });
                Some((status, body.to_string()))
            };
            if initial == "probe" && !ready {
                return internal(503, "server starting");
            }
            match path {
                "/api/info" => Some((200, info_body())),
                "/api/model" => {
                    reads.fetch_add(1, Ordering::SeqCst);
                    match (ready, initial) {
                        (true, _) => located(json!([model_info("opencode", "big-pickle")])),
                        (false, "error") => internal(500, "catalog unavailable"),
                        (false, _) => located(json!([])),
                    }
                }
                _ => located(json!([])),
            }
        })));
        let logs = Arc::clone(&setup.logs);
        let failures = move || {
            lock(&logs)
                .iter()
                .filter(|line| line.starts_with("OpenCode discovery failed"))
                .cloned()
                .collect::<Vec<_>>()
        };
        let (_instance, snapshot) = setup.create().await;
        let status = if initial == "empty" {
            "warning"
        } else {
            "error"
        };
        let failed = wait_for(&snapshot, |snapshot| {
            snapshot["installed"] == true && snapshot["status"] == status
        })
        .await;
        assert_eq!(failed["auth"]["status"], "unknown", "{initial}");
        assert_eq!(failed["models"], json!([]));
        if initial == "probe" {
            assert_eq!(failed["version"], Value::Null);
        }
        let logged = failures();
        assert_eq!(logged.len(), 1, "{logged:?}");
        let phase = if initial == "probe" {
            "version"
        } else {
            "models"
        };
        for part in [
            format!("phase={phase}"),
            "serverMode=external".to_owned(),
            "providerInstanceId=opencode-test".to_owned(),
        ] {
            assert!(logged[0].contains(&part), "{}", logged[0]);
        }

        available.store(true, Ordering::SeqCst);
        let ready = wait_for(&snapshot, |snapshot| snapshot["status"] == "ready").await;
        assert_eq!(ready["auth"]["status"], "authenticated", "{initial}");
        assert_eq!(slugs(&ready), ["opencode/big-pickle"]);
        // A refresh that was due before recovery runs within this time.
        elapse(5 * 60).await;
        settle().await;
        let after_recovery = model_reads.load(Ordering::SeqCst);
        elapse(15 * 60).await;
        assert_eq!(model_reads.load(Ordering::SeqCst), after_recovery);
        assert_eq!(failures().len(), 1);
    }
}

// driver.test.ts:953
#[tokio::test(start_paused = true)]
async fn lists_models_added_to_the_config_while_its_managed_server_was_stopped() {
    let added = Arc::new(AtomicBool::new(false));
    let has_more = Arc::clone(&added);
    let mut setup = Setup::v2();
    setup.cli.server = Some("http://127.0.0.1:4096".to_owned());
    setup.http = Some(in_process(Arc::new(move |path, _| match path {
        "/api/info" => Some((200, info_body())),
        "/api/model" => {
            let mut models = vec![model_info("opencode", "big-pickle")];
            if has_more.load(Ordering::SeqCst) {
                models.push(model_info("uni", "medium-gpt"));
            }
            located(json!(models))
        }
        "/api/provider" => located(json!([])),
        _ => Some((
            404,
            r#"{"_tag":"NotFoundError","message":"not found"}"#.to_owned(),
        )),
    })));
    let (instance, snapshot) = setup.create().await;
    let ready = wait_for(&snapshot, |snapshot| snapshot["status"] == "ready").await;
    assert_eq!(slugs(&ready), ["opencode/big-pickle"]);
    // The managed server stops 30 seconds after its last borrower.
    elapse(31).await;
    let starts = lock(&setup.cli.starts).len();
    added.store(true, Ordering::SeqCst);
    // The fake has no session API, so the generation fails once it has borrowed the server.
    let (_, relisted) = tokio::join!(
        title(&instance),
        wait_for(&snapshot, |snapshot| slugs(snapshot).len() > 1)
    );
    assert_eq!(lock(&setup.cli.starts).len(), starts + 1);
    assert_eq!(slugs(&relisted), ["opencode/big-pickle", "uni/medium-gpt"]);
}

// driver.test.ts:1105
#[tokio::test]
async fn recovers_go_usage_without_restarting_a_ready_catalog() {
    // name, demand, interval off, enabled, unsupported
    for (name, demand, interval_off, enabled, unsupported) in [
        ("recovers", true, false, true, false),
        ("skips without demand", false, false, true, false),
        ("respects a disabled interval", true, true, true, false),
        ("skips disabled instances", true, false, false, false),
        ("skips unsupported usage", true, false, true, true),
    ] {
        let usage_reads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&usage_reads);
        let go_usage = serve(Arc::new(move |_, _| {
            let read = counted.fetch_add(1, Ordering::SeqCst);
            let window = json!({ "percent": 10, "resetsAt": "2026-11-01T00:00:00.000Z" });
            Some(match () {
                () if unsupported => (403, String::new()),
                () if read == 0 => (500, String::new()),
                () => (
                    200,
                    json!({ "usage": { "rolling": window, "weekly": window, "monthly": window } })
                        .to_string(),
                ),
            })
        }))
        .await;
        let model_reads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&model_reads);
        let mut setup = Setup::v2();
        setup.cli.server = Some("http://127.0.0.1:4096".to_owned());
        setup.go_usage_url = go_usage;
        setup.background = demand;
        setup.disabled = !enabled;
        setup.host_settings = interval_off.then(|| {
            json!({ "backgroundActivity": {
                "profile": "custom",
                "overrides": { "providerHealthRefreshInterval": 0 },
            } })
        });
        setup.environment = go_key_environment();
        setup.http = Some(in_process(Arc::new(move |path, _| match path {
            "/api/info" => Some((200, info_body())),
            "/api/experimental/usage/limits" => Some((404, "{}".to_owned())),
            "/api/model" => {
                counted.fetch_add(1, Ordering::SeqCst);
                located(json!([model_info("opencode", "big-pickle")]))
            }
            _ => located(json!([])),
        })));
        let (_instance, snapshot) = setup.create().await;
        let failed = if enabled {
            wait_for(&snapshot, |snapshot| {
                snapshot["status"] == "ready" && !snapshot["usageLimits"].is_null()
            })
            .await
        } else {
            settle().await;
            json!(snapshot.get_snapshot().await)
        };
        if enabled {
            assert_eq!(failed["auth"]["status"], "authenticated", "{name}");
        }
        let reason = if enabled && !unsupported {
            "probeFailed"
        } else {
            "unsupported"
        };
        assert_eq!(
            failed["usageLimits"]["unavailable"]["reason"], reason,
            "{name}"
        );
        settle().await;
        let catalog_reads = model_reads.load(Ordering::SeqCst);
        let starts = lock(&setup.cli.starts).len();

        let recovers = enabled && demand && !interval_off && !unsupported;
        if recovers {
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(5 * 60 + 1)).await;
            // The usage request goes over a socket, so its deadline needs the real clock.
            tokio::time::resume();
            wait_for(&snapshot, |snapshot| {
                snapshot["usageLimits"]["windows"]
                    .as_array()
                    .is_some_and(|windows| windows.len() == 3)
            })
            .await;
        }
        tokio::time::pause();
        elapse(15 * 60).await;
        tokio::time::resume();
        let recovered = json!(snapshot.get_snapshot().await);
        let expected = match (enabled, recovers) {
            (false, _) => 0,
            (true, true) => 2,
            (true, false) => 1,
        };
        assert_eq!(usage_reads.load(Ordering::SeqCst), expected, "{name}");
        let kinds: Vec<_> = recovered["usageLimits"]["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|window| window["kind"].as_str())
            .collect();
        if recovers {
            assert!(recovered["usageLimits"]["unavailable"].is_null(), "{name}");
            assert_eq!(kinds, ["session", "weekly", "monthly"], "{name}");
        } else {
            assert_eq!(
                recovered["usageLimits"]["unavailable"]["reason"], reason,
                "{name}"
            );
            assert!(kinds.is_empty(), "{name}");
        }
        assert_eq!(model_reads.load(Ordering::SeqCst), catalog_reads, "{name}");
        assert_eq!(lock(&setup.cli.starts).len(), starts, "{name}");
    }
}

fn go_key_environment() -> Vec<Value> {
    vec![
        json!({
            "name": "OPENCODE_AUTH_CONTENT",
            "sensitive": true,
            "value": r#"{"opencode-go":{"type":"api","key":"test-go-key"}}"#,
        }),
        json!({ "name": "OPENCODE_API_KEY", "sensitive": true, "value": "" }),
    ]
}

// driver.test.ts:1383
#[cfg(unix)]
#[tokio::test]
async fn updates_npm_global_open_code_by_generation_and_upgrades_only_its_own_installers_path() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    let temp = tempfile::tempdir().expect("temp");
    let root = temp.path().canonicalize().expect("canonical");
    let executable = |path: &Path| {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    };
    let npm_global = |prefix: &Path, package: &str, bin: &str| -> PathBuf {
        let target = prefix
            .join("lib/node_modules")
            .join(package)
            .join("bin")
            .join(bin);
        executable(&target);
        let link = prefix.join("bin/opencode");
        std::fs::create_dir_all(prefix.join("bin")).expect("directory");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        link
    };
    let resolve = async |version: &str, binary: &Path| {
        let mut setup = Setup {
            cli: Cli::printing(version),
            maintenance: Some(HostResolverServices::live()),
            environment: vec![json!({ "name": "PATH", "sensitive": false, "value": "" })],
            ..Setup::default()
        };
        setup.config.binary_path = binary.to_string_lossy().into_owned();
        let (_instance, snapshot) = setup.create().await;
        snapshot.resolve_maintenance(true).await.update.clone()
    };
    let (v2, v1) = ("opencode v2.0.18", "1.18.18");
    let v2_prefix = root.join("v2");
    let v1_prefix = root.join("v1");

    let link = npm_global(&v2_prefix, "@opencode/cli", "opencode.exe");
    let update = resolve(v2, &link).await.expect("update");
    assert_eq!(
        update.args,
        [
            "install",
            "-g",
            "--prefix",
            &v2_prefix.to_string_lossy(),
            "--allow-scripts=@opencode/cli",
            "@opencode/cli@latest",
        ]
    );
    let link = npm_global(&v1_prefix, "opencode-ai", "opencode");
    let update = resolve(v1, &link).await.expect("update");
    assert_eq!(
        update.args.last().map(String::as_str),
        Some("opencode-ai@latest")
    );
    assert!(resolve(v2, &v1_prefix.join("bin/opencode")).await.is_none());
    assert!(resolve(v1, &v2_prefix.join("bin/opencode")).await.is_none());

    let launcher = root.join("launcher/opencode");
    let native = root.join(".opencode/bin/opencode");
    executable(&launcher);
    executable(&native);
    for version in [v1, v2] {
        assert!(resolve(version, &launcher).await.is_none());
        let update = resolve(version, &native).await.expect("update");
        assert_eq!(update.args, ["upgrade", "--method", "curl"]);
        let home = update.env.as_ref().and_then(|env| env.get("HOME"));
        assert_eq!(home.map(String::as_str), Some(&*root.to_string_lossy()));
    }
}

const ADAPTER_SESSION: &str = "ses_f148ca2deffeJcwCnRQtb0YFNX";
const ADAPTER_SERVER: &str = "http://127.0.0.1:4096";

/// A request the played server received.
#[derive(Clone)]
struct Received {
    method: HttpMethod,
    url: String,
    authorization: Option<String>,
    body: Option<Value>,
}

fn session_event(kind: &str, mut data: Value) -> Value {
    data["sessionID"] = json!(ADAPTER_SESSION);
    json!({
        "id": format!("evt_{}", kind.replace('.', "")),
        "created": 1,
        "type": kind,
        "data": data,
        "durable": { "aggregateID": ADAPTER_SESSION, "seq": 1, "version": 1 },
    })
}

/// An OpenCode 2 server that runs one turn in `directory`: a prompt starts and ends an execution.
fn playing_a_turn(directory: String, received: Arc<Mutex<Vec<Received>>>) -> HttpSendFn {
    playing(directory, received, |path| {
        if !path.ends_with("/prompt") {
            return Vec::new();
        }
        ["started", "succeeded"]
            .map(|state| session_event(&format!("session.execution.{state}"), json!({})))
            .to_vec()
    })
}

/// An OpenCode 2 server in `directory` that sends the events of `script` for each request's path.
fn playing(
    directory: String,
    received: Arc<Mutex<Vec<Received>>>,
    script: impl Fn(&str) -> Vec<Value> + Send + Sync + 'static,
) -> HttpSendFn {
    let events = tokio::sync::broadcast::Sender::<String>::new(16);
    Arc::new(move |request| {
        let (path, _) = target(&request);
        let authorization = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .map(|(_, value)| value.clone());
        lock(&received).push(Received {
            method: request.method,
            url: request.url.clone(),
            authorization,
            body: request.body.clone(),
        });
        if path == "/api/event" {
            let subscription = events.subscribe();
            let lines = futures::stream::unfold(subscription, |mut subscription| async move {
                let line: String = subscription.recv().await.ok()?;
                Some((Ok(line.into_bytes()), subscription))
            });
            let mut response = silent_events();
            response.body = lines.boxed();
            return async move { Ok(response) }.boxed();
        }
        for event in script(&path) {
            // Without a subscriber the turn never ends, which the test reports.
            let _ = events.send(format!("data: {event}\n\n"));
        }
        let location = json!({ "directory": directory });
        let located = |data: Value| Some(json!({ "location": location, "data": data }));
        let session = json!({
            "id": ADAPTER_SESSION,
            "title": "Prime check",
            "permissions": [],
            "projectID": "global",
            "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
            "cost": 0,
            "tokens": {
                "input": 0,
                "output": 0,
                "reasoning": 0,
                "cache": { "read": 0, "write": 0 },
            },
            "time": { "created": 1, "updated": 1 },
            "location": location,
        });
        let body = match path.as_str() {
            "/api/info" => serde_json::from_str(&info_body()).ok(),
            "/api/model" => located(json!([model_info("opencode", "big-pickle")])),
            "/api/agent" => located(json!([{
                "id": "build",
                "name": "Build",
                "request": { "settings": {}, "headers": {}, "body": {} },
                "mode": "primary",
                "hidden": false,
                "permissions": [],
            }])),
            "/api/provider" | "/api/skill" | "/api/command" | "/api/shell" => located(json!([])),
            "/api/session" => Some(json!({ "data": session })),
            _ if path.ends_with("/permission") || path.ends_with("/form") => {
                Some(json!({ "data": [] }))
            }
            _ if path.ends_with("/prompt") => {
                let id = request.body.as_ref().and_then(|body| body["id"].as_str());
                Some(json!({ "data": {
                    "id": id,
                    "sessionID": ADAPTER_SESSION,
                    "time": { "created": 1 },
                    "type": "user",
                    "payload": { "text": "hi" },
                    "delivery": "steer",
                } }))
            }
            _ => None,
        };
        let response = match body {
            Some(body) => response(200, body.to_string()),
            None => response(204, String::new()),
        };
        async move { Ok(response) }.boxed()
    })
}

/// Opens a session through the instance's own adapter, runs one turn and gives what the server saw.
async fn runs_a_turn(mut setup: Setup) -> (Vec<Received>, String) {
    let directory = std::env::temp_dir().to_string_lossy().into_owned();
    let received = Arc::new(Mutex::new(Vec::new()));
    setup.http = Some(playing_a_turn(directory.clone(), Arc::clone(&received)));
    setup.environment = vec![json!({
        "name": "OPENCODE_D9_MARK",
        "value": "from-the-instance",
        "sensitive": false,
    })];
    let (instance, _snapshot) = setup.create().await;
    let runtime = open_session(&instance).await.expect("session");
    let mut events = runtime.events();
    let model = json!({ "instanceId": "opencode-test", "model": "opencode/big-pickle" });
    let policy = json!({
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "cwd": null,
    });
    let thread = runtime
        .ensure_thread(
            serde_json::from_value(json!({
                "threadId": "thread",
                "title": "Prime check",
                "modelSelection": model,
                "runtimePolicy": policy,
            }))
            .expect("thread input"),
        )
        .await
        .expect("thread");
    let turn = json!({
        "appThread": {
            "id": "thread",
            "title": "Prime check",
            "lineage": {
                "parentThreadId": null,
                "relationshipToParent": null,
                "rootThreadId": "thread",
            },
        },
        "threadId": "thread",
        "runId": "run:d9",
        "runOrdinal": 1,
        "providerTurnOrdinal": 1,
        "attemptId": "attempt:d9",
        "rootNodeId": "node:d9",
        "providerThread": thread,
        "message": {
            "messageId": "message:d9",
            "text": "hi",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        },
        "modelSelection": model,
        "runtimePolicy": policy,
    });
    runtime
        .start_turn(serde_json::from_value(turn).expect("turn input"))
        .await
        .expect("turn");
    let ended = async {
        while let Some(Ok(event)) = events.next().await {
            let event = json!(event);
            if event["type"] == "turn.terminal" {
                return Some(event);
            }
        }
        None
    };
    let ended = tokio::time::timeout(Duration::from_secs(30), ended)
        .await
        .expect("the turn ends")
        .expect("a terminal event");
    assert_eq!(ended["status"], "completed", "{ended}");
    let received = lock(&received).clone();
    (received, directory)
}

/// The session was created and prompted on `ADAPTER_SERVER` with `password`, in the host's folder.
fn assert_reached(received: &[Received], password: &str, directory: &str) {
    let authorization = basic_authorization(password);
    for request in received {
        assert!(request.url.starts_with(ADAPTER_SERVER), "{}", request.url);
        assert_eq!(
            request.authorization.as_deref(),
            Some(authorization.as_str()),
            "{}",
            request.url
        );
    }
    let post = |path: String| {
        let url = format!("{ADAPTER_SERVER}{path}");
        let found = received
            .iter()
            .find(|request| request.method == HttpMethod::Post && request.url == url);
        found.and_then(|request| request.body.clone()).expect(&path)
    };
    let created = post("/api/session".to_owned());
    assert_eq!(created["location"]["directory"], directory);
    assert_eq!(created["title"], "Prime check");
    let prompted = post(format!("/api/session/{ADAPTER_SESSION}/prompt"));
    assert_eq!(prompted["text"], "hi");
}

#[tokio::test]
async fn a_turn_runs_through_the_adapter_on_a_server_the_instance_starts() {
    let mut setup = Setup::v2();
    setup.cli.server = Some(ADAPTER_SERVER.to_owned());
    setup.config.binary_path = "opencode-d9".to_owned();
    let cli = setup.cli.clone();
    let (received, directory) = runs_a_turn(setup).await;
    let environments = lock(&cli.server_environments).clone();
    let environment = environments.first().expect("a started server");
    assert_eq!(environment["OPENCODE_D9_MARK"], "from-the-instance");
    assert!(
        lock(&cli.binaries)
            .iter()
            .all(|binary| binary == "opencode-d9")
    );
    assert_reached(&received, &environment["OPENCODE_PASSWORD"], &directory);
}

#[tokio::test]
async fn a_turn_runs_through_the_adapter_on_a_configured_server() {
    let setup = Setup::external(ADAPTER_SERVER);
    let cli = setup.cli.clone();
    let (received, directory) = runs_a_turn(setup).await;
    assert!(lock(&cli.starts).is_empty());
    assert_reached(&received, "secret", &directory);
}

/// The recorded frames of a Supervised shell command, then a prompt the model provider fails.
fn supervised_script() -> impl Fn(&str) -> Vec<Value> + Send + Sync {
    const MESSAGE: &str = "msg_0eb7c4330001dYFQKuTpfD780v";
    const CALL: &str = "call_function_dhm47qqj6kq7_1";
    let of_message = |kind: &str, mut data: Value| {
        data["assistantMessageID"] = json!(MESSAGE);
        session_event(kind, data)
    };
    let prompts = AtomicUsize::new(0);
    move |path| {
        if path.ends_with("/permission/per_1/reply") {
            return vec![
                session_event(
                    "permission.replied",
                    json!({ "requestID": "per_1", "reply": "once" }),
                ),
                of_message(
                    "session.tool.success",
                    json!({
                        "id": CALL,
                        "content": [{ "type": "text", "text": "FIRST\n" }],
                        "metadata": { "status": "completed", "truncated": false, "exit": 0 },
                        "executed": false,
                    }),
                ),
                of_message(
                    "session.text.ended",
                    json!({ "ordinal": 0, "text": "Done." }),
                ),
                of_message(
                    "session.step.ended",
                    json!({
                        "finish": "stop",
                        "rawFinish": "stop",
                        "cost": 0,
                        "tokens": {
                            "input": 8774,
                            "output": 35,
                            "reasoning": 0,
                            "cache": { "read": 486, "write": 0 },
                        },
                        "files": [],
                    }),
                ),
                session_event("session.execution.succeeded", json!({})),
            ];
        }
        if !path.ends_with("/prompt") {
            return Vec::new();
        }
        let started = session_event("session.execution.started", json!({}));
        if prompts.fetch_add(1, Ordering::SeqCst) > 0 {
            let error = json!({ "type": "provider", "message": "Out of retries" });
            let failed = session_event("session.execution.failed", json!({ "error": error }));
            return vec![started, failed];
        }
        vec![
            started,
            of_message(
                "session.step.started",
                json!({
                    "agent": "build",
                    "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
                    "started": 1,
                }),
            ),
            of_message(
                "session.tool.input.started",
                json!({ "id": CALL, "name": "shell" }),
            ),
            of_message(
                "session.tool.called",
                json!({ "id": CALL, "input": { "command": "echo FIRST" }, "executed": false }),
            ),
            session_event(
                "permission.asked",
                json!({
                    "id": "per_1",
                    "action": "shell",
                    "resources": ["echo FIRST"],
                    "save": ["echo *"],
                    "source": { "type": "tool", "messageID": MESSAGE, "id": CALL },
                }),
            ),
        ]
    }
}

#[tokio::test]
async fn a_whole_turn_with_an_approval_runs_through_the_adapter() {
    let directory = std::env::temp_dir().to_string_lossy().into_owned();
    let received = Arc::new(Mutex::new(Vec::new()));
    let mut setup = Setup::external(ADAPTER_SERVER);
    setup.http = Some(playing(
        directory,
        Arc::clone(&received),
        supervised_script(),
    ));
    let (instance, _snapshot) = setup.create().await;
    let model = || selection("opencode/big-pickle", &[]);
    let adapter = &*instance.orchestration_adapter;
    let mut session =
        WireSession::open_in(adapter, Value::Null, "approval-required", model(), None)
            .await
            .expect("session");

    session.start(1, model()).await;
    let mut events = session.accept_approval().await;
    events.extend(session.collect_turn().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    let replied = lock(&received)
        .iter()
        .find(|request| request.url.ends_with("/permission/per_1/reply"))
        .and_then(|request| request.body.clone())
        .expect("the reply");
    assert_eq!(replied["decision"], "once");
    let command = last_item(&events, "command_execution");
    assert_eq!(command["status"], "completed");
    assert_eq!(command["input"], "echo FIRST");
    assert_eq!(last_item(&events, "assistant_message")["text"], "Done.");
    let turn = last_turn(&events);
    // Input counts the cached tokens too.
    assert_eq!(turn["turnTokenUsage"]["usageStatus"], "complete");
    assert_eq!(turn["turnTokenUsage"]["inputTokens"], 9260);
    assert_eq!(turn["turnTokenUsage"]["cachedInputTokens"], 486);
    assert_eq!(turn["turnTokenUsage"]["outputTokens"], 35);
    assert_eq!(turn["tokenUsage"]["maxTokens"], 1_000_000);

    session.start(2, model()).await;
    let failed = session.collect_turn().await.pop().unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["failure"]["message"], "Out of retries");
}

/// An OpenCode 1 server on loopback. Each request is answered, then the events of `script` go to
/// the open `/event` streams.
async fn serve_open_code1(
    received: Arc<Mutex<Vec<SdkRequest>>>,
    script: impl Fn(&SdkRequest) -> Vec<Value> + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    let events = tokio::sync::broadcast::Sender::<Value>::new(64);
    let script = Arc::new(script);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (events, script) = (events.clone(), Arc::clone(&script));
            let received = Arc::clone(&received);
            tokio::spawn(async move {
                let request = read_request(&mut stream).await;
                lock(&received).push(request.clone());
                if request.path == "/event" {
                    let mut subscription = events.subscribe();
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                    let mut frame = format!(
                        "{head}data: {}\n\n",
                        json!({ "type": "server.connected", "properties": {} })
                    );
                    while stream.write_all(frame.as_bytes()).await.is_ok() {
                        let Ok(event) = subscription.recv().await else {
                            return;
                        };
                        frame = format!("data: {event}\n\n");
                    }
                    return;
                }
                let body = open_code1_body(&request).to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
                for event in script(&request) {
                    // Without a subscriber the turn never ends, which the test reports.
                    let _ = events.send(event);
                }
            });
        }
    });
    url
}

fn open_code1_body(request: &SdkRequest) -> Value {
    let session = json!({ "id": ADAPTER_SESSION, "time": { "created": 1, "updated": 1 } });
    match request.path.as_str() {
        "/global/health" => json!({ "healthy": true, "version": "1.18.32" }),
        "/provider" => {
            let model = json!({
                "id": "big-pickle",
                "name": "Big Pickle",
                "release_date": "2026-01-01",
                "limit": { "context": 200_000, "output": 8_000 },
            });
            let provider =
                json!({ "id": "opencode", "name": "OpenCode", "models": { "big-pickle": model } });
            json!({ "all": [provider], "connected": ["opencode"], "default": {} })
        }
        "/session" => session,
        path if path == format!("/session/{ADAPTER_SESSION}") => session,
        path if path.ends_with("/prompt_async") || path.ends_with("/reply") => json!(true),
        "/session/status" | "/mcp" => json!({}),
        _ => json!([]),
    }
}

/// A Supervised shell command, then a prompt the model provider fails.
fn supervised_open_code1_script() -> impl Fn(&SdkRequest) -> Vec<Value> + Send + Sync {
    let event = |kind: &str, mut properties: Value| {
        properties["sessionID"] = json!(ADAPTER_SESSION);
        json!({ "type": kind, "properties": properties })
    };
    let message = move |mut info: Value| {
        info["sessionID"] = json!(ADAPTER_SESSION);
        event("message.updated", json!({ "info": info }))
    };
    let part = move |mut part: Value| {
        part["sessionID"] = json!(ADAPTER_SESSION);
        part["messageID"] = json!("msg_reply");
        event("message.part.updated", json!({ "part": part }))
    };
    let shell = move |state: Value| {
        part(json!({
            "id": "prt_shell",
            "type": "tool",
            "callID": "call_1",
            "tool": "bash",
            "state": state,
        }))
    };
    let status =
        move |status: &str| event("session.status", json!({ "status": { "type": status } }));
    let input = json!({ "command": "echo FIRST" });
    let prompted = Mutex::new(Vec::<String>::new());
    move |request| {
        let reply = |time: Value| {
            let prompt = lock(&prompted).last().cloned();
            message(json!({
                "id": "msg_reply",
                "role": "assistant",
                "parentID": prompt,
                "time": time,
            }))
        };
        if request.path == "/permission/per_1/reply" {
            return vec![
                event(
                    "permission.replied",
                    json!({ "requestID": "per_1", "reply": "once" }),
                ),
                shell(json!({
                    "status": "completed",
                    "input": input,
                    "output": "FIRST\n",
                    "title": "echo FIRST",
                    "metadata": { "output": "FIRST\n", "exit": 0, "truncated": false },
                    "time": { "start": 1, "end": 2 },
                })),
                part(json!({
                    "id": "prt_text",
                    "type": "text",
                    "text": "Done.",
                    "time": { "start": 2, "end": 3 },
                })),
                part(json!({
                    "id": "prt_step",
                    "type": "step-finish",
                    "reason": "stop",
                    "cost": 0,
                    "tokens": {
                        "input": 8774,
                        "output": 35,
                        "reasoning": 0,
                        "cache": { "read": 486, "write": 0 },
                    },
                })),
                reply(json!({ "created": 2, "completed": 3 })),
                status("idle"),
            ];
        }
        if !request.path.ends_with("/prompt_async") {
            return Vec::new();
        }
        let body: Value = serde_json::from_str(&request.body).expect("a prompt");
        let prompt = body["messageID"].as_str().expect("its id").to_owned();
        let is_second = {
            let mut prompted = lock(&prompted);
            prompted.push(prompt.clone());
            prompted.len() > 1
        };
        let admitted = [
            message(json!({ "id": prompt, "role": "user", "time": { "created": 1 } })),
            status("busy"),
        ];
        let rest = if is_second {
            let error = json!({ "name": "APIError", "data": { "message": "Out of retries" } });
            vec![event("session.error", json!({ "error": error }))]
        } else {
            vec![
                reply(json!({ "created": 2 })),
                shell(json!({
                    "status": "running",
                    "input": input,
                    "title": "echo FIRST",
                    "time": { "start": 1 },
                })),
                event(
                    "permission.asked",
                    json!({
                        "id": "per_1",
                        "permission": "bash",
                        "patterns": ["echo FIRST"],
                        "always": ["echo *"],
                        "metadata": {},
                        "tool": { "messageID": "msg_reply", "callID": "call_1" },
                    }),
                ),
            ]
        };
        [admitted.to_vec(), rest].concat()
    }
}

#[tokio::test]
async fn a_whole_turn_with_an_approval_runs_through_the_open_code_1_adapter() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let url = serve_open_code1(Arc::clone(&received), supervised_open_code1_script()).await;
    let setup = Setup::external(&url);
    let (instance, _snapshot) = setup.create().await;
    let model = || selection("opencode/big-pickle", &[]);
    let adapter = &*instance.orchestration_adapter;
    let mut session =
        WireSession::open_in(adapter, Value::Null, "approval-required", model(), None)
            .await
            .expect("session");

    session.start(1, model()).await;
    let mut events = session.accept_approval().await;
    events.extend(session.collect_turn().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    let command = last_item(&events, "command_execution");
    assert_eq!(command["status"], "completed");
    assert_eq!(command["input"], "echo FIRST");
    assert_eq!(command["output"], "FIRST\n");
    assert_eq!(last_item(&events, "assistant_message")["text"], "Done.");
    let turn = last_turn(&events);
    // Input counts the cached tokens too.
    assert_eq!(turn["turnTokenUsage"]["usageStatus"], "complete");
    assert_eq!(turn["turnTokenUsage"]["inputTokens"], 9260);
    assert_eq!(turn["turnTokenUsage"]["cachedInputTokens"], 486);
    assert_eq!(turn["turnTokenUsage"]["outputTokens"], 35);
    assert_eq!(turn["tokenUsage"]["maxTokens"], 200_000);

    session.start(2, model()).await;
    let failed = session.collect_turn().await.pop().unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["failure"]["message"], "Out of retries");

    let received = lock(&received);
    let of = |path: &str| -> Vec<Value> {
        let sent = received.iter().filter(|request| request.path == path);
        sent.map(|request| serde_json::from_str(&request.body).expect("a body"))
            .collect()
    };
    assert_eq!(of("/permission/per_1/reply"), [json!({ "reply": "once" })]);
    let prompts = of(&format!("/session/{ADAPTER_SESSION}/prompt_async"));
    assert_eq!(prompts.len(), 2);
    let authorization = basic_authorization("secret");
    for request in received.iter() {
        assert_eq!(
            request.header("authorization"),
            Some(&*authorization),
            "{}",
            request.path
        );
        // Nothing of OpenCode 2's API is used but the probe of its version.
        assert!(
            !request.path.starts_with("/api/") || request.path == "/api/info",
            "{}",
            request.path
        );
    }
}
