#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/ModelCatalog.ts`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Contract `ServerProviderModel` fields used by this module (generated type not in `ortres-types`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProviderModel {
    pub slug: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default)]
    pub is_custom: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_legacy: Option<bool>,
    pub capabilities: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCatalogModel {
    pub slug: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    /// "current" or "legacy".
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    /// `ModelCapabilities | null`.
    pub capabilities: Option<Value>,
    pub adapter: Option<Value>,
    pub profile_adapter: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderCatalog {
    pub models: Vec<ProviderCatalogModel>,
    pub default_chat_model: Option<String>,
}

/// `ModelCatalog` Context.Service marker (methods are effectful and not ported here).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelCatalog;

/// `catalogServerModel`.
pub fn catalog_server_model(
    catalog: &ProviderCatalog,
    entry: &ProviderCatalogModel,
) -> ServerProviderModel {
    ServerProviderModel {
        slug: entry.slug.clone(),
        name: entry.name.clone(),
        short_name: entry.short_name.clone().filter(|value| !value.is_empty()),
        sub_provider: entry.sub_provider.clone().filter(|value| !value.is_empty()),
        aliases: entry.aliases.clone(),
        badge: entry.badge.clone().filter(|value| !value.is_empty()),
        is_custom: false,
        is_default: if catalog.default_chat_model.as_deref() == Some(entry.slug.as_str()) {
            Some(true)
        } else {
            None
        },
        is_legacy: if entry.status == "legacy" {
            Some(true)
        } else {
            None
        },
        capabilities: entry.capabilities.clone(),
    }
}

#[allow(clippy::type_complexity)]
pub struct CatalogMatching {
    pub family: Option<Box<dyn Fn(&str) -> String + Send + Sync>>,
}

/// `familyOf`.
fn family_of(matching: Option<&CatalogMatching>, slug: &str) -> String {
    match matching.and_then(|matching| matching.family.as_ref()) {
        Some(family) => family(slug),
        None => slug.to_string(),
    }
}

fn slug(model: &Value) -> Option<&str> {
    model.get("slug")?.as_str()
}

fn is_true(model: &Value, key: &str) -> bool {
    model.get(key) == Some(&Value::Bool(true))
}

/// `{ ...model, [key]: value }`, or the model without `key`.
fn with_field(model: &Value, key: &str, value: Option<Value>) -> Value {
    let mut model = model.clone();
    if let Some(fields) = model.as_object_mut() {
        match value {
            Some(value) => fields.insert(key.to_string(), value),
            None => fields.shift_remove(key),
        };
    }
    model
}

/// `classifyCatalogModels`. Models are contract JSON, so fields this file does not read, and models
/// that do not decode, pass through unchanged.
pub fn classify_catalog_models(
    models: &[Value],
    catalog: Option<&ProviderCatalog>,
    matching: Option<&CatalogMatching>,
) -> Vec<Value> {
    models
        .iter()
        .map(|model| {
            let Some(slug) = slug(model).filter(|_| !is_true(model, "isCustom")) else {
                return model.clone();
            };
            let find = |slug: &str| {
                let models = &catalog?.models;
                models.iter().find(|candidate| candidate.slug == slug)
            };
            let entry = find(slug).or_else(|| find(&family_of(matching, slug)));
            let legacy = entry.is_some_and(|entry| entry.status == "legacy");
            if legacy == is_true(model, "isLegacy") {
                return model.clone();
            }
            with_field(model, "isLegacy", legacy.then_some(Value::Bool(true)))
        })
        .collect()
}

/// `applyCatalogDefault`.
pub fn apply_catalog_default(
    models: &[Value],
    catalog: Option<&ProviderCatalog>,
    matching: Option<&CatalogMatching>,
) -> Vec<Value> {
    let moved = || {
        let requested = catalog?.default_chat_model.as_deref()?;
        let next = models
            .iter()
            .filter_map(slug)
            .find(|slug| *slug == requested)
            .or_else(|| {
                let family = matching?.family.as_ref()?;
                let requested_family = family(requested);
                models
                    .iter()
                    .filter(|model| !is_true(model, "isCustom"))
                    .filter_map(slug)
                    .find(|slug| family(slug) == requested_family)
            })?;
        let previous = models
            .iter()
            .find(|model| is_true(model, "isDefault") && slug(model).is_some_and(|s| s != next))?;
        Some((next, previous))
    };
    let Some((next, previous)) = moved() else {
        return models.to_vec();
    };
    let aliases_of = |model: &Value| match model.get("aliases") {
        Some(Value::Array(aliases)) => aliases.clone(),
        _ => Vec::new(),
    };
    models
        .iter()
        .map(|model| {
            if slug(model) == slug(previous) {
                return with_field(&with_field(model, "isDefault", None), "aliases", None);
            }
            if slug(model) != Some(next) {
                return model.clone();
            }
            let mut aliases: Vec<Value> = Vec::new();
            for alias in aliases_of(model).into_iter().chain(aliases_of(previous)) {
                if !aliases.contains(&alias) {
                    aliases.push(alias);
                }
            }
            let updated = with_field(model, "isDefault", Some(Value::Bool(true)));
            if aliases.is_empty() {
                return updated;
            }
            with_field(&updated, "aliases", Some(Value::Array(aliases)))
        })
        .collect()
}

/// `applyModelCatalog`: `draft` is the JSON of a `ServerProviderDraft`.
pub fn apply_model_catalog(
    draft: &Value,
    catalog: Option<&ProviderCatalog>,
    matching: Option<&CatalogMatching>,
) -> Value {
    let mut draft = with_field(draft, "updateRequiredModels", None);
    if let Some(Value::Array(models)) = draft.get_mut("models") {
        *models = apply_catalog_default(
            &classify_catalog_models(models, catalog, matching),
            catalog,
            matching,
        );
    }
    draft
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(overrides: Value) -> Value {
        let mut base = json!({
            "slug": "model-test",
            "name": "Model Test",
            "isCustom": false,
            "capabilities": null,
        });
        for (key, value) in overrides.as_object().expect("overrides object") {
            base.as_object_mut()
                .expect("base object")
                .insert(key.clone(), value.clone());
        }
        base
    }

    fn catalog_model(slug: &str, status: &str) -> ProviderCatalogModel {
        ProviderCatalogModel {
            slug: slug.to_string(),
            name: slug.to_string(),
            short_name: None,
            sub_provider: None,
            aliases: None,
            status: status.to_string(),
            badge: None,
            capabilities: None,
            adapter: None,
            profile_adapter: None,
        }
    }

    fn prefix_family() -> CatalogMatching {
        CatalogMatching {
            family: Some(Box::new(|slug: &str| {
                slug.strip_prefix("vendor.").unwrap_or(slug).to_string()
            })),
        }
    }

    #[test]
    fn flags_only_known_legacy_models_clears_stale_flags_and_skips_custom_models() {
        let catalog = ProviderCatalog {
            models: vec![catalog_model("old-model", "legacy")],
            default_chat_model: None,
        };
        let models = vec![
            model(json!({"slug": "current-a"})),
            model(json!({"slug": "current-b", "isLegacy": true})),
            model(json!({"slug": "old-model"})),
            model(json!({"slug": "my-own-model", "isCustom": true, "isLegacy": true})),
        ];
        let pairs: Vec<(String, bool)> = classify_catalog_models(&models, Some(&catalog), None)
            .into_iter()
            .map(|entry| {
                (
                    slug(&entry).unwrap().to_string(),
                    is_true(&entry, "isLegacy"),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            [
                ("current-a".to_string(), false),
                ("current-b".to_string(), false),
                ("old-model".to_string(), true),
                ("my-own-model".to_string(), true),
            ]
        );
    }

    #[test]
    fn matches_qualified_slugs_through_the_drivers_family_without_changing_their_ids() {
        let catalog = ProviderCatalog {
            models: vec![catalog_model("model-old", "legacy")],
            default_chat_model: None,
        };
        let matching = prefix_family();
        let models = vec![
            model(json!({"slug": "vendor.model-test", "isLegacy": true})),
            model(json!({"slug": "vendor.model-old"})),
        ];
        let pairs: Vec<(String, bool)> =
            classify_catalog_models(&models, Some(&catalog), Some(&matching))
                .into_iter()
                .map(|entry| {
                    (
                        slug(&entry).unwrap().to_string(),
                        is_true(&entry, "isLegacy"),
                    )
                })
                .collect();
        assert_eq!(
            pairs,
            [
                ("vendor.model-test".to_string(), false),
                ("vendor.model-old".to_string(), true),
            ]
        );
    }

    #[test]
    fn moves_the_default_flag_and_its_aliases_to_the_catalogs_chat_default() {
        let catalog = ProviderCatalog {
            models: vec![catalog_model("model-new", "current")],
            default_chat_model: Some("model-new".to_string()),
        };
        let models = vec![
            model(json!({"slug": "model-old", "isDefault": true, "aliases": ["provider-default"]})),
            model(json!({"slug": "model-new"})),
        ];
        assert_eq!(
            apply_catalog_default(&models, Some(&catalog), None),
            [
                model(json!({"slug": "model-old"})),
                model(
                    json!({"slug": "model-new", "isDefault": true, "aliases": ["provider-default"]})
                ),
            ]
        );
        assert_eq!(
            apply_catalog_default(&models[..1], Some(&catalog), None),
            models[..1]
        );
    }

    #[test]
    fn resolves_the_catalog_default_to_a_qualified_discovered_model() {
        let catalog = ProviderCatalog {
            models: Vec::new(),
            default_chat_model: Some("model-test".to_string()),
        };
        let matching = prefix_family();
        let models = vec![
            model(json!({"slug": "vendor.model-old", "isDefault": true})),
            model(json!({"slug": "vendor.model-test"})),
        ];
        let resolved = apply_catalog_default(&models, Some(&catalog), Some(&matching));
        assert_eq!(
            resolved
                .iter()
                .find(|entry| is_true(entry, "isDefault"))
                .and_then(slug),
            Some("vendor.model-test")
        );
    }

    #[test]
    fn catalog_server_model_and_apply_model_catalog_branches() {
        let catalog = ProviderCatalog {
            models: vec![
                ProviderCatalogModel {
                    badge: Some("new".to_string()),
                    short_name: Some("Short".to_string()),
                    sub_provider: Some("vendor".to_string()),
                    aliases: Some(vec!["a".to_string()]),
                    capabilities: Some(json!({"vision": true})),
                    ..catalog_model("entry", "legacy")
                },
                catalog_model("old-model", "legacy"),
            ],
            default_chat_model: Some("entry".to_string()),
        };
        let entry = &catalog.models[0];
        let converted = catalog_server_model(&catalog, entry);
        assert_eq!(
            converted,
            ServerProviderModel {
                slug: "entry".to_string(),
                name: "entry".to_string(),
                short_name: Some("Short".to_string()),
                sub_provider: Some("vendor".to_string()),
                aliases: Some(vec!["a".to_string()]),
                badge: Some("new".to_string()),
                is_custom: false,
                is_default: Some(true),
                is_legacy: Some(true),
                capabilities: Some(json!({"vision": true})),
            }
        );

        let draft = json!({
            "id": "codex",
            "updateRequiredModels": ["old"],
            "models": [
                {"slug": "current-a", "name": "A", "isCustom": false, "capabilities": null},
                {"slug": "old-model", "name": "Old", "isCustom": false, "capabilities": null}
            ]
        });
        let applied = apply_model_catalog(&draft, Some(&catalog), None);
        assert_eq!(applied.get("updateRequiredModels"), None);
        assert_eq!(applied["models"][1]["isLegacy"], true);

        // Nothing is made up for a draft whose models are missing or not a list.
        for odd in [json!(5), json!({"id": "x"}), json!({"models": {"a": 1}})] {
            assert_eq!(apply_model_catalog(&odd, Some(&catalog), None), odd);
        }
    }

    #[test]
    fn one_odd_model_costs_no_model_and_no_field() {
        let catalog = ProviderCatalog {
            models: vec![catalog_model("old", "legacy")],
            default_chat_model: Some("new".to_string()),
        };
        let odd = [
            json!({"slug": "no-name", "isCustom": "maybe", "aliases": 5}),
            json!({"name": "No slug", "isDefault": true}),
            json!("text"),
            json!(null),
        ];
        let mut models = odd.to_vec();
        models.extend([
            model(json!({"slug": "old", "isDefault": true, "supportsTextGeneration": false})),
            model(json!({"slug": "new", "unavailableReason": "Signed out"})),
        ]);
        let applied = apply_model_catalog(&json!({"models": models}), Some(&catalog), None);
        let mut expected = odd.to_vec();
        expected.extend([
            model(json!({"slug": "old", "supportsTextGeneration": false, "isLegacy": true})),
            model(json!({"slug": "new", "unavailableReason": "Signed out", "isDefault": true})),
        ]);
        assert_eq!(applied, json!({"models": expected}));
    }
}
