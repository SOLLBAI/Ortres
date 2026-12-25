//! `apps/server/src/provider/ProviderRegistry.test.ts`: the cases that build the registry.
//!
//! TypeScript fails a probe with a defect. A probe here cannot throw, so a failing one reports a
//! snapshot of another instance, which `correlateSnapshotWithSource` rejects.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::future::ready;
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_core::server_snapshot_probe::compact_slash_command;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::{Notify, Semaphore, broadcast, mpsc};
use tokio::task::JoinHandle;

use super::super::carry_saved_antigravity_account::{
    HostEnvironment, LiveProviderStatusCacheFiles, ModelManifestService, ProviderStatusCacheFiles,
};
use super::super::probe::HostProcessEnvironment;
use super::super::{ProviderMaintenanceActionKind, make_manual_provider_maintenance_capabilities};
use super::*;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider::errors::ProviderDriverError;
use crate::provider::model_manifest::{BUNDLED_MODEL_MANIFEST, ModelManifestData};
use crate::provider::provider_compatibility::apply_provider_compatibility;
use crate::provider::provider_instance_registry::make_reconcile::{
    ProviderInstanceRegistryInput, ProviderInstanceRegistryServices, SecretReader,
    make_provider_instance_registry,
};
use crate::provider::provider_instance_registry::{
    AnyProviderDriver, ManagedServerProvider, ProviderDriverCreateInput, ProviderInstanceRegistry,
    ServerProvider as Snapshot, SnapshotEffect, SnapshotStream,
};
use crate::provider::provider_instance_registry_mutator::{
    ProviderInstanceConfigMap, ProviderInstanceRegistryMutator,
};
use crate::provider::provider_status_cache;
use crate::settings_secret_value::SecretReferenceField;

const READY_AT: &str = "2026-06-10T00:00:00.000Z";

fn with(base: &Value, members: Value) -> Value {
    let mut value = base.clone();
    for (key, member) in members.as_object().unwrap() {
        value[key] = member.clone();
    }
    value
}

fn model(slug: &str, is_custom: bool) -> Value {
    json!({ "slug": slug, "name": slug, "isCustom": is_custom, "capabilities": null })
}

fn ready_provider(instance_id: &str, driver: &str) -> Value {
    json!({
        "instanceId": instance_id,
        "driver": driver,
        "status": "ready",
        "enabled": true,
        "installed": true,
        "auth": { "status": "authenticated" },
        "checkedAt": READY_AT,
        "version": "1.0.0",
        "models": [],
        "slashCommands": [],
        "skills": [],
    })
}

fn to_json(providers: &[ServerProvider]) -> Vec<Value> {
    let encode = |provider| serde_json::to_value(provider).unwrap();
    providers.iter().map(encode).collect()
}

/// `expect.objectContaining`.
#[track_caller]
fn assert_contains(actual: &Value, expected: &Value) {
    for (key, value) in expected.as_object().unwrap() {
        assert_eq!(actual.get(key), Some(value), "{key}");
    }
}

fn with_bundled_compatibility(snapshot: Value) -> Value {
    let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
    apply_provider_compatibility(snapshot, None, bundled.compatibility.as_deref())
}

/// A `Ref<ServerProvider>`.
#[derive(Clone)]
struct Cell(Arc<Mutex<Value>>);

impl Cell {
    fn new(value: &Value) -> Self {
        Self(Arc::new(Mutex::new(value.clone())))
    }

    fn get(&self) -> Value {
        lock(&self.0).clone()
    }

    fn set(&self, value: &Value) {
        *lock(&self.0) = value.clone();
    }

    fn read(&self) -> SnapshotEffect {
        let cell = self.clone();
        Arc::new(move || ready(cell.get()).boxed())
    }
}

/// `Stream.fromPubSub`.
fn stream_of(changes: &broadcast::Sender<Value>) -> SnapshotStream {
    let changes = changes.clone();
    Arc::new(move || {
        stream::unfold(changes.subscribe(), |mut changes| async move {
            let next = changes.recv().await.ok()?;
            Some((next, changes))
        })
        .boxed()
    })
}

fn instance_with(
    provider: &Value,
    get_snapshot: SnapshotEffect,
    refresh: SnapshotEffect,
) -> ProviderInstance {
    let driver = text(provider, "driver").unwrap().to_owned();
    let maintained = driver.clone();
    ProviderInstance {
        instance_id: text(provider, "instanceId").unwrap().to_owned(),
        driver_kind: driver,
        enabled: true,
        display_name: Arc::new(|| None),
        accent_color: Arc::new(|| None),
        snapshot: ManagedServerProvider {
            get_snapshot,
            refresh,
            stream_changes: Arc::new(|| stream::empty().boxed()),
            is_awaiting_first_check: None,
            resolve_maintenance: Arc::new(move |_| {
                ready(make_manual_provider_maintenance_capabilities(&maintained)).boxed()
            }),
        },
        snapshot_for_cwd: None,
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        driver_members: Arc::new(()),
    }
}

/// An instance whose snapshot and probe are both `cell`.
fn instance_over(cell: &Cell) -> ProviderInstance {
    // Two closures: `get_snapshot` is what tells instances apart.
    instance_with(&cell.get(), cell.read(), cell.read())
}

/// An instance whose probe fails once `failing` is set.
fn failing_instance(provider: &Value, failing: &Arc<AtomicBool>) -> ProviderInstance {
    let (snapshot, broken) = (provider.clone(), Arc::new(AtomicBool::new(false)));
    let get_snapshot: SnapshotEffect = {
        let (snapshot, broken) = (snapshot.clone(), broken.clone());
        Arc::new(move || {
            let mut snapshot = snapshot.clone();
            if broken.load(Ordering::SeqCst) {
                snapshot["instanceId"] = json!("probe-failed");
            }
            ready(snapshot).boxed()
        })
    };
    let failing = failing.clone();
    let refresh: SnapshotEffect = Arc::new(move || {
        broken.store(failing.load(Ordering::SeqCst), Ordering::SeqCst);
        ready(snapshot.clone()).boxed()
    });
    instance_with(provider, get_snapshot, refresh)
}

struct Instances {
    live: Mutex<Vec<ProviderInstance>>,
    changes: broadcast::Sender<()>,
}

impl Instances {
    fn new(live: Vec<ProviderInstance>) -> Arc<Self> {
        Arc::new(Self {
            live: Mutex::new(live),
            changes: broadcast::Sender::new(16),
        })
    }

    fn replace(&self, live: Vec<ProviderInstance>) {
        *lock(&self.live) = live;
        self.changes.send(()).unwrap();
    }
}

impl ProviderInstanceRegistry for Instances {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        let live = lock(&self.live);
        let found = live
            .iter()
            .find(|instance| instance.instance_id == instance_id);
        found.cloned()
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        lock(&self.live).clone()
    }

    fn list_unavailable(&self) -> Vec<Snapshot> {
        Vec::new()
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        panic!("the registry subscribes instead")
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.changes.subscribe()
    }
}

/// `Layer.mock(ProviderInstanceRegistryMutator)` with only `rebuild`.
#[derive(Default)]
struct Mutator {
    rebuilt: Mutex<Vec<Vec<String>>>,
}

impl ProviderInstanceRegistryMutator for Mutator {
    fn reconcile(&self, _: ProviderInstanceConfigMap) -> BoxFuture<'_, ()> {
        panic!("not used")
    }

    fn reload_secrets(&self, _: Option<String>) -> BoxFuture<'_, ()> {
        panic!("not used")
    }

    fn rebuild(&self, instance_ids: Vec<String>) -> BoxFuture<'_, ()> {
        lock(&self.rebuilt).push(instance_ids);
        ready(()).boxed()
    }

    fn apply_secret(&self, _: SecretReference, _: String) -> BoxFuture<'_, Vec<String>> {
        panic!("not used")
    }
}

struct Manifest {
    current: Mutex<Arc<ModelManifestData>>,
    force_refreshes: AtomicUsize,
}

impl Manifest {
    fn bundled() -> Arc<Self> {
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap().clone();
        Arc::new(Self {
            current: Mutex::new(Arc::new(bundled)),
            force_refreshes: AtomicUsize::new(0),
        })
    }
}

impl ModelManifestService for Manifest {
    fn current(&self) -> Arc<ModelManifestData> {
        lock(&self.current).clone()
    }

    fn refresh(&self) -> BoxFuture<'_, Arc<ModelManifestData>> {
        ready(self.current()).boxed()
    }

    fn force_refresh(&self) -> BoxFuture<'_, Arc<ModelManifestData>> {
        self.force_refreshes.fetch_add(1, Ordering::SeqCst);
        ready(self.current()).boxed()
    }

    fn refresh_on_demand(&self) -> BoxFuture<'_, Arc<ModelManifestData>> {
        ready(self.current()).boxed()
    }
}

/// A host whose PATH never changes.
struct FixedHost;

impl HostEnvironment for FixedHost {
    fn path(&self) -> Option<String> {
        None
    }

    fn refresh_path(&self) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }
}

fn services(
    instance_registry: Arc<dyn ProviderInstanceRegistry>,
    directory: &Path,
) -> ProviderRegistryServices {
    ProviderRegistryServices {
        instance_registry,
        instance_registry_mutator: Arc::new(Mutator::default()),
        model_manifest: Manifest::bundled(),
        latest_versions: Arc::new(ProviderLatestVersions::new()),
        host_environment: Arc::new(FixedHost),
        provider_status_cache_dir: directory.to_str().unwrap().to_owned(),
        status_cache_files: Arc::new(LiveProviderStatusCacheFiles),
        now_millis: Arc::new(|| 0),
    }
}

struct Layer {
    registry: Arc<dyn ProviderRegistry>,
    scope: Scope,
    directory: TempDir,
}

async fn build(live: Vec<ProviderInstance>) -> Layer {
    build_over(Instances::new(live), |_| {}).await
}

async fn build_over(
    instances: Arc<dyn ProviderInstanceRegistry>,
    configure: impl FnOnce(&mut ProviderRegistryServices),
) -> Layer {
    let directory = tempfile::tempdir().unwrap();
    let mut services = services(instances, directory.path());
    configure(&mut services);
    let scope = Scope::default();
    let registry = layer(services, &scope).await.unwrap();
    Layer {
        registry,
        scope,
        directory,
    }
}

impl Layer {
    async fn providers(&self) -> Vec<Value> {
        to_json(&self.registry.get_providers().await)
    }

    fn cached(&self, instance_id: &str) -> Value {
        cached(self.directory.path(), instance_id)
    }

    /// The published arrays from now on.
    fn changes(&self) -> BoxStream<'static, Vec<Value>> {
        let changes = self.registry.stream_changes();
        changes.map(|providers| to_json(&providers)).boxed()
    }
}

fn cached(directory: &Path, instance_id: &str) -> Value {
    let file = directory.join(format!("{instance_id}.json"));
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn write_cache(directory: &Path, provider: &Value) {
    let file = directory.join(format!("{}.json", snapshot_instance_key(provider)));
    std::fs::write(file, provider.to_string()).unwrap();
}

async fn first_where(
    changes: &mut BoxStream<'static, Vec<Value>>,
    matches: impl Fn(&[Value]) -> bool,
) -> Vec<Value> {
    loop {
        let providers = changes.next().await.unwrap();
        if matches(&providers) {
            return providers;
        }
    }
}

async fn checked_at(changes: &mut BoxStream<'static, Vec<Value>>, at: &str) {
    first_where(changes, |providers| {
        providers.iter().any(|provider| provider["checkedAt"] == at)
    })
    .await;
}

/// Lets every ready task run until it waits.
async fn settle() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

fn workspace_input(instance_id: &str, cwd: &str, fresh: bool) -> RefreshWorkspaceSnapshotInput {
    RefreshWorkspaceSnapshotInput {
        instance_id: instance_id.to_owned(),
        cwd: cwd.to_owned(),
        scan_cwd: None,
        fresh: Some(fresh),
    }
}

/// Both restart cases: the cached catalog, a refresh that drops models, then a failed refresh.
async fn persists_removals(
    cached_provider: &Value,
    refreshed: &Value,
    pending: &Value,
    failed: &Value,
    boot_models: &Value,
    retained_models: &Value,
    reports_first_check: bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let instance_id = snapshot_instance_key(cached_provider);
    write_cache(directory.path(), cached_provider);
    let next = Cell::new(refreshed);
    let current = Cell::new(pending);
    let refresh: SnapshotEffect = {
        let (next, current) = (next.clone(), current.clone());
        Arc::new(move || {
            current.set(&next.get());
            ready(next.get()).boxed()
        })
    };
    let mut instance = instance_with(cached_provider, current.read(), refresh);
    if reports_first_check {
        let (current, pending) = (current.clone(), pending.clone());
        instance.snapshot.is_awaiting_first_check =
            Some(Arc::new(move || ready(current.get() == pending).boxed()));
    }

    for restarted in [false, true] {
        current.set(pending);
        let scope = Scope::default();
        let instances = Instances::new(vec![instance.clone()]);
        let registry = layer(services(instances, directory.path()), &scope)
            .await
            .unwrap();
        let booted = to_json(&registry.get_providers().await);
        let expected = if restarted {
            retained_models
        } else {
            boot_models
        };
        assert_eq!(&booted[0]["models"], expected);
        if !restarted && reports_first_check {
            // Boot reads the probe state from the cache, not the pending snapshot, and never
            // persists the pending one.
            for key in ["status", "installed", "auth", "version"] {
                assert_eq!(booted[0][key], cached_provider[key], "{key}");
                let persisted = cached(directory.path(), instance_id);
                assert_eq!(persisted[key], cached_provider[key], "{key}");
            }
        }

        registry.refresh_instance(instance_id).await;
        let expected = if restarted {
            retained_models
        } else {
            &refreshed["models"]
        };
        assert_eq!(&cached(directory.path(), instance_id)["models"], expected);

        next.set(failed);
        let after_failure = to_json(&registry.refresh_instance(instance_id).await);
        assert_eq!(&after_failure[0]["models"], retained_models);
        assert_eq!(
            &cached(directory.path(), instance_id)["models"],
            retained_models
        );
        scope.close().await;
    }
}

// ProviderRegistry.test.ts:1782
#[tokio::test]
async fn persists_pi_inventory_removals_across_failed_refreshes_and_registry_restarts() {
    let [default, current, removed] = [
        "default",
        "openai/gpt-6.1-sol",
        "openrouter/google/gemini-2.5-pro",
    ]
    .map(|slug| model(slug, false));
    let custom = model("custom-model", true);
    let cached = with(
        &ready_provider("pi-personal", "pi"),
        json!({
            "auth": { "status": "authenticated", "type": "pi" },
            "models": [default, current, removed, model("removed-custom", true)],
        }),
    );
    let refreshed = with(
        &cached,
        json!({
            "checkedAt": "2026-10-03T00:01:00.000Z",
            "models": [default, current, custom],
        }),
    );
    let pending = with(
        &cached,
        json!({
            "status": "warning",
            "version": null,
            "auth": { "status": "unknown" },
            "models": [default, custom],
        }),
    );
    let failed = with(
        &pending,
        json!({
            "checkedAt": "2026-10-03T00:02:00.000Z",
            "status": "ready",
            "version": "1.0.0",
            "message": "Pi is available, but Ortres could not refresh its models and commands.",
        }),
    );
    persists_removals(
        &cached,
        &refreshed,
        &pending,
        &failed,
        &json!([default, custom, current, removed]),
        &json!([default, custom, current]),
        false,
    )
    .await;
}

struct Codex {
    cached: Value,
    refreshed: Value,
    pending: Value,
    failed: Value,
}

fn codex() -> Codex {
    let slugs = [
        "vega-alpha",
        "joule-alpha",
        "kindle-alpha",
        "ultima-alpha",
        "solstice-alpha",
    ];
    let cached = with(
        &ready_provider("codex-personal", "codex"),
        json!({ "version": "0.153.3", "models": slugs.map(|slug| model(slug, false)) }),
    );
    let custom = model("custom-model", true);
    let refreshed = with(
        &cached,
        json!({
            "checkedAt": "2026-09-04T19:01:00.000Z",
            "models": [model("gpt-6-astra", false), cached["models"][0], custom],
        }),
    );
    let pending = with(
        &cached,
        json!({
            "status": "warning",
            "installed": false,
            "auth": { "status": "unknown" },
            "models": [custom],
        }),
    );
    let failed = with(
        &pending,
        json!({
            "checkedAt": "2026-09-04T19:02:00.000Z",
            "status": "error",
            "installed": true,
        }),
    );
    Codex {
        cached,
        refreshed,
        pending,
        failed,
    }
}

// ProviderRegistry.test.ts:2087
#[tokio::test]
async fn persists_codex_removals_across_failed_refreshes_and_registry_restarts() {
    let codex = codex();
    let custom = model("custom-model", true);
    let mut boot_models = vec![custom.clone()];
    boot_models.extend(list(&codex.cached, "models").iter().cloned());
    persists_removals(
        &codex.cached,
        &codex.refreshed,
        &codex.pending,
        &codex.failed,
        &json!(boot_models),
        &json!([
            custom,
            model("gpt-6-astra", false),
            model("vega-alpha", false)
        ]),
        true,
    )
    .await;
}

// ProviderRegistry.test.ts:2200
#[tokio::test]
async fn keeps_a_check_that_finished_before_boot_over_the_cached_status() {
    let codex = codex();
    let directory = tempfile::tempdir().unwrap();
    let mut instance = instance_over(&Cell::new(&codex.failed));
    instance.snapshot.is_awaiting_first_check = Some(Arc::new(|| ready(false).boxed()));
    // First boot has no cache file; the second has a stale ready one.
    for has_cache in [false, true] {
        if has_cache {
            write_cache(directory.path(), &codex.cached);
        }
        let scope = Scope::default();
        let instances = Instances::new(vec![instance.clone()]);
        let registry = layer(services(instances, directory.path()), &scope)
            .await
            .unwrap();
        assert_eq!(
            to_json(&registry.get_providers().await)[0]["status"],
            "error"
        );
        assert_eq!(
            cached(directory.path(), "codex-personal")["status"],
            "error"
        );
        scope.close().await;
    }
}

struct NoSecrets;

impl SecretReader for NoSecrets {
    fn read(&self, _: Vec<SecretReference>) -> BoxFuture<'_, Vec<Option<String>>> {
        panic!("no secret is configured")
    }

    fn invalidate(&self, _: Vec<SecretReference>) -> BoxFuture<'_, ()> {
        panic!("no secret is configured")
    }
}

type Create = dyn Fn(ProviderDriverCreateInput) -> ProviderInstance + Send + Sync;

struct Driver {
    kind: &'static str,
    create: Box<Create>,
}

impl AnyProviderDriver for Driver {
    fn driver_kind(&self) -> &str {
        self.kind
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        &[]
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        Ok(config.clone())
    }

    fn default_config(&self) -> Value {
        json!({})
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        _: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        ready(Ok((self.create)(input))).boxed()
    }
}

fn config_map(config: Value) -> ProviderInstanceConfigMap {
    config.as_object().unwrap().clone()
}

async fn hydrated(driver: Driver, config: Value) -> ProviderInstanceRegistryServices {
    let input = ProviderInstanceRegistryInput {
        drivers: vec![Arc::new(driver)],
        config_map: config_map(config),
        blocked_reason: None,
    };
    make_provider_instance_registry(input, Arc::new(NoSecrets), Scope::default()).await
}

#[derive(Clone, Copy, PartialEq)]
enum LatePath {
    Replay,
    InFlightMissing,
    InFlightInstalled,
    /// The CLI is found on the early PATH but its check fails until the late PATH. Installed
    /// instances may hold live sessions, so it must not be rebuilt.
    InstalledError,
}

// ProviderRegistry.test.ts:1877. `ProviderHostPathWatcher`, which reports the late PATH in the
// replay cases, only calls `rebuildMissingAndRefresh`; it is called here directly.
#[tokio::test]
async fn recovers_a_copied_driver_environment_after_late_path() {
    for mode in [
        LatePath::Replay,
        LatePath::InFlightMissing,
        LatePath::InFlightInstalled,
        LatePath::InstalledError,
    ] {
        let fails_early = mode == LatePath::InstalledError;
        let replay = mode == LatePath::Replay || fails_early;
        let host_path = Arc::new(Mutex::new("/early/bin".to_owned()));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let is_first = Arc::new(AtomicBool::new(true));
        let create = {
            let (host_path, paths) = (host_path.clone(), paths.clone());
            let (entered, release) = (entered.clone(), release.clone());
            move |_| {
                let copied = lock(&host_path).clone();
                let late = copied.contains("/late/bin");
                lock(&paths).push(copied);
                let installed = mode == LatePath::InFlightInstalled || fails_early || late;
                let is_ready = if fails_early { late } else { installed };
                let snapshot = with(
                    &ready_provider("late-path", "pi"),
                    json!({
                        "installed": false,
                        "status": "warning",
                        "auth": { "status": "unknown" },
                        "version": null,
                    }),
                );
                let mut checked = with(
                    &snapshot,
                    json!({
                        "installed": installed,
                        "status": if is_ready { "ready" } else { "error" },
                    }),
                );
                if !is_ready {
                    checked["message"] = json!("Provider probe failed: transport failed.");
                }
                let current = Cell::new(&snapshot);
                let refresh: SnapshotEffect = {
                    let (current, is_first) = (current.clone(), is_first.clone());
                    let (entered, release) = (entered.clone(), release.clone());
                    Arc::new(move || {
                        let (current, checked) = (current.clone(), checked.clone());
                        let waits = !replay && is_first.swap(false, Ordering::SeqCst);
                        let (entered, release) = (entered.clone(), release.clone());
                        async move {
                            if waits {
                                entered.notify_one();
                                release.notified().await;
                            }
                            current.set(&checked);
                            checked
                        }
                        .boxed()
                    })
                };
                instance_with(&snapshot, current.read(), refresh)
            }
        };
        let driver = Driver {
            kind: "pi",
            create: Box::new(create),
        };
        let config = json!({ "late-path": { "driver": "pi", "enabled": true } });
        let built = hydrated(driver, config).await;
        let layer = build_over(built.registry, |services| {
            services.instance_registry_mutator = built.mutator;
        })
        .await;
        let registry = layer.registry.clone();

        let running = (!replay).then(|| {
            let registry = registry.clone();
            tokio::spawn(async move { registry.refresh(None).await })
        });
        if running.is_some() {
            entered.notified().await;
        }
        *lock(&host_path) = "/early/bin:/late/bin".to_owned();
        assert_eq!(*lock(&paths), ["/early/bin"]);
        let rebuilt = {
            let registry = registry.clone();
            tokio::spawn(async move { registry.rebuild_missing_and_refresh().await })
        };
        if let Some(running) = running {
            settle().await;
            assert_eq!(*lock(&paths), ["/early/bin"]);
            release.notify_one();
            running.await.unwrap();
        }
        rebuilt.await.unwrap();
        assert_eq!(layer.providers().await[0]["installed"], true);
        if mode == LatePath::InFlightInstalled || fails_early {
            assert_eq!(*lock(&paths), ["/early/bin"]);
        } else {
            assert_eq!(*lock(&paths), ["/early/bin", "/early/bin:/late/bin"]);
        }
    }
}

struct CacheProbe {
    instance: ProviderInstance,
    invalidations: Arc<AtomicUsize>,
    probes: Arc<AtomicUsize>,
    maintenance_reads: Arc<Mutex<Vec<&'static str>>>,
}

impl CacheProbe {
    fn new(
        name: &'static str,
        events: &Arc<Mutex<Vec<String>>>,
        hook_fails: &Arc<AtomicBool>,
    ) -> Self {
        let provider = ready_provider(name, "codex");
        let invalidations = Arc::new(AtomicUsize::new(0));
        let probes = Arc::new(AtomicUsize::new(0));
        let maintenance_reads = Arc::new(Mutex::new(Vec::new()));
        let refresh: SnapshotEffect = {
            let (provider, probes) = (provider.clone(), probes.clone());
            Arc::new(move || {
                probes.fetch_add(1, Ordering::SeqCst);
                ready(provider.clone()).boxed()
            })
        };
        let mut instance = instance_with(&provider, Cell::new(&provider).read(), refresh);
        let reads = maintenance_reads.clone();
        instance.snapshot.resolve_maintenance = Arc::new(move |fresh| {
            lock(&reads).push(if fresh { "fresh" } else { "cached" });
            let mut capabilities = make_manual_provider_maintenance_capabilities("codex");
            capabilities.package_name = Some(format!("{name}-package"));
            ready(capabilities).boxed()
        });
        let (count, log) = (invalidations.clone(), events.clone());
        instance.invalidate_caches = Some(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            lock(&log).push(format!("invalidate:{name}"));
            ready(()).boxed()
        }));
        let (reads, log) = (maintenance_reads.clone(), events.clone());
        let hook_fails = hook_fails.clone();
        instance.after_update = Some(Arc::new(move || {
            lock(&reads).push("afterUpdate");
            lock(&log).push(format!("afterUpdate:{name}"));
            let result = if hook_fails.load(Ordering::SeqCst) {
                Err(ProviderDriverError {
                    driver: "codex".to_owned(),
                    instance_id: name.to_owned(),
                    detail: "hook".to_owned(),
                    cause: None,
                })
            } else {
                Ok(())
            };
            ready(result).boxed()
        }));
        Self {
            instance,
            invalidations,
            probes,
            maintenance_reads,
        }
    }

    fn take_maintenance_reads(&self) -> Vec<&'static str> {
        std::mem::take(&mut lock(&self.maintenance_reads))
    }

    fn invalidations(&self) -> usize {
        self.invalidations.load(Ordering::SeqCst)
    }

    fn probes(&self) -> usize {
        self.probes.load(Ordering::SeqCst)
    }
}

// ProviderRegistry.test.ts:2522
#[tokio::test]
async fn invalidates_model_caches_only_for_an_explicit_model_refresh() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let hook_fails = Arc::new(AtomicBool::new(false));
    let first = CacheProbe::new("codex_first", &events, &hook_fails);
    let second = CacheProbe::new("codex_second", &events, &hook_fails);
    let manifest = Manifest::bundled();
    let latest_versions = Arc::new(ProviderLatestVersions::with_seed(
        ["codex_first-package", "codex_second-package"]
            .map(|key| (key.to_owned(), Some("1.0.0".to_owned()))),
    ));
    let instances = Instances::new(vec![first.instance.clone(), second.instance.clone()]);
    let layer = build_over(instances, |services| {
        services.model_manifest = manifest.clone();
        services.latest_versions = latest_versions.clone();
    })
    .await;
    let registry = &layer.registry;
    let read_cached_version = async |key: &str, latest: &'static str| {
        let lookup = move || async move { Ok::<_, ()>(Some(latest.to_owned())) };
        let version = latest_versions.cached(key, lookup, false).await;
        version.unwrap().unwrap()
    };
    let target = |cwd: Option<&str>, fresh| InvalidateModelCachesInput {
        instance_id: Some("codex_first".to_owned()),
        cwd: cwd.map(str::to_owned),
        fresh,
    };

    registry.refresh_instance("codex_first").await;
    registry.refresh(None).await;
    assert_eq!(manifest.force_refreshes.load(Ordering::SeqCst), 0);
    assert_eq!(first.invalidations(), 0);
    assert_eq!(
        read_cached_version("codex_first-package", "2.0.0").await,
        "1.0.0"
    );
    first.take_maintenance_reads();

    registry.invalidate_model_caches(target(None, None)).await;
    // The instance refresh that follows resolves installer metadata fresh itself.
    assert_eq!(first.take_maintenance_reads(), ["cached"]);
    assert_eq!(manifest.force_refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(first.invalidations(), 1);
    assert_eq!(second.invalidations(), 0);
    assert_eq!(
        read_cached_version("codex_first-package", "2.0.0").await,
        "2.0.0"
    );
    assert_eq!(
        read_cached_version("codex_second-package", "2.0.0").await,
        "1.0.0"
    );

    registry
        .invalidate_model_caches(InvalidateModelCachesInput::default())
        .await;
    assert_eq!(first.invalidations(), 2);
    assert_eq!(second.invalidations(), 1);
    assert_eq!(
        read_cached_version("codex_second-package", "2.0.0").await,
        "2.0.0"
    );
    first.take_maintenance_reads();

    // Only a cached workspace refresh leaves the fresh resolution to this call.
    registry
        .invalidate_model_caches(target(Some("/workspace"), None))
        .await;
    assert_eq!(first.take_maintenance_reads(), ["fresh"]);
    registry
        .invalidate_model_caches(target(Some("/workspace"), Some(true)))
        .await;
    assert_eq!(first.take_maintenance_reads(), ["cached"]);

    // An opened model picker probes only when the manifest differs from what the last pass saw.
    let probes_before = second.probes();
    registry.refresh_model_catalog().await;
    assert_eq!(second.probes(), probes_before);
    // The full invalidations above dropped the entry again, so it is seeded anew here.
    read_cached_version("codex_second-package", "2.0.0").await;
    let mut later = (*manifest.current()).clone();
    later.updated_at = Some("2999-01-01T00:00:00Z".to_owned());
    *lock(&manifest.current) = Arc::new(later);
    registry.refresh_model_catalog().await;
    registry.refresh_model_catalog().await;
    assert_eq!(second.probes(), probes_before + 1);
    // A changed manifest also rechecks latest CLI versions.
    assert_eq!(
        read_cached_version("codex_second-package", "3.0.0").await,
        "3.0.0"
    );

    first.take_maintenance_reads();
    second.take_maintenance_reads();
    lock(&events).clear();
    registry.refresh_after_update("codex", "codex_first").await;
    assert_eq!(
        first.take_maintenance_reads()[..2],
        ["afterUpdate", "fresh"]
    );
    assert!(!second.take_maintenance_reads().contains(&"afterUpdate"));
    // Instances sharing the replaced service must not cache its old version.
    assert_eq!(lock(&events)[0], "afterUpdate:codex_first");

    // A failed hook leaves the probe to report what is running.
    hook_fails.store(true, Ordering::SeqCst);
    let probes_before_failed_hook = first.probes();
    let refreshed = to_json(&registry.refresh_after_update("codex", "codex_first").await);
    assert_eq!(first.probes(), probes_before_failed_hook + 1);
    assert!(
        refreshed
            .iter()
            .any(|provider| provider["instanceId"] == "codex_first")
    );
}

// ProviderRegistry.test.ts:2721
#[tokio::test]
async fn refresh_after_update_refreshes_models_and_marks_a_failed_refresh_as_stale() {
    let initial = with(
        &ready_provider("antigravity", "antigravity"),
        json!({ "models": [model("gemini-3-pro", false)] }),
    );
    let snapshot = Cell::new(&initial);
    let fails = Arc::new(AtomicBool::new(false));
    let refresh: SnapshotEffect = {
        let (snapshot, fails) = (snapshot.clone(), fails.clone());
        Arc::new(move || {
            let members = if fails.load(Ordering::SeqCst) {
                json!({ "instanceId": "probe-failed" })
            } else {
                json!({ "models": [model("gemini-3.1-pro", false)] })
            };
            snapshot.set(&with(&snapshot.get(), members));
            ready(snapshot.get()).boxed()
        })
    };
    let mut instance = instance_with(&initial, snapshot.read(), refresh);
    let listings = Arc::new(AtomicUsize::new(0));
    let count = listings.clone();
    instance.refresh_models = Some(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        ready(Ok(())).boxed()
    }));
    let layer = build(vec![instance]).await;

    let refresh_after_update = || {
        layer
            .registry
            .refresh_after_update("antigravity", "antigravity")
    };
    let updated = to_json(&refresh_after_update().await);
    assert_eq!(listings.load(Ordering::SeqCst), 1);
    assert_eq!(
        updated[0]["models"],
        json!([model("gemini-3.1-pro", false)])
    );

    fails.store(true, Ordering::SeqCst);
    assert!(refresh_after_update().await.is_empty());
    let current = &layer.providers().await[0];
    assert_eq!(current["status"], "error");
    assert_eq!(current["modelsRetained"], true);
    let message = current["message"].as_str().unwrap();
    assert!(message.contains("Shown models may be stale"), "{message}");
    assert_eq!(current["models"], json!([model("gemini-3.1-pro", false)]));
}

// ProviderRegistry.test.ts:2840
#[tokio::test]
async fn a_second_request_for_a_cwd_being_scanned_gets_its_result_even_if_the_first_leaves() {
    let provider = ready_provider("codex", "codex");
    let mut instance = instance_over(&Cell::new(&provider));
    let scans = Arc::new(AtomicUsize::new(0));
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (scans, started, release) = (scans.clone(), started.clone(), release.clone());
        instance.snapshot_for_cwd = Some(Arc::new(move |_| {
            let (provider, started) = (provider.clone(), started.clone());
            let release = release.clone();
            scans.fetch_add(1, Ordering::SeqCst);
            async move {
                started.notify_one();
                release.notified().await;
                Ok(provider)
            }
            .boxed()
        }));
    }
    let layer = build(vec![instance]).await;
    let refresh = || {
        let registry = layer.registry.clone();
        let input = workspace_input("codex", "/workspace", false);
        tokio::spawn(async move { registry.refresh_workspace_snapshot(input).await })
    };
    let first = refresh();
    started.notified().await;
    let second = refresh();
    settle().await;
    first.abort();
    release.notify_one();
    let providers = to_json(&second.await.unwrap());
    let snapshots = list(&providers[0], "workspaceSnapshots");
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0]["cwd"], "/workspace");
    assert_eq!(scans.load(Ordering::SeqCst), 1);
}

/// A login shell whose profile adds a PATH entry, as one edited after launch would.
struct LateLoginShell;

impl ChildProcessHandle for LateLoginShell {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        let printed = "__ORTRES_ENV_PATH_START__\n/opt/late:/usr/bin\n__ORTRES_ENV_PATH_END__\n";
        stream::iter([Ok(printed.as_bytes().to_vec())]).boxed()
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        stream::empty().boxed()
    }

    fn write_stdin(&self, _: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        ready(Ok(())).boxed()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        ready(Ok(0)).boxed()
    }
}

impl ChildProcessSpawner for LateLoginShell {
    fn spawn(
        &self,
        command: String,
        _: Vec<String>,
        _: Option<String>,
        _: Option<HashMap<String, String>>,
        _: bool,
        _: bool,
        _: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        assert_eq!(command, "/bin/sh");
        let shell: Arc<dyn ChildProcessHandle> = Arc::new(LateLoginShell);
        ready(Ok(shell)).boxed()
    }
}

// ProviderRegistry.test.ts:2948
#[tokio::test]
async fn rebuilds_only_instances_missing_their_cli_when_a_refresh_finds_a_new_path() {
    for (platform, path, expected_path) in [
        ("win32", "C:\\Windows", "C:\\Windows;C:\\Tools"),
        ("linux", "/usr/bin", "/opt/late:/usr/bin"),
    ] {
        let make_instance = |id: &str, installed: bool| {
            let status = if installed { "ready" } else { "error" };
            let provider = with(
                &ready_provider(id, "codex"),
                json!({ "status": status, "installed": installed }),
            );
            instance_over(&Cell::new(&provider))
        };
        let instances = vec![
            make_instance("present", true),
            make_instance("missing", false),
        ];
        let environment = [("PATH", path), ("SHELL", "/bin/sh")]
            .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let environment = Arc::new(Mutex::new(HashMap::from(environment)));
        let host = HostProcessEnvironment {
            environment: environment.clone(),
            platform: platform.to_owned(),
            read_windows_environment: Arc::new(|_, _| {
                HashMap::from([("PATH".to_owned(), "C:\\Windows;C:\\Tools".to_owned())])
            }),
            list_login_shell_candidates: |_, shell| shell.map(str::to_owned).into_iter().collect(),
            spawner: Some(Arc::new(LateLoginShell)),
        };
        let mutator = Arc::new(Mutator::default());
        let layer = build_over(Instances::new(instances), |services| {
            services.host_environment = Arc::new(host);
            services.instance_registry_mutator = mutator.clone();
        })
        .await;
        layer.registry.refresh(None).await;
        assert_eq!(lock(&environment)["PATH"], expected_path);
        assert_eq!(*lock(&mutator.rebuilt), [["missing"]]);
        // The next refresh reuses the PATH read moments ago.
        layer.registry.refresh(None).await;
        assert_eq!(lock(&mutator.rebuilt).len(), 1);
    }
}

// ProviderRegistry.test.ts:3048
#[tokio::test]
async fn publishes_a_new_label_for_an_instance_the_registry_kept_live() {
    let labelled = |label: &str| {
        let provider = ready_provider("account-a", "antigravity");
        with(&provider, json!({ "displayName": label }))
    };
    let snapshot = Cell::new(&labelled("Account A"));
    let refresh: SnapshotEffect = Arc::new(|| panic!("unused"));
    let instance = instance_with(&snapshot.get(), snapshot.read(), refresh);
    let instances = Instances::new(vec![instance]);
    let layer = build_over(instances.clone(), |_| {}).await;
    let mut changes = layer.changes();
    snapshot.set(&labelled("Account B"));
    instances.changes.send(()).unwrap();
    first_where(&mut changes, |providers| {
        providers[0]["displayName"] == "Account B"
    })
    .await;
}

type Scan = (String, oneshot::Sender<Value>);

struct RescanInstance {
    instance: ProviderInstance,
    rescans: mpsc::UnboundedSender<String>,
    reports: mpsc::UnboundedReceiver<String>,
}

impl RescanInstance {
    fn new(scans: &mpsc::UnboundedSender<Scan>) -> Self {
        let mut instance = instance_over(&Cell::new(&rescan_provider()));
        let (rescans, received) = mpsc::unbounded_channel::<String>();
        let (reported, reports) = mpsc::unbounded_channel();
        let received = Mutex::new(Some(received));
        // A pull-based stream pulls the next report only after the registry queued the last.
        instance.workspace_rescans = Some(Arc::new(move || {
            let received = lock(&received).take().unwrap();
            let reported = reported.clone();
            stream::unfold(
                (received, reported),
                |(mut received, reported)| async move {
                    let cwd = received.recv().await?;
                    // The test may no longer listen.
                    let _ = reported.send(cwd.clone());
                    Some((cwd, (received, reported)))
                },
            )
            .boxed()
        }));
        let scans = scans.clone();
        instance.snapshot_for_cwd = Some(Arc::new(move |cwd: &str| {
            let (complete, result) = oneshot::channel();
            scans.send((cwd.to_owned(), complete)).unwrap();
            async move { Ok(result.await.unwrap()) }.boxed()
        }));
        Self {
            instance,
            rescans,
            reports,
        }
    }

    fn report(&self, cwd: &str) {
        self.rescans.send(cwd.to_owned()).unwrap();
    }
}

fn rescan_provider() -> Value {
    ready_provider("claude", "claudeCode")
}

/// `makeWorkspaceRescanHarness`.
struct Rescans {
    first: RescanInstance,
    instances: Arc<Instances>,
    layer: Layer,
    scan_requests: mpsc::UnboundedSender<Scan>,
    scans: mpsc::UnboundedReceiver<Scan>,
}

impl Rescans {
    async fn new() -> Self {
        let (scan_requests, scans) = mpsc::unbounded_channel();
        let first = RescanInstance::new(&scan_requests);
        let instances = Instances::new(vec![first.instance.clone()]);
        Self {
            layer: build_over(instances.clone(), |_| {}).await,
            first,
            instances,
            scan_requests,
            scans,
        }
    }

    async fn next_scan(&mut self, cwd: &str) -> oneshot::Sender<Value> {
        let (scanned, complete) = self.scans.recv().await.unwrap();
        assert_eq!(scanned, cwd);
        complete
    }

    fn refresh(&self, cwd: &str, fresh: bool) -> JoinHandle<Vec<Value>> {
        let registry = self.layer.registry.clone();
        let input = workspace_input("claude", cwd, fresh);
        tokio::spawn(async move { to_json(&registry.refresh_workspace_snapshot(input).await) })
    }

    async fn seed(&mut self, cwd: &str) {
        let pending = self.refresh(cwd, false);
        complete(self.next_scan(cwd).await, "initial");
        pending.await.unwrap();
    }

    /// A later requested cwd reaching the serial consumer proves the previous rescan settled,
    /// including when that rescan correctly publishes no change. Seed "/barrier" first; it rescans
    /// to the skills it was seeded with, so it never stamps workspaceRescannedAt.
    async fn drain_rescans(&mut self) {
        self.first.report("/barrier");
        complete(self.next_scan("/barrier").await, "initial");
    }

    /// Reports `cwd` and lets the consumer reach its wait on the running scan.
    async fn report_during_scan(&mut self, cwd: &str) {
        self.first.report(cwd);
        self.first.reports.recv().await.unwrap();
        settle().await;
    }

    async fn skills_of(&self, cwd: &str) -> Option<Vec<String>> {
        skills_of(&self.layer.providers().await, cwd)
    }

    async fn rescanned_at(&self) -> Option<Value> {
        self.layer.providers().await[0]
            .get("workspaceRescannedAt")
            .cloned()
    }
}

fn scan_result(name: &str) -> Value {
    let path = format!("/workspace/{name}/SKILL.md");
    with(
        &rescan_provider(),
        json!({ "skills": [{ "name": name, "path": path, "enabled": true }] }),
    )
}

fn complete(scan: oneshot::Sender<Value>, name: &str) {
    scan.send(scan_result(name)).unwrap();
}

fn skills_of(providers: &[Value], cwd: &str) -> Option<Vec<String>> {
    let snapshot = workspace_snapshot_of(providers.first(), cwd)?;
    let names = list(snapshot, "skills").iter();
    Some(
        names
            .map(|skill| skill["name"].as_str().unwrap().to_owned())
            .collect(),
    )
}

fn names(names: &[&str]) -> Option<Vec<String>> {
    Some(names.iter().map(|name| (*name).to_owned()).collect())
}

// ProviderRegistry.test.ts:3123
#[tokio::test]
async fn rescans_a_requested_cwd_whose_snapshot_is_still_current() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    h.seed("/workspace").await;
    assert_eq!(h.skills_of("/workspace").await, names(&["initial"]));
    h.first.report("/workspace");
    complete(h.next_scan("/workspace").await, "hook");
    h.drain_rescans().await;
    assert_eq!(h.skills_of("/workspace").await, names(&["hook"]));
    // Clients that fetched the old skills are told to fetch again.
    let providers = h.layer.providers().await;
    let scanned = workspace_snapshot_of(providers.first(), "/workspace").unwrap();
    assert!(scanned["checkedAt"].is_string());
    assert_eq!(h.rescanned_at().await.as_ref(), scanned.get("checkedAt"));
}

// ProviderRegistry.test.ts:3143
#[tokio::test]
async fn stamps_a_rescan_whose_awaited_scan_already_published_the_change() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    h.seed("/workspace").await;
    let ordinary = h.refresh("/workspace", true);
    let scan = h.next_scan("/workspace").await;
    h.report_during_scan("/workspace").await;
    complete(scan, "hook");
    ordinary.await.unwrap();
    complete(h.next_scan("/workspace").await, "hook");
    h.drain_rescans().await;
    assert!(h.rescanned_at().await.unwrap().is_string());
}

// ProviderRegistry.test.ts:3163
#[tokio::test]
async fn stamps_a_rescan_that_changed_only_the_directorys_models() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    h.seed("/workspace").await;
    h.first.report("/workspace");
    let models = json!({ "workspaceModels": [model("vendor/live", false)] });
    let scan = h.next_scan("/workspace").await;
    scan.send(with(&scan_result("initial"), models)).unwrap();
    h.drain_rescans().await;
    assert!(h.rescanned_at().await.unwrap().is_string());
}

// ProviderRegistry.test.ts:3178
#[tokio::test]
async fn leaves_workspace_rescanned_at_unset_when_a_rescan_changes_nothing() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    h.seed("/workspace").await;
    h.first.report("/workspace");
    complete(h.next_scan("/workspace").await, "initial");
    h.drain_rescans().await;
    assert_eq!(h.skills_of("/workspace").await, names(&["initial"]));
    assert_eq!(h.rescanned_at().await, None);
}

// ProviderRegistry.test.ts:3192
#[tokio::test]
async fn starts_no_scan_for_a_reported_cwd_nobody_requested() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    h.first.report("/unrequested");
    // The next scan being the barrier's shows the report started none.
    h.drain_rescans().await;
    assert_eq!(h.skills_of("/unrequested").await, None);
}

// ProviderRegistry.test.ts:3203
#[tokio::test]
async fn rescans_after_an_initial_scan_in_flight_when_the_hook_report_arrives() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    let initial = h.refresh("/workspace", false);
    let scan = h.next_scan("/workspace").await;
    h.report_during_scan("/workspace").await;
    complete(scan, "initial");
    // The requesting client's reply is its only copy of the scan, so the rescan must not
    // supersede it.
    let reply = initial.await.unwrap();
    assert_eq!(skills_of(&reply, "/workspace"), names(&["initial"]));
    complete(h.next_scan("/workspace").await, "hook");
    h.drain_rescans().await;
    assert_eq!(h.skills_of("/workspace").await, names(&["hook"]));
}

// ProviderRegistry.test.ts:3230
#[tokio::test]
async fn lets_a_fresh_refresh_started_while_a_rescan_waits_keep_its_own_result() {
    let mut h = Rescans::new().await;
    h.seed("/barrier").await;
    let initial = h.refresh("/workspace", false);
    let initial_scan = h.next_scan("/workspace").await;
    h.report_during_scan("/workspace").await;
    let fresh = h.refresh("/workspace", true);
    let fresh_scan = h.next_scan("/workspace").await;
    complete(initial_scan, "initial");
    // Tokio could otherwise end the fresh scan before the waiting rescan wakes and joins it.
    settle().await;
    complete(fresh_scan, "fresh");
    initial.await.unwrap();
    let reply = fresh.await.unwrap();
    assert_eq!(skills_of(&reply, "/workspace"), names(&["fresh"]));
    // The rescan joins the fresh scan, so the next scan started is the barrier's.
    h.drain_rescans().await;
    assert_eq!(h.skills_of("/workspace").await, names(&["fresh"]));
}

// ProviderRegistry.test.ts:3258
#[tokio::test]
async fn ignores_a_queued_rescan_from_a_replaced_instance() {
    let mut h = Rescans::new().await;
    h.seed("/workspace").await;
    let replacement = RescanInstance::new(&h.scan_requests);
    let mut changes = h.layer.changes();
    h.instances.replace(vec![replacement.instance.clone()]);
    first_where(&mut changes, |providers| {
        providers[0].get("workspaceSnapshots").is_none()
    })
    .await;
    h.seed("/workspace").await;
    h.seed("/barrier").await;
    // The forwarder pulls the second report only after queueing the first.
    h.first.report("/workspace");
    h.first.report("/workspace");
    h.first.reports.recv().await.unwrap();
    h.first.reports.recv().await.unwrap();
    replacement.report("/barrier");
    // A scan started for the stale report would come before the barrier's.
    complete(h.next_scan("/barrier").await, "barrier");
    assert_eq!(h.skills_of("/workspace").await, names(&["initial"]));
}

/// An instance whose folder scans return whatever `scans` holds.
fn scanning_instance(machine: &Cell, scans: &Cell) -> ProviderInstance {
    let scans = scans.clone();
    ProviderInstance {
        snapshot_for_cwd: Some(Arc::new(move |_| ready(Ok(scans.get())).boxed())),
        ..instance_over(machine)
    }
}

// ProviderRegistry.test.ts:3285
#[tokio::test]
async fn scans_scan_cwd_and_keys_the_workspace_snapshot_by_cwd() {
    let provider = ready_provider("codex", "codex");
    let mut instance = instance_over(&Cell::new(&provider));
    let scanned = Arc::new(Mutex::new(Vec::new()));
    let directories = scanned.clone();
    instance.snapshot_for_cwd = Some(Arc::new(move |directory: &str| {
        lock(&directories).push(directory.to_owned());
        let path = format!("{directory}/finalize");
        let skills = json!([{ "name": "finalize", "path": path, "enabled": true }]);
        ready(Ok(with(&provider, json!({ "skills": skills })))).boxed()
    }));
    let layer = build(vec![instance]).await;
    let input = RefreshWorkspaceSnapshotInput {
        scan_cwd: Some("/project".to_owned()),
        ..workspace_input("codex", "/worktree", false)
    };
    let providers = to_json(&layer.registry.refresh_workspace_snapshot(input).await);
    assert_eq!(*lock(&scanned), ["/project"]);
    let snapshot = workspace_snapshot_of(providers.first(), "/worktree").unwrap();
    assert_eq!(snapshot["skills"][0]["path"], "/project/finalize");
}

/// Scans the folder and returns its snapshot.
async fn scan(layer: &Layer, instance_id: &str, fresh: bool) -> Value {
    let input = workspace_input(instance_id, "/workspace", fresh);
    layer.registry.refresh_workspace_snapshot(input).await;
    layer.providers().await[0]["workspaceSnapshots"][0].clone()
}

// ProviderRegistry.test.ts:3376
#[tokio::test]
async fn publishes_workspace_skills_while_machine_health_is_in_error() {
    let compact = compact_slash_command();
    let healthy = with(
        &ready_provider("codex", "codex"),
        json!({ "slashCommands": [compact] }),
    );
    let message = "Codex app-server provider probe failed: unauthorized (401).";
    let unhealthy = with(
        &healthy,
        json!({
            "status": "error",
            "auth": { "status": "unknown" },
            "message": message,
            "slashCommands": [],
        }),
    );
    let skill = |name: &str| {
        let path = format!("/workspace/{name}/SKILL.md");
        json!({ "skills": [{ "name": name, "path": path, "enabled": true }] })
    };
    let later = skill("later");
    let scans = Cell::new(&with(&healthy, skill("first")));
    let instance = scanning_instance(&Cell::new(&unhealthy), &scans);
    let clock = Arc::new(AtomicI64::new(0));
    let now = clock.clone();
    let layer = build_over(Instances::new(vec![instance]), |services| {
        services.now_millis = Arc::new(move || now.load(Ordering::SeqCst));
    })
    .await;
    let expire = || clock.fetch_add(PROVIDER_WORKSPACE_SNAPSHOT_TTL_MS, Ordering::SeqCst);

    let first = scan(&layer, "codex", false).await;
    assert_eq!(first["slashCommands"], json!([compact]));

    expire();
    scans.set(&with(&unhealthy, later.clone()));
    let snapshot = scan(&layer, "codex", false).await;
    assert_eq!(snapshot["skills"], later["skills"]);
    assert_eq!(snapshot["slashCommands"], json!([compact]));
    assert_eq!(snapshot["slashCommandsPending"], true);
    let provider = &layer.providers().await[0];
    assert_eq!(provider["status"], "error");
    assert_eq!(provider["message"], message);

    scans.set(&unhealthy);
    let snapshot = scan(&layer, "codex", false).await;
    assert_eq!(snapshot["skills"], json!([]));

    let discovered = json!({ "name": "review", "description": "Review changes" });
    scans.set(&with(
        &unhealthy,
        json!({ "slashCommands": [discovered], "slashCommandsPending": false }),
    ));
    let snapshot = scan(&layer, "codex", false).await;
    assert_eq!(snapshot["slashCommands"], json!([discovered]));
    assert_eq!(snapshot.get("slashCommandsPending"), None);

    expire();
    scans.set(&with(&healthy, later.clone()));
    let snapshot = scan(&layer, "codex", false).await;
    assert_eq!(snapshot["skills"], later["skills"]);
    assert_eq!(snapshot["slashCommands"], json!([compact]));
    assert_eq!(snapshot.get("slashCommandsPending"), None);
}

// ProviderRegistry.test.ts:3501
#[tokio::test]
async fn rescans_a_folder_whose_model_catalog_could_not_be_read_before_its_ttl() {
    let machine_model = model("opencode/big-pickle", false);
    let project_model = model("uni/medium-gpt", false);
    let provider = with(
        &ready_provider("opencode", "opencode"),
        json!({ "models": [machine_model] }),
    );
    let machine = Cell::new(&provider);
    let scanned = |members: Value| {
        let read = with(&provider, json!({ "slashCommandsPending": false }));
        with(&read, members)
    };
    let scans = Cell::new(&scanned(json!({ "workspaceModelsPending": true })));
    let layer = build(vec![scanning_instance(&machine, &scans)]).await;

    let unread = scan(&layer, "opencode", false).await;
    assert_eq!(unread.get("models"), None);
    assert_eq!(unread["modelsPending"], true);

    let workspace_models = json!([machine_model, project_model]);
    scans.set(&scanned(json!({ "workspaceModels": workspace_models })));
    let recovered = scan(&layer, "opencode", false).await;
    assert_eq!(recovered["models"], workspace_models);
    assert_eq!(recovered.get("modelsPending"), None);

    // A fresh refresh whose machine models change still publishes the folder read it ran.
    let added = model("opencode/new", false);
    let next_models = json!([machine_model, added, project_model]);
    machine.set(&with(
        &provider,
        json!({ "models": [machine_model, added] }),
    ));
    scans.set(&scanned(json!({ "workspaceModels": next_models })));
    let rescanned = scan(&layer, "opencode", true).await;
    assert_eq!(rescanned["models"], next_models);
    assert_eq!(rescanned.get("modelsPending"), None);
}

/// A probe of `provider` that waits for a permit.
fn gated_refresh(
    provider: &Value,
    calls: &Arc<AtomicUsize>,
    started: &Arc<Notify>,
    gate: &Arc<Semaphore>,
) -> SnapshotEffect {
    let (provider, calls) = (provider.clone(), calls.clone());
    let (started, gate) = (started.clone(), gate.clone());
    Arc::new(move || {
        let (provider, started, gate) = (provider.clone(), started.clone(), gate.clone());
        calls.fetch_add(1, Ordering::SeqCst);
        async move {
            started.notify_one();
            let _open = gate.acquire().await.unwrap();
            provider
        }
        .boxed()
    })
}

// ProviderRegistry.test.ts:3618
#[tokio::test]
async fn shares_one_in_flight_pass_between_concurrent_untargeted_refreshes() {
    let provider = ready_provider("codex", "codex");
    let calls = Arc::new(AtomicUsize::new(0));
    let (started, gate) = (Arc::new(Notify::new()), Arc::new(Semaphore::new(0)));
    let refresh = gated_refresh(&provider, &calls, &started, &gate);
    let instance = instance_with(&provider, Cell::new(&provider).read(), refresh);
    let layer = build(vec![instance]).await;
    let refresh = || {
        let registry = layer.registry.clone();
        tokio::spawn(async move { to_json(&registry.refresh(None).await) })
    };
    let first = refresh();
    started.notified().await;
    let second = refresh();
    settle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    gate.add_permits(1);
    for pass in [first, second] {
        let providers = pass.await.unwrap();
        assert_eq!(providers.len(), 1);
        assert_contains(&providers[0], &provider);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    layer.registry.refresh(None).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// ProviderRegistry.test.ts:3711
#[tokio::test]
async fn ignores_a_probe_from_an_instance_that_settings_replaced_mid_refresh() {
    let provider = with(
        &ready_provider("codex", "codex"),
        json!({ "version": "2.0.0" }),
    );
    let retired_probe = with(
        &provider,
        json!({
            "status": "error",
            "installed": false,
            "version": "1.0.0",
            "message": "Codex CLI is not installed.",
        }),
    );
    // Neither the retired probe's failure nor its cached row can stand in for the replacement.
    for (is_manual, probe_fails) in [(true, false), (false, true), (false, false)] {
        let (started, gate) = (Arc::new(Notify::new()), Arc::new(Semaphore::new(0)));
        let snapshot = Cell::new(&retired_probe);
        let probe = gated_refresh(&retired_probe, &Arc::default(), &started, &gate);
        let probed = snapshot.clone();
        let refresh: SnapshotEffect = Arc::new(move || {
            let (probe, probed) = (probe(), probed.clone());
            async move {
                let result = probe.await;
                if probe_fails {
                    probed.set(&with(&result, json!({ "instanceId": "probe-failed" })));
                }
                result
            }
            .boxed()
        });
        let retired = instance_with(&retired_probe, snapshot.read(), refresh);
        let instances = Instances::new(vec![retired]);
        let layer = build_over(instances.clone(), |_| {}).await;
        let mut changes = layer.changes();
        let registry = layer.registry.clone();
        let refresh = tokio::spawn(async move {
            to_json(&if is_manual {
                registry.refresh(None).await
            } else {
                registry.refresh_after_update("codex", "codex").await
            })
        });
        started.notified().await;
        instances.replace(vec![instance_over(&Cell::new(&provider))]);
        first_where(&mut changes, |providers| providers[0]["version"] == "2.0.0").await;
        gate.add_permits(1);
        let result = refresh.await.unwrap();
        if is_manual {
            assert_eq!(result.len(), 1);
            assert_contains(&result[0], &provider);
        } else {
            assert_eq!(result, Vec::<Value>::new());
        }
        let providers = layer.providers().await;
        assert_eq!(providers.len(), 1);
        assert_contains(&providers[0], &provider);
    }
}

// ProviderRegistry.test.ts:3844
#[tokio::test]
async fn keeps_an_enriched_snapshot_that_streams_in_before_a_manual_refresh_returns() {
    let initial = ready_provider("gemini", "acpRegistry");
    let pending = with(
        &initial,
        json!({
            "status": "warning",
            "auth": { "status": "unknown" },
            "checkedAt": "2026-06-10T00:01:00.000Z",
            "message": "Checking ACP authentication, models, and commands in the background...",
        }),
    );
    let enrichment = json!({
        "status": "error",
        "auth": { "status": "unauthenticated" },
        "checkedAt": "2026-06-10T00:01:01.000Z",
        "message": "Sign in to Gemini to use this agent.",
    });
    let enriched = with(&initial, enrichment.clone());
    let snapshot = Cell::new(&initial);
    let changes = broadcast::Sender::new(16);
    let release = Arc::new(Notify::new());
    // Like a managed provider: publish the probe, let enrichment publish its result, then return
    // the probe after a slow tail such as ACP's refreshMethods.
    let refresh: SnapshotEffect = {
        let (snapshot, changes) = (snapshot.clone(), changes.clone());
        let release = release.clone();
        Arc::new(move || {
            for provider in [&pending, &enriched] {
                snapshot.set(provider);
                changes.send(provider.clone()).unwrap();
            }
            let (pending, release) = (pending.clone(), release.clone());
            async move {
                release.notified().await;
                pending
            }
            .boxed()
        })
    };
    let mut instance = instance_with(&initial, snapshot.read(), refresh);
    instance.snapshot.stream_changes = stream_of(&changes);
    let layer = build(vec![instance]).await;
    assert_contains(&layer.providers().await[0], &initial);

    let mut published = layer.changes();
    let registry = layer.registry.clone();
    let refreshed =
        tokio::spawn(async move { to_json(&registry.refresh_instance("gemini").await) });
    checked_at(&mut published, "2026-06-10T00:01:01.000Z").await;
    release.notify_one();
    let returned = refreshed.await.unwrap();
    // The enriched snapshot, not the stale pending one refresh returned.
    assert_contains(&layer.providers().await[0], &enrichment);
    assert_contains(&returned[0], &enrichment);
    assert_contains(&layer.cached("gemini"), &enrichment);
}

// ProviderRegistry.test.ts:3971
#[tokio::test]
async fn persists_the_merged_snapshot_when_a_live_update_has_empty_models() {
    let mut capable = model("claude-opus-4-6", false);
    capable["capabilities"] = json!({ "optionDescriptors": [{
        "id": "reasoning",
        "label": "Reasoning",
        "type": "select",
        "options": [{ "id": "high", "label": "High", "isDefault": true }],
        "currentValue": "high",
    }] });
    let initial = with(
        &ready_provider("cursor", "cursor"),
        json!({ "version": "2026.04.09-f2b0fcd", "models": [capable] }),
    );
    let refreshed = with(
        &initial,
        json!({
            "status": "warning",
            "checkedAt": "2026-06-10T00:01:00.000Z",
            "models": [],
        }),
    );
    let changes = broadcast::Sender::new(16);
    let mut instance = instance_over(&Cell::new(&initial));
    instance.snapshot.stream_changes = stream_of(&changes);
    let layer = build(vec![instance]).await;
    assert_eq!(layer.providers().await[0]["models"], initial["models"]);

    let mut published = layer.changes();
    changes.send(refreshed.clone()).unwrap();
    checked_at(&mut published, "2026-06-10T00:01:00.000Z").await;
    let merged = with(
        &refreshed,
        json!({ "models": initial["models"], "modelsRetained": true }),
    );
    assert_eq!(layer.cached("cursor"), with_bundled_compatibility(merged));
}

/// The status cache on disk, whose next write after `gated` waits.
#[derive(Default)]
struct GatedFiles {
    gated: AtomicBool,
    started: Notify,
    release: Notify,
}

impl ProviderStatusCacheFiles for GatedFiles {
    fn read(
        &self,
        file_path: String,
    ) -> BoxFuture<'_, Option<provider_status_cache::ServerProvider>> {
        LiveProviderStatusCacheFiles.read(file_path)
    }

    fn write(
        &self,
        file_path: String,
        provider: provider_status_cache::ServerProvider,
    ) -> BoxFuture<'_, Result<(), String>> {
        async move {
            if self.gated.swap(false, Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
            }
            LiveProviderStatusCacheFiles
                .write(file_path, provider)
                .await
        }
        .boxed()
    }
}

fn update_input(
    instance_id: &str,
    state: &Value,
    target_version: Option<&str>,
) -> SetMaintenanceActionStateInput {
    SetMaintenanceActionStateInput {
        instance_id: instance_id.to_owned(),
        action: ProviderMaintenanceActionKind::Update,
        state: Some(serde_json::from_value(state.clone()).unwrap()),
        target_version: target_version.map(str::to_owned),
    }
}

// ProviderRegistry.test.ts:4090
#[tokio::test]
async fn streams_the_terminal_update_state_when_it_lands_during_a_slow_cache_write() {
    let initial = ready_provider("claude", "claude");
    let at = |checked_at: &str| with(&initial, json!({ "checkedAt": checked_at }));
    let later_at = "2026-06-10T00:02:00.000Z";
    let changes = broadcast::Sender::new(16);
    let mut instance = instance_over(&Cell::new(&initial));
    instance.snapshot.stream_changes = stream_of(&changes);
    let files = Arc::new(GatedFiles::default());
    let layer = build_over(Instances::new(vec![instance]), |services| {
        services.status_cache_files = files.clone();
    })
    .await;
    let running = json!({
        "status": "running",
        "startedAt": "2026-06-10T00:00:30.000Z",
        "finishedAt": null,
        "message": "Verifying the installed version",
        "output": null,
    });
    let unchanged = with(
        &running,
        json!({
            "status": "unchanged",
            "finishedAt": "2026-06-10T00:01:30.000Z",
            "message": "Update command completed, but Ortres still detects an outdated provider version.",
        }),
    );
    let set_state = |state: &Value| {
        let input = update_input("claude", state, None);
        layer.registry.set_provider_maintenance_action_state(input)
    };
    set_state(&running).await;
    let mut published = layer.changes();

    files.gated.store(true, Ordering::SeqCst);
    changes.send(at("2026-06-10T00:01:00.000Z")).unwrap();
    files.started.notified().await;
    set_state(&unchanged).await;
    files.release.notify_one();
    // The snapshot stream is consumed in order, so this lands after the slow write publishes.
    changes.send(at(later_at)).unwrap();

    let mut before_later = None;
    loop {
        let providers = published.next().await.unwrap();
        if providers[0]["checkedAt"] == later_at {
            break;
        }
        before_later = Some(providers);
    }
    assert_eq!(layer.providers().await[0]["updateState"], unchanged);
    // The last streamed providers before the next snapshot carry the terminal update state.
    assert_eq!(before_later.unwrap()[0]["updateState"], unchanged);
}

// ProviderRegistry.test.ts:4251
#[tokio::test]
async fn persists_open_code_removals_without_resurrecting_them_on_a_failed_live_refresh() {
    let kept = model("github/gpt-5", false);
    let initial = with(
        &ready_provider("opencode", "opencode"),
        json!({ "models": [kept, model("removed-plugin/model", false)] }),
    );
    let authoritative = with(
        &initial,
        json!({ "checkedAt": "2026-07-17T00:01:00.000Z", "models": [kept] }),
    );
    let failed = with(
        &authoritative,
        json!({
            "status": "error",
            "auth": { "status": "unknown" },
            "checkedAt": "2026-07-17T00:02:00.000Z",
            "models": [],
            "message": "Failed to refresh OpenCode models.",
        }),
    );
    let changes = broadcast::Sender::new(16);
    let mut instance = instance_over(&Cell::new(&initial));
    instance.snapshot.stream_changes = stream_of(&changes);
    let layer = build(vec![instance]).await;
    let mut published = layer.changes();
    for update in [authoritative, failed] {
        changes.send(update.clone()).unwrap();
        checked_at(&mut published, text(&update, "checkedAt").unwrap()).await;
        assert_eq!(layer.cached("opencode")["models"], json!([kept]));
    }
    assert_eq!(layer.providers().await[0]["models"], json!([kept]));
}

// ProviderRegistry.test.ts:4386
#[tokio::test]
async fn returns_the_cached_provider_list_when_a_manual_refresh_fails() {
    let provider = ready_provider("codex", "codex");
    let instance = failing_instance(&provider, &Arc::new(AtomicBool::new(true)));
    let layer = build(vec![instance]).await;
    let expected = vec![with_bundled_compatibility(provider)];
    assert_eq!(layer.providers().await, expected);
    let registry = &layer.registry;
    assert_eq!(to_json(&registry.refresh(Some("codex")).await), expected);
    assert_eq!(to_json(&registry.refresh_instance("codex").await), expected);
}

fn update_snapshot(advisory: &str) -> Value {
    let latest = match advisory {
        "unknown" => Value::Null,
        "current" => json!("1.0.0"),
        _ => json!("2.0.0"),
    };
    with(
        &ready_provider("codex", "codex"),
        json!({ "versionAdvisory": {
            "status": advisory,
            "currentVersion": "1.0.0",
            "latestVersion": latest,
            "updateCommand": null,
            "canUpdate": true,
            "checkedAt": READY_AT,
            "message": null,
        } }),
    )
}

fn update_state(status: &str) -> Value {
    let is_active = matches!(status, "queued" | "running");
    json!({
        "status": status,
        "startedAt": READY_AT,
        "finishedAt": (!is_active).then_some("2026-06-10T00:01:00.000Z"),
        "message": format!("update {status}"),
        "output": null,
    })
}

// ProviderRegistry.test.ts:4476
#[tokio::test]
async fn retires_a_failed_update_result_once_a_refresh_reports_the_provider_current() {
    for (status, advisory, is_retired) in [
        ("unchanged", "current", true),
        ("failed", "current", true),
        ("unchanged", "behind_latest", false),
        ("failed", "behind_latest", false),
        // The probe publishes `unknown` until the latest-version check lands.
        ("unchanged", "unknown", false),
        ("queued", "current", false),
        ("running", "current", false),
        ("succeeded", "current", false),
        ("failed", "unknown", false),
    ] {
        let snapshot = Cell::new(&update_snapshot("behind_latest"));
        let layer = build(vec![instance_over(&snapshot)]).await;
        let state = update_state(status);
        let input = update_input("codex", &state, None);
        let registry = &layer.registry;
        registry.set_provider_maintenance_action_state(input).await;
        snapshot.set(&update_snapshot(advisory));
        let refreshed = to_json(&registry.refresh(Some("codex")).await);
        let expected = (!is_retired).then_some(&state);
        assert_eq!(
            refreshed[0].get("updateState"),
            expected,
            "{status} {advisory}"
        );
    }
}

// ProviderRegistry.test.ts:4511
#[tokio::test]
async fn keeps_a_recommended_version_install_after_a_current_refresh() {
    for status in ["failed", "unchanged"] {
        let snapshot = Cell::new(&update_snapshot("current"));
        let layer = build(vec![instance_over(&snapshot)]).await;
        let state = update_state(status);
        let input = update_input("codex", &state, Some("0.9.0"));
        let registry = &layer.registry;
        registry.set_provider_maintenance_action_state(input).await;
        let refreshed = to_json(&registry.refresh(Some("codex")).await);
        assert_eq!(refreshed[0]["updateState"], state);
    }
}

// ProviderRegistry.test.ts:4534. TypeScript runs the real Codex driver and saves settings; here a
// driver that checks its binary when it is created stands in for it, and `reconcile` is what a
// saved settings change calls.
#[tokio::test]
async fn re_probes_when_settings_change_the_codex_binary_path() {
    let config = |binary_path: &str| {
        json!({ "codex": {
            "driver": "codex",
            "enabled": true,
            "config": { "binaryPath": binary_path },
        } })
    };
    let probed = Arc::new(Mutex::new(Vec::new()));
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let create = {
        let (probed, started, release) = (probed.clone(), started.clone(), release.clone());
        move |input: ProviderDriverCreateInput| {
            let binary_path = text(&input.config, "binaryPath").unwrap().to_owned();
            let pending = with(
                &ready_provider("codex", "codex"),
                json!({
                    "status": "warning",
                    "installed": false,
                    "auth": { "status": "unknown" },
                    "version": null,
                }),
            );
            let current = Cell::new(&pending);
            let changes = broadcast::Sender::new(16);
            let mut instance = instance_over(&current);
            instance.snapshot.stream_changes = stream_of(&changes);
            let (probed, started, release) = (probed.clone(), started.clone(), release.clone());
            tokio::spawn(async move {
                lock(&probed).push(binary_path.clone());
                if binary_path == "second_missing" {
                    started.notify_one();
                    release.notified().await;
                }
                let failed = with(&pending, json!({ "status": "error" }));
                current.set(&failed);
                // Nobody listens yet when the check ends before the registry boots.
                let _ = changes.send(failed);
            });
            instance
        }
    };
    let driver = Driver {
        kind: "codex",
        create: Box::new(create),
    };
    let built = hydrated(driver, config("first_missing")).await;
    let mutator = built.mutator.clone();
    let layer = build_over(built.registry, |services| {
        services.instance_registry_mutator = built.mutator;
    })
    .await;
    let has_status = |status: &'static str| {
        move |providers: &[Value]| {
            providers[0]["status"] == status && providers[0]["installed"] == false
        }
    };
    let mut changes = layer.changes();
    if !has_status("error")(&layer.providers().await) {
        first_where(&mut changes, has_status("error")).await;
    }
    assert_eq!(*lock(&probed), ["first_missing"]);

    let mut changes = layer.changes();
    mutator
        .reconcile(config_map(config("second_missing")))
        .await;
    started.notified().await;
    first_where(&mut changes, has_status("warning")).await;
    release.notify_one();
    first_where(&mut changes, has_status("error")).await;
    assert_eq!(*lock(&probed), ["first_missing", "second_missing"]);
}

// ProviderRegistry.test.ts:4673
#[tokio::test]
async fn includes_unavailable_instance_snapshots_in_get_providers() {
    let driver = Driver {
        kind: "codex",
        create: Box::new(|_| panic!("no instance uses this driver")),
    };
    let config = json!({ "ghost_main": {
        "driver": "ghostDriver",
        "displayName": "A fork-only driver we don't ship",
        "enabled": false,
        "config": { "arbitrary": "payload" },
    } });
    let built = hydrated(driver, config).await;
    let layer = build_over(built.registry, |_| {}).await;
    let providers = layer.providers().await;
    let ghost = providers
        .iter()
        .find(|provider| provider["instanceId"] == "ghost_main")
        .unwrap();
    assert_eq!(ghost["driver"], "ghostDriver");
    assert_eq!(ghost["availability"], "unavailable");
    assert_eq!(ghost.get("setup"), None);
    let reason = ghost["unavailableReason"].as_str().unwrap();
    assert!(reason.contains("ghostDriver"), "{reason}");
}

#[tokio::test]
async fn refuses_a_boot_instance_that_reports_another_instances_snapshot() {
    let provider = ready_provider("codex", "codex");
    for (members, expected) in [
        (
            json!({ "instanceId": "other" }),
            "Provider snapshot instance mismatch: source 'codex' emitted 'other'.",
        ),
        (
            json!({ "driver": "pi" }),
            "Provider snapshot driver mismatch for instance 'codex': source 'codex' emitted 'pi'.",
        ),
    ] {
        let snapshot = Cell::new(&with(&provider, members));
        let instance = instance_with(&provider, snapshot.read(), snapshot.read());
        let directory = tempfile::tempdir().unwrap();
        let services = services(Instances::new(vec![instance]), directory.path());
        let refused = layer(services, &Scope::default()).await;
        assert_eq!(refused.err().as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn closing_the_scope_ends_the_streams() {
    let provider = ready_provider("codex", "codex");
    let layer = build(vec![instance_over(&Cell::new(&provider))]).await;
    let mut changes = layer.changes();
    layer.scope.close().await;
    while changes.next().await.is_some() {}
    assert!(layer.changes().next().await.is_none());
}

#[tokio::test]
async fn reads_maintenance_capabilities_only_for_an_instance_of_that_driver() {
    let mut instance = instance_over(&Cell::new(&ready_provider("codex", "codex")));
    instance.snapshot.resolve_maintenance = Arc::new(|fresh| {
        let mut capabilities = make_manual_provider_maintenance_capabilities("codex");
        capabilities.package_name = Some(format!("fresh: {fresh}"));
        ready(capabilities).boxed()
    });
    let layer = build(vec![instance]).await;
    let package_name = async |instance_id: &str, provider: &str, fresh: Option<bool>| {
        let registry = &layer.registry;
        let capabilities = registry
            .get_provider_maintenance_capabilities_for_instance(instance_id, provider, fresh)
            .await;
        assert_eq!(capabilities.provider, provider);
        capabilities.package_name
    };
    let fresh = package_name("codex", "codex", Some(true)).await;
    assert_eq!(fresh.as_deref(), Some("fresh: true"));
    let cached = package_name("codex", "codex", None).await;
    assert_eq!(cached.as_deref(), Some("fresh: false"));
    assert_eq!(package_name("codex", "pi", None).await, None);
    assert_eq!(package_name("gone", "codex", None).await, None);
}
