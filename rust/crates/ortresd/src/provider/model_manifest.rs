#![allow(dead_code)]
//! Port of `apps/server/src/provider/ModelManifest.ts`.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::TimeZone;
use ortres_shared::js_text::js_trim;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::provider_compatibility::{
    CompatibilityAdvisory, ProviderCompatibilityPolicy, RangeEntry, is_valid_policy,
    package_version, resolve_provider_compatibility,
};

#[path = "claude_model_manifest.rs"]
mod claude_model_manifest;

use claude_model_manifest::has_valid_claude_manifest_adapters;
pub use ortres_provider::provider_core::server_model_catalog::{
    ProviderCatalog, ProviderCatalogModel,
};

const MODEL_NEW_BADGE_DURATION_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// `TrimmedNonEmptyString`.
fn trimmed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    let text = js_trim(&text);
    if text.is_empty() {
        return Err(D::Error::custom("expected a non-empty string"));
    }
    Ok(text.to_owned())
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Trimmed(#[serde(deserialize_with = "trimmed")] String);

/// An optional field: it can be missing, but not null.
pub(crate) fn optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn optional_trimmed<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    trimmed(deserializer).map(Some)
}

fn optional_trimmed_array<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    let entries = Vec::<Trimmed>::deserialize(deserializer)?;
    Ok(Some(entries.into_iter().map(|entry| entry.0).collect()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestModelStatus {
    Current,
    Legacy,
}

impl ManifestModelStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Legacy => "legacy",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ManifestModelProfile {
    /// `ModelCapabilities`.
    #[serde(default, deserialize_with = "optional")]
    pub capabilities: Option<Value>,
    #[serde(default, deserialize_with = "optional")]
    pub adapter: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManifestProviderModel {
    #[serde(deserialize_with = "trimmed")]
    pub slug: String,
    #[serde(deserialize_with = "trimmed")]
    pub name: String,
    #[serde(default, deserialize_with = "optional_trimmed")]
    pub short_name: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed")]
    pub sub_provider: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed_array")]
    pub aliases: Option<Vec<String>>,
    pub status: ManifestModelStatus,
    /// ISO date or timestamp of the model's public release, as published by its provider.
    #[serde(default, deserialize_with = "optional")]
    pub released_at: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed")]
    pub profile: Option<String>,
    #[serde(default, deserialize_with = "optional")]
    pub adapter: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ManifestDefaults {
    #[serde(default, deserialize_with = "optional_trimmed")]
    pub chat: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ManifestProviderCatalog {
    #[serde(default, deserialize_with = "optional")]
    pub defaults: Option<ManifestDefaults>,
    pub profiles: BTreeMap<String, ManifestModelProfile>,
    pub models: Vec<ManifestProviderModel>,
}

#[derive(Deserialize)]
struct PolicyRange {
    #[serde(deserialize_with = "trimmed")]
    range: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Policy {
    #[serde(deserialize_with = "trimmed")]
    driver: String,
    #[serde(deserialize_with = "trimmed")]
    t3_code_range: String,
    #[serde(default, deserialize_with = "optional_trimmed")]
    version_pattern: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed")]
    recommended_range: Option<String>,
    #[serde(default, deserialize_with = "optional_trimmed")]
    recommended_version: Option<String>,
    ranges: Vec<PolicyRange>,
}

fn compatibility_policies<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<ProviderCompatibilityPolicy>>, D::Error> {
    let decode = |policy: Policy| {
        let statuses = ["unknown", "supported", "graceful", "unsupported", "broken"];
        let known = |entry: &PolicyRange| statuses.contains(&entry.status.as_str());
        if !policy.ranges.iter().all(known) {
            return Err(D::Error::custom("unknown compatibility status"));
        }
        let policy = ProviderCompatibilityPolicy {
            driver: policy.driver,
            t3_code_range: policy.t3_code_range,
            version_pattern: policy.version_pattern,
            recommended_range: policy.recommended_range,
            recommended_version: policy.recommended_version,
            ranges: policy
                .ranges
                .into_iter()
                .map(|entry| RangeEntry {
                    range: entry.range,
                    status: entry.status,
                })
                .collect(),
        };
        if !is_valid_policy(&policy) {
            return Err(D::Error::custom("invalid compatibility policy"));
        }
        Ok(policy)
    };
    let policies = Vec::<Policy>::deserialize(deserializer)?;
    policies
        .into_iter()
        .map(decode)
        .collect::<Result<_, _>>()
        .map(Some)
}

/// `ModelManifestData`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelManifestData {
    /// Always 1.
    pub version: u64,
    /// Older disk caches must not override bundled manifests; absent dates rank below any dated
    /// bundle.
    #[serde(default, deserialize_with = "optional")]
    pub updated_at: Option<String>,
    #[serde(default, deserialize_with = "compatibility_policies")]
    pub compatibility: Option<Vec<ProviderCompatibilityPolicy>>,
    pub current_models: BTreeMap<String, Vec<String>>,
    #[serde(default, deserialize_with = "optional")]
    pub providers: Option<BTreeMap<String, ManifestProviderCatalog>>,
}

/// `hasValidProviderCatalogReferences`.
fn has_valid_provider_catalog_references(manifest: &ModelManifestData) -> bool {
    manifest.providers.iter().flatten().all(|(_, catalog)| {
        let mut slugs = HashSet::new();
        let models_are_valid = catalog.models.iter().all(|model| {
            slugs.insert(model.slug.as_str())
                && model
                    .profile
                    .as_ref()
                    .is_none_or(|profile| catalog.profiles.contains_key(profile))
        });
        models_are_valid && default_chat(catalog).is_none_or(|chat| slugs.contains(chat))
    })
}

fn default_chat(catalog: &ManifestProviderCatalog) -> Option<&str> {
    catalog.defaults.as_ref()?.chat.as_deref()
}

/// Decodes `ModelManifestSchema`.
fn decode_model_manifest(json: &str) -> Result<ModelManifestData, String> {
    let manifest: ModelManifestData =
        serde_json::from_str(json).map_err(|error| error.to_string())?;
    if manifest.version != 1 {
        return Err("expected version 1".to_owned());
    }
    if !has_valid_provider_catalog_references(&manifest) {
        return Err(
            "expected unique model slugs and existing model and profile references".to_owned(),
        );
    }
    if !has_valid_claude_manifest_adapters(&manifest) {
        return Err("expected valid Claude adapter metadata".to_owned());
    }
    Ok(manifest)
}

/// `BUNDLED_MODEL_MANIFEST`. The file is compiled in, so only a bad edit to it can be an error.
pub static BUNDLED_MODEL_MANIFEST: LazyLock<Result<ModelManifestData, String>> =
    LazyLock::new(|| decode_model_manifest(include_str!("model-manifest.json")));

/// `providerCompatibility`: a manifest with no policy for this driver and release falls back to
/// the bundled one.
pub fn provider_compatibility(
    manifest: &ModelManifestData,
    driver: &str,
    version: Option<&str>,
) -> Option<CompatibilityAdvisory> {
    let resolve = |manifest: &ModelManifestData| {
        let policies = manifest.compatibility.as_deref();
        resolve_provider_compatibility(policies, driver, version, package_version())
    };
    resolve(manifest).or_else(|| resolve(BUNDLED_MODEL_MANIFEST.as_ref().ok()?))
}

/// `Date.parse` for the ISO dates and timestamps a manifest holds.
fn date_parse(text: &str) -> Option<i64> {
    let timestamp = if text.len() == 10 {
        let midnight = text.parse::<Date>().ok()?.at(0, 0, 0, 0);
        TimeZone::UTC.to_timestamp(midnight).ok()?
    } else if let Ok(timestamp) = text.parse::<Timestamp>() {
        timestamp
    } else {
        // A time without an offset is local time.
        let local = text.parse::<DateTime>().ok()?;
        TimeZone::system().to_timestamp(local).ok()?
    };
    Some(timestamp.as_millisecond())
}

/// `resolveProviderCatalog`.
pub fn resolve_provider_catalog(
    manifest: &ModelManifestData,
    driver_kind: &str,
    now_ms: i64,
) -> Option<ProviderCatalog> {
    let catalog = manifest.providers.as_ref()?.get(driver_kind)?;
    let mut seen = HashSet::new();
    let mut models = Vec::with_capacity(catalog.models.len());
    for entry in &catalog.models {
        if !seen.insert(entry.slug.as_str()) {
            return None;
        }
        let profile = match entry.profile.as_ref().filter(|profile| !profile.is_empty()) {
            None => None,
            Some(profile) => Some(catalog.profiles.get(profile)?),
        };
        let show_new_badge = entry.status == ManifestModelStatus::Current
            && entry
                .released_at
                .as_deref()
                .and_then(date_parse)
                .is_some_and(|released_at_ms| {
                    now_ms >= released_at_ms
                        && now_ms - released_at_ms < MODEL_NEW_BADGE_DURATION_MS
                });
        let non_empty = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
        models.push(ProviderCatalogModel {
            slug: entry.slug.clone(),
            name: entry.name.clone(),
            short_name: non_empty(&entry.short_name),
            sub_provider: non_empty(&entry.sub_provider),
            aliases: entry.aliases.clone(),
            badge: show_new_badge.then(|| "new".to_owned()),
            status: entry.status.as_str().to_owned(),
            capabilities: profile.and_then(|profile| profile.capabilities.clone()),
            adapter: entry.adapter.clone(),
            profile_adapter: profile.and_then(|profile| profile.adapter.clone()),
        });
    }
    let default_chat_model = default_chat(catalog);
    if default_chat_model.is_some_and(|chat| !seen.contains(chat)) {
        return None;
    }
    Some(ProviderCatalog {
        models,
        default_chat_model: default_chat_model.map(str::to_owned),
    })
}

/// `ModelManifest`. External manifest fetches have been removed; it always serves the manifest it
/// was made with, so the refreshes only return it.
#[derive(Debug, Clone, Copy)]
pub struct ModelManifest<'a> {
    manifest: &'a ModelManifestData,
}

impl<'a> ModelManifest<'a> {
    /// Snapshot classification reads this, so it never waits on the network.
    pub fn current(&self) -> &'a ModelManifestData {
        self.manifest
    }

    pub fn refresh(&self) -> &'a ModelManifestData {
        self.manifest
    }

    pub fn force_refresh(&self) -> &'a ModelManifestData {
        self.manifest
    }

    /// For a user looking at the model list: tolerates far less staleness than `refresh`.
    pub fn refresh_on_demand(&self) -> &'a ModelManifestData {
        self.manifest
    }

    /// Process-shared fetches must survive the triggering instance's teardown.
    pub fn refresh_in_background(&self) {}
}

/// `make`.
pub fn make() -> Result<ModelManifest<'static>, String> {
    let manifest = BUNDLED_MODEL_MANIFEST.as_ref().map_err(Clone::clone)?;
    Ok(ModelManifest { manifest })
}

/// `layerModelCatalog`: the `ModelCatalog` service over a manifest.
pub struct ModelCatalog<'a, Clock> {
    manifest: ModelManifest<'a>,
    current_time_millis: Clock,
}

pub fn layer_model_catalog<Clock: Fn() -> i64>(
    manifest: ModelManifest<'_>,
    current_time_millis: Clock,
) -> ModelCatalog<'_, Clock> {
    ModelCatalog {
        manifest,
        current_time_millis,
    }
}

impl<Clock: Fn() -> i64> ModelCatalog<'_, Clock> {
    pub fn current(&self, driver_kind: &str) -> Option<ProviderCatalog> {
        let now_ms = (self.current_time_millis)();
        resolve_provider_catalog(self.manifest.current(), driver_kind, now_ms)
    }

    pub fn bundled(&self, driver_kind: &str) -> Option<ProviderCatalog> {
        let manifest = BUNDLED_MODEL_MANIFEST.as_ref().ok()?;
        resolve_provider_catalog(manifest, driver_kind, (self.current_time_millis)())
    }

    pub fn refresh_in_background(&self) {
        self.manifest.refresh_in_background();
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::cell::Cell;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    /// Skips the reference checks, like the TS tests that build the manifest by hand.
    fn synthetic(catalog: Value) -> ModelManifestData {
        serde_json::from_value(json!({
            "version": 1, "currentModels": {}, "providers": { "synthetic": catalog },
        }))
        .unwrap()
    }

    #[test]
    fn defaults_opus_4_6_to_the_200k_context_window() {
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
        let catalog = resolve_provider_catalog(bundled, "claudeAgent", 0).unwrap();
        let model = catalog
            .models
            .iter()
            .find(|model| model.slug == "claude-opus-4-6")
            .unwrap();
        let options = model
            .capabilities
            .as_ref()
            .unwrap()
            .get("optionDescriptors")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .find(|descriptor| {
                descriptor.get("id").and_then(Value::as_str) == Some("contextWindow")
            })
            .and_then(|descriptor| descriptor.get("options"))
            .and_then(Value::as_array)
            .unwrap();
        assert_eq!(
            options
                .iter()
                .find(|option| option.get("isDefault").and_then(Value::as_bool) == Some(true))
                .and_then(|option| option.get("id"))
                .and_then(Value::as_str),
            Some("200k")
        );
        assert_eq!(
            options
                .iter()
                .find(|option| option.get("id").and_then(Value::as_str) == Some("1m"))
                .and_then(|option| option.get("isDefault"))
                .and_then(Value::as_bool),
            None
        );
    }

    #[test]
    fn derives_the_new_badge_from_released_at() {
        for (released_at, now, badge) in [
            (Some("2026-01-01"), "2026-01-01T00:00:00Z", Some("new")),
            (Some("2026-01-01"), "2026-01-07T23:59:59.999Z", Some("new")),
            (Some("2026-01-01"), "2026-01-08T00:00:00Z", None),
            (Some("2026-01-01"), "2026-02-01T00:00:00Z", None),
            (Some("2026-01-02T00:00:00Z"), "2026-01-01T00:00:00Z", None),
            (None, "2026-01-01T00:00:00Z", None),
            (Some("invalid"), "2026-01-01T00:00:00Z", None),
        ] {
            let mut next = json!({
                "slug": "model-next", "name": "Model Next", "status": "current",
            });
            if let Some(released_at) = released_at {
                next["releasedAt"] = json!(released_at);
            }
            let manifest = synthetic(json!({
                "profiles": {},
                "models": [next, {
                    "slug": "model-legacy", "name": "Model Legacy",
                    "status": "legacy", "releasedAt": now,
                }],
            }));
            let now_ms = date_parse(now).unwrap();
            let catalog = resolve_provider_catalog(&manifest, "synthetic", now_ms).unwrap();
            assert_eq!(
                catalog.models[0].badge.as_deref(),
                badge,
                "{released_at:?} at {now}"
            );
            assert_eq!(catalog.models[1].badge, None);
        }
    }

    #[test]
    fn expires_badges_when_rereading_a_cached_manifest_without_a_refresh() {
        let manifest = synthetic(json!({
            "profiles": {},
            "models": [{
                "slug": "model-next", "name": "Model Next", "status": "current",
                "releasedAt": "1970-01-01T00:00:00Z",
            }],
        }));
        let now = Cell::new(0);
        let service = layer_model_catalog(
            ModelManifest {
                manifest: &manifest,
            },
            || now.get(),
        );
        let badge = || {
            service.current("synthetic").unwrap().models[0]
                .badge
                .clone()
        };
        assert_eq!(badge().as_deref(), Some("new"));
        now.set(MODEL_NEW_BADGE_DURATION_MS);
        assert_eq!(badge(), None);
    }

    #[test]
    fn rejects_invalid_catalog_references() {
        for catalog in [
            json!({ "profiles": {}, "models": [
                { "slug": "duplicate", "name": "First", "status": "current" },
                { "slug": "duplicate", "name": "Second", "status": "current" },
            ]}),
            json!({ "profiles": {}, "models": [{
                "slug": "missing-profile", "name": "Missing Profile",
                "status": "current", "profile": "missing",
            }]}),
            json!({
                "defaults": { "chat": "absent" }, "profiles": {},
                "models": [{ "slug": "present", "name": "Present", "status": "current" }],
            }),
        ] {
            let manifest = synthetic(catalog.clone());
            assert_eq!(resolve_provider_catalog(&manifest, "synthetic", 0), None);
            let json = json!({
                "version": 1, "currentModels": {}, "providers": { "synthetic": catalog },
            });
            assert_eq!(
                decode_model_manifest(&json.to_string()).unwrap_err(),
                "expected unique model slugs and existing model and profile references"
            );
        }
    }

    // "does not fetch when provider update checks are disabled": there is no client to fetch with.
    #[test]
    fn every_refresh_serves_the_bundled_manifest() {
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
        let service = make().unwrap();
        assert_eq!(service.current(), bundled);
        assert_eq!(service.refresh(), bundled);
        assert_eq!(service.force_refresh(), bundled);
        assert_eq!(service.refresh_on_demand(), bundled);
        for driver in bundled.providers.as_ref().unwrap().keys() {
            let catalog = layer_model_catalog(service, || 0).bundled(driver);
            assert!(!catalog.unwrap().models.is_empty(), "{driver}");
        }
    }

    #[test]
    fn a_manifest_without_a_policy_falls_back_to_the_bundled_one() {
        let empty = synthetic(json!({ "profiles": {}, "models": [] }));
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
        let advisory = provider_compatibility(&empty, "codex", Some("0.1.0"));
        assert_eq!(advisory.as_ref().unwrap().status, "broken");
        assert_eq!(
            advisory,
            provider_compatibility(bundled, "codex", Some("0.1.0"))
        );
        assert_eq!(
            provider_compatibility(&empty, "nobody", Some("1.0.0")),
            None
        );
    }

    #[test]
    fn resolves_claude_opus_and_sonnet_to_56_models() {
        let bundled = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
        let catalog = resolve_provider_catalog(bundled, "claudeAgent", 0).unwrap();
        assert_eq!(
            catalog.default_chat_model.as_deref(),
            Some("claude-opus-5-6")
        );
        let slug_for_alias = |alias: &str| {
            catalog
                .models
                .iter()
                .find(|model| {
                    model
                        .aliases
                        .as_ref()
                        .is_some_and(|aliases| aliases.iter().any(|name| name == alias))
                })
                .map(|model| model.slug.clone())
        };
        assert_eq!(slug_for_alias("opus").as_deref(), Some("claude-opus-5-6"));
        assert_eq!(
            slug_for_alias("sonnet").as_deref(),
            Some("claude-sonnet-5-6")
        );
        let slugs: Vec<&str> = catalog
            .models
            .iter()
            .map(|model| model.slug.as_str())
            .collect();
        for slug in [
            "claude-opus-5-6",
            "claude-sonnet-5-6",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
        ] {
            assert!(slugs.contains(&slug), "{slug}");
        }
        for slug in ["claude-opus-5-6", "claude-sonnet-5-6"] {
            let model = catalog
                .models
                .iter()
                .find(|model| model.slug == slug)
                .unwrap();
            let options = &model.capabilities.as_ref().unwrap()["optionDescriptors"][0]["options"];
            assert!(
                options
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|option| option["id"] == "medium" && option["isDefault"] == true),
                "{slug}"
            );
            assert_eq!(
                model.profile_adapter.as_ref().unwrap()["claudeCode"]["fixedContextWindowTokens"],
                json!(1_000_000),
                "{slug}"
            );
        }
    }

    #[test]
    fn rejects_values_the_schema_rejects() {
        for manifest in [
            json!({ "version": 2, "currentModels": {} }),
            json!({ "version": 1 }),
            json!({ "version": 1, "currentModels": {}, "updatedAt": null }),
            json!({ "version": 1, "currentModels": {}, "compatibility": [
                { "driver": "codex", "t3CodeRange": "latest", "ranges": [] },
            ]}),
            json!({ "version": 1, "currentModels": {}, "providers": { "codex": {
                "profiles": {}, "models": [{ "slug": " ", "name": "x", "status": "current" }],
            }}}),
        ] {
            assert!(decode_model_manifest(&manifest.to_string()).is_err());
        }
    }

    #[test]
    fn rejects_invalid_claude_adapter_metadata() {
        let decode = |driver: &str, profile: Value, model: Value| {
            let manifest = json!({
                "version": 1, "currentModels": {}, "providers": { driver: {
                    "profiles": { "p": { "adapter": profile } },
                    "models": [{
                        "slug": "m", "name": "M", "status": "current", "adapter": model,
                    }],
                }},
            });
            decode_model_manifest(&manifest.to_string())
        };
        let valid = json!({ "claudeCode": {} });
        let bad_profile = json!({ "claudeCode": { "fixedContextWindowTokens": "many" } });
        let bad_model = json!({ "claudeCode": { "minVersion": "latest" } });
        assert!(decode("claudeAgent", valid.clone(), valid.clone()).is_ok());
        for (profile, model) in [(bad_profile.clone(), valid.clone()), (valid, bad_model)] {
            assert_eq!(
                decode("claudeAgent", profile, model).unwrap_err(),
                "expected valid Claude adapter metadata"
            );
        }
        // Only Claude's adapters have this shape.
        assert!(decode("codex", bad_profile, json!({})).is_ok());
    }
}
