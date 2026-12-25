#![allow(dead_code)]

//! Port of `apps/server/src/provider/ProviderRegistry.ts` lines 811–1265: the refreshes, and the
//! sync with the instance registry.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::{BoxFuture, FutureExt as _, join_all, try_join_all};
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::latest_provider_version_cache_keys;
use ortres_shared::shell::WindowsEnvironmentProbeOptions;
use ortres_shared::shell::windows_environment_value_command::WindowsShellEnvironment;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::carry_saved_antigravity_account::{
    Failure, HostEnvironment, RefreshAllCompletion, Registry, UpsertOptions,
    correlate_snapshot_with_source, is_awaiting_first_check, is_same_instance, lock,
    snapshot_instance_key,
};
use super::{flag, list, make_manual_provider_maintenance_capabilities, text};
use crate::os_jank::{RefreshPathServices, refresh_path_from_login_shell, refresh_windows_path};
use crate::process_runner::ChildProcessSpawner;
use crate::provider::provider_instance_registry::ProviderInstance;
use crate::settings_secret_value::SecretReference;

const HOST_PATH_TTL: Duration = Duration::from_secs(10);

/// `defaultInstanceIdForDriver` (`packages/contracts/src/providerInstance.ts`).
pub fn default_instance_id_for_driver(driver: &str) -> &str {
    driver
}

type Environment = HashMap<String, String>;
type ReadWindowsEnvironment =
    Arc<dyn Fn(&[String], Option<&WindowsEnvironmentProbeOptions>) -> Environment + Send + Sync>;

/// `HostProcess.Environment`, shared with the drivers that copy it when they build an instance.
pub struct HostProcessEnvironment {
    pub environment: Arc<Mutex<Environment>>,
    pub platform: String,
    /// `WindowsShellEnvironment`.
    pub read_windows_environment: ReadWindowsEnvironment,
    pub list_login_shell_candidates: fn(&str, Option<&str>) -> Vec<String>,
    /// `None` spawns real processes.
    pub spawner: Option<Arc<dyn ChildProcessSpawner>>,
}

impl HostProcessEnvironment {
    /// What the running server uses.
    pub fn live(environment: Arc<Mutex<Environment>>) -> Self {
        Self {
            environment,
            platform: ortres_shared::host_process::platform().to_owned(),
            read_windows_environment: Arc::new(|names, options| {
                WindowsShellEnvironment::default_value()(names, options)
            }),
            list_login_shell_candidates: ortres_shared::shell::list_login_shell_candidates,
            spawner: None,
        }
    }
}

impl HostEnvironment for HostProcessEnvironment {
    fn path(&self) -> Option<String> {
        let environment = lock(&self.environment);
        ["PATH", "Path", "path"]
            .into_iter()
            .find_map(|name| environment.get(name).cloned())
    }

    fn refresh_path(&self) -> BoxFuture<'_, ()> {
        async move {
            let before = lock(&self.environment).clone();
            let mut refreshed = before.clone();
            if self.platform == "win32" {
                let read = self.read_windows_environment.clone();
                let mut environment = before.clone();
                // The probe runs PowerShell and waits for it.
                let probe = tokio::task::spawn_blocking(move || {
                    refresh_windows_path(&mut environment, "win32", |names, options| {
                        read(names, options)
                    });
                    environment
                });
                match probe.await {
                    Ok(environment) => refreshed = environment,
                    Err(error) => tracing::warn!(%error, "Failed to read PATH from Windows."),
                }
            }
            let live = RefreshPathServices::live();
            let services = RefreshPathServices {
                platform: &self.platform,
                list_login_shell_candidates: &self.list_login_shell_candidates,
                spawner: self.spawner.as_deref().unwrap_or(live.spawner),
            };
            refresh_path_from_login_shell(&mut refreshed, &services).await;

            // Only what the refresh changed: others may have written while it ran.
            let mut environment = lock(&self.environment);
            for name in before.keys().filter(|name| !refreshed.contains_key(*name)) {
                environment.remove(name);
            }
            for (name, value) in refreshed {
                if before.get(&name) != Some(&value) {
                    environment.insert(name, value);
                }
            }
        }
        .boxed()
    }
}

fn maintenance_cache_keys(mut capabilities: ProviderMaintenanceCapabilities) -> Vec<String> {
    let lookup_latest_version = capabilities.lookup_latest_version.take();
    latest_provider_version_cache_keys(&ResolvedMaintenance {
        capabilities,
        lookup_latest_version,
    })
}

impl Registry {
    /// Drops an instance's own caches, and the latest versions its installer is looked up by.
    pub(super) async fn invalidate_instance_caches(
        &self,
        instance: &ProviderInstance,
        fresh: bool,
    ) {
        if let Some(invalidate_caches) = &instance.invalidate_caches {
            invalidate_caches().await;
        }
        let maintenance = (instance.snapshot.resolve_maintenance)(fresh).await;
        for key in maintenance_cache_keys(maintenance) {
            self.services.latest_versions.invalidate(&key).await;
        }
    }

    /// `refreshHostPath`. A refresh is how a user asks T3 to see a CLI installed since launch; a
    /// burst shares one probe. Drivers copy the environment when built, so instances still missing
    /// their CLI are rebuilt on the new PATH. They cannot have live sessions, and installed ones
    /// keep theirs.
    async fn refresh_host_path(&self) {
        let mut expires_at = self.host_path_expires_at.lock().await;
        if expires_at.is_some_and(|expires_at| Instant::now() < expires_at) {
            return;
        }
        let environment = &self.services.host_environment;
        environment.refresh_path().await;
        // Compared with the last PATH seen here, since other features re-read the login shell too.
        let path = environment.path();
        let last = std::mem::replace(&mut *lock(&self.last_host_path), path.clone());
        if last != path {
            let missing = self
                .providers()
                .iter()
                .filter(|provider| flag(provider, "enabled") && !flag(provider, "installed"))
                .map(|provider| snapshot_instance_key(provider).to_owned())
                .collect();
            let mutator = &self.services.instance_registry_mutator;
            mutator.rebuild(missing).await;
        }
        *expires_at = Some(Instant::now() + HOST_PATH_TTL);
    }

    /// `refreshAll`.
    pub(super) async fn refresh_all(self: &Arc<Self>) -> Result<Vec<Value>, Failure> {
        self.refresh_host_path().await;
        let completion = self.join_refresh_all();
        completion.await.map(|providers| providers.to_vec())
    }

    /// The full pass in flight, or a new one.
    fn join_refresh_all(self: &Arc<Self>) -> RefreshAllCompletion {
        let mut in_flight = lock(&self.refresh_all_in_flight);
        if let Some(completion) = &*in_flight {
            return completion.clone();
        }
        let (done, completed) = oneshot::channel();
        let interrupted = |_| Err("Provider refresh interrupted.".to_owned());
        let completion = async move { completed.await.unwrap_or_else(interrupted) }
            .boxed()
            .shared();
        *in_flight = Some(completion.clone());
        let registry = self.clone();
        // Detach shared passes so the first caller's interruption cannot cancel other callers'
        // work.
        tokio::spawn(async move {
            let result = registry.refresh_all_pass().await;
            lock(&registry.refresh_all_in_flight).take();
            // Fails only when every caller has left.
            let _ = done.send(result.map(Arc::new));
        });
        completion
    }

    async fn refresh_all_pass(self: &Arc<Self>) -> Result<Vec<Value>, Failure> {
        let updated_at = self.services.model_manifest.current().updated_at.clone();
        // Syncing first keeps a refresh right after a rebuild from probing the replaced instance.
        self.sync_live_sources_and_continue().await;
        let instances = lock(&self.live_subs).clone();
        let probes: Vec<_> = instances
            .into_iter()
            .map(|instance| self.refresh_one_source(instance, false))
            .collect();
        try_join_all(probes).await?;
        let providers = self.providers();
        *lock(&self.probed_manifest_updated_at) = updated_at;
        Ok(providers)
    }

    /// `refresh`.
    pub(super) async fn refresh(
        self: &Arc<Self>,
        provider: Option<&str>,
    ) -> Result<Vec<Value>, Failure> {
        match provider {
            None => self.refresh_all().await,
            Some(provider) => {
                let instance_id = default_instance_id_for_driver(provider);
                self.refresh_instance(instance_id).await
            }
        }
    }

    /// `refreshInstance`.
    pub(super) async fn refresh_instance(
        self: &Arc<Self>,
        instance_id: &str,
    ) -> Result<Vec<Value>, Failure> {
        self.refresh_host_path().await;
        self.sync_live_sources_and_continue().await;
        let instance = lock(&self.live_subs)
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .cloned();
        match instance {
            Some(instance) => self.refresh_one_source(instance, false).await,
            None => Ok(self.providers()),
        }
    }

    /// `reloadSecretsAndRefresh`.
    pub(super) async fn reload_secrets_and_refresh(
        self: &Arc<Self>,
        instance_id: Option<&str>,
    ) -> Result<Vec<Value>, Failure> {
        let mutator = &self.services.instance_registry_mutator;
        mutator.reload_secrets(instance_id.map(str::to_owned)).await;
        match instance_id {
            None => self.refresh(None).await,
            Some(instance_id) => self.refresh_instance(instance_id).await,
        }
    }

    /// `rebuildMissingAndRefresh`. Only instances whose CLI was not found are rebuilt; installed
    /// ones may have live sessions.
    pub(super) async fn rebuild_missing_and_refresh(self: &Arc<Self>) -> Vec<Value> {
        let instances = self.services.instance_registry.list_instances();
        let refreshed = self.refresh(None).await;
        self.recover_refresh_failure(refreshed);
        let mut missing = Vec::new();
        for instance in instances {
            // ACP also reports installed:false for setup states unrelated to executable discovery.
            if !instance.enabled
                || instance.driver_kind == "acpRegistry"
                || !self.is_current_instance(&instance)
            {
                continue;
            }
            let snapshot = (instance.snapshot.get_snapshot)().await;
            if !flag(&snapshot, "installed") {
                missing.push(instance.instance_id);
            }
        }
        if missing.is_empty() {
            return self.providers();
        }
        let mutator = &self.services.instance_registry_mutator;
        mutator.rebuild(missing.clone()).await;
        // A shared pass already in flight may hold the retired instances, so probe each rebuilt
        // one.
        let probes: Vec<_> = missing
            .iter()
            .map(|instance_id| self.refresh_instance(instance_id))
            .collect();
        for refreshed in join_all(probes).await {
            self.recover_refresh_failure(refreshed);
        }
        self.providers()
    }

    /// `applySecretAndRefresh`.
    pub(super) async fn apply_secret_and_refresh(
        self: &Arc<Self>,
        reference: &SecretReference,
        value: &str,
    ) -> Result<Vec<Value>, Failure> {
        let mutator = &self.services.instance_registry_mutator;
        let instance_ids = mutator
            .apply_secret(reference.clone(), value.to_owned())
            .await;
        let probes: Vec<_> = instance_ids
            .iter()
            .map(|instance_id| self.refresh_instance(instance_id))
            .collect();
        try_join_all(probes).await?;
        Ok(self.providers())
    }

    /// `recoverPostUpdateRefreshFailure`: a cached ready snapshot cannot verify a successful
    /// update.
    fn recover_instance_failure(&self, instance_id: &str, cause: &str) {
        tracing::error!(instance_id, cause, "provider post-update refresh failed");
        self.update_providers(|mut providers| {
            let failed = providers
                .iter_mut()
                .find(|candidate| snapshot_instance_key(candidate) == instance_id);
            if let Some(candidate) = failed {
                let retains_models = flag(candidate, "enabled")
                    && flag(candidate, "installed")
                    && candidate.pointer("/auth/status") != Some(&json!("unauthenticated"))
                    && !list(candidate, "models").is_empty();
                candidate["status"] = json!("error");
                if retains_models {
                    candidate["modelsRetained"] = json!(true);
                }
                candidate["message"] =
                    json!("Provider refresh failed after update. Shown models may be stale.");
            }
            providers
        });
    }

    /// Reports the instances that failed and keeps the others.
    fn recover_failed_instances<T>(
        &self,
        instances: Vec<ProviderInstance>,
        results: Vec<Result<T, Failure>>,
    ) -> Vec<ProviderInstance> {
        let mut succeeded = Vec::new();
        for (instance, result) in instances.into_iter().zip(results) {
            match result {
                Ok(_) => succeeded.push(instance),
                Err(cause) => self.recover_instance_failure(&instance.instance_id, &cause),
            }
        }
        succeeded
    }

    /// `refreshAfterUpdate`.
    pub(super) async fn refresh_after_update(
        self: &Arc<Self>,
        provider: &str,
        selected_instance_id: &str,
    ) -> Vec<Value> {
        self.services.model_manifest.force_refresh().await;
        let mut instances = self.services.instance_registry.list_instances();
        instances.retain(|instance| {
            instance.driver_kind == provider
                && (instance.enabled || instance.instance_id == selected_instance_id)
        });
        // Instances can share the replaced service, so none may invalidate before it restarts.
        let selected = instances
            .iter()
            .find(|instance| instance.instance_id == selected_instance_id);
        if let Some(after_update) = selected.and_then(|instance| instance.after_update.clone())
            && let Err(cause) = after_update().await
        {
            // The probe below reports what is running, so a failed hook needs no status of its
            // own.
            tracing::error!(
                instance_id = selected_instance_id,
                %cause,
                "provider post-update hook failed"
            );
        }
        // Accounts can share an installation, but discovery must use each instance's own
        // executable, environment, and credentials.
        let invalidations: Vec<_> = instances
            .iter()
            .map(|instance| self.invalidate_instance_caches(instance, true))
            .collect();
        join_all(invalidations).await;

        let listings: Vec<_> = instances
            .iter()
            .map(|instance| {
                let refresh_models = instance.refresh_models.clone();
                async move {
                    match refresh_models {
                        Some(refresh_models) => {
                            refresh_models().await.map_err(|cause| cause.to_string())
                        }
                        None => Ok(()),
                    }
                }
            })
            .collect();
        let listed = join_all(listings).await;
        let instances = self.recover_failed_instances(instances, listed);

        let probes: Vec<_> = instances
            .iter()
            .map(|instance| self.refresh_one_source(instance.clone(), true))
            .collect();
        let probed = join_all(probes).await;
        let mut instances = self.recover_failed_instances(instances, probed);
        // A replaced instance's cached row did not come from this pass's probe.
        instances.retain(|instance| self.is_current_instance(instance));
        let mut providers = self.providers();
        providers.retain(|candidate| {
            let key = snapshot_instance_key(candidate);
            instances.iter().any(|instance| instance.instance_id == key)
        });
        providers
    }

    /// `getProviderMaintenanceCapabilitiesForInstance`.
    pub(super) async fn get_provider_maintenance_capabilities_for_instance(
        &self,
        instance_id: &str,
        provider: &str,
        fresh: bool,
    ) -> ProviderMaintenanceCapabilities {
        // `live_subs` trails reconciliation and could run a retired instance's command; read the
        // registry.
        match self.services.instance_registry.get_instance(instance_id) {
            Some(instance) if instance.driver_kind == provider => {
                (instance.snapshot.resolve_maintenance)(fresh).await
            }
            _ => make_manual_provider_maintenance_capabilities(provider),
        }
    }

    /// Follows an instance's own snapshots and workspace reports until it is torn down.
    fn follow_instance(self: &Arc<Self>, instance: &ProviderInstance) {
        let mut changes = (instance.snapshot.stream_changes)();
        // Subscribe before the caller reads the snapshot, so a probe completing in between is
        // observed by at least one path. The first poll is what subscribes.
        let first = changes.next().now_or_never();
        let (registry, source) = (self.clone(), instance.clone());
        self.fork_in_scope(async move {
            let mut next = match first {
                Some(first) => first,
                None => changes.next().await,
            };
            while let Some(provider) = next {
                match correlate_snapshot_with_source(&source, provider) {
                    Ok(provider) => {
                        registry.sync_provider(provider, false).await;
                    }
                    Err(cause) => {
                        tracing::error!(cause, "provider snapshot stream ended");
                        return;
                    }
                }
                next = changes.next().await;
            }
        });
        if let Some(workspace_rescans) = &instance.workspace_rescans {
            let mut reports = workspace_rescans();
            let (rescans, instance) = (self.workspace_rescans.clone(), instance.clone());
            self.fork_in_scope(async move {
                while let Some(cwd) = reports.next().await {
                    if rescans.send((instance.clone(), cwd)).is_err() {
                        return;
                    }
                }
            });
        }
    }

    async fn read_added_instance(self: &Arc<Self>, instance: &ProviderInstance) {
        let provider = (instance.snapshot.get_snapshot)().await;
        // Boot shows the cached status until this instance's first check publishes a result.
        let is_boot_placeholder = self
            .awaiting_boot_instances
            .iter()
            .any(|awaiting| is_same_instance(awaiting, instance));
        if is_boot_placeholder && is_awaiting_first_check(instance).await {
            self.refresh_compatibility();
            return;
        }
        match correlate_snapshot_with_source(instance, provider) {
            Ok(provider) => {
                self.sync_provider(provider, false).await;
            }
            Err(cause) => tracing::error!(cause, "provider snapshot ignored"),
        }
    }

    /// A rename keeps the instance live, so its new label only arrives from a fresh read.
    async fn read_kept_instance(
        self: &Arc<Self>,
        instance: &ProviderInstance,
        previous: Option<&Value>,
    ) {
        // Its first check publishes the new label anyway; the placeholder must not replace the
        // cache.
        if is_awaiting_first_check(instance).await {
            return;
        }
        let provider = (instance.snapshot.get_snapshot)().await;
        let label = |key: &str| previous.and_then(|previous| text(previous, key));
        if label("displayName") != text(&provider, "displayName")
            || label("accentColor") != text(&provider, "accentColor")
        {
            self.sync_provider(provider, false).await;
        }
    }

    /// `syncLiveSources`, which is also `syncLiveSourcesAndContinue`: each instance logs its own
    /// failure, and nothing else here can fail.
    pub(super) async fn sync_live_sources_and_continue(self: &Arc<Self>) {
        let _permit = self.sync_semaphore.lock().await;
        let instances = self.services.instance_registry.list_instances();
        let unavailable_providers = self.services.instance_registry.list_unavailable();
        let known_instance_ids: HashSet<String> = instances
            .iter()
            .map(|instance| instance.instance_id.clone())
            .chain(
                unavailable_providers
                    .iter()
                    .map(|provider| snapshot_instance_key(provider).to_owned()),
            )
            .collect();
        let previous_subs = lock(&self.live_subs).clone();
        let (carried_over, newly_added): (Vec<_>, Vec<_>) =
            instances.into_iter().partition(|instance| {
                previous_subs
                    .iter()
                    .any(|previous| is_same_instance(previous, instance))
            });

        let has_id = |instances: &[ProviderInstance], key: &str| {
            instances.iter().any(|instance| instance.instance_id == key)
        };
        self.update_providers(|mut providers| {
            for provider in &mut providers {
                let key = snapshot_instance_key(provider);
                let is_rebuilt = has_id(&newly_added, key) && has_id(&previous_subs, key);
                if is_rebuilt && let Some(fields) = provider.as_object_mut() {
                    fields.shift_remove("workspaceSnapshots");
                }
            }
            providers
        });

        for instance in &newly_added {
            self.follow_instance(instance);
        }
        tokio::task::yield_now().await;

        let reads: Vec<_> = newly_added
            .iter()
            .map(|instance| self.read_added_instance(instance))
            .collect();
        join_all(reads).await;
        let published = self.providers();
        let reads: Vec<_> = carried_over
            .iter()
            .map(|instance| {
                let previous = published
                    .iter()
                    .find(|provider| snapshot_instance_key(provider) == instance.instance_id);
                self.read_kept_instance(instance, previous)
            })
            .collect();
        join_all(reads).await;
        let options = UpsertOptions {
            persist: false,
            replace: true,
            ..UpsertOptions::default()
        };
        self.upsert_providers(unavailable_providers, options).await;

        *lock(&self.live_subs) = carried_over.into_iter().chain(newly_added).collect();
        let is_known = |instance_id: &str| known_instance_ids.contains(instance_id);
        self.retain_providers(is_known);
        self.retain_maintenance_action_states(is_known);
    }
}
