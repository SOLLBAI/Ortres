#![allow(dead_code)]

//! Port of `apps/server/src/provider/ProviderRegistry.ts` lines 1–359: the service, snapshot
//! loading, workspace snapshots and the model merge. The snapshot merges work on a
//! `ServerProvider` as its JSON object. `recover_refresh_failure::layer` makes the service.

pub mod carry_saved_antigravity_account;
pub mod probe;
pub mod recover_refresh_failure;

use std::collections::{HashMap, HashSet};
use std::future::Future;

use futures::future::{BoxFuture, join_all};
use futures::stream::BoxStream;
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_snapshot::{ServerProvider, ServerProviderUpdateState};
use serde_json::{Map, Value, json};

use crate::settings_secret_value::SecretReference;

/// `ProviderMaintenanceActionKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderMaintenanceActionKind {
    Update,
}

/// The input of `refreshWorkspaceSnapshot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshWorkspaceSnapshotInput {
    pub instance_id: String,
    pub cwd: String,
    /// Directory the driver scans; the snapshot stays keyed by `cwd`. Defaults to `cwd`.
    pub scan_cwd: Option<String>,
    pub fresh: Option<bool>,
}

/// The input of `invalidateModelCaches`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InvalidateModelCachesInput {
    pub instance_id: Option<String>,
    pub cwd: Option<String>,
    pub fresh: Option<bool>,
}

/// The input of `setProviderMaintenanceActionState`.
#[derive(Debug, Clone)]
pub struct SetMaintenanceActionStateInput {
    pub instance_id: String,
    pub action: ProviderMaintenanceActionKind,
    pub state: Option<ServerProviderUpdateState>,
    pub target_version: Option<String>,
}

type Providers<'a> = BoxFuture<'a, Vec<ServerProvider>>;

/// The `ProviderRegistry` service.
pub trait ProviderRegistry: Send + Sync {
    fn get_providers(&self) -> Providers<'_>;
    fn refresh<'a>(&'a self, provider: Option<&'a str>) -> Providers<'a>;
    /// Unknown instance ids return the cached list without error.
    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> Providers<'a>;
    /// Re-reads secret-backed environments first, so a fixed secret applies without a restart.
    fn reload_secrets_and_refresh<'a>(&'a self, instance_id: Option<&'a str>) -> Providers<'a>;
    /// Rebuilds and re-checks enabled instances not yet found installed after the host
    /// environment changed. Drivers copy the environment when built, so only a rebuild sees a
    /// later PATH.
    fn rebuild_missing_and_refresh(&self) -> Providers<'_>;
    /// Rebuilds and refreshes only the instances that read a secret, with the value the caller
    /// just read.
    fn apply_secret_and_refresh<'a>(
        &'a self,
        reference: &'a SecretReference,
        value: &'a str,
    ) -> Providers<'a>;
    /// Only refreshed instances can verify an update; the published list still includes every
    /// row.
    fn refresh_after_update<'a>(
        &'a self,
        provider: &'a str,
        selected_instance_id: &'a str,
    ) -> Providers<'a>;
    fn refresh_workspace_snapshot(&self, input: RefreshWorkspaceSnapshotInput) -> Providers<'_>;
    /// Drop T3-owned model caches before an explicit model refresh. Pass the target of the
    /// refresh that follows. Background and ordinary refreshes keep their cache timers and must
    /// not call this.
    fn invalidate_model_caches(&self, input: InvalidateModelCachesInput) -> BoxFuture<'_, ()>;
    /// For an opened model picker: refetch a model manifest older than a few minutes. When it
    /// changed, recheck latest CLI versions and probe providers.
    fn refresh_model_catalog(&self) -> BoxFuture<'_, ()>;
    fn get_provider_maintenance_capabilities_for_instance<'a>(
        &'a self,
        instance_id: &'a str,
        provider: &'a str,
        fresh: Option<bool>,
    ) -> BoxFuture<'a, ProviderMaintenanceCapabilities>;
    fn set_provider_maintenance_action_state(
        &self,
        input: SetMaintenanceActionStateInput,
    ) -> Providers<'_>;
    fn stream_changes(&self) -> BoxStream<'static, Vec<ServerProvider>>;
}

/// `loadProviders`: every source's snapshot, read at once.
pub async fn load_providers<Source, Snapshot, Correlated>(
    provider_sources: &[Source],
    get_snapshot: impl Fn(&Source) -> Snapshot,
    correlate_snapshot_with_source: impl Fn(&Source, Snapshot::Output) -> Correlated,
) -> Vec<Correlated>
where
    Snapshot: Future,
{
    let get_snapshot = &get_snapshot;
    let correlate = &correlate_snapshot_with_source;
    join_all(provider_sources.iter().map(|source| {
        let snapshot = get_snapshot(source);
        async move { correlate(source, snapshot.await) }
    }))
    .await
}

/// `makeManualProviderMaintenanceCapabilities`: nothing to look up or run.
pub fn make_manual_provider_maintenance_capabilities(
    provider: &str,
) -> ProviderMaintenanceCapabilities {
    ProviderMaintenanceCapabilities {
        provider: provider.to_owned(),
        package_name: None,
        update: None,
        latest_version: None,
        lookup_latest_version: None,
        latest_version_cache_key: None,
        compare_versions: None,
        install_path: None,
        manual_command: None,
    }
}

const MAX_WORKSPACE_SNAPSHOTS_PER_PROVIDER: usize = 16;

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool) == Some(true)
}

fn has_model_capabilities(model: &Value) -> bool {
    model
        .pointer("/capabilities/optionDescriptors")
        .and_then(Value::as_array)
        .is_some_and(|descriptors| !descriptors.is_empty())
}

/// `dropProviderWorkspaceSnapshot`.
pub fn drop_provider_workspace_snapshot(mut provider: Value, cwd: &str) -> Value {
    if let Some(snapshots) = provider
        .get_mut("workspaceSnapshots")
        .and_then(Value::as_array_mut)
    {
        snapshots.retain(|snapshot| text(snapshot, "cwd") != Some(cwd));
    }
    provider
}

/// `upsertProviderWorkspaceSnapshot`; `scoped_snapshot` is a `ProviderWorkspaceSnapshot`.
pub fn upsert_provider_workspace_snapshot(
    mut provider: Value,
    cwd: &str,
    scoped_snapshot: &Value,
) -> Value {
    let previous = list(&provider, "workspaceSnapshots")
        .iter()
        .find(|snapshot| text(snapshot, "cwd") == Some(cwd));
    let option_descriptors = scoped_snapshot
        .get("optionDescriptors")
        .or_else(|| previous.and_then(|previous| previous.get("optionDescriptors")));
    let models = if flag(scoped_snapshot, "workspaceModelsPending") {
        previous.and_then(|previous| previous.get("models"))
    } else {
        scoped_snapshot.get("workspaceModels")
    };
    let slash_commands_pending = flag(scoped_snapshot, "slashCommandsPending");
    let slash_commands = slash_commands_pending
        .then(|| previous.and_then(|previous| previous.get("slashCommands")))
        .flatten()
        .or_else(|| scoped_snapshot.get("slashCommands"));
    let mut snapshot = Map::new();
    snapshot.insert("cwd".to_owned(), json!(cwd));
    let members = [
        ("checkedAt", scoped_snapshot.get("checkedAt")),
        ("slashCommands", slash_commands),
        ("skills", scoped_snapshot.get("skills")),
        ("optionDescriptors", option_descriptors),
        ("models", models),
    ];
    for (key, value) in members {
        if let Some(value) = value {
            snapshot.insert(key.to_owned(), value.clone());
        }
    }
    if slash_commands_pending {
        snapshot.insert("slashCommandsPending".to_owned(), json!(true));
    }
    if flag(scoped_snapshot, "workspaceModelsPending") {
        snapshot.insert("modelsPending".to_owned(), json!(true));
    }
    let mut snapshots: Vec<Value> = list(&provider, "workspaceSnapshots")
        .iter()
        .filter(|snapshot| text(snapshot, "cwd") != Some(cwd))
        .cloned()
        .collect();
    snapshots.push(Value::Object(snapshot));
    let excess = snapshots
        .len()
        .saturating_sub(MAX_WORKSPACE_SNAPSHOTS_PER_PROVIDER);
    snapshots.drain(..excess);
    if let Some(provider) = provider.as_object_mut() {
        provider.insert("workspaceSnapshots".to_owned(), Value::Array(snapshots));
    }
    provider
}

/// `shouldRetainMissingProviderModels`: whether the probe's model list can lack models the
/// provider still has.
pub fn should_retain_missing_provider_models(provider: &Value) -> bool {
    let driver = text(provider, "driver").unwrap_or_default();
    let status = text(provider, "status");
    let auth = provider.pointer("/auth/status").and_then(Value::as_str);
    let installed = flag(provider, "installed");
    let enabled = flag(provider, "enabled");
    match driver {
        // Pi auth becomes known only after inventory discovery: empty means unauthenticated;
        // failed/interactive discovery preserves unknown auth and cached models.
        "pi" | "omp" => {
            !(installed && matches!(status, Some("ready" | "warning")) && auth != Some("unknown"))
        }
        // Only completed ACP discovery provides nativeSessions and inventory; placeholder
        // probes cannot establish auth for agents without sign-in.
        "acpRegistry" => {
            !(installed && status == Some("ready") && provider.get("nativeSessions").is_some())
        }
        // Kiro is ready once `whoami` confirms the account, even when `--list-models` failed
        // and the snapshot fell back to the built-in list.
        "kiro" => true,
        // Claude Code keeps one gateway model cache per Claude home, for one base URL at a
        // time, so a ready probe can omit this instance's gateway models after another instance
        // or a terminal `claude` on a different gateway rewrote that cache.
        "claudeAgent" => true,
        "antigravity" | "codex" | "opencode" => {
            let is_antigravity = driver == "antigravity";
            let is_codex = driver == "codex";
            let is_open_code = driver == "opencode";
            if (is_antigravity || is_codex) && (!enabled || auth == Some("unauthenticated")) {
                return false;
            }
            // Antigravity's local health check does not authenticate or discover models.
            let is_pending_antigravity_authentication =
                is_antigravity && status == Some("warning") && auth == Some("unknown");
            let is_pending_initial_probe = enabled && !installed && status == Some("warning");
            // A cold OpenCode server can finish its probe as a warning before it lists any
            // models.
            let is_incomplete_installed_probe = installed
                && (status == Some("error")
                    || ((is_codex || is_open_code) && status == Some("warning")));
            is_pending_antigravity_authentication
                || is_pending_initial_probe
                || is_incomplete_installed_probe
        }
        // Any other driver must report ready only after a completed model listing, or opt out
        // above: a ready list is authoritative, and warning/error probes keep the old models.
        _ => !(installed && status == Some("ready")),
    }
}

/// `shouldRetainMissingOpenCodeMetadata`.
pub fn should_retain_missing_open_code_metadata(provider: &Value) -> bool {
    text(provider, "driver") == Some("opencode") && should_retain_missing_provider_models(provider)
}

fn slug(model: &Value) -> &str {
    text(model, "slug").unwrap_or_default()
}

fn is_custom(model: &Value) -> bool {
    flag(model, "isCustom")
}

fn with_member(mut model: Value, key: &str, value: Value) -> Value {
    if let Some(model) = model.as_object_mut() {
        model.insert(key.to_owned(), value);
    }
    model
}

/// `mergeProviderModels`.
pub fn merge_provider_models(
    provider: &Value,
    previous_models: &[Value],
    next_models: &[Value],
    replace_catalog: bool,
) -> Vec<Value> {
    let retain = !replace_catalog && should_retain_missing_provider_models(provider);
    let update_required_slugs: HashSet<&str> = list(provider, "updateRequiredModels")
        .iter()
        .map(slug)
        .collect();
    let unavailable_sub_providers: HashSet<&str> = list(provider, "subProviders")
        .iter()
        .filter(|sub| sub.get("unavailableReason").is_some())
        .filter_map(|sub| text(sub, "name"))
        .collect();
    let retainable: Vec<&Value> = previous_models
        .iter()
        .filter(|model| {
            !is_custom(model)
                && !update_required_slugs.contains(slug(model))
                && !unavailable_sub_providers
                    .contains(text(model, "subProvider").unwrap_or_default())
        })
        .collect();

    if retain && next_models.is_empty() && !retainable.is_empty() {
        return retainable.into_iter().cloned().collect();
    }

    let previous_by_slug: HashMap<&str, &Value> = previous_models
        .iter()
        .map(|model| (slug(model), model))
        .collect();
    let merged = next_models
        .iter()
        .map(|model| match previous_by_slug.get(slug(model)) {
            Some(previous)
                if !has_model_capabilities(model) && has_model_capabilities(previous) =>
            {
                with_member(
                    model.clone(),
                    "capabilities",
                    previous["capabilities"].clone(),
                )
            }
            _ => model.clone(),
        });
    let next_built_in: Vec<&Value> = next_models
        .iter()
        .filter(|model| !is_custom(model))
        .collect();
    let reconciled: Vec<Value> = if !retain
        && text(provider, "status") == Some("ready")
        && !next_built_in.is_empty()
    {
        let next_built_in_slugs: HashSet<&str> =
            next_built_in.iter().map(|model| slug(model)).collect();
        let next_built_in_aliases: HashSet<&str> = next_built_in
            .iter()
            .flat_map(|model| list(model, "aliases"))
            .filter_map(Value::as_str)
            .collect();
        let removed_built_in_slugs: HashSet<&str> = previous_models
            .iter()
            .filter(|model| {
                !is_custom(model)
                    && !next_built_in_slugs.contains(slug(model))
                    && !next_built_in_aliases.contains(slug(model))
            })
            .map(slug)
            .collect();
        merged
            .filter_map(|model| {
                if !is_custom(&model) {
                    return Some(model);
                }
                let id = slug(&model).to_owned();
                if next_built_in_aliases.contains(id.as_str()) {
                    return None;
                }
                let own = model
                    .get("unavailableReason")
                    .filter(|reason| !reason.is_null())
                    .cloned();
                if removed_built_in_slugs.contains(id.as_str()) {
                    let reason = own.unwrap_or_else(|| {
                        json!(format!(
                            "Model \"{id}\" is no longer offered by this provider. Choose a current model or update your custom models in Provider settings."
                        ))
                    });
                    return Some(with_member(model, "unavailableReason", reason));
                }
                let previous = previous_by_slug
                    .get(id.as_str())
                    .and_then(|previous| previous.get("unavailableReason"));
                Some(match (previous, model.get("unavailableReason")) {
                    (Some(previous), None) => {
                        let previous = previous.clone();
                        with_member(model, "unavailableReason", previous)
                    }
                    _ => model,
                })
            })
            .collect()
    } else {
        merged.collect()
    };
    if !retain {
        return reconciled;
    }
    let next_slugs: HashSet<&str> = next_models.iter().map(slug).collect();
    let kept = retainable
        .into_iter()
        .filter(|model| !next_slugs.contains(slug(model)))
        .cloned();
    reconciled.into_iter().chain(kept).collect()
}

#[cfg(test)]
mod registry_tests;
