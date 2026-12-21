#![allow(dead_code)]

//! Port of `apps/server/src/provider/providerStatusCache.ts` (167 lines).
//!
//! Declarations: `decodeProviderStatusCache`, `mergeProviderModels`,
//! `BUILT_IN_DRIVER_ORDER`, `localRank`, `driverRank`,
//! `orderProviderSnapshots`, `isCachedProviderCorrelated`,
//! `hydrateCachedProvider`, `resolveProviderStatusCachePath`,
//! `readProviderStatusCache`, `writeProviderStatusCache`. Depends on the
//! `atomicWrite` (#2110) and `envTrampoline` (#2113) ports. The local
//! `ServerProvider` mirrors the schema fields this port reads and keeps unknown
//! keys in `extra`, avoiding the heavyweight generated `ortres-types` crate in
//! `ortresd`; models are opaque JSON rows keyed by `slug`, mirroring the TS
//! merge rules field-for-field.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum ServerProviderModelsItemBadge {
    #[serde(rename = "new")]
    New,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerProviderModelsItem {
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub aliases: Option<Option<Vec<String>>>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub badge: Option<Option<ServerProviderModelsItemBadge>>,
    #[serde(deserialize_with = "::std::option::Option::deserialize")]
    pub capabilities: Option<Value>,
    #[serde(rename = "isCustom")]
    pub is_custom: bool,
    #[serde(
        rename = "isDefault",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_default: Option<Option<bool>>,
    #[serde(
        rename = "isLegacy",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub is_legacy: Option<Option<bool>>,
    pub name: String,
    #[serde(
        rename = "shortName",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub short_name: Option<Option<String>>,
    pub slug: String,
    #[serde(
        rename = "subProvider",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub sub_provider: Option<Option<String>>,
    #[serde(
        rename = "supportsTextGeneration",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_text_generation: Option<Option<bool>>,
    #[serde(
        rename = "unavailableReason",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub unavailable_reason: Option<Option<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerProviderSkillsItem {
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(
        rename = "displayName",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<Option<String>>,
    pub enabled: bool,
    pub name: String,
    pub path: String,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub scope: Option<Option<String>>,
    #[serde(
        rename = "shortDescription",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub short_description: Option<Option<String>>,
    #[serde(
        rename = "userInvocable",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_invocable: Option<Option<bool>>,
    #[serde(
        rename = "userInvocationOnly",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_invocation_only: Option<Option<bool>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerProviderSlashCommandsItemInput {
    pub hint: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerProviderSlashCommandsItem {
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub input: Option<Option<ServerProviderSlashCommandsItemInput>>,
    pub name: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum ServerProviderInference {
    #[serde(rename = "local")]
    Local,
    #[serde(rename = "cloud")]
    Cloud,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum ServerProviderStatus {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "warning")]
    Warning,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "disabled")]
    Disabled,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum ServerProviderAuthStatus {
    #[serde(rename = "authenticated")]
    Authenticated,
    #[serde(rename = "unauthenticated")]
    Unauthenticated,
    #[serde(rename = "unknown")]
    Unknown,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerProviderAuth {
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub action: Option<Option<Value>>,
    #[serde(
        rename = "canLogout",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub can_logout: Option<Option<bool>>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub email: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub endpoint: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub label: Option<Option<String>>,
    #[serde(
        rename = "profileId",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub profile_id: Option<Option<String>>,
    pub status: ServerProviderAuthStatus,
    #[serde(
        rename = "subscriptionSharing",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub subscription_sharing: Option<Option<bool>>,
    #[serde(
        rename = "type",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub type_: Option<Option<String>>,
    #[serde(
        rename = "workspaceId",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub workspace_id: Option<Option<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerProvider {
    pub auth: ServerProviderAuth,
    #[serde(rename = "checkedAt")]
    pub checked_at: String,
    #[serde(
        rename = "displayName",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<Option<String>>,
    pub driver: String,
    pub enabled: bool,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub inference: Option<ServerProviderInference>,
    pub installed: bool,
    #[serde(rename = "instanceId")]
    pub instance_id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub message: Option<Option<String>>,
    pub models: Vec<ServerProviderModelsItem>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub skills: Option<Option<Vec<ServerProviderSkillsItem>>>,
    #[serde(
        rename = "slashCommands",
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub slash_commands: Option<Option<Vec<ServerProviderSlashCommandsItem>>>,
    pub status: ServerProviderStatus,
    #[serde(deserialize_with = "::std::option::Option::deserialize")]
    pub version: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `decodeProviderStatusCache` (`Schema.decodeUnknownEffect(fromJsonString(ServerProviderSchema))`).
pub fn decode_provider_status_cache(json: &str) -> Result<ServerProvider, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

fn model_slug(model: &Value) -> Option<&str> {
    model.get("slug").and_then(Value::as_str)
}

fn model_is_custom(model: &Value) -> bool {
    model.get("isCustom").and_then(Value::as_bool) == Some(true)
}

fn model_is_default(model: &Value) -> bool {
    model.get("isDefault").and_then(Value::as_bool) == Some(true)
}

/// `mergeProviderModels` (lines 18–33).
pub fn merge_provider_models(fallback_models: &[Value], cached_models: &[Value]) -> Vec<Value> {
    let fallback_slugs: std::collections::HashSet<&str> = fallback_models
        .iter()
        .filter_map(|model| model_slug(model))
        .collect();
    let fallback_has_default = fallback_models.iter().any(model_is_default);
    // Settings already supply current custom models; cached rows could resurrect removed ones.
    let mut merged: Vec<Value> = fallback_models.to_vec();
    for model in cached_models {
        if model_is_custom(model) {
            continue;
        }
        let Some(slug) = model_slug(model) else {
            continue;
        };
        if fallback_slugs.contains(slug) {
            continue;
        }
        if fallback_has_default && model_is_default(model) {
            let mut demoted = model.clone();
            if let Some(object) = demoted.as_object_mut() {
                object.insert("isDefault".to_string(), Value::Bool(false));
            }
            merged.push(demoted);
        } else {
            merged.push(model.clone());
        }
    }
    merged
}

/// Harnesses that can run local models lead; the user's local mark outranks driver order.
pub const BUILT_IN_DRIVER_ORDER: [&str; 10] = [
    "pi",
    "omp",
    "opencode",
    "codex",
    "claudeAgent",
    "cursor",
    "grok",
    "antigravity",
    "fx",
    "kiro",
];

pub fn local_rank(provider: &ServerProvider) -> i64 {
    // `inference` is the generated enum; only Local ranks first.
    if matches!(provider.inference, Some(ServerProviderInference::Local)) {
        0
    } else {
        1
    }
}

pub fn driver_rank(driver: &str) -> i64 {
    BUILT_IN_DRIVER_ORDER
        .iter()
        .position(|candidate| *candidate == driver)
        .map(|index| index as i64)
        .unwrap_or(BUILT_IN_DRIVER_ORDER.len() as i64)
}

/// `orderProviderSnapshots` (lines 56–66).
pub fn order_provider_snapshots(providers: &[ServerProvider]) -> Vec<ServerProvider> {
    let mut ordered: Vec<ServerProvider> = providers.to_vec();
    ordered.sort_by(|left, right| {
        (local_rank(left) - local_rank(right))
            .cmp(&0)
            .then_with(|| (driver_rank(&left.driver) - driver_rank(&right.driver)).cmp(&0))
            .then_with(|| locale_compare(&left.driver, &right.driver))
            .then_with(|| {
                locale_compare(
                    left.display_name
                        .as_ref()
                        .and_then(|name| name.as_deref())
                        .unwrap_or(""),
                    right
                        .display_name
                        .as_ref()
                        .and_then(|name| name.as_deref())
                        .unwrap_or(""),
                )
            })
            .then_with(|| locale_compare(&left.instance_id, &right.instance_id))
    });
    ordered
}

fn locale_compare(left: &str, right: &str) -> std::cmp::Ordering {
    // JS localeCompare default (code-unit order for the ASCII driver/id space here).
    left.cmp(right)
}

pub fn is_cached_provider_correlated(
    cached_provider: &ServerProvider,
    fallback_provider: &ServerProvider,
) -> bool {
    cached_provider.instance_id == fallback_provider.instance_id
        && cached_provider.driver == fallback_provider.driver
}

fn provider_version(provider: &ServerProvider) -> Option<&str> {
    provider.version.as_deref()
}

/// `hydrateCachedProvider` (lines 75–118).
pub fn hydrate_cached_provider(
    cached_provider: ServerProvider,
    fallback_provider: ServerProvider,
) -> ServerProvider {
    if !is_cached_provider_correlated(&cached_provider, &fallback_provider) {
        return fallback_provider;
    }
    if !fallback_provider.enabled || cached_provider.enabled != fallback_provider.enabled {
        return fallback_provider;
    }

    // A cached catalog belongs to the binary that reported it. After a CLI upgrade the
    // old list can be actively wrong (Cline 3.0.69 reported its auth providers as models).
    let cached_version = provider_version(&cached_provider).map(str::to_string);
    let current_version = provider_version(&fallback_provider).map(str::to_string);
    let version_changed = cached_version
        .as_deref()
        .is_some_and(|version| !version.is_empty())
        && current_version
            .as_deref()
            .is_some_and(|version| !version.is_empty())
        && cached_version != current_version;

    let cached_models = model_values(&cached_provider.models);
    let fallback_models = model_values(&fallback_provider.models);
    let merged_models: Vec<ServerProviderModelsItem> = if version_changed {
        fallback_provider.models.clone()
    } else {
        let merged = merge_provider_models(&fallback_models, &cached_models);
        merged
            .iter()
            .filter_map(|value| serde_json::from_value(value.clone()).ok())
            .collect()
    };

    let mut hydrated = fallback_provider.clone();
    hydrated.models = merged_models;
    hydrated.installed = cached_provider.installed;
    hydrated.version = if version_changed {
        fallback_provider.version.clone()
    } else {
        cached_provider.version.clone()
    };
    hydrated.status = cached_provider.status.clone();
    hydrated.auth = cached_provider.auth.clone();
    hydrated.checked_at = cached_provider.checked_at.clone();
    hydrated.slash_commands = cached_provider.slash_commands.clone();
    hydrated.skills = cached_provider.skills.clone();
    // The fallback message is dropped first; the cached message wins when non-empty.
    hydrated.message = match cached_provider.message {
        Some(Some(message)) if !message.is_empty() => Some(Some(message)),
        _ => None,
    };
    hydrated
}

fn model_values(models: &[ServerProviderModelsItem]) -> Vec<serde_json::Value> {
    models
        .iter()
        .filter_map(|model| serde_json::to_value(model).ok())
        .collect()
}

/// `resolveProviderStatusCachePath` (lines 121–129).
pub fn resolve_provider_status_cache_path(cache_dir: &str, instance_id: &str) -> String {
    std::path::Path::new(cache_dir)
        .join(format!("{instance_id}.json"))
        .to_string_lossy()
        .into_owned()
}

/// Filesystem slice for cache reads.
pub type ReadFileStringFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync,
>;

/// `exists` slice for cache reads.
pub type ExistsFn = Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// `readProviderStatusCache` (lines 131–156).
pub async fn read_provider_status_cache(
    exists: &ExistsFn,
    read_file: &ReadFileStringFn,
    file_path: &str,
) -> Option<ServerProvider> {
    let exists = exists(file_path).await;
    if !exists {
        return None;
    }
    let raw = read_file(file_path.to_string()).await.unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match decode_provider_status_cache(trimmed) {
        Ok(provider) => Some(provider),
        Err(cause) => {
            tracing::warn!(
                path = file_path,
                error_tag = %cause_error_tag(&cause),
                "failed to parse provider status cache, ignoring"
            );
            None
        }
    }
}

fn cause_error_tag(cause: &str) -> String {
    // causeErrorTag (@ortres/shared/errorTag): first line's tag-ish prefix, kept simple.
    if cause.is_empty() {
        "unknown".to_string()
    } else {
        cause.chars().take(80).collect()
    }
}

/// `writeProviderStatusCache` (lines 158–167): strips `updateState`, atomic write, trailing newline.
pub async fn write_provider_status_cache(
    file_path: &str,
    provider: &ServerProvider,
) -> Result<(), String> {
    let mut cacheable = serde_json::to_value(provider).map_err(|error| error.to_string())?;
    if let Some(object) = cacheable.as_object_mut() {
        object.remove("updateState");
    }
    let contents = format!(
        "{}\n",
        serde_json::to_string_pretty(&cacheable).map_err(|error| error.to_string())?
    );
    ortres_shared::atomic_write::write_file_string_atomically(
        std::path::Path::new(file_path),
        &contents,
    )
    .map_err(|error| error.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn provider(driver: &str, instance_id: &str) -> ServerProvider {
        let value = serde_json::json!({
            "instanceId": instance_id,
            "driver": driver,
            "enabled": true,
            "installed": true,
            "version": "1.0.0",
            "status": "ready",
            "auth": { "status": "authenticated" },
            "checkedAt": "2026-04-11T00:00:00.000Z",
            "models": [],
            "slashCommands": [],
            "skills": [],
        });
        serde_json::from_value(value.clone()).expect("provider")
    }

    fn model(slug: &str, is_custom: bool, is_default: bool) -> Value {
        serde_json::json!({
            "slug": slug,
            "name": slug,
            "isCustom": is_custom,
            "isDefault": is_default,
            "capabilities": { "optionDescriptors": [] },
        })
    }

    fn with_models(mut provider: ServerProvider, models: Vec<Value>) -> ServerProvider {
        provider.models = models
            .iter()
            .map(|value| {
                serde_json::from_value::<ServerProviderModelsItem>(value.clone())
                    .expect("model item")
            })
            .collect();
        provider
    }

    fn model_slugs(provider: &ServerProvider) -> Vec<String> {
        provider
            .models
            .iter()
            .filter_map(|model| {
                serde_json::to_value(model).ok().and_then(|value| {
                    value
                        .get("slug")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            })
            .collect()
    }

    // TS: "orders local instances first, then harnesses that can run local models"
    #[test]
    fn orders_local_instances_first_then_driver_order() {
        let mut local = provider("claudeAgent", "claude_local");
        local.inference = Some(ServerProviderInference::Local);
        let ordered = order_provider_snapshots(&[
            provider("codex", "codex"),
            provider("opencode", "opencode"),
            local,
            provider("pi", "pi"),
        ]);
        let ids: Vec<&str> = ordered
            .iter()
            .map(|entry| entry.instance_id.as_str())
            .collect();
        assert_eq!(ids, ["claude_local", "pi", "opencode", "codex"]);
        assert_eq!(
            BUILT_IN_DRIVER_ORDER,
            [
                "pi",
                "omp",
                "opencode",
                "codex",
                "claudeAgent",
                "cursor",
                "grok",
                "antigravity",
                "fx",
                "kiro"
            ]
        );
        assert_eq!(driver_rank("pi"), 0);
        assert_eq!(driver_rank("unknown-driver"), 10);
        assert_eq!(local_rank(&ordered[0]), 0);
        assert_eq!(local_rank(&ordered[1]), 1);
    }

    // TS: "hydrates cached provider status while preserving current settings-derived models"
    #[test]
    fn hydrates_cached_status_with_settings_models_first() {
        let cached = with_models(
            provider("codex", "codex"),
            vec![model("gpt-5-mini", false, false)],
        );
        let mut cached = cached;
        cached.checked_at = "2026-04-10T12:00:00.000Z".to_string();
        cached.message = Some(Some("Cached message".to_string()));
        cached.skills = Some(Some(vec![
            serde_json::from_value(serde_json::json!({
                "name": "github:gh-fix-ci",
                "path": "/tmp/skills/gh-fix-ci/SKILL.md",
                "enabled": true,
                "displayName": "CI Debug",
            }))
            .expect("skill item"),
        ]));

        let fallback = with_models(
            provider("codex", "codex"),
            vec![model("gpt-5", false, true)],
        );
        let hydrated = hydrate_cached_provider(cached, fallback);
        assert_eq!(hydrated.checked_at, "2026-04-10T12:00:00.000Z");
        assert_eq!(
            hydrated
                .message
                .as_ref()
                .and_then(|message| message.as_deref()),
            Some("Cached message")
        );
        assert_eq!(model_slugs(&hydrated), ["gpt-5", "gpt-5-mini"]);
        assert_eq!(
            hydrated
                .skills
                .as_ref()
                .and_then(|skills| skills.as_ref())
                .and_then(|skills| skills.first())
                .map(|skill| skill.name.as_str()),
            Some("github:gh-fix-ci")
        );
    }

    // TS: "does not resurrect cached custom models that settings no longer declare"
    #[test]
    fn hydrate_drops_cached_custom_models() {
        let cached = with_models(
            provider("codex", "codex"),
            vec![
                model("custom-cached", true, false),
                model("gpt-5-mini", false, false),
            ],
        );
        let fallback = with_models(
            provider("codex", "codex"),
            vec![model("settings-custom", true, false)],
        );
        let hydrated = hydrate_cached_provider(cached, fallback);
        assert_eq!(model_slugs(&hydrated), ["settings-custom", "gpt-5-mini"]);
    }

    // TS: "ignores stale cached enabled state when the provider is now disabled"
    #[test]
    fn hydrate_ignores_cached_when_fallback_disabled_or_mismatched() {
        let cached = provider("codex", "codex");
        let mut disabled = provider("codex", "codex");
        disabled.enabled = false;
        let hydrated = hydrate_cached_provider(cached.clone(), disabled.clone());
        assert!(!hydrated.enabled);
        assert_eq!(hydrated.checked_at, disabled.checked_at);

        let mut enabled_cached = cached.clone();
        let mut disabled_fallback = provider("codex", "codex");
        disabled_fallback.enabled = false;
        enabled_cached.enabled = true;
        let hydrated = hydrate_cached_provider(enabled_cached, disabled_fallback);
        assert!(!hydrated.enabled);
    }

    // TS: "drops a cached model catalog when the installed version changed"
    #[test]
    fn hydrate_drops_catalog_on_version_change() {
        let mut cached = with_models(
            provider("codex", "codex"),
            vec![model("old-model", false, false)],
        );
        cached.version = Some("0.9.0".to_string());
        let mut fallback = with_models(
            provider("codex", "codex"),
            vec![model("new-model", false, false)],
        );
        fallback.version = Some("1.0.0".to_string());
        let hydrated = hydrate_cached_provider(cached, fallback);
        assert_eq!(model_slugs(&hydrated), ["new-model"]);
        assert_eq!(hydrated.version.as_deref(), Some("1.0.0"));
    }

    // TS: "does not add a second default model from the cache"
    #[test]
    fn hydrate_demotes_cached_default_when_fallback_has_one() {
        let cached = with_models(
            provider("codex", "codex"),
            vec![model("gpt-5-mini", false, true)],
        );
        let fallback = with_models(
            provider("codex", "codex"),
            vec![model("gpt-5", false, true)],
        );
        let hydrated = hydrate_cached_provider(cached, fallback);
        let models = model_values(&hydrated.models);
        let defaults: Vec<&str> = models
            .iter()
            .filter(|entry| entry.get("isDefault").and_then(Value::as_bool) == Some(true))
            .filter_map(|entry| entry.get("slug").and_then(Value::as_str))
            .collect();
        assert_eq!(defaults, ["gpt-5"]);
    }

    // TS: "rejects cached snapshots that are not correlated to the fallback instance"
    #[test]
    fn hydrate_rejects_uncorrelated_cache() {
        let cached = provider("codex", "codex_other");
        let fallback = provider("codex", "codex");
        assert!(!is_cached_provider_correlated(&cached, &fallback));
        let hydrated = hydrate_cached_provider(cached, fallback.clone());
        assert_eq!(hydrated.instance_id, fallback.instance_id);
        assert!(is_cached_provider_correlated(
            &provider("codex", "codex"),
            &provider("codex", "codex"),
        ));
        let other_driver = provider("claudeAgent", "codex");
        assert!(!is_cached_provider_correlated(&other_driver, &fallback));
    }

    #[tokio::test]
    async fn cache_path_read_write_round_trips() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path =
            resolve_provider_status_cache_path(&directory.path().to_string_lossy(), "codex-1");
        assert!(path.ends_with("codex-1.json"), "{path}");

        let exists: ExistsFn = Arc::new(|candidate| {
            let candidate = candidate.to_string();
            Box::pin(async move { std::path::Path::new(&candidate).exists() })
        });
        let read: ReadFileStringFn = Arc::new(|candidate| {
            Box::pin(async move { std::fs::read_to_string(candidate).map_err(|e| e.to_string()) })
        });
        assert!(
            read_provider_status_cache(&exists, &read, &path)
                .await
                .is_none()
        );

        let stored = provider("codex", "codex-1");
        write_provider_status_cache(&path, &stored)
            .await
            .expect("write");
        let body = std::fs::read_to_string(&path).expect("body");
        assert!(body.ends_with('\n'));
        assert!(!body.contains("updateState"), "{body}");
        let loaded = read_provider_status_cache(&exists, &read, &path)
            .await
            .expect("loaded");
        assert_eq!(loaded.instance_id, "codex-1");
        assert_eq!(loaded.driver, "codex");

        std::fs::write(&path, "not json").expect("corrupt");
        assert!(
            read_provider_status_cache(&exists, &read, &path)
                .await
                .is_none()
        );
        std::fs::write(&path, "  ").expect("blank");
        assert!(
            read_provider_status_cache(&exists, &read, &path)
                .await
                .is_none()
        );
    }
}
