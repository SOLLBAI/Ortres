#![allow(dead_code)]

//! Port of `apps/server/src/provider/ProviderRegistry.ts` lines 1266–1521: folder scans, the model
//! caches and the service itself.

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _, join_all};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_snapshot::ServerProvider;
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{oneshot, watch};

use super::carry_saved_antigravity_account::{
    Boot, Failure, ProviderRegistryServices, Registry, UpsertOptions, WorkspaceClaim, boot,
    decode_providers, is_same_instance, lock, snapshot_instance_key,
};
use super::{
    InvalidateModelCachesInput, ProviderRegistry, Providers, RefreshWorkspaceSnapshotInput,
    SetMaintenanceActionStateInput, drop_provider_workspace_snapshot, flag, list, text,
    upsert_provider_workspace_snapshot,
};
use crate::provider::provider_instance_registry::{ProviderInstance, Scope, SnapshotForCwd};
use crate::settings_secret_value::SecretReference;

/// `PROVIDER_WORKSPACE_SNAPSHOT_TTL_MS` (`packages/contracts/src/server.ts`).
pub const PROVIDER_WORKSPACE_SNAPSHOT_TTL_MS: i64 = 5 * 60_000;

/// `isProviderWorkspaceSnapshotCurrent`.
pub fn is_provider_workspace_snapshot_current(snapshot: &Value, now_ms: i64) -> bool {
    text(snapshot, "checkedAt")
        .and_then(date_parse)
        .is_some_and(|checked_at| now_ms - checked_at < PROVIDER_WORKSPACE_SNAPSHOT_TTL_MS)
}

/// `isProviderWorkspaceSnapshotPending`: a pending snapshot keeps what it found before and is
/// rescanned before its TTL.
pub fn is_provider_workspace_snapshot_pending(snapshot: &Value) -> bool {
    flag(snapshot, "slashCommandsPending") || flag(snapshot, "modelsPending")
}

fn workspace_snapshot_of<'a>(candidate: Option<&'a Value>, cwd: &str) -> Option<&'a Value> {
    list(candidate?, "workspaceSnapshots")
        .iter()
        .find(|snapshot| text(snapshot, "cwd") == Some(cwd))
}

/// Ends a scan's claim, also when the scan is cancelled.
struct ReleaseClaim {
    registry: Arc<Registry>,
    token: Arc<watch::Sender<bool>>,
}

impl Drop for ReleaseClaim {
    fn drop(&mut self) {
        lock(&self.registry.workspace_refreshes)
            .retain(|claim| !Arc::ptr_eq(&claim.token, &self.token));
        self.token.send_replace(true);
    }
}

async fn claim_released(token: &watch::Sender<bool>) {
    // Fails only once the sender is gone, and the caller holds it.
    let _ = token.subscribe().wait_for(|released| *released).await;
}

/// One folder scan, after its claim.
struct WorkspaceScan {
    input: RefreshWorkspaceSnapshotInput,
    instance: ProviderInstance,
    snapshot_for_cwd: SnapshotForCwd,
    token: Arc<watch::Sender<bool>>,
    scanned_from: Option<Value>,
    scanned_at: String,
    is_rescan: bool,
    held_before_wait: Option<Value>,
}

impl Registry {
    /// `recoverRefreshFailure`: logs the failure and keeps the cached providers.
    pub(super) fn recover_refresh_failure(
        &self,
        refreshed: Result<Vec<Value>, Failure>,
    ) -> Vec<Value> {
        refreshed.unwrap_or_else(|cause| {
            tracing::error!(
                cause,
                "provider registry refresh failed; preserving cached providers"
            );
            self.providers()
        })
    }

    fn running_scan(
        &self,
        instance: &ProviderInstance,
        cwd: &str,
    ) -> Option<Arc<watch::Sender<bool>>> {
        lock(&self.workspace_refreshes)
            .iter()
            .find(|claim| claim.cwd == cwd && is_same_instance(&claim.instance, instance))
            .map(|claim| claim.token.clone())
    }

    /// Claims `cwd` with `token`, or returns the scan that already runs there.
    fn claim_scan(
        &self,
        instance: &ProviderInstance,
        cwd: &str,
        fresh: bool,
        token: &Arc<watch::Sender<bool>>,
    ) -> Option<Arc<watch::Sender<bool>>> {
        let mut claims = lock(&self.workspace_refreshes);
        let running = claims
            .iter_mut()
            .find(|claim| claim.cwd == cwd && is_same_instance(&claim.instance, instance));
        match running {
            Some(running) if !fresh => return Some(running.token.clone()),
            Some(superseded) => superseded.token = token.clone(),
            None => claims.push(WorkspaceClaim {
                instance: instance.clone(),
                cwd: cwd.to_owned(),
                token: token.clone(),
            }),
        }
        None
    }

    /// `refreshWorkspaceSnapshot`. `rescan` is set by an instance's own report that its workspace
    /// skills changed.
    pub(super) async fn refresh_workspace_snapshot(
        self: &Arc<Self>,
        input: RefreshWorkspaceSnapshotInput,
        rescan: Option<&ProviderInstance>,
    ) -> Result<Vec<Value>, Failure> {
        let fresh = input.fresh == Some(true);
        // What clients saw before the awaited scan, which may already have published the change.
        let held_before_wait = rescan.and_then(|_| {
            let provider = self.find_provider(&input.instance_id);
            workspace_snapshot_of(provider.as_ref(), &input.cwd).cloned()
        });
        // A rescan waits for a running scan, which may have read files before the hook linked
        // them. Claims are read before snapshots: a scan publishes before it releases its claim.
        let running_scan = rescan.and_then(|instance| self.running_scan(instance, &input.cwd));
        if let Some(running_scan) = &running_scan {
            claim_released(running_scan).await;
        }
        if fresh {
            self.update_providers(|providers| {
                let drop_scan = |candidate: Value| {
                    if snapshot_instance_key(&candidate) == input.instance_id {
                        candidate
                    } else {
                        drop_provider_workspace_snapshot(candidate, &input.cwd)
                    }
                };
                providers.into_iter().map(drop_scan).collect()
            });
        }
        let providers = self.providers();
        let provider = providers
            .iter()
            .find(|candidate| snapshot_instance_key(candidate) == input.instance_id);
        let scanned_from = workspace_snapshot_of(provider, &input.cwd).cloned();
        let now_ms = (self.services.now_millis)();
        let is_current = |snapshot: &Value| {
            !is_provider_workspace_snapshot_pending(snapshot)
                && is_provider_workspace_snapshot_current(snapshot, now_ms)
        };
        if !provider.is_some_and(|provider| flag(provider, "enabled"))
            || (!fresh && rescan.is_none() && scanned_from.as_ref().is_some_and(is_current))
        {
            return Ok(providers);
        }
        // Use scan start for TTL, not checkedAt inherited from the machine health check.
        let scanned_at = crate::iso::format(now_ms as f64).ok_or("Invalid time value")?;
        let instance_registry = &self.services.instance_registry;
        let Some(instance) = instance_registry.get_instance(&input.instance_id) else {
            return Ok(providers);
        };
        let Some(snapshot_for_cwd) = instance.snapshot_for_cwd.clone() else {
            return Ok(providers);
        };
        // A report never enrolls a cwd nobody requested, nor outlives the instance that made it.
        if let Some(rescan) = rescan
            && (!is_same_instance(rescan, &instance)
                || (running_scan.is_none() && scanned_from.is_none()))
        {
            return Ok(providers);
        }

        // The claim and the fork happen without a wait between them, so the token is always
        // completed. The scan is detached so a disconnecting owner cannot cancel the result its
        // waiters depend on.
        let token = Arc::new(watch::Sender::new(false));
        if let Some(in_flight) = self.claim_scan(&instance, &input.cwd, fresh, &token) {
            // On-demand clients get the running scan's result only in this reply.
            claim_released(&in_flight).await;
            return Ok(self.providers());
        }
        let release = ReleaseClaim {
            registry: self.clone(),
            token: token.clone(),
        };
        let scan = WorkspaceScan {
            input,
            instance,
            snapshot_for_cwd,
            token,
            scanned_from,
            scanned_at,
            is_rescan: rescan.is_some(),
            held_before_wait,
        };
        let (done, scanned) = oneshot::channel();
        self.fork_in_scope(async move {
            let result = release.registry.run_scan(scan).await;
            drop(release);
            // Fails only when the caller has left.
            let _ = done.send(result);
        });
        scanned
            .await
            .unwrap_or_else(|_| Err("Workspace scan interrupted.".to_owned()))
    }

    async fn run_scan(self: &Arc<Self>, scan: WorkspaceScan) -> Result<Vec<Value>, Failure> {
        let WorkspaceScan {
            input,
            instance,
            snapshot_for_cwd,
            token,
            scanned_from,
            scanned_at,
            is_rescan,
            held_before_wait,
        } = scan;
        // A machine refresh can change this cwd's snapshot, so the scan publishes against the
        // result.
        let scan_base = if input.fresh == Some(true) {
            if let Some(invalidate_caches) = &instance.invalidate_caches {
                invalidate_caches().await;
            }
            self.refresh_instance(&input.instance_id).await?;
            let provider = self.find_provider(&input.instance_id);
            workspace_snapshot_of(provider.as_ref(), &input.cwd).cloned()
        } else {
            scanned_from
        };
        let scan_cwd = input.scan_cwd.as_deref().unwrap_or(&input.cwd);
        // Scans fail on error; returned inventory remains valid even when provider health reports
        // an error.
        let mut scoped_snapshot = snapshot_for_cwd(scan_cwd)
            .await
            .map_err(|error| error.to_string())?;
        if !self.is_current_instance(&instance) {
            return Ok(self.providers());
        }
        // Without driver command discovery, retain previous commands after failed health checks
        // and retry.
        let slash_commands_pending = scoped_snapshot
            .get("slashCommandsPending")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| text(&scoped_snapshot, "status") == Some("error"));
        scoped_snapshot["checkedAt"] = json!(scanned_at);
        scoped_snapshot["slashCommandsPending"] = json!(slash_commands_pending);
        self.update_providers(|providers| {
            // Read ownership inside the update so a newer claim cannot race publication.
            let owns_claim = lock(&self.workspace_refreshes)
                .iter()
                .any(|claim| Arc::ptr_eq(&claim.token, &token));
            if !owns_claim {
                return providers;
            }
            let publish_scan = |candidate: Value| {
                if snapshot_instance_key(&candidate) != input.instance_id
                    || workspace_snapshot_of(Some(&candidate), &input.cwd) != scan_base.as_ref()
                {
                    return candidate;
                }
                let mut scanned =
                    upsert_provider_workspace_snapshot(candidate, &input.cwd, &scoped_snapshot);
                // Clients keep fetched snapshots, so a changed rescan must tell them to fetch
                // again.
                let rescanned = workspace_snapshot_of(Some(&scanned), &input.cwd);
                let held = held_before_wait.as_ref().or(scan_base.as_ref());
                let differs = |key: &str| {
                    rescanned.and_then(|snapshot| snapshot.get(key))
                        != held.and_then(|snapshot| snapshot.get(key))
                };
                if is_rescan
                    && ["skills", "models", "slashCommands"]
                        .into_iter()
                        .any(differs)
                {
                    scanned["workspaceRescannedAt"] = json!(scanned_at);
                }
                scanned
            };
            providers.into_iter().map(publish_scan).collect()
        });
        Ok(self.providers())
    }

    /// `invalidateModelCaches`.
    async fn invalidate_model_caches(&self, input: InvalidateModelCachesInput) {
        self.services.model_manifest.force_refresh().await;
        // Instance and full refreshes resolve installer metadata fresh themselves; a cached
        // workspace refresh needs it resolved here.
        let fresh = input.instance_id.is_some() && input.cwd.is_some() && input.fresh != Some(true);
        let mut instances = self.services.instance_registry.list_instances();
        if let Some(target) = &input.instance_id {
            instances.retain(|instance| instance.instance_id == *target);
        }
        let invalidations: Vec<_> = instances
            .iter()
            .map(|instance| self.invalidate_instance_caches(instance, fresh))
            .collect();
        join_all(invalidations).await;
    }

    /// `refreshModelCatalog`.
    async fn refresh_model_catalog(self: &Arc<Self>) -> Result<(), Failure> {
        let manifest = self.services.model_manifest.refresh_on_demand().await;
        // The first pass can be one that started before the fetch, so allow one more.
        for _ in 0..2 {
            if *lock(&self.probed_manifest_updated_at) == manifest.updated_at {
                return Ok(());
            }
            // A new model usually ships with the CLI release that supports it.
            self.services.latest_versions.invalidate_all().await;
            self.refresh_all().await?;
        }
        Ok(())
    }
}

struct Service(Arc<Registry>);

impl Service {
    fn recover(&self, refreshed: Result<Vec<Value>, Failure>) -> Vec<ServerProvider> {
        decode_providers(&self.0.recover_refresh_failure(refreshed))
    }
}

impl ProviderRegistry for Service {
    fn get_providers(&self) -> Providers<'_> {
        async move { decode_providers(&self.0.providers()) }.boxed()
    }

    fn refresh<'a>(&'a self, provider: Option<&'a str>) -> Providers<'a> {
        async move { self.recover(self.0.refresh(provider).await) }.boxed()
    }

    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> Providers<'a> {
        async move { self.recover(self.0.refresh_instance(instance_id).await) }.boxed()
    }

    fn reload_secrets_and_refresh<'a>(&'a self, instance_id: Option<&'a str>) -> Providers<'a> {
        async move { self.recover(self.0.reload_secrets_and_refresh(instance_id).await) }.boxed()
    }

    fn rebuild_missing_and_refresh(&self) -> Providers<'_> {
        async move { decode_providers(&self.0.rebuild_missing_and_refresh().await) }.boxed()
    }

    fn apply_secret_and_refresh<'a>(
        &'a self,
        reference: &'a SecretReference,
        value: &'a str,
    ) -> Providers<'a> {
        async move { self.recover(self.0.apply_secret_and_refresh(reference, value).await) }.boxed()
    }

    fn refresh_after_update<'a>(
        &'a self,
        provider: &'a str,
        selected_instance_id: &'a str,
    ) -> Providers<'a> {
        async move {
            let refreshed = self
                .0
                .refresh_after_update(provider, selected_instance_id)
                .await;
            decode_providers(&refreshed)
        }
        .boxed()
    }

    fn refresh_workspace_snapshot(&self, input: RefreshWorkspaceSnapshotInput) -> Providers<'_> {
        async move { self.recover(self.0.refresh_workspace_snapshot(input, None).await) }.boxed()
    }

    fn invalidate_model_caches(&self, input: InvalidateModelCachesInput) -> BoxFuture<'_, ()> {
        self.0.invalidate_model_caches(input).boxed()
    }

    fn refresh_model_catalog(&self) -> BoxFuture<'_, ()> {
        async move {
            let refreshed = self.0.refresh_model_catalog().await;
            self.0
                .recover_refresh_failure(refreshed.map(|()| Vec::new()));
        }
        .boxed()
    }

    fn get_provider_maintenance_capabilities_for_instance<'a>(
        &'a self,
        instance_id: &'a str,
        provider: &'a str,
        fresh: Option<bool>,
    ) -> BoxFuture<'a, ProviderMaintenanceCapabilities> {
        self.0
            .get_provider_maintenance_capabilities_for_instance(
                instance_id,
                provider,
                fresh == Some(true),
            )
            .boxed()
    }

    fn set_provider_maintenance_action_state(
        &self,
        input: SetMaintenanceActionStateInput,
    ) -> Providers<'_> {
        async move {
            let providers = self.0.set_provider_maintenance_action_state(input).await;
            decode_providers(&providers)
        }
        .boxed()
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<ServerProvider>> {
        stream::unfold(self.0.subscribe(), |mut changes| async move {
            let providers = changes.recv().await?;
            Some((decode_providers(&providers), changes))
        })
        .boxed()
    }
}

/// `layer`. The registry runs until `scope` closes. Fails when a boot instance reports a snapshot
/// that is not its own.
pub async fn layer(
    services: ProviderRegistryServices,
    scope: &Scope,
) -> Result<Arc<dyn ProviderRegistry>, String> {
    let Boot {
        registry,
        completed,
        mut workspace_rescans,
    } = boot(services).await?;
    {
        let registry = registry.clone();
        scope
            .add_finalizer(move || async move { registry.close() })
            .await;
    }
    let options = UpsertOptions {
        publish: false,
        ..UpsertOptions::default()
    };
    registry.upsert_providers(completed, options).await;

    let mut instance_changes = registry.services.instance_registry.subscribe_changes();
    registry.sync_live_sources_and_continue().await;
    let changed = registry.clone();
    registry.fork_in_scope(async move {
        while !matches!(instance_changes.recv().await, Err(RecvError::Closed)) {
            changed.sync_live_sources_and_continue().await;
        }
    });
    let reported = registry.clone();
    registry.fork_in_scope(async move {
        while let Some((instance, cwd)) = workspace_rescans.recv().await {
            let input = RefreshWorkspaceSnapshotInput {
                instance_id: instance.instance_id.clone(),
                cwd,
                scan_cwd: None,
                fresh: None,
            };
            let rescanned = reported
                .refresh_workspace_snapshot(input, Some(&instance))
                .await;
            if let Err(cause) = rescanned {
                tracing::error!(cause, "workspace rescan failed");
            }
        }
    });
    Ok(Arc::new(Service(registry)))
}

#[cfg(test)]
#[path = "layer_tests.rs"]
mod layer_tests;
