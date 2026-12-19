#![allow(dead_code)]

//! Ported from `packages/provider-acp/src/server/sessionConfig.ts`.

use std::collections::HashSet;

use serde_json::Value;

use crate::acp_session_config::AcpSessionModeState;
use crate::provider_options::{
    BooleanProviderOptionDescriptor, BooleanType, OptionRole, ProviderOptionChoice,
    ProviderOptionDescriptor, SelectProviderOptionDescriptor, SelectType,
};

pub const ACP_SESSION_MODE_OPTION_ID: &str = "_t3/session-mode";

/** Encodes a valid empty ACP choice as a non-empty T3 ID; map back before applying. */
pub const ACP_EMPTY_OPTION_VALUE: &str = "_t3/empty";

const MAX_OPTION_DESCRIPTORS: usize = 16;
const MAX_OPTION_CHOICES: usize = 64;
const MAX_TEXT_LENGTH: usize = 256;
const MAX_DESCRIPTION_LENGTH: usize = 1_024;

fn bounded_text(value: Option<&str>, maximum_length: usize) -> String {
    js_trim(value.unwrap_or(""))
        .chars()
        .take(maximum_length)
        .collect()
}

fn bounded_opaque_value(value: &str, maximum_length: usize) -> Option<String> {
    if !value.is_empty() && value == js_trim(value) && value.chars().count() <= maximum_length {
        Some(value.to_string())
    } else {
        None
    }
}

fn choice_id(value: &str) -> Option<String> {
    if value.is_empty() {
        Some(ACP_EMPTY_OPTION_VALUE.to_string())
    } else {
        bounded_opaque_value(value, MAX_TEXT_LENGTH)
    }
}

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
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
    value.trim_matches(is_js_trim_char)
}

/// Mistral Vibe 3.1 sends its reasoning level under `thinking`, a category ACP reserves but never defined.
///
/// Wire input is the decoded ACP `SessionConfigOption` JSON (`serde_json::Value` object).
pub fn is_acp_thought_level_option(option: &Value) -> bool {
    let category = option.get("category").and_then(Value::as_str);
    let ty = option.get("type").and_then(Value::as_str);
    category == Some("thought_level") || (category == Some("thinking") && ty == Some("select"))
}

/// Flatten grouped select choices to a flat `{ value, name, description? }` list,
/// reading the ACP wire shape (`{ value, name, description? }` leaves, or `{ groupId?, name?, options }` groups).
fn flatten_select_choices(options: &[Value]) -> Vec<SelectCandidate> {
    let mut out = Vec::new();
    for candidate in options {
        let Some(obj) = candidate.as_object() else {
            continue;
        };
        if let Some(inner) = obj.get("options").and_then(Value::as_array) {
            // Group form: `{ groupId, name?, options: [...] }` with no own `value`.
            if !obj.contains_key("value") {
                out.extend(flatten_select_choices(inner));
                continue;
            }
        }
        if let (Some(value), Some(name)) = (
            obj.get("value").and_then(Value::as_str),
            obj.get("name").and_then(Value::as_str),
        ) {
            out.push(SelectCandidate {
                value: value.to_string(),
                name: name.to_string(),
                description: obj
                    .get("description")
                    .filter(|v| !v.is_null())
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SelectCandidate {
    value: String,
    name: String,
    description: Option<String>,
}

fn select_choices(candidates: &[SelectCandidate]) -> Vec<ProviderOptionChoice> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut choices: Vec<ProviderOptionChoice> = Vec::new();
    for candidate in candidates {
        let Some(id) = choice_id(&candidate.value) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let description = bounded_text(candidate.description.as_deref(), MAX_DESCRIPTION_LENGTH);
        let label = {
            let trimmed = bounded_text(Some(&candidate.name), MAX_TEXT_LENGTH);
            if trimmed.is_empty() {
                id.clone()
            } else {
                trimmed
            }
        };
        choices.push(ProviderOptionChoice {
            id,
            label,
            description: if description.is_empty() {
                None
            } else {
                Some(description)
            },
            is_default: None,
        });
        if choices.len() == MAX_OPTION_CHOICES {
            break;
        }
    }
    choices
}

pub fn acp_provider_option_descriptors(
    config_options: Option<&[Value]>,
    mode_state: Option<&AcpSessionModeState>,
) -> Vec<ProviderOptionDescriptor> {
    let mut descriptors: Vec<ProviderOptionDescriptor> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut mirrored_mode_choice_sets: Vec<HashSet<String>> = Vec::new();
    let mut has_mode_category = false;

    for option in config_options.unwrap_or(&[]) {
        let Some(obj) = option.as_object() else {
            continue;
        };
        let category = obj.get("category").and_then(Value::as_str);
        // Model and collaboration_mode choices use T3 model and interaction controls.
        if category == Some("model") || category == Some("collaboration_mode") {
            continue;
        }
        let Some(raw_id) = obj.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(id) = bounded_opaque_value(raw_id, MAX_TEXT_LENGTH) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let description = bounded_text(
            obj.get("description").and_then(Value::as_str),
            MAX_DESCRIPTION_LENGTH,
        );
        let name = obj.get("name").and_then(Value::as_str);
        let label = {
            let trimmed = bounded_text(name, MAX_TEXT_LENGTH);
            if trimmed.is_empty() {
                id.clone()
            } else {
                trimmed
            }
        };
        let ty = obj.get("type").and_then(Value::as_str);
        if ty == Some("boolean") {
            if category == Some("mode") {
                has_mode_category = true;
            }
            let current_value = obj.get("currentValue").and_then(Value::as_bool);
            descriptors.push(ProviderOptionDescriptor::Boolean(
                BooleanProviderOptionDescriptor {
                    id: id.clone(),
                    label: label.clone(),
                    description: if description.is_empty() {
                        None
                    } else {
                        Some(description.clone())
                    },
                    kind: BooleanType::Boolean,
                    current_value,
                },
            ));
            if descriptors.len() == MAX_OPTION_DESCRIPTORS {
                return descriptors;
            }
            continue;
        }
        // select (and any other type falls through to select handling, as in TS: only boolean is special-cased)
        let flat = obj
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| flatten_select_choices(arr))
            .unwrap_or_default();
        let choices = select_choices(&flat);
        if choices.is_empty() {
            seen.remove(&id);
            continue;
        }
        if category == Some("mode") {
            has_mode_category = true;
        }
        let is_thought_level = is_acp_thought_level_option(option);
        if is_thought_level {
            mirrored_mode_choice_sets.push(choices.iter().map(|c| c.id.clone()).collect());
        }
        let current_raw = obj.get("currentValue").and_then(Value::as_str);
        let current_value = current_raw
            .and_then(choice_id)
            .filter(|cv| choices.iter().any(|choice| &choice.id == cv));
        descriptors.push(ProviderOptionDescriptor::Select(
            SelectProviderOptionDescriptor {
                id: id.clone(),
                label: label.clone(),
                description: if description.is_empty() {
                    None
                } else {
                    Some(description.clone())
                },
                kind: SelectType::Select,
                options: choices,
                current_value,
                prompt_injected_values: None,
                role: if is_thought_level {
                    Some(OptionRole::Reasoning)
                } else {
                    None
                },
            },
        ));
        if descriptors.len() == MAX_OPTION_DESCRIPTORS {
            return descriptors;
        }
    }

    if let Some(mode_state) = mode_state
        && !has_mode_category
    {
        let candidates: Vec<SelectCandidate> = mode_state
            .available_modes
            .iter()
            .map(|mode| SelectCandidate {
                value: mode.id.clone(),
                name: mode.name.clone(),
                description: mode.description.clone(),
            })
            .collect();
        let choices = select_choices(&candidates);
        let current_value = choice_id(&mode_state.current_mode_id)
            .filter(|cv| choices.iter().any(|choice| &choice.id == cv));
        // Some agents duplicate modes in config options; show each control once.
        let duplicates_known_mode_descriptor = mirrored_mode_choice_sets.iter().any(|choice_ids| {
            choice_ids.len() == choices.len()
                && choices.iter().all(|choice| choice_ids.contains(&choice.id))
        });
        if choices.len() > 1
            && !duplicates_known_mode_descriptor
            && !seen.contains(ACP_SESSION_MODE_OPTION_ID)
        {
            descriptors.push(ProviderOptionDescriptor::Select(
                SelectProviderOptionDescriptor {
                    id: ACP_SESSION_MODE_OPTION_ID.to_string(),
                    label: "Mode".to_string(),
                    description: Some("Session mode advertised by the ACP agent.".to_string()),
                    kind: SelectType::Select,
                    options: choices,
                    current_value,
                    prompt_injected_values: None,
                    role: None,
                },
            ));
        }
    }

    descriptors.truncate(MAX_OPTION_DESCRIPTORS);
    descriptors
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn select_descriptor<'a>(
        descriptors: &'a [ProviderOptionDescriptor],
        id: &str,
    ) -> &'a SelectProviderOptionDescriptor {
        descriptors
            .iter()
            .find_map(|d| match d {
                ProviderOptionDescriptor::Select(s) if s.id == id => Some(s),
                _ => None,
            })
            .expect("select descriptor")
    }

    #[test]
    fn maps_non_model_select_options_and_excludes_model_and_collaboration_categories() {
        let config_options = vec![
            json!({
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": "gpt-5.6-sol",
                "options": [{ "value": "gpt-5.6-sol", "name": "GPT-5.6-Sol" }]
            }),
            json!({
                "id": "collaboration_mode", "name": "Collaboration mode", "category": "collaboration_mode",
                "type": "select", "currentValue": "default",
                "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "plan", "name": "Plan" }
                ]
            }),
            json!({
                "id": "reasoning_effort", "name": "Reasoning effort", "category": "thought_level",
                "type": "select", "currentValue": "medium",
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium", "description": "Balanced" }
                ]
            }),
        ];
        let descriptors = acp_provider_option_descriptors(Some(&config_options), None);
        assert_eq!(descriptors.len(), 1);
        let d = select_descriptor(&descriptors, "reasoning_effort");
        assert_eq!(d.label, "Reasoning effort");
        assert_eq!(d.options.len(), 2);
        assert_eq!(d.options[0].id, "low");
        assert_eq!(d.options[0].label, "Low");
        assert_eq!(d.options[1].id, "medium");
        assert_eq!(d.options[1].description.as_deref(), Some("Balanced"));
        assert_eq!(d.current_value.as_deref(), Some("medium"));
        assert_eq!(d.role, Some(OptionRole::Reasoning));
    }

    #[test]
    fn flattens_grouped_select_choices_and_drops_empty_or_duplicate_values() {
        let config_options = vec![json!({
            "id": "sandbox", "name": "Sandbox", "type": "select", "currentValue": "workspace",
            "options": [
                {
                    "groupId": "standard", "name": "Standard",
                    "options": [
                        { "value": "workspace", "name": "Workspace" },
                        { "value": " ", "name": "Blank" }
                    ]
                },
                {
                    "groupId": "extra", "name": "Extra",
                    "options": [
                        { "value": "workspace", "name": "Duplicate" },
                        { "value": "full", "name": "Full" }
                    ]
                }
            ]
        })];
        let descriptors = acp_provider_option_descriptors(Some(&config_options), None);
        assert_eq!(descriptors.len(), 1);
        let d = select_descriptor(&descriptors, "sandbox");
        assert_eq!(d.options.len(), 2);
        assert_eq!(d.options[0].id, "workspace");
        assert_eq!(d.options[1].id, "full");
        assert_eq!(d.current_value.as_deref(), Some("workspace"));
    }

    #[test]
    fn synthesizes_a_mode_descriptor_for_agents_without_a_mode_config_option() {
        let mode_state = AcpSessionModeState {
            current_mode_id: "safe".to_string(),
            available_modes: vec![
                crate::acp_session_config::AcpSessionMode {
                    id: "safe".to_string(),
                    name: "Safe".to_string(),
                    description: None,
                },
                crate::acp_session_config::AcpSessionMode {
                    id: "yolo".to_string(),
                    name: "YOLO".to_string(),
                    description: Some("No approvals".to_string()),
                },
            ],
        };
        let descriptors = acp_provider_option_descriptors(Some(&[]), Some(&mode_state));
        assert_eq!(descriptors.len(), 1);
        let d = select_descriptor(&descriptors, ACP_SESSION_MODE_OPTION_ID);
        assert_eq!(d.label, "Mode");
        assert_eq!(
            d.description.as_deref(),
            Some("Session mode advertised by the ACP agent.")
        );
        assert_eq!(d.current_value.as_deref(), Some("safe"));
        assert_eq!(d.options[1].description.as_deref(), Some("No approvals"));
    }

    #[test]
    fn suppresses_the_synthetic_mode_descriptor_when_modes_duplicate_a_config_option() {
        let config_options = vec![json!({
            "id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select",
            "currentValue": "medium",
            "options": [
                { "value": "off", "name": "Thinking: off" },
                { "value": "medium", "name": "Thinking: medium" }
            ]
        })];
        let mode_state = AcpSessionModeState {
            current_mode_id: "medium".to_string(),
            available_modes: vec![
                crate::acp_session_config::AcpSessionMode {
                    id: "off".to_string(),
                    name: "Thinking: off".to_string(),
                    description: None,
                },
                crate::acp_session_config::AcpSessionMode {
                    id: "medium".to_string(),
                    name: "Thinking: medium".to_string(),
                    description: None,
                },
            ],
        };
        let descriptors = acp_provider_option_descriptors(Some(&config_options), Some(&mode_state));
        let ids: Vec<&str> = descriptors.iter().map(|d| d.id()).collect();
        assert_eq!(ids, vec!["thinking"]);
    }

    #[test]
    fn does_not_let_an_unrelated_select_option_hide_the_session_modes_api() {
        let config_options = vec![json!({
            "id": "unrelated", "name": "Unrelated", "type": "select", "currentValue": "safe",
            "options": [
                { "value": "safe", "name": "Safe" },
                { "value": "yolo", "name": "YOLO" }
            ]
        })];
        let mode_state = AcpSessionModeState {
            current_mode_id: "safe".to_string(),
            available_modes: vec![
                crate::acp_session_config::AcpSessionMode {
                    id: "safe".to_string(),
                    name: "Safe".to_string(),
                    description: None,
                },
                crate::acp_session_config::AcpSessionMode {
                    id: "yolo".to_string(),
                    name: "YOLO".to_string(),
                    description: None,
                },
            ],
        };
        let descriptors = acp_provider_option_descriptors(Some(&config_options), Some(&mode_state));
        let ids: Vec<&str> = descriptors.iter().map(|d| d.id()).collect();
        assert_eq!(ids, vec!["unrelated", ACP_SESSION_MODE_OPTION_ID]);
    }

    #[test]
    fn preserves_canonical_opaque_option_values_and_omits_values_the_wire_would_mutate() {
        let exact_value = "value:with:opaque-markers";
        let long_value = "x".repeat(257);
        let config_options = vec![json!({
            "id": "opaque", "name": "Opaque", "type": "select", "currentValue": exact_value,
            "options": [
                { "value": exact_value, "name": "Exact" },
                { "value": " value with spaces ", "name": "Would be trimmed" },
                { "value": long_value, "name": "Too long" }
            ]
        })];
        let descriptors = acp_provider_option_descriptors(Some(&config_options), None);
        let d = select_descriptor(&descriptors, "opaque");
        assert_eq!(d.current_value.as_deref(), Some(exact_value));
        assert_eq!(d.options.len(), 1);
        assert_eq!(d.options[0].id, exact_value);
        assert_eq!(d.options[0].label, "Exact");
    }

    #[test]
    fn constants_and_bounded_helpers_match_the_source() {
        assert_eq!(ACP_SESSION_MODE_OPTION_ID, "_t3/session-mode");
        assert_eq!(ACP_EMPTY_OPTION_VALUE, "_t3/empty");
        assert_eq!(choice_id(""), Some("_t3/empty".to_string()));
        assert_eq!(choice_id("x"), Some("x".to_string()));
        assert_eq!(choice_id(" x"), None);
        assert_eq!(bounded_text(Some("  padded text  "), 256), "padded text");
        assert_eq!(bounded_text(None, 1024), "");
        assert_eq!(bounded_text(Some(&"a".repeat(300)), 256), "a".repeat(256));
        assert_eq!(bounded_opaque_value("ok", 256), Some("ok".to_string()));
        assert_eq!(bounded_opaque_value(" ok", 256), None);
        let thought = json!({ "category": "thought_level", "type": "boolean" });
        assert!(is_acp_thought_level_option(&thought));
        let thinking_select = json!({ "category": "thinking", "type": "select" });
        assert!(is_acp_thought_level_option(&thinking_select));
        let thinking_bool = json!({ "category": "thinking", "type": "boolean" });
        assert!(!is_acp_thought_level_option(&thinking_bool));
    }
}
