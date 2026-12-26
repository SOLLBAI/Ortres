#![allow(dead_code, clippy::type_complexity)]

//! Port of `apps/server/src/provider/ProviderRegistry.ts` lines 360–810: the snapshot merge, and
//! how `layer` starts, publishes and persists snapshots.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared, join_all, ready};
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_core::server_snapshot::ServerProvider as DecodedServerProvider;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::{
    MAX_WORKSPACE_SNAPSHOTS_PER_PROVIDER, SetMaintenanceActionStateInput, flag, list,
    merge_provider_models, should_retain_missing_open_code_metadata, text,
};
use crate::provider::model_manifest::{BUNDLED_MODEL_MANIFEST, ModelManifest, ModelManifestData};
use crate::provider::provider_compatibility::apply_provider_compatibility;
use crate::provider::provider_instance_registry::{
    ProviderInstance, ProviderInstanceRegistry, ServerProvider,
};
use crate::provider::provider_instance_registry_mutator::ProviderInstanceRegistryMutator;
use crate::provider::provider_status_cache::{
    self, ExistsFn, ReadFileStringFn, hydrate_cached_provider, is_cached_provider_correlated,
    order_provider_snapshots, read_provider_status_cache, resolve_provider_status_cache_path,
    write_provider_status_cache,
};

/// Why a refresh or scan failed: `Cause.pretty`.
pub(super) type Failure = String;

fn auth_status(provider: &Value) -> Option<&str> {
    provider.pointer("/auth/status").and_then(Value::as_str)
}

/// `carrySavedAntigravityAccount`: Antigravity health checks only initialize; preserve previously
/// verified Google auth across restarts. Returns the `auth` and `status` to keep.
fn carry_saved_antigravity_account(
    previous_provider: &Value,
    next_provider: &Value,
) -> Option<(Value, Value)> {
    let next_status = text(next_provider, "status");
    let next_type = next_provider.pointer("/auth/type");
    let installed = flag(next_provider, "installed");
    if text(next_provider, "driver") != Some("antigravity")
        || text(previous_provider, "driver") != Some("antigravity")
        || !flag(next_provider, "enabled")
        || auth_status(next_provider) != Some("unknown")
        || auth_status(previous_provider) != Some("authenticated")
        || (next_type.is_some() && next_type != previous_provider.pointer("/auth/type"))
        || (!installed && next_status != Some("warning"))
    {
        return None;
    }
    let status = if installed && next_status == Some("warning") {
        json!("ready")
    } else {
        json!(next_status)
    };
    Some((previous_provider["auth"].clone(), status))
}

/// `retainsReadyCatalog`: one failed check after a ready one is often transient, so its retained
/// catalog stays offered.
fn retains_ready_catalog(
    previous_provider: &Value,
    next_provider: &Value,
    status: Option<&str>,
    models: &[Value],
) -> bool {
    flag(next_provider, "enabled")
        && flag(next_provider, "installed")
        && matches!(status, Some("error" | "warning"))
        && auth_status(next_provider) != Some("unauthenticated")
        && !models.is_empty()
        && (text(previous_provider, "status") == Some("ready")
            // Usage and metadata updates republish the same check.
            || (flag(previous_provider, "modelsRetained")
                && previous_provider.get("checkedAt") == next_provider.get("checkedAt")))
}

fn version(provider: &Value) -> Option<&str> {
    text(provider, "version").filter(|version| !version.is_empty())
}

/// `mergeProviderSnapshot`.
pub fn merge_provider_snapshot(
    previous_provider: Option<&Value>,
    next_provider: Value,
    replace_catalog: bool,
) -> Value {
    let Some(previous) = previous_provider else {
        return next_provider;
    };
    let next = next_provider;
    let saved_account = carry_saved_antigravity_account(previous, &next);
    let version_changed = matches!(
        (version(previous), version(&next)),
        (Some(previous), Some(next)) if previous != next
    );
    let authoritative_replace = (replace_catalog || version_changed)
        && text(&next, "status") == Some("ready")
        && !list(&next, "models").is_empty();
    let models = merge_provider_models(
        &next,
        list(previous, "models"),
        list(&next, "models"),
        authoritative_replace,
    );
    // Folder catalogs were compared with the old machine catalog, so every folder rescans.
    let previous_workspaces: Option<Vec<Value>> = previous
        .get("workspaceSnapshots")
        .and_then(Value::as_array)
        .map(|snapshots| {
            let mut snapshots = snapshots.clone();
            if models != list(previous, "models") {
                for snapshot in &mut snapshots {
                    snapshot["modelsPending"] = json!(true);
                }
            }
            snapshots
        });
    // A provider reports only folders its own sessions saw, so registry scans of other folders
    // stay.
    let workspace_snapshots = match next.get("workspaceSnapshots").and_then(Value::as_array) {
        None => previous_workspaces,
        Some(reported)
            if !flag(&next, "enabled")
                || auth_status(&next) == Some("unauthenticated")
                || (!flag(&next, "installed") && text(&next, "status") == Some("error")) =>
        {
            Some(reported.clone())
        }
        Some(reported) => {
            let mut merged = previous_workspaces.unwrap_or_default();
            merged.retain(|kept| {
                !reported
                    .iter()
                    .any(|snapshot| snapshot.get("cwd") == kept.get("cwd"))
            });
            merged.extend(reported.iter().cloned());
            let excess = merged
                .len()
                .saturating_sub(MAX_WORKSPACE_SNAPSHOTS_PER_PROVIDER);
            merged.drain(..excess);
            Some(merged)
        }
    };
    let status = match &saved_account {
        Some((_, status)) => status.as_str(),
        None => text(&next, "status"),
    };
    let models_retained = retains_ready_catalog(previous, &next, status, &models);
    let retains_metadata = should_retain_missing_open_code_metadata(&next);

    let mut merged = next;
    let Some(fields) = merged.as_object_mut() else {
        return merged;
    };
    if let Some((auth, status)) = saved_account {
        if status == "ready" {
            fields.shift_remove("message");
        }
        fields.insert("auth".to_owned(), auth);
        fields.insert("status".to_owned(), status);
    }
    fields.insert("models".to_owned(), Value::Array(models));
    if models_retained {
        fields.insert("modelsRetained".to_owned(), json!(true));
    }
    if let Some(snapshots) = workspace_snapshots {
        fields.insert("workspaceSnapshots".to_owned(), Value::Array(snapshots));
    }
    if !fields.contains_key("workspaceRescannedAt")
        && let Some(rescanned_at) = previous.get("workspaceRescannedAt")
    {
        fields.insert("workspaceRescannedAt".to_owned(), rescanned_at.clone());
    }
    if retains_metadata {
        for key in ["slashCommands", "skills"] {
            let is_empty = fields
                .get(key)
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty);
            if is_empty && let Some(kept) = previous.get(key) {
                fields.insert(key.to_owned(), kept.clone());
            }
        }
    }
    merged
}

/// `correlateSnapshotWithSource`; `source` is the instance that emitted the snapshot.
pub(super) fn correlate_snapshot_with_source(
    source: &ProviderInstance,
    snapshot: ServerProvider,
) -> Result<ServerProvider, Failure> {
    let instance_id = snapshot_instance_key(&snapshot);
    if instance_id != source.instance_id {
        return Err(format!(
            "Provider snapshot instance mismatch: source '{}' emitted '{instance_id}'.",
            source.instance_id
        ));
    }
    let driver = text(&snapshot, "driver").unwrap_or_default();
    if driver != source.driver_kind {
        return Err(format!(
            "Provider snapshot driver mismatch for instance '{}': source '{}' emitted '{driver}'.",
            source.instance_id, source.driver_kind
        ));
    }
    Ok(snapshot)
}

/// `snapshotInstanceKey`.
pub(super) fn snapshot_instance_key(provider: &Value) -> &str {
    text(provider, "instanceId").unwrap_or_default()
}

/// `===` on instances: a rebuilt instance has new closures.
pub(super) fn is_same_instance(a: &ProviderInstance, b: &ProviderInstance) -> bool {
    Arc::ptr_eq(&a.snapshot.get_snapshot, &b.snapshot.get_snapshot)
}

/// The `ModelManifest` service.
pub trait ModelManifestService: Send + Sync {
    /// Snapshot classification reads this, so it never waits on the network.
    fn current(&self) -> Arc<ModelManifestData>;
    fn refresh(&self) -> BoxFuture<'_, Arc<ModelManifestData>>;
    fn force_refresh(&self) -> BoxFuture<'_, Arc<ModelManifestData>>;
    /// For a user looking at the model list: tolerates far less staleness than `refresh`.
    fn refresh_on_demand(&self) -> BoxFuture<'_, Arc<ModelManifestData>>;
}

/// The ported `ModelManifest`. Nothing fetches manifests, so every read is `current`.
struct FixedManifest(Arc<ModelManifestData>);

impl ModelManifestService for FixedManifest {
    fn current(&self) -> Arc<ModelManifestData> {
        self.0.clone()
    }

    fn refresh(&self) -> BoxFuture<'_, Arc<ModelManifestData>> {
        ready(self.current()).boxed()
    }

    fn force_refresh(&self) -> BoxFuture<'_, Arc<ModelManifestData>> {
        ready(self.current()).boxed()
    }

    fn refresh_on_demand(&self) -> BoxFuture<'_, Arc<ModelManifestData>> {
        ready(self.current()).boxed()
    }
}

pub fn model_manifest_service(manifest: &ModelManifest<'_>) -> Arc<dyn ModelManifestService> {
    Arc::new(FixedManifest(Arc::new(manifest.current().clone())))
}

/// What the registry reads and writes through `FileSystem`.
pub trait ProviderStatusCacheFiles: Send + Sync {
    fn read(
        &self,
        file_path: String,
    ) -> BoxFuture<'_, Option<provider_status_cache::ServerProvider>>;
    fn write(
        &self,
        file_path: String,
        provider: provider_status_cache::ServerProvider,
    ) -> BoxFuture<'_, Result<(), String>>;
}

/// The status cache on disk.
pub struct LiveProviderStatusCacheFiles;

impl ProviderStatusCacheFiles for LiveProviderStatusCacheFiles {
    fn read(
        &self,
        file_path: String,
    ) -> BoxFuture<'_, Option<provider_status_cache::ServerProvider>> {
        async move {
            let exists: ExistsFn = Arc::new(|path: &str| {
                let path = path.to_owned();
                Box::pin(async move { tokio::fs::try_exists(path).await.unwrap_or(false) })
            });
            let read_file: ReadFileStringFn = Arc::new(|path: String| {
                Box::pin(async move {
                    let contents = tokio::fs::read_to_string(path).await;
                    contents.map_err(|error| error.to_string())
                })
            });
            read_provider_status_cache(&exists, &read_file, &file_path).await
        }
        .boxed()
    }

    fn write(
        &self,
        file_path: String,
        provider: provider_status_cache::ServerProvider,
    ) -> BoxFuture<'_, Result<(), String>> {
        async move {
            // It writes synchronously, so it must not run on the runtime's thread.
            let write = move || {
                futures::executor::block_on(write_provider_status_cache(&file_path, &provider))
            };
            let written = tokio::task::spawn_blocking(write).await;
            written.unwrap_or_else(|error| Err(error.to_string()))
        }
        .boxed()
    }
}

/// `HostProcess.Environment` with what `refreshHostPath` runs on it.
pub trait HostEnvironment: Send + Sync {
    /// `PATH ?? Path ?? path`.
    fn path(&self) -> Option<String>;
    /// `refreshWindowsPath` and then `refreshPathFromLoginShell`.
    fn refresh_path(&self) -> BoxFuture<'_, ()>;
}

/// The services and values `layer` takes from its context.
pub struct ProviderRegistryServices {
    pub instance_registry: Arc<dyn ProviderInstanceRegistry>,
    pub instance_registry_mutator: Arc<dyn ProviderInstanceRegistryMutator>,
    pub model_manifest: Arc<dyn ModelManifestService>,
    pub latest_versions: Arc<ProviderLatestVersions>,
    pub host_environment: Arc<dyn HostEnvironment>,
    /// `ServerConfig.providerStatusCacheDir`.
    pub provider_status_cache_dir: String,
    pub status_cache_files: Arc<dyn ProviderStatusCacheFiles>,
    /// `DateTime.now`, in Unix milliseconds.
    pub now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// One entry of `maintenanceActionStatesRef`.
struct MaintenanceActionState {
    update: Value,
    target_version: Option<String>,
}

/// One claim of `workspaceRefreshesRef`: the scan of `cwd` that may publish its result.
pub(super) struct WorkspaceClaim {
    pub(super) instance: ProviderInstance,
    pub(super) cwd: String,
    pub(super) token: Arc<watch::Sender<bool>>,
}

/// `RefreshAllCompletion`.
pub(super) type RefreshAllCompletion = Shared<BoxFuture<'static, Result<Arc<Vec<Value>>, Failure>>>;

/// What the closures of `layer` share.
pub(super) struct Registry {
    pub(super) services: ProviderRegistryServices,
    pub(super) awaiting_boot_instances: Vec<ProviderInstance>,
    providers: Mutex<Vec<Value>>,
    /// `changesPubSub`; `None` once the scope has closed.
    changes: Mutex<Option<Vec<mpsc::UnboundedSender<Arc<Vec<Value>>>>>>,
    maintenance_action_states: Mutex<HashMap<String, MaintenanceActionState>>,
    compatibility_refresh_running: AtomicBool,
    closed: watch::Sender<bool>,
    pub(super) workspace_refreshes: Mutex<Vec<WorkspaceClaim>>,
    pub(super) workspace_rescans: mpsc::UnboundedSender<(ProviderInstance, String)>,
    pub(super) live_subs: Mutex<Vec<ProviderInstance>>,
    pub(super) sync_semaphore: tokio::sync::Mutex<()>,
    pub(super) last_host_path: Mutex<Option<String>>,
    /// When the last `refreshHostPath` expires; held while one runs, so callers share it.
    pub(super) host_path_expires_at: tokio::sync::Mutex<Option<Instant>>,
    pub(super) refresh_all_in_flight: Mutex<Option<RefreshAllCompletion>>,
    /// What the last full pass could see; a later manifest fetch does not reach providers by
    /// itself.
    pub(super) probed_manifest_updated_at: Mutex<Option<String>>,
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn classify_compatibility(provider: Value, manifest: &ModelManifestData) -> Value {
    let bundled = BUNDLED_MODEL_MANIFEST.as_ref().ok();
    apply_provider_compatibility(
        provider,
        manifest.compatibility.as_deref(),
        bundled.and_then(|bundled| bundled.compatibility.as_deref()),
    )
}

fn decode_status(provider: &Value) -> Result<provider_status_cache::ServerProvider, String> {
    serde_json::from_value(provider.clone()).map_err(|error| error.to_string())
}

/// `orderProviderSnapshots`. A snapshot that does not decode goes after the others.
pub(crate) fn in_order(mut providers: Vec<Value>) -> Vec<Value> {
    let decoded: Vec<_> = providers
        .iter()
        .filter_map(|provider| decode_status(provider).ok())
        .collect();
    let ranks: HashMap<String, usize> = order_provider_snapshots(&decoded)
        .into_iter()
        .enumerate()
        .map(|(rank, provider)| (provider.instance_id, rank))
        .collect();
    providers.sort_by_key(|provider| {
        let rank = ranks.get(snapshot_instance_key(provider));
        rank.copied().unwrap_or(usize::MAX)
    });
    providers
}

/// The snapshots as the service hands them out.
pub(super) fn decode_providers(providers: &[Value]) -> Vec<DecodedServerProvider> {
    let decode = |provider: &Value| match serde_json::from_value(provider.clone()) {
        Ok(provider) => Some(provider),
        Err(error) => {
            tracing::error!(
                instance_id = snapshot_instance_key(provider),
                %error,
                "provider snapshot does not match the contract, leaving it out"
            );
            None
        }
    };
    providers.iter().filter_map(decode).collect()
}

/// `upsertProviders`' options.
#[derive(Clone, Copy)]
pub(super) struct UpsertOptions {
    pub(super) publish: bool,
    pub(super) persist: bool,
    pub(super) replace: bool,
    pub(super) replace_catalog: bool,
}

impl Default for UpsertOptions {
    fn default() -> Self {
        Self {
            publish: true,
            persist: true,
            replace: false,
            replace_catalog: false,
        }
    }
}

struct RunningFlag(Arc<Registry>);

impl Drop for RunningFlag {
    fn drop(&mut self) {
        let running = &self.0.compatibility_refresh_running;
        running.store(false, Ordering::SeqCst);
    }
}

pub(super) struct Boot {
    pub(super) registry: Arc<Registry>,
    /// Checks that completed before boot. The boot upsert seeds them, which persists them.
    pub(super) completed: Vec<Value>,
    pub(super) workspace_rescans: mpsc::UnboundedReceiver<(ProviderInstance, String)>,
}

/// The snapshot boot shows for one instance: its cached status, or its placeholder.
async fn boot_provider(
    services: &ProviderRegistryServices,
    instance: &ProviderInstance,
    fallback: &Value,
    placeholder: Option<Value>,
) -> Option<Value> {
    let instance_id = instance.instance_id.as_str();
    let file_path =
        resolve_provider_status_cache_path(&services.provider_status_cache_dir, instance_id);
    let files = &services.status_cache_files;
    let Some(cached) = files.read(file_path.clone()).await else {
        return placeholder;
    };
    let hydrated = decode_status(fallback).and_then(|fallback| {
        if is_cached_provider_correlated(&cached, &fallback) {
            let hydrated = serde_json::to_value(hydrate_cached_provider(cached, fallback));
            return hydrated.map(Some).map_err(|error| error.to_string());
        }
        tracing::warn!(
            path = file_path,
            instance_id,
            cached_instance_id = cached.instance_id,
            driver = instance.driver_kind,
            cached_driver = cached.driver,
            "provider status cache identity mismatch, ignoring"
        );
        Ok(None)
    });
    match hydrated {
        Ok(hydrated) => hydrated.or(placeholder),
        Err(error) => {
            tracing::warn!(instance_id, error, "provider snapshot cannot be hydrated");
            placeholder
        }
    }
}

/// The start of `layer`: reads every boot instance's snapshot and cached status.
pub(super) async fn boot(services: ProviderRegistryServices) -> Result<Boot, Failure> {
    let boot_instances = services.instance_registry.list_instances();
    let fallback_providers = super::load_providers(
        &boot_instances,
        |instance| (instance.snapshot.get_snapshot)(),
        correlate_snapshot_with_source,
    )
    .await
    .into_iter()
    .collect::<Result<Vec<Value>, Failure>>()?;
    // Read after the snapshots: a snapshot read as awaiting is the pre-check placeholder.
    let mut awaiting = Vec::new();
    for instance in &boot_instances {
        awaiting.push(is_awaiting_first_check(instance).await);
    }
    let mut reads = Vec::new();
    for ((instance, fallback), awaiting) in boot_instances
        .iter()
        .zip(&fallback_providers)
        .zip(&awaiting)
    {
        // A completed check is seeded by the boot upsert instead, which persists it.
        let placeholder = awaiting.then(|| fallback.clone());
        reads.push(boot_provider(&services, instance, fallback, placeholder));
    }
    let boot_providers = in_order(join_all(reads).await.into_iter().flatten().collect());

    let mut completed = Vec::new();
    let mut awaiting_boot_instances = Vec::new();
    for ((instance, provider), awaiting) in boot_instances
        .into_iter()
        .zip(fallback_providers)
        .zip(awaiting)
    {
        if awaiting {
            awaiting_boot_instances.push(instance);
        } else {
            completed.push(provider);
        }
    }
    let initial_manifest = services.model_manifest.current();
    let providers = boot_providers
        .into_iter()
        .map(|provider| classify_compatibility(provider, &initial_manifest))
        .collect();
    let (workspace_rescans, received_rescans) = mpsc::unbounded_channel();
    let registry = Registry {
        providers: Mutex::new(providers),
        changes: Mutex::new(Some(Vec::new())),
        maintenance_action_states: Mutex::default(),
        compatibility_refresh_running: AtomicBool::new(false),
        closed: watch::Sender::new(false),
        workspace_refreshes: Mutex::default(),
        workspace_rescans,
        live_subs: Mutex::default(),
        sync_semaphore: tokio::sync::Mutex::default(),
        last_host_path: Mutex::new(services.host_environment.path()),
        host_path_expires_at: tokio::sync::Mutex::default(),
        refresh_all_in_flight: Mutex::default(),
        probed_manifest_updated_at: Mutex::new(initial_manifest.updated_at.clone()),
        awaiting_boot_instances,
        services,
    };
    Ok(Boot {
        registry: Arc::new(registry),
        completed,
        workspace_rescans: received_rescans,
    })
}

pub(super) async fn is_awaiting_first_check(instance: &ProviderInstance) -> bool {
    match &instance.snapshot.is_awaiting_first_check {
        Some(is_awaiting_first_check) => is_awaiting_first_check().await,
        None => false,
    }
}

impl Registry {
    /// Ends every fiber and stream of the registry, as closing the layer's scope does.
    pub(super) fn close(&self) {
        self.closed.send_replace(true);
        lock(&self.changes).take();
    }

    /// `Effect.forkIn(serviceScope)`.
    pub(super) fn fork_in_scope(&self, fiber: impl Future<Output = ()> + Send + 'static) {
        let mut closed = self.closed.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = closed.wait_for(|closed| *closed) => {}
                () = fiber => {}
            }
        });
    }

    /// `Ref.get(providersRef)`.
    pub(super) fn providers(&self) -> Vec<Value> {
        lock(&self.providers).clone()
    }

    pub(super) fn find_provider(&self, instance_id: &str) -> Option<Value> {
        lock(&self.providers)
            .iter()
            .find(|provider| snapshot_instance_key(provider) == instance_id)
            .cloned()
    }

    /// `PubSub.publish(changesPubSub, …)`. Callers hold the providers, so arrays arrive in order.
    fn publish(&self, providers: &[Value]) {
        if let Some(subscribers) = lock(&self.changes).as_mut() {
            let providers = Arc::new(providers.to_vec());
            subscribers.retain(|subscriber| subscriber.send(providers.clone()).is_ok());
        }
    }

    pub(super) fn subscribe(&self) -> mpsc::UnboundedReceiver<Arc<Vec<Value>>> {
        let (subscriber, changes) = mpsc::unbounded_channel();
        if let Some(subscribers) = lock(&self.changes).as_mut() {
            subscribers.push(subscriber);
        }
        changes
    }

    /// `updateProviders`: changes the providers at once and publishes a difference.
    pub(super) fn update_providers(&self, update: impl FnOnce(Vec<Value>) -> Vec<Value>) {
        let mut providers = lock(&self.providers);
        let next = update(providers.clone());
        if *providers != next {
            *providers = next;
            self.publish(&providers);
        }
    }

    /// `persistProvider`.
    async fn persist_provider(&self, mut provider: Value) {
        let file_path = resolve_provider_status_cache_path(
            &self.services.provider_status_cache_dir,
            snapshot_instance_key(&provider),
        );
        if let Some(fields) = provider.as_object_mut() {
            fields.shift_remove("workspaceSnapshots");
            fields.shift_remove("workspaceRescannedAt");
        }
        let written = match decode_status(&provider) {
            Ok(provider) => {
                let files = &self.services.status_cache_files;
                files.write(file_path.clone(), provider).await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            tracing::error!(
                path = file_path,
                error,
                "failed to write provider status cache"
            );
        }
    }

    /// `applyProviderUpdateState`.
    fn apply_provider_update_state(&self, mut provider: Value) -> Value {
        let update = lock(&self.maintenance_action_states)
            .get(snapshot_instance_key(&provider))
            .map(|action| action.update.clone());
        if let Some(fields) = provider.as_object_mut() {
            match update {
                Some(update) => {
                    fields.insert("updateState".to_owned(), update);
                }
                None => {
                    fields.shift_remove("updateState");
                }
            }
        }
        provider
    }

    /// `upsertProviders`.
    pub(super) async fn upsert_providers(
        &self,
        next_providers: Vec<Value>,
        options: UpsertOptions,
    ) -> Vec<Value> {
        let manifest = self.services.model_manifest.current();
        let updated_keys: Vec<String> = next_providers
            .iter()
            .map(|provider| snapshot_instance_key(provider).to_owned())
            .collect();
        let next_providers: Vec<Value> = next_providers
            .into_iter()
            .map(|provider| self.apply_provider_update_state(provider))
            .collect();
        let (changed, providers) = {
            let mut current = lock(&self.providers);
            let mut merged = current.clone();
            for provider in next_providers {
                let key = snapshot_instance_key(&provider);
                let slot = merged
                    .iter_mut()
                    .find(|candidate| snapshot_instance_key(candidate) == key);
                match slot {
                    Some(slot) if options.replace => *slot = provider,
                    Some(slot) => {
                        *slot =
                            merge_provider_snapshot(Some(slot), provider, options.replace_catalog);
                    }
                    None => merged.push(provider),
                }
            }
            let classified = merged
                .into_iter()
                .map(|provider| classify_compatibility(provider, &manifest))
                .collect();
            let providers = in_order(classified);
            let changed = *current != providers;
            current.clone_from(&providers);
            (changed, providers)
        };
        if changed {
            if options.persist {
                let writes: Vec<_> = providers
                    .iter()
                    .filter(|provider| {
                        let key = snapshot_instance_key(provider);
                        updated_keys.iter().any(|updated| updated == key)
                    })
                    .map(|provider| self.persist_provider(provider.clone()))
                    .collect();
                join_all(writes).await;
            }
            if options.publish {
                // A newer upsert may have committed and published during the cache write; never
                // republish an older array.
                let current = lock(&self.providers);
                self.publish(&current);
            }
        }
        providers
    }

    /// `refreshCompatibility`: reclassify the current model after fetch; republishing the old
    /// probe could overwrite newer health results.
    pub(super) fn refresh_compatibility(self: &Arc<Self>) {
        let running = &self.compatibility_refresh_running;
        if running.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = RunningFlag(self.clone());
        self.fork_in_scope(async move {
            let registry = &running.0;
            registry.services.model_manifest.refresh().await;
            let options = UpsertOptions {
                persist: false,
                ..UpsertOptions::default()
            };
            registry.upsert_providers(Vec::new(), options).await;
        });
    }

    /// `syncProvider`.
    pub(super) async fn sync_provider(
        self: &Arc<Self>,
        provider: Value,
        replace_catalog: bool,
    ) -> Vec<Value> {
        // Latest-version status cannot resolve a failed recommended-version install.
        let advisory = provider.pointer("/versionAdvisory/status");
        if advisory.and_then(Value::as_str) == Some("current") {
            let mut states = lock(&self.maintenance_action_states);
            let key = snapshot_instance_key(&provider);
            let is_resolved = states.get(key).is_some_and(|action| {
                action.target_version.is_none()
                    && matches!(text(&action.update, "status"), Some("unchanged" | "failed"))
            });
            if is_resolved {
                states.remove(key);
            }
        }
        let options = UpsertOptions {
            replace_catalog,
            ..UpsertOptions::default()
        };
        let providers = self.upsert_providers(vec![provider], options).await;
        self.refresh_compatibility();
        providers
    }

    /// `setProviderMaintenanceActionState`.
    pub(super) async fn set_provider_maintenance_action_state(
        &self,
        input: SetMaintenanceActionStateInput,
    ) -> Vec<Value> {
        let update = match input.state.map(serde_json::to_value).transpose() {
            Ok(state) => state.filter(|state| text(state, "status") != Some("idle")),
            Err(error) => {
                tracing::error!(%error, "provider update state cannot be encoded");
                return self.providers();
            }
        };
        {
            let mut states = lock(&self.maintenance_action_states);
            match update {
                None => {
                    states.remove(&input.instance_id);
                }
                Some(update) => {
                    let target_version = input.target_version;
                    let action = MaintenanceActionState {
                        update,
                        target_version,
                    };
                    states.insert(input.instance_id.clone(), action);
                }
            }
        }
        let Some(provider) = self.find_provider(&input.instance_id) else {
            return self.providers();
        };
        let options = UpsertOptions {
            persist: false,
            ..UpsertOptions::default()
        };
        self.upsert_providers(vec![provider], options).await
    }

    /// Drops the update states of instances that no longer exist.
    pub(super) fn retain_maintenance_action_states(&self, is_known: impl Fn(&str) -> bool) {
        lock(&self.maintenance_action_states).retain(|instance_id, _| is_known(instance_id));
    }

    /// Drops the providers of instances that no longer exist.
    pub(super) fn retain_providers(&self, is_known: impl Fn(&str) -> bool) {
        self.update_providers(|mut providers| {
            providers.retain(|provider| is_known(snapshot_instance_key(provider)));
            in_order(providers)
        });
    }

    /// `isCurrentInstance`.
    pub(super) fn is_current_instance(&self, instance: &ProviderInstance) -> bool {
        let registry = &self.services.instance_registry;
        registry
            .get_instance(&instance.instance_id)
            .is_some_and(|current| is_same_instance(&current, instance))
    }

    /// `refreshOneSource`.
    pub(super) async fn refresh_one_source(
        self: &Arc<Self>,
        instance: ProviderInstance,
        replace_catalog: bool,
    ) -> Result<Vec<Value>, Failure> {
        // Enrichment can publish a newer snapshot before refresh returns its pre-enrichment probe.
        (instance.snapshot.refresh)().await;
        let next_provider = (instance.snapshot.get_snapshot)().await;
        // Settings can replace or remove the instance mid-probe; its late result or failure is
        // stale.
        if !self.is_current_instance(&instance) {
            return Ok(self.providers());
        }
        let provider = correlate_snapshot_with_source(&instance, next_provider)?;
        Ok(self.sync_provider(provider, replace_catalog).await)
    }
}

#[cfg(test)]
#[path = "merge_snapshot_tests.rs"]
mod merge_snapshot_tests;
