//! Port of `apps/server/src/provider/providerInstallation.test.ts`, with cases for Codex and for
//! what the TypeScript tests leave out.

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::join;
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_snapshot::ServerProvider;
use pretty_assertions::assert_eq;
use tokio::sync::{Notify, broadcast, watch};

use super::*;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::provider::antigravity_installation::{
    AntigravityInstallation, AntigravityInstallationOptions,
};
use crate::provider::codex_installation::{CodexInstallationOptions, CodexInstallationServices};
use crate::provider::drivers::antigravity_driver::driver_tests::soon;
use crate::provider::errors::ProviderDriverError;
use crate::provider::model_manifest::BUNDLED_MODEL_MANIFEST;
use crate::provider::provider_instance_registry::{ManagedServerProvider, ProviderInstance};
use crate::provider::provider_instance_registry_hydration::tests::Settings;
use crate::provider::provider_registry::{
    InvalidateModelCachesInput, RefreshWorkspaceSnapshotInput, SetMaintenanceActionStateInput,
};
use crate::settings_secret_value::SecretReference;

const INSTANCE_ID: &str = "antigravity";

fn idle(driver: &'static str) -> ProviderInstallState {
    ProviderInstallState {
        driver,
        operation_id: None,
        phase: ProviderInstallPhase::Idle,
        downloaded_bytes: 0,
        total_bytes: None,
        version: None,
        installed_version: None,
        executable_path: None,
        source: None,
        can_remove: false,
        message: None,
    }
}

fn installing(operation_id: &str, phase: ProviderInstallPhase) -> ProviderInstallState {
    ProviderInstallState {
        operation_id: Some(operation_id.to_owned()),
        phase,
        ..idle(ANTIGRAVITY)
    }
}

type Calls = Arc<Mutex<Vec<String>>>;

/// An installation that records its calls. `start` begins the next of `operations`.
struct Installation {
    prefix: &'static str,
    calls: Calls,
    state: watch::Sender<ProviderInstallState>,
    operations: Mutex<Vec<&'static str>>,
    watches: AtomicUsize,
    protected_paths: Mutex<Vec<String>>,
    failing: Option<InstallationError>,
    update_checked: Arc<Notify>,
}

impl Installation {
    fn new(driver: &'static str, prefix: &'static str, calls: &Calls) -> Self {
        Self {
            prefix,
            calls: Arc::clone(calls),
            state: watch::Sender::new(idle(driver)),
            operations: Mutex::default(),
            watches: AtomicUsize::new(0),
            protected_paths: Mutex::default(),
            failing: None,
            update_checked: Arc::default(),
        }
    }

    fn call(&self, name: &str) -> Result<(), InstallationError> {
        lock(&self.calls).push(format!("{}{name}", self.prefix));
        self.failing.clone().map_or(Ok(()), Err)
    }
}

impl ManagedInstallation for Installation {
    fn start(&self) -> Installed<'_, ProviderInstallState> {
        let started = self.call("start").map(|()| {
            if let Some(operation) = lock(&self.operations).first() {
                let state = installing(operation, ProviderInstallPhase::Downloading);
                self.state.send_replace(state);
            }
            self.state.borrow().clone()
        });
        ready(started).boxed()
    }

    fn cancel<'a>(&'a self, operation_id: &'a str) -> Installed<'a, ProviderInstallState> {
        let cancelled = self.call(&format!("cancel {operation_id}"));
        ready(cancelled.map(|()| self.state())).boxed()
    }

    fn state(&self) -> ProviderInstallState {
        self.state.borrow().clone()
    }

    fn changes(&self) -> BoxStream<'static, ProviderInstallState> {
        self.watches.fetch_add(1, Ordering::SeqCst);
        let mut changes = self.state.subscribe();
        changes.mark_changed();
        stream::unfold(changes, |mut changes| async move {
            changes.changed().await.ok()?;
            let state = changes.borrow_and_update().clone();
            Some((state, changes))
        })
        .boxed()
    }

    fn check_for_update(&self) -> BoxFuture<'_, ()> {
        self.update_checked.notify_one();
        ready(()).boxed()
    }

    fn remove<'a>(&'a self, protected_binary_paths: &'a [String]) -> Installed<'a, ()> {
        *lock(&self.protected_paths) = protected_binary_paths.to_vec();
        ready(self.call("remove")).boxed()
    }
}

fn instance(kind: &str, id: &str) -> ProviderInstance {
    ProviderInstance {
        instance_id: id.to_owned(),
        driver_kind: kind.to_owned(),
        enabled: false,
        display_name: Arc::new(|| None),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot: Arc::new(|| panic!("Installation routing must not probe the provider.")),
            refresh: Arc::new(|| panic!("Installation routing must not probe the provider.")),
            stream_changes: Arc::new(|| {
                panic!("Installation routing must not probe the provider.")
            }),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(|_| {
                panic!("Installation routing must not probe the provider.")
            }),
        },
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        // No adapter and no text generation: a downcast of either finds nothing.
        driver_members: Arc::new(()),
    }
}

/// An Antigravity instance that adds its id to `checked` when its models are refreshed.
fn managed(id: &'static str, enabled: bool, fails: bool, checked: &Calls) -> ProviderInstance {
    let checked = Arc::clone(checked);
    ProviderInstance {
        enabled,
        refresh_models: Some(Arc::new(move || {
            lock(&checked).push(id.to_owned());
            let failed = ProviderDriverError {
                driver: ANTIGRAVITY.to_owned(),
                instance_id: id.to_owned(),
                detail: "Sign in required.".to_owned(),
                cause: None,
            };
            ready(if fails { Err(failed) } else { Ok(()) }).boxed()
        })),
        ..instance(ANTIGRAVITY, id)
    }
}

struct Instances(Vec<ProviderInstance>);

impl ProviderInstanceRegistry for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        let mut instances = self.0.iter();
        instances
            .find(|instance| instance.instance_id == instance_id)
            .cloned()
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        self.0.clone()
    }

    fn list_unavailable(&self) -> Vec<Value> {
        panic!("Installation does not list unavailable instances.")
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        panic!("Installation does not follow the registry.")
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        panic!("Installation does not follow the registry.")
    }
}

/// Takes `refresh_instance` alone.
struct Providers {
    calls: Calls,
    refreshed: Calls,
}

type Refreshed<'a> = BoxFuture<'a, Vec<ServerProvider>>;

impl ProviderRegistry for Providers {
    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> Refreshed<'a> {
        lock(&self.calls).push("refresh".to_owned());
        lock(&self.refreshed).push(instance_id.to_owned());
        ready(Vec::new()).boxed()
    }

    fn get_providers(&self) -> Refreshed<'_> {
        panic!("not called")
    }

    fn refresh<'a>(&'a self, _provider: Option<&'a str>) -> Refreshed<'a> {
        panic!("not called")
    }

    fn reload_secrets_and_refresh<'a>(&'a self, _id: Option<&'a str>) -> Refreshed<'a> {
        panic!("not called")
    }

    fn rebuild_missing_and_refresh(&self) -> Refreshed<'_> {
        panic!("not called")
    }

    fn apply_secret_and_refresh<'a>(
        &'a self,
        _reference: &'a SecretReference,
        _value: &'a str,
    ) -> Refreshed<'a> {
        panic!("not called")
    }

    fn refresh_after_update<'a>(&'a self, _provider: &'a str, _selected: &'a str) -> Refreshed<'a> {
        panic!("not called")
    }

    fn refresh_workspace_snapshot(&self, _input: RefreshWorkspaceSnapshotInput) -> Refreshed<'_> {
        panic!("not called")
    }

    fn invalidate_model_caches(&self, _input: InvalidateModelCachesInput) -> BoxFuture<'_, ()> {
        panic!("not called")
    }

    fn refresh_model_catalog(&self) -> BoxFuture<'_, ()> {
        panic!("not called")
    }

    fn get_provider_maintenance_capabilities_for_instance<'a>(
        &'a self,
        _instance_id: &'a str,
        _provider: &'a str,
        _fresh: Option<bool>,
    ) -> BoxFuture<'a, ProviderMaintenanceCapabilities> {
        panic!("not called")
    }

    fn set_provider_maintenance_action_state(
        &self,
        _input: SetMaintenanceActionStateInput,
    ) -> Refreshed<'_> {
        panic!("not called")
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<ServerProvider>> {
        panic!("not called")
    }
}

struct Harness {
    router: ProviderInstallation,
    antigravity: Arc<Installation>,
    codex: Arc<Installation>,
    settings: Arc<Settings>,
    calls: Calls,
    refreshed: Calls,
    scope: Scope,
}

struct Input {
    instances: Vec<ProviderInstance>,
    settings: Value,
    failing: Option<InstallationError>,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            instances: vec![instance(ANTIGRAVITY, INSTANCE_ID)],
            settings: json!({}),
            failing: None,
        }
    }
}

async fn make_harness(input: Input) -> Harness {
    let (calls, refreshed) = (Calls::default(), Calls::default());
    let antigravity = Arc::new(Installation {
        operations: Mutex::new(vec!["install-1"]),
        failing: input.failing.clone(),
        ..Installation::new(ANTIGRAVITY, "", &calls)
    });
    let codex = Arc::new(Installation {
        failing: input.failing,
        ..Installation::new(CODEX, "codex-", &calls)
    });
    let settings = Arc::new(Settings::new(input.settings));
    let scope = Scope::default();
    let services = ProviderInstallationServices {
        antigravity_installation: Arc::clone(&antigravity) as _,
        codex_installation: Arc::clone(&codex) as _,
        instances: Arc::new(Instances(input.instances)),
        providers: Arc::new(Providers {
            calls: Arc::clone(&calls),
            refreshed: Arc::clone(&refreshed),
        }),
        settings: Arc::clone(&settings) as _,
        host_environment: Arc::default(),
        platform: ortres_shared::host_process::platform().to_owned(),
        home: "/home".to_owned(),
    };
    Harness {
        router: layer(services, &scope).await,
        antigravity,
        codex,
        settings,
        calls,
        refreshed,
        scope,
    }
}

impl Harness {
    fn watches(&self) -> usize {
        self.antigravity.watches.load(Ordering::SeqCst)
    }

    /// Waits for every account check to end.
    async fn checked(&self) {
        let checks = lock(&self.router.account_checks).take();
        soon(checks.unwrap().join_all()).await;
    }

    fn publish(&self, operation_id: &str, phase: ProviderInstallPhase) {
        self.antigravity
            .state
            .send_replace(installing(operation_id, phase));
    }
}

async fn checks_account_access_once_after_installation_is(
    phase: ProviderInstallPhase,
    enabled: bool,
    check_fails: bool,
    expected_checks: usize,
) {
    let checks = Calls::default();
    let harness = make_harness(Input {
        instances: vec![managed(INSTANCE_ID, enabled, check_fails, &checks)],
        ..Input::default()
    })
    .await;
    let (first, second) = join(
        harness.router.start(INSTANCE_ID),
        harness.router.start(INSTANCE_ID),
    )
    .await;
    let started = installing("install-1", ProviderInstallPhase::Downloading);
    assert_eq!((first, second), (Ok(started.clone()), Ok(started)));
    // The check waits for the install, which goes on after both requests.
    tokio::task::yield_now().await;
    assert_eq!(harness.antigravity.state.receiver_count(), 1);
    assert_eq!(lock(&checks).len(), 0);
    harness.publish("install-1", phase);
    harness.checked().await;
    assert_eq!(harness.antigravity.state.receiver_count(), 0);
    assert_eq!(lock(&checks).len(), expected_checks);
    let expected: &[&str] = if expected_checks > 0 {
        &["start", "start", "refresh"]
    } else {
        &["start", "start"]
    };
    assert_eq!(*lock(&harness.calls), expected);
}

#[tokio::test]
async fn checks_account_access_once_after_installation_is_succeeded_enabled_true_check_fails_false()
{
    let phase = ProviderInstallPhase::Succeeded;
    checks_account_access_once_after_installation_is(phase, true, false, 1).await;
}

#[tokio::test]
async fn checks_account_access_once_after_installation_is_succeeded_enabled_true_check_fails_true()
{
    let phase = ProviderInstallPhase::Succeeded;
    checks_account_access_once_after_installation_is(phase, true, true, 1).await;
}

#[tokio::test]
async fn checks_account_access_once_after_installation_is_succeeded_enabled_false_check_fails_false()
 {
    let phase = ProviderInstallPhase::Succeeded;
    checks_account_access_once_after_installation_is(phase, false, false, 0).await;
}

#[tokio::test]
async fn checks_account_access_once_after_installation_is_cancelled_enabled_true_check_fails_false()
{
    let phase = ProviderInstallPhase::Cancelled;
    checks_account_access_once_after_installation_is(phase, true, false, 0).await;
}

#[tokio::test]
async fn checks_account_access_once_after_installation_is_failed_enabled_true_check_fails_false() {
    let phase = ProviderInstallPhase::Failed;
    checks_account_access_once_after_installation_is(phase, true, false, 0).await;
}

#[tokio::test]
async fn checks_every_enabled_instance_on_the_managed_runtime_once_whichever_instance_started_the_install()
 {
    let checked = Calls::default();
    let (work, personal) = ("antigravity_work", "antigravity_personal");
    let harness = make_harness(Input {
        instances: vec![
            // The disabled default instance is listed first, as server.getConfig lists it.
            managed(INSTANCE_ID, false, false, &checked),
            managed("antigravity_custom", true, false, &checked),
            managed(work, true, false, &checked),
            managed(personal, true, false, &checked),
        ],
        settings: json!({
            "providerInstances": {
                "antigravity_custom": {
                    "driver": "antigravity", "config": { "binaryPath": "/external/agy" },
                },
            },
        }),
        ..Input::default()
    })
    .await;
    let (first, second) = join(
        harness.router.start(INSTANCE_ID),
        harness.router.start(personal),
    )
    .await;
    assert!(first.is_ok() && second.is_ok());
    harness.publish("install-1", ProviderInstallPhase::Succeeded);
    harness.checked().await;
    assert_eq!(*lock(&checked), [work, personal]);
    assert_eq!(*lock(&harness.refreshed), [work, personal]);
    assert_eq!(harness.watches(), 1);
}

#[tokio::test]
async fn checks_each_later_install_again_and_leaves_one_that_another_replaced() {
    let checked = Calls::default();
    let harness = make_harness(Input {
        instances: vec![managed(INSTANCE_ID, true, false, &checked)],
        ..Input::default()
    })
    .await;
    harness.router.start(INSTANCE_ID).await.unwrap();
    *lock(&harness.antigravity.operations) = vec!["install-2"];
    harness.router.start(INSTANCE_ID).await.unwrap();
    assert_eq!(harness.watches(), 2);
    harness.publish("install-2", ProviderInstallPhase::Succeeded);
    harness.checked().await;
    assert_eq!(*lock(&checked), [INSTANCE_ID]);
}

#[tokio::test]
async fn stops_waiting_for_an_install_when_the_service_closes() {
    let checked = Calls::default();
    let harness = make_harness(Input {
        instances: vec![managed(INSTANCE_ID, true, false, &checked)],
        ..Input::default()
    })
    .await;
    harness.router.start(INSTANCE_ID).await.unwrap();
    assert_eq!(harness.antigravity.state.receiver_count(), 1);
    harness.scope.close().await;
    assert_eq!(harness.antigravity.state.receiver_count(), 0);
    *lock(&harness.antigravity.operations) = vec!["install-2"];
    harness.router.start(INSTANCE_ID).await.unwrap();
    assert_eq!(harness.antigravity.state.receiver_count(), 0);
    assert_eq!(lock(&checked).len(), 0);
}

fn custom_executable() -> Value {
    json!({
        "providerInstances": {
            "antigravity": { "driver": "antigravity", "config": { "binaryPath": "/external/agy" } },
        },
    })
}

#[tokio::test]
async fn keeps_external_installs_manual_without_hiding_shared_install_status() {
    let harness = make_harness(Input {
        settings: custom_executable(),
        ..Input::default()
    })
    .await;
    let start = harness.router.start(INSTANCE_ID).await.unwrap_err();
    let remove = harness.router.remove(INSTANCE_ID).await.unwrap_err();
    let detail = "This instance uses a custom executable. Clear its binary path to manage installation in Ortres.";
    assert_eq!(start, setup_error(INSTANCE_ID, "install", detail));
    assert_eq!(remove, setup_error(INSTANCE_ID, "remove-install", detail));
    let observed = harness.router.subscribe(INSTANCE_ID).next().await;
    assert_eq!(observed, Some(Ok(idle(ANTIGRAVITY))));
    assert_eq!(*lock(&harness.calls), Vec::<String>::new());
}

#[tokio::test]
async fn protects_another_instances_binary_found_through_its_own_path() {
    let directory = tempfile::tempdir().unwrap();
    let binary = if cfg!(windows) {
        "agy-test.exe"
    } else {
        "agy-test"
    };
    let executable = directory.path().join(binary);
    std::fs::write(&executable, "test").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let harness = make_harness(Input {
        settings: json!({
            "providerInstances": {
                "antigravity-work": {
                    "driver": "antigravity",
                    "config": { "binaryPath": binary },
                    "environment": [
                        { "name": "PATH", "value": directory.path(), "sensitive": false },
                    ],
                },
                "claude-work": { "driver": "claudeAgent", "config": { "binaryPath": " missing " } },
                "pi-work": { "driver": "pi", "config": { "binaryPath": "  " } },
            },
        }),
        ..Input::default()
    })
    .await;
    harness.router.remove(INSTANCE_ID).await.unwrap();
    let executable = executable.to_string_lossy().into_owned();
    assert_eq!(
        *lock(&harness.antigravity.protected_paths),
        [binary.to_owned(), executable, "missing".to_owned()]
    );
    assert_eq!(*lock(&harness.calls), ["remove", "refresh"]);
}

fn codex_settings(config: Value) -> Input {
    Input {
        instances: vec![
            instance(CODEX, "codex"),
            instance(ANTIGRAVITY, INSTANCE_ID),
            instance(CODEX, "codex_work"),
        ],
        settings: json!({ "providerInstances": { "codex": { "driver": "codex", "config": config } } }),
        failing: None,
    }
}

#[tokio::test]
async fn installs_codex_only_after_managed_setup_was_chosen() {
    let detail = "Choose managed setup to install Codex in Ortres.";
    for config in [json!({}), json!({ "setupMode": "existing" })] {
        let harness = make_harness(codex_settings(config)).await;
        let refused = harness.router.start("codex").await.unwrap_err();
        assert_eq!(refused, setup_error("codex", "install", detail));
        let observed = harness.router.subscribe("codex").next().await;
        let refused = setup_error("codex", "observe-install", detail);
        assert_eq!(observed, Some(Err(refused)));
        assert_eq!(*lock(&harness.calls), Vec::<String>::new());
    }
}

#[tokio::test]
async fn manages_codex_under_its_default_command_and_not_under_another() {
    let config = json!({ "setupMode": "managed", "binaryPath": " codex " });
    let harness = make_harness(codex_settings(config)).await;
    assert_eq!(harness.router.start("codex").await, Ok(idle(CODEX)));
    assert_eq!(
        harness.router.cancel("codex", "install-9").await,
        Ok(idle(CODEX))
    );
    assert_eq!(harness.router.remove("codex").await, Ok(idle(CODEX)));
    assert_eq!(*lock(&harness.refreshed), ["codex", "codex_work"]);
    assert_eq!(
        *lock(&harness.calls),
        [
            "codex-start",
            "codex-cancel install-9",
            "codex-remove",
            "refresh",
            "refresh"
        ]
    );
    // Codex has no accounts to check.
    assert_eq!(harness.codex.watches.load(Ordering::SeqCst), 0);

    let config = json!({ "setupMode": "managed", "binaryPath": "/external/codex" });
    let harness = make_harness(codex_settings(config)).await;
    let refused = harness.router.start("codex").await.unwrap_err();
    assert!(refused.detail.contains("custom executable"));
    // An install that already runs can still be cancelled.
    assert!(harness.router.cancel("codex", "install-9").await.is_ok());
}

#[tokio::test]
async fn refuses_an_instance_it_cannot_install_for() {
    let mut input = codex_settings(json!({ "binaryPath": 1 }));
    input.instances.push(instance("cursor", "cursor"));
    input.settings["providerInstances"]["antigravity"] =
        json!({ "driver": "antigravity", "config": { "apiKey": ["hidden"] } });
    let harness = make_harness(input).await;
    let unavailable = "Managed installation is not available for this provider instance.";
    let invalid = "The provider instance configuration is invalid.";
    for (id, detail) in [
        ("cursor", unavailable),
        ("gone", unavailable),
        ("codex", invalid),
        (INSTANCE_ID, invalid),
    ] {
        let refused = harness.router.cancel(id, "install-1").await.unwrap_err();
        assert_eq!(refused, setup_error(id, "cancel-install", detail));
    }
    harness.settings.unreadable.store(true, Ordering::SeqCst);
    let refused = harness.router.remove(INSTANCE_ID).await.unwrap_err();
    let detail = "Could not read provider installation settings.";
    assert_eq!(refused, setup_error(INSTANCE_ID, "remove-install", detail));
}

#[tokio::test]
async fn passes_on_what_the_installation_refuses() {
    let failing = InstallationError {
        operation: "download".to_owned(),
        detail: "Could not download the runtime.".to_owned(),
    };
    let harness = make_harness(Input {
        failing: Some(failing.clone()),
        ..Input::default()
    })
    .await;
    let expected = setup_error(INSTANCE_ID, &failing.operation, &failing.detail);
    let router = &harness.router;
    assert_eq!(router.start(INSTANCE_ID).await, Err(expected.clone()));
    assert_eq!(
        router.cancel(INSTANCE_ID, "install-1").await,
        Err(expected.clone())
    );
    assert_eq!(router.remove(INSTANCE_ID).await, Err(expected));
    assert_eq!(*lock(&harness.refreshed), Vec::<String>::new());
    assert_eq!(harness.watches(), 0);
}

#[tokio::test]
async fn looks_for_an_update_while_someone_watches_unless_update_checks_are_off() {
    let harness = make_harness(Input::default()).await;
    let mut observed = harness.router.subscribe(INSTANCE_ID);
    assert_eq!(observed.next().await, Some(Ok(idle(ANTIGRAVITY))));
    soon(harness.antigravity.update_checked.notified()).await;
    harness.publish("install-1", ProviderInstallPhase::Verifying);
    let verifying = installing("install-1", ProviderInstallPhase::Verifying);
    assert_eq!(observed.next().await, Some(Ok(verifying)));

    let harness = make_harness(Input {
        settings: json!({ "enableProviderUpdateChecks": false }),
        ..Input::default()
    })
    .await;
    let mut observed = harness.router.subscribe(INSTANCE_ID);
    assert_eq!(observed.next().await, Some(Ok(idle(ANTIGRAVITY))));
    tokio::task::yield_now().await;
    let checked = harness.antigravity.update_checked.notified();
    assert_eq!(checked.now_or_never(), None);
}

/// The two installations themselves, on a host that nothing is released for.
#[tokio::test]
async fn reaches_the_installations_of_both_providers() {
    let base_dir = tempfile::tempdir().unwrap();
    let manifest = Arc::new(BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone());
    let services = || CodexInstallationServices {
        manifest_current: {
            let manifest = Arc::clone(&manifest);
            Arc::new(move || Arc::clone(&manifest))
        },
        http: Arc::new(|url| panic!("no case fetches {url}")),
        spawner: Arc::new(NodeChildProcessSpawner::default()),
        platform: "none".to_owned(),
        arch: "none".to_owned(),
        environment: HashMap::new(),
        now: Arc::new(|| 0),
    };
    let codex = CodexInstallationOptions {
        base_dir: base_dir.path().to_owned(),
        ..CodexInstallationOptions::default()
    };
    let codex = Arc::new(CodexInstallation::new(codex, services()));
    let antigravity = AntigravityInstallationOptions {
        base_dir: base_dir.path().to_owned(),
        ..AntigravityInstallationOptions::default()
    };
    let antigravity: Arc<dyn AntigravityInstallationService> = Arc::new(Arc::new(
        AntigravityInstallation::new(antigravity, services()),
    ));
    let installations: [(&str, Arc<dyn ManagedInstallation>); 2] = [
        (CODEX, Arc::new(codex)),
        (ANTIGRAVITY, Arc::new(antigravity)),
    ];
    for (driver, installation) in installations {
        assert_eq!(installation.state().driver, driver);
        let current = installation.changes().next().await;
        assert_eq!(current, Some(installation.state()));
        assert!(installation.start().await.is_err());
        let refused = installation.cancel("install-1").await.unwrap_err();
        assert_eq!(
            refused,
            InstallationError {
                operation: "cancel".to_owned(),
                detail:
                    "This installation is no longer current. Refresh its status before cancelling."
                        .to_owned(),
            }
        );
    }
}
