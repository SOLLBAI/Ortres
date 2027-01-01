#![allow(dead_code)]
#![allow(clippy::type_complexity)]

//! OMP elicitation form extraction, ported from
//! `packages/provider-acp-registry/src/server/ompAcp.ts`.

use serde_json::{Map, Value, json};

fn js_trim(text: &str) -> &str {
    text.trim()
}

fn is_trimmed_non_empty(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !js_trim(text).is_empty())
}

/// `isForm` — an object with a `properties` record.
pub fn is_form(value: &Value) -> bool {
    value
        .as_object()
        .and_then(|object| object.get("properties"))
        .and_then(Value::as_object)
        .is_some()
}

/// `choice` — the schema for one `const`/`title`/optional `description` option.
pub fn choice(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if !object.get("const").is_some_and(is_trimmed_non_empty)
        || !object.get("title").is_some_and(is_trimmed_non_empty)
    {
        return false;
    }
    match object.get("description") {
        None => true,
        Some(Value::String(_)) => true,
        Some(_) => false,
    }
}

/// `isQuestion`.
pub fn is_question(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    if !object.get("title").is_some_and(is_trimmed_non_empty) {
        return false;
    }
    match object.get("description") {
        None => {}
        Some(Value::String(_)) => {}
        Some(_) => return false,
    }
    if object.get("type").and_then(Value::as_str) != Some("string") {
        return false;
    }
    object
        .get("oneOf")
        .and_then(Value::as_array)
        .is_some_and(|choices| choices.iter().all(choice))
}

/// `isCompanion`.
pub fn is_companion(value: &Value) -> bool {
    value.as_object().is_some_and(|object| {
        object.get("type").and_then(Value::as_str) == Some("string")
            && object.get("title").and_then(Value::as_str) == Some("Other (type your own)")
    })
}

fn is_question_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix('q') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
}

/// `extractOmpElicitationForm` — returns `(questions, respond)`.
pub fn extract_omp_elicitation_form(
    request: &Value,
) -> Option<(
    Vec<Value>,
    Box<dyn Fn(&Map<String, Value>) -> Value + Send + Sync>,
)> {
    let request = request.as_object()?;
    if request.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    let requested_schema = request.get("requestedSchema")?;
    if !is_form(requested_schema) {
        return None;
    }
    let properties = requested_schema.get("properties")?.as_object()?;
    let mut questions: Vec<Value> = Vec::new();
    for (id, field) in properties {
        if !is_question_id(id) {
            continue;
        }
        if !is_question(field) {
            return None;
        }
        let companion_id = format!("{id}__other");
        if !properties.get(&companion_id).is_some_and(is_companion) {
            return None;
        }
        let field = field.as_object()?;
        let choices = field.get("oneOf")?.as_array()?;
        if choices.is_empty() {
            return None;
        }
        let header = field
            .get("description")
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|header| !header.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Question {}", questions.len() + 1));
        let question = field.get("title").and_then(Value::as_str)?;
        let mut options = Vec::with_capacity(choices.len());
        for option in choices {
            let option = option.as_object()?;
            let title = option.get("title").and_then(Value::as_str)?;
            let value = option.get("const").and_then(Value::as_str)?;
            let description = option
                .get("description")
                .and_then(Value::as_str)
                .map(js_trim)
                .filter(|description| !description.is_empty())
                .unwrap_or(title);
            options.push(json!({
                "label": title,
                "value": value,
                "description": description,
            }));
        }
        questions.push(json!({
            "id": id,
            "header": header,
            "question": question,
            "options": options,
        }));
    }
    if questions.is_empty() || properties.len() != questions.len() * 2 {
        return None;
    }
    let respond_questions = questions.clone();
    let respond = move |answers: &Map<String, Value>| -> Value {
        let mut content = Map::new();
        for question in &respond_questions {
            let id = match question.get("id").and_then(Value::as_str) {
                Some(id) => id,
                None => return json!({ "action": "cancel" }),
            };
            let answer = match answers.get(id) {
                Some(answer) => answer,
                None => continue,
            };
            let answer = answer.as_str();
            let answer = match answer {
                Some(answer) if !js_trim(answer).is_empty() => answer,
                _ => return json!({ "action": "cancel" }),
            };
            let matches_choice = question
                .get("options")
                .and_then(Value::as_array)
                .is_some_and(|options| {
                    options
                        .iter()
                        .any(|option| option.get("value").and_then(Value::as_str) == Some(answer))
                });
            if matches_choice {
                content.insert(id.to_string(), Value::String(answer.to_string()));
            } else {
                content.insert(format!("{id}__other"), Value::String(answer.to_string()));
            }
        }
        json!({ "action": "accept", "content": Value::Object(content) })
    };
    Some((questions, Box::new(respond)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn form_request() -> Value {
        json!({
            "mode": "form",
            "requestedSchema": {
                "properties": {
                    "q1": {
                        "title": "Which database?",
                        "description": " Choose one ",
                        "type": "string",
                        "oneOf": [
                            {"const": "postgres", "title": "PostgreSQL", "description": " Relational "},
                            {"const": "sqlite", "title": "SQLite"},
                        ],
                    },
                    "q1__other": {
                        "type": "string",
                        "title": "Other (type your own)",
                    },
                    "q2": {
                        "title": "Which region?",
                        "type": "string",
                        "oneOf": [{"const": "us", "title": "US"}],
                    },
                    "q2__other": {
                        "type": "string",
                        "title": "Other (type your own)",
                    },
                },
            },
        })
    }

    #[test]
    fn recognizes_forms_choices_questions_and_companions() {
        assert!(is_form(&form_request()["requestedSchema"]));
        assert!(!is_form(&json!({"properties": []})));
        assert!(!is_form(&json!({})));
        assert!(choice(&json!({"const": "a", "title": "A"})));
        assert!(choice(
            &json!({"const": " a ", "title": "A", "description": ""})
        ));
        assert!(!choice(&json!({"const": " ", "title": "A"})));
        assert!(!choice(
            &json!({"const": "a", "title": "A", "description": null})
        ));
        assert!(is_question(
            &form_request()["requestedSchema"]["properties"]["q1"]
        ));
        assert!(!is_question(
            &json!({"title": "Q", "type": "number", "oneOf": []})
        ));
        assert!(is_companion(&json!({
            "type": "string",
            "title": "Other (type your own)",
        })));
        assert!(!is_companion(&json!({"type": "string", "title": "Other"})));
    }

    #[test]
    fn extracts_questions_and_accepts_choice_or_other_answers() {
        let (questions, respond) = extract_omp_elicitation_form(&form_request()).expect("form");
        assert_eq!(
            questions,
            vec![
                json!({
                    "id": "q1",
                    "header": "Choose one",
                    "question": "Which database?",
                    "options": [
                        {"label": "PostgreSQL", "value": "postgres", "description": "Relational"},
                        {"label": "SQLite", "value": "sqlite", "description": "SQLite"},
                    ],
                }),
                json!({
                    "id": "q2",
                    "header": "Question 2",
                    "question": "Which region?",
                    "options": [{"label": "US", "value": "us", "description": "US"}],
                }),
            ]
        );
        let answers = Map::from_iter([
            ("q1".to_string(), json!("postgres")),
            ("q2".to_string(), json!("eu")),
        ]);
        assert_eq!(
            respond(&answers),
            json!({
                "action": "accept",
                "content": {"q1": "postgres", "q2__other": "eu"},
            })
        );
    }

    #[test]
    fn skips_a_missing_answer_and_cancels_a_blank_one() {
        let (_, respond) = extract_omp_elicitation_form(&form_request()).expect("form");
        let missing = Map::from_iter([("q1".to_string(), json!("postgres"))]);
        assert_eq!(
            respond(&missing),
            json!({
                "action": "accept",
                "content": {"q1": "postgres"},
            })
        );
        let blank = Map::from_iter([
            ("q1".to_string(), json!("   ")),
            ("q2".to_string(), json!("us")),
        ]);
        assert_eq!(respond(&blank), json!({"action": "cancel"}));
    }

    #[test]
    fn rejects_partial_or_unknown_forms() {
        assert!(
            extract_omp_elicitation_form(&json!({
                "mode": "form",
                "requestedSchema": {"properties": {}},
            }))
            .is_none()
        );
        assert!(
            extract_omp_elicitation_form(&json!({
                "mode": "url",
                "requestedSchema": form_request()["requestedSchema"],
            }))
            .is_none()
        );
        let mut with_extra = form_request();
        with_extra["requestedSchema"]["properties"]["extra"] = json!({"type": "string"});
        assert!(extract_omp_elicitation_form(&with_extra).is_none());

        let mut without_companion = form_request();
        without_companion["requestedSchema"]["properties"]
            .as_object_mut()
            .unwrap()
            .remove("q2__other");
        assert!(extract_omp_elicitation_form(&without_companion).is_none());

        let mut empty_choices = form_request();
        empty_choices["requestedSchema"]["properties"]["q2"]["oneOf"] = json!([]);
        assert!(extract_omp_elicitation_form(&empty_choices).is_none());
    }
}
