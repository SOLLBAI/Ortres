//! Custom model entries and their validated capabilities, ported from
//! `packages/shared/src/model.ts` and the contract schemas in `packages/contracts/src/model.ts`.

use std::collections::HashSet;

use serde_json::Value;

use crate::provider_options::{
    BooleanProviderOptionDescriptor, BooleanType, ModelCapabilities, OptionRole,
    ProviderOptionChoice, ProviderOptionDescriptor, SelectProviderOptionDescriptor, SelectType,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomModelDefinition {
    pub slug: String,
    pub name: String,
    pub capabilities: Option<ModelCapabilities>,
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

fn normalize_slug_text(text: &str) -> Option<String> {
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `normalizeCustomModelSlug`: JS-trimmed string, `None` when empty or not a string.
pub fn normalize_custom_model_slug(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => normalize_slug_text(text),
        _ => None,
    }
}

fn decode_trimmed(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => normalize_slug_text(text),
        _ => None,
    }
}

fn optional_trimmed(object: &serde_json::Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => Some(Some(decode_trimmed(value)?)),
    }
}

fn optional_bool(object: &serde_json::Map<String, Value>, key: &str) -> Option<Option<bool>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::Bool(flag)) => Some(Some(*flag)),
        Some(_) => None,
    }
}

fn decode_choice(value: &Value) -> Option<ProviderOptionChoice> {
    let object = value.as_object()?;
    let id = decode_trimmed(object.get("id")?)?;
    let label = decode_trimmed(object.get("label")?)?;
    let description = optional_trimmed(object, "description")?;
    let is_default = optional_bool(object, "isDefault")?;
    Some(ProviderOptionChoice {
        id,
        label,
        description,
        is_default,
    })
}

fn decode_select(value: &Value) -> Option<ProviderOptionDescriptor> {
    let object = value.as_object()?;
    if object.get("type")?.as_str()? != "select" {
        return None;
    }
    let id = decode_trimmed(object.get("id")?)?;
    let label = decode_trimmed(object.get("label")?)?;
    let description = optional_trimmed(object, "description")?;
    let options = object
        .get("options")?
        .as_array()?
        .iter()
        .map(decode_choice)
        .collect::<Option<Vec<ProviderOptionChoice>>>()?;
    let current_value = optional_trimmed(object, "currentValue")?;
    let prompt_injected_values = match object.get("promptInjectedValues") {
        None => None,
        Some(Value::Array(items)) => Some(
            items
                .iter()
                .map(decode_trimmed)
                .collect::<Option<Vec<String>>>()?,
        ),
        Some(_) => return None,
    };
    let role = match object.get("role") {
        None => None,
        Some(Value::String(role)) if role == "reasoning" => Some(OptionRole::Reasoning),
        Some(_) => return None,
    };
    Some(ProviderOptionDescriptor::Select(
        SelectProviderOptionDescriptor {
            id,
            label,
            description,
            kind: SelectType::Select,
            options,
            current_value,
            prompt_injected_values,
            role,
        },
    ))
}

fn decode_boolean(value: &Value) -> Option<ProviderOptionDescriptor> {
    let object = value.as_object()?;
    if object.get("type")?.as_str()? != "boolean" {
        return None;
    }
    let id = decode_trimmed(object.get("id")?)?;
    let label = decode_trimmed(object.get("label")?)?;
    let description = optional_trimmed(object, "description")?;
    let current_value = optional_bool(object, "currentValue")?;
    Some(ProviderOptionDescriptor::Boolean(
        BooleanProviderOptionDescriptor {
            id,
            label,
            description,
            kind: BooleanType::Boolean,
            current_value,
        },
    ))
}

/// `Schema.decodeUnknownOption(ModelCapabilities)`: `None` when the value does not decode.
pub fn decode_model_capabilities(value: &Value) -> Option<ModelCapabilities> {
    let object = value.as_object()?;
    let option_descriptors = match object.get("optionDescriptors") {
        None => None,
        Some(Value::Array(items)) => {
            let mut descriptors = Vec::with_capacity(items.len());
            for item in items {
                let descriptor = decode_select(item).or_else(|| decode_boolean(item))?;
                descriptors.push(descriptor);
            }
            Some(descriptors)
        }
        Some(_) => return None,
    };
    Some(ModelCapabilities { option_descriptors })
}

/// `readCustomModelEntries`.
pub fn read_custom_model_entries(value: &Value) -> Vec<CustomModelDefinition> {
    let Value::Array(raw_entries) = value else {
        return Vec::new();
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries = Vec::new();
    for raw in raw_entries {
        let slug;
        let mut name: Option<String> = None;
        let mut capabilities: Option<ModelCapabilities> = None;
        match raw {
            Value::String(text) => {
                let Some(normalized) = normalize_slug_text(text) else {
                    continue;
                };
                slug = normalized;
            }
            Value::Object(object) => {
                let Some(normalized) = object
                    .get("slug")
                    .and_then(|value| normalize_custom_model_slug(Some(value)))
                else {
                    continue;
                };
                slug = normalized;
                if let Some(Value::String(name_text)) = object.get("name") {
                    name = normalize_slug_text(name_text);
                }
                if let Some(capabilities_value) = object.get("capabilities")
                    && !capabilities_value.is_null()
                {
                    capabilities = decode_model_capabilities(capabilities_value).map(|decoded| {
                        ModelCapabilities {
                            option_descriptors: Some(
                                decoded.option_descriptors.unwrap_or_default(),
                            ),
                        }
                    });
                }
            }
            _ => continue,
        }
        if !seen.insert(slug.clone()) {
            continue;
        }
        entries.push(CustomModelDefinition {
            slug: slug.clone(),
            name: name.unwrap_or(slug),
            capabilities,
        });
    }
    entries
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn decode_text(value: Value) -> String {
        match decode_model_capabilities(&value) {
            Some(capabilities) => serde_json::to_string(&capabilities).unwrap(),
            None => "NONE".to_string(),
        }
    }

    #[test]
    fn decodes_model_capabilities_like_the_contract() {
        let cases: [(Value, &str); 11] = [
            (json!({}), r#"{}"#),
            (
                json!({"optionDescriptors": []}),
                r#"{"optionDescriptors":[]}"#,
            ),
            (json!({"optionDescriptors": null}), "NONE"),
            (json!({"extra": 1}), r#"{}"#),
            (json!([]), "NONE"),
            (json!("x"), "NONE"),
            (
                json!({"optionDescriptors": [{
                    "type": "select",
                    "id": " effort ",
                    "label": " Effort ",
                    "options": [{"id": " low ", "label": "Low", "isDefault": true, "extra": 1}],
                    "currentValue": " low ",
                    "zzz": 1
                }]}),
                r#"{"optionDescriptors":[{"id":"effort","label":"Effort","type":"select","options":[{"id":"low","label":"Low","isDefault":true}],"currentValue":"low"}]}"#,
            ),
            (
                json!({"optionDescriptors": [{
                    "id": "x",
                    "label": "X",
                    "type": "select",
                    "options": [],
                    "role": "reasoning",
                    "promptInjectedValues": [" a "]
                }]}),
                r#"{"optionDescriptors":[{"id":"x","label":"X","type":"select","options":[],"promptInjectedValues":["a"],"role":"reasoning"}]}"#,
            ),
            (
                json!({"optionDescriptors": [{"id": "b", "label": "B", "type": "boolean", "currentValue": "yes"}]}),
                "NONE",
            ),
            (
                json!({"optionDescriptors": [{"id": "   ", "label": "B", "type": "boolean"}]}),
                "NONE",
            ),
            (
                json!({"optionDescriptors": [{"id": "t", "label": "T", "type": "toggle"}]}),
                "NONE",
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(decode_text(input.clone()), expected, "input {input}");
        }
        for rejected in [
            json!({"optionDescriptors": [{"id": "e", "label": "E", "type": "select", "options": [], "role": "other"}]}),
            json!({"optionDescriptors": [{"id": "e", "label": "E", "type": "select"}]}),
            json!({"optionDescriptors": [{"id": "b", "label": "B", "type": "boolean", "description": ""}]}),
        ] {
            assert_eq!(decode_model_capabilities(&rejected), None, "{rejected}");
        }
    }

    #[test]
    fn reads_custom_model_entries() {
        let input = json!([
            "  my-model  ",
            "my-model",
            "",
            3,
            null,
            {"slug": " other ", "name": "  Other  "},
            {"slug": "third", "name": "   "},
            {"slug": "caps", "capabilities": {"optionDescriptors": [{"id": "effort", "label": "E", "type": "select", "options": [{"id": "a", "label": "A"}]}]}},
            {"slug": "badcaps", "capabilities": {"optionDescriptors": [{"id": ""}]}},
            {"slug": "nullcaps", "capabilities": null},
            {"slug": "emptycaps", "capabilities": {}},
            {"name": "noslug"},
            {"slug": 5}
        ]);
        let entries = read_custom_model_entries(&input);
        let actual: Vec<String> = entries
            .iter()
            .map(|entry| {
                let capabilities = match &entry.capabilities {
                    Some(capabilities) => serde_json::to_string(capabilities).unwrap(),
                    None => "null".to_string(),
                };
                format!("{}|{}|{}", entry.slug, entry.name, capabilities)
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                "my-model|my-model|null",
                "other|Other|null",
                "third|third|null",
                "caps|caps|{\"optionDescriptors\":[{\"id\":\"effort\",\"label\":\"E\",\"type\":\"select\",\"options\":[{\"id\":\"a\",\"label\":\"A\"}]}]}",
                "badcaps|badcaps|null",
                "nullcaps|nullcaps|null",
                "emptycaps|emptycaps|{\"optionDescriptors\":[]}",
            ]
        );
        for empty in [json!("x"), json!(null), json!({})] {
            assert!(read_custom_model_entries(&empty).is_empty());
        }
    }
}
