use std::collections::HashSet;

use serde_json::{Map, Value, json};

pub const QUESTION_LABEL_LIMIT: usize = 512;
pub const WARNING_TEXT_LIMIT: usize = 512;
pub const SECURITY_WARNING_META_KEY: &str = "agy.security.warning";
const TOOL_TEXT_LIMIT: usize = 8_000;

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

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `boundQuestionText`: cut to `limit - 3` units, dropping a trailing high surrogate, then `"..."`.
fn bound_question_text(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() <= limit {
        return text.to_owned();
    }
    let mut prefix: Vec<u16> = units[..limit - 3].to_vec();
    if prefix
        .last()
        .is_some_and(|unit| (0xD800..=0xDBFF).contains(unit))
    {
        prefix.pop();
    }
    prefix.extend("...".encode_utf16());
    String::from_utf16_lossy(&prefix)
}

fn option_id(option: &Value) -> &str {
    option
        .get("optionId")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn option_name(option: &Value) -> &str {
    option
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn tool_call_id(request: &Value) -> &str {
    request
        .get("toolCall")
        .and_then(|tool_call| tool_call.get("toolCallId"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn request_options(request: &Value) -> &[Value] {
    request
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// `request` is a decoded ACP `RequestPermissionRequest`:
/// `{"sessionId", "toolCall": {"toolCallId", "title"?, ...}, "options": [{"optionId", "name", "kind", "_meta"?}]}`.
pub fn is_antigravity_user_input_request(request: &Value) -> bool {
    tool_call_id(request).starts_with("interaction_")
}

/// `antigravitySecurityWarning`: the option's `_meta[SECURITY_WARNING_META_KEY]` title/message text.
fn security_warning(option: &Value) -> Option<String> {
    let meta = option.get("_meta")?.as_object()?;
    let warning = meta.get(SECURITY_WARNING_META_KEY)?.as_object()?;
    let title = match warning.get("title") {
        None => None,
        Some(Value::String(value)) => Some(value.as_str()),
        Some(_) => return None,
    };
    let message = match warning.get("message") {
        None => None,
        Some(Value::String(value)) => Some(value.as_str()),
        Some(_) => return None,
    };
    let text = message
        .map(js_trim)
        .filter(|text| !text.is_empty())
        .or_else(|| title.map(js_trim).filter(|text| !text.is_empty()))?;
    if utf16_len(text) > WARNING_TEXT_LIMIT {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.truncate(WARNING_TEXT_LIMIT - 3);
        units.extend("...".encode_utf16());
        Some(String::from_utf16_lossy(&units))
    } else {
        Some(text.to_owned())
    }
}

/// A JSON array of `ProviderApprovalOption`, keys in contract order: `decision`, `label`, `warning`.
pub fn antigravity_approval_options(request: &Value) -> Vec<Value> {
    if is_antigravity_user_input_request(request) {
        return Vec::new();
    }
    let options = request_options(request);
    let find = |kind: &str| {
        options.iter().find(|option| {
            option.get("kind").and_then(Value::as_str) == Some(kind)
                && !js_trim(option_id(option)).is_empty()
        })
    };
    let mut result = Vec::new();
    if find("allow_once").is_some() {
        result.push(json!({"decision": "accept", "label": "Allow once"}));
    }
    if let Some(always) = find("allow_always") {
        let mut option = Map::new();
        option.insert(
            "decision".to_owned(),
            Value::String("acceptForSession".to_owned()),
        );
        option.insert(
            "label".to_owned(),
            Value::String("Allow for this thread".to_owned()),
        );
        if let Some(warning) = security_warning(always) {
            option.insert("warning".to_owned(), Value::String(warning));
        }
        result.push(Value::Object(option));
    }
    if find("reject_once").is_some() {
        result.push(json!({"decision": "decline", "label": "Deny"}));
    }
    result.push(json!({"decision": "cancel", "label": "Cancel"}));
    result
}

/// `questionLabel`: the option's trimmed name (or optionId when blank), bounded to 512 units.
fn question_label(option: &Value) -> String {
    let name = js_trim(option_name(option));
    let base = if name.is_empty() {
        option_id(option).to_owned()
    } else {
        name.to_owned()
    };
    bound_question_text(&base, QUESTION_LABEL_LIMIT)
}

/// A `UserInputQuestion` JSON object, keys in this order: `id`, `header`, `question`,
/// `options` (each `label`, `description`, `value`), `allowCustomAnswer`, `multiSelect`.
pub fn extract_antigravity_user_input_question(request: &Value) -> Option<Value> {
    if !is_antigravity_user_input_request(request) {
        return None;
    }
    let options = request_options(request);
    if options.is_empty() {
        return None;
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for option in options {
        let id = option_id(option);
        if js_trim(id).is_empty() || !seen.insert(id) {
            return None;
        }
    }
    let title = request
        .get("toolCall")
        .and_then(|tool_call| tool_call.get("title"))
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("Choose an option.");
    let question = bound_question_text(title, TOOL_TEXT_LIMIT);
    let question_options: Vec<Value> = options
        .iter()
        .map(|option| {
            let label = question_label(option);
            let mut entry = Map::new();
            entry.insert(
                "label".to_owned(),
                Value::String(js_trim(&label).to_owned()),
            );
            entry.insert("description".to_owned(), Value::String(label));
            entry.insert(
                "value".to_owned(),
                Value::String(option_id(option).to_owned()),
            );
            Value::Object(entry)
        })
        .collect();
    let mut question_obj = Map::new();
    question_obj.insert(
        "id".to_owned(),
        Value::String(tool_call_id(request).to_owned()),
    );
    question_obj.insert("header".to_owned(), Value::String("Question".to_owned()));
    question_obj.insert("question".to_owned(), Value::String(question));
    question_obj.insert("options".to_owned(), Value::Array(question_options));
    question_obj.insert("allowCustomAnswer".to_owned(), Value::Bool(false));
    question_obj.insert("multiSelect".to_owned(), Value::Bool(false));
    Some(Value::Object(question_obj))
}

fn selected_response(option_id: &str) -> Value {
    json!({"outcome": {"outcome": "selected", "optionId": option_id}})
}

/// `answers` is the `ProviderUserInputAnswers` object. Returns
/// `{"outcome":{"outcome":"selected","optionId":<id>}}`.
pub fn make_antigravity_user_input_response(
    request: &Value,
    answers: &Map<String, Value>,
) -> Option<Value> {
    extract_antigravity_user_input_question(request)?;
    let answer = answers.get(tool_call_id(request))?;
    let value = match answer {
        Value::String(value) => value.clone(),
        Value::Array(items) if items.len() == 1 => items[0].as_str()?.to_owned(),
        _ => return None,
    };
    let options = request_options(request);
    if let Some(exact) = options.iter().find(|option| option_id(option) == value) {
        return Some(selected_response(option_id(exact)));
    }
    let matching: Vec<&Value> = options
        .iter()
        .filter(|option| question_label(option) == value)
        .collect();
    if matching.len() == 1 {
        Some(selected_response(option_id(matching[0])))
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn req(id: &str, options: Vec<Value>, title: Option<&str>) -> Value {
        let mut tool_call = Map::new();
        tool_call.insert("toolCallId".to_owned(), Value::String(id.to_owned()));
        if let Some(title) = title {
            tool_call.insert("title".to_owned(), Value::String(title.to_owned()));
        }
        json!({
            "sessionId": "s",
            "toolCall": Value::Object(tool_call),
            "options": options,
        })
    }

    fn o(id: &str, kind: &str, name: &str, meta: Option<Value>) -> Value {
        let mut option = Map::new();
        option.insert("optionId".to_owned(), Value::String(id.to_owned()));
        option.insert("name".to_owned(), Value::String(name.to_owned()));
        option.insert("kind".to_owned(), Value::String(kind.to_owned()));
        if let Some(meta) = meta {
            option.insert("_meta".to_owned(), meta);
        }
        Value::Object(option)
    }

    fn warning(text: Value) -> Value {
        json!({"agy.security.warning": text})
    }

    fn once() -> Value {
        json!({"decision": "accept", "label": "Allow once"})
    }

    fn session() -> Value {
        json!({"decision": "acceptForSession", "label": "Allow for this thread"})
    }

    fn deny() -> Value {
        json!({"decision": "decline", "label": "Deny"})
    }

    fn cancel() -> Value {
        json!({"decision": "cancel", "label": "Cancel"})
    }

    fn session_with_warning(warning: &str) -> Value {
        json!({
            "decision": "acceptForSession",
            "label": "Allow for this thread",
            "warning": warning,
        })
    }

    #[test]
    fn builds_approval_options() {
        assert_eq!(
            antigravity_approval_options(&req(
                "call-1",
                vec![
                    o("a1", "allow_once", "a1", None),
                    o("a2", "allow_always", "a2", None),
                    o("r1", "reject_once", "r1", None),
                    o("r2", "reject_always", "r2", None),
                ],
                None,
            )),
            vec![once(), session(), deny(), cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-2",
                vec![o(
                    "a2",
                    "allow_always",
                    "x",
                    Some(warning(
                        json!({"title": "Title", "message": "  Runs   shell  "})
                    )),
                )],
                None,
            )),
            vec![session_with_warning("Runs   shell"), cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-3",
                vec![o(
                    "a2",
                    "allow_always",
                    "x",
                    Some(warning(json!({"title": " T ", "message": "   "}))),
                )],
                None,
            )),
            vec![session_with_warning("T"), cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-4",
                vec![o(
                    "a2",
                    "allow_always",
                    "x",
                    Some(warning(json!({"title": 5, "message": "m"}))),
                )],
                None,
            )),
            vec![session(), cancel()]
        );
        let long = "m".repeat(600);
        assert_eq!(
            antigravity_approval_options(&req(
                "call-5",
                vec![o(
                    "a2",
                    "allow_always",
                    "x",
                    Some(warning(json!({"message": long}))),
                )],
                None,
            )),
            vec![
                session_with_warning(&format!("{}...", "m".repeat(509))),
                cancel()
            ]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-6",
                vec![
                    o(" ", "allow_once", " ", None),
                    o("", "reject_once", "", None),
                    o("a", "allow_once", "a", None),
                ],
                None,
            )),
            vec![once(), cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-7",
                vec![
                    o(" ", "allow_once", " ", None),
                    o("r", "reject_always", "r", None),
                ],
                None,
            )),
            vec![cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req("call-8", vec![], None)),
            vec![cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "interaction_1",
                vec![o("a1", "allow_once", "a1", None)],
                None,
            )),
            Vec::<Value>::new()
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-9",
                vec![o("a2", "allow_always", "x", Some(json!({"other": 1})),)],
                None,
            )),
            vec![session(), cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-10",
                vec![o("a2", "allow_always", "x", Some(warning(json!("str"))),)],
                None,
            )),
            vec![session(), cancel()]
        );
        assert_eq!(
            antigravity_approval_options(&req(
                "call-11",
                vec![o(
                    "a2",
                    "allow_always",
                    "x",
                    Some(warning(json!({"title": "Only title"}))),
                )],
                None,
            )),
            vec![session_with_warning("Only title"), cancel()]
        );
        let emoji_warning = format!("{}\u{fffd}...", "😀".repeat(254));
        assert_eq!(
            antigravity_approval_options(&req(
                "call-12",
                vec![o(
                    "a2",
                    "allow_always",
                    "x",
                    Some(warning(json!({"message": "😀".repeat(300)}))),
                )],
                None,
            )),
            vec![session_with_warning(&emoji_warning), cancel()]
        );
    }

    #[test]
    fn recognises_user_input_requests() {
        let is_input = |id: &str| is_antigravity_user_input_request(&req(id, vec![], None));
        assert!(is_input("interaction_"));
        assert!(!is_input("Interaction_x"));
        assert!(!is_input("xinteraction_"));
    }

    fn question(id: &str, title: &str, options: Vec<Value>) -> Value {
        let mut question = Map::new();
        question.insert("id".to_owned(), Value::String(id.to_owned()));
        question.insert("header".to_owned(), Value::String("Question".to_owned()));
        question.insert("question".to_owned(), Value::String(title.to_owned()));
        question.insert("options".to_owned(), Value::Array(options));
        question.insert("allowCustomAnswer".to_owned(), Value::Bool(false));
        question.insert("multiSelect".to_owned(), Value::Bool(false));
        Value::Object(question)
    }

    fn option(label: &str, description: &str, value: &str) -> Value {
        let mut option = Map::new();
        option.insert("label".to_owned(), Value::String(label.to_owned()));
        option.insert(
            "description".to_owned(),
            Value::String(description.to_owned()),
        );
        option.insert("value".to_owned(), Value::String(value.to_owned()));
        Value::Object(option)
    }

    #[test]
    fn extracts_user_input_questions() {
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_1",
                vec![
                    o("opt-a", "allow_once", "Alpha", None),
                    o("opt-b", "reject_once", "  ", None),
                ],
                Some("  Pick one  "),
            )),
            Some(question(
                "interaction_1",
                "Pick one",
                vec![
                    option("Alpha", "Alpha", "opt-a"),
                    option("opt-b", "opt-b", "opt-b")
                ],
            ))
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_2",
                vec![o("opt-a", "allow_once", "A", None)],
                None,
            )),
            Some(question(
                "interaction_2",
                "Choose an option.",
                vec![option("A", "A", "opt-a")],
            ))
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_3",
                vec![o("opt-a", "allow_once", "A", None)],
                Some("   "),
            )),
            Some(question(
                "interaction_3",
                "Choose an option.",
                vec![option("A", "A", "opt-a")],
            ))
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req("interaction_4", vec![], None)),
            None
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_5",
                vec![
                    o("x", "allow_once", "x", None),
                    o("x", "allow_once", "x", None),
                ],
                None,
            )),
            None
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_6",
                vec![o(" ", "allow_once", " ", None)],
                None,
            )),
            None
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "call-1",
                vec![o("x", "allow_once", "x", None)],
                Some("Q"),
            )),
            None
        );
        let long_question = format!("{}...", "q".repeat(7997));
        let long_label = format!("{}...", "L".repeat(509));
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_7",
                vec![o("x", "allow_once", &"L".repeat(600), None)],
                Some(&"q".repeat(8010)),
            )),
            Some(question(
                "interaction_7",
                &long_question,
                vec![option(&long_label, &long_label, "x")],
            ))
        );
        assert_eq!(
            extract_antigravity_user_input_question(&req(
                "interaction_8",
                vec![o(" x ", "allow_once", "", None)],
                Some("Q"),
            )),
            Some(question(
                "interaction_8",
                "Q",
                vec![option("x", " x ", " x ")],
            ))
        );
    }

    fn answers(text: &str) -> Map<String, Value> {
        serde_json::from_str(text).unwrap()
    }

    fn sel(id: &str) -> Option<Value> {
        Some(json!({"outcome": {"outcome": "selected", "optionId": id}}))
    }

    #[test]
    fn maps_answers_back_to_an_option() {
        let q1 = req(
            "interaction_1",
            vec![
                o("opt-a", "allow_once", "Alpha", None),
                o("opt-b", "reject_once", "Beta", None),
                o("opt-c", "reject_once", "Beta", None),
                o("Gamma", "allow_once", "Delta", None),
                o("opt-e", "allow_once", "Gamma", None),
            ],
            Some("Pick"),
        );
        let response =
            |q: &Value, text: &str| make_antigravity_user_input_response(q, &answers(text));
        assert_eq!(response(&q1, r#"{"interaction_1":"opt-b"}"#), sel("opt-b"));
        assert_eq!(
            response(&q1, r#"{"interaction_1":["opt-a"]}"#),
            sel("opt-a")
        );
        assert_eq!(
            response(&q1, r#"{"interaction_1":["opt-a","opt-b"]}"#),
            None
        );
        assert_eq!(response(&q1, r#"{"interaction_1":"Alpha"}"#), sel("opt-a"));
        assert_eq!(response(&q1, r#"{"interaction_1":"Beta"}"#), None);
        assert_eq!(response(&q1, r#"{"interaction_1":"Gamma"}"#), sel("Gamma"));
        assert_eq!(response(&q1, r#"{"interaction_1":"Delta"}"#), sel("Gamma"));
        assert_eq!(response(&q1, r#"{"interaction_1":5}"#), None);
        assert_eq!(response(&q1, "{}"), None);
        assert_eq!(response(&q1, r#"{"interaction_1":[]}"#), None);
        assert_eq!(response(&q1, r#"{"interaction_1":"none"}"#), None);
        assert_eq!(response(&q1, r#"{"other":"opt-a"}"#), None);

        let duplicate = req(
            "interaction_5",
            vec![
                o("x", "allow_once", "x", None),
                o("x", "allow_once", "x", None),
            ],
            None,
        );
        assert_eq!(response(&duplicate, r#"{"interaction_5":"x"}"#), None);
        let approval = req("call-1", vec![o("x", "allow_once", "x", None)], None);
        assert_eq!(response(&approval, r#"{"call-1":"x"}"#), None);
    }
}
