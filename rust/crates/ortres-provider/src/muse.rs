//! Muse approval choices and model catalog, ported from
//! `packages/provider-muse/src/server/protocol.ts` and
//! `packages/provider-muse/src/server/modelCatalog.ts`.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuseApprovalChoice {
    pub choice_id: String,
    pub label: String,
    pub decision: String,
    pub scope: String,
}

/// One of "accept", "acceptForSession", "acceptAlways", "decline", "cancel".
pub fn muse_approval_decision(decision: &str, scope: &str) -> Option<&'static str> {
    match decision {
        "approved" => Some("accept"),
        "approvedForSession" => Some("acceptForSession"),
        "approvedPolicyAmendment" => match scope {
            "session" => Some("acceptForSession"),
            "localPersistent" => Some("acceptAlways"),
            _ => None,
        },
        "denied" | "deniedPolicyAmendment" => Some("decline"),
        "abort" => Some("cancel"),
        _ => None,
    }
}

fn approval_choice_rank(choice: &MuseApprovalChoice) -> u8 {
    let scope_rank = match choice.scope.as_str() {
        "once" => 0,
        "session" => 2,
        _ => 4,
    };
    scope_rank + u8::from(choice.decision.ends_with("PolicyAmendment"))
}

/// The choice for each decision, in JavaScript `Map` insertion order.
pub fn muse_approval_choices(
    available: &[MuseApprovalChoice],
) -> Vec<(&'static str, MuseApprovalChoice)> {
    let mut choices: Vec<(&'static str, MuseApprovalChoice)> = Vec::new();
    for choice in available {
        let Some(decision) = muse_approval_decision(&choice.decision, &choice.scope) else {
            continue;
        };
        match choices.iter().position(|(key, _)| *key == decision) {
            Some(index) => {
                if approval_choice_rank(choice) < approval_choice_rank(&choices[index].1) {
                    choices[index].1 = choice.clone();
                }
            }
            None => choices.push((decision, choice.clone())),
        }
    }
    if !choices.iter().any(|(key, _)| *key == "decline")
        && let Some(index) = choices.iter().position(|(key, _)| *key == "cancel")
    {
        let abort = choices[index].1.clone();
        choices.push(("decline", abort));
    }
    choices
}

/// `[{"decision": ..., "label": ...}, ...]`
pub fn muse_approval_options(available: &[MuseApprovalChoice]) -> Vec<Value> {
    let choices = muse_approval_choices(available);
    let decline_choice_id = choices
        .iter()
        .find(|(key, _)| *key == "decline")
        .map(|(_, choice)| choice.choice_id.clone());
    choices
        .into_iter()
        .filter(|(decision, choice)| {
            *decision != "cancel" || Some(&choice.choice_id) != decline_choice_id.as_ref()
        })
        .map(|(decision, choice)| json!({ "decision": decision, "label": choice.label }))
        .collect()
}

const FALLBACK_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const FALLBACK_DEFAULT_EFFORT: &str = "high";

const REASONING_EFFORT_LABELS: [(&str, &str); 8] = [
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra High"),
    ("max", "Max"),
    ("ultra", "Ultra"),
];

fn reasoning_effort_label(tier: &str) -> Option<&'static str> {
    REASONING_EFFORT_LABELS
        .iter()
        .find(|(key, _)| *key == tier)
        .map(|(_, label)| *label)
}

fn trim_js(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn variant_description<'a>(entry: Option<&'a Map<String, Value>>, tier: &str) -> Option<&'a str> {
    entry?
        .get("reasoningEffortVariants")?
        .as_array()?
        .iter()
        .filter_map(Value::as_object)
        .find(|variant| variant.get("tier").and_then(Value::as_str) == Some(tier))?
        .get("description")?
        .as_str()
        .filter(|description| !description.is_empty())
}

/// `ModelCapabilities` JSON. `entry` is one `model/list` model object, or `None` for "no model".
pub fn muse_model_capabilities(entry: Option<&Value>) -> Value {
    let entry_object = entry.and_then(Value::as_object);
    let variants = entry_object.and_then(|object| object.get("variants"));
    let reported = matches!(variants, Some(Value::Array(_)));
    let efforts: Vec<&str> = if reported {
        variants
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|tier| reasoning_effort_label(tier).is_some())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        FALLBACK_EFFORTS.to_vec()
    };
    let preferred = if reported {
        entry_object
            .and_then(|object| object.get("defaultReasoningEffort"))
            .and_then(Value::as_str)
    } else {
        Some(FALLBACK_DEFAULT_EFFORT)
    };
    let default_effort = preferred
        .and_then(|tier| efforts.iter().copied().find(|candidate| *candidate == tier))
        .or_else(|| efforts.first().copied());
    let Some(default_effort) = default_effort else {
        return json!({ "optionDescriptors": [] });
    };

    let options: Vec<Value> = efforts
        .iter()
        .filter_map(|tier| {
            let label = reasoning_effort_label(tier)?;
            let mut option = Map::new();
            option.insert("id".to_string(), Value::String((*tier).to_string()));
            option.insert("label".to_string(), Value::String(label.to_string()));
            if *tier == default_effort {
                option.insert("isDefault".to_string(), Value::Bool(true));
            }
            if let Some(description) = variant_description(entry_object, tier) {
                option.insert(
                    "description".to_string(),
                    Value::String(description.to_string()),
                );
            }
            Some(Value::Object(option))
        })
        .collect();

    let mut descriptor = Map::new();
    descriptor.insert(
        "id".to_string(),
        Value::String("reasoningEffort".to_string()),
    );
    descriptor.insert("label".to_string(), Value::String("Reasoning".to_string()));
    descriptor.insert("type".to_string(), Value::String("select".to_string()));
    descriptor.insert(
        "currentValue".to_string(),
        Value::String(default_effort.to_string()),
    );
    descriptor.insert("options".to_string(), Value::Array(options));

    json!({ "optionDescriptors": [Value::Object(descriptor)] })
}

fn first_default_option_id(options: &[Value]) -> Option<&str> {
    options
        .iter()
        .filter_map(Value::as_object)
        .find(|option| option.get("isDefault").and_then(Value::as_bool) == Some(true))?
        .get("id")
        .and_then(Value::as_str)
}

pub fn resolve_muse_reasoning_effort(
    capabilities: Option<&Value>,
    effort: Option<&str>,
) -> Option<String> {
    let Some(capabilities) = capabilities else {
        return effort.map(str::to_string);
    };
    let descriptors = capabilities
        .get("optionDescriptors")
        .and_then(Value::as_array)?;
    let descriptor = descriptors
        .iter()
        .filter_map(Value::as_object)
        .find(|descriptor| {
            descriptor.get("id").and_then(Value::as_str) == Some("reasoningEffort")
        })?;
    if descriptor.get("type").and_then(Value::as_str) != Some("select") {
        return None;
    }
    let options = descriptor
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let current_value = descriptor.get("currentValue").and_then(Value::as_str);
    let raw = effort.map(trim_js).filter(|value| !value.is_empty());

    let candidate = match raw {
        Some(raw) => {
            if options
                .iter()
                .any(|option| option.get("id").and_then(Value::as_str) == Some(raw))
            {
                raw.to_string()
            } else if let Some(current) = current_value {
                current.to_string()
            } else {
                first_default_option_id(options)?.to_string()
            }
        }
        None => {
            if let Some(current) = current_value {
                current.to_string()
            } else {
                first_default_option_id(options)?.to_string()
            }
        }
    };

    if options
        .iter()
        .any(|option| option.get("id").and_then(Value::as_str) == Some(candidate.as_str()))
    {
        Some(candidate)
    } else {
        None
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum MuseCatalogError {
    /// The result does not match `{ providerId: string, models: ModelCatalogEntry[] }`.
    #[error("Muse model catalog could not be decoded")]
    Decode,
    /// "Muse returned a catalog for another provider."
    #[error("Muse returned a catalog for another provider.")]
    OtherProvider,
}

struct DecodedModel<'a> {
    value: &'a Value,
    model_id: &'a str,
    display_label: &'a str,
    provider_id: &'a str,
    is_default: bool,
}

fn decode_model(value: &Value) -> Result<DecodedModel<'_>, MuseCatalogError> {
    let object = value.as_object().ok_or(MuseCatalogError::Decode)?;
    let model_id = object
        .get("modelId")
        .and_then(Value::as_str)
        .ok_or(MuseCatalogError::Decode)?;
    if model_id.is_empty() {
        return Err(MuseCatalogError::Decode);
    }
    let display_label = object
        .get("displayLabel")
        .and_then(Value::as_str)
        .ok_or(MuseCatalogError::Decode)?;
    let provider_id = object
        .get("providerId")
        .and_then(Value::as_str)
        .ok_or(MuseCatalogError::Decode)?;
    let is_default = object
        .get("isDefault")
        .and_then(Value::as_bool)
        .ok_or(MuseCatalogError::Decode)?;

    if let Some(variants) = object.get("variants") {
        match variants {
            Value::Array(items) => {
                if !items.iter().all(Value::is_string) {
                    return Err(MuseCatalogError::Decode);
                }
            }
            Value::String(value) if value == "unknown" => {}
            _ => return Err(MuseCatalogError::Decode),
        }
    }
    if let Some(default_effort) = object.get("defaultReasoningEffort")
        && !default_effort.is_string()
    {
        return Err(MuseCatalogError::Decode);
    }
    if let Some(variants) = object.get("reasoningEffortVariants") {
        let variants = variants.as_array().ok_or(MuseCatalogError::Decode)?;
        for variant in variants {
            let variant = variant.as_object().ok_or(MuseCatalogError::Decode)?;
            if !variant.get("tier").is_some_and(Value::is_string) {
                return Err(MuseCatalogError::Decode);
            }
            if let Some(description) = variant.get("description")
                && !description.is_string()
            {
                return Err(MuseCatalogError::Decode);
            }
        }
    }

    Ok(DecodedModel {
        value,
        model_id,
        display_label,
        provider_id,
        is_default,
    })
}

fn format_muse_model_name(label: &str) -> String {
    let replaced = label.replace('-', " ");
    let mut formatted = String::with_capacity(replaced.len());
    let mut previous: Option<char> = None;
    for character in replaced.chars() {
        let at_word_boundary = match previous {
            None => true,
            Some(previous) => !previous.is_ascii_alphanumeric() && previous != '_',
        };
        if at_word_boundary && character.is_ascii_lowercase() {
            formatted.push(character.to_ascii_uppercase());
        } else {
            formatted.push(character);
        }
        previous = Some(character);
    }
    formatted
}

/// `ServerProviderModel` JSON list from the `model/list` result.
pub fn muse_models_from_list(result: &Value) -> Result<Vec<Value>, MuseCatalogError> {
    let root = result.as_object().ok_or(MuseCatalogError::Decode)?;
    let provider_id = root
        .get("providerId")
        .and_then(Value::as_str)
        .ok_or(MuseCatalogError::Decode)?;
    let models = root
        .get("models")
        .and_then(Value::as_array)
        .ok_or(MuseCatalogError::Decode)?;
    let decoded = models
        .iter()
        .map(decode_model)
        .collect::<Result<Vec<_>, _>>()?;
    if provider_id != "meta" {
        return Err(MuseCatalogError::OtherProvider);
    }

    let mut seen = HashSet::new();
    let mut catalog = Vec::new();
    for model in decoded {
        if model.provider_id != "meta" || !seen.insert(model.model_id) {
            continue;
        }
        let trimmed_label = trim_js(model.display_label);
        let label = if trimmed_label.is_empty() {
            model.model_id
        } else {
            trimmed_label
        };
        let name = if label == model.model_id && label.starts_with("muse-") {
            format_muse_model_name(label)
        } else {
            label.to_string()
        };
        let mut entry = Map::new();
        entry.insert(
            "slug".to_string(),
            Value::String(model.model_id.to_string()),
        );
        entry.insert("name".to_string(), Value::String(name));
        entry.insert("isCustom".to_string(), Value::Bool(false));
        entry.insert("isDefault".to_string(), Value::Bool(model.is_default));
        entry.insert(
            "capabilities".to_string(),
            muse_model_capabilities(Some(model.value)),
        );
        catalog.push(Value::Object(entry));
    }
    Ok(catalog)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn choice(choice_id: &str, label: &str, decision: &str, scope: &str) -> MuseApprovalChoice {
        MuseApprovalChoice {
            choice_id: choice_id.to_string(),
            label: label.to_string(),
            decision: decision.to_string(),
            scope: scope.to_string(),
        }
    }

    #[test]
    fn keeps_denied_and_abort_separate_when_muse_offers_both() {
        let available = vec![
            choice("deny", "Deny", "denied", "once"),
            choice("abort", "Stop", "abort", "once"),
        ];
        let deny = available[0].clone();
        let abort = available[1].clone();
        assert_eq!(
            muse_approval_choices(&available),
            vec![("decline", deny), ("cancel", abort.clone())]
        );
        assert_eq!(
            muse_approval_options(&available),
            vec![
                json!({ "decision": "decline", "label": "Deny" }),
                json!({ "decision": "cancel", "label": "Stop" }),
            ]
        );
    }

    #[test]
    fn shell_approval_falls_back_to_abort_for_decline() {
        let available = vec![
            choice("run", "Run", "approved", "once"),
            choice("abort", "Stop", "abort", "once"),
        ];
        let run = available[0].clone();
        let abort = available[1].clone();
        assert_eq!(
            muse_approval_choices(&available),
            vec![
                ("accept", run),
                ("cancel", abort.clone()),
                ("decline", abort),
            ]
        );
        assert_eq!(
            muse_approval_options(&available),
            vec![
                json!({ "decision": "accept", "label": "Run" }),
                json!({ "decision": "decline", "label": "Stop" }),
            ]
        );
    }

    #[test]
    fn ranks_choices_and_keeps_first_insertion_position() {
        let session = choice("s", "Session", "approvedForSession", "session");
        let persistent = choice(
            "p",
            "Always here",
            "approvedPolicyAmendment",
            "localPersistent",
        );
        let available = vec![
            session.clone(),
            persistent.clone(),
            choice(
                "a",
                "Allow session rule",
                "approvedPolicyAmendment",
                "session",
            ),
            choice("x", "Unknown", "approvedPolicyAmendment", "global"),
        ];
        assert_eq!(
            muse_approval_choices(&available),
            vec![("acceptForSession", session), ("acceptAlways", persistent)]
        );
    }

    #[test]
    fn replaces_a_decision_in_place() {
        let later = choice("a1", "Later", "approvedForSession", "localPersistent");
        let now = choice("a2", "Now", "approvedForSession", "session");
        let deny = choice("d", "No", "denied", "once");
        let available = vec![later, now.clone(), deny.clone()];
        assert_eq!(
            muse_approval_choices(&available),
            vec![("acceptForSession", now), ("decline", deny)]
        );
    }

    #[test]
    fn fallback_capabilities_offer_the_default_efforts() {
        let fallback = json!({
            "optionDescriptors": [{
                "id": "reasoningEffort",
                "label": "Reasoning",
                "type": "select",
                "currentValue": "high",
                "options": [
                    { "id": "low", "label": "Low" },
                    { "id": "medium", "label": "Medium" },
                    { "id": "high", "label": "High", "isDefault": true },
                    { "id": "xhigh", "label": "Extra High" },
                    { "id": "max", "label": "Max" },
                ],
            }],
        });
        assert_eq!(muse_model_capabilities(None), fallback);
    }

    #[test]
    fn normalizes_saved_and_implicit_efforts() {
        let fallback = muse_model_capabilities(None);
        assert_eq!(
            resolve_muse_reasoning_effort(Some(&fallback), None),
            Some("high".to_string())
        );
        assert_eq!(
            resolve_muse_reasoning_effort(Some(&fallback), Some("max")),
            Some("max".to_string())
        );
        assert_eq!(
            resolve_muse_reasoning_effort(Some(&fallback), Some("ultra")),
            Some("high".to_string())
        );
        let restricted = muse_model_capabilities(Some(&json!({ "variants": ["xhigh"] })));
        assert_eq!(
            resolve_muse_reasoning_effort(Some(&restricted), None),
            Some("xhigh".to_string())
        );
        assert_eq!(
            resolve_muse_reasoning_effort(Some(&restricted), Some("low")),
            Some("xhigh".to_string())
        );
        let empty = muse_model_capabilities(Some(&json!({ "variants": [] })));
        assert_eq!(
            resolve_muse_reasoning_effort(Some(&empty), Some("max")),
            None
        );
        assert_eq!(
            resolve_muse_reasoning_effort(None, Some("max")),
            Some("max".to_string())
        );
    }

    #[test]
    fn filters_variants_labels_and_descriptions() {
        let capabilities = muse_model_capabilities(Some(&json!({
            "variants": ["bogus", "low", "ultra"],
            "defaultReasoningEffort": "ultra",
            "reasoningEffortVariants": [
                { "tier": "ultra", "description": "Slowest" },
                { "tier": "low", "description": "" },
            ],
        })));
        assert_eq!(
            capabilities,
            json!({
                "optionDescriptors": [{
                    "id": "reasoningEffort",
                    "label": "Reasoning",
                    "type": "select",
                    "currentValue": "ultra",
                    "options": [
                        { "id": "low", "label": "Low" },
                        {
                            "id": "ultra",
                            "label": "Ultra",
                            "isDefault": true,
                            "description": "Slowest",
                        },
                    ],
                }],
            })
        );
        assert_eq!(
            muse_model_capabilities(Some(&json!({ "variants": "unknown" }))),
            muse_model_capabilities(None)
        );
    }

    #[test]
    fn turns_the_catalog_into_provider_models() {
        let result = muse_models_from_list(&json!({
            "providerId": "meta",
            "models": [
                {
                    "modelId": "muse-spark-1",
                    "displayLabel": "  ",
                    "providerId": "meta",
                    "isDefault": true,
                    "variants": ["low", "high"],
                    "defaultReasoningEffort": "low",
                },
                {
                    "modelId": "muse-spark-1",
                    "displayLabel": "Dup",
                    "providerId": "meta",
                    "isDefault": false,
                },
                {
                    "modelId": "other",
                    "displayLabel": "Other",
                    "providerId": "openai",
                    "isDefault": false,
                },
                {
                    "modelId": "muse-lite",
                    "displayLabel": "Muse Lite (beta)",
                    "providerId": "meta",
                    "isDefault": false,
                    "variants": [],
                },
            ],
        }));
        assert_eq!(
            result,
            Ok(vec![
                json!({
                    "slug": "muse-spark-1",
                    "name": "Muse Spark 1",
                    "isCustom": false,
                    "isDefault": true,
                    "capabilities": {
                        "optionDescriptors": [{
                            "id": "reasoningEffort",
                            "label": "Reasoning",
                            "type": "select",
                            "currentValue": "low",
                            "options": [
                                { "id": "low", "label": "Low", "isDefault": true },
                                { "id": "high", "label": "High" },
                            ],
                        }],
                    },
                }),
                json!({
                    "slug": "muse-lite",
                    "name": "Muse Lite (beta)",
                    "isCustom": false,
                    "isDefault": false,
                    "capabilities": { "optionDescriptors": [] },
                }),
            ])
        );
    }

    #[test]
    fn rejects_other_providers_and_bad_catalogs() {
        assert_eq!(
            muse_models_from_list(&json!({ "providerId": "openai", "models": [] })),
            Err(MuseCatalogError::OtherProvider)
        );
        assert_eq!(
            muse_models_from_list(&json!({
                "providerId": "meta",
                "models": [{
                    "modelId": "",
                    "displayLabel": "x",
                    "providerId": "meta",
                    "isDefault": false,
                }],
            })),
            Err(MuseCatalogError::Decode)
        );
        assert_eq!(
            muse_models_from_list(&json!({
                "providerId": "meta",
                "models": [{
                    "modelId": "muse-spark-1",
                    "displayLabel": "x",
                    "providerId": "meta",
                    "isDefault": false,
                    "defaultReasoningEffort": null,
                }],
            })),
            Err(MuseCatalogError::Decode)
        );
    }
}
