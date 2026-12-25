#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Port of `apps/server/src/provider/providerMaintenanceRunner.test.ts`.
//!
//! The lock keys carry an id of their own, because the coordinator also locks them against the
//! other servers of this machine.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    RegistryClient, enrich_provider_snapshot_with_version_advisory,
};
use ortres_provider::provider_core::server_maintenance_resolver::{
    MakeCapabilitiesInput, ProviderMaintenanceCommandAction as BasicAction,
    make_provider_maintenance_capabilities,
};
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_shared::shell::resolve_command_path::{SpawnCommandHost, resolve_spawn_command_on};
use ortres_types::server::{ServerProvider, ServerProviderUpdateState};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::super::antigravity_installation::{
    AntigravityExecutable, AntigravityInstallationError, AntigravityInstallationService,
    AntigravityLease, installation_error,
};
use super::super::codex_installation::{ProviderInstallPhase, ProviderInstallState};
use super::super::model_manifest::ModelManifestData;
use super::super::provider_compatibility::CompatibilityAdvisory;
use super::super::provider_instance_registry::Scope;
use super::super::provider_registry::{
    InvalidateModelCachesInput, ProviderRegistry, RefreshWorkspaceSnapshotInput,
    SetMaintenanceActionStateInput,
};
use super::super::unavailable_provider_snapshot::now_iso;
use super::ok::layer;
use super::{
    ProviderMaintenanceRunner, ProviderMaintenanceRunnerServices, ResolveSpawnCommand,
    ServerProviderUpdatedPayload, TextDecoder, UpdateProviderTarget, child_environment,
    resolved_maintenance, split_output_lines, to_progress_line,
};
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider_installation_gate::{self, ProviderInstallationGate};
use crate::settings_secret_value::SecretReference;

const CODEX: &str = "codex";
const NATIVE_CLI: &str = "nativeCli";
const OPENCODE: &str = "opencode";
const CHECKED_AGAIN: &str = "2026-04-10T00:00:01.000Z";

fn lock_key(name: &str) -> String {
    format!("{name}:{}", uuid::Uuid::new_v4())
}

fn provider(driver: &str) -> ServerProvider {
    serde_json::from_value(json!({
        "instanceId": driver,
        "driver": driver,
        "enabled": true,
        "installed": true,
        "version": "0.0.0",
        "status": "ready",
        "auth": { "status": "authenticated" },
        "checkedAt": "2026-04-10T00:00:00.000Z",
        "models": [],
        "slashCommands": [],
        "skills": [],
    }))
    .unwrap()
}

/// `{ ...provider, ...fields }`.
fn with(provider: &ServerProvider, fields: &Value) -> ServerProvider {
    let mut value = serde_json::to_value(provider).unwrap();
    for (key, field) in fields.as_object().unwrap() {
        value[key] = field.clone();
    }
    serde_json::from_value(value).unwrap()
}

fn capabilities(
    provider: &str,
    package_name: Option<&str>,
    executable: &str,
    args: &[&str],
    lock_key: &str,
) -> ProviderMaintenanceCapabilities {
    ResolvedMaintenance::from_basic(make_provider_maintenance_capabilities(
        MakeCapabilitiesInput {
            provider: provider.to_owned(),
            package_name: package_name.map(str::to_owned),
            update_executable: Some(executable.to_owned()),
            update_args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            update_lock_key: Some(lock_key.to_owned()),
            update_command: None,
            platform: None,
            env: None,
            latest_version: None,
            has_lookup: false,
        },
    ))
    .capabilities
}

/// `lifecycleFor`.
fn lifecycle_for(provider: &str, lock_key: &str) -> ProviderMaintenanceCapabilities {
    match provider {
        NATIVE_CLI => capabilities(provider, None, "native-agent", &["update"], lock_key),
        OPENCODE => capabilities(
            provider,
            Some("opencode-ai"),
            "npm",
            &["install", "-g", "opencode-ai@latest"],
            lock_key,
        ),
        _ => capabilities(
            provider,
            Some("@openai/codex"),
            "npm",
            &["install", "-g", "@openai/codex@latest"],
            lock_key,
        ),
    }
}

fn claude_capabilities(lock_key: &str) -> ProviderMaintenanceCapabilities {
    capabilities(
        CODEX,
        Some("@anthropic-ai/claude-code"),
        "claude",
        &["update"],
        lock_key,
    )
}

/// `providersRef` and `updateStatesRef`.
#[derive(Default)]
struct RegistryState {
    providers: Mutex<Vec<ServerProvider>>,
    update_states: Mutex<Vec<ServerProviderUpdateState>>,
}

impl RegistryState {
    fn providers(&self) -> Vec<ServerProvider> {
        self.providers.lock().unwrap().clone()
    }

    /// `Ref.updateAndGet`, giving every provider `fields`.
    fn update(&self, fields: &Value) -> Vec<ServerProvider> {
        let mut providers = self.providers.lock().unwrap();
        for provider in providers.iter_mut() {
            *provider = with(provider, fields);
        }
        providers.clone()
    }

    fn states(&self) -> Vec<(String, String)> {
        let states = self.update_states.lock().unwrap();
        states.iter().map(status_and_message).collect()
    }
}

fn status_and_message(state: &ServerProviderUpdateState) -> (String, String) {
    let status = serde_json::to_value(&state.status).unwrap();
    (
        status.as_str().unwrap().to_owned(),
        state.message.clone().unwrap_or_default(),
    )
}

type Refresh =
    Box<dyn Fn(Arc<RegistryState>) -> BoxFuture<'static, Vec<ServerProvider>> + Send + Sync>;
type OnState = Box<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;

/// `makeRegistry`.
struct TestRegistry {
    state: Arc<RegistryState>,
    refresh_instance: Refresh,
    refresh_after_update: Refresh,
    capabilities: Box<dyn Fn(&str, bool) -> ProviderMaintenanceCapabilities + Send + Sync>,
    /// Waited for before and after a state with this status is stored.
    before_state: OnState,
    after_state: OnState,
}

fn cached() -> Refresh {
    Box::new(|state| std::future::ready(state.providers()).boxed())
}

fn refresh_with(fields: Value) -> Refresh {
    Box::new(move |state| std::future::ready(state.update(&fields)).boxed())
}

fn make_registry(providers: Vec<ServerProvider>) -> TestRegistry {
    let key = lock_key("npm-global");
    TestRegistry {
        state: Arc::new(RegistryState {
            providers: Mutex::new(providers),
            update_states: Mutex::default(),
        }),
        refresh_instance: cached(),
        refresh_after_update: cached(),
        capabilities: Box::new(move |provider, _| lifecycle_for(provider, &key)),
        before_state: Box::new(|_| std::future::ready(()).boxed()),
        after_state: Box::new(|_| std::future::ready(()).boxed()),
    }
}

impl ProviderRegistry for TestRegistry {
    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        std::future::ready(self.state.providers()).boxed()
    }
    fn refresh<'a>(&'a self, _provider: Option<&'a str>) -> BoxFuture<'a, Vec<ServerProvider>> {
        self.get_providers()
    }
    fn refresh_instance<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Vec<ServerProvider>> {
        (self.refresh_instance)(Arc::clone(&self.state))
    }
    fn reload_secrets_and_refresh<'a>(
        &'a self,
        _id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ServerProvider>> {
        self.get_providers()
    }
    fn rebuild_missing_and_refresh(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        self.get_providers()
    }
    fn apply_secret_and_refresh<'a>(
        &'a self,
        _reference: &'a SecretReference,
        _value: &'a str,
    ) -> BoxFuture<'a, Vec<ServerProvider>> {
        self.get_providers()
    }
    fn refresh_after_update<'a>(
        &'a self,
        _provider: &'a str,
        _id: &'a str,
    ) -> BoxFuture<'a, Vec<ServerProvider>> {
        (self.refresh_after_update)(Arc::clone(&self.state))
    }
    fn refresh_workspace_snapshot(
        &self,
        _input: RefreshWorkspaceSnapshotInput,
    ) -> BoxFuture<'_, Vec<ServerProvider>> {
        self.get_providers()
    }
    fn invalidate_model_caches(&self, _input: InvalidateModelCachesInput) -> BoxFuture<'_, ()> {
        std::future::ready(()).boxed()
    }
    fn refresh_model_catalog(&self) -> BoxFuture<'_, ()> {
        std::future::ready(()).boxed()
    }
    fn get_provider_maintenance_capabilities_for_instance<'a>(
        &'a self,
        _id: &'a str,
        provider: &'a str,
        fresh: Option<bool>,
    ) -> BoxFuture<'a, ProviderMaintenanceCapabilities> {
        std::future::ready((self.capabilities)(provider, fresh == Some(true))).boxed()
    }
    fn set_provider_maintenance_action_state(
        &self,
        input: SetMaintenanceActionStateInput,
    ) -> BoxFuture<'_, Vec<ServerProvider>> {
        async move {
            let state = input.state.expect("the runner never clears the state");
            let (status, _) = status_and_message(&state);
            (self.before_state)(status.clone()).await;
            self.state.update_states.lock().unwrap().push(state.clone());
            let update_state = json!({ "updateState": state });
            for provider in self.state.providers.lock().unwrap().iter_mut() {
                if provider.instance_id == input.instance_id {
                    *provider = with(provider, &update_state);
                }
            }
            (self.after_state)(status).await;
            self.state.providers()
        }
        .boxed()
    }
    fn stream_changes(&self) -> BoxStream<'static, Vec<ServerProvider>> {
        stream::empty().boxed()
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Call {
    command: String,
    args: Vec<String>,
    env: Option<HashMap<String, String>>,
    extend_env: bool,
    shell: bool,
}

struct Output {
    stdout: String,
    stderr: String,
    exit: BoxFuture<'static, i32>,
}

fn output(stdout: &str, stderr: &str, code: i32) -> Output {
    Output {
        stdout: stdout.to_owned(),
        stderr: stderr.to_owned(),
        exit: std::future::ready(code).boxed(),
    }
}

/// `layerMockSpawner`. `kills` counts the children dropped before they exited.
struct MockSpawner {
    calls: Mutex<Vec<Call>>,
    kills: Arc<AtomicUsize>,
    handler: Box<dyn Fn() -> Output + Send + Sync>,
}

fn mock_spawner(handler: impl Fn() -> Output + Send + Sync + 'static) -> Arc<MockSpawner> {
    Arc::new(MockSpawner {
        calls: Mutex::default(),
        kills: Arc::default(),
        handler: Box::new(handler),
    })
}

impl MockSpawner {
    /// The commands with their arguments.
    fn commands(&self) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .map(|call| format!("{} {}", call.command, call.args.join(" ")))
            .collect()
    }

    fn kills(&self) -> usize {
        self.kills.load(Ordering::SeqCst)
    }
}

impl ChildProcessSpawner for MockSpawner {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        _cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        self.calls.lock().unwrap().push(Call {
            command,
            args,
            env,
            extend_env,
            shell,
        });
        let output = (self.handler)();
        let handle: Arc<dyn ChildProcessHandle> = Arc::new(MockHandle {
            stdout: output.stdout,
            stderr: output.stderr,
            exit: Mutex::new(Some(output.exit)),
            exited: Arc::default(),
            kills: Arc::clone(&self.kills),
        });
        std::future::ready(Ok(handle)).boxed()
    }
}

struct MockHandle {
    stdout: String,
    stderr: String,
    exit: Mutex<Option<BoxFuture<'static, i32>>>,
    exited: Arc<AtomicBool>,
    kills: Arc<AtomicUsize>,
}

impl ChildProcessHandle for MockHandle {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(self.stdout.clone().into_bytes())]).boxed()
    }
    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::iter([Ok(self.stderr.clone().into_bytes())]).boxed()
    }
    fn write_stdin(&self, _input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        panic!("an update command gets no input")
    }
    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let exit = self.exit.lock().unwrap().take().unwrap();
        let exited = Arc::clone(&self.exited);
        async move {
            let code = exit.await;
            exited.store(true, Ordering::SeqCst);
            Ok(code)
        }
        .boxed()
    }
}

impl Drop for MockHandle {
    fn drop(&mut self) {
        if !self.exited.load(Ordering::SeqCst) {
            self.kills.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// `layerLatestVersionHttpClient`.
struct LatestVersion(&'static str);

impl RegistryClient for LatestVersion {
    fn get(
        &self,
        _url: String,
        _accept: &'static str,
    ) -> BoxFuture<'static, Result<(u16, String), String>> {
        let body = json!({ "version": self.0 }).to_string();
        std::future::ready(Ok((200, body))).boxed()
    }
}

/// `layerNonWindowsPlatform`: raw commands and arguments, whatever the host.
fn linux_spawn_command() -> ResolveSpawnCommand {
    Arc::new(|command, args, options| {
        let (environment, cache) = (HashMap::new(), Mutex::default());
        let host = SpawnCommandHost::new("linux", &environment, &|_, _, _| None, &cache);
        resolve_spawn_command_on(&host, command, args, options)
    })
}

fn manifest(compatibility: Value) -> Arc<ModelManifestData> {
    let manifest = json!({ "version": 1, "currentModels": {}, "compatibility": compatibility });
    Arc::new(serde_json::from_value(manifest).unwrap())
}

/// The layers of `makeTestRunner`.
fn services(
    registry: TestRegistry,
    spawner: Arc<dyn ChildProcessSpawner>,
    latest: &'static str,
) -> ProviderMaintenanceRunnerServices {
    ProviderMaintenanceRunnerServices {
        provider_registry: Arc::new(registry),
        manifest: manifest(json!([
            { "driver": CODEX, "t3CodeRange": ">=0.0.42", "ranges": [] },
            { "driver": OPENCODE, "t3CodeRange": ">=0.0.42", "ranges": [] },
        ])),
        spawner,
        resolve_spawn_command: linux_spawn_command(),
        http_client: Arc::new(LatestVersion(latest)),
        latest_versions: Arc::new(ProviderLatestVersions::new()),
        installation_gate: Arc::new(provider_installation_gate::layer()),
        antigravity_installation: None,
        scope: Scope::default(),
    }
}

fn make_test_runner(
    registry: TestRegistry,
    spawner: &Arc<MockSpawner>,
    latest: &'static str,
) -> Arc<ProviderMaintenanceRunner> {
    layer(services(registry, spawner.clone(), latest))
}

/// `result.providers[0]?.updateState`.
fn update_state(result: &ServerProviderUpdatedPayload) -> Value {
    serde_json::to_value(&result.providers[0]).unwrap()["updateState"].clone()
}

fn pairs(states: &[(&str, &str)]) -> Vec<(String, String)> {
    states
        .iter()
        .map(|(status, message)| ((*status).to_owned(), (*message).to_owned()))
        .collect()
}

/// A command that says when it runs and exits with 0 once released.
struct SlowCommand {
    started: Arc<Notify>,
    release: Arc<Notify>,
    spawner: Arc<MockSpawner>,
}

fn slow_command(on_exit: impl Fn() + Clone + Send + Sync + 'static) -> SlowCommand {
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let spawner = mock_spawner({
        let (started, release) = (started.clone(), release.clone());
        move || {
            let (started, release, on_exit) = (started.clone(), release.clone(), on_exit.clone());
            Output {
                stdout: "updated".to_owned(),
                stderr: String::new(),
                exit: async move {
                    started.notify_one();
                    release.notified().await;
                    on_exit();
                    0
                }
                .boxed(),
            }
        }
    });
    SlowCommand {
        started,
        release,
        spawner,
    }
}

fn spawn_update(
    runner: &Arc<ProviderMaintenanceRunner>,
    provider: &'static str,
) -> tokio::task::JoinHandle<ServerProviderUpdatedPayload> {
    let runner = Arc::clone(runner);
    tokio::spawn(async move { runner.update_provider(provider).await.unwrap() })
}

/// Lets every other task run until it waits.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

// providerMaintenanceRunner.test.ts:292
#[tokio::test]
async fn runs_the_allowlisted_provider_update_command_and_records_success() {
    let registry = make_registry(vec![provider(NATIVE_CLI)]);
    let state = registry.state.clone();
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    let result = updater.update_provider(NATIVE_CLI).await.unwrap();
    assert_eq!(spawner.commands(), ["native-agent update"]);
    assert_eq!(update_state(&result)["status"], "succeeded");
    assert_eq!(
        state.states(),
        pairs(&[
            ("queued", "Waiting for another provider update to finish."),
            ("running", "Checking for the latest version"),
            ("running", "Waiting for running provider work to finish."),
            ("running", "Running native-agent update"),
            ("running", "Verifying the installed version"),
            ("succeeded", "Provider updated."),
        ])
    );
}

// providerMaintenanceRunner.test.ts:333, all 7 rows
#[tokio::test]
async fn only_skips_a_successful_fresh_current_probe() {
    for (name, probe, skip) in [
        ("current", json!({}), true),
        ("failed", json!({ "status": "error" }), false),
        ("behind", json!({ "version": "2.1.309" }), false),
        ("unknown", json!({ "version": null }), false),
        (
            "installed current",
            json!({ "version": "2.1.309", "installedVersion": "2.1.310" }),
            true,
        ),
        (
            "installed behind",
            json!({ "installedVersion": "2.1.309" }),
            false,
        ),
        (
            "installed unknown",
            json!({ "installedVersion": null }),
            false,
        ),
    ] {
        let mut registry = make_registry(vec![with(
            &provider(CODEX),
            &json!({
                "version": "2.1.309",
                "versionAdvisory": {
                    "status": "behind_latest",
                    "currentVersion": "2.1.309",
                    "latestVersion": "2.1.310",
                    "updateCommand": "claude update",
                    "canUpdate": true,
                    "checkedAt": "2026-04-10T00:00:00.000Z",
                    "message": "Update available.",
                },
            }),
        )]);
        let refreshes = Arc::new(AtomicUsize::new(0));
        let mut fields = json!({ "version": "2.1.310", "checkedAt": CHECKED_AGAIN });
        for (key, value) in probe.as_object().unwrap() {
            fields[key] = value.clone();
        }
        registry.refresh_instance = Box::new({
            let refreshes = refreshes.clone();
            move |state| {
                refreshes.fetch_add(1, Ordering::SeqCst);
                std::future::ready(state.update(&fields)).boxed()
            }
        });
        let key = lock_key("claudeAgent-native");
        registry.capabilities = Box::new(move |_, _| claude_capabilities(&key));
        let state = registry.state.clone();
        let spawner = mock_spawner(|| output("updated", "", 0));
        let updater = make_test_runner(registry, &spawner, "2.1.310");

        let result = updater.update_provider(CODEX).await.unwrap();
        assert_eq!(refreshes.load(Ordering::SeqCst), 1, "{name}");
        let expected: &[&str] = if skip { &[] } else { &["claude update"] };
        assert_eq!(spawner.commands(), expected, "{name}");
        if !skip {
            continue;
        }
        assert_eq!(update_state(&result)["status"], "succeeded", "{name}");
        assert_eq!(
            update_state(&result)["message"],
            "Already up to date.",
            "{name}"
        );
        assert_eq!(
            state.states(),
            pairs(&[
                ("queued", "Waiting for another provider update to finish."),
                ("running", "Checking for the latest version"),
                ("succeeded", "Already up to date."),
            ]),
            "{name}"
        );
    }
}

// providerMaintenanceRunner.test.ts:418
#[tokio::test]
async fn still_runs_the_installer_when_refresh_instance_returns_the_cached_snapshot() {
    let mut registry = make_registry(vec![with(
        &provider(CODEX),
        &json!({ "version": "2.1.310" }),
    )]);
    let key = lock_key("claudeAgent-native");
    registry.capabilities = Box::new(move |_, _| claude_capabilities(&key));
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "2.1.310");

    let result = updater.update_provider(CODEX).await.unwrap();
    assert_eq!(spawner.commands(), ["claude update"]);
    assert_eq!(update_state(&result)["status"], "succeeded");
}

// providerMaintenanceRunner.test.ts:454. The version comparison is what fails here: the Rust
// lookup itself has no way to.
#[tokio::test]
async fn still_runs_the_installer_when_precheck_advisory_enrichment_fails() {
    let mut registry = make_registry(vec![with(
        &provider(CODEX),
        &json!({
            "version": "2.1.310",
            "versionAdvisory": {
                "status": "current",
                "currentVersion": "2.1.310",
                "latestVersion": "2.1.310",
                "updateCommand": "claude update",
                "canUpdate": true,
                "checkedAt": "2026-04-10T00:00:00.000Z",
                "message": null,
            },
        }),
    )]);
    registry.refresh_instance = refresh_with(json!({ "checkedAt": CHECKED_AGAIN }));
    let key = lock_key("claudeAgent-native");
    let comparisons = Arc::new(AtomicUsize::new(0));
    registry.capabilities = Box::new({
        let comparisons = comparisons.clone();
        move |_, _| {
            let comparisons = comparisons.clone();
            let mut capabilities = claude_capabilities(&key);
            capabilities.compare_versions = Some(Box::new(move |_, _| {
                comparisons.fetch_add(1, Ordering::SeqCst);
                panic!("latest lookup failed")
            }));
            capabilities
        }
    });
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "2.1.310");

    let result = updater.update_provider(CODEX).await.unwrap();
    assert_eq!(comparisons.load(Ordering::SeqCst), 2);
    assert_eq!(spawner.commands(), ["claude update"]);
    assert_eq!(update_state(&result)["status"], "succeeded");
}

// providerMaintenanceRunner.test.ts:513
#[tokio::test]
async fn keeps_a_successful_update_when_the_binary_is_present_but_its_version_is_unreadable() {
    let mut registry = make_registry(vec![provider(NATIVE_CLI)]);
    registry.refresh_after_update = refresh_with(json!({ "installed": true, "version": null }));
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    let result = updater.update_provider(NATIVE_CLI).await.unwrap();
    assert_eq!(update_state(&result)["status"], "succeeded");
}

// providerMaintenanceRunner.test.ts:541
#[tokio::test]
async fn spawns_the_updater_with_the_environment_its_capabilities_declare() {
    let home = HashMap::from([("CODEX_HOME".to_owned(), "/work/codex-home".to_owned())]);
    let mut registry = make_registry(vec![provider(CODEX)]);
    let key = lock_key("codex-native");
    registry.capabilities = Box::new({
        let home = home.clone();
        move |provider, _| {
            let executable = "/work/codex-home/packages/standalone/bin/codex";
            let mut capabilities = capabilities(
                provider,
                Some("@openai/codex"),
                executable,
                &["update"],
                &key,
            );
            capabilities.update.as_mut().unwrap().env = Some(home.clone());
            capabilities
        }
    });
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    updater.update_provider(CODEX).await.unwrap();
    let calls = spawner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].env.as_ref(), Some(&home));
    assert!(calls[0].extend_env);
}

// providerMaintenanceRunner.test.ts:575
#[cfg(unix)]
#[tokio::test]
async fn runs_the_updater_with_no_stdin_so_a_command_that_reads_it_cannot_wait_forever() {
    let mut registry = make_registry(vec![provider(CODEX)]);
    let key = lock_key("codex-native");
    registry.capabilities = Box::new(move |provider, _| {
        capabilities(
            provider,
            Some("@openai/codex"),
            "/bin/sh",
            // An open pipe here would block a CLI that reads stdin until the update times out.
            &[
                "-c",
                "[ -c /dev/stdin ] || { echo 'stdin is an open pipe' >&2; exit 1; }",
            ],
            &key,
        )
    });
    let spawner = Arc::new(super::update_command_spawner());
    let updater = layer(services(registry, spawner, "1.0.0"));

    let result = updater.update_provider(CODEX).await.unwrap();
    // The registry reports no new version, so a command that exits 0 ends as "unchanged".
    assert_eq!(
        update_state(&result)["message"],
        "Update command completed, but Ortres still detects an outdated provider version."
    );
}

// providerMaintenanceRunner.test.ts:612
#[tokio::test]
async fn re_resolves_ownership_before_running_and_executes_the_fresh_command() {
    let fresh = Arc::new(Mutex::new(Vec::new()));
    let mut registry = make_registry(vec![provider(CODEX)]);
    let key = lock_key("homebrew");
    registry.capabilities = Box::new({
        let fresh = fresh.clone();
        move |provider, is_fresh| {
            fresh.lock().unwrap().push(is_fresh);
            let executable = if is_fresh {
                "/opt/homebrew/bin/brew"
            } else {
                "brew"
            };
            let args = ["upgrade", "--cask", "codex"];
            capabilities(provider, Some("@openai/codex"), executable, &args, &key)
        }
    });
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    updater.update_provider(CODEX).await.unwrap();
    assert_eq!(*fresh.lock().unwrap(), [false, true, true]);
    assert_eq!(
        spawner.commands(),
        ["/opt/homebrew/bin/brew upgrade --cask codex"]
    );
}

// providerMaintenanceRunner.test.ts:654
#[test]
fn splits_installer_output_into_clean_status_lines() {
    let split = split_output_lines("Down", "loading\r\n 5");
    assert_eq!(split.lines, ["Downloading"]);
    assert_eq!(split.partial_line, " 5");
    assert_eq!(
        to_progress_line("\u{1b}[1m==>\u{1b}[0m  Pouring").as_deref(),
        Some("==> Pouring")
    );
    assert_eq!(to_progress_line(" \t "), None);
    let long = split_output_lines(&"x".repeat(5_000), "y").partial_line;
    assert_eq!(long.len(), 4_096);
    let line = to_progress_line(&"x".repeat(300)).unwrap();
    assert_eq!(line.encode_utf16().count(), 200);

    for redraw in [
        "\r",
        "\u{1b}[G",
        "\u{1b}[0G",
        "\u{1b}[1G",
        "\u{1b}[01G",
        "\u{1b}[999D",
        "\u{1b}[999D\u{1b}[J",
    ] {
        let output = format!("first{redraw}second{redraw}last");
        for boundary in 0..=output.len() {
            let mut partial_line = String::new();
            for chunk in [&output[..boundary], &output[boundary..]] {
                partial_line = split_output_lines(&partial_line, chunk).partial_line;
            }
            assert_eq!(
                to_progress_line(&partial_line).as_deref(),
                Some("last"),
                "{redraw:?} cut at {boundary}"
            );
        }
    }
    for incomplete in ["\u{1b}", "\u{1b}[", "\u{1b}[0", "\u{1b}[01"] {
        assert_eq!(to_progress_line(&format!("progress{incomplete}")), None);
    }
}

// providerMaintenanceRunner.test.ts:700
#[tokio::test]
async fn aborts_without_running_when_the_installation_changed_since_the_advisory() {
    let mut registry = make_registry(vec![provider(CODEX)]);
    let key = lock_key("npm-global");
    registry.capabilities = Box::new(move |provider, fresh| {
        let mut capabilities = lifecycle_for(provider, &key);
        if fresh {
            capabilities.update = None;
        }
        capabilities
    });
    let state = registry.state.clone();
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    let result = updater.update_provider(CODEX).await.unwrap();
    assert!(spawner.commands().is_empty());
    assert_eq!(update_state(&result)["status"], "failed");
    assert_eq!(
        update_state(&result)["message"],
        "Provider installation changed. Refresh and try again."
    );
    let states = state.states();
    let statuses: Vec<&str> = states.iter().map(|(status, _)| status.as_str()).collect();
    assert_eq!(statuses, ["queued", "running", "failed"]);
}

// providerMaintenanceRunner.test.ts:748
#[tokio::test]
async fn records_command_failure_output_in_provider_update_state() {
    let registry = make_registry(vec![provider(CODEX)]);
    let spawner = mock_spawner(|| {
        output(
            "checking install\n",
            "Error: Could not detect the Codex installation method.\n\n",
            1,
        )
    });
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    let result = updater.update_provider(CODEX).await.unwrap();
    let state = update_state(&result);
    assert_eq!(state["status"], "failed");
    assert_eq!(
        state["message"],
        "Update command exited with code 1: Error: Could not detect the Codex installation method."
    );
    assert!(
        state["output"]
            .as_str()
            .unwrap()
            .contains("checking install")
    );
}

// providerMaintenanceRunner.test.ts:777, both rows
#[tokio::test]
async fn reports_the_updaters_error_rather_than_a_trailing_hint_after_it() {
    for (stdout, stderr, reason, hint) in [
        (
            "Current version: 2.1.310\nChecking for updates to latest version...\n",
            "Error: Failed to install native update\n\
             VersionCheckError: Failed to fetch version from https://downloads.claude.ai/claude-code-releases/latest after 3 attempt(s): Request failed with status code 403\n\
             Try running \"claude doctor\" for diagnostics\n",
            "Request failed with status code 403",
            "claude doctor",
        ),
        (
            "",
            "Failed to check for updates\n\
             Unable to fetch latest version from npm registry\n\
             \n\
             Possible causes:\n\
             \u{20} • Network connectivity issues\n\
             \u{20} • npm registry is unreachable\n\
             \u{20} • Corporate proxy/firewall blocking npm\n\
             \n\
             Try:\n\
             \u{20} • Check your internet connection\n\
             \u{20} • Run with --debug flag for more details\n\
             \u{20} • Manually check: npm view @anthropic-ai/claude-code version\n\
             \u{20} • Check if you need to login: npm whoami\n",
            "Failed to check for updates",
            "npm whoami",
        ),
    ] {
        let registry = make_registry(vec![provider(NATIVE_CLI)]);
        let spawner = mock_spawner(move || output(stdout, stderr, 1));
        let updater = make_test_runner(registry, &spawner, "0.0.0");

        let result = updater.update_provider(NATIVE_CLI).await.unwrap();
        let state = update_state(&result);
        let message = state["message"].as_str().unwrap();
        assert!(message.contains(reason), "{message}");
        assert!(!message.contains(hint), "{message}");
    }
}

// providerMaintenanceRunner.test.ts:844
#[tokio::test]
async fn keeps_the_exit_code_message_when_a_failed_command_prints_nothing() {
    let registry = make_registry(vec![provider(CODEX)]);
    let spawner = mock_spawner(|| output("", "", 1));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    let result = updater.update_provider(CODEX).await.unwrap();
    assert_eq!(
        update_state(&result)["message"],
        "Update command exited with code 1."
    );
}

// providerMaintenanceRunner.test.ts:867
#[tokio::test]
async fn marks_successful_commands_as_unchanged_when_the_refreshed_provider_is_still_outdated() {
    let registry = make_registry(vec![with(&provider(CODEX), &json!({ "version": "0.1.0" }))]);
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "9.9.9");

    let result = updater.update_provider(CODEX).await.unwrap();
    let state = update_state(&result);
    assert_eq!(state["status"], "unchanged");
    assert!(state["message"].as_str().unwrap().contains("still detects"));
}

// providerMaintenanceRunner.test.ts:896, both rows. A native updater such as `claude update`
// downloads a ~300 MB binary and prints nothing while it does. The tests have no clock to move, so
// this shows that the runner waits for the exit alone, however late it comes.
#[tokio::test]
async fn lets_a_slow_installer_run() {
    let command = slow_command(|| {});
    let registry = make_registry(vec![provider(NATIVE_CLI)]);
    let updater = make_test_runner(registry, &command.spawner, "1.0.0");

    let update = spawn_update(&updater, NATIVE_CLI);
    command.started.notified().await;
    settle().await;
    assert!(!update.is_finished());
    assert_eq!(command.spawner.kills(), 0);
    command.release.notify_one();
    let result = update.await.unwrap();

    assert_eq!(update_state(&result)["status"], "succeeded");
    assert_eq!(update_state(&result)["message"], "Provider updated.");
}

// providerMaintenanceRunner.test.ts:932
#[tokio::test]
async fn an_update_stopped_by_server_shutdown_ends_failed_instead_of_running_forever() {
    let command = slow_command(|| {});
    let registry = make_registry(vec![provider(NATIVE_CLI)]);
    let state = registry.state.clone();
    let services = services(registry, command.spawner.clone(), "1.0.0");
    let server_scope = services.scope.clone();
    let updater = layer(services);

    let caller = tokio::spawn({
        let updater = updater.clone();
        async move { updater.update_provider(NATIVE_CLI).await }
    });
    command.started.notified().await;
    server_scope.close().await;

    let (status, message) = state.states().pop().unwrap();
    assert_eq!(status, "failed");
    assert_eq!(message, "Update stopped before it finished.");
    assert_eq!(command.spawner.kills(), 1);
    assert!(caller.await.unwrap().is_err());

    // A closed scope starts nothing.
    assert!(updater.update_provider(NATIVE_CLI).await.is_err());
    assert_eq!(command.spawner.commands().len(), 1);
}

// providerMaintenanceRunner.test.ts:962
#[tokio::test]
async fn a_shutdown_while_the_final_state_is_written_still_records_it() {
    let (writing, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut registry = make_registry(vec![provider(NATIVE_CLI)]);
    registry.before_state = Box::new({
        let (writing, release) = (writing.clone(), release.clone());
        move |status| {
            let (writing, release) = (writing.clone(), release.clone());
            async move {
                if status == "succeeded" {
                    writing.notify_one();
                    release.notified().await;
                }
            }
            .boxed()
        }
    });
    let state = registry.state.clone();
    let spawner = mock_spawner(|| output("updated", "", 0));
    let services = services(registry, spawner, "1.0.0");
    let server_scope = services.scope.clone();
    let updater = layer(services);

    let update = spawn_update(&updater, NATIVE_CLI);
    writing.notified().await;
    let shutdown = tokio::spawn(async move { server_scope.close().await });
    settle().await;
    assert!(!shutdown.is_finished());
    release.notify_one();
    shutdown.await.unwrap();

    assert_eq!(state.states().pop().unwrap().0, "succeeded");
    assert_eq!(update_state(&update.await.unwrap())["status"], "succeeded");
}

// providerMaintenanceRunner.test.ts:1001
#[tokio::test]
async fn prevents_concurrent_updates_for_the_same_provider() {
    let command = slow_command(|| {});
    let registry = make_registry(vec![provider(CODEX)]);
    let updater = make_test_runner(registry, &command.spawner, "1.0.0");

    let first = spawn_update(&updater, CODEX);
    command.started.notified().await;
    let error = updater.update_provider(CODEX).await.unwrap_err();
    assert!(error.reason.contains("already running"));
    assert_eq!(error.provider, CODEX);
    assert_eq!(
        error.to_string(),
        "Provider update failed for codex: An update is already running for this provider."
    );

    command.release.notify_one();
    first.await.unwrap();
}

/// `gate.execute` of work that only logs.
fn logged(
    gate: &Arc<ProviderInstallationGate>,
    instance_id: &'static str,
    log: &Arc<Mutex<Vec<&'static str>>>,
    line: &'static str,
) -> tokio::task::JoinHandle<()> {
    let (gate, log) = (Arc::clone(gate), Arc::clone(log));
    tokio::spawn(async move {
        let work = async {
            log.lock().unwrap().push(line);
            Ok::<_, ()>(())
        };
        gate.execute(instance_id, work).await.unwrap();
    })
}

// providerMaintenanceRunner.test.ts:1049. The `TextGeneration` service that enters the gate around
// each call has no Rust port yet; this enters the gate the way it does.
#[tokio::test]
async fn holds_text_generation_for_an_instance_until_its_update_finishes() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let command = slow_command({
        let log = log.clone();
        move || log.lock().unwrap().push("update command exited")
    });
    let mut registry = make_registry(vec![provider(CODEX)]);
    registry.refresh_after_update = refresh_with(json!({ "version": "1.0.0" }));
    let services = services(registry, command.spawner.clone(), "1.0.0");
    let gate = services.installation_gate.clone();
    let updater = layer(services);

    let update = spawn_update(&updater, CODEX);
    command.started.notified().await;
    let generation = logged(&gate, CODEX, &log, "text generation spawned provider");
    settle().await;
    command.release.notify_one();
    let result = update.await.unwrap();
    generation.await.unwrap();

    assert_eq!(update_state(&result)["status"], "succeeded");
    assert_eq!(
        *log.lock().unwrap(),
        ["update command exited", "text generation spawned provider"]
    );
}

// providerMaintenanceRunner.test.ts:1129
#[tokio::test]
async fn holds_every_instance_that_shares_the_updated_installation() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let command = slow_command({
        let log = log.clone();
        move || log.lock().unwrap().push("update command exited")
    });
    // OpenCode installs into the same npm prefix, so it shares the lock key but not the package.
    let mut registry = make_registry(vec![
        provider(CODEX),
        with(&provider(CODEX), &json!({ "instanceId": "codex_work" })),
        provider(OPENCODE),
    ]);
    registry.refresh_after_update = refresh_with(json!({ "version": "1.0.0" }));
    let services = services(registry, command.spawner.clone(), "1.0.0");
    let gate = services.installation_gate.clone();
    let updater = layer(services);

    let update = spawn_update(&updater, CODEX);
    command.started.notified().await;
    let shared = logged(&gate, "codex_work", &log, "shared installation ran");
    let other = logged(&gate, OPENCODE, &log, "other driver ran");
    other.await.unwrap();
    settle().await;
    command.release.notify_one();
    update.await.unwrap();
    shared.await.unwrap();

    assert_eq!(
        *log.lock().unwrap(),
        [
            "other driver ran",
            "update command exited",
            "shared installation ran",
        ]
    );
}

/// An `after_state` hook that notifies once a state with `status` is stored.
fn notify_after(status: &'static str, stored: &Arc<Notify>) -> OnState {
    let stored = Arc::clone(stored);
    Box::new(move |current| {
        if current == status {
            stored.notify_one();
        }
        std::future::ready(()).boxed()
    })
}

// providerMaintenanceRunner.test.ts:1191
#[tokio::test]
async fn finishes_a_queued_update_whose_caller_is_interrupted() {
    let (queued, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let finished = Arc::new(Notify::new());
    let mut registry = make_registry(vec![provider(CODEX)]);
    registry.refresh_after_update = refresh_with(json!({ "version": "1.0.0" }));
    registry.after_state = Box::new({
        let (queued, release, finished) = (queued.clone(), release.clone(), finished.clone());
        move |status| {
            let (queued, release, finished) = (queued.clone(), release.clone(), finished.clone());
            async move {
                match status.as_str() {
                    "queued" => {
                        queued.notify_one();
                        release.notified().await;
                    }
                    "succeeded" => finished.notify_one(),
                    _ => {}
                }
            }
            .boxed()
        }
    });
    let spawner = mock_spawner(|| output("updated", "", 0));
    let updater = make_test_runner(registry, &spawner, "1.0.0");

    let first = spawn_update(&updater, CODEX);
    queued.notified().await;
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    release.notify_one();
    finished.notified().await;
    assert_eq!(spawner.commands().len(), 1);
}

// providerMaintenanceRunner.test.ts:1244
#[tokio::test]
async fn keeps_the_update_command_running_and_records_its_result_when_the_caller_is_interrupted() {
    let command = slow_command(|| {});
    let finished = Arc::new(Notify::new());
    let mut registry = make_registry(vec![provider(OPENCODE)]);
    registry.after_state = notify_after("succeeded", &finished);
    let updater = make_test_runner(registry, &command.spawner, "0.0.0");

    let caller = spawn_update(&updater, OPENCODE);
    command.started.notified().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    settle().await;
    assert_eq!(
        command.spawner.kills(),
        0,
        "interrupting the updateProvider caller killed the running npm install"
    );

    command.release.notify_one();
    finished.notified().await;
}

// providerMaintenanceRunner.test.ts:1312. npm moves the working package and its bin shims aside
// before it downloads the new version; a forced kill then leaves no CLI. The tests have no clock
// to move past the 30 minutes, so this shows the command left alone while it has not exited.
#[tokio::test]
async fn does_not_force_kill_an_npm_global_update_still_running() {
    let command = slow_command(|| {});
    let registry = make_registry(vec![provider(OPENCODE)]);
    let updater = make_test_runner(registry, &command.spawner, "9.9.9");

    let _update = spawn_update(&updater, OPENCODE);
    command.started.notified().await;
    settle().await;
    assert_eq!(command.spawner.kills(), 0);
    // npm is still replacing the install, so a retry must not start a second installer.
    let retry = updater.update_provider(OPENCODE).await.unwrap_err();
    assert!(retry.reason.contains("already running"));
    assert_eq!(command.spawner.commands().len(), 1);
}

// providerMaintenanceRunner.test.ts:1370
#[tokio::test]
async fn resolves_npm_to_a_cmd_shim_from_the_providers_path_on_win32() {
    let path = HashMap::from([("PATH".to_owned(), "C:\\fake\\npm".to_owned())]);
    let mut registry = make_registry(vec![provider(CODEX)]);
    registry.refresh_after_update = refresh_with(json!({ "version": "1.0.0" }));
    let key = lock_key("npm-global");
    registry.capabilities = Box::new({
        let path = path.clone();
        move |provider, _| {
            let mut capabilities = lifecycle_for(provider, &key);
            capabilities.update.as_mut().unwrap().env = Some(path.clone());
            capabilities
        }
    });
    let spawner = mock_spawner(|| output("updated", "", 0));
    let mut services = services(registry, spawner.clone(), "1.0.0");
    services.resolve_spawn_command = Arc::new(|command, args, options| {
        // Only the provider's PATH has npm.
        let environment = HashMap::from([
            ("PATH".to_owned(), "C:\\Windows\\System32".to_owned()),
            ("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned()),
        ]);
        let cache = Mutex::default();
        let resolve = |command: &str, _: &str, env: &HashMap<String, String>| {
            (command == "npm" && env.get("PATH").is_some_and(|path| path == "C:\\fake\\npm"))
                .then(|| "C:\\fake\\npm\\npm.cmd".to_owned())
        };
        let host = SpawnCommandHost::new("win32", &environment, &resolve, &cache);
        resolve_spawn_command_on(&host, command, args, options)
    });
    let runner = layer(services);

    let result = runner.update_provider(CODEX).await.unwrap();
    assert_eq!(
        *spawner.calls.lock().unwrap(),
        [Call {
            command:
                "^\"C:\\fake\\npm\\npm.cmd^\" ^\"install^\" ^\"-g^\" ^\"@openai/codex@latest^\""
                    .to_owned(),
            args: Vec::new(),
            env: Some(path),
            extend_env: true,
            shell: true,
        }]
    );
    assert_eq!(update_state(&result)["status"], "succeeded");
}

// providerMaintenanceRunner.test.ts:1449, all 6 rows
#[tokio::test]
async fn verifies_the_open_code_update_using_the_refreshed_installation() {
    let installed = json!({ "installedVersion": "1.14.20" });
    for (mode, version, installation, status) in [
        (
            "default-precurrent",
            "1.14.19",
            installed.clone(),
            "succeeded",
        ),
        ("default", "1.14.19", installed.clone(), "succeeded"),
        ("targeted", "1.14.19", installed.clone(), "succeeded"),
        ("targeted-current", "1.14.20", installed, "succeeded"),
        (
            "unknown",
            "1.14.19",
            json!({ "installedVersion": null }),
            "unchanged",
        ),
        ("legacy", "1.14.20", json!({}), "succeeded"),
    ] {
        let default_mode = mode.starts_with("default");
        let key = lock_key("npm-global");
        let base = with(&provider(OPENCODE), &json!({ "version": version }));
        let mut registry = make_registry(vec![base.clone()]);
        let mut probe = json!({ "checkedAt": CHECKED_AGAIN });
        if mode == "default-precurrent" {
            probe["installedVersion"] = json!("1.14.20");
        }
        registry.refresh_instance = refresh_with(probe);
        registry.capabilities = Box::new({
            let key = key.clone();
            move |provider, _| lifecycle_for(provider, &key)
        });
        let latest_versions = Arc::new(ProviderLatestVersions::new());
        let http_client: Arc<dyn RegistryClient> = Arc::new(LatestVersion("1.14.20"));
        registry.refresh_after_update = Box::new({
            let (latest_versions, http_client) = (latest_versions.clone(), http_client.clone());
            let snapshot = with(&base, &installation);
            move |state| {
                let (latest_versions, http_client) = (latest_versions.clone(), http_client.clone());
                let (snapshot, key) = (snapshot.clone(), key.clone());
                async move {
                    let refreshed = enrich_provider_snapshot_with_version_advisory(
                        &latest_versions,
                        &http_client,
                        now_iso,
                        snapshot,
                        Some(&resolved_maintenance(lifecycle_for(OPENCODE, &key))),
                        None,
                    )
                    .await;
                    state.update(&serde_json::to_value(refreshed).unwrap())
                }
                .boxed()
            }
        });
        let spawner = mock_spawner(|| output("installed", "", 0));
        let mut services = services(registry, spawner.clone(), "1.14.20");
        services.latest_versions = latest_versions;
        services.http_client = http_client;
        services.manifest = manifest(json!([{
            "driver": OPENCODE,
            "t3CodeRange": ">=0.0.42",
            "recommendedVersion": "1.14.20",
            "ranges": [{ "range": "=1.14.20", "status": "supported" }],
        }]));
        let updater = layer(services);

        let result = updater
            .update_provider(UpdateProviderTarget {
                provider: OPENCODE.to_owned(),
                instance_id: None,
                target_version: (!default_mode).then(|| "1.14.20".to_owned()),
            })
            .await
            .unwrap();

        let expected: &[&str] = match mode {
            "default-precurrent" => &[],
            "default" => &["npm install -g opencode-ai@latest"],
            _ => &["npm install -g opencode-ai@1.14.20"],
        };
        assert_eq!(spawner.commands(), expected, "{mode}");
        let provider = serde_json::to_value(&result.providers[0]).unwrap();
        assert_eq!(provider["updateState"]["status"], status, "{mode}");
        if default_mode || mode == "targeted" {
            assert_eq!(
                provider["updateState"]["message"],
                "OpenCode CLI updated. Restart the configured local OpenCode server to use the new version.",
                "{mode}"
            );
        }
        assert_eq!(provider["version"], version, "{mode}");
        assert_eq!(
            provider.get("installedVersion").is_some(),
            mode != "legacy",
            "{mode}"
        );
        if mode == "default-precurrent" {
            continue;
        }
        let (advisory, current) = if mode == "unknown" {
            ("unknown", Value::Null)
        } else {
            ("current", json!("1.14.20"))
        };
        assert_eq!(provider["versionAdvisory"]["status"], advisory, "{mode}");
        assert_eq!(
            provider["versionAdvisory"]["currentVersion"], current,
            "{mode}"
        );
    }
}

struct NoRegistryClient;

impl RegistryClient for NoRegistryClient {
    fn get(
        &self,
        _url: String,
        _accept: &'static str,
    ) -> BoxFuture<'static, Result<(u16, String), String>> {
        panic!("Homebrew's latest should not come from npm")
    }
}

// providerMaintenanceRunner.test.ts:1577
#[tokio::test]
async fn uses_fresh_installer_versions_for_post_update_verification_and_compatibility_checks() {
    let latest = Arc::new(Mutex::new("2.0.0"));
    let mut registry = make_registry(vec![with(&provider(CODEX), &json!({ "version": "1.0.0" }))]);
    let key = lock_key("homebrew");
    registry.capabilities = Box::new({
        let latest = latest.clone();
        move |provider, _| {
            let latest = latest.clone();
            let args = ["upgrade", "--cask", "codex"];
            let mut capabilities = capabilities(
                provider,
                Some("@openai/codex"),
                "/opt/homebrew/bin/brew",
                &args,
                &key,
            );
            capabilities.latest_version = Some(None);
            capabilities.lookup_latest_version = Some(Arc::new(move || {
                let latest = (*latest.lock().unwrap()).to_owned();
                Box::pin(std::future::ready(Some(latest)))
            }));
            capabilities
        }
    });
    let spawner = mock_spawner({
        let latest = latest.clone();
        move || {
            *latest.lock().unwrap() = "2.0.0";
            output("upgraded", "", 0)
        }
    });
    let mut services = services(registry, spawner.clone(), "");
    services.http_client = Arc::new(NoRegistryClient);
    services.manifest = manifest(json!([{
        "driver": CODEX,
        "t3CodeRange": ">=0.0.42",
        "ranges": [
            { "range": "<=2.0.0", "status": "supported" },
            { "range": ">2.0.0", "status": "broken" },
        ],
    }]));
    let updater = layer(services);

    let unchanged = update_state(&updater.update_provider(CODEX).await.unwrap());
    assert_eq!(unchanged["status"], "unchanged");
    assert!(
        unchanged["message"]
            .as_str()
            .unwrap()
            .contains("outdated provider version")
    );
    let expected = ["/opt/homebrew/bin/brew upgrade --cask codex"];
    assert_eq!(spawner.commands(), expected);

    *latest.lock().unwrap() = "3.0.0";
    let refused = update_state(&updater.update_provider(CODEX).await.unwrap());
    assert_eq!(refused["status"], "failed");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("incompatible")
    );
    assert_eq!(spawner.commands(), expected);
}

// providerMaintenanceRunner.test.ts:1645
#[tokio::test]
async fn refuses_incompatible_latest_versions_and_unapproved_or_unpinnable_targets() {
    let compatibility = manifest(json!([{
        "driver": CODEX,
        "t3CodeRange": ">=0.0.42",
        "recommendedVersion": "2.0.0",
        "ranges": [
            { "range": "=2.0.0", "status": "supported" },
            { "range": ">2.0.0", "status": "broken" },
        ],
    }]));
    let registry = make_registry(vec![provider(CODEX)]);
    let state = registry.state.clone();
    let spawner = mock_spawner(|| output("installed", "", 0));
    let mut pinned = services(registry, spawner.clone(), "3.0.0");
    pinned.manifest = compatibility.clone();
    let updater = layer(pinned);
    let target = |target_version: Option<&str>| UpdateProviderTarget {
        provider: CODEX.to_owned(),
        instance_id: None,
        target_version: target_version.map(str::to_owned),
    };

    for version in [None, Some(""), Some("1.0.0"), Some("2.0.0; echo unsafe")] {
        let result = updater.update_provider(target(version)).await.unwrap();
        assert_eq!(update_state(&result)["status"], "failed", "{version:?}");
    }
    assert!(spawner.commands().is_empty());

    state.update(&json!({ "version": "2.0.0" }));
    let result = updater.update_provider(target(Some("2.0.0"))).await;
    assert_eq!(spawner.commands(), ["npm install -g @openai/codex@2.0.0"]);
    assert_eq!(update_state(&result.unwrap())["status"], "succeeded");

    state.update(&json!({ "version": "1.0.0" }));
    let result = updater.update_provider(target(Some("2.0.0"))).await;
    assert_eq!(update_state(&result.unwrap())["status"], "unchanged");

    let mut registry = make_registry(state.providers());
    let key = lock_key("codex-native");
    registry.capabilities = Box::new(move |provider, _| lifecycle_for(provider, &key));
    let mut native = services(registry, spawner.clone(), "3.0.0");
    native.manifest = compatibility;
    let result = layer(native).update_provider(target(Some("2.0.0"))).await;
    assert_eq!(update_state(&result.unwrap())["status"], "failed");
    assert_eq!(spawner.commands().len(), 2);
}

/// The Antigravity installation, of which the runner only starts and watches an install.
struct FakeAntigravity {
    started: Result<ProviderInstallState, AntigravityInstallationError>,
    changes: Vec<ProviderInstallState>,
}

impl AntigravityInstallationService for FakeAntigravity {
    fn managed_directory(&self) -> &Path {
        panic!("unused")
    }
    fn resolve<'a>(
        &'a self,
        _binary_path: Option<&'a str>,
        _environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityExecutable, AntigravityInstallationError>> {
        panic!("unused")
    }
    fn acquire<'a>(
        &'a self,
        _binary_path: Option<&'a str>,
        _environment: Option<&'a HashMap<String, String>>,
    ) -> BoxFuture<'a, Result<AntigravityLease, AntigravityInstallationError>> {
        panic!("unused")
    }
    fn compatibility(&self, _version: &str) -> Option<CompatibilityAdvisory> {
        panic!("unused")
    }
    fn start(&self) -> BoxFuture<'_, Result<ProviderInstallState, AntigravityInstallationError>> {
        std::future::ready(self.started.clone()).boxed()
    }
    fn cancel<'a>(
        &'a self,
        _operation_id: &'a str,
    ) -> BoxFuture<'a, Result<ProviderInstallState, AntigravityInstallationError>> {
        panic!("unused")
    }
    fn state(&self) -> ProviderInstallState {
        panic!("unused")
    }
    fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        stream::iter(self.changes.clone()).boxed()
    }
    fn check_for_update(&self) -> BoxFuture<'_, ()> {
        panic!("unused")
    }
    fn remove<'a>(
        &'a self,
        _protected_binary_paths: &'a [String],
    ) -> BoxFuture<'a, Result<(), AntigravityInstallationError>> {
        panic!("unused")
    }
}

fn install_state(phase: ProviderInstallPhase, message: Option<&str>) -> ProviderInstallState {
    ProviderInstallState {
        driver: "antigravity",
        operation_id: None,
        phase,
        downloaded_bytes: 0,
        total_bytes: None,
        version: None,
        installed_version: Some("1.2.3".to_owned()),
        executable_path: None,
        source: None,
        can_remove: true,
        message: message.map(str::to_owned),
    }
}

/// Own test: no TypeScript case covers `updateProvider`'s Antigravity branch (lines 414–475).
#[tokio::test]
async fn updates_antigravity_through_its_installation() {
    use ProviderInstallPhase::{Downloading, Failed, Idle, Succeeded, Verifying};
    let running = install_state(Downloading, None);
    for (started, changes, status, message) in [
        (
            install_state(Idle, None),
            vec![],
            "succeeded",
            "Antigravity CLI 1.2.3 is up to date.",
        ),
        (
            running.clone(),
            vec![
                running.clone(),
                install_state(Verifying, None),
                install_state(Succeeded, Some("Installed.")),
            ],
            "succeeded",
            "Installed.",
        ),
        (
            running.clone(),
            vec![running, install_state(Failed, None)],
            "failed",
            "Antigravity CLI update failed.",
        ),
    ] {
        let registry = make_registry(vec![provider("antigravity")]);
        let state = registry.state.clone();
        let spawner = mock_spawner(|| output("", "", 0));
        let mut services = services(registry, spawner.clone(), "1.0.0");
        services.antigravity_installation = Some(Arc::new(FakeAntigravity {
            started: Ok(started),
            changes,
        }));

        layer(services)
            .update_provider("antigravity")
            .await
            .unwrap();
        assert_eq!(
            state.states(),
            pairs(&[
                ("running", "Updating Antigravity CLI runtime…"),
                (status, message),
            ])
        );
        assert!(spawner.commands().is_empty());
    }

    let registry = make_registry(vec![provider("antigravity")]);
    let mut services = services(registry, mock_spawner(|| output("", "", 0)), "1.0.0");
    services.antigravity_installation = Some(Arc::new(FakeAntigravity {
        started: Err(installation_error("start", "No room left.", None)),
        changes: vec![],
    }));
    let error = layer(services)
        .update_provider("antigravity")
        .await
        .unwrap_err();
    assert_eq!(error.provider, "antigravity");
    assert_eq!(error.reason, "No room left.");
}

/// Own test: a provider without an update command (line 481).
#[tokio::test]
async fn refuses_a_provider_without_one_click_updates() {
    let mut registry = make_registry(vec![provider(CODEX)]);
    registry.capabilities = Box::new(|provider, _| {
        let mut capabilities = lifecycle_for(provider, "unused");
        capabilities.update = None;
        capabilities
    });
    let state = registry.state.clone();
    let updater = make_test_runner(registry, &mock_spawner(|| output("", "", 0)), "1.0.0");

    let error = updater.update_provider(CODEX).await.unwrap_err();
    assert_eq!(
        error.reason,
        "This provider does not support one-click updates."
    );
    assert!(state.states().is_empty());
}

/// Own test: the child must not inherit the names TypeScript sets to `undefined`.
#[test]
fn removes_the_unset_names_from_the_childs_environment() {
    let action = |unset_env: &[&str]| BasicAction {
        command: "grok update".to_owned(),
        executable: "grok".to_owned(),
        args: vec!["update".to_owned()],
        lock_key: "grok".to_owned(),
        env: Some(HashMap::from([(
            "GROK_HOME".to_owned(),
            "/home".to_owned(),
        )])),
        unset_env: unset_env.iter().map(|name| (*name).to_owned()).collect(),
    };
    let (env, extend_env) = child_environment(&action(&[]));
    assert!(extend_env);
    assert_eq!(env.unwrap().len(), 1);

    let has_path = |env: &HashMap<String, String>| {
        env.keys()
            .any(|name| name == "PATH" || (cfg!(windows) && name.eq_ignore_ascii_case("PATH")))
    };
    let (env, extend_env) = child_environment(&action(&["UNRELATED_NAME"]));
    assert!(!extend_env);
    assert!(has_path(&env.unwrap()));
    let env = child_environment(&action(&["PATH"])).0.unwrap();
    assert!(!has_path(&env));
    assert_eq!(env["GROK_HOME"], "/home");
}

/// Own test: `TextDecoder` with `stream: true`.
#[test]
fn decodes_a_character_cut_between_two_chunks() {
    let bytes = "a…b".as_bytes();
    for boundary in 0..=bytes.len() {
        let mut decoder = TextDecoder::default();
        let first = decoder.decode(&bytes[..boundary]);
        assert_eq!(first + &decoder.decode(&bytes[boundary..]), "a…b");
    }
    assert_eq!(TextDecoder::default().decode(b"a\xffb"), "a\u{fffd}b");
}
