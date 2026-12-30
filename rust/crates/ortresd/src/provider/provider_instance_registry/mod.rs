#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderInstanceRegistry.ts` lines 1–439: the shared types,
//! presentation, secret reads and `buildEntry`. The reconcile loop that uses them is part 2.
//!
//! Instance configurations and snapshots stay JSON, as in `ProviderInstanceConfigMap` and
//! `build_unavailable_provider_snapshot`.

pub mod make_reconcile;

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::BoxStream;
use indexmap::IndexMap;
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};
use tokio::sync::broadcast;

use super::errors::ProviderDriverError;
use super::unavailable_provider_snapshot::{
    UnavailableProviderSnapshotInput, build_unavailable_provider_snapshot,
};
use crate::settings_secret_value::{
    SecretReference, SecretReferenceField, SettingsSecretReference, is_secret_reference,
    secret_references_in_settings, with_settings_secrets,
};

/// `ProviderInstanceConfig` as JSON.
pub type ProviderInstanceConfig = Value;

/// `ServerProvider` as JSON.
pub type ServerProvider = Value;

pub type SnapshotEffect = Arc<dyn Fn() -> BoxFuture<'static, ServerProvider> + Send + Sync>;
pub type SnapshotStream = Arc<dyn Fn() -> BoxStream<'static, ServerProvider> + Send + Sync>;
pub type SnapshotForCwd = Arc<
    dyn Fn(&str) -> BoxFuture<'static, Result<ServerProvider, ProviderDriverError>> + Send + Sync,
>;
pub type PresentationField = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type IsAwaitingFirstCheck = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;
/// Cached; `true` resolves fresh.
pub type ResolveMaintenance =
    Arc<dyn Fn(bool) -> BoxFuture<'static, ProviderMaintenanceCapabilities> + Send + Sync>;
pub type WorkspaceRescans = Arc<dyn Fn() -> BoxStream<'static, String> + Send + Sync>;
pub type InvalidateCaches = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;
pub type DriverEffect =
    Arc<dyn Fn() -> BoxFuture<'static, Result<(), ProviderDriverError>> + Send + Sync>;

/// The members of `ManagedServerProvider` the registries read.
#[derive(Clone)]
pub struct ManagedServerProvider {
    pub get_snapshot: SnapshotEffect,
    pub refresh: SnapshotEffect,
    pub stream_changes: SnapshotStream,
    /// True while `get_snapshot` still returns the placeholder from before the first completed
    /// check.
    pub is_awaiting_first_check: Option<IsAwaitingFirstCheck>,
    pub resolve_maintenance: ResolveMaintenance,
}

/// `ProviderInstance`: what the registry reads or wraps, and the driver's other members, which it
/// hands on untouched.
#[derive(Clone)]
pub struct ProviderInstance {
    pub instance_id: String,
    pub driver_kind: String,
    pub enabled: bool,
    pub display_name: PresentationField,
    pub accent_color: PresentationField,
    pub snapshot: ManagedServerProvider,
    pub snapshot_for_cwd: Option<SnapshotForCwd>,
    /// Cwds whose workspace skills or models may have changed. The stream must end when the
    /// instance is torn down.
    pub workspace_rescans: Option<WorkspaceRescans>,
    pub refresh_models: Option<DriverEffect>,
    pub invalidate_caches: Option<InvalidateCaches>,
    /// Moves a long-lived service onto a newly updated binary before its version is read back.
    pub after_update: Option<DriverEffect>,
    pub driver_members: Arc<dyn Any + Send + Sync>,
}

/// The `ProviderInstanceRegistry` service.
pub trait ProviderInstanceRegistry: Send + Sync {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance>;
    fn list_instances(&self) -> Vec<ProviderInstance>;
    /// The instances with their `launch`: what each was made from, under the labels it has now.
    /// None in a registry that makes no instances.
    fn list_launched(&self) -> Vec<(ProviderInstance, ProviderDriverCreateInput)> {
        Vec::new()
    }
    fn list_unavailable(&self) -> Vec<ServerProvider>;
    /// `stream_changes` subscribes on consumption; use `subscribe_changes` before spawning to avoid
    /// missing the next publish.
    fn stream_changes(&self) -> BoxStream<'static, ()>;
    fn subscribe_changes(&self) -> broadcast::Receiver<()>;
}

/// `SettingsSecretSlot & { value }`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SettingsSecretSlotValue {
    pub(crate) field: String,
    pub(crate) key: Option<String>,
    pub(crate) value: String,
}

/// `InstanceSecrets`. It holds secret values, so it has no `Debug`.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct InstanceSecrets {
    /// `ResolvedProviderInstanceEnvironment`: every `value` is a string.
    pub(crate) environment: Vec<Value>,
    pub(crate) config: Vec<SettingsSecretSlotValue>,
}

pub(crate) type SetPresentation = Arc<dyn Fn(ProviderInstanceConfig) + Send + Sync>;

type Finalizer = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[derive(Default)]
struct ScopeState {
    closed: bool,
    next_id: u64,
    finalizers: BTreeMap<u64, Finalizer>,
    /// The scope this one was forked from, and its finalizer there.
    parent: Option<(Weak<Mutex<ScopeState>>, u64)>,
}

/// `Scope.Closeable`: what a driver acquired for one instance, released in reverse order.
#[derive(Clone, Default)]
pub struct Scope(Arc<Mutex<ScopeState>>);

impl Scope {
    /// Runs `finalizer` when the scope closes, or now if it already has.
    pub async fn add_finalizer<Finalizing>(
        &self,
        finalizer: impl FnOnce() -> Finalizing + Send + 'static,
    ) where
        Finalizing: Future<Output = ()> + Send + 'static,
    {
        let finalizer: Finalizer = Box::new(move || finalizer().boxed());
        if let Err(finalizer) = self.register(finalizer) {
            finalizer().await;
        }
    }

    fn register(&self, finalizer: Finalizer) -> Result<u64, Finalizer> {
        let mut state = lock(&self.0);
        if state.closed {
            return Err(finalizer);
        }
        let id = state.next_id;
        state.next_id += 1;
        state.finalizers.insert(id, finalizer);
        Ok(id)
    }

    /// `Scope.fork`: a scope that also closes with this one, and leaves it once closed.
    pub(crate) fn fork(&self) -> Self {
        let child = Self::default();
        let closing = child.clone();
        let registered = self.register(Box::new(move || {
            async move { closing.close().await }.boxed()
        }));
        let mut state = lock(&child.0);
        match registered {
            Ok(id) => state.parent = Some((Arc::downgrade(&self.0), id)),
            Err(_) => state.closed = true,
        }
        drop(state);
        child
    }

    /// `Scope.close`.
    pub(crate) async fn close(&self) {
        let (finalizers, parent) = {
            let mut state = lock(&self.0);
            state.closed = true;
            (std::mem::take(&mut state.finalizers), state.parent.take())
        };
        if let Some((parent, id)) = parent
            && let Some(parent) = parent.upgrade()
        {
            let detached = lock(&parent).finalizers.remove(&id);
            drop(detached);
        }
        for finalizer in finalizers.into_values().rev() {
            finalizer().await;
        }
    }
}

/// `LiveEntry`.
#[derive(Clone)]
pub(crate) struct LiveEntry {
    pub(crate) instance: ProviderInstance,
    pub(crate) scope: Scope,
    pub(crate) entry: ProviderInstanceConfig,
    /// As the driver got it, so with the labels of that time.
    pub(crate) launch: Arc<ProviderDriverCreateInput>,
    pub(crate) secrets: InstanceSecrets,
    pub(crate) set_presentation: SetPresentation,
}

/// `RegistryState`, by instance id.
pub(crate) struct RegistryState {
    pub(crate) entries: Mutex<IndexMap<String, LiveEntry>>,
    pub(crate) unavailable: Mutex<IndexMap<String, ServerProvider>>,
    /// Configs parked on an unreadable secret. A settings save that leaves one alone does not read
    /// its vault again, so a locked vault is not prompted for on every unrelated save.
    pub(crate) secrets_unreadable: Mutex<IndexMap<String, ProviderInstanceConfig>>,
    /// `None` once the registry's scope has closed.
    pub(crate) changes: Mutex<Option<broadcast::Sender<()>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn entry_equal(a: &ProviderInstanceConfig, b: &ProviderInstanceConfig) -> bool {
    a == b
}

type Stamp = Arc<dyn Fn(ServerProvider) -> ServerProvider + Send + Sync>;

fn map_effect(effect: SnapshotEffect, stamp: Stamp) -> SnapshotEffect {
    Arc::new(move || {
        let stamp = stamp.clone();
        effect().map(move |snapshot| stamp(snapshot)).boxed()
    })
}

fn map_snapshot(snapshot: ManagedServerProvider, stamp: &Stamp) -> ManagedServerProvider {
    let stream_changes = snapshot.stream_changes;
    let stream_stamp = stamp.clone();
    ManagedServerProvider {
        get_snapshot: map_effect(snapshot.get_snapshot, stamp.clone()),
        refresh: map_effect(snapshot.refresh, stamp.clone()),
        stream_changes: Arc::new(move || {
            let stamp = stream_stamp.clone();
            stream_changes()
                .map(move |snapshot| stamp(snapshot))
                .boxed()
        }),
        is_awaiting_first_check: snapshot.is_awaiting_first_check,
        resolve_maintenance: snapshot.resolve_maintenance,
    }
}

/// The envelope owns these marks, so they are stamped here once instead of in every driver.
pub(crate) fn with_declared_inference(
    instance: ProviderInstance,
    entry: &ProviderInstanceConfig,
) -> ProviderInstance {
    let marks: Vec<(&'static str, Value)> = ["inference", "inferenceServerId"]
        .into_iter()
        .filter_map(|key| Some((key, entry.get(key)?.clone())))
        .collect();
    if marks.is_empty() {
        return instance;
    }
    let stamp: Stamp = Arc::new(move |mut snapshot| {
        if let Some(fields) = snapshot.as_object_mut() {
            for (key, value) in &marks {
                fields.insert((*key).to_owned(), value.clone());
            }
        }
        snapshot
    });
    ProviderInstance {
        snapshot: map_snapshot(instance.snapshot, &stamp),
        ..instance
    }
}

const PRESENTATION_KEYS: [&str; 2] = ["displayName", "accentColor"];

fn without_presentation(entry: &ProviderInstanceConfig) -> Vec<(&String, &Value)> {
    let mut runtime: Vec<_> = entry
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !PRESENTATION_KEYS.contains(&key.as_str()))
        .collect();
    runtime.sort_by_key(|(key, _)| *key);
    runtime
}

/// Display name and accent colour are only labels; changing them must not stop the instance's
/// sessions.
pub(crate) fn runtime_equal(a: &ProviderInstanceConfig, b: &ProviderInstanceConfig) -> bool {
    without_presentation(a) == without_presentation(b)
}

/// Drivers stamp the presentation they were created with into every snapshot, so a renamed
/// instance kept live restamps what it reports.
pub(crate) fn with_live_presentation(
    instance: ProviderInstance,
    created: &ProviderInstanceConfig,
) -> (ProviderInstance, SetPresentation) {
    let current = Arc::new(Mutex::new(created.clone()));
    let restamp: Stamp = {
        let current = current.clone();
        let created = created.clone();
        Arc::new(move |mut snapshot| {
            let current = lock(&current);
            if let Some(next) = snapshot.as_object_mut() {
                for key in PRESENTATION_KEYS {
                    let value = current.get(key);
                    if value == created.get(key) {
                        continue;
                    }
                    match value.filter(|value| value.as_str() != Some("")) {
                        Some(value) => {
                            next.insert(key.to_owned(), value.clone());
                        }
                        None => {
                            next.shift_remove(key);
                        }
                    }
                }
            }
            snapshot
        })
    };
    let field = |key: &'static str| -> PresentationField {
        let current = current.clone();
        Arc::new(move || Some(lock(&current).get(key)?.as_str()?.to_owned()))
    };
    let snapshot_for_cwd = instance.snapshot_for_cwd.map(|read| -> SnapshotForCwd {
        let restamp = restamp.clone();
        Arc::new(move |cwd: &str| {
            let restamp = restamp.clone();
            read(cwd)
                .map(move |snapshot| snapshot.map(|snapshot| restamp(snapshot)))
                .boxed()
        })
    });
    let wrapped = ProviderInstance {
        display_name: field("displayName"),
        accent_color: field("accentColor"),
        snapshot: map_snapshot(instance.snapshot, &restamp),
        snapshot_for_cwd,
        ..instance
    };
    let set_presentation = Arc::new(move |entry| *lock(&current) = entry);
    (wrapped, set_presentation)
}

/// `ProviderDriverCreateInput`. It holds secret values, so it has no `Debug`.
#[derive(Clone, PartialEq)]
pub struct ProviderDriverCreateInput {
    pub instance_id: String,
    pub display_name: Option<String>,
    pub accent_color: Option<String>,
    pub environment: Vec<Value>,
    pub enabled: bool,
    pub inference_server_id: Option<String>,
    pub config: Value,
}

/// The members of `AnyProviderDriver` the registry calls.
pub trait AnyProviderDriver: Send + Sync {
    fn driver_kind(&self) -> &str;
    /// The fields of `configSchema` typed `SettingsSecretValue`.
    fn secret_reference_fields(&self) -> &[SecretReferenceField];
    /// Decodes with `configSchema`, or says why it cannot.
    fn decode_config(&self, config: &Value) -> Result<Value, String>;
    fn default_config(&self) -> Value;
    /// `scope` holds what the instance acquires; it is closed when this fails.
    fn create(
        &self,
        input: ProviderDriverCreateInput,
        scope: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>>;
}

fn text_field(entry: &ProviderInstanceConfig, key: &str) -> Option<String> {
    entry.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn driver_kind(entry: &ProviderInstanceConfig) -> &str {
    entry
        .get("driver")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn environment_of(entry: &ProviderInstanceConfig) -> &[Value] {
    entry
        .get("environment")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The reference a variable holds in place of a value: decoded settings keep it in `value`, stored
/// ones in `secret`.
fn variable_reference(variable: &Value) -> Option<SecretReference> {
    variable
        .get("secret")
        .or_else(|| variable.get("value"))
        .and_then(is_secret_reference)
}

pub(crate) fn secret_references_in(environment: &[Value]) -> Vec<SecretReference> {
    environment.iter().filter_map(variable_reference).collect()
}

pub(crate) fn config_secret_references<D: AnyProviderDriver + ?Sized>(
    driver: Option<&D>,
    entry: &ProviderInstanceConfig,
) -> Vec<SettingsSecretReference> {
    match (driver, entry.get("config")) {
        (Some(driver), Some(config)) => {
            secret_references_in_settings(driver.secret_reference_fields(), config)
        }
        _ => Vec::new(),
    }
}

pub(crate) fn secret_references_of<D: AnyProviderDriver + ?Sized>(
    drivers_by_id: &HashMap<String, Arc<D>>,
    entry: &ProviderInstanceConfig,
) -> Vec<SecretReference> {
    let driver = drivers_by_id.get(driver_kind(entry)).map(Arc::as_ref);
    let mut references = secret_references_in(environment_of(entry));
    references.extend(
        config_secret_references(driver, entry)
            .into_iter()
            .map(|slot| slot.reference),
    );
    references
}

pub(crate) fn without_secret_references(environment: &[Value]) -> Vec<Value> {
    environment
        .iter()
        .filter(|variable| variable_reference(variable).is_none())
        .cloned()
        .collect()
}

/// `CheckedSecret`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CheckedSecret {
    pub(crate) reference: SecretReference,
    pub(crate) value: String,
}

pub(crate) fn same_reference(a: &SecretReference, b: &SecretReference) -> bool {
    a.provider == b.provider && a.reference == b.reference
}

/// `checked` supplies its reference's value instead of the resolver, which a concurrent refresh may
/// have re-read since the check. `read` is `SecretResolver.read`. Returns the secrets and the names
/// of the variables and fields that could not be read.
pub(crate) async fn read_instance_secrets<D, Read, Reading>(
    driver: Option<&D>,
    entry: &ProviderInstanceConfig,
    checked: Option<&CheckedSecret>,
    read: Read,
) -> (InstanceSecrets, Vec<String>)
where
    D: AnyProviderDriver + ?Sized,
    Read: FnOnce(Vec<SecretReference>) -> Reading,
    Reading: Future<Output = Vec<Option<String>>>,
{
    let variables = environment_of(entry);
    let config_fields = config_secret_references(driver, entry);
    let mut references = secret_references_in(variables);
    references.extend(config_fields.iter().map(|slot| slot.reference.clone()));
    let checked_value = |reference: &SecretReference| {
        checked
            .filter(|checked| same_reference(reference, &checked.reference))
            .map(|checked| checked.value.clone())
    };
    let to_read: Vec<SecretReference> = references
        .iter()
        .filter(|reference| checked_value(reference).is_none())
        .cloned()
        .collect();
    let mut read_values = if to_read.is_empty() {
        Vec::new()
    } else {
        read(to_read).await
    }
    .into_iter();
    let mut values = references.iter().map(|reference| {
        checked_value(reference)
            .or_else(|| read_values.next().flatten())
            // An empty secret reads as unreadable, so a driver cannot fall back to an inherited
            // credential.
            .filter(|secret| !js_trim(secret).is_empty())
    });

    let mut unreadable = Vec::new();
    let mut environment = Vec::new();
    for variable in variables {
        if variable_reference(variable).is_none() {
            environment.push(variable.clone());
            continue;
        }
        match values.next().flatten() {
            Some(secret) => environment.push(resolved_variable(variable, secret)),
            None => unreadable.push(
                variable
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            ),
        }
    }
    let mut config = Vec::new();
    for SettingsSecretReference { field, key, .. } in config_fields {
        match values.next().flatten() {
            Some(value) => config.push(SettingsSecretSlotValue { field, key, value }),
            None => unreadable.push(field),
        }
    }
    (
        InstanceSecrets {
            environment,
            config,
        },
        unreadable,
    )
}

fn resolved_variable(variable: &Value, secret: String) -> Value {
    let mut resolved: Map<String, Value> = variable.as_object().cloned().unwrap_or_default();
    resolved.shift_remove("secret");
    resolved.insert("value".to_owned(), Value::String(secret));
    resolved.insert("sensitive".to_owned(), Value::Bool(true));
    Value::Object(resolved)
}

/// Replaces only the checked reference's value in the secrets a live instance already holds, so
/// another reference whose read failed earlier is not read again and does not park the instance.
pub(crate) fn carry_checked_secret<D: AnyProviderDriver + ?Sized>(
    driver: Option<&D>,
    entry: &ProviderInstanceConfig,
    mut current: InstanceSecrets,
    checked: &CheckedSecret,
) -> InstanceSecrets {
    let matches = |reference: &SecretReference| same_reference(reference, &checked.reference);
    // A live instance resolved every variable in order, so slots line up with the entry's variables
    // by position; names may repeat.
    for (variable, source) in current.environment.iter_mut().zip(environment_of(entry)) {
        if variable_reference(source).is_some_and(|reference| matches(&reference)) {
            variable["value"] = Value::String(checked.value.clone());
        }
    }
    for replaced in config_secret_references(driver, entry) {
        if !matches(&replaced.reference) {
            continue;
        }
        for slot in &mut current.config {
            if slot.field == replaced.field && slot.key == replaced.key {
                slot.value.clone_from(&checked.value);
            }
        }
    }
    current
}

/// `providerInstanceConfigEnabledFlag` from `packages/contracts/src/settings.ts`.
pub(crate) fn provider_instance_config_enabled_flag(config: Option<&Value>) -> Option<bool> {
    config?.get("enabled")?.as_bool()
}

/// Conflicting saved flags must preserve any explicit disable.
fn resolve_entry_enabled(entry: &ProviderInstanceConfig, typed_config: &Value) -> bool {
    let entry_enabled = entry.get("enabled").and_then(Value::as_bool);
    let raw_config_enabled = provider_instance_config_enabled_flag(entry.get("config"));
    if entry_enabled == Some(false) || raw_config_enabled == Some(false) {
        return false;
    }
    entry_enabled
        .or_else(|| provider_instance_config_enabled_flag(Some(typed_config)))
        .unwrap_or(true)
}

fn decode_entry_config<D: AnyProviderDriver + ?Sized>(
    driver: &D,
    entry: &ProviderInstanceConfig,
) -> Result<Value, String> {
    match entry.get("config").filter(|config| !config.is_null()) {
        Some(config) => driver.decode_config(config),
        None => driver.decode_config(&driver.default_config()),
    }
}

/// `BlockedReason`: why policy blocks a driver kind.
pub type BlockedReason = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The enabled state `build_entry` decodes, so a disabled instance never reads its secrets.
pub(crate) fn is_entry_enabled<D: AnyProviderDriver + ?Sized>(
    drivers_by_id: &HashMap<String, Arc<D>>,
    entry: &ProviderInstanceConfig,
) -> bool {
    drivers_by_id.get(driver_kind(entry)).is_some_and(|driver| {
        decode_entry_config(driver.as_ref(), entry)
            .is_ok_and(|config| resolve_entry_enabled(entry, &config))
    })
}

/// `buildEntry`'s input. Rust has no branded id, so `instance_id` is also `rawInstanceId`.
pub(crate) struct BuildEntryInput<'a, D: ?Sized> {
    pub(crate) drivers_by_id: &'a HashMap<String, Arc<D>>,
    pub(crate) blocked_reason: &'a BlockedReason,
    pub(crate) parent_scope: &'a Scope,
    pub(crate) instance_id: &'a str,
    pub(crate) entry: &'a ProviderInstanceConfig,
    pub(crate) defer_secrets: bool,
    pub(crate) carried_secrets: Option<InstanceSecrets>,
}

pub(crate) enum BuiltEntry {
    Live(Box<LiveEntry>),
    Unavailable {
        snapshot: ServerProvider,
        secrets_unreadable: bool,
    },
}

/// `buildEntry`. `read` is `SecretResolver.read`.
pub(crate) async fn build_entry<D, Read, Reading>(
    input: BuildEntryInput<'_, D>,
    read: Read,
) -> BuiltEntry
where
    D: AnyProviderDriver + ?Sized,
    Read: FnOnce(Vec<SecretReference>) -> Reading,
    Reading: Future<Output = Vec<Option<String>>>,
{
    let BuildEntryInput {
        drivers_by_id,
        blocked_reason,
        parent_scope,
        instance_id,
        entry,
        defer_secrets,
        carried_secrets,
    } = input;
    let kind = driver_kind(entry);
    let display_name = text_field(entry, "displayName");
    let accent_color = text_field(entry, "accentColor");
    let unavailable = |reason: String| BuiltEntry::Unavailable {
        snapshot: build_unavailable_provider_snapshot(&UnavailableProviderSnapshotInput {
            driver_kind: kind.to_owned(),
            instance_id: instance_id.to_owned(),
            display_name: display_name.clone(),
            accent_color: accent_color.clone(),
            reason,
            checked_at: None,
        }),
        secrets_unreadable: false,
    };

    if let Some(blocked) = blocked_reason(kind) {
        return unavailable(blocked);
    }
    let Some(driver) = drivers_by_id.get(kind).map(Arc::as_ref) else {
        return unavailable(format!("Driver '{kind}' is not registered in this build."));
    };
    let typed_config = match decode_entry_config(driver, entry) {
        Ok(config) => config,
        Err(detail) => {
            tracing::error!(
                instance_id,
                driver = kind,
                detail,
                "Failed to decode provider instance config"
            );
            return unavailable(format!(
                "Invalid config for instance '{instance_id}': {detail}"
            ));
        }
    };
    let enabled = resolve_entry_enabled(entry, &typed_config);
    if defer_secrets && enabled && !secret_references_of(drivers_by_id, entry).is_empty() {
        return unavailable("Reading secrets…".to_owned());
    }
    let (secrets, unreadable) = match carried_secrets {
        Some(secrets) => (secrets, Vec::new()),
        None if enabled => read_instance_secrets(Some(driver), entry, None, read).await,
        None => {
            let secrets = InstanceSecrets {
                environment: without_secret_references(environment_of(entry)),
                config: Vec::new(),
            };
            (secrets, Vec::new())
        }
    };
    // Starting with a blank credential would fail later with a less useful error, or fall back to
    // whatever the server inherited.
    if !unreadable.is_empty() {
        let parked = unavailable(format!(
            "Could not read {} from its secret provider. Unlock it, then refresh.",
            unreadable.join(", ")
        ));
        return match parked {
            BuiltEntry::Unavailable { snapshot, .. } => BuiltEntry::Unavailable {
                snapshot,
                secrets_unreadable: true,
            },
            live => live,
        };
    }

    let scope = parent_scope.fork();
    let slots: Vec<_> = secrets
        .config
        .iter()
        .map(|slot| (slot.field.clone(), slot.key.clone(), slot.value.clone()))
        .collect();
    let launch = Arc::new(ProviderDriverCreateInput {
        instance_id: instance_id.to_owned(),
        display_name: display_name.clone(),
        accent_color: accent_color.clone(),
        environment: secrets.environment.clone(),
        enabled,
        // Hydration marks a linked instance local only while its server is enabled.
        inference_server_id: text_field(entry, "inferenceServerId")
            .filter(|_| entry.get("inference").and_then(Value::as_str) == Some("local")),
        config: if slots.is_empty() {
            typed_config
        } else {
            with_settings_secrets(&typed_config, &slots)
        },
    });
    let create_input = ProviderDriverCreateInput::clone(&launch);
    let created = match driver.create(create_input, scope.clone()).await {
        Ok(created) => created,
        Err(failure) => {
            tracing::error!(
                instance_id,
                driver = kind,
                detail = failure.detail,
                "Failed to create provider instance"
            );
            scope.close().await;
            return unavailable(format!(
                "Driver '{kind}' failed to create instance: {}",
                failure.detail
            ));
        }
    };
    let (instance, set_presentation) =
        with_live_presentation(with_declared_inference(created, entry), entry);
    BuiltEntry::Live(Box::new(LiveEntry {
        instance,
        scope,
        entry: entry.clone(),
        launch,
        secrets,
        set_presentation,
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::stream;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const INSTANCE_ID: &str = "fake_main";

    #[derive(Default)]
    struct Driver {
        fields: Vec<SecretReferenceField>,
        /// `enabled` decodes to false when the config leaves it out.
        disabled_by_default: bool,
        fails: bool,
        created: Mutex<Vec<ProviderDriverCreateInput>>,
        closed: Arc<Mutex<Vec<&'static str>>>,
    }

    impl AnyProviderDriver for Driver {
        fn driver_kind(&self) -> &str {
            "fake"
        }

        fn secret_reference_fields(&self) -> &[SecretReferenceField] {
            &self.fields
        }

        fn decode_config(&self, config: &Value) -> Result<Value, String> {
            let mut config = config.clone();
            let fields = config.as_object_mut().ok_or("Expected object")?;
            if self.disabled_by_default {
                fields.entry("enabled").or_insert(Value::Bool(false));
            }
            Ok(config)
        }

        fn default_config(&self) -> Value {
            json!({})
        }

        fn create(
            &self,
            input: ProviderDriverCreateInput,
            scope: Scope,
        ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
            async move {
                for name in ["first", "second"] {
                    let closed = self.closed.clone();
                    scope
                        .add_finalizer(move || async move { lock(&closed).push(name) })
                        .await;
                }
                if self.fails {
                    return Err(ProviderDriverError {
                        driver: "fake".to_owned(),
                        instance_id: input.instance_id,
                        detail: "no binary".to_owned(),
                        cause: None,
                    });
                }
                let mut created = instance(&json!({ "displayName": input.display_name }));
                created.enabled = input.enabled;
                lock(&self.created).push(input);
                Ok(created)
            }
            .boxed()
        }
    }

    fn driver(fields: &[&str]) -> Driver {
        let field = |field: &&str| SecretReferenceField {
            field: (*field).to_owned(),
            keyed: false,
        };
        Driver {
            fields: fields.iter().map(field).collect(),
            ..Driver::default()
        }
    }

    fn secret() -> SecretReference {
        personal("op://Private/OpenAI/credential")
    }

    fn personal(reference: &str) -> SecretReference {
        SecretReference {
            provider: "personal".to_owned(),
            reference: reference.to_owned(),
        }
    }

    fn reference_value(reference: &SecretReference) -> Value {
        json!({ "provider": reference.provider, "reference": reference.reference })
    }

    fn entry(config: Value) -> Value {
        json!({
            "driver": "fake",
            "config": config,
            "environment": [
                { "name": "OPENAI_API_KEY", "value": reference_value(&secret()), "sensitive": true },
                { "name": "BASE_URL", "value": "https://example.test", "sensitive": false },
            ],
        })
    }

    async fn read_from(
        vault: &[(&str, &str)],
        driver: &Driver,
        entry: &Value,
        checked: Option<&CheckedSecret>,
    ) -> (InstanceSecrets, Vec<String>, Vec<String>) {
        let mut reads = Vec::new();
        let (secrets, unreadable) =
            read_instance_secrets(Some(driver), entry, checked, |references| {
                reads.extend(references.iter().map(|wanted| wanted.reference.clone()));
                let values = references
                    .iter()
                    .map(|wanted| {
                        vault
                            .iter()
                            .find(|(name, _)| *name == wanted.reference)
                            .map(|(_, value)| (*value).to_owned())
                    })
                    .collect();
                async move { values }
            })
            .await;
        (secrets, unreadable, reads)
    }

    fn config_of(secrets: &InstanceSecrets) -> Vec<(&str, Option<&str>, &str)> {
        secrets
            .config
            .iter()
            .map(|slot| {
                (
                    slot.field.as_str(),
                    slot.key.as_deref(),
                    slot.value.as_str(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn resolves_the_secret_its_environment_points_at() {
        let vault = [("op://Private/OpenAI/credential", "sk-live")];
        let resolved = json!([
            { "name": "OPENAI_API_KEY", "value": "sk-live", "sensitive": true },
            { "name": "BASE_URL", "value": "https://example.test", "sensitive": false },
        ]);
        let (secrets, unreadable, reads) =
            read_from(&vault, &driver(&[]), &entry(json!({})), None).await;
        assert_eq!(json!(secrets.environment), resolved);
        assert!(secrets.config.is_empty());
        assert_eq!(unreadable, Vec::<String>::new());
        assert_eq!(reads, [secret().reference]);

        // As stored, before the contract decodes it.
        let mut stored = entry(json!({}));
        stored["environment"][0] = json!({
            "name": "OPENAI_API_KEY",
            "value": "",
            "sensitive": true,
            "secret": reference_value(&secret()),
        });
        let (secrets, ..) = read_from(&vault, &driver(&[]), &stored, None).await;
        assert_eq!(json!(secrets.environment), resolved);
    }

    #[tokio::test]
    async fn a_missing_or_empty_secret_is_unreadable() {
        let empty = [("op://Private/OpenAI/credential", " ")];
        for vault in [&[][..], &empty[..]] {
            let (secrets, unreadable, _) =
                read_from(vault, &driver(&[]), &entry(json!({})), None).await;
            assert_eq!(unreadable, ["OPENAI_API_KEY"]);
            assert_eq!(
                json!(secrets.environment),
                json!([{ "name": "BASE_URL", "value": "https://example.test", "sensitive": false }])
            );
        }
    }

    #[tokio::test]
    async fn reads_a_config_field_typed_settings_secret_value_after_the_environment() {
        let api_key = personal("op://Private/Gateway/key");
        let entry = entry(json!({ "apiKey": reference_value(&api_key), "model": "m" }));
        let vault = [
            ("op://Private/OpenAI/credential", "sk-live"),
            ("op://Private/Gateway/key", "gw-live"),
        ];
        let (secrets, unreadable, reads) =
            read_from(&vault, &driver(&["apiKey"]), &entry, None).await;
        assert_eq!(reads, [secret().reference, api_key.reference]);
        assert_eq!(config_of(&secrets), [("apiKey", None, "gw-live")]);
        assert_eq!(unreadable, Vec::<String>::new());

        let (_, unreadable, _) = read_from(&vault[..1], &driver(&["apiKey"]), &entry, None).await;
        assert_eq!(unreadable, ["apiKey"]);
    }

    #[tokio::test]
    async fn reads_the_secret_a_provider_setting_names() {
        for field in ["apiKey", "serverPassword"] {
            let reference = personal("op://Private/Provider/key");
            let entry = entry(json!({ "enabled": true, field: reference_value(&reference) }));
            let vault = [
                ("op://Private/OpenAI/credential", "sk-live"),
                ("op://Private/Provider/key", "provider-live"),
            ];
            let (secrets, ..) = read_from(&vault, &driver(&[field]), &entry, None).await;
            assert_eq!(config_of(&secrets), [(field, None, "provider-live")]);
        }
    }

    #[tokio::test]
    async fn a_checked_secret_supplies_its_value_without_a_read() {
        let api_key = personal("op://Private/Gateway/key");
        let entry = entry(json!({ "apiKey": reference_value(&api_key) }));
        let vault = [
            ("op://Private/OpenAI/credential", "stale"),
            ("op://Private/Gateway/key", "gw-live"),
        ];
        let checked = CheckedSecret {
            reference: secret(),
            value: "sk-checked".to_owned(),
        };
        let (secrets, unreadable, reads) =
            read_from(&vault, &driver(&["apiKey"]), &entry, Some(&checked)).await;
        assert_eq!(reads, [api_key.reference]);
        assert_eq!(secrets.environment[0]["value"], "sk-checked");
        assert_eq!(config_of(&secrets), [("apiKey", None, "gw-live")]);
        assert_eq!(unreadable, Vec::<String>::new());
    }

    #[test]
    fn lists_and_drops_the_references_of_an_entry() {
        let api_key = personal("op://Private/Gateway/key");
        let entry = entry(json!({ "apiKey": reference_value(&api_key) }));
        let drivers = HashMap::from([("fake".to_owned(), Arc::new(driver(&["apiKey"])))]);
        assert_eq!(secret_references_of(&drivers, &entry), [secret(), api_key]);
        assert_eq!(
            secret_references_of(&HashMap::<String, Arc<Driver>>::new(), &entry),
            [secret()]
        );
        assert_eq!(
            json!(without_secret_references(environment_of(&entry))),
            json!([{ "name": "BASE_URL", "value": "https://example.test", "sensitive": false }])
        );
    }

    fn manual_maintenance(driver: &'static str) -> ResolveMaintenance {
        Arc::new(move |_| {
            let capabilities =
                crate::provider::provider_registry::make_manual_provider_maintenance_capabilities(
                    driver,
                );
            futures::future::ready(capabilities).boxed()
        })
    }

    fn instance(created: &Value) -> ProviderInstance {
        let mut snapshot = json!({ "instanceId": INSTANCE_ID, "driver": "fake" });
        for key in PRESENTATION_KEYS {
            if let Some(value) = created.get(key) {
                snapshot[key] = value.clone();
            }
        }
        let effect: SnapshotEffect = {
            let snapshot = snapshot.clone();
            Arc::new(move || futures::future::ready(snapshot.clone()).boxed())
        };
        let for_cwd = snapshot.clone();
        ProviderInstance {
            instance_id: INSTANCE_ID.to_owned(),
            driver_kind: "fake".to_owned(),
            enabled: true,
            display_name: Arc::new(|| None),
            accent_color: Arc::new(|| None),
            snapshot: ManagedServerProvider {
                get_snapshot: effect.clone(),
                refresh: effect,
                stream_changes: Arc::new(move || {
                    let snapshot = snapshot.clone();
                    stream::once(async move { snapshot }).boxed()
                }),
                is_awaiting_first_check: None,
                resolve_maintenance: manual_maintenance("fake"),
            },
            snapshot_for_cwd: Some(Arc::new(move |cwd: &str| {
                let mut snapshot = for_cwd.clone();
                snapshot["cwd"] = json!(cwd);
                futures::future::ready(Ok(snapshot)).boxed()
            })),
            workspace_rescans: None,
            refresh_models: None,
            invalidate_caches: None,
            after_update: None,
            driver_members: Arc::new("adapter"),
        }
    }

    async fn emitted(instance: &ProviderInstance) -> Vec<Value> {
        let mut snapshots = vec![
            (instance.snapshot.get_snapshot)().await,
            (instance.snapshot.refresh)().await,
        ];
        snapshots.extend(
            (instance.snapshot.stream_changes)()
                .collect::<Vec<_>>()
                .await,
        );
        snapshots
    }

    #[tokio::test]
    async fn stamps_the_instances_declared_inference_onto_every_snapshot_it_emits() {
        let local = json!({ "driver": "fake", "inference": "local" });
        let snapshots = emitted(&with_declared_inference(instance(&local), &local)).await;
        assert_eq!(snapshots.len(), 3);
        for snapshot in snapshots {
            assert_eq!(snapshot["inference"], "local");
            assert!(snapshot.get("inferenceServerId").is_none());
        }

        let linked = json!({ "driver": "fake", "inferenceServerId": "rtx" });
        for snapshot in emitted(&with_declared_inference(instance(&linked), &linked)).await {
            assert_eq!(snapshot["inferenceServerId"], "rtx");
            assert!(snapshot.get("inference").is_none());
        }

        let unmarked = json!({ "driver": "fake" });
        for snapshot in emitted(&with_declared_inference(instance(&unmarked), &unmarked)).await {
            assert!(snapshot.get("inference").is_none());
        }
    }

    #[tokio::test]
    async fn a_live_instance_reports_its_new_presentation() {
        let created = json!({ "driver": "fake", "displayName": "Account A" });
        for (key, value) in [("displayName", "Renamed"), ("accentColor", "#ff0000")] {
            let (live, set_presentation) = with_live_presentation(instance(&created), &created);
            assert_eq!((live.display_name)().as_deref(), Some("Account A"));
            assert_eq!((live.accent_color)(), None);

            let mut renamed = created.clone();
            renamed[key] = json!(value);
            assert!(!entry_equal(&created, &renamed));
            assert!(runtime_equal(&created, &renamed));
            set_presentation(renamed.clone());

            assert_eq!(
                (live.display_name)().as_deref(),
                renamed["displayName"].as_str()
            );
            assert_eq!(
                (live.accent_color)().as_deref(),
                renamed.get("accentColor").and_then(Value::as_str)
            );
            let mut snapshots = emitted(&live).await;
            snapshots.push(
                (live.snapshot_for_cwd.as_ref().unwrap())("/repo")
                    .await
                    .unwrap(),
            );
            for snapshot in snapshots {
                assert_eq!(snapshot[key], value);
            }

            // A removed label leaves the snapshots too.
            set_presentation(json!({ "driver": "fake" }));
            assert_eq!((live.display_name)(), None);
            for snapshot in emitted(&live).await {
                assert!(snapshot.get("displayName").is_none());
            }
        }
    }

    #[test]
    fn runtime_equal_ignores_key_order_but_not_runtime_fields() {
        let a = json!({ "driver": "fake", "enabled": true, "displayName": "A" });
        let b = json!({ "enabled": true, "driver": "fake" });
        assert!(runtime_equal(&a, &b));
        assert!(!runtime_equal(
            &a,
            &json!({ "driver": "fake", "enabled": false })
        ));
    }

    const SECRET_PATH: &str = "op://Private/OpenAI/credential";

    struct Build {
        drivers: HashMap<String, Arc<Driver>>,
        driver: Arc<Driver>,
        scope: Scope,
        blocked_reason: BlockedReason,
        reads: Mutex<usize>,
    }

    impl Build {
        fn new(driver: Driver) -> Self {
            let driver = Arc::new(driver);
            Self {
                drivers: HashMap::from([("fake".to_owned(), driver.clone())]),
                driver,
                scope: Scope::default(),
                blocked_reason: Arc::new(|_| None),
                reads: Mutex::new(0),
            }
        }

        async fn run(
            &self,
            entry: &Value,
            secret: Option<&str>,
            defer_secrets: bool,
        ) -> BuiltEntry {
            let input = BuildEntryInput {
                drivers_by_id: &self.drivers,
                blocked_reason: &self.blocked_reason,
                parent_scope: &self.scope,
                instance_id: INSTANCE_ID,
                entry,
                defer_secrets,
                carried_secrets: None,
            };
            build_entry(input, |references| {
                *lock(&self.reads) += 1;
                let values = references
                    .iter()
                    .map(|_| secret.map(str::to_owned))
                    .collect();
                async move { values }
            })
            .await
        }

        async fn live(&self, entry: &Value) -> LiveEntry {
            match self.run(entry, Some("sk-live"), false).await {
                BuiltEntry::Live(live) => *live,
                BuiltEntry::Unavailable { snapshot, .. } => panic!("unavailable: {snapshot}"),
            }
        }

        async fn unavailable(&self, entry: &Value, secret: Option<&str>) -> (Value, bool) {
            match self.run(entry, secret, false).await {
                BuiltEntry::Live(_) => panic!("the instance is live"),
                BuiltEntry::Unavailable {
                    snapshot,
                    secrets_unreadable,
                } => (snapshot, secrets_unreadable),
            }
        }
    }

    #[tokio::test]
    async fn builds_an_instance_with_the_secrets_its_entry_names() {
        let build = Build::new(driver(&["apiKey"]));
        let api_key = personal("op://Private/Gateway/key");
        let live = build
            .live(&entry(
                json!({ "apiKey": reference_value(&api_key), "model": "m" }),
            ))
            .await;
        assert!(live.instance.enabled);
        let created = lock(&build.driver.created);
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].environment[0]["value"], "sk-live");
        assert_eq!(
            created[0].config,
            json!({ "apiKey": "sk-live", "model": "m" })
        );
    }

    #[tokio::test]
    async fn parks_an_instance_whose_secret_is_missing_or_empty() {
        let build = Build::new(driver(&[]));
        for secret in [None, Some(" ")] {
            let (snapshot, secrets_unreadable) = build.unavailable(&entry(json!({})), secret).await;
            assert!(secrets_unreadable);
            assert_eq!(snapshot["instanceId"], INSTANCE_ID);
            assert_eq!(
                snapshot["unavailableReason"],
                "Could not read OPENAI_API_KEY from its secret provider. Unlock it, then refresh."
            );
        }
        assert!(lock(&build.driver.created).is_empty());
    }

    #[tokio::test]
    async fn defers_secrets_only_for_an_enabled_instance_that_names_some() {
        let build = Build::new(driver(&[]));
        match build.run(&entry(json!({})), None, true).await {
            BuiltEntry::Unavailable {
                snapshot,
                secrets_unreadable,
            } => {
                assert_eq!(snapshot["unavailableReason"], "Reading secrets…");
                assert!(!secrets_unreadable);
            }
            BuiltEntry::Live(_) => panic!("the instance is live"),
        }
        let plain = json!({ "driver": "fake" });
        assert!(matches!(
            build.run(&plain, None, true).await,
            BuiltEntry::Live(_)
        ));
        assert_eq!(*lock(&build.reads), 0);
    }

    #[tokio::test]
    async fn does_not_read_the_secrets_of_an_instance_its_config_decodes_as_disabled() {
        let build = Build::new(Driver {
            disabled_by_default: true,
            ..Driver::default()
        });
        let entry = entry(json!({}));
        assert!(!is_entry_enabled(&build.drivers, &entry));
        let live = build.live(&entry).await;
        assert!(!live.instance.enabled);
        assert_eq!(*lock(&build.reads), 0);
        assert_eq!(
            json!(lock(&build.driver.created)[0].environment),
            json!([{ "name": "BASE_URL", "value": "https://example.test", "sensitive": false }])
        );
    }

    #[tokio::test]
    async fn treats_an_explicit_in_config_enabled_false_as_disabling_despite_the_envelope() {
        let build = Build::new(driver(&[]));
        let stale = json!({ "driver": "fake", "enabled": true, "config": { "enabled": false } });
        assert!(!build.live(&stale).await.instance.enabled);
        assert!(!resolve_entry_enabled(
            &json!({ "enabled": false, "config": { "enabled": true } }),
            &json!({ "enabled": true })
        ));
        assert!(resolve_entry_enabled(
            &json!({ "enabled": true }),
            &json!({ "enabled": false })
        ));
        assert!(resolve_entry_enabled(&json!({}), &json!({})));
    }

    #[tokio::test]
    async fn lists_a_blocked_drivers_instance_as_unavailable_without_running_it() {
        let reason = "Example Corp's policy does not allow the Codex provider.";
        let mut build = Build::new(driver(&[]));
        build.blocked_reason = Arc::new(move |kind| (kind == "fake").then(|| reason.to_owned()));
        let (snapshot, _) = build.unavailable(&json!({ "driver": "fake" }), None).await;
        assert_eq!(snapshot["instanceId"], INSTANCE_ID);
        assert_eq!(snapshot["availability"], "unavailable");
        assert_eq!(snapshot["unavailableReason"], reason);
        assert!(lock(&build.driver.created).is_empty());
    }

    #[tokio::test]
    async fn shadows_an_unregistered_driver_and_an_invalid_config() {
        let build = Build::new(driver(&[]));
        let fork = json!({ "driver": "ollama", "displayName": "Fork", "config": { "a": 1 } });
        let (snapshot, _) = build.unavailable(&fork, None).await;
        assert_eq!(snapshot["driver"], "ollama");
        assert_eq!(snapshot["displayName"], "Fork");
        assert_eq!(
            snapshot["unavailableReason"],
            "Driver 'ollama' is not registered in this build."
        );
        assert!(!is_entry_enabled(&build.drivers, &fork));

        let invalid = json!({ "driver": "fake", "config": "text" });
        let (snapshot, _) = build.unavailable(&invalid, None).await;
        assert_eq!(
            snapshot["unavailableReason"],
            "Invalid config for instance 'fake_main': Expected object"
        );
    }

    #[tokio::test]
    async fn a_failed_creation_closes_what_the_driver_acquired() {
        let build = Build::new(Driver {
            fails: true,
            ..Driver::default()
        });
        for _ in 0..3 {
            let (snapshot, _) = build.unavailable(&json!({ "driver": "fake" }), None).await;
            assert_eq!(
                snapshot["unavailableReason"],
                "Driver 'fake' failed to create instance: no binary"
            );
        }
        assert_eq!(lock(&build.driver.closed).len(), 6);
        assert!(lock(&build.scope.0).finalizers.is_empty());
    }

    #[tokio::test]
    async fn an_instance_scope_closes_in_reverse_order_and_detaches_from_its_parent() {
        let build = Build::new(driver(&[]));
        let entry = json!({ "driver": "fake" });
        build.live(&entry).await.scope.close().await;
        assert_eq!(*lock(&build.driver.closed), ["second", "first"]);
        assert!(lock(&build.scope.0).finalizers.is_empty());

        // A closed parent closes the instances still live, and later ones at once.
        let live = build.live(&entry).await;
        build.scope.close().await;
        assert_eq!(lock(&build.driver.closed).len(), 4);
        live.scope.close().await;
        assert_eq!(lock(&build.driver.closed).len(), 4);
        build.live(&entry).await;
        assert_eq!(lock(&build.driver.closed).len(), 6);
    }

    #[tokio::test]
    async fn tells_the_driver_its_inference_server_only_while_the_link_is_marked_local() {
        let build = Build::new(driver(&[]));
        build
            .live(&json!({ "driver": "fake", "inferenceServerId": "rtx" }))
            .await;
        build
            .live(&json!({ "driver": "fake", "inferenceServerId": "rtx", "inference": "local" }))
            .await;
        let created = lock(&build.driver.created);
        let servers: Vec<_> = created
            .iter()
            .map(|input| input.inference_server_id.as_deref())
            .collect();
        assert_eq!(servers, [None, Some("rtx")]);
    }

    #[tokio::test]
    async fn carries_a_checked_secret_into_every_slot_that_names_it() {
        let api_key = personal("op://Private/Gateway/key");
        let mut entry = entry(json!({
            "apiKey": reference_value(&secret()),
            "other": reference_value(&api_key),
        }));
        entry["environment"].as_array_mut().unwrap().push(json!({
            "name": "OPENAI_API_KEY",
            "value": reference_value(&api_key),
            "sensitive": true,
        }));
        let driver = driver(&["apiKey", "other"]);
        let vault = [(SECRET_PATH, "old"), ("op://Private/Gateway/key", "kept")];
        let (current, ..) = read_from(&vault, &driver, &entry, None).await;
        let checked = CheckedSecret {
            reference: secret(),
            value: "new".to_owned(),
        };
        let carried = carry_checked_secret(Some(&driver), &entry, current, &checked);
        let values: Vec<_> = carried
            .environment
            .iter()
            .map(|variable| variable["value"].as_str().unwrap())
            .collect();
        assert_eq!(values, ["new", "https://example.test", "kept"]);
        assert_eq!(
            config_of(&carried),
            [("apiKey", None, "new"), ("other", None, "kept")]
        );
    }
}
