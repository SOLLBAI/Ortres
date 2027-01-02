#![allow(dead_code)]

//! Ported from `packages/provider-acp-registry/src/server/opencodeAcp.ts`.

use std::collections::{BTreeMap, BTreeSet};
use std::option::Option as StdOption;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::acp_session_config::js_trim;

const QUESTION_ID_PATTERN: &str = r"/^q\d+$/";
const COMPANION_SUFFIX: &str = "_custom";
const SPLIT_ATTACHMENTS_PATTERN: &str =
    r#"/^\n\nAttached (?:image|file) "(?:\\.|[^"\\\r\n])*": "/"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Option {
    pub label: String,
    pub description: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<Option>,
    #[serde(skip_serializing_if = "std::option::Option::is_none")]
    pub multi_select: StdOption<bool>,
    #[serde(skip_serializing_if = "std::option::Option::is_none")]
    pub allow_custom_answer: StdOption<bool>,
    #[serde(skip_serializing_if = "std::option::Option::is_none")]
    pub initial_answer: StdOption<String>,
    #[serde(skip_serializing_if = "std::option::Option::is_none")]
    pub required: StdOption<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ElicitationResponse {
    pub action: String,
    #[serde(skip_serializing_if = "std::option::Option::is_none")]
    pub content: StdOption<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeElicitationForm {
    pub questions: Vec<OrchestrationV2UserInputQuestion>,
    with_companion: BTreeSet<String>,
}

struct Choice {
    const_value: String,
    title: String,
    description: StdOption<String>,
}

fn is_form(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.get("properties").is_some_and(Value::is_object))
}

fn optional_string(object: &Map<String, Value>, key: &str) -> StdOption<StdOption<String>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

fn choice(value: &Value) -> StdOption<Choice> {
    let object = value.as_object()?;
    let const_value = object.get("const")?.as_str()?.to_owned();
    let title = object.get("title")?.as_str()?;
    if js_trim(title).is_empty() {
        return None;
    }
    let description = optional_string(object, "description")?;
    Some(Choice {
        const_value,
        title: title.to_owned(),
        description,
    })
}

fn is_choice_question(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("type").and_then(Value::as_str) != Some("string") {
        return false;
    }
    let Some(title) = object.get("title").and_then(Value::as_str) else {
        return false;
    };
    if js_trim(title).is_empty() {
        return false;
    }
    if optional_string(object, "description").is_none() {
        return false;
    }
    let Some(one_of) = object.get("oneOf").and_then(Value::as_array) else {
        return false;
    };
    one_of.iter().all(|entry| choice(entry).is_some())
}

fn is_text_question(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("type").and_then(Value::as_str) != Some("string") {
        return false;
    }
    let Some(title) = object.get("title").and_then(Value::as_str) else {
        return false;
    };
    if js_trim(title).is_empty() {
        return false;
    }
    optional_string(object, "description").is_some()
}

fn is_custom_companion(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("type").and_then(Value::as_str) != Some("string") {
        return false;
    }
    matches!(
        object.get("description").and_then(Value::as_str),
        Some("Type your own answer") | Some("Add your own answer")
    )
}

fn question_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('q') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
}

fn split_attachments(value: &str) -> StdOption<(String, String)> {
    let marker = value.find("\n\n")?;
    let suffix = &value[marker..];
    let rest = suffix.strip_prefix("\n\n")?;
    let rest = rest.strip_prefix("Attached ")?;
    let rest = ["image", "file"]
        .iter()
        .find_map(|kind| rest.strip_prefix(kind))?;
    let rest = rest.strip_prefix(" \"")?;
    let chars: Vec<char> = rest.chars().collect();
    let mut index = 0usize;
    loop {
        if chars.get(index) == Some(&'"') {
            if chars.get(index + 1) == Some(&':') && chars.get(index + 2) == Some(&' ') {
                return Some((value[..marker].to_owned(), suffix.to_owned()));
            }
            return None;
        }
        let character = *chars.get(index)?;
        if character == '\\' {
            let next = *chars.get(index + 1)?;
            if matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                return None;
            }
            index += 2;
        } else if matches!(character, '\r' | '\n') {
            return None;
        } else {
            index += 1;
        }
    }
}

fn find_choice<'a>(options: &'a [Option], value: &str) -> StdOption<&'a Option> {
    options.iter().find(|option| option.value == value)
}

fn cancel_response() -> ElicitationResponse {
    ElicitationResponse {
        action: "cancel".to_owned(),
        content: None,
    }
}

impl OpenCodeElicitationForm {
    pub fn respond(&self, answers: &Map<String, Value>) -> ElicitationResponse {
        let mut content = BTreeMap::new();
        for question in &self.questions {
            let Some(answer) = answers.get(&question.id) else {
                continue;
            };
            let Value::String(answer) = answer else {
                return cancel_response();
            };
            let companion_id = format!("{}{}", question.id, COMPANION_SUFFIX);
            if find_choice(&question.options, answer).is_some() {
                content.insert(question.id.clone(), answer.clone());
                continue;
            }
            if js_trim(answer).is_empty() {
                return cancel_response();
            }
            let split = split_attachments(answer);
            let attached = split
                .as_ref()
                .and_then(|(prefix, _)| find_choice(&question.options, prefix));
            if self.with_companion.contains(&question.id) {
                if let (Some(attached), Some((prefix, suffix))) = (attached, split.as_ref()) {
                    content.insert(question.id.clone(), prefix.clone());
                    content.insert(companion_id, format!("{}{}", attached.label, suffix));
                } else {
                    content.insert(companion_id, answer.clone());
                }
            } else if question.options.is_empty() {
                content.insert(question.id.clone(), answer.clone());
            } else {
                return cancel_response();
            }
        }
        ElicitationResponse {
            action: "accept".to_owned(),
            content: Some(content),
        }
    }
}

pub fn extract_open_code_elicitation_form(request: &Value) -> StdOption<OpenCodeElicitationForm> {
    let request_object = request.as_object()?;
    if request_object.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    let requested_schema = request_object.get("requestedSchema")?;
    if !is_form(requested_schema) {
        return None;
    }
    let properties = requested_schema
        .as_object()?
        .get("properties")?
        .as_object()?;
    let mut questions = Vec::new();
    let mut with_companion = BTreeSet::new();
    let mut choices = 0usize;
    for (id, field) in properties {
        if !question_id(id) {
            let owner = id.strip_suffix(COMPANION_SUFFIX)?;
            if !question_id(owner) || !properties.contains_key(owner) {
                return None;
            }
            continue;
        }
        let companion_key = format!("{id}{COMPANION_SUFFIX}");
        let companion = properties.get(&companion_key);
        let has_companion = companion.is_some();
        if let Some(companion) = companion
            && !is_custom_companion(companion)
        {
            return None;
        }
        if !is_text_question(field) {
            return None;
        }
        let field_object = field.as_object()?;
        let field_choices: StdOption<Vec<Option>> = if is_choice_question(field) {
            let entries = field_object.get("oneOf").and_then(Value::as_array)?;
            let mut options = Vec::with_capacity(entries.len());
            for entry in entries {
                let choice = choice(entry)?;
                let description = match choice.description.as_deref() {
                    Some(description) => {
                        let trimmed = js_trim(description);
                        if trimmed.is_empty() {
                            choice.title.clone()
                        } else {
                            trimmed.to_owned()
                        }
                    }
                    None => choice.title.clone(),
                };
                options.push(Option {
                    label: choice.title,
                    description,
                    value: choice.const_value,
                });
            }
            Some(options)
        } else {
            None
        };
        if field_choices.is_none()
            && ["enum", "oneOf", "anyOf", "items"]
                .iter()
                .any(|key| field_object.contains_key(*key))
        {
            return None;
        }
        let options = field_choices.unwrap_or_default();
        if !options.is_empty() {
            choices += 1;
        }
        if has_companion {
            with_companion.insert(id.clone());
        }
        let title = field_object.get("title")?.as_str()?.to_owned();
        let question = match field_object.get("description").and_then(Value::as_str) {
            Some(description) => {
                let trimmed = js_trim(description);
                if trimmed.is_empty() {
                    title.clone()
                } else {
                    trimmed.to_owned()
                }
            }
            None => title.clone(),
        };
        let allow_custom_answer = has_companion || options.is_empty();
        questions.push(OrchestrationV2UserInputQuestion {
            id: id.clone(),
            header: title,
            question,
            options,
            multi_select: None,
            allow_custom_answer: Some(allow_custom_answer),
            initial_answer: None,
            required: None,
        });
    }
    if choices == 0 {
        return None;
    }
    Some(OpenCodeElicitationForm {
        questions,
        with_companion,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request(properties: Value) -> Value {
        json!({
            "mode": "form",
            "sessionId": "session-id",
            "message": "Questions",
            "requestedSchema": { "type": "object", "properties": properties },
        })
    }

    fn color_question() -> Value {
        json!({
            "type": "string",
            "title": "Color preference",
            "description": "Which color do you prefer?",
            "oneOf": [
                { "const": "red", "title": "Red", "description": "Choose the color red" },
                { "const": "blue", "title": "Blue" }
            ],
            "default": "red",
        })
    }

    fn color_companion() -> Value {
        json!({
            "type": "string",
            "title": "Color preference (other)",
            "description": "Type your own answer",
            "minLength": 1,
        })
    }

    fn multi_color_question() -> Value {
        json!({
            "type": "array",
            "title": "Colors",
            "description": "Which colors?",
            "items": {
                "anyOf": [
                    { "const": "red", "title": "Red" },
                    { "const": "blue", "title": "Blue" }
                ],
            },
        })
    }

    fn multi_color_companion() -> Value {
        json!({ "type": "string", "description": "Add your own answer" })
    }

    fn attachment() -> &'static str {
        "\n\nAttached image \"shot.png\": \"/tmp/shot.png\""
    }

    fn respond(form: &OpenCodeElicitationForm, answers: Value) -> StdOption<Value> {
        let answers = answers.as_object()?;
        serde_json::to_value(form.respond(answers)).ok()
    }

    #[test]
    fn folds_the_custom_answer_companion_into_its_question() {
        let form = extract_open_code_elicitation_form(&request(json!({
            "q0": color_question(),
            "q0_custom": color_companion(),
            "q1": { "type": "string", "title": "Notes", "description": "Anything else?" },
        })));
        assert!(form.is_some());
        let Some(form) = form else {
            return;
        };
        assert_eq!(
            serde_json::to_value(&form.questions).ok(),
            Some(json!([
                {
                    "id": "q0",
                    "header": "Color preference",
                    "question": "Which color do you prefer?",
                    "options": [
                        { "label": "Red", "description": "Choose the color red", "value": "red" },
                        { "label": "Blue", "description": "Blue", "value": "blue" }
                    ],
                    "allowCustomAnswer": true,
                },
                {
                    "id": "q1",
                    "header": "Notes",
                    "question": "Anything else?",
                    "options": [],
                    "allowCustomAnswer": true,
                }
            ]))
        );
        assert_eq!(
            respond(&form, json!({ "q0": "blue", "q1": "Later" })),
            Some(json!({
                "action": "accept",
                "content": { "q0": "blue", "q1": "Later" }
            }))
        );
    }

    #[test]
    fn prefers_an_option_value_over_an_earlier_option_label() {
        let mut q0 = color_question();
        q0["oneOf"] = json!([
            { "const": "a", "title": "b" },
            { "const": "b", "title": "B" }
        ]);
        let form = extract_open_code_elicitation_form(&request(json!({
            "q0": q0,
            "q0_custom": color_companion(),
        })));
        assert!(form.is_some());
        let Some(form) = form else {
            return;
        };
        assert_eq!(
            respond(&form, json!({ "q0": "b" })),
            Some(json!({ "action": "accept", "content": { "q0": "b" } }))
        );
    }

    #[test]
    fn sends_a_free_form_answer_to_the_companion_field() {
        let form = extract_open_code_elicitation_form(&request(json!({
            "q0": color_question(),
            "q0_custom": color_companion(),
        })));
        assert!(form.is_some());
        let Some(form) = form else {
            return;
        };
        assert_eq!(
            respond(&form, json!({ "q0": "green" })),
            Some(json!({
                "action": "accept",
                "content": { "q0_custom": "green" }
            }))
        );
    }

    #[test]
    fn keeps_attachment_text_with_the_selected_option() {
        let form = extract_open_code_elicitation_form(&request(json!({
            "q0": color_question(),
            "q0_custom": color_companion(),
        })));
        assert!(form.is_some());
        let Some(form) = form else {
            return;
        };
        let answer = format!("blue{}", attachment());
        assert_eq!(
            respond(&form, json!({ "q0": answer })),
            Some(json!({
                "action": "accept",
                "content": {
                    "q0": "blue",
                    "q0_custom": format!("Blue{}", attachment()),
                }
            }))
        );
    }

    #[test]
    fn cancels_empty_or_multi_value_answers_to_a_single_select_question() {
        let form = extract_open_code_elicitation_form(&request(json!({
            "q0": color_question(),
            "q0_custom": color_companion(),
        })));
        assert!(form.is_some());
        let Some(form) = form else {
            return;
        };
        assert_eq!(
            respond(&form, json!({})),
            Some(json!({ "action": "accept", "content": {} }))
        );
        assert_eq!(
            respond(&form, json!({ "q0": "  " })),
            Some(json!({ "action": "cancel" }))
        );
        assert_eq!(
            respond(&form, json!({ "q0": ["red", "blue"] })),
            Some(json!({ "action": "cancel" }))
        );
    }

    #[test]
    fn leaves_a_text_only_form_to_the_generic_mapping() {
        assert!(
            extract_open_code_elicitation_form(&request(json!({
                "q0": { "type": "string", "title": "Name", "description": "Who?" },
            })))
            .is_none()
        );
    }

    #[test]
    fn leaves_an_unrelated_field_to_the_generic_mapping() {
        assert!(
            extract_open_code_elicitation_form(&request(json!({
                "q0": color_question(),
                "q0_custom": color_companion(),
                "extra": {},
            })))
            .is_none()
        );
    }

    #[test]
    fn leaves_a_multi_select_choice_to_the_generic_mapping() {
        assert!(
            extract_open_code_elicitation_form(&request(json!({
                "q0": multi_color_question(),
                "q0_custom": multi_color_companion(),
            })))
            .is_none()
        );
    }

    #[test]
    fn leaves_an_orphan_companion_to_the_generic_mapping() {
        assert!(
            extract_open_code_elicitation_form(&request(json!({
                "q0_custom": color_companion(),
            })))
            .is_none()
        );
    }

    #[test]
    fn leaves_an_enum_choice_to_the_generic_mapping() {
        assert!(
            extract_open_code_elicitation_form(&request(json!({
                "q0": color_question(),
                "q1": { "type": "string", "title": "Size", "enum": ["S"] },
            })))
            .is_none()
        );
    }

    #[test]
    fn leaves_a_choice_without_a_title_to_the_generic_mapping() {
        let mut q1 = color_question();
        q1["oneOf"] = json!([{ "const": "red" }]);
        assert!(
            extract_open_code_elicitation_form(&request(json!({
                "q0": color_question(),
                "q1": q1,
            })))
            .is_none()
        );
    }
}
