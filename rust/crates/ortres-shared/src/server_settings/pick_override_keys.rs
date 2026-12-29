#![allow(dead_code)]

//! Port of `packages/shared/src/serverSettings.ts` lines 301–806 (part 2 of 2).
//!
//! Declarations: `pickOverrideKeys`, `mergeProjectSettingsOverridesPatch`,
//! `deriveLegacyProjectOverrides`, `projectAgentBrowserAccessOverrides`,
//! `projectAutoPullOverrides`, `projectScriptOverrides`,
//! `translateLegacyProjectOverridePatch`, `patchedIdleCompaction`,
//! `MAX_MODEL_USAGE_PER_PROVIDER`, `capModelUsagePerProvider`,
//! `applyServerSettingsPatch`, `resolveModelPreferences`,
//! `modelPreferencesMigrationPatch`. Depends on part 1 (#2119) and the
//! `Array` (#1942) port; `deepMerge` mirrors `Struct.ts`.
//!
//! `ServerSettings`/`ServerSettingsPatch`/`ProjectSettingsOverrides` are not
//! generated into `ortres-types` yet, so settings are modelled as JSON objects
//! (`serde_json::Map`), matching the TS merge semantics field-for-field.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use crate::background_activity_settings::{
    BackgroundActivityOverrides, BackgroundActivityProfile, BackgroundActivityProfileSelection,
    BackgroundActivitySettings, DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL,
    DEFAULT_BACKGROUND_ACTIVITY_PROFILE, DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
    ResolvedBackgroundActivitySettings, ServerSettings, get_background_activity_base_profile,
    normalize_background_activity_settings, normalize_server_background_activity_settings,
    resolve_background_activity_settings, resolve_server_background_activity_settings,
};
use crate::js_text::js_trim;
use crate::project_settings::PROJECT_SCOPED_SERVER_SETTING_KEYS;

/// `knownProjectOverrideKeys = new Set(Object.keys(ProjectSettingsOverrides.fields))`.
fn is_known_project_override_key(key: &str) -> bool {
    key == "providerInstances" || PROJECT_SCOPED_SERVER_SETTING_KEYS.contains(&key)
}

/// `pickOverrideKeys(entry, known)`: keep only known keys (`known=true`) or
/// only unknown keys (`known=false`).
pub fn pick_override_keys(entry: Option<&Map<String, Value>>, known: bool) -> Map<String, Value> {
    entry
        .map(|entry| {
            entry
                .iter()
                .filter(|(key, _)| is_known_project_override_key(key) == known)
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Older clients omit `providerInstances` during whole-entry replacement; preserve it to avoid wiping overrides.
pub fn merge_project_settings_overrides_patch(
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Map<String, Value> {
    let mut next: Map<String, Value> = current.clone();
    for (project_id, entry) in patch {
        if entry.is_null() {
            next.shift_remove(project_id);
            continue;
        }
        let Some(entry_object) = entry.as_object() else {
            continue;
        };
        let current_entry = current.get(project_id).and_then(Value::as_object);
        let stored_provider_instances = current_entry.and_then(|e| e.get("providerInstances"));
        let mut merged = pick_override_keys(current_entry, false);
        merged.extend(pick_override_keys(Some(entry_object), true));
        if !entry_object.contains_key("providerInstances")
            && let Some(stored) = stored_provider_instances
        {
            merged.insert("providerInstances".to_string(), stored.clone());
        }
        next.insert(project_id.clone(), Value::Object(merged));
    }
    next
}

/// `deriveLegacyProjectOverrides`: projects the canonical per-project overrides
/// onto the legacy flat maps.
pub fn derive_legacy_project_overrides(
    settings: &Map<String, Value>,
) -> (Map<String, Value>, Map<String, Value>, Map<String, Value>) {
    let mut browser_access: Map<String, Value> = Map::new();
    let mut auto_pull: Map<String, Value> = Map::new();
    let mut scripts: Map<String, Value> = Map::new();
    if let Some(overrides) = settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
    {
        for (project_id, entry) in overrides {
            let Some(entry) = entry.as_object() else {
                continue;
            };
            if let Some(value) = entry.get("enableAgentBrowserAccess") {
                browser_access.insert(project_id.clone(), value.clone());
            }
            if let Some(value) = entry.get("defaultAutoPull") {
                auto_pull.insert(project_id.clone(), value.clone());
            }
            if let Some(value) = entry.get("defaultProjectScripts") {
                scripts.insert(project_id.clone(), value.clone());
            }
        }
    }
    (browser_access, auto_pull, scripts)
}

/// `{ ...settings, ...deriveLegacyProjectOverrides(settings) }`.
pub fn normalize_legacy_project_overrides(settings: &mut Map<String, Value>) {
    let (browser, auto_pull, scripts) = derive_legacy_project_overrides(settings);
    for (key, overrides) in [
        ("projectAgentBrowserAccessOverrides", browser),
        ("projectAutoPullOverrides", auto_pull),
        ("projectScriptOverrides", scripts),
    ] {
        settings.insert(key.to_string(), Value::Object(overrides));
    }
}

const LEGACY_PROJECT_OVERRIDE_KEYS: [(&str, &str); 3] = [
    (
        "projectAgentBrowserAccessOverrides",
        "enableAgentBrowserAccess",
    ),
    ("projectAutoPullOverrides", "defaultAutoPull"),
    ("projectScriptOverrides", "defaultProjectScripts"),
];

fn translate_legacy_project_override_patch(
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Map<String, Value> {
    let has_legacy = LEGACY_PROJECT_OVERRIDE_KEYS
        .iter()
        .any(|(legacy_key, _)| patch.contains_key(*legacy_key));
    if !has_legacy {
        return patch.clone();
    }
    let mut rest: Map<String, Value> = patch.clone();
    for (legacy_key, _) in LEGACY_PROJECT_OVERRIDE_KEYS {
        rest.shift_remove(legacy_key);
    }
    let current_entries = current
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let rest_entries = rest
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut entries: Map<String, Value> = rest_entries
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    // Canonical entries outrank legacy maps, including deliberately omitted keys.
    let canonical_project_ids: HashSet<String> = rest_entries.keys().cloned().collect();
    for (legacy_key, canonical_key) in LEGACY_PROJECT_OVERRIDE_KEYS {
        let Some(legacy_map) = patch.get(legacy_key).and_then(Value::as_object) else {
            continue;
        };
        for (project_id, value) in legacy_map {
            if canonical_project_ids.contains(project_id) {
                continue;
            }
            let base = entries
                .get(project_id)
                .filter(|v| !v.is_null())
                .and_then(Value::as_object)
                .cloned()
                .or_else(|| {
                    current_entries
                        .get(project_id)
                        .and_then(Value::as_object)
                        .cloned()
                })
                .unwrap_or_default();
            let mut entry = base;
            if value.is_null() {
                entry.shift_remove(canonical_key);
            } else {
                entry.insert(canonical_key.to_string(), value.clone());
            }
            if entry.is_empty() {
                entries.insert(project_id.clone(), Value::Null);
            } else {
                entries.insert(project_id.clone(), Value::Object(entry));
            }
        }
    }
    rest.insert(
        "projectSettingsOverrides".to_string(),
        Value::Object(entries),
    );
    rest
}

/// `globalIdleCompaction`: the stored mode, else the one the legacy switch stands for.
pub fn global_idle_compaction(current: &Map<String, Value>) -> String {
    let mode = current
        .get("idleCompaction")
        .and_then(Value::as_str)
        .or_else(|| current.get("compactIdleThreads").and_then(Value::as_str));
    if let Some(mode) = mode {
        return mode.to_string();
    }
    if current.get("compactIdleThreads") == Some(&Value::Bool(true)) {
        "beforeCacheExpires".to_string()
    } else {
        "onReturn".to_string()
    }
}

/// `withIdleCompaction(settings, globalIdleCompaction(settings))`.
pub fn normalize_idle_compaction(settings: &mut Map<String, Value>) {
    let mode = global_idle_compaction(settings);
    set_idle_compaction(settings, &mode);
}

/// `withIdleCompaction`.
fn set_idle_compaction(settings: &mut Map<String, Value>, mode: &str) {
    settings.insert("idleCompaction".to_string(), Value::from(mode));
    settings.insert(
        "compactIdleThreads".to_string(),
        Value::Bool(mode == "beforeCacheExpires"),
    );
}

/// A client from before `idleCompaction` patches the old boolean switch. Turning
/// it off keeps "Never" rather than reverting to the default.
fn patched_idle_compaction(current: &Map<String, Value>, patch: &Map<String, Value>) -> String {
    if let Some(mode) = patch.get("idleCompaction").and_then(Value::as_str) {
        return mode.to_string();
    }
    let Some(legacy) = patch.get("compactIdleThreads") else {
        return global_idle_compaction(current);
    };
    if let Some(mode) = legacy.as_str() {
        return mode.to_string();
    }
    if legacy.as_bool() == Some(true) {
        return "beforeCacheExpires".to_string();
    }
    if global_idle_compaction(current) == "off" {
        "off".to_string()
    } else {
        "onReturn".to_string()
    }
}

/// Bound each harness's tally; the picker only ever shows five, so older rows are noise.
pub const MAX_MODEL_USAGE_PER_PROVIDER: usize = 25;

#[derive(Debug, Clone, PartialEq)]
struct ModelUsageEntry {
    provider: String,
    model: String,
    count: f64,
    last_used_at: f64,
}

fn model_usage_entry(value: &Value) -> ModelUsageEntry {
    ModelUsageEntry {
        provider: value
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        model: value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        count: value.get("count").and_then(Value::as_f64).unwrap_or(0.0),
        last_used_at: value
            .get("lastUsedAt")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    }
}

fn cap_model_usage_per_provider(usage: &[Value]) -> Vec<Value> {
    let key_of = |entry: &ModelUsageEntry| format!("{}\u{0}{}", entry.provider, entry.model);
    let mut by_provider: BTreeMap<String, Vec<ModelUsageEntry>> = BTreeMap::new();
    for item in usage {
        let entry = model_usage_entry(item);
        by_provider
            .entry(entry.provider.clone())
            .or_default()
            .push(entry);
    }
    let mut dropped: HashSet<String> = HashSet::new();
    for list in by_provider.values() {
        if list.len() <= MAX_MODEL_USAGE_PER_PROVIDER {
            continue;
        }
        let mut ranked: Vec<&ModelUsageEntry> = list.iter().collect();
        ranked.sort_by(|a, b| {
            b.count
                .partial_cmp(&a.count)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.last_used_at
                        .partial_cmp(&a.last_used_at)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        for entry in ranked.iter().skip(MAX_MODEL_USAGE_PER_PROVIDER) {
            dropped.insert(key_of(entry));
        }
    }
    // Keep the caller's order; only the surplus entries are removed.
    if dropped.is_empty() {
        usage.to_vec()
    } else {
        usage
            .iter()
            .filter(|item| !dropped.contains(&key_of(&model_usage_entry(item))))
            .cloned()
            .collect()
    }
}

/// `deepMerge` from `Struct.ts`: patch wins scalar-wise, plain objects merge
/// recursively, arrays replace.
fn deep_merge(base: &Value, patch: &Value) -> Value {
    match (base, patch) {
        (Value::Object(base_object), Value::Object(patch_object)) => {
            let mut merged = base_object.clone();
            for (key, patch_value) in patch_object {
                let next = match merged.get(key) {
                    Some(base_value) => deep_merge(base_value, patch_value),
                    None => patch_value.clone(),
                };
                merged.insert(key.clone(), next);
            }
            Value::Object(merged)
        }
        (_, patch_value) => patch_value.clone(),
    }
}

fn merge_settings_entries(
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Map<String, Value> {
    let mut next = current.clone();
    for (id, config) in patch {
        if config.is_null() {
            next.shift_remove(id);
        } else {
            next.insert(id.clone(), config.clone());
        }
    }
    next
}

/// Secret persistence keys tokens by trimmed, lowercased host, so merge on the same key.
fn by_host(tokens: Option<&Value>) -> Map<String, Value> {
    tokens
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .map(|(host, token)| (js_trim(host).to_lowercase(), token.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// `ModelPreferences` resolution with legacy migration fallback.
pub fn resolve_model_preferences(
    settings: &Map<String, Value>,
    legacy: &Map<String, Value>,
) -> Map<String, Value> {
    let favorites = settings
        .get("favorites")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| legacy.get("favorites").cloned())
        .unwrap_or_else(|| Value::Array(Vec::new()));
    let preferences = settings
        .get("providerModelPreferences")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| legacy.get("providerModelPreferences").cloned())
        .unwrap_or_else(|| Value::Object(Map::new()));
    Map::from_iter([
        ("favorites".to_string(), favorites),
        ("providerModelPreferences".to_string(), preferences),
    ])
}

/// Empty legacy values do not claim ownership before another client can migrate its saved list.
pub fn model_preferences_migration_patch(
    settings: &Map<String, Value>,
    legacy: &Map<String, Value>,
) -> Option<Map<String, Value>> {
    let favorites = if settings.get("favorites") == Some(&Value::Null)
        && legacy
            .get("favorites")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
    {
        legacy.get("favorites").cloned()
    } else {
        None
    };
    let preferences = if settings.get("providerModelPreferences") == Some(&Value::Null)
        && legacy
            .get("providerModelPreferences")
            .and_then(Value::as_object)
            .is_some_and(|object| !object.is_empty())
    {
        legacy.get("providerModelPreferences").cloned()
    } else {
        None
    };
    if favorites.is_none() && preferences.is_none() {
        return None;
    }
    let mut migration: Map<String, Value> = Map::new();
    if let Some(favorites) = favorites {
        migration.insert("favorites".to_string(), favorites);
    }
    if let Some(preferences) = preferences {
        migration.insert("providerModelPreferences".to_string(), preferences);
    }
    Some(Map::from_iter([(
        "migrateModelPreferences".to_string(),
        Value::Object(migration),
    )]))
}

/// The patch keys `applyServerSettingsPatch` takes out of `patchForMerge` and applies by hand.
const KEYS_LEFT_OUT_OF_MERGE: [&str; 23] = [
    "migrateModelPreferences",
    "setModelFavorites",
    "setModelsHidden",
    "setProviderModelOrder",
    "providerModelPreferences",
    "recordModelUsage",
    "resetModelUsage",
    "automaticGitFetchInterval",
    "providerHealthRefreshInterval",
    "backgroundActivityProfile",
    "backgroundActivity",
    "worktreeCleanup",
    "usageLimitSources",
    "inferenceServers",
    "textGenerators",
    "secretProviders",
    "sourceControlHosts",
    "usagePriceOverrides",
    "usageModelAliases",
    "projectSettingsOverrides",
    "projectAgentBrowserAccessOverrides",
    "projectAutoPullOverrides",
    "projectScriptOverrides",
];

/// The machine's `worktreeCleanup`: a partial custom patch starts from the storage cleanup rules,
/// then the custom rules already saved.
fn merge_worktree_cleanup(
    next: &Map<String, Value>,
    current: &Map<String, Value>,
    patch: &Value,
) -> Value {
    let is_custom = |policy: &Value| policy.get("mode").and_then(Value::as_str) == Some("custom");
    if !is_custom(patch) {
        return patch.clone();
    }
    let mut rules: Map<String, Value> = Map::new();
    if let Some(storage) = next.get("storageCleanup") {
        for key in [
            "worktreeKeepWhen",
            "worktreeAfterDays",
            "worktreeSettledAfterDays",
            "worktreeOnMerge",
            "worktreeOnDelete",
            "worktreeUnchanged",
        ] {
            if let Some(value) = storage.get(key) {
                rules.insert(key.to_string(), value.clone());
            }
        }
    }
    let saved = current
        .get("worktreeCleanup")
        .filter(|policy| is_custom(policy));
    for source in [saved, Some(patch)].into_iter().flatten() {
        if let Some(source) = source.get("rules").and_then(Value::as_object) {
            rules.extend(source.clone());
        }
    }
    serde_json::json!({ "mode": "custom", "rules": rules })
}

pub fn apply_server_settings_patch(
    current: &Map<String, Value>,
    raw_patch: &Map<String, Value>,
) -> Map<String, Value> {
    let patch = translate_legacy_project_override_patch(current, raw_patch);
    let mut patch_for_merge = patch.clone();
    patch_for_merge.retain(|key, _| !KEYS_LEFT_OUT_OF_MERGE.contains(&key.as_str()));
    let mut next = deep_merge(
        &Value::Object(current.clone()),
        &Value::Object(patch_for_merge),
    )
    .as_object()
    .cloned()
    .unwrap_or_default();

    if let Some(cleanup_patch) = patch.get("worktreeCleanup") {
        let cleanup = merge_worktree_cleanup(&next, current, cleanup_patch);
        next.insert("worktreeCleanup".to_string(), cleanup);
    }

    // Favorites: patch list, then migration, then per-change upserts/removals.
    let initial_favorites: Option<Vec<Value>> = patch
        .get("favorites")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| current.get("favorites").cloned().filter(|v| !v.is_null()))
        .or_else(|| {
            patch
                .get("migrateModelPreferences")
                .and_then(|m| m.get("favorites"))
                .cloned()
        })
        .and_then(|v| v.as_array().cloned());
    let mut favorites: Vec<Value> = initial_favorites.clone().unwrap_or_default();
    if let Some(changes) = patch.get("setModelFavorites").and_then(Value::as_array) {
        for change in changes {
            let Some(change) = change.as_object() else {
                continue;
            };
            let provider = change.get("provider").and_then(Value::as_str).unwrap_or("");
            let model = change.get("model").and_then(Value::as_str).unwrap_or("");
            let matches = |favorite: &Value| {
                favorite.get("provider").and_then(Value::as_str) == Some(provider)
                    && favorite.get("model").and_then(Value::as_str) == Some(model)
            };
            if change.get("favorite").and_then(Value::as_bool) == Some(true) {
                if !favorites.iter().any(&matches) {
                    favorites.push(serde_json::json!({ "provider": provider, "model": model }));
                }
            } else {
                favorites.retain(|favorite| !matches(favorite));
            }
        }
        next.insert("favorites".to_string(), Value::Array(favorites));
    } else if let Some(initial) = initial_favorites {
        next.insert("favorites".to_string(), Value::Array(initial));
    }

    // Model usage: reset, record (count + stamp, capped per provider).
    let mut usage: Vec<Value> =
        if patch.get("resetModelUsage").and_then(Value::as_bool) == Some(true) {
            Vec::new()
        } else {
            current
                .get("modelUsage")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
    if let Some(record) = patch.get("recordModelUsage").and_then(Value::as_object) {
        let provider = record
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let model = record
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let last_used_at = record
            .get("lastUsedAt")
            .filter(|value| value.is_number())
            .cloned()
            .unwrap_or_else(|| serde_json::json!(0));
        if let Some(existing) = usage.iter_mut().find(|entry| {
            entry.get("provider").and_then(Value::as_str) == Some(provider.as_str())
                && entry.get("model").and_then(Value::as_str) == Some(model.as_str())
        }) {
            let count = match existing.get("count") {
                Some(value) if value.is_i64() => serde_json::json!(value.as_i64().unwrap_or(0) + 1),
                Some(value) => serde_json::json!(value.as_f64().unwrap_or(0.0) + 1.0),
                None => serde_json::json!(1),
            };
            if let Some(object) = existing.as_object_mut() {
                object.insert("count".to_string(), count);
                object.insert("lastUsedAt".to_string(), serde_json::json!(last_used_at));
            }
        } else {
            usage.push(serde_json::json!({
                "provider": provider,
                "model": model,
                "count": 1,
                "lastUsedAt": last_used_at,
            }));
        }
        usage = cap_model_usage_per_provider(&usage);
    }
    next.insert("modelUsage".to_string(), Value::Array(usage));

    // Provider model preferences: hidden-model and order edits.
    next = apply_model_preferences(&mut next, current, &patch);

    // Per-entry replacements (null removes).
    for key in [
        "usageLimitSources",
        "inferenceServers",
        "textGenerators",
        "secretProviders",
        "usagePriceOverrides",
        "usageModelAliases",
    ] {
        if let Some(patch_entries) = patch.get(key).and_then(Value::as_object)
            && let Some(current_entries) = current.get(key).and_then(Value::as_object)
        {
            next.insert(
                key.to_string(),
                Value::Object(merge_settings_entries(current_entries, patch_entries)),
            );
        }
    }

    // Project overrides with entry replacement + empty-entry pruning.
    if let Some(overrides_patch) = patch
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
    {
        let current_overrides = current
            .get("projectSettingsOverrides")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let merged = merge_project_settings_overrides_patch(&current_overrides, overrides_patch);
        let pruned: Map<String, Value> = merged
            .into_iter()
            .filter(|(_, entry)| entry.as_object().is_some_and(|object| !object.is_empty()))
            .collect();
        next.insert(
            "projectSettingsOverrides".to_string(),
            Value::Object(pruned),
        );
    }

    // Source-control hosts: per-host field replacement, token maps merged by host.
    if let Some(hosts_patch) = patch.get("sourceControlHosts").and_then(Value::as_object) {
        let current_hosts = current
            .get("sourceControlHosts")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut hosts = current_hosts.clone();
        for (kind, fields) in hosts_patch {
            let Some(fields) = fields.as_object() else {
                continue;
            };
            let saved = current_hosts.get(kind).and_then(Value::as_object).cloned();
            let mut merged = saved.clone().unwrap_or_default();
            for (field, value) in fields {
                merged.insert(field.clone(), value.clone());
            }
            if let Some(tokens) = fields.get("tokens").and_then(Value::as_object)
                && !tokens.is_empty()
            {
                let mut merged_tokens = by_host(saved.as_ref().and_then(|s| s.get("tokens")));
                merged_tokens.extend(by_host(fields.get("tokens")));
                merged.insert("tokens".to_string(), Value::Object(merged_tokens));
            }
            hosts.insert(kind.clone(), Value::Object(merged));
        }
        next.insert("sourceControlHosts".to_string(), Value::Object(hosts));
    }

    // Entry replacements that deepMerge must not blur.
    for key in [
        "providerInstances",
        "defaultModelSelection",
        "fallbackModelSelection",
        "speechPostProcessingModelSelection",
        "defaultProjectScripts",
        "sourceControlWriterModelSelection",
        "reviewGuideModelSelection",
    ] {
        if let Some(value) = patch.get(key) {
            next.insert(key.to_string(), value.clone());
        }
    }

    // Worktrees directory history.
    if let Some(directory) = patch.get("worktreesDirectory").and_then(Value::as_str)
        && Some(directory) != current.get("worktreesDirectory").and_then(Value::as_str)
    {
        let mut previous: Vec<Value> = current
            .get("previousWorktreesDirectories")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|item| item.as_str() != Some(directory))
            .collect();
        if let Some(old) = current.get("worktreesDirectory").and_then(Value::as_str)
            && !old.is_empty()
            && !previous.iter().any(|item| item.as_str() == Some(old))
        {
            previous.push(Value::String(old.to_string()));
        }
        next.insert(
            "previousWorktreesDirectories".to_string(),
            Value::Array(previous),
        );
    }

    // Background activity + legacy interval aliases (resolved values win).
    apply_background_activity(&mut next, current, &patch);

    let idle_mode = patched_idle_compaction(current, &patch);
    set_idle_compaction(&mut next, &idle_mode);

    // Legacy project-override mirrors derived from the canonical entries.
    normalize_legacy_project_overrides(&mut next);

    // Text generation selection: replace or merge options by id.
    if let Some(selection_patch) = patch
        .get("textGenerationModelSelection")
        .and_then(Value::as_object)
    {
        let explicit = patch
            .get("textGenerationModelSelectionExplicit")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let current_selection = current
            .get("textGenerationModelSelection")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let instance_id = selection_patch
            .get("instanceId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                current_selection
                    .get("instanceId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let model = selection_patch
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                current_selection
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let replace =
            selection_patch.contains_key("instanceId") || selection_patch.contains_key("model");
        let options = if replace {
            selection_patch.get("options").cloned()
        } else {
            merge_model_selection_options(
                current_selection.get("options"),
                selection_patch.get("options"),
            )
        };
        let mut selection: Map<String, Value> = Map::from_iter([
            ("instanceId".to_string(), Value::String(instance_id)),
            ("model".to_string(), Value::String(model)),
        ]);
        // `createModelSelection`.
        if let Some(options) = options.filter(|options| {
            options
                .as_array()
                .is_some_and(|options| !options.is_empty())
        }) {
            selection.insert("options".to_string(), options);
        }
        next.insert(
            "textGenerationModelSelection".to_string(),
            Value::Object(selection),
        );
        next.insert(
            "textGenerationModelSelectionExplicit".to_string(),
            Value::Bool(explicit),
        );
    }

    next
}

fn apply_model_preferences(
    next: &mut Map<String, Value>,
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
) -> Map<String, Value> {
    let mut preferences: Option<Map<String, Value>> = patch
        .get("providerModelPreferences")
        .and_then(Value::as_object)
        .cloned()
        .or_else(|| {
            current
                .get("providerModelPreferences")
                .and_then(Value::as_object)
                .cloned()
        })
        .or_else(|| {
            patch
                .get("migrateModelPreferences")
                .and_then(|m| m.get("providerModelPreferences"))
                .and_then(Value::as_object)
                .cloned()
        });
    if let Some(changes) = patch.get("setModelsHidden").and_then(Value::as_array)
        && !changes.is_empty()
    {
        let mut updated = preferences.clone().unwrap_or_default();
        for change in changes {
            let Some(change) = change.as_object() else {
                continue;
            };
            let provider = change
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let model = change
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut provider_prefs = updated
                .get(&provider)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_else(|| {
                    Map::from_iter([
                        ("hiddenModels".to_string(), Value::Array(Vec::new())),
                        ("modelOrder".to_string(), Value::Array(Vec::new())),
                    ])
                });
            let mut hidden: Vec<Value> = provider_prefs
                .get("hiddenModels")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|item| item.as_str() != Some(model.as_str()))
                .collect();
            if change.get("hidden").and_then(Value::as_bool) == Some(true) {
                hidden.push(Value::String(model.clone()));
            }
            provider_prefs.insert("hiddenModels".to_string(), Value::Array(hidden));
            updated.insert(provider.clone(), Value::Object(provider_prefs));
        }
        preferences = Some(updated);
    }
    if let Some(order) = patch
        .get("setProviderModelOrder")
        .and_then(Value::as_object)
    {
        let provider = order
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let mut updated = preferences.clone().unwrap_or_default();
        let mut provider_prefs = updated
            .get(&provider)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(|| {
                Map::from_iter([
                    ("hiddenModels".to_string(), Value::Array(Vec::new())),
                    ("modelOrder".to_string(), Value::Array(Vec::new())),
                ])
            });
        provider_prefs.insert(
            "modelOrder".to_string(),
            order
                .get("modelOrder")
                .cloned()
                .unwrap_or(Value::Array(Vec::new())),
        );
        updated.insert(provider, Value::Object(provider_prefs));
        preferences = Some(updated);
    }
    if let Some(preferences) = preferences {
        next.insert(
            "providerModelPreferences".to_string(),
            Value::Object(preferences),
        );
    }
    next.clone()
}

fn merge_model_selection_options(current: Option<&Value>, patch: Option<&Value>) -> Option<Value> {
    let Some(patch_items) = patch.and_then(Value::as_array) else {
        return current.cloned();
    };
    if patch_items.is_empty() {
        return None;
    }
    let mut merged: BTreeMap<String, Value> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    if let Some(current_items) = current.and_then(Value::as_array) {
        for item in current_items {
            if let (Some(id), Some(value)) =
                (item.get("id").and_then(Value::as_str), item.get("value"))
            {
                if !merged.contains_key(id) {
                    order.push(id.to_string());
                }
                merged.insert(id.to_string(), value.clone());
            }
        }
    }
    for item in patch_items {
        if let (Some(id), Some(value)) = (item.get("id").and_then(Value::as_str), item.get("value"))
        {
            if !merged.contains_key(id) {
                order.push(id.to_string());
            }
            merged.insert(id.to_string(), value.clone());
        }
    }
    Some(Value::Array(
        order
            .iter()
            .map(|id| serde_json::json!({ "id": id, "value": merged[id] }))
            .collect(),
    ))
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// Milliseconds as JavaScript writes them, so `1.0` is `1`.
fn millis(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

fn read_profile(value: Option<&Value>) -> Option<BackgroundActivityProfile> {
    match value?.as_str()? {
        "balanced" => Some(BackgroundActivityProfile::Balanced),
        "performance" => Some(BackgroundActivityProfile::Performance),
        "battery-saver" => Some(BackgroundActivityProfile::BatterySaver),
        _ => None,
    }
}

fn profile_name(profile: BackgroundActivityProfile) -> &'static str {
    match profile {
        BackgroundActivityProfile::Balanced => "balanced",
        BackgroundActivityProfile::Performance => "performance",
        BackgroundActivityProfile::BatterySaver => "battery-saver",
    }
}

fn read_selection(value: Option<&Value>) -> BackgroundActivityProfileSelection {
    if value.and_then(Value::as_str) == Some("custom") {
        return BackgroundActivityProfileSelection::Custom;
    }
    selection(read_profile(value).unwrap_or(DEFAULT_BACKGROUND_ACTIVITY_PROFILE))
}

fn selection(profile: BackgroundActivityProfile) -> BackgroundActivityProfileSelection {
    match profile {
        BackgroundActivityProfile::Balanced => BackgroundActivityProfileSelection::Balanced,
        BackgroundActivityProfile::Performance => BackgroundActivityProfileSelection::Performance,
        BackgroundActivityProfile::BatterySaver => BackgroundActivityProfileSelection::BatterySaver,
    }
}

fn read_overrides(value: Option<&Value>) -> BackgroundActivityOverrides {
    let interval = |key: &str| value?.get(key)?.as_f64();
    let flag = |key: &str| value?.get(key)?.as_bool();
    BackgroundActivityOverrides {
        automatic_git_fetch_interval: interval("automaticGitFetchInterval"),
        provider_health_refresh_interval: interval("providerHealthRefreshInterval"),
        host_power_monitor_active_interval: interval("hostPowerMonitorActiveInterval"),
        host_power_monitor_idle_interval: interval("hostPowerMonitorIdleInterval"),
        pause_when_host_locked: flag("pauseWhenHostLocked"),
        pause_when_host_low_power: flag("pauseWhenHostLowPower"),
        pause_when_client_low_power: flag("pauseWhenClientLowPower"),
        pause_when_on_battery: flag("pauseWhenOnBattery"),
    }
}

fn read_background_activity(value: Option<&Value>) -> BackgroundActivitySettings {
    let field = |key: &str| value.and_then(|value| value.get(key));
    BackgroundActivitySettings {
        schema_version: 1,
        profile: read_selection(field("profile")),
        base_profile: read_profile(field("baseProfile")),
        overrides: read_overrides(field("overrides")),
    }
}

fn background_activity_json(activity: &BackgroundActivitySettings) -> Value {
    let saved = &activity.overrides;
    let mut overrides = Map::new();
    for (key, value) in [
        (
            "automaticGitFetchInterval",
            saved.automatic_git_fetch_interval,
        ),
        (
            "providerHealthRefreshInterval",
            saved.provider_health_refresh_interval,
        ),
        (
            "hostPowerMonitorActiveInterval",
            saved.host_power_monitor_active_interval,
        ),
        (
            "hostPowerMonitorIdleInterval",
            saved.host_power_monitor_idle_interval,
        ),
    ] {
        if let Some(value) = value {
            overrides.insert(key.to_string(), millis(value));
        }
    }
    for (key, value) in [
        ("pauseWhenHostLocked", saved.pause_when_host_locked),
        ("pauseWhenHostLowPower", saved.pause_when_host_low_power),
        ("pauseWhenClientLowPower", saved.pause_when_client_low_power),
        ("pauseWhenOnBattery", saved.pause_when_on_battery),
    ] {
        if let Some(value) = value {
            overrides.insert(key.to_string(), Value::Bool(value));
        }
    }
    let profile = match activity.profile {
        BackgroundActivityProfileSelection::Custom => "custom",
        BackgroundActivityProfileSelection::Balanced => "balanced",
        BackgroundActivityProfileSelection::Performance => "performance",
        BackgroundActivityProfileSelection::BatterySaver => "battery-saver",
    };
    let mut out = Map::new();
    out.insert("schemaVersion".to_string(), Value::from(1));
    out.insert("profile".to_string(), Value::from(profile));
    if let Some(base) = activity.base_profile {
        out.insert("baseProfile".to_string(), Value::from(profile_name(base)));
    }
    out.insert("overrides".to_string(), Value::Object(overrides));
    Value::Object(out)
}

/// The part of decoded settings that the background activity helpers read.
pub fn background_activity_settings(current: &Map<String, Value>) -> ServerSettings {
    ServerSettings {
        background_activity: read_background_activity(current.get("backgroundActivity")),
        background_activity_profile: read_profile(current.get("backgroundActivityProfile"))
            .unwrap_or(DEFAULT_BACKGROUND_ACTIVITY_PROFILE),
        automatic_git_fetch_interval: current
            .get("automaticGitFetchInterval")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_AUTOMATIC_GIT_FETCH_INTERVAL),
        provider_health_refresh_interval: current
            .get("providerHealthRefreshInterval")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL),
    }
}

/// `resolveServerBackgroundActivitySettings` of decoded settings.
pub fn resolve_background_activity(
    settings: &Map<String, Value>,
) -> ResolvedBackgroundActivitySettings {
    resolve_server_background_activity_settings(&background_activity_settings(settings))
}

/// The `backgroundActivity` part of `applyServerSettingsPatch`, with the older fields it keeps in
/// step. `backgroundActivity` in a patch outranks the older fields beside it.
fn apply_background_activity(
    next: &mut Map<String, Value>,
    current: &Map<String, Value>,
    patch: &Map<String, Value>,
) {
    let saved =
        normalize_server_background_activity_settings(&background_activity_settings(current));
    let fetch = patch
        .get("automaticGitFetchInterval")
        .and_then(Value::as_f64);
    let health = patch
        .get("providerHealthRefreshInterval")
        .and_then(Value::as_f64);
    let has_intervals = fetch.is_some() || health.is_some();

    let activity = if let Some(changes) = patch.get("backgroundActivity") {
        BackgroundActivitySettings {
            schema_version: 1,
            profile: match changes.get("profile") {
                Some(profile) => read_selection(Some(profile)),
                None => saved.profile,
            },
            base_profile: read_profile(changes.get("baseProfile")).or(saved.base_profile),
            overrides: match changes.get("overrides") {
                Some(overrides) => read_overrides(Some(overrides)),
                None => saved.overrides,
            },
        }
    } else if let Some(profile) = read_profile(patch.get("backgroundActivityProfile")) {
        BackgroundActivitySettings {
            schema_version: 1,
            profile: if has_intervals {
                BackgroundActivityProfileSelection::Custom
            } else {
                selection(profile)
            },
            base_profile: has_intervals.then_some(profile),
            overrides: BackgroundActivityOverrides {
                automatic_git_fetch_interval: fetch,
                provider_health_refresh_interval: health,
                ..BackgroundActivityOverrides::default()
            },
        }
    } else if has_intervals {
        let mut overrides = if saved.profile == BackgroundActivityProfileSelection::Custom {
            saved.overrides
        } else {
            BackgroundActivityOverrides::default()
        };
        overrides.automatic_git_fetch_interval = fetch.or(overrides.automatic_git_fetch_interval);
        overrides.provider_health_refresh_interval =
            health.or(overrides.provider_health_refresh_interval);
        BackgroundActivitySettings {
            schema_version: 1,
            profile: BackgroundActivityProfileSelection::Custom,
            base_profile: Some(get_background_activity_base_profile(&saved)),
            overrides,
        }
    } else {
        saved
    };

    let activity = normalize_background_activity_settings(&activity);
    let resolved = resolve_background_activity_settings(&activity);
    next.insert(
        "backgroundActivity".to_string(),
        background_activity_json(&activity),
    );
    next.insert(
        "automaticGitFetchInterval".to_string(),
        millis(resolved.automatic_git_fetch_interval),
    );
    next.insert(
        "providerHealthRefreshInterval".to_string(),
        millis(resolved.provider_health_refresh_interval),
    );
    next.insert(
        "backgroundActivityProfile".to_string(),
        Value::from(profile_name(resolved.profile)),
    );
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings() -> Map<String, Value> {
        Map::from_iter([
            ("idleCompaction".to_string(), json!("onReturn")),
            ("compactIdleThreads".to_string(), json!(false)),
            ("modelUsage".to_string(), json!([])),
            ("favorites".to_string(), Value::Null),
            ("providerModelPreferences".to_string(), Value::Null),
            ("previousWorktreesDirectories".to_string(), json!([])),
            ("worktreesDirectory".to_string(), json!("")),
            ("projectSettingsOverrides".to_string(), json!({})),
        ])
    }

    // TS: "translates a shipped client's idle compaction switch into a mode"
    #[test]
    fn translates_idle_compaction_switch() {
        let off = apply_server_settings_patch(
            &settings(),
            &Map::from_iter([("idleCompaction".to_string(), json!("off"))]),
        );
        assert_eq!(off["idleCompaction"], json!("off"));
        assert_eq!(off["compactIdleThreads"], json!(false));
        let still_off = apply_server_settings_patch(
            &off,
            &Map::from_iter([("compactIdleThreads".to_string(), json!(false))]),
        );
        assert_eq!(still_off["idleCompaction"], json!("off"));
        let on = apply_server_settings_patch(
            &off,
            &Map::from_iter([("compactIdleThreads".to_string(), json!(true))]),
        );
        assert_eq!(on["idleCompaction"], json!("beforeCacheExpires"));
        assert_eq!(on["compactIdleThreads"], json!(true));
        let before_modes = Map::from_iter([("compactIdleThreads".to_string(), json!(false))]);
        assert_eq!(
            apply_server_settings_patch(&before_modes, &Map::new())["idleCompaction"],
            json!("onReturn")
        );
    }

    fn patched(current: &Map<String, Value>, patch: Value) -> Map<String, Value> {
        apply_server_settings_patch(current, patch.as_object().expect("patch"))
    }

    #[test]
    fn keeps_the_older_background_fields_in_step() {
        let faster = patched(&settings(), json!({ "automaticGitFetchInterval": 60_000 }));
        assert_eq!(
            faster["backgroundActivity"],
            json!({
                "schemaVersion": 1,
                "profile": "custom",
                "baseProfile": "balanced",
                "overrides": { "automaticGitFetchInterval": 60_000 },
            })
        );
        assert_eq!(faster["providerHealthRefreshInterval"], json!(300_000));
        assert_eq!(faster["backgroundActivityProfile"], json!("balanced"));

        let both = patched(
            &faster,
            json!({
                "backgroundActivity": { "profile": "performance" },
                "backgroundActivityProfile": "battery-saver",
            }),
        );
        assert_eq!(
            both["backgroundActivity"],
            json!({ "schemaVersion": 1, "profile": "performance", "overrides": {} })
        );
        assert_eq!(both["automaticGitFetchInterval"], json!(15_000));
        assert_eq!(both["backgroundActivityProfile"], json!("performance"));
    }

    #[test]
    fn keeps_the_order_of_what_a_removal_leaves() {
        let mut current = settings();
        current.insert(
            "usageModelAliases".to_string(),
            json!({ "a": "1", "b": "2", "c": "3", "d": "4" }),
        );
        let next = patched(&current, json!({ "usageModelAliases": { "a": null } }));
        assert_eq!(
            next["usageModelAliases"].to_string(),
            r#"{"b":"2","c":"3","d":"4"}"#
        );
    }

    // TS: "drops an override key this server does not know from a patch and keeps one it stored"
    #[test]
    fn drops_unknown_override_keys_from_patches() {
        let mut patch: Map<String, Value> = Map::new();
        patch.insert(
            "projectSettingsOverrides".to_string(),
            json!({ "project-1": { "unknownFutureKey": true }}),
        );
        let next = apply_server_settings_patch(&settings(), &patch);
        let overrides = next["projectSettingsOverrides"]
            .as_object()
            .expect("overrides");
        assert!(
            !overrides.contains_key("project-1")
                || overrides["project-1"]
                    .as_object()
                    .is_some_and(|o| o.is_empty())
        );

        let mut current = settings();
        current.insert(
            "projectSettingsOverrides".to_string(),
            json!({ "project-1": { "unknownFutureKey": true }}),
        );
        let mut empty_patch: Map<String, Value> = Map::new();
        empty_patch.insert(
            "projectSettingsOverrides".to_string(),
            json!({ "project-1": { "defaultAutoPull": true }}),
        );
        let next = apply_server_settings_patch(&current, &empty_patch);
        let entry = next["projectSettingsOverrides"]["project-1"]
            .as_object()
            .expect("entry");
        assert_eq!(entry["unknownFutureKey"], json!(true));
        assert_eq!(entry["defaultAutoPull"], json!(true));
    }

    // TS: "keeps a project's providerInstances override when a patch entry omits the key"
    #[test]
    fn preserves_provider_instances_when_patch_omits_them() {
        let mut current = settings();
        current.insert(
            "projectSettingsOverrides".to_string(),
            json!({ "project-1": { "providerInstances": { "inst": { "enabled": false }}}}),
        );
        let mut patch: Map<String, Value> = Map::new();
        patch.insert(
            "projectSettingsOverrides".to_string(),
            json!({ "project-1": { "defaultAutoPull": true }}),
        );
        let next = apply_server_settings_patch(&current, &patch);
        let entry = next["projectSettingsOverrides"]["project-1"].clone();
        assert_eq!(
            entry["providerInstances"],
            json!({ "inst": { "enabled": false }})
        );
        assert_eq!(entry["defaultAutoPull"], json!(true));
    }

    // TS: "counts a harness's selections and stamps the time it was sent" / "resets every harness"
    #[test]
    fn records_and_resets_model_usage() {
        let record = |last_used: i64| {
            Map::from_iter([(
                "recordModelUsage".to_string(),
                json!({ "provider": "codex", "model": "gpt-5", "lastUsedAt": last_used }),
            )])
        };
        let once = apply_server_settings_patch(&settings(), &record(100));
        let usage = once["modelUsage"].as_array().expect("usage");
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0]["count"], json!(1));
        assert_eq!(usage[0]["lastUsedAt"], json!(100));
        let twice = apply_server_settings_patch(&once, &record(200));
        assert_eq!(twice["modelUsage"][0]["count"], json!(2));
        assert_eq!(twice["modelUsage"][0]["lastUsedAt"], json!(200));
        let reset = apply_server_settings_patch(
            &twice,
            &Map::from_iter([("resetModelUsage".to_string(), json!(true))]),
        );
        assert_eq!(reset["modelUsage"], json!([]));
    }

    // TS: "bounds each harness's tally to the most used models"
    #[test]
    fn caps_model_usage_per_provider() {
        let mut usage: Vec<Value> = Vec::new();
        for i in 0..30 {
            usage.push(json!({
                "provider": "codex",
                "model": format!("m{i}"),
                "count": i,
                "lastUsedAt": 1000 + i,
            }));
        }
        let capped = cap_model_usage_per_provider(&usage);
        assert_eq!(capped.len(), 25);
        // Lowest-count entries are dropped; caller order preserved for survivors.
        let models: Vec<&str> = capped
            .iter()
            .map(|e| e["model"].as_str().expect("model"))
            .collect();
        assert_eq!(models[0], "m5");
        assert!(models.contains(&"m29"));
    }

    // TS: "keeps explicit clears when a delayed migration arrives from another device"
    #[test]
    fn migration_ignores_empty_legacy_lists() {
        let legacy: Map<String, Value> = Map::from_iter([
            (
                "favorites".to_string(),
                json!([{ "provider": "p", "model": "m" }]),
            ),
            ("providerModelPreferences".to_string(), json!({})),
        ]);
        let patch = model_preferences_migration_patch(&settings(), &legacy).expect("patch");
        let migration = patch["migrateModelPreferences"]
            .as_object()
            .expect("migration");
        assert!(migration.contains_key("favorites"));
        assert!(!migration.contains_key("providerModelPreferences"));

        let empty_legacy: Map<String, Value> = Map::from_iter([
            ("favorites".to_string(), json!([])),
            ("providerModelPreferences".to_string(), json!({})),
        ]);
        assert_eq!(
            model_preferences_migration_patch(&settings(), &empty_legacy),
            None
        );

        let resolved = resolve_model_preferences(&settings(), &legacy);
        assert_eq!(
            resolved["favorites"],
            json!([{ "provider": "p", "model": "m" }])
        );
    }

    #[test]
    fn legacy_maps_translate_to_canonical_overrides() {
        let mut patch_map: Map<String, Value> = Map::new();
        patch_map.insert(
            "projectAutoPullOverrides".to_string(),
            json!({ "project-1": true }),
        );
        let next = apply_server_settings_patch(&settings(), &patch_map);
        assert_eq!(
            next["projectSettingsOverrides"]["project-1"]["defaultAutoPull"],
            json!(true)
        );
        assert_eq!(next["projectAutoPullOverrides"]["project-1"], json!(true));

        let reset: Map<String, Value> = Map::from_iter([(
            "projectAutoPullOverrides".to_string(),
            json!({ "project-1": null }),
        )]);
        let cleared = apply_server_settings_patch(&next, &reset);
        assert!(
            cleared["projectSettingsOverrides"]
                .as_object()
                .expect("overrides")
                .is_empty()
        );
    }
}
