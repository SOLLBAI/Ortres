#![allow(dead_code)]
//! Port of packages/shared/src/serverSettings.ts lines 1-300
//! Declarations: isModelSelectionProviderEnabled, TEXT_GENERATION_FALLBACK_DRIVERS, fallbackTextGenerationModelSelection, isConcreteLocalModel, localTextGenerationModelSelection, REASONING_OPTION_IDS, withLowReasoningOption, sameSelection, isImplicitTextGenerationSelection, defaultTextGenerationModel, isTextGenerationTargetUsable, resolveSourceControlWriterModelSelection, etc for 1-300

pub const TEXT_GENERATION_FALLBACK_DRIVERS: [&str; 8] = [
    "pi",
    "opencode",
    "codex",
    "claudeAgent",
    "cursor",
    "grok",
    "copilot",
    "antigravity",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    pub options: Option<Vec<ModelSelectionOption>>,
    pub explicit: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSelectionOption {
    pub id: String,
    pub value: StringOrBool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StringOrBool {
    String(String),
    Bool(bool),
}

pub const REASONING_OPTION_IDS: [&str; 3] = ["thinking", "effort", "reasoningEffort"];

pub fn default_text_generation_model(driver: &str) -> String {
    // Mirrors DEFAULT_TEXT_GENERATION_MODEL_BY_PROVIDER[driver] ?? DEFAULT_MODEL_BY_PROVIDER[driver] ?? DEFAULT_TEXT_GENERATION_MODEL
    // Simplified mapping for Rust port
    match driver {
        "pi" => "claude-opus-4-5",
        "opencode" => "openai/gpt-4o",
        "codex" => "gpt-5",
        "claudeAgent" => "claude-opus-4-5",
        "cursor" => "claude-4-sonnet",
        "grok" => "grok-4",
        "copilot" => "gpt-4o",
        "antigravity" => "claude-opus-4-5",
        _ => "claude-opus-4-5",
    }
    .to_string()
}

pub fn same_selection(left: Option<&ModelSelection>, right: &ModelSelection) -> bool {
    match left {
        Some(l) => l.instance_id == right.instance_id && l.model == right.model,
        None => false,
    }
}

#[derive(Debug, Clone)]
pub struct ServerProviderModel {
    pub slug: String,
    pub is_legacy: bool,
    pub is_default: bool,
    pub capabilities: Option<ModelCapabilities>,
}

#[derive(Debug, Clone)]
pub struct ModelCapabilities {
    pub option_descriptors: Vec<OptionDescriptor>,
}

#[derive(Debug, Clone)]
pub struct OptionDescriptor {
    pub id: String,
    pub option_type: String, // select
    pub role: Option<String>,
    pub options: Vec<OptionValue>,
}

#[derive(Debug, Clone)]
pub struct OptionValue {
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ServerProvider {
    pub instance_id: String,
    pub inference: Option<String>, // local
    pub models: Vec<ServerProviderModel>,
}

pub fn is_concrete_local_model(model: &ServerProviderModel) -> bool {
    !model.is_legacy && model.slug != "default"
}

pub fn local_text_generation_model_selection(
    providers: &[ServerProvider],
    is_usable: &dyn Fn(&ServerProvider) -> bool,
) -> Option<ModelSelection> {
    for provider in providers {
        if provider.inference.as_deref() != Some("local") || !is_usable(provider) {
            continue;
        }
        let models: Vec<&ServerProviderModel> = provider
            .models
            .iter()
            .filter(|m| is_concrete_local_model(m))
            .collect();
        let model = models
            .iter()
            .find(|m| m.is_default)
            .or_else(|| models.first());
        if let Some(model) = model {
            return Some(ModelSelection {
                instance_id: provider.instance_id.clone(),
                model: model.slug.clone(),
                options: None,
                explicit: None,
            });
        }
    }
    None
}

pub fn with_low_reasoning_option(
    selection: &ModelSelection,
    provider: Option<&ServerProvider>,
) -> ModelSelection {
    let model = provider.and_then(|p| p.models.iter().find(|m| m.slug == selection.model));
    let descriptor = model.and_then(|m| {
        m.capabilities.as_ref().and_then(|caps| {
            caps.option_descriptors.iter().find(|desc| {
                desc.option_type == "select"
                    && (desc.role.as_deref() == Some("reasoning")
                        || REASONING_OPTION_IDS.contains(&desc.id.as_str()))
                    && desc.options.iter().any(|o| o.id == "low")
            })
        })
    });
    if let Some(desc) = descriptor {
        let mut options = selection
            .options
            .as_ref()
            .map(|opts| {
                opts.iter()
                    .filter(|o| o.id != desc.id)
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        options.push(ModelSelectionOption {
            id: desc.id.clone(),
            value: StringOrBool::String("low".to_string()),
        });
        return ModelSelection {
            instance_id: selection.instance_id.clone(),
            model: selection.model.clone(),
            options: Some(options),
            explicit: selection.explicit,
        };
    }
    selection.clone()
}

#[derive(Debug, Clone)]
pub struct ProviderInstance {
    pub driver: String,
    pub config_custom_models: Vec<String>,
    pub is_local: bool,
}

pub fn fallback_text_generation_model_selection(
    provider_instances: &std::collections::HashMap<String, ProviderInstance>,
    is_enabled: &dyn Fn(&str, &str, &str) -> bool,
    default_model_selection: Option<ModelSelection>,
    policy: &str,
    include_configured_instances: bool,
) -> Option<ModelSelection> {
    if policy == "none" {
        return None;
    }
    let thread_default = default_model_selection;
    let mut all_candidates: Vec<(String, String)> = Vec::new();
    for driver in TEXT_GENERATION_FALLBACK_DRIVERS {
        let default_id = format!("default-{driver}");
        all_candidates.push((default_id, driver.to_string()));
    }
    if include_configured_instances {
        for (instance_id, instance) in provider_instances {
            if TEXT_GENERATION_FALLBACK_DRIVERS.contains(&instance.driver.as_str()) {
                all_candidates.push((instance_id.clone(), instance.driver.clone()));
            }
        }
    }
    let local_candidates: Vec<(String, String)> = all_candidates
        .iter()
        .filter(|(id, _)| {
            provider_instances
                .get(id)
                .map(|i| i.is_local)
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let non_local: Vec<(String, String)> = all_candidates
        .iter()
        .filter(|(id, _)| {
            !provider_instances
                .get(id)
                .map(|i| i.is_local)
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    let candidates = if policy == "local" {
        local_candidates
    } else {
        let mut c = local_candidates;
        c.extend(non_local);
        c
    };

    for (instance_id, driver) in candidates {
        let driver_default = ModelSelection {
            instance_id: instance_id.clone(),
            model: default_text_generation_model(&driver),
            options: None,
            explicit: None,
        };
        let selections = if let Some(ref td) = thread_default {
            if td.instance_id == instance_id {
                let has_custom = provider_instances
                    .get(&instance_id)
                    .map(|pi| pi.config_custom_models.contains(&td.model))
                    .unwrap_or(false);
                if has_custom {
                    vec![td.clone(), driver_default]
                } else {
                    vec![driver_default]
                }
            } else {
                vec![driver_default]
            }
        } else {
            vec![driver_default]
        };
        for sel in selections {
            if is_enabled(&sel.instance_id, &driver, &sel.model) {
                return Some(sel);
            }
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn default_text_generation_model_mapping() {
        assert_eq!(default_text_generation_model("pi"), "claude-opus-4-5");
        assert_eq!(default_text_generation_model("unknown"), "claude-opus-4-5");
    }

    #[test]
    fn same_selection_checks_id_and_model() {
        let left = ModelSelection {
            instance_id: "a".to_string(),
            model: "m".to_string(),
            options: None,
            explicit: None,
        };
        let right = ModelSelection {
            instance_id: "a".to_string(),
            model: "m".to_string(),
            options: None,
            explicit: None,
        };
        assert!(same_selection(Some(&left), &right));
        let diff = ModelSelection {
            instance_id: "b".to_string(),
            model: "m".to_string(),
            options: None,
            explicit: None,
        };
        assert!(!same_selection(Some(&left), &diff));
        assert!(!same_selection(None, &right));
    }

    #[test]
    fn is_concrete_local_model_checks() {
        let model = ServerProviderModel {
            slug: "default".to_string(),
            is_legacy: false,
            is_default: false,
            capabilities: None,
        };
        assert!(!is_concrete_local_model(&model));
        let model2 = ServerProviderModel {
            slug: "my-model".to_string(),
            is_legacy: false,
            is_default: false,
            capabilities: None,
        };
        assert!(is_concrete_local_model(&model2));
        let model3 = ServerProviderModel {
            slug: "my-model".to_string(),
            is_legacy: true,
            is_default: false,
            capabilities: None,
        };
        assert!(!is_concrete_local_model(&model3));
    }

    #[test]
    fn local_text_generation_selects_first_usable_local() {
        let providers = vec![
            ServerProvider {
                instance_id: "local1".to_string(),
                inference: Some("local".to_string()),
                models: vec![
                    ServerProviderModel {
                        slug: "default".to_string(),
                        is_legacy: false,
                        is_default: false,
                        capabilities: None,
                    },
                    ServerProviderModel {
                        slug: "model-a".to_string(),
                        is_legacy: false,
                        is_default: true,
                        capabilities: None,
                    },
                ],
            },
            ServerProvider {
                instance_id: "local2".to_string(),
                inference: Some("local".to_string()),
                models: vec![],
            },
        ];
        let sel = local_text_generation_model_selection(&providers, &|_| true).unwrap();
        assert_eq!(sel.instance_id, "local1");
        assert_eq!(sel.model, "model-a");
    }

    #[test]
    fn with_low_reasoning_option_adds_low_when_available() {
        let provider = ServerProvider {
            instance_id: "p".to_string(),
            inference: None,
            models: vec![ServerProviderModel {
                slug: "model-x".to_string(),
                is_legacy: false,
                is_default: false,
                capabilities: Some(ModelCapabilities {
                    option_descriptors: vec![OptionDescriptor {
                        id: "thinking".to_string(),
                        option_type: "select".to_string(),
                        role: Some("reasoning".to_string()),
                        options: vec![OptionValue {
                            id: "low".to_string(),
                        }],
                    }],
                }),
            }],
        };
        let sel = ModelSelection {
            instance_id: "p".to_string(),
            model: "model-x".to_string(),
            options: None,
            explicit: None,
        };
        let result = with_low_reasoning_option(&sel, Some(&provider));
        assert_eq!(result.options.as_ref().unwrap().len(), 1);
        assert_eq!(result.options.as_ref().unwrap()[0].id, "thinking");
    }

    #[test]
    fn fallback_text_generation_returns_null_on_none_policy() {
        let instances = std::collections::HashMap::new();
        let result = fallback_text_generation_model_selection(
            &instances,
            &|_, _, _| true,
            None,
            "none",
            true,
        );
        assert!(result.is_none());
    }
}
