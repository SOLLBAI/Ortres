#![allow(dead_code)]
//! Port of `apps/server/src/provider/ClaudeModelManifest.ts`.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ortres_shared::semver::{compare_semver_versions, parse_semver};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use super::{ModelManifestData, Trimmed, optional, optional_trimmed};

type Record<T> = BTreeMap<String, T>;

fn record<'de, D, T, U>(
    deserializer: D,
    value: impl Fn(T) -> U,
) -> Result<Option<Record<U>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(
        BTreeMap::<Trimmed, T>::deserialize(deserializer)?
            .into_iter()
            .map(|(key, entry)| (key.0, value(entry)))
            .collect(),
    ))
}

fn effort_map<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Record<Option<String>>>, D::Error> {
    record(deserializer, |effort: Option<Trimmed>| {
        effort.map(|effort| effort.0)
    })
}

fn model_suffixes<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Record<Record<String>>>, D::Error> {
    record(deserializer, |suffixes: BTreeMap<Trimmed, Trimmed>| {
        suffixes
            .into_iter()
            .map(|(key, suffix)| (key.0, suffix.0))
            .collect()
    })
}

fn context_window_tokens<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Record<f64>>, D::Error> {
    record(deserializer, |tokens: f64| tokens)
}

/// `ClaudeCodeProfile`
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeProfile {
    #[serde(default, deserialize_with = "effort_map")]
    pub effort_map: Option<Record<Option<String>>>,
    #[serde(default, deserialize_with = "model_suffixes")]
    pub model_suffixes: Option<Record<Record<String>>>,
    #[serde(default, deserialize_with = "context_window_tokens")]
    pub context_window_tokens: Option<Record<f64>>,
    #[serde(default, deserialize_with = "optional")]
    pub fixed_context_window_tokens: Option<f64>,
}

/// `ClaudeProfileAdapterSchema`
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeProfileAdapter {
    #[serde(default, deserialize_with = "optional")]
    pub claude_code: Option<ClaudeCodeProfile>,
}

/// `ClaudeCodeCompatibility`
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeCompatibility {
    #[serde(default, deserialize_with = "claude_version")]
    pub min_version: Option<String>,
    #[serde(default, deserialize_with = "claude_version")]
    pub max_version_exclusive: Option<String>,
}

fn claude_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let version = optional_trimmed(deserializer)?;
    if version
        .as_deref()
        .is_some_and(|version| parse_semver(version).is_none())
    {
        return Err(D::Error::custom("expected a supported semantic version"));
    }
    Ok(version)
}

/// `ClaudeModelAdapterSchema`
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeModelAdapter {
    #[serde(default, deserialize_with = "optional")]
    pub claude_code: Option<ClaudeCodeCompatibility>,
}

/// serde would also read a struct from an array.
fn decode<T: for<'de> Deserialize<'de>>(adapter: &Value) -> Option<T> {
    let entries = adapter.as_object()?;
    if entries
        .get("claudeCode")
        .is_some_and(|value| !value.is_object())
    {
        return None;
    }
    T::deserialize(adapter).ok()
}

/// `decodeClaudeProfileAdapter`
pub fn decode_claude_profile_adapter(adapter: &Value) -> Option<ClaudeProfileAdapter> {
    decode(adapter)
}

/// `decodeClaudeModelAdapter`
pub fn decode_claude_model_adapter(adapter: &Value) -> Option<ClaudeModelAdapter> {
    decode(adapter).filter(|adapter: &ClaudeModelAdapter| {
        let Some(range) = &adapter.claude_code else {
            return true;
        };
        // A minimum version must be below the exclusive maximum version.
        match (&range.min_version, &range.max_version_exclusive) {
            (Some(min), Some(max)) => compare_semver_versions(min, max) == Ordering::Less,
            _ => true,
        }
    })
}

/// `hasValidClaudeManifestAdapters`
pub fn has_valid_claude_manifest_adapters(manifest: &ModelManifestData) -> bool {
    let Some(catalog) = manifest
        .providers
        .as_ref()
        .and_then(|providers| providers.get("claudeAgent"))
    else {
        return true;
    };
    // `adapter ?? {}`
    let empty = Value::Object(Map::new());
    let given = |adapter: &Option<Value>| adapter.clone().filter(|adapter| !adapter.is_null());
    catalog.profiles.values().all(|profile| {
        decode_claude_profile_adapter(given(&profile.adapter).as_ref().unwrap_or(&empty)).is_some()
    }) && catalog.models.iter().all(|model| {
        decode_claude_model_adapter(given(&model.adapter).as_ref().unwrap_or(&empty)).is_some()
    })
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn decodes_profile_adapters() {
        let adapter = decode_claude_profile_adapter(&json!({ "claudeCode": {
            "effortMap": { " high ": " max ", "low": null },
            "modelSuffixes": { "contextWindow": { "1m": "[1m]" } },
            "contextWindowTokens": { "1m": 1_000_000 },
            "fixedContextWindowTokens": 200_000,
        }, "other": true }));
        let entry = |key: &str| key.to_owned();
        assert_eq!(
            adapter.and_then(|adapter| adapter.claude_code),
            Some(ClaudeCodeProfile {
                effort_map: Some(BTreeMap::from([
                    (entry("high"), Some(entry("max"))),
                    (entry("low"), None),
                ])),
                model_suffixes: Some(BTreeMap::from([(
                    entry("contextWindow"),
                    BTreeMap::from([(entry("1m"), entry("[1m]"))]),
                )])),
                context_window_tokens: Some(BTreeMap::from([(entry("1m"), 1_000_000.0)])),
                fixed_context_window_tokens: Some(200_000.0),
            })
        );
        for invalid in [
            json!([]),
            json!({ "claudeCode": null }),
            json!({ "claudeCode": [] }),
            json!({ "claudeCode": { "effortMap": { "high": " " } } }),
            json!({ "claudeCode": { "contextWindowTokens": { "1m": "1000000" } } }),
        ] {
            assert_eq!(decode_claude_profile_adapter(&invalid), None, "{invalid}");
        }
    }

    #[test]
    fn decodes_model_adapters() {
        for (range, valid) in [
            (json!({}), true),
            (json!({ "minVersion": "2.1.0" }), true),
            (
                json!({ "minVersion": "2.1.0", "maxVersionExclusive": "2.2.0" }),
                true,
            ),
            (
                json!({ "minVersion": "2.2.0", "maxVersionExclusive": "2.2.0" }),
                false,
            ),
            (json!({ "minVersion": "latest" }), false),
            (json!({ "minVersion": null }), false),
        ] {
            let adapter = json!({ "claudeCode": range });
            assert_eq!(
                decode_claude_model_adapter(&adapter).is_some(),
                valid,
                "{adapter}"
            );
        }
        assert!(decode_claude_model_adapter(&json!({})).is_some());
    }
}
