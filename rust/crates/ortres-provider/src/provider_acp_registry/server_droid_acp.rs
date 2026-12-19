#![allow(dead_code)]
#![allow(clippy::type_complexity)]

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

fn is_trimmed_non_empty(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !js_trim(text).is_empty())
}

fn is_question_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("question_") else {
        return false;
    };
    let mut bytes = rest.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (b'1'..=b'9').contains(&first) && bytes.all(|byte| byte.is_ascii_digit())
}

fn is_option_const(value: &str) -> bool {
    value == "other"
        || value
            .strip_prefix("option_")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

pub fn is_droid_form(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let properties_ok = object.get("properties").is_some_and(Value::is_object);
    let required_ok = object.get("required").is_some_and(|required| {
        required
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    });
    properties_ok && required_ok
}

pub fn is_droid_question(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("type").and_then(Value::as_str) != Some("string") {
        return false;
    }
    if !is_trimmed_non_empty(object.get("title"))
        || !is_trimmed_non_empty(object.get("description"))
    {
        return false;
    }
    let Some(one_of) = object.get("oneOf").and_then(Value::as_array) else {
        return false;
    };
    one_of.iter().all(|option| {
        let Some(option) = option.as_object() else {
            return false;
        };
        let const_ok = option
            .get("const")
            .and_then(Value::as_str)
            .is_some_and(is_option_const);
        const_ok && is_trimmed_non_empty(option.get("title"))
    })
}

pub fn is_droid_companion(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.get("type").and_then(Value::as_str) == Some("string"))
}

fn utf16_units(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

fn find_subsequence(haystack: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn js_slice(units: &[u16], start: isize, end: isize) -> String {
    let length = units.len() as isize;
    let normalize = |index: isize| {
        if index < 0 {
            (length + index).max(0)
        } else {
            index.min(length)
        }
    };
    let start = normalize(start);
    let end = normalize(end);
    if end <= start {
        return String::new();
    }
    String::from_utf16_lossy(&units[start as usize..end as usize])
}

fn is_attached_reference(suffix: &str) -> bool {
    let Some(rest) = suffix.strip_prefix("\n\nAttached ") else {
        return false;
    };
    let rest = if let Some(rest) = rest.strip_prefix("image \"") {
        rest
    } else if let Some(rest) = rest.strip_prefix("file \"") {
        rest
    } else {
        return false;
    };
    let mut characters = rest.chars();
    loop {
        match characters.next() {
            Some('\\') => match characters.next() {
                Some('\n' | '\r' | '\u{2028}' | '\u{2029}') | None => return false,
                Some(_) => {}
            },
            Some('"') => return characters.as_str().starts_with(": "),
            Some('\n' | '\r') | None => return false,
            Some(_) => {}
        }
    }
}
fn respond(questions: &[Value], answers: &Value) -> Value {
    let answers = answers.as_object();
    let mut entries: Vec<(String, String)> = Vec::new();
    for question in questions {
        let Some(id) = question.get("id").and_then(Value::as_str) else {
            return json!({ "action": "cancel" });
        };
        let answer = answers.and_then(|answers| answers.get(id));
        let Some(answer) = answer.and_then(Value::as_str) else {
            return json!({ "action": "cancel" });
        };
        if js_trim(answer).is_empty() {
            return json!({ "action": "cancel" });
        }
        let options = question
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if options
            .iter()
            .any(|option| option.get("value").and_then(Value::as_str) == Some(answer))
        {
            entries.push((id.to_string(), answer.to_string()));
            continue;
        }
        let units = utf16_units(answer);
        let needle = utf16_units("\n\n");
        let attachment_start = find_subsequence(&units, &needle)
            .map(|index| index as isize)
            .unwrap_or(-1);
        let before_attachment = js_slice(&units, 0, attachment_start);
        let attachment_suffix = js_slice(&units, attachment_start, units.len() as isize);
        let selected_option = options.iter().find(|option| {
            option.get("value").and_then(Value::as_str) == Some(before_attachment.as_str())
                && is_attached_reference(&attachment_suffix)
        });
        let text = match selected_option {
            Some(option) => format!(
                "{}{}",
                option.get("label").and_then(Value::as_str).unwrap_or(""),
                js_slice(&units, attachment_start, units.len() as isize)
            ),
            None => answer.to_string(),
        };
        entries.push((id.to_string(), "other".to_string()));
        entries.push((format!("{id}_other"), text));
    }
    let mut content = Map::new();
    for (key, value) in entries {
        content.insert(key, Value::String(value));
    }
    json!({ "action": "accept", "content": content })
}

pub fn extract_droid_elicitation_form(
    request: &Value,
) -> Option<(Vec<Value>, Box<dyn Fn(&Value) -> Value + Send + Sync>)> {
    if request.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    let requested_schema = request.get("requestedSchema")?;
    if !is_droid_form(requested_schema) {
        return None;
    }
    let properties = requested_schema.get("properties")?.as_object()?;
    let mut questions: Vec<Value> = Vec::new();
    for (id, field) in properties {
        if !is_question_id(id) {
            continue;
        }
        let companion_id = format!("{id}_other");
        if !is_droid_question(field)
            || !properties
                .get(&companion_id)
                .is_some_and(is_droid_companion)
        {
            return None;
        }
        let one_of = field.get("oneOf")?.as_array()?;
        let mut options: Vec<Value> = Vec::new();
        let mut has_other = false;
        for option in one_of {
            let const_value = option.get("const")?.as_str()?;
            let title = option.get("title")?.as_str()?;
            if const_value == "other" {
                has_other = true;
                continue;
            }
            options.push(json!({
                "label": title,
                "description": title,
                "value": const_value,
            }));
        }
        if options.is_empty() || !has_other {
            return None;
        }
        questions.push(json!({
            "id": id,
            "header": field.get("title")?.as_str()?,
            "question": field.get("description")?.as_str()?,
            "options": options,
        }));
    }
    let required = requested_schema.get("required")?.as_array()?;
    let required_ids: HashSet<&str> = required.iter().filter_map(Value::as_str).collect();
    let incomplete = questions.is_empty()
        || properties.len() != questions.len() * 2
        || required_ids.len() != questions.len()
        || questions.iter().any(|question| {
            question
                .get("id")
                .and_then(Value::as_str)
                .is_none_or(|id| !required_ids.contains(id))
        });
    if incomplete {
        return None;
    }
    let questions_for_respond = questions.clone();
    let responder: Box<dyn Fn(&Value) -> Value + Send + Sync> =
        Box::new(move |answers| respond(&questions_for_respond, answers));
    Some((questions, responder))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;

    fn option(const_value: &str, title: &str) -> Value {
        json!({ "const": const_value, "title": title })
    }

    fn question_field() -> Value {
        json!({
            "type": "string",
            "title": "Which target?",
            "description": "Pick the deployment target.",
            "oneOf": [
                option("option_1", "Staging"),
                option("option_2", "Production"),
                option("other", "Other"),
            ],
        })
    }

    fn valid_request() -> Value {
        json!({
            "mode": "form",
            "requestedSchema": {
                "properties": {
                    "question_1": question_field(),
                    "question_1_other": { "type": "string" },
                },
                "required": ["question_1"],
            },
        })
    }

    #[test]
    fn accepts_droid_forms_only_when_properties_is_a_record_and_required_is_a_string_array() {
        assert!(is_droid_form(&json!({ "properties": {}, "required": [] })));
        assert!(is_droid_form(&json!({
            "properties": { "question_1": { "type": "string" } },
            "required": ["question_1"],
            "extra": true,
        })));
        assert!(!is_droid_form(&json!({ "properties": [], "required": [] })));
        assert!(!is_droid_form(
            &json!({ "properties": {}, "required": [1] })
        ));
        assert!(!is_droid_form(&json!({ "properties": {} })));
        assert!(!is_droid_form(&json!(null)));
    }

    #[test]
    fn accepts_droid_questions_with_trimmed_non_empty_title_description_and_valid_choices() {
        assert!(is_droid_question(&question_field()));
        assert!(is_droid_question(&json!({
            "type": "string",
            "title": "  Title  ",
            "description": "  Description  ",
            "oneOf": [
                option("option_0", "Zero"),
                option("option_123", "Many"),
                option("other", "Other"),
            ],
            "extra": true,
        })));
        assert!(!is_droid_question(&json!({
            "type": "number",
            "title": "Title",
            "description": "Description",
            "oneOf": [option("other", "Other")],
        })));
        assert!(!is_droid_question(&json!({
            "type": "string",
            "title": "   ",
            "description": "Description",
            "oneOf": [option("other", "Other")],
        })));
        assert!(!is_droid_question(&json!({
            "type": "string",
            "title": "Title",
            "description": "\t\n",
            "oneOf": [option("other", "Other")],
        })));
        assert!(!is_droid_question(&json!({
            "type": "string",
            "title": "Title",
            "description": "Description",
            "oneOf": [option("choice_1", "Choice")],
        })));
        assert!(!is_droid_question(&json!({
            "type": "string",
            "title": "Title",
            "description": "Description",
            "oneOf": [option("option_", "Empty number")],
        })));
        assert!(!is_droid_question(&json!({
            "type": "string",
            "title": "Title",
            "description": "Description",
            "oneOf": [{ "const": "other", "title": "  " }],
        })));
        assert!(!is_droid_question(&json!({
            "type": "string",
            "title": "Title",
            "description": "Description",
            "oneOf": "other",
        })));
    }

    #[test]
    fn accepts_a_droid_companion_only_for_string_typed_fields() {
        assert!(is_droid_companion(&json!({ "type": "string" })));
        assert!(is_droid_companion(
            &json!({ "type": "string", "title": "Other" })
        ));
        assert!(!is_droid_companion(&json!({ "type": "number" })));
        assert!(!is_droid_companion(&json!({})));
        assert!(!is_droid_companion(&json!([])));
    }

    #[test]
    fn ignores_non_form_requests_and_invalid_requested_schemas() {
        assert!(extract_droid_elicitation_form(&json!({ "mode": "url" })).is_none());
        assert!(
            extract_droid_elicitation_form(&json!({
                "mode": "form",
                "requestedSchema": { "properties": [], "required": [] },
            }))
            .is_none()
        );
        assert!(extract_droid_elicitation_form(&json!({ "mode": "form" })).is_none());
    }

    #[test]
    fn refuses_forms_with_unpaired_question_ids_or_invalid_companions() {
        let mut ignored_id = valid_request();
        ignored_id["requestedSchema"]["properties"] = json!({
            "question_0": question_field(),
            "question_0_other": { "type": "string" },
            "question_1": question_field(),
            "question_1_other": { "type": "string" },
        });
        assert!(extract_droid_elicitation_form(&ignored_id).is_none());

        let mut missing_companion = valid_request();
        missing_companion["requestedSchema"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("question_1_other");
        assert!(extract_droid_elicitation_form(&missing_companion).is_none());

        let mut wrong_companion = valid_request();
        wrong_companion["requestedSchema"]["properties"]["question_1_other"] =
            json!({ "type": "number" });
        assert!(extract_droid_elicitation_form(&wrong_companion).is_none());

        let mut missing_question = valid_request();
        missing_question["requestedSchema"]["properties"]["question_1"] =
            json!({ "type": "string" });
        assert!(extract_droid_elicitation_form(&missing_question).is_none());
    }

    #[test]
    fn refuses_questions_without_choices_or_without_the_other_choice() {
        let mut no_other_option = valid_request();
        no_other_option["requestedSchema"]["properties"]["question_1"]["oneOf"] =
            json!([option("option_1", "Only"), option("option_2", "Also")]);
        assert!(extract_droid_elicitation_form(&no_other_option).is_none());

        let mut only_other = valid_request();
        only_other["requestedSchema"]["properties"]["question_1"]["oneOf"] =
            json!([option("other", "Other")]);
        assert!(extract_droid_elicitation_form(&only_other).is_none());
    }

    #[test]
    fn requires_one_required_id_per_question_and_two_properties_per_question() {
        let mut missing_required = valid_request();
        missing_required["requestedSchema"]["required"] = json!([]);
        assert!(extract_droid_elicitation_form(&missing_required).is_none());

        let mut wrong_required = valid_request();
        wrong_required["requestedSchema"]["required"] = json!(["question_2"]);
        assert!(extract_droid_elicitation_form(&wrong_required).is_none());

        let mut extra_property = valid_request();
        extra_property["requestedSchema"]["properties"]["question_1_extra"] =
            json!({ "type": "string" });
        assert!(extract_droid_elicitation_form(&extra_property).is_none());

        let mut no_questions = valid_request();
        no_questions["requestedSchema"]["properties"] = json!({});
        no_questions["requestedSchema"]["required"] = json!([]);
        assert!(extract_droid_elicitation_form(&no_questions).is_none());

        let mut duplicate_required = valid_request();
        duplicate_required["requestedSchema"]["required"] = json!(["question_1", "question_1"]);
        assert!(extract_droid_elicitation_form(&duplicate_required).is_some());
    }

    #[test]
    fn exposes_questions_without_the_other_choice_and_echoes_valid_answers() {
        let (questions, respond) = extract_droid_elicitation_form(&valid_request()).expect("form");
        assert_eq!(
            questions,
            vec![json!({
                "id": "question_1",
                "header": "Which target?",
                "question": "Pick the deployment target.",
                "options": [
                    { "label": "Staging", "description": "Staging", "value": "option_1" },
                    { "label": "Production", "description": "Production", "value": "option_2" },
                ],
            })]
        );
        assert_eq!(
            respond(&json!({ "question_1": "option_1" })),
            json!({ "action": "accept", "content": { "question_1": "option_1" } })
        );
        assert_eq!(
            respond(&json!({ "question_1": "option_2" })),
            json!({ "action": "accept", "content": { "question_1": "option_2" } })
        );
    }

    #[test]
    fn turns_unknown_or_blank_answers_into_other_and_cancels_invalid_ones() {
        let (_questions, respond) = extract_droid_elicitation_form(&valid_request()).expect("form");
        assert_eq!(
            respond(&json!({ "question_1": "  custom answer  " })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "other",
                    "question_1_other": "  custom answer  ",
                },
            })
        );
        assert_eq!(
            respond(&json!({ "question_1": "   " })),
            json!({ "action": "cancel" })
        );
        assert_eq!(
            respond(&json!({ "question_1": 1 })),
            json!({ "action": "cancel" })
        );
        assert_eq!(respond(&json!({})), json!({ "action": "cancel" }));
        assert_eq!(respond(&json!([])), json!({ "action": "cancel" }));
    }

    #[test]
    fn restores_the_choice_label_when_intake_appends_a_server_attachment_reference() {
        let (_questions, respond) = extract_droid_elicitation_form(&valid_request()).expect("form");
        assert_eq!(
            respond(&json!({
                "question_1": "option_1\n\nAttached image \"shot.png\": \"/tmp/shot.png\"",
            })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "other",
                    "question_1_other": "Staging\n\nAttached image \"shot.png\": \"/tmp/shot.png\"",
                },
            })
        );
        assert_eq!(
            respond(&json!({
                "question_1": "option_2\n\nAttached file \"a\\\"b.txt\": \"/tmp/a\"",
            })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "other",
                    "question_1_other": "Production\n\nAttached file \"a\\\"b.txt\": \"/tmp/a\"",
                },
            })
        );
        assert_eq!(
            respond(&json!({
                "question_1": "option_1\n\nLooks attached but is not",
            })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "other",
                    "question_1_other": "option_1\n\nLooks attached but is not",
                },
            })
        );
        assert_eq!(
            respond(&json!({
                "question_1": "option_1\n\nAttached video \"clip.mp4\": \"/tmp/clip\"",
            })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "other",
                    "question_1_other": "option_1\n\nAttached video \"clip.mp4\": \"/tmp/clip\"",
                },
            })
        );
    }

    #[test]
    fn keeps_property_order_for_multiple_questions() {
        let request = json!({
            "mode": "form",
            "requestedSchema": {
                "properties": {
                    "question_1": {
                        "type": "string",
                        "title": "First",
                        "description": "First question",
                        "oneOf": [
                            option("option_1", "One"),
                            option("other", "Other"),
                        ],
                    },
                    "question_1_other": { "type": "string" },
                    "question_10": {
                        "type": "string",
                        "title": "Tenth",
                        "description": "Tenth question",
                        "oneOf": [
                            option("option_9", "Nine"),
                            option("other", "Other"),
                        ],
                    },
                    "question_10_other": { "type": "string" },
                },
                "required": ["question_1", "question_10"],
            },
        });
        let (questions, respond) = extract_droid_elicitation_form(&request).expect("form");
        let ids: Vec<&str> = questions
            .iter()
            .filter_map(|question| question["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["question_1", "question_10"]);
        assert_eq!(
            respond(&json!({
                "question_1": "option_1",
                "question_10": "option_9",
            })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "option_1",
                    "question_10": "option_9",
                },
            })
        );
        assert_eq!(
            respond(&json!({
                "question_1": "option_1",
                "question_10": "custom",
            })),
            json!({
                "action": "accept",
                "content": {
                    "question_1": "option_1",
                    "question_10": "other",
                    "question_10_other": "custom",
                },
            })
        );
    }
}
