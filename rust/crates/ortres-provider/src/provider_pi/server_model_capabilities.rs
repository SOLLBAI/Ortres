//! Pi model capabilities, ported from `packages/provider-pi/src/server/modelCapabilities.ts`.

use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::provider_options::{
    ModelCapabilities, ProviderOptionChoice, ProviderOptionDescriptor,
    SelectProviderOptionDescriptor, SelectType,
};

/// `PI_THINKING_LEVELS`: xhigh/max require per-model thinkingLevelMap opt-in; global advertising
/// makes `set_thinking_level` fail.
pub const PI_THINKING_LEVELS: [PiThinkingLevel; 7] = [
    PiThinkingLevel::Off,
    PiThinkingLevel::Minimal,
    PiThinkingLevel::Low,
    PiThinkingLevel::Medium,
    PiThinkingLevel::High,
    PiThinkingLevel::Xhigh,
    PiThinkingLevel::Max,
];

/// `PiThinkingLevel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl PiThinkingLevel {
    /// The level's wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            PiThinkingLevel::Off => "off",
            PiThinkingLevel::Minimal => "minimal",
            PiThinkingLevel::Low => "low",
            PiThinkingLevel::Medium => "medium",
            PiThinkingLevel::High => "high",
            PiThinkingLevel::Xhigh => "xhigh",
            PiThinkingLevel::Max => "max",
        }
    }

    /// `PI_THINKING_LEVEL_LABELS[level]`.
    pub fn label(self) -> &'static str {
        match self {
            PiThinkingLevel::Off => "Off",
            PiThinkingLevel::Minimal => "Minimal",
            PiThinkingLevel::Low => "Low",
            PiThinkingLevel::Medium => "Medium",
            PiThinkingLevel::High => "High",
            PiThinkingLevel::Xhigh => "Extra High",
            PiThinkingLevel::Max => "Max",
        }
    }
}

/// `isPiThinkingLevel`.
pub fn is_pi_thinking_level(value: &str) -> bool {
    PI_THINKING_LEVELS
        .iter()
        .any(|level| level.as_str() == value)
}

/// `EMPTY_PI_MODEL_CAPABILITIES`.
pub fn empty_pi_model_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        option_descriptors: Some(vec![]),
    }
}

/// `PI_STANDARD_SERVICE_TIER`: selecting Standard sends no `service_tier`, leaving the
/// endpoint's default.
pub const PI_STANDARD_SERVICE_TIER: &str = "default";

/// `piModelCapabilities`.
pub fn pi_model_capabilities(model: &Value, default_thinking_level: &Value) -> ModelCapabilities {
    let option_descriptors: Vec<ProviderOptionDescriptor> = [
        thinking_descriptor(model, default_thinking_level),
        service_tier_descriptor(model),
    ]
    .into_iter()
    .flatten()
    .collect();
    if option_descriptors.is_empty() {
        empty_pi_model_capabilities()
    } else {
        ModelCapabilities {
            option_descriptors: Some(option_descriptors),
        }
    }
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_whitespace)
}

fn thinking_descriptor(
    model: &Value,
    default_thinking_level: &Value,
) -> Option<ProviderOptionDescriptor> {
    let levels = supported_pi_thinking_levels_from_model(model);
    if levels.is_empty() {
        return None;
    }
    let default_level = clamp_pi_thinking_level(default_thinking_level, &levels);
    Some(ProviderOptionDescriptor::Select(
        SelectProviderOptionDescriptor {
            id: "thinking".to_string(),
            label: "Thinking".to_string(),
            description: None,
            kind: SelectType::Select,
            options: levels
                .iter()
                .map(|level| ProviderOptionChoice {
                    id: level.as_str().to_string(),
                    label: level.label().to_string(),
                    description: None,
                    is_default: (Some(*level) == default_level).then_some(true),
                })
                .collect(),
            current_value: None,
            prompt_injected_values: None,
            role: None,
        },
    ))
}

// Pi has no service tier concept; provider extensions advertise `serviceTiers` on a model,
// and T3's injected extension sends the chosen id as the request's `service_tier`.
fn service_tier_descriptor(model: &Value) -> Option<ProviderOptionDescriptor> {
    let tiers = record_field(model, "serviceTiers")?.as_array()?;
    let mut seen: HashSet<&str> = HashSet::from([PI_STANDARD_SERVICE_TIER]);
    let mut options: Vec<ProviderOptionChoice> = Vec::new();
    for tier in tiers {
        let Some(id) = record_field(tier, "id").and_then(Value::as_str) else {
            continue;
        };
        if js_trim(id).is_empty() || seen.contains(id) {
            continue;
        }
        seen.insert(id);
        let name = record_field(tier, "name").and_then(Value::as_str);
        let description = record_field(tier, "description").and_then(Value::as_str);
        options.push(ProviderOptionChoice {
            id: id.to_string(),
            label: match name {
                Some(name) if !js_trim(name).is_empty() => name.to_string(),
                _ => id.to_string(),
            },
            description: match description {
                Some(description) if !js_trim(description).is_empty() => {
                    Some(description.to_string())
                }
                _ => None,
            },
            is_default: None,
        });
    }
    if options.is_empty() {
        return None;
    }
    let mut all = vec![ProviderOptionChoice {
        id: PI_STANDARD_SERVICE_TIER.to_string(),
        label: "Standard".to_string(),
        description: None,
        is_default: Some(true),
    }];
    all.extend(options);
    Some(ProviderOptionDescriptor::Select(
        SelectProviderOptionDescriptor {
            id: "serviceTier".to_string(),
            label: "Service Tier".to_string(),
            description: None,
            kind: SelectType::Select,
            options: all,
            current_value: Some(PI_STANDARD_SERVICE_TIER.to_string()),
            prompt_injected_values: None,
            role: None,
        },
    ))
}

fn clamp_pi_thinking_level(
    input: &Value,
    available_levels: &[PiThinkingLevel],
) -> Option<PiThinkingLevel> {
    let input = input.as_str()?;
    let requested_index = PI_THINKING_LEVELS
        .iter()
        .position(|level| level.as_str() == input)?;
    if let Some(exact) = available_levels
        .iter()
        .find(|level| level.as_str() == input)
    {
        return Some(*exact);
    }
    if let Some(higher) = PI_THINKING_LEVELS
        .iter()
        .skip(requested_index + 1)
        .find(|level| available_levels.contains(level))
    {
        return Some(*higher);
    }
    if let Some(lower) = PI_THINKING_LEVELS[..requested_index]
        .iter()
        .rev()
        .find(|level| available_levels.contains(level))
    {
        return Some(*lower);
    }
    available_levels.first().copied()
}

fn supported_pi_thinking_levels_from_model(model: &Value) -> Vec<PiThinkingLevel> {
    if record_field(model, "reasoning") != Some(&Value::Bool(true)) {
        return Vec::new();
    }
    let thinking_level_map = thinking_level_map_from_model(model);
    PI_THINKING_LEVELS
        .into_iter()
        .filter(|level| {
            let mapped = thinking_level_map.and_then(|map| map.get(level.as_str()));
            if mapped == Some(&Value::Null) {
                return false;
            }
            if matches!(level, PiThinkingLevel::Xhigh | PiThinkingLevel::Max) {
                return mapped.is_some();
            }
            true
        })
        .collect()
}

fn thinking_level_map_from_model(model: &Value) -> Option<&Map<String, Value>> {
    let value = record_field(model, "thinkingLevelMap")?;
    value.as_object()
}

fn record_field<'a>(input: &'a Value, key: &str) -> Option<&'a Value> {
    input.as_object().and_then(|record| record.get(key))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn select_descriptor(
        capabilities: &ModelCapabilities,
    ) -> Option<&SelectProviderOptionDescriptor> {
        capabilities
            .option_descriptors
            .as_ref()?
            .iter()
            .find_map(|d| match d {
                ProviderOptionDescriptor::Select(select) => Some(select),
                ProviderOptionDescriptor::Boolean(_) => None,
            })
    }

    #[test]
    fn thinking_levels_are_the_contract_strings() {
        assert!(is_pi_thinking_level("off"));
        assert!(is_pi_thinking_level("xhigh"));
        assert!(!is_pi_thinking_level("MAX"));
        assert!(!is_pi_thinking_level(""));
        assert_eq!(PiThinkingLevel::Xhigh.label(), "Extra High");
        assert_eq!(PiThinkingLevel::Off.label(), "Off");
        assert_eq!(PI_STANDARD_SERVICE_TIER, "default");
    }

    #[test]
    fn clamp_prefers_exact_then_higher_then_lower_then_first() {
        let available = [PiThinkingLevel::Low, PiThinkingLevel::High];
        assert_eq!(
            clamp_pi_thinking_level(&json!("low"), &available),
            Some(PiThinkingLevel::Low)
        );
        assert_eq!(
            clamp_pi_thinking_level(&json!("medium"), &available),
            Some(PiThinkingLevel::High)
        );
        assert_eq!(
            clamp_pi_thinking_level(&json!("xhigh"), &available),
            Some(PiThinkingLevel::High)
        );
        assert_eq!(
            clamp_pi_thinking_level(&json!("off"), &available),
            Some(PiThinkingLevel::Low)
        );
        assert_eq!(clamp_pi_thinking_level(&json!(3), &available), None);
        assert_eq!(clamp_pi_thinking_level(&json!("bogus"), &available), None);
        assert_eq!(clamp_pi_thinking_level(&json!("low"), &[]), None);
    }

    #[test]
    fn reasoning_models_without_a_map_get_the_standard_levels() {
        let model = json!({ "reasoning": true });
        let levels = supported_pi_thinking_levels_from_model(&model);
        assert_eq!(
            levels,
            [
                PiThinkingLevel::Off,
                PiThinkingLevel::Minimal,
                PiThinkingLevel::Low,
                PiThinkingLevel::Medium,
                PiThinkingLevel::High,
            ]
        );
        assert_eq!(
            supported_pi_thinking_levels_from_model(&json!({ "reasoning": false })),
            Vec::<PiThinkingLevel>::new()
        );
        assert_eq!(
            supported_pi_thinking_levels_from_model(&json!({})),
            Vec::<PiThinkingLevel>::new()
        );
    }

    #[test]
    fn thinking_level_map_opts_in_xhigh_and_max_and_null_excludes() {
        let model = json!({
            "reasoning": true,
            "thinkingLevelMap": { "xhigh": "xhigh", "low": null },
        });
        let levels = supported_pi_thinking_levels_from_model(&model);
        assert!(levels.contains(&PiThinkingLevel::Xhigh));
        assert!(!levels.contains(&PiThinkingLevel::Max));
        assert!(!levels.contains(&PiThinkingLevel::Low));
        assert!(levels.contains(&PiThinkingLevel::Medium));
    }

    #[test]
    fn thinking_descriptor_marks_the_clamped_default() {
        let model = json!({ "reasoning": true });
        let caps = pi_model_capabilities(&model, &json!("xhigh"));
        let descriptor = select_descriptor(&caps).expect("thinking descriptor");
        assert_eq!(descriptor.id, "thinking");
        assert_eq!(descriptor.label, "Thinking");
        let defaults: Vec<&str> = descriptor
            .options
            .iter()
            .filter(|option| option.is_default == Some(true))
            .map(|option| option.id.as_str())
            .collect();
        assert_eq!(defaults, ["high"]);

        let caps = pi_model_capabilities(&model, &json!("bogus"));
        let descriptor = select_descriptor(&caps).expect("thinking descriptor");
        assert!(descriptor.options.iter().all(|o| o.is_default.is_none()));
    }

    #[test]
    fn service_tiers_dedupe_and_require_non_blank_ids() {
        let model = json!({
            "serviceTiers": [
                { "id": "default", "name": "Dup" },
                { "id": "  ", "name": "Blank" },
                { "id": 7 },
                { "id": "flex", "name": " ", "description": "  " },
                { "id": "flex", "name": "Again" },
                { "id": "priority", "name": "Priority", "description": "Fast lane" },
            ],
        });
        let descriptor = service_tier_descriptor(&model).expect("service tier descriptor");
        assert!(matches!(descriptor, ProviderOptionDescriptor::Select(_)));
        let ProviderOptionDescriptor::Select(descriptor) = descriptor else {
            return;
        };
        assert_eq!(descriptor.id, "serviceTier");
        assert_eq!(descriptor.current_value.as_deref(), Some("default"));
        let rendered: Vec<(&str, &str, Option<&str>, Option<bool>)> = descriptor
            .options
            .iter()
            .map(|o| {
                (
                    o.id.as_str(),
                    o.label.as_str(),
                    o.description.as_deref(),
                    o.is_default,
                )
            })
            .collect();
        assert_eq!(
            rendered,
            [
                ("default", "Standard", None, Some(true)),
                ("flex", "flex", None, None),
                ("priority", "Priority", Some("Fast lane"), None),
            ]
        );
        assert!(service_tier_descriptor(&json!({ "serviceTiers": [] })).is_none());
        assert!(service_tier_descriptor(&json!({ "serviceTiers": "nope" })).is_none());
    }

    #[test]
    fn empty_models_get_the_empty_capabilities() {
        assert_eq!(
            pi_model_capabilities(&json!({}), &json!("high")),
            empty_pi_model_capabilities()
        );
        assert_eq!(record_field(&json!([1, 2]), "id"), None);
        assert_eq!(record_field(&json!(null), "id"), None);
        assert_eq!(record_field(&json!({ "id": 1 }), "id"), Some(&json!(1)));
    }
}
