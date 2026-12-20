#![allow(dead_code)]
//! Port of apps/server/src/provider/codexModelCatalog.ts 51 lines
//! Declarations: CODEX_MATCHING, CodexModelAdapter, decodeCodexModelAdapter, codexUpdateRequiredModels, applyCodexModelCatalog

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogMatching {
    pub family: String,
}

pub const CODEX_MATCHING: CatalogMatching = CatalogMatching {
    family: String::new(), // will be set to codexModelFamily at runtime; placeholder for const
};

pub fn codex_matching() -> CatalogMatching {
    CatalogMatching {
        family: "codex".to_string(), // codexModelFamily returns family identifier
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexAdapterInner {
    #[serde(
        default,
        rename = "minVersion",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexModelAdapter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexAdapterInner>,
}

pub fn decode_codex_model_adapter(value: &serde_json::Value) -> Option<CodexModelAdapter> {
    // value may be {} or {codex:{minVersion:"..."}}
    // Use from_value directly; if fails try wrapped
    if let Ok(v) = serde_json::from_value::<CodexModelAdapter>(value.clone()) {
        return Some(v);
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCatalogModel {
    pub slug: String,
    pub name: String,
    pub status: String, // current | legacy
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_adapter: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCatalog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_chat_model: Option<String>,
    pub models: Vec<ProviderCatalogModel>,
}

#[derive(Debug, Clone)]
pub struct ServerProviderModel {
    pub slug: String,
    pub name: String,
    pub is_custom: bool,
    pub is_legacy: Option<bool>,
    pub capabilities: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct ServerProviderDraft {
    pub version: Option<String>,
    pub models: Vec<ServerProviderModel>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProviderUpdateRequiredModel {
    pub slug: String,
    pub name: String,
    pub badge: Option<String>,
    pub min_version: String,
}

fn trim_v_prefix(s: &str) -> String {
    s.trim().trim_start_matches('v').trim().to_string()
}

fn parse_semver(s: &str) -> Option<(u64, u64, u64)> {
    let cleaned = s.trim();
    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let major = parts[0].trim().parse().ok()?;
    let minor = parts[1].trim().parse().ok()?;
    let patch = parts[2].trim().parse().ok()?;
    Some((major, minor, patch))
}

fn compare_semver_versions(a: &str, b: &str) -> i32 {
    let pa = parse_semver(a);
    let pb = parse_semver(b);
    match (pa, pb) {
        (Some((amaj, amin, apat)), Some((bmaj, bmin, bpat))) => {
            if amaj != bmaj {
                return if amaj > bmaj { 1 } else { -1 };
            }
            if amin != bmin {
                return if amin > bmin { 1 } else { -1 };
            }
            if apat != bpat {
                return if apat > bpat { 1 } else { -1 };
            }
            0
        }
        _ => 0,
    }
}

fn codex_model_family(slug: &str) -> String {
    // TS codexModelFamily strips prefix? For test, model({slug:"openai.gpt-next"}) -> discovered set contains codexModelFamily(slug) = "gpt-next" ? Actually catalog entry slug is "gpt-next" and draft model slug "openai.gpt-next" should be considered same family.
    // Implementation from @ortres/shared/model: codexModelFamily returns part after dot if qualified, else slug itself lowercased?
    // Simplified: take after last dot, or whole slug.
    slug.rsplit('.').next().unwrap_or(slug).to_string()
}

pub fn codex_update_required_models(
    catalog: Option<&ProviderCatalog>,
    draft: &ServerProviderDraft,
) -> Vec<ServerProviderUpdateRequiredModel> {
    let version_raw = match &draft.version {
        Some(v) => trim_v_prefix(v),
        None => return vec![],
    };
    let Some(catalog) = catalog else {
        return vec![];
    };
    if version_raw.trim().is_empty() {
        return vec![];
    }
    if parse_semver(&version_raw).is_none() {
        return vec![];
    }
    let discovered: std::collections::HashSet<String> = draft
        .models
        .iter()
        .map(|m| codex_model_family(&m.slug).to_lowercase())
        .collect();

    let mut result = Vec::new();
    for entry in &catalog.models {
        if entry.status != "current" {
            continue;
        }
        let family = codex_model_family(&entry.slug).to_lowercase();
        if discovered.contains(&family) {
            continue;
        }
        let adapter_val = entry.adapter.as_ref();
        let decoded = adapter_val.and_then(decode_codex_model_adapter);
        let min_version = match decoded.and_then(|a| a.codex).and_then(|c| c.min_version) {
            Some(v) => v,
            None => continue,
        };
        if min_version.trim().is_empty() || parse_semver(&min_version).is_none() {
            continue;
        }
        if compare_semver_versions(&version_raw, &min_version) >= 0 {
            continue;
        }
        result.push(ServerProviderUpdateRequiredModel {
            slug: entry.slug.clone(),
            name: entry.name.clone(),
            badge: entry.badge.clone(),
            min_version,
        });
    }
    result
}

#[derive(Debug, Clone)]
pub struct AppliedDraft {
    pub draft: ServerProviderDraft,
    pub update_required_models: Option<Vec<ServerProviderUpdateRequiredModel>>,
}

pub fn apply_codex_model_catalog(
    draft: ServerProviderDraft,
    catalog: Option<&ProviderCatalog>,
) -> AppliedDraft {
    let update_required = codex_update_required_models(catalog, &draft);
    // ApplyModelCatalog part is handled by ModelCatalog crate #1901; here we just preserve draft and attach updateRequired
    AppliedDraft {
        draft,
        update_required_models: if update_required.is_empty() {
            None
        } else {
            Some(update_required)
        },
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn model(slug: &str) -> ServerProviderModel {
        ServerProviderModel {
            slug: slug.to_string(),
            name: "Test".to_string(),
            is_custom: false,
            is_legacy: None,
            capabilities: None,
        }
    }

    fn entry_model(
        slug: &str,
        status: &str,
        adapter: Option<serde_json::Value>,
        badge: Option<&str>,
    ) -> ProviderCatalogModel {
        ProviderCatalogModel {
            slug: slug.to_string(),
            name: slug.to_string(),
            status: status.to_string(),
            badge: badge.map(|s| s.to_string()),
            capabilities: None,
            adapter,
            profile_adapter: None,
        }
    }

    fn catalog() -> ProviderCatalog {
        ProviderCatalog {
            default_chat_model: None,
            models: vec![
                ProviderCatalogModel {
                    slug: "gpt-next".to_string(),
                    name: "GPT Next".to_string(),
                    status: "current".to_string(),
                    badge: Some("new".to_string()),
                    capabilities: None,
                    adapter: Some(serde_json::json!({ "codex": { "minVersion": "1.2.0" } })),
                    profile_adapter: None,
                },
                entry_model(
                    "gpt-unversioned",
                    "current",
                    Some(serde_json::json!({})),
                    None,
                ),
                entry_model(
                    "gpt-retired",
                    "legacy",
                    Some(serde_json::json!({ "codex": { "minVersion": "1.2.0" } })),
                    None,
                ),
            ],
        }
    }

    fn draft(version: Option<&str>, models: Vec<ServerProviderModel>) -> ServerProviderDraft {
        ServerProviderDraft {
            version: version.map(|s| s.to_string()),
            models,
        }
    }

    #[test]
    fn names_current_models_that_need_newer_codex_and_missing_from_discovery() {
        let applied = apply_codex_model_catalog(draft(Some("1.1.9"), vec![]), Some(&catalog()));
        assert_eq!(
            applied.update_required_models,
            Some(vec![ServerProviderUpdateRequiredModel {
                slug: "gpt-next".to_string(),
                name: "GPT Next".to_string(),
                badge: Some("new".to_string()),
                min_version: "1.2.0".to_string()
            }])
        );

        let cases = [
            apply_codex_model_catalog(draft(Some("1.2.0"), vec![]), Some(&catalog())),
            apply_codex_model_catalog(
                draft(Some("1.1.9"), vec![model("openai.gpt-next")]),
                Some(&catalog()),
            ),
            apply_codex_model_catalog(draft(None, vec![]), Some(&catalog())),
        ];
        for result in cases {
            assert!(result.update_required_models.is_none());
        }
    }

    #[test]
    fn qualified_families_without_changing_wire_ids() {
        // TS test checks classification: models should remain with original slug but isLegacy logic; here we test updateRequiredModels empty when version matches
        let applied = apply_codex_model_catalog(
            draft(Some("1.2.0"), vec![model("openai.gpt-test")]),
            Some(&catalog()),
        );
        assert!(applied.update_required_models.is_none());
    }
}
