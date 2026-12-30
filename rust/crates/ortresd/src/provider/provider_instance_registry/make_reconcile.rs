#![allow(dead_code)]
//! Port of `apps/server/src/provider/ProviderInstanceRegistry.ts` lines 440–820: reconciling the
//! live instances with their configuration, and the registry and mutator services on top of it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::broadcast;

use super::super::provider_instance_registry_mutator::{
    ProviderInstanceConfigMap, ProviderInstanceRegistryMutator,
};
use super::{
    AnyProviderDriver, BlockedReason, BuildEntryInput, BuiltEntry, CheckedSecret, InstanceSecrets,
    LiveEntry, ProviderDriverCreateInput, ProviderInstance, ProviderInstanceConfig,
    ProviderInstanceRegistry, RegistryState, Scope, ServerProvider, build_entry,
    carry_checked_secret, driver_kind, entry_equal, is_entry_enabled, lock, read_instance_secrets,
    runtime_equal, same_reference, secret_references_of,
};
use crate::settings_secret_value::SecretReference;

/// Changes a subscriber may fall behind by. One that falls further behind still sees a change.
const CHANGES_CAPACITY: usize = 256;

/// The members of `SecretResolver` the registry calls.
pub trait SecretReader: Send + Sync {
    fn read(&self, references: Vec<SecretReference>) -> BoxFuture<'_, Vec<Option<String>>>;
    fn invalidate(&self, references: Vec<SecretReference>) -> BoxFuture<'_, ()>;
}

fn resolver_references(
    references: Vec<SecretReference>,
) -> Vec<crate::server_secret_resolver::SecretReference> {
    references
        .into_iter()
        .map(
            |SecretReference {
                 provider,
                 reference,
             }| crate::server_secret_resolver::SecretReference {
                provider,
                reference,
            },
        )
        .collect()
}

impl SecretReader for crate::server_secret_resolver::SecretResolver {
    fn read(&self, references: Vec<SecretReference>) -> BoxFuture<'_, Vec<Option<String>>> {
        let references = resolver_references(references);
        async move { self.read(&references, false).await }.boxed()
    }

    fn invalidate(&self, references: Vec<SecretReference>) -> BoxFuture<'_, ()> {
        let references = resolver_references(references);
        async move { self.invalidate(Some(&references)).await }.boxed()
    }
}

impl RegistryState {
    fn new() -> Self {
        Self {
            entries: Mutex::default(),
            unavailable: Mutex::default(),
            secrets_unreadable: Mutex::default(),
            changes: Mutex::new(Some(broadcast::Sender::new(CHANGES_CAPACITY))),
        }
    }

    fn publish(&self) {
        if let Some(changes) = lock(&self.changes).as_ref() {
            // An error only means nobody is subscribed.
            let _ = changes.send(());
        }
    }

    /// Already closed once the registry's scope is.
    fn subscribe(&self) -> broadcast::Receiver<()> {
        match lock(&self.changes).as_ref() {
            Some(changes) => changes.subscribe(),
            None => broadcast::channel(1).1,
        }
    }
}

struct Registry<D: ?Sized> {
    state: Arc<RegistryState>,
    drivers_by_id: HashMap<String, Arc<D>>,
    blocked_reason: BlockedReason,
    parent_scope: Scope,
    secrets: Arc<dyn SecretReader>,
    /// `configMapRef`, whose lock is also the semaphore every mutation holds.
    config_map: tokio::sync::Mutex<Arc<ProviderInstanceConfigMap>>,
}

/// What one reconcile does beyond following the configuration.
#[derive(Default)]
struct Reconcile {
    rebuild: HashSet<String>,
    defer_secrets: bool,
    carried: HashMap<String, InstanceSecrets>,
}

impl<D: AnyProviderDriver + ?Sized + 'static> Registry<D> {
    fn driver(&self, entry: &ProviderInstanceConfig) -> Option<&D> {
        self.drivers_by_id.get(driver_kind(entry)).map(Arc::as_ref)
    }

    fn references(&self, entry: &ProviderInstanceConfig) -> Vec<SecretReference> {
        secret_references_of(&self.drivers_by_id, entry)
    }

    /// `makeReconcile`. The caller holds the configuration lock.
    async fn reconcile_with(&self, config_map: &ProviderInstanceConfigMap, options: Reconcile) {
        let Reconcile {
            rebuild,
            defer_secrets,
            mut carried,
        } = options;
        let state = &self.state;
        let previous_entries = lock(&state.entries).clone();
        let previous_unavailable = lock(&state.unavailable).clone();
        let previous_secrets_unreadable = lock(&state.secrets_unreadable).clone();

        // Close changed/removed scopes before replacements to preserve one live scope per id.
        let is_retired = |instance_id: &str, live: &LiveEntry| {
            config_map.get(instance_id).is_none_or(|entry| {
                rebuild.contains(instance_id) || !runtime_equal(&live.entry, entry)
            })
        };
        let (retired, remaining): (IndexMap<_, _>, IndexMap<_, _>) = previous_entries
            .clone()
            .into_iter()
            .partition(|(instance_id, live)| is_retired(instance_id, live));
        if !retired.is_empty() {
            *lock(&state.entries) = remaining.clone();
        }
        let (removed, replaced): (Vec<_>, Vec<_>) = retired
            .into_iter()
            .partition(|(instance_id, _)| !config_map.contains_key(instance_id));
        let any_retired = !removed.is_empty() || !replaced.is_empty();
        for (_, live) in removed.into_iter().chain(replaced) {
            live.scope.close().await;
        }

        let parked_snapshot = |instance_id: &str, entry: &ProviderInstanceConfig| {
            previous_secrets_unreadable
                .get(instance_id)
                .filter(|parked| !rebuild.contains(instance_id) && entry_equal(parked, entry))
                .and_then(|_| previous_unavailable.get(instance_id))
        };

        // Read every secret the builds below need in one go, so a vault unlocks once.
        let references: Vec<SecretReference> = config_map
            .iter()
            .filter(|(instance_id, entry)| {
                !remaining.contains_key(*instance_id)
                    && !carried.contains_key(*instance_id)
                    && parked_snapshot(instance_id, entry).is_none()
                    && is_entry_enabled(&self.drivers_by_id, entry)
            })
            .flat_map(|(_, entry)| self.references(entry))
            .collect();
        if !references.is_empty() && !defer_secrets {
            self.secrets.read(references).await;
        }

        let mut built_entries: IndexMap<String, LiveEntry> = IndexMap::new();
        let mut built_unavailable: IndexMap<String, ServerProvider> = IndexMap::new();
        let mut built_secrets_unreadable = IndexMap::new();
        let mut presentation_changed = false;
        for (instance_id, entry) in config_map {
            if let Some(existing) = remaining.get(instance_id) {
                let mut live = existing.clone();
                if !entry_equal(&live.entry, entry) {
                    (live.set_presentation)(entry.clone());
                    live.entry = entry.clone();
                    presentation_changed = true;
                }
                built_entries.insert(instance_id.clone(), live);
                continue;
            }
            if let Some(parked) = parked_snapshot(instance_id, entry) {
                built_unavailable.insert(instance_id.clone(), parked.clone());
                built_secrets_unreadable.insert(instance_id.clone(), entry.clone());
                continue;
            }
            let input = BuildEntryInput {
                drivers_by_id: &self.drivers_by_id,
                blocked_reason: &self.blocked_reason,
                parent_scope: &self.parent_scope,
                instance_id,
                entry,
                defer_secrets,
                carried_secrets: carried.remove(instance_id),
            };
            match build_entry(input, |references| self.secrets.read(references)).await {
                BuiltEntry::Live(live) => {
                    built_entries.insert(instance_id.clone(), *live);
                }
                BuiltEntry::Unavailable {
                    snapshot,
                    secrets_unreadable,
                } => {
                    built_unavailable.insert(instance_id.clone(), snapshot);
                    if secrets_unreadable {
                        built_secrets_unreadable.insert(instance_id.clone(), entry.clone());
                    }
                }
            }
        }

        let entries_changed = presentation_changed
            || any_retired
            || !previous_entries.keys().eq(config_map.keys())
            || built_entries.len() != previous_entries.len();
        // Map equality ignores order, as in TypeScript.
        let unavailable_changed = built_unavailable != previous_unavailable;
        *lock(&state.entries) = built_entries;
        *lock(&state.unavailable) = built_unavailable;
        *lock(&state.secrets_unreadable) = built_secrets_unreadable;
        if entries_changed || unavailable_changed {
            state.publish();
        }
    }

    fn read_secrets<'a>(
        &'a self,
        entry: &'a ProviderInstanceConfig,
        checked: Option<&'a CheckedSecret>,
    ) -> impl Future<Output = (InstanceSecrets, Vec<String>)> + Send + 'a {
        read_instance_secrets(self.driver(entry), entry, checked, |references| {
            self.secrets.read(references)
        })
    }

    /// Rebuilds an instance only when it was unavailable or its secrets changed, so a refresh does
    /// not restart providers whose credentials are the same. Without `checked` the cached values are
    /// dropped first; with it, only that reference takes the checked value and the rest carry over.
    async fn reload_where(
        &self,
        select: impl Fn(&str, &ProviderInstanceConfig) -> bool + Send,
        checked: Option<CheckedSecret>,
    ) -> Vec<String> {
        let config_map = self.config_map.lock().await;
        let targets: Vec<(&String, &Value)> = config_map
            .iter()
            .filter(|(instance_id, entry)| {
                select(instance_id, entry)
                    && !self.references(entry).is_empty()
                    && is_entry_enabled(&self.drivers_by_id, entry)
            })
            .collect();
        if targets.is_empty() {
            return Vec::new();
        }
        if checked.is_none() {
            let references: Vec<SecretReference> = targets
                .iter()
                .flat_map(|(_, entry)| self.references(entry))
                .collect();
            self.secrets.invalidate(references.clone()).await;
            self.secrets.read(references).await;
        }
        let live = lock(&self.state.entries).clone();
        let mut options = Reconcile::default();
        for (instance_id, entry) in &targets {
            let current = live.get(*instance_id);
            let (next, is_changed) = match (current, &checked) {
                (None, None) => (None, true),
                (None, Some(checked)) => {
                    let (secrets, unreadable) = self.read_secrets(entry, Some(checked)).await;
                    (unreadable.is_empty().then_some(secrets), true)
                }
                (Some(current), Some(checked)) => {
                    let secrets = carry_checked_secret(
                        self.driver(entry),
                        &current.entry,
                        current.secrets.clone(),
                        checked,
                    );
                    let is_changed = secrets != current.secrets;
                    (is_changed.then_some(secrets), is_changed)
                }
                // A failed re-read keeps the working instance and the value it already holds.
                (Some(current), None) => {
                    let (secrets, unreadable) = self.read_secrets(entry, None).await;
                    (None, unreadable.is_empty() && secrets != current.secrets)
                }
            };
            if is_changed {
                options.rebuild.insert((*instance_id).clone());
            }
            if let Some(secrets) = next {
                options.carried.insert((*instance_id).clone(), secrets);
            }
        }
        self.reconcile_with(&config_map, options).await;
        targets
            .into_iter()
            .map(|(instance_id, _)| instance_id.clone())
            .collect()
    }
}

fn receiver_stream(receiver: broadcast::Receiver<()>) -> BoxStream<'static, ()> {
    stream::unfold(receiver, |mut receiver| async move {
        match receiver.recv().await {
            Ok(()) | Err(broadcast::error::RecvError::Lagged(_)) => Some(((), receiver)),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    })
    .boxed()
}

impl<D: AnyProviderDriver + ?Sized + 'static> ProviderInstanceRegistry for Registry<D> {
    fn get_instance(&self, instance_id: &str) -> Option<ProviderInstance> {
        Some(lock(&self.state.entries).get(instance_id)?.instance.clone())
    }

    fn list_instances(&self) -> Vec<ProviderInstance> {
        lock(&self.state.entries)
            .values()
            .map(|live| live.instance.clone())
            .collect()
    }

    fn list_launched(&self) -> Vec<(ProviderInstance, ProviderDriverCreateInput)> {
        let entries = lock(&self.state.entries);
        let launched = entries.values().map(|live| {
            let launch = ProviderDriverCreateInput {
                display_name: (live.instance.display_name)(),
                accent_color: (live.instance.accent_color)(),
                ..ProviderDriverCreateInput::clone(&live.launch)
            };
            (live.instance.clone(), launch)
        });
        launched.collect()
    }

    fn list_unavailable(&self) -> Vec<ServerProvider> {
        lock(&self.state.unavailable).values().cloned().collect()
    }

    fn stream_changes(&self) -> BoxStream<'static, ()> {
        let state = self.state.clone();
        stream::once(async move { receiver_stream(state.subscribe()) })
            .flatten()
            .boxed()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        self.state.subscribe()
    }
}

impl<D: AnyProviderDriver + ?Sized + 'static> ProviderInstanceRegistryMutator for Registry<D> {
    fn reconcile(&self, config_map: ProviderInstanceConfigMap) -> BoxFuture<'_, ()> {
        async move {
            let mut current = self.config_map.lock().await;
            *current = Arc::new(config_map);
            self.reconcile_with(&current, Reconcile::default()).await;
        }
        .boxed()
    }

    fn reload_secrets(&self, instance_id: Option<String>) -> BoxFuture<'_, ()> {
        async move {
            let is_selected = |candidate: &str, _: &ProviderInstanceConfig| {
                instance_id.as_deref().is_none_or(|id| id == candidate)
            };
            self.reload_where(is_selected, None).await;
        }
        .boxed()
    }

    fn rebuild(&self, instance_ids: Vec<String>) -> BoxFuture<'_, ()> {
        async move {
            let config_map = self.config_map.lock().await;
            let options = Reconcile {
                rebuild: instance_ids.into_iter().collect(),
                ..Reconcile::default()
            };
            self.reconcile_with(&config_map, options).await;
        }
        .boxed()
    }

    fn apply_secret(
        &self,
        reference: SecretReference,
        value: String,
    ) -> BoxFuture<'_, Vec<String>> {
        async move {
            let checked = CheckedSecret {
                reference: reference.clone(),
                value,
            };
            let reads_reference = |_: &str, entry: &ProviderInstanceConfig| {
                self.references(entry)
                    .iter()
                    .any(|candidate| same_reference(candidate, &reference))
            };
            self.reload_where(reads_reference, Some(checked)).await
        }
        .boxed()
    }
}

/// `makeProviderInstanceRegistry`'s input.
pub struct ProviderInstanceRegistryInput<D: ?Sized> {
    pub drivers: Vec<Arc<D>>,
    pub config_map: ProviderInstanceConfigMap,
    /// A reason to show instead of running a driver, such as an administrator's policy.
    pub blocked_reason: Option<BlockedReason>,
}

/// What `ProviderInstanceRegistry.layer` provides.
#[derive(Clone)]
pub struct ProviderInstanceRegistryServices {
    pub registry: Arc<dyn ProviderInstanceRegistry>,
    pub mutator: Arc<dyn ProviderInstanceRegistryMutator>,
}

/// `makeProviderInstanceRegistry`. Closing `parent_scope` closes every instance.
pub async fn make_provider_instance_registry<D: AnyProviderDriver + ?Sized + 'static>(
    input: ProviderInstanceRegistryInput<D>,
    secrets: Arc<dyn SecretReader>,
    parent_scope: Scope,
) -> ProviderInstanceRegistryServices {
    let state = Arc::new(RegistryState::new());
    {
        let state = state.clone();
        parent_scope
            .add_finalizer(move || async move {
                lock(&state.changes).take();
            })
            .await;
    }
    let config_map = Arc::new(input.config_map);
    let registry = Arc::new(Registry {
        state,
        drivers_by_id: input
            .drivers
            .into_iter()
            .map(|driver| (driver.driver_kind().to_owned(), driver))
            .collect(),
        blocked_reason: input.blocked_reason.unwrap_or_else(|| Arc::new(|_| None)),
        parent_scope: parent_scope.clone(),
        secrets,
        config_map: tokio::sync::Mutex::new(config_map.clone()),
    });

    // Reading secrets can wait on a vault unlock, so the server does not wait for it to start.
    let startup = Reconcile {
        defer_secrets: true,
        ..Reconcile::default()
    };
    {
        let _permit = registry.config_map.lock().await;
        registry.reconcile_with(&config_map, startup).await;
    }
    let startup_references: Vec<SecretReference> = config_map
        .values()
        .filter(|entry| is_entry_enabled(&registry.drivers_by_id, entry))
        .flat_map(|entry| registry.references(entry))
        .collect();
    if !startup_references.is_empty() {
        let registry = registry.clone();
        // The read waits outside the lock so other mutations are not held for a vault prompt; a
        // configuration saved meanwhile has already reconciled itself.
        let fiber = tokio::spawn(async move {
            registry.secrets.read(startup_references).await;
            let current = registry.config_map.lock().await;
            if Arc::ptr_eq(&current, &config_map) {
                registry
                    .reconcile_with(&current, Reconcile::default())
                    .await;
            }
        });
        parent_scope
            .add_finalizer(move || async move {
                fiber.abort();
                // Only its end matters here.
                let _ = fiber.await;
            })
            .await;
    }
    ProviderInstanceRegistryServices {
        registry: registry.clone(),
        mutator: registry,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "registry_tests.rs"]
mod tests;
