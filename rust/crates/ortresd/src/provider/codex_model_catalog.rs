#![allow(dead_code)]
//! Port of `apps/server/src/provider/codexModelCatalog.ts`.
//!
//! A `ServerProviderDraft` is its contract JSON, as in `apply_model_catalog`.

use std::cmp::Ordering;
use std::collections::HashSet;

use ortres_provider::codex_models::codex_model_family;
use ortres_provider::provider_core::server_model_catalog::{
    CatalogMatching, ProviderCatalog, apply_model_catalog,
};
use ortres_shared::js_text::js_trim;
use ortres_shared::semver::{compare_semver_versions, parse_semver};
use serde_json::{Value, json};

/// `CODEX_MATCHING`.
fn codex_matching() -> CatalogMatching {
    CatalogMatching {
        family: Some(Box::new(|slug| codex_model_family(slug).to_owned())),
    }
}

/// `decodeCodexModelAdapter(adapter)?.codex?.minVersion`, a `TrimmedNonEmptyString`.
fn codex_min_version(adapter: Option<&Value>) -> Option<&str> {
    let min_version = adapter?.get("codex")?.get("minVersion")?.as_str()?;
    Some(js_trim(min_version)).filter(|version| !version.is_empty())
}

/// `codexUpdateRequiredModels`. Codex catalogs omit models released after the installed CLI.
fn codex_update_required_models(catalog: Option<&ProviderCatalog>, draft: &Value) -> Vec<Value> {
    let version = draft
        .get("version")
        .and_then(Value::as_str)
        .map(|version| version.strip_prefix('v').unwrap_or(version))
        .filter(|version| parse_semver(version).is_some());
    let (Some(catalog), Some(version)) = (catalog, version) else {
        return Vec::new();
    };
    let discovered: HashSet<&str> = draft
        .get("models")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|model| model.get("slug")?.as_str())
        .map(codex_model_family)
        .collect();
    catalog
        .models
        .iter()
        .filter(|entry| {
            entry.status == "current" && !discovered.contains(codex_model_family(&entry.slug))
        })
        .filter_map(|entry| {
            let min_version = codex_min_version(entry.adapter.as_ref())?;
            parse_semver(min_version)?;
            if compare_semver_versions(version, min_version) != Ordering::Less {
                return None;
            }
            let mut model = json!({ "slug": entry.slug, "name": entry.name });
            if let Some(badge) = entry.badge.as_deref().filter(|badge| !badge.is_empty()) {
                model["badge"] = json!(badge);
            }
            model["minVersion"] = json!(min_version);
            Some(model)
        })
        .collect()
}

/// `applyCodexModelCatalog`.
pub fn apply_codex_model_catalog(draft: &Value, catalog: Option<&ProviderCatalog>) -> Value {
    let update_required_models = codex_update_required_models(catalog, draft);
    let mut applied = apply_model_catalog(draft, catalog, Some(&codex_matching()));
    if !update_required_models.is_empty()
        && let Some(fields) = applied.as_object_mut()
    {
        fields.insert(
            "updateRequiredModels".to_owned(),
            Value::Array(update_required_models),
        );
    }
    applied
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_provider::provider_core::server_model_catalog::ProviderCatalogModel;
    use pretty_assertions::assert_eq;

    use super::*;

    fn model(slug: &str) -> Value {
        json!({ "slug": slug, "name": "GPT Test", "isCustom": false, "capabilities": null })
    }

    fn entry(slug: &str, status: &str, min_version: Option<&str>) -> ProviderCatalogModel {
        ProviderCatalogModel {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            short_name: None,
            sub_provider: None,
            aliases: None,
            status: status.to_owned(),
            badge: None,
            capabilities: None,
            adapter: min_version.map(|version| json!({ "codex": { "minVersion": version } })),
            profile_adapter: None,
        }
    }

    fn catalog() -> ProviderCatalog {
        let mut next = entry("gpt-next", "current", Some("1.2.0"));
        next.name = "GPT Next".to_owned();
        next.badge = Some("new".to_owned());
        ProviderCatalog {
            default_chat_model: None,
            models: vec![
                next,
                entry("gpt-unversioned", "current", None),
                entry("gpt-retired", "legacy", Some("1.2.0")),
            ],
        }
    }

    fn draft(version: Option<&str>, models: Vec<Value>) -> Value {
        json!({
            "enabled": true, "installed": true, "version": version, "status": "ready",
            "auth": { "status": "authenticated" }, "checkedAt": "2026-01-01T00:00:00.000Z",
            "models": models, "slashCommands": [], "skills": [],
        })
    }

    #[test]
    fn names_current_models_that_need_a_newer_codex_and_are_missing_from_discovery() {
        let applied = apply_codex_model_catalog(&draft(Some("1.1.9"), vec![]), Some(&catalog()));
        assert_eq!(
            applied["updateRequiredModels"],
            json!([
                { "slug": "gpt-next", "name": "GPT Next", "badge": "new", "minVersion": "1.2.0" },
            ])
        );
        let mut qualified = catalog();
        qualified.models.truncate(1);
        qualified.models[0].slug = "openai.gpt-next".to_owned();
        for (draft, catalog) in [
            (draft(Some("1.2.0"), vec![]), catalog()),
            (
                draft(Some("1.1.9"), vec![model("openai.gpt-next")]),
                catalog(),
            ),
            (draft(None, vec![]), catalog()),
            (draft(Some("1.1.9"), vec![model("gpt-next")]), qualified),
        ] {
            let applied = apply_codex_model_catalog(&draft, Some(&catalog));
            assert_eq!(applied.get("updateRequiredModels"), None);
        }
    }

    #[test]
    fn classifies_qualified_codex_families_without_changing_their_wire_ids() {
        let mut stale = model("openai.gpt-test");
        stale["isLegacy"] = json!(true);
        let applied = apply_codex_model_catalog(
            &draft(Some("1.2.0"), vec![stale, model("openai.gpt-retired")]),
            Some(&catalog()),
        );
        let models = applied["models"].as_array().unwrap();
        let legacy: Vec<(&str, bool)> = models
            .iter()
            .map(|model| {
                (
                    model["slug"].as_str().unwrap(),
                    model.get("isLegacy") == Some(&json!(true)),
                )
            })
            .collect();
        assert_eq!(
            legacy,
            [("openai.gpt-test", false), ("openai.gpt-retired", true)]
        );
    }

    #[test]
    fn versions_with_a_dot_are_families_of_their_own() {
        let mut catalog = catalog();
        catalog.models = vec![entry("gpt-5.5", "current", Some("1.2.0"))];
        let applied = apply_codex_model_catalog(
            &draft(Some("v1.1.9"), vec![model("gpt-4.5")]),
            Some(&catalog),
        );
        assert_eq!(
            applied["updateRequiredModels"],
            json!([{ "slug": "gpt-5.5", "name": "gpt-5.5", "minVersion": "1.2.0" }])
        );
    }

    #[test]
    fn a_new_result_replaces_the_previous_update_required_models() {
        let mut previous = draft(Some("1.2.0"), vec![]);
        previous["updateRequiredModels"] = json!([{ "slug": "gpt-next" }]);
        for catalog in [Some(&catalog()), None] {
            let applied = apply_codex_model_catalog(&previous, catalog);
            assert_eq!(applied, draft(Some("1.2.0"), vec![]));
        }
    }
}
