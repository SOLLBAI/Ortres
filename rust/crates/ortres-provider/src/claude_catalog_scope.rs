//! Ultracode toggle conversion and custom-model scoping for the Claude catalog, ported from
//! `apps/server/src/provider/ClaudeModelCatalog.ts`.

use std::collections::HashSet;

use serde_json::Value;

use crate::claude_model_catalog::{ClaudeCatalogModel, ClaudeModelCatalog, ServerProviderModel};
use crate::custom_models::read_custom_model_entries;
use crate::provider_options::{
    BooleanProviderOptionDescriptor, BooleanType, ModelCapabilities, ProviderOptionChoice,
    ProviderOptionDescriptor,
};

/// `withUltracodeToggle`. `None` in → `None` out.
pub fn with_ultracode_toggle(
    capabilities: Option<&ModelCapabilities>,
) -> Option<ModelCapabilities> {
    let capabilities = capabilities?;
    let descriptors = capabilities.option_descriptors.clone().unwrap_or_default();
    let effort_index = descriptors.iter().position(|descriptor| match descriptor {
        ProviderOptionDescriptor::Select(select) => {
            select.id == "effort" && select.options.iter().any(|option| option.id == "ultracode")
        }
        ProviderOptionDescriptor::Boolean(_) => false,
    });
    let Some(effort_index) = effort_index else {
        return Some(capabilities.clone());
    };
    let Some(ProviderOptionDescriptor::Select(effort)) = descriptors.get(effort_index).cloned()
    else {
        return Some(capabilities.clone());
    };
    let default_option_id = effort
        .options
        .iter()
        .find(|option| option.is_default == Some(true))
        .map(|option| option.id.clone());
    let ultracode_by_default = effort
        .current_value
        .as_deref()
        .or(default_option_id.as_deref())
        == Some("ultracode");
    let has_xhigh = effort.options.iter().any(|option| option.id == "xhigh");
    let mut options: Vec<ProviderOptionChoice> = Vec::with_capacity(effort.options.len() + 1);
    for option in &effort.options {
        if option.id == "ultracode" {
            if has_xhigh {
                continue;
            }
            options.push(ProviderOptionChoice {
                id: "xhigh".to_string(),
                label: "Extra High".to_string(),
                description: None,
                is_default: option.is_default.filter(|flag| *flag),
            });
        } else if option.id == "xhigh" && ultracode_by_default {
            let mut next = option.clone();
            next.is_default = Some(true);
            options.push(next);
        } else if option.is_default == Some(true) && !ultracode_by_default {
            options.push(option.clone());
        } else {
            let mut next = option.clone();
            next.is_default = None;
            options.push(next);
        }
    }
    let mut new_effort = effort;
    new_effort.options = options;
    if new_effort.current_value.as_deref() == Some("ultracode") {
        new_effort.current_value = Some("xhigh".to_string());
    }
    let toggle = BooleanProviderOptionDescriptor {
        id: "ultracode".to_string(),
        label: "Ultracode".to_string(),
        description: None,
        kind: BooleanType::Boolean,
        current_value: ultracode_by_default.then_some(true),
    };
    let mut next_descriptors = Vec::with_capacity(descriptors.len() + 1);
    for (index, descriptor) in descriptors.into_iter().enumerate() {
        if index == effort_index {
            next_descriptors.push(ProviderOptionDescriptor::Select(new_effort.clone()));
            next_descriptors.push(ProviderOptionDescriptor::Boolean(toggle.clone()));
        } else {
            next_descriptors.push(descriptor);
        }
    }
    Some(ModelCapabilities {
        option_descriptors: Some(next_descriptors),
    })
}

/// `scopeClaudeModelCatalog`. `custom_models` is the raw `customModels` setting value.
pub fn scope_claude_model_catalog(
    catalog: &ClaudeModelCatalog,
    custom_models: &Value,
) -> ClaudeModelCatalog {
    let entries = read_custom_model_entries(custom_models);
    if entries.is_empty() {
        return catalog.clone();
    }
    let custom_aliases: HashSet<String> = entries
        .iter()
        .map(|entry| entry.slug.to_lowercase())
        .collect();
    let built_in_models: Vec<ClaudeCatalogModel> = catalog
        .models
        .iter()
        .map(|entry| {
            let Some(aliases) = entry.model.aliases.as_ref() else {
                return entry.clone();
            };
            if !aliases
                .iter()
                .any(|alias| custom_aliases.contains(&alias.to_lowercase()))
            {
                return entry.clone();
            }
            let mut next = entry.clone();
            next.model.aliases = Some(
                aliases
                    .iter()
                    .filter(|alias| !custom_aliases.contains(&alias.to_lowercase()))
                    .cloned()
                    .collect(),
            );
            next
        })
        .collect();
    let built_in_slugs: HashSet<&str> = built_in_models
        .iter()
        .map(|entry| entry.model.slug.as_str())
        .collect();
    let mut custom_catalog_models: Vec<ClaudeCatalogModel> = Vec::new();
    for entry in entries {
        if entry.capabilities.is_none() || built_in_slugs.contains(entry.slug.as_str()) {
            continue;
        }
        let capabilities = with_ultracode_toggle(entry.capabilities.as_ref())
            .and_then(|caps| serde_json::to_value(&caps).ok());
        custom_catalog_models.push(ClaudeCatalogModel {
            model: ServerProviderModel {
                slug: entry.slug,
                name: entry.name,
                short_name: None,
                sub_provider: None,
                aliases: None,
                badge: None,
                is_custom: true,
                is_default: None,
                is_legacy: None,
                supports_text_generation: None,
                capabilities,
            },
            runtime: Default::default(),
            compatibility: Default::default(),
            api_model: None,
        });
    }
    let mut models = built_in_models;
    models.extend(custom_catalog_models);
    ClaudeModelCatalog { models }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn caps(value: Value) -> ModelCapabilities {
        serde_json::from_value(value).unwrap()
    }

    fn toggled(value: Value) -> String {
        let input = caps(value);
        let result = with_ultracode_toggle(Some(&input)).unwrap();
        serde_json::to_string(&result).unwrap()
    }

    #[test]
    fn toggles_ultracode_and_keeps_xhigh() {
        let result = toggled(json!({"optionDescriptors": [
            {
                "id": "effort",
                "label": "Reasoning",
                "type": "select",
                "options": [
                    {"id": "low", "label": "Low"},
                    {"id": "high", "label": "High", "isDefault": true},
                    {"id": "xhigh", "label": "Extra High"},
                    {"id": "ultracode", "label": "Ultracode"}
                ]
            },
            {"id": "fastMode", "label": "Fast", "type": "boolean"}
        ]}));
        assert_eq!(
            result,
            r#"{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"high","label":"High","isDefault":true},{"id":"xhigh","label":"Extra High"}]},{"id":"ultracode","label":"Ultracode","type":"boolean"},{"id":"fastMode","label":"Fast","type":"boolean"}]}"#
        );
    }

    #[test]
    fn toggles_ultracode_default_without_xhigh() {
        let result = toggled(json!({"optionDescriptors": [
            json!({"id": "fastMode", "label": "Fast", "type": "boolean"}),
            {
                "id": "effort",
                "label": "Reasoning",
                "type": "select",
                "options": [
                    {"id": "high", "label": "High"},
                    {"id": "ultracode", "label": "Ultracode", "isDefault": true}
                ]
            }
        ]}));
        assert_eq!(
            result,
            r#"{"optionDescriptors":[{"id":"fastMode","label":"Fast","type":"boolean"},{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High","isDefault":true}]},{"id":"ultracode","label":"Ultracode","type":"boolean","currentValue":true}]}"#
        );
    }

    #[test]
    fn toggles_ultracode_current_value() {
        let result = toggled(json!({"optionDescriptors": [{
            "id": "effort",
            "label": "Reasoning",
            "type": "select",
            "currentValue": "ultracode",
            "options": [
                {"id": "high", "label": "High", "isDefault": true},
                {"id": "xhigh", "label": "Extra High"},
                {"id": "ultracode", "label": "Ultracode"}
            ]
        }]}));
        assert_eq!(
            result,
            r#"{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High","isDefault":true}],"currentValue":"xhigh"},{"id":"ultracode","label":"Ultracode","type":"boolean","currentValue":true}]}"#
        );
    }

    #[test]
    fn toggles_ultracode_first_default_wins() {
        let result = toggled(json!({"optionDescriptors": [{
            "id": "effort",
            "label": "Reasoning",
            "type": "select",
            "options": [
                {"id": "high", "label": "High"},
                {"id": "xhigh", "label": "Extra High", "isDefault": true},
                {"id": "ultracode", "label": "Ultracode", "isDefault": true}
            ]
        }]}));
        assert_eq!(
            result,
            r#"{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"high","label":"High"},{"id":"xhigh","label":"Extra High","isDefault":true}]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}"#
        );
    }

    #[test]
    fn leaves_capabilities_without_ultracode_alone() {
        let no_ultracode = caps(json!({"optionDescriptors": [{
            "id": "effort",
            "label": "Reasoning",
            "type": "select",
            "options": [{"id": "high", "label": "High", "isDefault": true}]
        }]}));
        assert_eq!(
            with_ultracode_toggle(Some(&no_ultracode)),
            Some(no_ultracode)
        );
        assert_eq!(with_ultracode_toggle(None), None);
        let empty = caps(json!({}));
        assert_eq!(with_ultracode_toggle(Some(&empty)), Some(empty));
    }

    fn builtin(slug: &str, aliases: Option<Vec<&str>>) -> ClaudeCatalogModel {
        ClaudeCatalogModel {
            model: ServerProviderModel {
                slug: slug.to_string(),
                name: slug.to_uppercase(),
                short_name: None,
                sub_provider: None,
                aliases: aliases.map(|values| {
                    values
                        .into_iter()
                        .map(str::to_string)
                        .collect::<Vec<String>>()
                }),
                badge: None,
                is_custom: false,
                is_default: None,
                is_legacy: None,
                supports_text_generation: None,
                capabilities: Some(json!({"optionDescriptors": []})),
            },
            runtime: Default::default(),
            compatibility: Default::default(),
            api_model: None,
        }
    }

    #[test]
    fn scopes_the_catalog_to_custom_models() {
        let catalog = ClaudeModelCatalog {
            models: vec![
                builtin("claude-opus-5-5", Some(vec!["opus", "Big"])),
                builtin("claude-sonnet-5", Some(vec!["sonnet"])),
                builtin("claude-haiku-4-5", None),
            ],
        };
        for custom in [json!([]), json!(["  "])] {
            assert_eq!(scope_claude_model_catalog(&catalog, &custom), catalog);
        }
        let custom = json!([
            "BIG",
            {"slug": "claude-sonnet-5", "name": "Mine", "capabilities": {"optionDescriptors": []}},
            {
                "slug": "my-model",
                "name": "My Model",
                "capabilities": {"optionDescriptors": [{
                    "id": "effort",
                    "label": "Reasoning",
                    "type": "select",
                    "options": [
                        {"id": "high", "label": "High", "isDefault": true},
                        {"id": "ultracode", "label": "Ultracode"}
                    ]
                }]}
            },
            {"slug": "nocaps"}
        ]);
        let result = scope_claude_model_catalog(&catalog, &custom);
        assert_eq!(result.models.len(), 4);
        let models: Vec<String> = result
            .models
            .iter()
            .map(|entry| serde_json::to_string(&entry.model).unwrap())
            .collect();
        assert_eq!(
            models,
            vec![
                r#"{"slug":"claude-opus-5-5","name":"CLAUDE-OPUS-5-5","aliases":["opus"],"isCustom":false,"capabilities":{"optionDescriptors":[]}}"#.to_string(),
                r#"{"slug":"claude-sonnet-5","name":"CLAUDE-SONNET-5","aliases":["sonnet"],"isCustom":false,"capabilities":{"optionDescriptors":[]}}"#.to_string(),
                r#"{"slug":"claude-haiku-4-5","name":"CLAUDE-HAIKU-4-5","isCustom":false,"capabilities":{"optionDescriptors":[]}}"#.to_string(),
                r#"{"slug":"my-model","name":"My Model","isCustom":true,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"high","label":"High","isDefault":true},{"id":"xhigh","label":"Extra High"}]},{"id":"ultracode","label":"Ultracode","type":"boolean"}]}}"#.to_string(),
            ]
        );
        for entry in &result.models {
            assert_eq!(serde_json::to_string(&entry.runtime).unwrap(), "{}");
            assert_eq!(serde_json::to_string(&entry.compatibility).unwrap(), "{}");
        }
    }
}
