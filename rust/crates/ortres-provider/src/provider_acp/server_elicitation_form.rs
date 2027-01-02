#![allow(dead_code)]
//! Ported from `packages/provider-acp/src/server/elicitationForm.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

use ortres_shared::js_text::js_trim;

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
        values: HashSet<String>,
    },
    MultiChoice {
        values: HashSet<String>,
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
    fields: Vec<(String, Field)>,
    /// A choice's id to the id of its free-text field.
    companions: HashMap<String, String>,
    required: HashSet<String>,
    allow_other: bool,
}

impl ElicitationForm {
    /// `content`: types answers as the schema declares them. Unknown keys and options are dropped,
    /// as is an answer that does not fit its field. `None` when a required field is left without a
    /// valid answer.
    pub fn content(&self, answers: &Map<String, Value>) -> Option<Map<String, Value>> {
        let mut entries = Map::new();
        for (id, field) in &self.fields {
            if self.companions.values().any(|companion| companion == id) {
                continue;
            }
            let answer = answers.get(id);
            let text = answer.and_then(Value::as_str);
            if let Some(typed) = answer.and_then(|answer| typed_answer(field, answer)) {
                entries.insert(id.clone(), typed.to_json());
            } else if self.allow_other
                && matches!(field, Field::Choice { .. })
                && let Some(text) = text.filter(|text| !js_trim(text).is_empty())
            {
                entries.insert(id.clone(), Value::from(text));
            } else if let (Some(companion), Some(text)) = (self.companions.get(id), text) {
                entries.insert(companion.clone(), Value::from(text));
            } else if self.required.contains(id) {
                return None;
            }
        }
        Some(entries)
    }
}

/// `OrchestrationV2UserInputQuestion` - question in the form.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<ElicitationOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_custom_answer: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<bool>,
    /// The fewest options a non-empty multi-select answer may check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_selections: Option<u32>,
    /// The most options a multi-select answer may check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_selections: Option<u32>,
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

impl ElicitationContentValue {
    fn to_json(&self) -> Value {
        match self {
            Self::Text(text) | Self::Choice(text) => Value::from(text.as_str()),
            Self::Boolean(value) => Value::Bool(*value),
            Self::MultiChoice(values) => Value::from(values.clone()),
            // `JSON.stringify` writes whole numbers without a fraction.
            Self::Number(value)
                if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 =>
            {
                Value::from(*value as i64)
            }
            Self::Number(value) => Value::from(*value),
        }
    }
}

/// `text` - helper to extract non-empty trimmed text.
fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = js_trim(s);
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
        let trimmed = js_trim(s).to_owned();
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
    let unique_labels: HashSet<&String> = options.iter().map(|o| &o.label).collect();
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

            let options = if let Some(one_of) = one_of_val.filter(|value| value.is_array()) {
                choice_options(one_of, titled_option)?
            } else {
                enum_options(enum_val?)?
            };

            let values: HashSet<String> = options.iter().filter_map(|o| o.value.clone()).collect();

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
            let values: HashSet<String> = options.iter().filter_map(|o| o.value.clone()).collect();

            let min_items = property
                .get("minItems")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as usize;

            let max_items = property
                .get("maxItems")
                .and_then(Value::as_f64)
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

/// `Number(text)` of a trimmed text; `None` for `NaN` and for an empty text.
fn js_number(text: &str) -> Option<f64> {
    let radix = |digits: &str, radix| {
        // `from_str_radix` accepts a sign, which JavaScript does not after a prefix.
        if digits.starts_with(['+', '-']) {
            return None;
        }
        u64::from_str_radix(digits, radix)
            .ok()
            .map(|value| value as f64)
    };
    match text.get(..2) {
        Some("0x" | "0X") => radix(&text[2..], 16),
        Some("0o" | "0O") => radix(&text[2..], 8),
        Some("0b" | "0B") => radix(&text[2..], 2),
        _ => text.parse::<f64>().ok(),
    }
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
                js_number(js_trim(s))?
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

            let mut selected: Vec<String> = Vec::new();
            for entry in arr.iter().filter_map(Value::as_str) {
                if values.contains(entry) && !selected.iter().any(|known| known == entry) {
                    selected.push(entry.to_owned());
                }
            }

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
    let schema = unknown_record(requested_schema);

    let required: HashSet<String> = schema
        .and_then(|schema| schema.get("required"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut fields: Vec<(String, Field)> = Vec::new();
    let mut parsed_fields: Vec<(String, Map<String, Value>, Vec<ElicitationOption>)> = Vec::new();

    let properties = schema
        .and_then(|schema| schema.get("properties"))
        .and_then(unknown_record);

    for (id, value) in properties.into_iter().flatten() {
        let property = unknown_record(value)?;
        let parsed = parse_field(property)?;

        // Question ids must survive the contract's trim to round-trip answers.
        if text(&Value::String(id.clone()))?.as_str() != id {
            return None;
        }

        fields.push((id.clone(), parsed.0));
        parsed_fields.push((id.clone(), property.clone(), parsed.1));
    }

    // An optional `<id>__other` text field (OMP's ask dialog) is the free-text answer to
    // optional single choice `<id>`: ask them as one question and send custom text to the
    // companion. Multi-select keeps both fields, since it can answer with options and text.
    let mut companions: HashMap<String, String> = HashMap::new();
    for (id, field) in &fields {
        let companion_id = format!("{}__other", id);
        if matches!(field, Field::Choice { .. })
            && fields
                .iter()
                .any(|(id, field)| *id == companion_id && matches!(field, Field::Text))
            && !required.contains(id)
            && !required.contains(&companion_id)
        {
            companions.insert(id.clone(), companion_id);
        }
    }

    let folded: HashSet<String> = companions.values().cloned().collect();

    let mut questions: Vec<OrchestrationV2UserInputQuestion> = Vec::new();
    for (id, property, options) in parsed_fields {
        if folded.contains(&id) {
            continue;
        }

        let (_, field) = fields.iter().find(|(known, _)| *known == id)?;
        let header = property
            .get("title")
            .and_then(text)
            .unwrap_or_else(|| format!("Question {}", questions.len() + 1));
        let question_text = property
            .get("description")
            .and_then(text)
            .unwrap_or_else(|| message.to_string());

        let allow_custom_answer = match field {
            Field::Text | Field::Number { .. } => None,
            Field::Choice { .. } => {
                if companions.contains_key(&id) || allow_other {
                    None
                } else {
                    Some(false)
                }
            }
            Field::Boolean | Field::MultiChoice { .. } => Some(false),
        };

        let multi_select = match field {
            Field::MultiChoice { .. } => Some(true),
            _ => None,
        };
        let min_selections = match field {
            Field::MultiChoice { min_items, .. } if *min_items > 1 => Some(*min_items as u32),
            _ => None,
        };
        let max_selections = match field {
            Field::MultiChoice {
                values, max_items, ..
            } if *max_items < values.len() => Some(*max_items as u32),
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
            _ if !required.contains(&id) => Some(false),
            _ => None,
        };

        questions.push(OrchestrationV2UserInputQuestion {
            id,
            header,
            question: question_text,
            options,
            allow_custom_answer,
            multi_select,
            min_selections,
            max_selections,
            required: required_field,
        });
    }

    Some(ElicitationForm {
        questions,
        fields,
        companions,
        required,
        allow_other,
    })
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

    fn answers(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn preserves_enum_values_with_distinct_readable_labels() {
        for (values, labels) in [
            ([" padded ", "", "plain"], ["padded", r#""""#, "plain"]),
            ([" a", "a", "b"], [r#"" a""#, r#""a""#, "b"]),
            ([" a", "a", r#""a""#], [r#"" a""#, r#""a""#, r#""\"a\"""#]),
        ] {
            for array in [false, true] {
                let answer = if array {
                    json!({ "type": "array", "items": { "type": "string", "enum": values } })
                } else {
                    json!({ "type": "string", "enum": values })
                };
                let schema = json!({
                    "type": "object",
                    "properties": { "answer": answer },
                    "required": ["answer"],
                });
                let form = parse_elicitation_form(&schema, "Choose", false).unwrap();
                let question = serde_json::to_value(&form.questions[0]).unwrap();
                let options = question["options"].as_array().unwrap();
                let shown: Vec<_> = options.iter().map(|o| o["label"].clone()).collect();
                let kept: Vec<_> = options.iter().map(|o| o["value"].clone()).collect();
                assert_eq!(json!(shown), json!(labels));
                assert_eq!(json!(kept), json!(values));
                assert_eq!(question["allowCustomAnswer"], json!(false));
                assert_eq!(question.get("multiSelect"), array.then_some(&json!(true)));
                for value in values {
                    let given = answers(if array {
                        json!({ "answer": [value] })
                    } else {
                        json!({ "answer": value })
                    });
                    assert_eq!(form.content(&given), Some(given.clone()));
                }
            }
        }
    }

    #[test]
    fn asks_each_question_once_when_a_choice_has_a_free_text_companion_field() {
        let ask = |question: &str, header: &str| {
            json!({
                "type": "string",
                "title": question,
                "description": header,
                "oneOf": [{ "const": "Yes", "title": "Yes" }, { "const": "No", "title": "No" }],
            })
        };
        let other = json!({ "type": "string", "title": "Other (type your own)" });
        let schema = json!({
            "type": "object",
            "properties": {
                "q0": ask("Use Postgres for the new service?", "Database"),
                "q0__other": other,
                "q1": ask("Deploy to staging first?", "Deploy"),
                "q1__other": other,
            },
        });
        let form = parse_elicitation_form(&schema, "Answer 2 questions", false).unwrap();
        let asks: Vec<_> = form
            .questions
            .iter()
            .map(|q| q.header.ends_with('?') || q.question.ends_with('?'))
            .collect();
        assert_eq!(asks, [true, true]);
        assert_eq!(
            form.content(&answers(json!({ "q0": "Yes", "q1": "Only on Fridays" }))),
            Some(answers(
                json!({ "q0": "Yes", "q1__other": "Only on Fridays" })
            ))
        );

        let schema = json!({
            "type": "object",
            "properties": {
                "q0": {
                    "type": "array",
                    "title": "Databases?",
                    "items": { "anyOf": [{ "const": "Postgres" }] },
                },
                "q0__other": other,
            },
        });
        let multi = parse_elicitation_form(&schema, "Databases?", false).unwrap();
        let required: Vec<_> = multi
            .questions
            .iter()
            .map(|q| (q.id.as_str(), q.required))
            .collect();
        assert_eq!(required, [("q0", None), ("q0__other", Some(false))]);
        let given = answers(json!({ "q0": ["Postgres"], "q0__other": "SQLite" }));
        assert_eq!(multi.content(&given), Some(given.clone()));
    }

    #[test]
    fn requires_a_multi_select_only_for_a_required_minimum() {
        let items = json!({ "type": "string", "enum": ["web", "mobile"] });
        let schema = json!({
            "type": "object",
            "properties": {
                "targets": { "type": "array", "minItems": 1, "items": items },
                "extras": { "type": "array", "items": items },
                "platforms": { "type": "array", "minItems": 1, "items": items },
            },
            "required": ["targets"],
        });
        let form = parse_elicitation_form(&schema, "Choose", false).unwrap();
        let required: Vec<_> = form
            .questions
            .iter()
            .map(|q| (q.id.as_str(), q.required))
            .collect();
        assert_eq!(
            required,
            [
                ("targets", Some(true)),
                ("extras", None),
                ("platforms", None)
            ]
        );
        assert_eq!(
            form.content(&answers(
                json!({ "targets": ["web"], "extras": [], "platforms": [] })
            )),
            Some(answers(json!({ "targets": ["web"], "extras": [] })))
        );
    }

    #[test]
    fn multi_select_limits_reach_clients_and_reject_out_of_range_answers() {
        let items = json!({ "type": "string", "enum": ["a", "b", "c"] });
        let schema = json!({
            "type": "object",
            "properties": {
                "targets": {
                    "type": "array", "minItems": 2, "maxItems": 2, "items": items
                }
            },
            "required": ["targets"],
        });
        let form = parse_elicitation_form(&schema, "Choose", false).unwrap();
        let question = &form.questions[0];
        assert_eq!(question.min_selections, Some(2));
        assert_eq!(question.max_selections, Some(2));
        assert_eq!(form.content(&answers(json!({ "targets": ["a"] }))), None);
        assert_eq!(
            form.content(&answers(json!({ "targets": ["a", "b", "c"] }))),
            None
        );
        assert_eq!(
            form.content(&answers(json!({ "targets": ["a", "b"] }))),
            Some(answers(json!({ "targets": ["a", "b"] })))
        );
    }

    #[test]
    fn allow_other_takes_typed_text_for_a_choice() {
        let schema = json!({ "properties": { "color": { "type": "string", "enum": ["red"] } } });
        let given = answers(json!({ "color": "teal" }));
        let open = parse_elicitation_form(&schema, "Choose", true).unwrap();
        assert_eq!(open.questions[0].allow_custom_answer, None);
        assert_eq!(open.content(&given), Some(given.clone()));
        let closed = parse_elicitation_form(&schema, "Choose", false).unwrap();
        assert_eq!(closed.content(&given), Some(Map::new()));
    }

    #[test]
    fn a_form_without_properties_asks_nothing() {
        for schema in [json!(null), json!({ "type": "object" })] {
            let form = parse_elicitation_form(&schema, "Choose", false).unwrap();
            assert!(form.questions.is_empty());
            assert_eq!(form.content(&Map::new()), Some(Map::new()));
        }
    }

    #[test]
    fn marks_optional_choices_numbers_and_booleans_optional_and_omits_blank_answers() {
        let schema = json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer" },
                "ratio": { "type": "number" },
                "retries": { "type": "integer" },
                "threshold": { "type": "number" },
                "color": { "type": "string", "enum": ["red", "blue"] },
                "confirm": { "type": "boolean" },
            },
            "required": ["retries", "threshold"],
        });
        let form = parse_elicitation_form(&schema, "Configure limits", false).unwrap();
        let required: Vec<_> = form
            .questions
            .iter()
            .map(|question| (question.id.as_str(), question.required))
            .collect();
        assert_eq!(
            required,
            [
                ("limit", Some(false)),
                ("ratio", Some(false)),
                ("retries", None),
                ("threshold", None),
                ("color", Some(false)),
                ("confirm", Some(false)),
            ]
        );
        assert_eq!(
            form.content(&answers(
                json!({ "limit": "", "ratio": "", "retries": "3", "threshold": "0.5" })
            )),
            Some(answers(json!({ "retries": 3, "threshold": 0.5 })))
        );
        assert_eq!(
            form.content(&answers(
                json!({ "limit": "", "ratio": "", "retries": "", "threshold": "0.5" })
            )),
            None
        );
    }

    #[test]
    fn number_answers_convert_like_javascript() {
        for (text, number) in [
            ("0x10", Some(16.0)),
            ("1e3", Some(1000.0)),
            ("0x-1", None),
            ("", None),
        ] {
            assert_eq!(js_number(text), number);
        }
        let field = Field::Number { integer: false };
        assert_eq!(typed_answer(&field, &json!("Infinity")), None);
    }
}
