#![allow(dead_code)]
use serde::{Deserialize, Serialize};

// ---- input: one entry of the `model/list` response's `data` (camelCase on the wire) ----

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexReasoningEffortOption {
    pub description: String,
    pub reasoning_effort: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CodexServiceTier {
    pub description: String,
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CodexAccessPrograms {
    pub cyber: Vec<String>,
}

/// Only the fields Node reads; every other key is ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexModel {
    pub model: String,
    pub display_name: String,
    pub is_default: bool,
    pub default_reasoning_effort: String,
    pub supported_reasoning_efforts: Vec<CodexReasoningEffortOption>,
    #[serde(default)]
    pub default_service_tier: Option<String>,
    #[serde(default)]
    pub service_tiers: Option<Vec<CodexServiceTier>>,
    #[serde(default)]
    pub additional_speed_tiers: Option<Vec<String>>,
    #[serde(default)]
    pub available_access_programs: Option<CodexAccessPrograms>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CodexModelListResponse {
    pub data: Vec<CodexModel>,
}

// ---- output: contract shapes, fields in contract schema order ----

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOptionChoice {
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
}

/// `SelectProviderOptionDescriptor`; `type` is always `"select"` here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOptionDescriptor {
    pub id: String,
    pub label: String,
    #[serde(rename = "type")]
    pub descriptor_type: String,
    pub options: Vec<ProviderOptionChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapabilities {
    pub option_descriptors: Vec<SelectOptionDescriptor>,
}

/// The `ServerProviderModel` fields Codex fills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModel {
    pub slug: String,
    pub name: String,
    pub is_custom: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    /// Serialized as `null` when `None`.
    pub capabilities: Option<ModelCapabilities>,
}

const PREFERRED_DEFAULT_CODEX_MODELS: [&str; 3] = ["gpt-6-astra", "gpt-5.6-sol", "gpt-5.6-terra"];
const DEFAULT_SERVICE_TIER_ID: &str = "default";

fn reasoning_effort_label(reasoning_effort: &str) -> &str {
    match reasoning_effort {
        "none" => "None",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        "ultra" => "Ultra",
        other => other,
    }
}

fn service_tier_description(tier: &CodexServiceTier) -> &str {
    if tier.id == "ultrafast" {
        "Even faster, more expensive"
    } else {
        &tier.description
    }
}

fn cyber_access_program_label(program: &str) -> &str {
    match program {
        "standard" => "Standard",
        "daybreakBlue" => "Daybreak Blue",
        "daybreakRed" => "Daybreak Red",
        other => other,
    }
}

pub fn codex_model_family(slug: &str) -> &str {
    slug.strip_prefix("openai.")
        .filter(|rest| rest.starts_with("gpt-"))
        .unwrap_or(slug)
}

pub fn format_codex_model_name(name: &str) -> String {
    let mut result = String::with_capacity(name.len());
    let bytes = name.as_bytes();
    let prefix_len = if bytes.len() >= 3
        && bytes[0].eq_ignore_ascii_case(&b'g')
        && bytes[1].eq_ignore_ascii_case(&b'p')
        && bytes[2].eq_ignore_ascii_case(&b't')
    {
        result.push_str("GPT");
        3
    } else {
        0
    };
    let mut chars = name[prefix_len..].chars().peekable();
    while let Some(ch) = chars.next() {
        result.push(ch);
        if ch == '-'
            && let Some(&next) = chars.peek()
            && next.is_ascii_lowercase()
        {
            let letter = chars.next().unwrap_or(next);
            result.push(letter.to_ascii_uppercase());
        }
    }
    result
}

pub fn codex_plan_label(plan_type: Option<&str>) -> Option<&'static str> {
    match plan_type {
        Some("free") => Some("ChatGPT Free Subscription"),
        Some("go") => Some("ChatGPT Go Subscription"),
        Some("plus") => Some("ChatGPT Plus Subscription"),
        Some("pro") => Some("ChatGPT Pro 200 Subscription"),
        Some("prolite") => Some("ChatGPT Pro 100 Subscription"),
        Some("promax") => Some("ChatGPT Pro 500 Subscription"),
        Some("self_serve_business_prolite") => Some("ChatGPT Business Premium Subscription"),
        Some("team" | "self_serve_business_usage_based" | "business") => {
            Some("ChatGPT Business Subscription")
        }
        Some(
            "ent26" | "enterprise_cbp_automation" | "enterprise_cbp_usage_based" | "enterprise",
        ) => Some("ChatGPT Enterprise Subscription"),
        Some("edu" | "edu_plus" | "edu_pro") => Some("ChatGPT Edu Subscription"),
        Some("unknown") => Some("ChatGPT Subscription"),
        _ => None,
    }
}

pub fn codex_default_reasoning_effort_override(model: &str) -> Option<&'static str> {
    if codex_model_family(model) == "gpt-6-astra" {
        Some("medium")
    } else {
        None
    }
}

struct Tier {
    id: String,
    name: String,
    description: String,
}

pub fn map_codex_model_capabilities(model: &CodexModel) -> ModelCapabilities {
    let mut option_descriptors = Vec::new();

    let default_effort = codex_default_reasoning_effort_override(&model.model)
        .map(str::to_owned)
        .unwrap_or_else(|| model.default_reasoning_effort.clone());
    let reasoning_options: Vec<ProviderOptionChoice> = model
        .supported_reasoning_efforts
        .iter()
        .map(|option| {
            let effort = option.reasoning_effort.as_str();
            ProviderOptionChoice {
                id: effort.to_owned(),
                label: reasoning_effort_label(effort).to_owned(),
                description: None,
                is_default: if effort == default_effort {
                    Some(true)
                } else {
                    None
                },
            }
        })
        .collect();
    if !reasoning_options.is_empty() {
        let current_value = reasoning_options
            .iter()
            .find(|option| option.is_default == Some(true))
            .map(|option| option.id.clone());
        option_descriptors.push(SelectOptionDescriptor {
            id: "reasoningEffort".to_owned(),
            label: "Reasoning".to_owned(),
            descriptor_type: "select".to_owned(),
            options: reasoning_options,
            current_value,
        });
    }

    let tiers: Vec<Tier> = match &model.service_tiers {
        Some(list) if !list.is_empty() => list
            .iter()
            .map(|tier| Tier {
                id: tier.id.clone(),
                name: tier.name.clone(),
                description: service_tier_description(tier).to_owned(),
            })
            .collect(),
        _ => model
            .additional_speed_tiers
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|id| {
                let name = if id == "fast" {
                    "Fast".to_owned()
                } else {
                    id.clone()
                };
                Tier {
                    id,
                    name,
                    description: String::new(),
                }
            })
            .collect(),
    };
    let default_tier = model
        .default_service_tier
        .as_deref()
        .filter(|candidate| tiers.iter().any(|tier| tier.id == *candidate))
        .map(str::to_owned)
        .unwrap_or_else(|| DEFAULT_SERVICE_TIER_ID.to_owned());
    if !tiers.is_empty() {
        let mut options = vec![ProviderOptionChoice {
            id: DEFAULT_SERVICE_TIER_ID.to_owned(),
            label: "Standard".to_owned(),
            description: None,
            is_default: if default_tier == DEFAULT_SERVICE_TIER_ID {
                Some(true)
            } else {
                None
            },
        }];
        for tier in &tiers {
            options.push(ProviderOptionChoice {
                id: tier.id.clone(),
                label: tier.name.clone(),
                description: if tier.description.is_empty() {
                    None
                } else {
                    Some(tier.description.clone())
                },
                is_default: if default_tier == tier.id {
                    Some(true)
                } else {
                    None
                },
            });
        }
        option_descriptors.push(SelectOptionDescriptor {
            id: "serviceTier".to_owned(),
            label: "Service Tier".to_owned(),
            descriptor_type: "select".to_owned(),
            options,
            current_value: Some(default_tier),
        });
    }

    let programs: &[String] = model
        .available_access_programs
        .as_ref()
        .map(|access| access.cyber.as_slice())
        .unwrap_or(&[]);
    if !programs.is_empty() {
        let has_standard = programs.iter().any(|program| program == "standard");
        let default_program_owned: String = if has_standard {
            "standard".to_owned()
        } else {
            programs.first().cloned().unwrap_or_default()
        };
        let mut ordered: Vec<String> = Vec::new();
        if !has_standard {
            ordered.push("standard".to_owned());
        }
        ordered.extend(programs.iter().cloned());
        let options: Vec<ProviderOptionChoice> = ordered
            .iter()
            .map(|program| ProviderOptionChoice {
                id: program.clone(),
                label: cyber_access_program_label(program).to_owned(),
                description: None,
                is_default: if *program == default_program_owned {
                    Some(true)
                } else {
                    None
                },
            })
            .collect();
        option_descriptors.push(SelectOptionDescriptor {
            id: "cyberAccessProgram".to_owned(),
            label: "Cyber Access".to_owned(),
            descriptor_type: "select".to_owned(),
            options,
            current_value: if default_program_owned.is_empty() {
                None
            } else {
                Some(default_program_owned)
            },
        });
    }

    ModelCapabilities { option_descriptors }
}

pub fn parse_codex_model_list_response(response: &CodexModelListResponse) -> Vec<ProviderModel> {
    response
        .data
        .iter()
        .map(|model| ProviderModel {
            slug: model.model.clone(),
            name: format_codex_model_name(&model.display_name),
            is_custom: false,
            is_default: model.is_default.then_some(true),
            capabilities: Some(map_codex_model_capabilities(model)),
        })
        .collect()
}

pub fn apply_preferred_codex_default_model(models: Vec<ProviderModel>) -> Vec<ProviderModel> {
    let preferred_slug = PREFERRED_DEFAULT_CODEX_MODELS
        .iter()
        .flat_map(|slug| {
            models
                .iter()
                .filter(|model| !model.is_custom && codex_model_family(&model.slug) == *slug)
        })
        .next()
        .map(|model| model.slug.clone());
    let Some(preferred_slug) = preferred_slug else {
        return models;
    };
    models
        .into_iter()
        .map(|mut model| {
            if model.slug == preferred_slug {
                model.is_default = Some(true);
            } else if model.is_default == Some(true) {
                model.is_default = None;
            }
            model
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn model(input: Value) -> CodexModel {
        serde_json::from_value::<CodexModel>(input).expect("valid CodexModel")
    }

    fn descriptors(input: Value) -> Value {
        serde_json::to_value(map_codex_model_capabilities(&model(input)).option_descriptors)
            .expect("serializes")
    }

    #[test]
    fn current_capability_fields() {
        let input = json!({"additionalSpeedTiers":[],"defaultReasoningEffort":"super-high","description":"Test model","displayName":"GPT Test","hidden":false,"id":"gpt-test","isDefault":true,"model":"gpt-test","availableAccessPrograms":{"cyber":["standard","daybreakBlue"]},"defaultServiceTier":"flex","serviceTiers":[{"id":"priority","name":"Fast","description":"Lower latency responses."},{"id":"flex","name":"Flex","description":"Lower-cost asynchronous routing."}],"supportedReasoningEfforts":[{"description":"Maximum reasoning","reasoningEffort":"super-high"}]});
        assert_eq!(
            descriptors(input),
            json!([
              {"id":"reasoningEffort","label":"Reasoning","type":"select","options":[{"id":"super-high","label":"super-high","isDefault":true}],"currentValue":"super-high"},
              {"id":"serviceTier","label":"Service Tier","type":"select","options":[{"id":"default","label":"Standard"},{"id":"priority","label":"Fast","description":"Lower latency responses."},{"id":"flex","label":"Flex","description":"Lower-cost asynchronous routing.","isDefault":true}],"currentValue":"flex"},
              {"id":"cyberAccessProgram","label":"Cyber Access","type":"select","options":[{"id":"standard","label":"Standard","isDefault":true},{"id":"daybreakBlue","label":"Daybreak Blue"}],"currentValue":"standard"}
            ])
        );
    }

    #[test]
    fn no_catalog_default_tier() {
        let input = json!({"additionalSpeedTiers":["fast"],"defaultReasoningEffort":"medium","defaultServiceTier":null,"description":"Test model","displayName":"GPT Test","hidden":false,"id":"gpt-test","isDefault":true,"model":"gpt-test","serviceTiers":[{"id":"priority","name":"Fast","description":"1.5x speed, increased usage"},{"id":"ultrafast","name":"Ultrafast","description":"The fastest available responses for latency-sensitive work."}],"supportedReasoningEfforts":[]});
        assert_eq!(
            descriptors(input),
            json!([{"id":"serviceTier","label":"Service Tier","type":"select","options":[{"id":"default","label":"Standard","isDefault":true},{"id":"priority","label":"Fast","description":"1.5x speed, increased usage"},{"id":"ultrafast","label":"Ultrafast","description":"Even faster, more expensive"}],"currentValue":"default"}])
        );
    }

    #[test]
    fn speed_tiers_fallback_and_astra_override() {
        let input = json!({"additionalSpeedTiers":["fast","turbo"],"defaultReasoningEffort":"high","description":"","displayName":"gpt-6-astra","hidden":false,"id":"gpt-6-astra","isDefault":false,"model":"gpt-6-astra","supportedReasoningEfforts":[{"description":"","reasoningEffort":"low"},{"description":"","reasoningEffort":"medium"},{"description":"","reasoningEffort":"high"}],"availableAccessPrograms":{"cyber":["daybreakRed"]}});
        assert_eq!(
            descriptors(input),
            json!([
              {"id":"reasoningEffort","label":"Reasoning","type":"select","options":[{"id":"low","label":"Low"},{"id":"medium","label":"Medium","isDefault":true},{"id":"high","label":"High"}],"currentValue":"medium"},
              {"id":"serviceTier","label":"Service Tier","type":"select","options":[{"id":"default","label":"Standard","isDefault":true},{"id":"fast","label":"Fast"},{"id":"turbo","label":"turbo"}],"currentValue":"default"},
              {"id":"cyberAccessProgram","label":"Cyber Access","type":"select","options":[{"id":"standard","label":"Standard"},{"id":"daybreakRed","label":"Daybreak Red","isDefault":true}],"currentValue":"daybreakRed"}
            ])
        );
    }

    #[test]
    fn whole_response() {
        let response: CodexModelListResponse = serde_json::from_value(
            json!({"data":[{"model":"gpt-5.6-terra","displayName":"gpt-5.6-terra","isDefault":true,"defaultReasoningEffort":"low","supportedReasoningEfforts":[],"id":"x","description":"","hidden":false}],"nextCursor":null}),
        )
        .expect("valid response");
        let models = parse_codex_model_list_response(&response);
        assert_eq!(
            serde_json::to_string(&models).expect("serializes"),
            "[{\"slug\":\"gpt-5.6-terra\",\"name\":\"GPT-5.6-Terra\",\"isCustom\":false,\"isDefault\":true,\"capabilities\":{\"optionDescriptors\":[]}}]"
        );
    }

    #[test]
    fn formats_model_names() {
        assert_eq!(format_codex_model_name("gpt-5.4"), "GPT-5.4");
        assert_eq!(format_codex_model_name("Gpt-6-astra"), "GPT-6-Astra");
        assert_eq!(
            format_codex_model_name("codex-mini-latest"),
            "codex-Mini-Latest"
        );
        assert_eq!(format_codex_model_name("o3"), "o3");
    }

    fn provider_model(
        slug: &str,
        name: &str,
        is_custom: bool,
        is_default: Option<bool>,
    ) -> ProviderModel {
        ProviderModel {
            slug: slug.to_owned(),
            name: name.to_owned(),
            is_custom,
            is_default,
            capabilities: None,
        }
    }

    #[test]
    fn preferred_default() {
        let models = apply_preferred_codex_default_model(vec![
            provider_model("gpt-5.6-terra", "GPT-5.6-Terra", false, None),
            provider_model("gpt-5.4", "GPT-5.4", false, Some(true)),
        ]);
        let defaults: Vec<Option<bool>> = models.iter().map(|m| m.is_default).collect();
        assert_eq!(defaults, vec![Some(true), None]);

        let models = apply_preferred_codex_default_model(vec![
            provider_model("openai.gpt-5.6-luna", "Luna", false, Some(true)),
            provider_model("openai.gpt-5.6-sol", "Sol", false, None),
        ]);
        assert_eq!(models[0].is_default, None);
        assert_eq!(models[1].is_default, Some(true));

        let models = apply_preferred_codex_default_model(vec![
            provider_model("gpt-5.6-sol", "gpt-5.6-sol", true, None),
            provider_model("gpt-5.4", "GPT-5.4", false, Some(true)),
        ]);
        assert_eq!(models[0].is_default, None);
        assert_eq!(models[1].is_default, Some(true));

        let value =
            serde_json::to_value(provider_model("gpt-5.4", "GPT-5.4", false, None)).expect("ser");
        assert_eq!(value["capabilities"], Value::Null);
    }

    #[test]
    fn plan_labels() {
        assert_eq!(
            codex_plan_label(Some("pro")),
            Some("ChatGPT Pro 200 Subscription")
        );
        assert_eq!(
            codex_plan_label(Some("team")),
            Some("ChatGPT Business Subscription")
        );
        assert_eq!(
            codex_plan_label(Some("edu_plus")),
            Some("ChatGPT Edu Subscription")
        );
        assert_eq!(codex_plan_label(Some("weird")), None);
        assert_eq!(codex_plan_label(None), None);
    }
}
