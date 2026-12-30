//! `builtInDrivers.ts` has no TypeScript tests. The lists are read from its source here, and the
//! instances run through the registry that takes the drivers.

use std::collections::HashMap;
use std::future::ready;
use std::pin::{Pin, pin};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::channel::mpsc;
use ortres_provider::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use ortres_provider::provider_acp_registry::server_adapter::acp_registry_adapter::KiloAcp;
use ortres_provider::provider_acp_registry::server_auth::{
    AcpAuthRuntimeFactory, AcpRegistryAuthCatalog, Runtime as AuthRuntime,
};
use ortres_provider::provider_acp_registry::server_driver::AcpRegistryAuthController;
use ortres_provider::provider_acp_registry::server_kilo_serve::KiloServeEnv;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpError, AcpRegistryCatalog, AcpSessionRuntime, AcpSessionRuntimeFactory,
    AcpSessionRuntimeOptions,
};
use ortres_provider::provider_core::server_driver_snapshot::DriverSnapshotServices;
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::provider_cursor::server_driver::CursorSessions;
use ortres_provider::provider_noname::server_api::{
    NoNameChatInput, NoNameEvent, NoNameHealth, NoNameModels, NoNameRequestError,
};
use ortres_provider::provider_noname::server_bridge::NoNameClient;
use ortres_provider::provider_opencode::server_adapter::input_provider_session_id::OpenCodeAdapterV2DriverServices;
use ortres_provider::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use ortres_provider::provider_opencode::server_open_code_runtime::squashed;
use ortres_provider::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use ortres_provider::provider_opencode::server_open_code_server_ledger;
use ortres_provider::provider_opencode::server_v2_open_code2_client::OpenCode2Client;
use ortres_provider::provider_opencode::server_v2_open_code2_service::{
    OpenCodeService, ServiceFuture,
};
use ortres_provider::server_mcp_provider_sessions;
use ortres_provider::settings::AcpRegistrySettings;
use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;

use super::*;
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::provider_instance_registry::make_reconcile::{
    ProviderInstanceRegistryInput, ProviderInstanceRegistryServices, SecretReader,
    make_provider_instance_registry,
};
use crate::provider::provider_instance_registry_mutator::ProviderInstanceConfigMap;
use crate::settings_secret_value::SecretReference;

/// The names in `export const <list>: … = [ … ];`.
fn typescript_list(list: &str) -> Vec<String> {
    let source = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../apps/server/src/provider/builtInDrivers.ts"
    );
    let source = std::fs::read_to_string(source).unwrap();
    let start = source.find(&format!("export const {list}")).unwrap();
    let body = &source[start..];
    let open = body.find("= [").unwrap() + 3;
    let close = body.find("];").unwrap();
    body[open..close]
        .split(',')
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

/// `driverKind` of each driver that `builtInDrivers.ts` imports.
fn kind_of(name: &str) -> &'static str {
    match name {
        "CodexDriver" => "codex",
        "ClaudeDriver" => "claudeAgent",
        "CursorDriver" => "cursor",
        "GrokDriver" => "grok",
        "FxDriver" => "fx",
        "OpenCodeDriver" => "opencode",
        "AntigravityDriver" => "antigravity",
        "KiroDriver" => "kiro",
        "PiDriver" => "pi",
        "OmpDriver" => "omp",
        "NoNameDriver" => "noname",
        "MuseDriver" => "muse",
        "AcpRegistryDriver" => "acpRegistry",
        _ => panic!("{name} has no Rust driver"),
    }
}

fn typescript_kinds(list: &str) -> Vec<&'static str> {
    typescript_list(list)
        .iter()
        .map(|name| kind_of(name))
        .collect()
}

fn kinds(drivers: &[BuiltInDriver]) -> Vec<&'static str> {
    drivers.iter().map(|driver| driver.driver_kind).collect()
}

#[test]
fn lists_the_drivers_of_the_typescript_in_its_order() {
    assert_eq!(
        kinds(&BUILT_IN_DRIVERS),
        typescript_kinds("BUILT_IN_DRIVERS")
    );
    assert_eq!(BUILT_IN_DRIVERS.len(), 13);
}

#[test]
fn lists_the_usage_drivers_of_the_typescript_in_its_order() {
    assert_eq!(
        kinds(&BUILT_IN_USAGE_DRIVERS),
        typescript_kinds("BUILT_IN_USAGE_DRIVERS")
    );
}

#[test]
fn only_the_acp_registry_has_no_default_instance() {
    let without: Vec<_> = BUILT_IN_DRIVERS
        .iter()
        .filter(|driver| driver.has_default_instance == Some(false))
        .map(|driver| driver.driver_kind)
        .collect();
    assert_eq!(without, ["acpRegistry"]);
}

pub(crate) struct NoSecrets;

impl SecretReader for NoSecrets {
    fn read(&self, references: Vec<SecretReference>) -> BoxFuture<'_, Vec<Option<String>>> {
        ready(vec![None; references.len()]).boxed()
    }

    fn invalidate(&self, _references: Vec<SecretReference>) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }
}

type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, NoNameRequestError>> + Send + 'a>>;

fn refused() -> NoNameRequestError {
    NoNameRequestError {
        path: "/api/health".to_owned(),
        status: None,
        detail: "refused".to_owned(),
        cause: None,
    }
}

/// A NoName server that is up while its flag says so.
pub(crate) struct Server(pub(crate) Arc<AtomicBool>);

impl NoNameClient for Server {
    fn models(&self) -> Answer<'_, NoNameModels> {
        let models = serde_json::from_value(json!({ "providers": [] })).unwrap();
        Box::pin(ready(Ok(models)))
    }

    fn health(&self) -> Answer<'_, NoNameHealth> {
        let up = self.0.load(Ordering::SeqCst);
        let health = NoNameHealth {
            ok: Some(true),
            title: None,
        };
        Box::pin(ready(if up { Ok(health) } else { Err(refused()) }))
    }

    fn chat(
        &self,
        _input: NoNameChatInput,
    ) -> BoxStream<'static, Result<NoNameEvent, NoNameRequestError>> {
        panic!("nothing chats here")
    }

    fn approve<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        panic!("nothing is approved here")
    }

    fn answer<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        panic!("nothing is answered here")
    }

    fn cancel<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        panic!("nothing is cancelled here")
    }
}

/// NoName's driver, and whether its server is up.
pub(crate) fn no_name(fixture: &Fixture) -> (Arc<dyn AnyProviderDriver>, Arc<AtomicBool>) {
    let (env, up) = no_name_env(fixture);
    (Arc::new(no_name_driver(&env)), up)
}

/// NoName's driver, whose instances answer as Cursor's do.
pub(crate) fn no_name_with(
    fixture: &Fixture,
    sessions: CursorSessions,
) -> Arc<dyn AnyProviderDriver> {
    let mut driver = no_name_driver(&no_name_env(fixture).0);
    let create = driver.create;
    driver.create = Box::new(move |input, scope| {
        let (created, sessions) = (create(input, scope), sessions.clone());
        async move {
            let mut created = created.await?;
            created.sessions.cursor = Some(sessions);
            Ok(created)
        }
        .boxed()
    });
    Arc::new(driver)
}

fn no_name_env(fixture: &Fixture) -> (NoNameDriverEnv, Arc<AtomicBool>) {
    let env = fixture.env();
    let up = Arc::new(AtomicBool::new(true));
    let server = Arc::clone(&up);
    let env = NoNameDriverEnv {
        adapter: env.acp,
        snapshot: env.snapshot,
        make_no_name_client: Arc::new(move |_| Arc::new(Server(Arc::clone(&server)))),
    };
    (env, up)
}

pub(crate) async fn registry(
    driver: Arc<dyn AnyProviderDriver>,
    entry: Value,
) -> (ProviderInstanceRegistryServices, Scope) {
    let scope = Scope::default();
    let input = ProviderInstanceRegistryInput {
        drivers: vec![driver],
        config_map: ProviderInstanceConfigMap::from_iter([("lab".to_owned(), entry)]),
        blocked_reason: None,
    };
    let services = make_provider_instance_registry(input, Arc::new(NoSecrets), scope.clone()).await;
    (services, scope)
}

pub(crate) fn antigravity(fixture: &Fixture) -> Arc<dyn AnyProviderDriver> {
    Arc::new(antigravity_driver(&fixture.env()))
}

#[tokio::test]
async fn gives_the_registry_a_live_instance() {
    let fixture = Fixture::new();
    let (driver, up) = no_name(&fixture);
    let entry = json!({ "driver": "noname", "enabled": true, "displayName": "Lab" });
    let (services, _scope) = registry(driver, entry).await;
    let instance = services.registry.get_instance("lab").unwrap();
    assert_eq!(instance.driver_kind, "noname");
    assert!(instance.enabled);
    assert_eq!((instance.display_name)().as_deref(), Some("Lab"));

    let ready = (instance.snapshot.refresh)().await;
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["instanceId"], "lab");
    assert_eq!((instance.snapshot.get_snapshot)().await, ready);
    let awaiting = instance.snapshot.is_awaiting_first_check.as_ref().unwrap();
    assert!(!awaiting().await);

    let mut changes = (instance.snapshot.stream_changes)();
    up.store(false, Ordering::SeqCst);
    let down = (instance.snapshot.refresh)().await;
    assert_ne!(down["status"], "ready");
    assert_eq!(changes.next().await, Some(down));

    let maintenance = (instance.snapshot.resolve_maintenance)(false).await;
    assert_eq!(maintenance.provider, "noname");
}

#[tokio::test]
async fn hands_on_the_members_the_registry_does_not_read() {
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let entry = json!({ "driver": "noname", "enabled": false });
    let (services, _scope) = registry(driver, entry).await;
    let instance = services.registry.get_instance("lab").unwrap();
    let members = instance.driver_members;
    let members = members.downcast_ref::<BuiltInDriverMembers>().unwrap();
    assert_eq!(
        members.continuation_identity.continuation_key,
        "noname:instance:lab"
    );
    assert!(members.orchestration_adapter.driver() == "noname");
    assert!(members.consume_reset_credit.is_none());
    assert!(matches!((members.refresh_usage)().await, Some(Ok(()))));
}

/// A follower of the changes holds the instance, so only the closed scope can end it.
#[tokio::test]
async fn ends_the_changes_of_a_removed_instance_that_is_still_held() {
    let fixture = Fixture::new();
    let (driver, _up) = no_name(&fixture);
    let entry = json!({ "driver": "noname", "enabled": true });
    let (services, _scope) = registry(driver, entry).await;
    let held = services.registry.get_instance("lab").unwrap();
    let last = (held.snapshot.refresh)().await;
    let changes = (held.snapshot.stream_changes)();

    services
        .mutator
        .reconcile(ProviderInstanceConfigMap::default())
        .await;
    assert!(services.registry.get_instance("lab").is_none());
    let rest: Vec<Value> = soon(changes.collect()).await;
    assert_eq!(rest, Vec::<Value>::new());
    assert_eq!((held.snapshot.get_snapshot)().await, last);
    let late: Vec<Value> = soon((held.snapshot.stream_changes)().collect()).await;
    assert_eq!(late, Vec::<Value>::new());
}

#[tokio::test]
async fn gives_the_registry_an_antigravity_instance() {
    let fixture = Fixture::new();
    let driver = Arc::new(antigravity_driver(&fixture.env()));
    let entry = json!({ "driver": "antigravity", "enabled": false });
    let (services, scope) = registry(driver, entry).await;
    let instance = services.registry.get_instance("lab").unwrap();
    let snapshot = (instance.snapshot.get_snapshot)().await;
    assert_eq!(snapshot["driver"], "antigravity");
    assert_eq!(snapshot["enabled"], false);
    assert!(instance.refresh_models.is_some());
    let changes = (instance.snapshot.stream_changes)();
    scope.close().await;
    soon(changes.collect::<Vec<_>>()).await;
}

/// A catalog that cannot be read until its flag says so, and then has no agent set up.
struct Catalog(AtomicBool);

impl AcpRegistryCatalog for Catalog {
    fn resolve<'a>(
        &'a self,
        _: &'a AcpRegistrySettings,
        _: &'a str,
        _: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        panic!("no agent is set up")
    }
}

impl AcpRegistryAuthCatalog for Catalog {
    fn inspect<'a>(
        &'a self,
        _: &'a AcpRegistrySettings,
        _: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>> {
        let inspected = if self.0.load(Ordering::SeqCst) {
            Ok(AcpRegistryInspection::Unconfigured)
        } else {
            Err(AcpRegistryError {
                reason: "registry_unavailable".to_owned(),
                detail: "offline".to_owned(),
            })
        };
        ready(inspected).boxed()
    }
}

struct NoAgents;

impl AcpSessionRuntimeFactory for NoAgents {
    fn build(
        &self,
        _: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn AcpSessionRuntime>, AcpError>> {
        panic!("no agent is set up")
    }
}

impl AcpAuthRuntimeFactory for NoAgents {
    fn build(
        &self,
        _: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn AuthRuntime>, AcpError>> {
        panic!("no agent is set up")
    }
}

struct NoService;

impl OpenCodeService for NoService {
    fn discover(&self, _: String, _: Option<String>) -> ServiceFuture<Option<String>> {
        panic!("no OpenCode runs here")
    }

    fn stop(&self, _: String) -> ServiceFuture<Result<(), String>> {
        panic!("no OpenCode runs here")
    }

    fn ensure(
        &self,
        _: String,
        _: Vec<String>,
        _: ProcessEnv,
    ) -> ServiceFuture<Result<(), String>> {
        panic!("no OpenCode runs here")
    }
}

/// What only an instance on `kilo serve` uses.
fn unused_kilo_serve(snapshot: DriverSnapshotServices, folder: &str) -> KiloServeEnv {
    let runtime = squashed::layer_live(
        server_open_code_server_ledger::layer_test(),
        Arc::new(AgentScope),
    );
    KiloServeEnv {
        open_code: OpenCodeDriverEnv {
            adapter: OpenCodeAdapterV2DriverServices {
                runtime: Arc::new(runtime),
                id_allocator: Arc::default(),
                host: OpenCodeProviderHost {
                    cwd: folder.to_owned(),
                    base_dir: folder.to_owned(),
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
                home: folder.to_owned(),
                platform: ortres_shared::host_process::platform().to_owned(),
            },
            snapshot,
            http_get: Arc::new(|_, _| panic!("no OpenCode runs here")),
            open_code2_client: OpenCode2Client::make(Arc::new(|_| panic!("no OpenCode runs here"))),
            open_code2_adapter: None,
            id_allocator: Arc::default(),
            log_info: Arc::new(|_, _| {}),
            service: Arc::new(NoService),
            go_usage_url: String::new(),
            sleep: Arc::new(|_| futures::future::pending().boxed()),
            keep_owner: Arc::new(|_| {}),
        },
        post_json: Arc::new(|_, _, _| panic!("no Kilo runs here")),
        provider_status_cache_dir: folder.to_owned(),
    }
}

async fn sign_in_message(auth: &AcpRegistryAuthController) -> String {
    let mut states = pin!(auth.controller.subscribe("client"));
    loop {
        if let Some(message) = states.next().await.unwrap().message {
            return message;
        }
    }
}

/// The ACP Registry's driver, whose agents never start.
pub(crate) fn acp_agent(
    fixture: &Fixture,
    catalog: Arc<dyn AcpRegistryAuthCatalog>,
) -> Arc<dyn AnyProviderDriver> {
    acp_agent_on(fixture, catalog, Arc::new(NoAgents))
}

/// Its agents start on `runtimes`.
pub(crate) fn acp_agent_on<Runtimes>(
    fixture: &Fixture,
    catalog: Arc<dyn AcpRegistryAuthCatalog>,
    runtimes: Arc<Runtimes>,
) -> Arc<dyn AnyProviderDriver>
where
    Runtimes: AcpSessionRuntimeFactory + AcpAuthRuntimeFactory + 'static,
{
    let env = fixture.env();
    let folder = env.acp.home.clone();
    let env = AcpRegistryDriverEnv {
        adapter: env.acp,
        snapshot: env.snapshot.clone(),
        catalog,
        runtimes: Arc::clone(&runtimes) as _,
        auth_runtimes: runtimes,
        pty: None,
        runtime_coordinator: None,
        kilo: KiloAcp::default(),
        continuation_requests: Arc::new(|_| ready(()).boxed()),
        kilo_serve: unused_kilo_serve(env.snapshot, &folder),
        cwd: folder,
    };
    Arc::new(acp_registry_driver(&env))
}

/// The lookup at creation can fail, for one while the machine is offline.
#[tokio::test]
async fn looks_a_registry_agents_sign_in_methods_up_again_on_a_refresh() {
    let fixture = Fixture::new();
    let catalog = Arc::new(Catalog(AtomicBool::new(false)));
    let driver = acp_agent(&fixture, Arc::clone(&catalog) as _);
    let config = json!({ "agentId": "test-agent" });
    let entry = json!({ "driver": "acpRegistry", "enabled": true, "config": config });
    let (services, _scope) = registry(driver, entry).await;
    let instance = services.registry.get_instance("lab").unwrap();
    let members = Arc::clone(&instance.driver_members);
    let members = members.downcast_ref::<BuiltInDriverMembers>().unwrap();
    let auth = members.auth.as_ref().unwrap();
    let auth = auth.downcast_ref::<AcpRegistryAuthController>().unwrap();
    assert_eq!(
        soon(sign_in_message(auth)).await,
        "Could not inspect the selected ACP agent."
    );

    catalog.0.store(true, Ordering::SeqCst);
    let refreshed = (instance.snapshot.refresh)().await;
    assert_eq!(refreshed["driver"], "acpRegistry");
    assert_eq!(
        soon(sign_in_message(auth)).await,
        "Prepare this ACP agent before signing in."
    );
}

#[tokio::test]
async fn ends_the_workspace_reports_with_the_instance() {
    let (reports, received) = mpsc::unbounded();
    let (end, ended) = oneshot::channel::<()>();
    let ended = ended.map(|_| ()).shared();
    let rescans = workspace_rescans(received.boxed(), ended);
    reports.unbounded_send("/work/a".to_owned()).unwrap();
    reports.unbounded_send("/work/b".to_owned()).unwrap();
    let mut first = rescans();
    assert_eq!(first.next().await.as_deref(), Some("/work/a"));
    drop(first);
    let mut second = rescans();
    assert_eq!(second.next().await.as_deref(), Some("/work/b"));
    drop(end);
    assert_eq!(soon(second.next()).await, None);
    assert_eq!(soon(rescans().next()).await, None);
}

#[tokio::test]
async fn closes_the_snapshot_and_its_reports_together() {
    let closed = Arc::new(Mutex::new(0));
    let fixture = Fixture::new();
    let env = fixture.env();
    let env = FxDriverEnv {
        adapter: env.acp,
        snapshot: env.snapshot,
    };
    let mut driver = driver(FX_DRIVER_KIND, &env, create_fx_provider_instance);
    let create = driver.create;
    let closes = Arc::clone(&closed);
    driver.create = Box::new(move |input, scope| {
        let creating = create(input, scope);
        let closes = Arc::clone(&closes);
        async move {
            let mut created = creating.await?;
            created.instance.workspace_rescans = Some(futures::stream::pending().boxed());
            let close = created.close;
            created.close = Box::new(move || {
                *closes.lock().unwrap() += 1;
                close();
            });
            Ok(created)
        }
        .boxed()
    });
    let entry = json!({ "driver": "fx", "enabled": false });
    let (services, scope) = registry(Arc::new(driver), entry).await;
    let instance = services.registry.get_instance("lab").unwrap();
    assert_eq!(instance.driver_kind, "fx");
    let mut reports = instance.workspace_rescans.as_ref().unwrap()();
    assert_eq!(*closed.lock().unwrap(), 0);
    scope.close().await;
    assert_eq!(soon(reports.next()).await, None);
    assert_eq!(*closed.lock().unwrap(), 1);
}

fn decode<Config: Serialize>(
    decode: fn(&Value) -> Result<Config, String>,
    config: Value,
) -> Result<Value, String> {
    decode(&config).map(|config| json!(config))
}

#[test]
fn decodes_claude_settings_as_the_contract_does() {
    assert_eq!(
        decode(decode_claude_settings, json!({})).unwrap(),
        json!({
            "enabled": false, "binaryPath": "claude", "homePath": "", "customModels": [],
            "launchArgs": "", "autoCompactWindow": "", "idleCompaction": "default",
        })
    );
    let given = json!({
        "enabled": true, "binaryPath": "  ", "homePath": " ~/work ", "customModels": ["one"],
        "launchArgs": " --chrome ", "autoCompactWindow": " 300000 ", "idleCompaction": "off",
        "dropped": 1,
    });
    assert_eq!(
        decode(decode_claude_settings, given).unwrap(),
        json!({
            "enabled": true, "binaryPath": "claude", "homePath": "~/work",
            "customModels": ["one"], "launchArgs": " --chrome ",
            "autoCompactWindow": "300000", "idleCompaction": "off",
        })
    );
    for (field, value) in [
        ("autoCompactWindow", json!("99999")),
        ("autoCompactWindow", json!("012345")),
        ("autoCompactWindow", json!("1000001")),
        ("idleCompaction", json!("later")),
        ("enabled", json!("yes")),
        ("binaryPath", json!(null)),
    ] {
        assert_eq!(
            decode(decode_claude_settings, json!({ field: value })),
            Err(format!("Invalid value for '{field}'"))
        );
    }
    assert!(decode(decode_claude_settings, json!({ "customModels": [1] })).is_err());
}

#[test]
fn decodes_antigravity_settings_as_the_contract_does() {
    assert_eq!(
        decode(decode_antigravity_settings, json!({})).unwrap(),
        json!({
            "enabled": false, "authMethod": "oauth-personal", "apiKey": "", "gcpProject": "",
            "gcpLocation": "", "binaryPath": "", "customModels": [],
        })
    );
    let reference = json!({ "provider": "op", "reference": "op://Private/Gemini/key" });
    let given = json!({
        "apiKey": reference, "binaryPath": " /opt/agy ", "gcpProject": " p ",
        "customModels": [{ "slug": " m " }],
    });
    let decoded = decode(decode_antigravity_settings, given).unwrap();
    assert_eq!(decoded["apiKey"], reference);
    assert_eq!(decoded["binaryPath"], "/opt/agy");
    assert_eq!(decoded["gcpProject"], "p");
    assert_eq!(decoded["customModels"], json!([{ "slug": "m" }]));
    assert_eq!(
        decode(
            decode_antigravity_settings,
            json!({ "authMethod": "password" })
        ),
        Err("Invalid value for 'authMethod'".to_owned())
    );
}

#[test]
fn never_shows_a_refused_secret() {
    let fixture = Fixture::new();
    let driver = antigravity_driver(&fixture.env());
    let refused = driver
        .decode_config(&json!({ "apiKey": ["AIza-secret"] }))
        .unwrap_err();
    assert_eq!(refused, "Invalid value for 'apiKey'");
    let refused = driver.decode_config(&json!("AIza-secret")).unwrap_err();
    assert_eq!(refused, "Expected object");
}

#[test]
fn passes_a_resolved_password_on_unchanged() {
    let resolved = json!({ "binaryPath": "/opt/opencode", "serverPassword": " pass word " });
    let settings = open_code_settings_from_decoded(&resolved).unwrap();
    assert_eq!(settings.server_password, " pass word ");
    assert_eq!(settings.binary_path, "/opt/opencode");
}

#[test]
fn keeps_the_defaults_of_omp_apart_from_those_of_pi() {
    assert_eq!(default_omp_config().binary_path, "omp");
    let blank = decode(decode_omp_settings, json!({ "binaryPath": " " })).unwrap();
    assert_eq!(blank["binaryPath"], "omp");
    assert_eq!(
        decode(decode_omp_settings, blank).unwrap()["binaryPath"],
        "omp"
    );
}
