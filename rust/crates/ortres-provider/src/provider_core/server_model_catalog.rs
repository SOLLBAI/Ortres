#![allow(dead_code)]

//! Port of `packages/provider-core/src/server/ModelCatalog.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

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

/// `classifyCatalogModels`.
pub fn classify_catalog_models(
    models: &[ServerProviderModel],
    catalog: Option<&ProviderCatalog>,
    matching: Option<&CatalogMatching>,
) -> Vec<ServerProviderModel> {
    models
        .iter()
        .map(|model| {
            if model.is_custom {
                return model.clone();
            }
            let entry = catalog.and_then(|catalog| {
                catalog
                    .models
                    .iter()
                    .find(|candidate| candidate.slug == model.slug)
                    .or_else(|| {
                        let family = family_of(matching, &model.slug);
                        catalog
                            .models
                            .iter()
                            .find(|candidate| candidate.slug == family)
                    })
            });
            if entry.is_some_and(|entry| entry.status == "legacy") {
                if model.is_legacy == Some(true) {
                    return model.clone();
                }
                let mut updated = model.clone();
                updated.is_legacy = Some(true);
                return updated;
            }
            if model.is_legacy != Some(true) {
                return model.clone();
            }
            let mut rest = model.clone();
            rest.is_legacy = None;
            rest
        })
        .collect()
}

/// `applyCatalogDefault`.
pub fn apply_catalog_default(
    models: &[ServerProviderModel],
    catalog: Option<&ProviderCatalog>,
    matching: Option<&CatalogMatching>,
) -> Vec<ServerProviderModel> {
    let Some(requested_slug) = catalog.and_then(|catalog| catalog.default_chat_model.as_deref())
    else {
        return models.to_vec();
    };
    let slug = models
        .iter()
        .find(|model| model.slug == requested_slug)
        .map(|model| model.slug.clone())
        .or_else(|| {
            let family = matching.and_then(|matching| matching.family.as_ref())?;
            let requested_family = family(requested_slug);
            models
                .iter()
                .find(|model| !model.is_custom && family(&model.slug) == requested_family)
                .map(|model| model.slug.clone())
        });
    let Some(slug) = slug else {
        return models.to_vec();
    };
    let Some(previous) = models
        .iter()
        .find(|model| model.is_default == Some(true) && model.slug != slug)
    else {
        return models.to_vec();
    };
    let moved_aliases = previous.aliases.clone().unwrap_or_default();
    let previous_slug = previous.slug.clone();
    models
        .iter()
        .map(|model| {
            if model.slug == previous_slug {
                let mut rest = model.clone();
                rest.is_default = None;
                rest.aliases = None;
                return rest;
            }
            if model.slug == slug {
                let mut aliases: Vec<String> = Vec::new();
                for alias in model.aliases.iter().flatten().chain(moved_aliases.iter()) {
                    if !aliases.contains(alias) {
                        aliases.push(alias.clone());
                    }
                }
                let mut updated = model.clone();
                updated.is_default = Some(true);
                if !aliases.is_empty() {
                    updated.aliases = Some(aliases);
                }
                return updated;
            }
            model.clone()
        })
        .collect()
}

/// `applyModelCatalog`: `draft` is the JSON shape of `ServerProviderDraft`.
pub fn apply_model_catalog(
    draft: &Value,
    catalog: Option<&ProviderCatalog>,
    matching: Option<&CatalogMatching>,
) -> Value {
    let Some(object) = draft.as_object() else {
        return draft.clone();
    };
    let mut rest: Map<String, Value> = object.clone();
    rest.remove("updateRequiredModels");
    let models: Vec<ServerProviderModel> = rest
        .get("models")
        .and_then(|models| serde_json::from_value(models.clone()).ok())
        .unwrap_or_default();
    let models = apply_catalog_default(
        &classify_catalog_models(&models, catalog, matching),
        catalog,
        matching,
    );
    if let Ok(models) = serde_json::to_value(models) {
        rest.insert("models".to_string(), models);
    }
    Value::Object(rest)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model(overrides: Value) -> ServerProviderModel {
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
        serde_json::from_value(base).expect("model")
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
            .map(|entry| (entry.slug, entry.is_legacy.unwrap_or(false)))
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
                .map(|entry| (entry.slug, entry.is_legacy.unwrap_or(false)))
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
                .find(|entry| entry.is_default == Some(true))
                .map(|entry| entry.slug.as_str()),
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

        // A non-object draft is returned unchanged; a draft without models uses an empty list.
        assert_eq!(
            apply_model_catalog(&json!(5), Some(&catalog), None),
            json!(5)
        );
        let without_models = apply_model_catalog(&json!({"id": "x"}), None, None);
        assert_eq!(without_models["models"], json!([]));
    }
}
