#![allow(dead_code)]
//! Ported from `packages/provider-acp/src/server/elicitationForm.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;

use super::server_client_policy::unknown_record;

/// `Field` - form field type definition.
#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    Text,
    Number {
        integer: bool,
    },
    Boolean,
    Choice {
        values: std::collections::HashSet<String>,
    },
    MultiChoice {
        values: std::collections::HashSet<String>,
        min_items: usize,
        max_items: usize,
    },
}

/// `Option` - option/choice type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ElicitationOption {
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// `ElicitationForm` - main form structure.
#[derive(Debug, Clone)]
pub struct ElicitationForm {
    pub questions: Vec<OrchestrationV2UserInputQuestion>,
}

/// `OrchestrationV2UserInputQuestion` - question in the form.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationV2UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<ElicitationOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_custom_answer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// `ElicitationContentValue` - typed answer value.
#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationContentValue {
    Text(String),
    Number(f64),
    Boolean(bool),
    Choice(String),
    MultiChoice(Vec<String>),
}

/// `text` - helper to extract non-empty trimmed text.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        _ => None,
    }
}

/// `choiceOptions` - All of `entries` as options, or undefined when any entry cannot be one.
fn choice_options(
    entries: &Value,
    to_option: fn(&Value) -> Option<ElicitationOption>,
) -> Option<Vec<ElicitationOption>> {
    let arr = entries.as_array()?;
    if arr.is_empty() {
        return None;
    }

    let mut options = Vec::new();
    for entry in arr {
        let option = to_option(entry)?;
        options.push(option);
    }
    Some(options)
}

/// `enumOptions` - convert enum array to options with proper labels.
fn enum_options(entries: &Value) -> Option<Vec<ElicitationOption>> {
    let arr = entries.as_array()?;
    if arr.is_empty() {
        return None;
    }

    // Check all entries are strings
    for value in arr {
        if !value.is_string() {
            return None;
        }
    }

    // Count occurrences for label generation
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut trimmed_values: Vec<String> = Vec::new();
    for value in arr {
        let s = value.as_str()?;
        let trimmed = s.trim().to_string();
        trimmed_values.push(trimmed.clone());
        *counts.entry(trimmed).or_insert(0) += 1;
    }

    // Generate options
    let mut options: Vec<ElicitationOption> = trimmed_values
        .iter()
        .zip(arr.iter())
        .filter_map(|(plain, original)| {
            let label = if !plain.is_empty() && counts.get(plain) == Some(&1) {
                plain.clone()
            } else {
                // JSON stringify the original value
                serde_json::to_string(original).unwrap_or_else(|_| original.to_string())
            };
            Some(ElicitationOption {
                label: label.clone(),
                description: label,
                value: Some(original.as_str()?.to_string()),
            })
        })
        .collect();

    // Check for label collisions and quote if needed
    let unique_labels: std::collections::HashSet<&String> =
        options.iter().map(|o| &o.label).collect();
    if unique_labels.len() != options.len() {
        // Collision detected - quote all values
        for option in &mut options {
            let value = option.value.as_ref()?;
            let label = serde_json::to_string(value).ok()?;
            option.label = label.clone();
            option.description = label;
        }
    }

    Some(options)
}

/// `titledOption` - Titled entries (`oneOf` on strings, `anyOf` on array items) carry a title for their `const`.
fn titled_option(entry: &Value) -> Option<ElicitationOption> {
    let option = unknown_record(entry)?;
    let label = option
        .get("title")
        .and_then(text)
        .or_else(|| option.get("const").and_then(text));

    let const_value = option.get("const")?;
    if !const_value.is_string() {
        return None;
    }

    let label = label?;
    let description = option
        .get("description")
        .and_then(text)
        .unwrap_or_else(|| label.clone());

    Some(ElicitationOption {
        label,
        description,
        value: Some(const_value.as_str()?.to_string()),
    })
}

/// `parseField` - parse individual form field.
fn parse_field(property: &Map<String, Value>) -> Option<(Field, Vec<ElicitationOption>)> {
    let field_type = property.get("type")?.as_str()?;

    match field_type {
        "string" => {
            // ACP treats a null `enum` or `oneOf` like an omitted one.
            let enum_val = property.get("enum").filter(|v| !v.is_null());
            let one_of_val = property.get("oneOf").filter(|v| !v.is_null());

            if enum_val.is_none() && one_of_val.is_none() {
                return Some((Field::Text, vec![]));
            }

            let options = if let Some(one_of) = one_of_val {
                choice_options(one_of, titled_option)?
            } else {
                enum_options(enum_val?)?
            };

            let values: std::collections::HashSet<String> =
                options.iter().filter_map(|o| o.value.clone()).collect();

            Some((Field::Choice { values }, options))
        }
        "array" => {
            // String items list plain values in `enum`; titled items list `{ const, title }` in `anyOf`.
            let items = unknown_record(property.get("items")?)?;
            let item_type = items.get("type").and_then(|v| v.as_str());

            let options = if item_type == Some("string") {
                enum_options(items.get("enum")?)?
            } else if items.get("type").is_none() {
                choice_options(items.get("anyOf")?, titled_option)?
            } else {
                return None;
            };

            // The schema decode already limits counts to non-negative integers.
            let values: std::collections::HashSet<String> =
                options.iter().filter_map(|o| o.value.clone()).collect();

            let min_items = property
                .get("minItems")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;

            let max_items = property
                .get("maxItems")
                .and_then(|v| v.as_u64())
                .map_or(usize::MAX, |v| v as usize);

            // Empty-only questions carry no choice worth asking.
            if max_items == 0 || min_items > max_items || min_items > values.len() {
                return None;
            }

            Some((
                Field::MultiChoice {
                    values,
                    min_items,
                    max_items,
                },
                options,
            ))
        }
        "boolean" => {
            let options = vec![
                ElicitationOption {
                    label: "true".to_string(),
                    description: "Yes".to_string(),
                    value: Some("true".to_string()),
                },
                ElicitationOption {
                    label: "false".to_string(),
                    description: "No".to_string(),
                    value: Some("false".to_string()),
                },
            ];
            Some((Field::Boolean, options))
        }
        "number" | "integer" => {
            let integer = field_type == "integer";
            Some((Field::Number { integer }, vec![]))
        }
        _ => None,
    }
}

/// `optionValue` - extract option value.
fn option_value(option: &ElicitationOption) -> String {
    option
        .value
        .as_ref()
        .cloned()
        .unwrap_or_else(|| option.label.clone())
}

/// `typedAnswer` - extract typed answer from form.
fn typed_answer(field: &Field, answer: &Value) -> Option<ElicitationContentValue> {
    match field {
        Field::Text => {
            if let Value::String(s) = answer {
                Some(ElicitationContentValue::Text(s.clone()))
            } else {
                None
            }
        }
        Field::Boolean => {
            if let Value::Bool(b) = answer {
                Some(ElicitationContentValue::Boolean(*b))
            } else if let Value::String(s) = answer {
                match s.as_str() {
                    "true" => Some(ElicitationContentValue::Boolean(true)),
                    "false" => Some(ElicitationContentValue::Boolean(false)),
                    _ => None,
                }
            } else {
                None
            }
        }
        Field::Number { integer } => {
            let parsed = if let Value::Number(n) = answer {
                n.as_f64()?
            } else if let Value::String(s) = answer {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return None;
                }
                trimmed.parse::<f64>().ok()?
            } else {
                return None;
            };

            if !parsed.is_finite() {
                return None;
            }

            if *integer && parsed.fract() != 0.0 {
                return None;
            }

            Some(ElicitationContentValue::Number(parsed))
        }
        Field::Choice { values } => {
            if let Value::String(s) = answer {
                if values.contains(s) {
                    Some(ElicitationContentValue::Choice(s.clone()))
                } else {
                    None
                }
            } else {
                None
            }
        }
        Field::MultiChoice {
            values,
            min_items,
            max_items,
        } => {
            let arr = answer.as_array()?;

            let selected: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str())
                .filter(|s| values.contains(*s))
                .map(str::to_string)
                .collect();

            // `[]` is an explicit empty selection, but a selection of only unknown options is not one.
            if selected.is_empty() && !arr.is_empty() {
                return None;
            }

            if selected.len() >= *min_items && selected.len() <= *max_items {
                Some(ElicitationContentValue::MultiChoice(selected))
            } else {
                None
            }
        }
    }
}

/// `parseElicitationForm` - parse complete elicitation form.
pub fn parse_elicitation_form(
    requested_schema: &Value,
    message: &str,
    allow_other: bool,
) -> Option<ElicitationForm> {
    let schema = unknown_record(requested_schema)?;

    let required: std::collections::HashSet<String> = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut fields: HashMap<String, Field> = HashMap::new();
    let mut parsed_fields: Vec<(String, Map<String, Value>, Vec<ElicitationOption>)> = Vec::new();

    let properties = unknown_record(schema.get("properties")?)?;

    for (id, value) in properties {
        let property = unknown_record(value)?;
        let parsed = parse_field(property)?;

        // Question ids must survive the contract's trim to round-trip answers.
        if text(&Value::String(id.clone()))?.as_str() != id {
            return None;
        }

        fields.insert(id.clone(), parsed.0);
        parsed_fields.push((id.clone(), property.clone(), parsed.1));
    }

    // An optional `<id>__other` text field (OMP's ask dialog) is the free-text answer to
    // optional single choice `<id>`: ask them as one question and send custom text to the
    // companion. Multi-select keeps both fields, since it can answer with options and text.
    let mut companions: HashMap<String, String> = HashMap::new();
    for (id, field) in &fields {
        let companion_id = format!("{}__other", id);
        if let Some(companion_field) = fields.get(&companion_id)
            && matches!(field, Field::Choice { .. })
            && matches!(companion_field, Field::Text)
            && !required.contains(id)
            && !required.contains(&companion_id)
        {
            companions.insert(id.clone(), companion_id);
        }
    }

    let folded: std::collections::HashSet<String> = companions.values().cloned().collect();

    let mut questions: Vec<OrchestrationV2UserInputQuestion> = Vec::new();
    for (id, property, options) in parsed_fields {
        if folded.contains(&id) {
            continue;
        }

        let field = fields.get(&id)?;
        let header = text(property.get("title")?)
            .unwrap_or_else(|| format!("Question {}", questions.len() + 1));
        let question_text =
            text(property.get("description")?).unwrap_or_else(|| message.to_string());

        let allow_custom_answer = match field {
            Field::Text | Field::Number { .. } => None,
            Field::Choice { .. } => {
                if companions.contains_key(&id) || allow_other {
                    None
                } else {
                    Some(false)
                }
            }
            _ => None,
        };

        let multi_select = match field {
            Field::MultiChoice { .. } => Some(true),
            _ => None,
        };

        let required_field = match field {
            Field::MultiChoice { min_items, .. } => {
                if *min_items > 0 && required.contains(&id) {
                    Some(true)
                } else {
                    None
                }
            }
            Field::Text if !required.contains(&id) => Some(false),
            _ => None,
        };

        questions.push(OrchestrationV2UserInputQuestion {
            id,
            header,
            question: question_text,
            options,
            allow_custom_answer,
            multi_select,
            required: required_field,
        });
    }

    Some(ElicitationForm { questions })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_text_helper() {
        assert_eq!(text(&json!("hello")), Some("hello".to_string()));
        assert_eq!(text(&json!("  hello  ")), Some("hello".to_string()));
        assert_eq!(text(&json!("")), None);
        assert_eq!(text(&json!("   ")), None);
        assert_eq!(text(&json!(123)), None);
    }

    #[test]
    fn test_parse_field_text() {
        let property = json!({
            "type": "string"
        });
        let property_map = property.as_object().unwrap();
        let result = parse_field(property_map);
        assert!(result.is_some());
        let (field, options) = result.unwrap();
        assert_eq!(field, Field::Text);
        assert!(options.is_empty());
    }

    #[test]
    fn test_parse_field_boolean() {
        let property = json!({
            "type": "boolean"
        });
        let property_map = property.as_object().unwrap();
        let result = parse_field(property_map);
        assert!(result.is_some());
        let (field, options) = result.unwrap();
        assert_eq!(field, Field::Boolean);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0].label, "true");
        assert_eq!(options[1].label, "false");
    }

    #[test]
    fn test_parse_field_number() {
        let property = json!({
            "type": "number"
        });
        let property_map = property.as_object().unwrap();
        let result = parse_field(property_map);
        assert!(result.is_some());
        let (field, options) = result.unwrap();
        assert_eq!(field, Field::Number { integer: false });
        assert!(options.is_empty());
    }

    #[test]
    fn test_typed_answer_text() {
        let field = Field::Text;
        assert_eq!(
            typed_answer(&field, &json!("hello")),
            Some(ElicitationContentValue::Text("hello".to_string()))
        );
        assert_eq!(typed_answer(&field, &json!(123)), None);
    }

    #[test]
    fn test_typed_answer_boolean() {
        let field = Field::Boolean;
        assert_eq!(
            typed_answer(&field, &json!(true)),
            Some(ElicitationContentValue::Boolean(true))
        );
        assert_eq!(
            typed_answer(&field, &json!("true")),
            Some(ElicitationContentValue::Boolean(true))
        );
        assert_eq!(
            typed_answer(&field, &json!("false")),
            Some(ElicitationContentValue::Boolean(false))
        );
        assert_eq!(typed_answer(&field, &json!("invalid")), None);
    }

    #[test]
    fn test_typed_answer_number() {
        let field = Field::Number { integer: false };
        assert_eq!(
            typed_answer(&field, &json!(42)),
            Some(ElicitationContentValue::Number(42.0))
        );
        assert_eq!(
            typed_answer(&field, &json!("42")),
            Some(ElicitationContentValue::Number(42.0))
        );
        assert_eq!(typed_answer(&field, &json!("invalid")), None);

        let int_field = Field::Number { integer: true };
        assert_eq!(
            typed_answer(&int_field, &json!(42)),
            Some(ElicitationContentValue::Number(42.0))
        );
        assert_eq!(typed_answer(&int_field, &json!(42.5)), None);
    }

    #[test]
    fn test_option_value() {
        let opt_with_value = ElicitationOption {
            label: "Label".to_string(),
            description: "Desc".to_string(),
            value: Some("val".to_string()),
        };
        assert_eq!(option_value(&opt_with_value), "val");

        let opt_without_value = ElicitationOption {
            label: "Label".to_string(),
            description: "Desc".to_string(),
            value: None,
        };
        assert_eq!(option_value(&opt_without_value), "Label");
    }
}
