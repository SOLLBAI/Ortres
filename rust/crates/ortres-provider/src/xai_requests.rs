use serde::Serialize;
use serde_json::{Map, Value};

pub const XAI_EMPTY_PLAN_MARKDOWN: &str =
    "# No plan written yet\n\n(The agent exited plan mode without writing a plan.)";

const DEFAULT_CAPTURED_FEEDBACK: &str = "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiAskUserQuestionOption {
    pub label: String,
    pub description: Option<String>,
    pub preview: Option<String>,
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiAskUserQuestion {
    pub id: Option<String>,
    pub question: String,
    pub options: Vec<XAiAskUserQuestionOption>,
    /// `None` for a missing or `null` multiSelect.
    pub multi_select: Option<bool>,
}

/// The unwrapped `XAiAskUserQuestionParams`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiAskUserQuestionRequest {
    pub session_id: String,
    pub tool_call_id: String,
    pub questions: Vec<XAiAskUserQuestion>,
    /// "default" or "plan".
    pub mode: String,
}

/// The unwrapped `XAiExitPlanModeParams`. `plan_content` is `None` for missing or `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XAiExitPlanModeRequest {
    pub session_id: String,
    pub tool_call_id: String,
    pub plan_content: Option<String>,
}

/// `UserInputQuestionOption` (only the fields Grok fills).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserInputQuestionOption {
    pub label: String,
    pub description: String,
}

/// `UserInputQuestion` (only the fields Grok fills), in contract key order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInputQuestion {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<UserInputQuestionOption>,
    pub multi_select: bool,
}

/// `GrokPlanPathHost`: `windows` is `platform === "win32"`; `home`, `userprofile`,
/// `grok_home` are the `HOME`, `USERPROFILE`, `GROK_HOME` environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GrokPlanPathHost {
    pub windows: bool,
    pub home_directory: String,
    pub home: Option<String>,
    pub userprofile: Option<String>,
    pub grok_home: Option<String>,
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// `trimmed(v)`: the trim when non-empty, else none.
fn trimmed(value: &str) -> Option<&str> {
    let text = js_trim(value);
    (!text.is_empty()).then_some(text)
}

fn optional_string(obj: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match obj.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

fn optional_nullable_bool(obj: &Map<String, Value>, key: &str) -> Option<Option<bool>> {
    match obj.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Bool(value)) => Some(Some(*value)),
        Some(_) => None,
    }
}

fn parse_ask_params(value: &Value) -> Option<XAiAskUserQuestionRequest> {
    let obj = value.as_object()?;
    let session_id = obj.get("sessionId")?.as_str()?.to_owned();
    let tool_call_id = obj.get("toolCallId")?.as_str()?.to_owned();
    let mode = obj.get("mode")?.as_str()?.to_owned();
    if mode != "default" && mode != "plan" {
        return None;
    }
    let question_values = obj.get("questions")?.as_array()?;
    let mut questions = Vec::with_capacity(question_values.len());
    for question_value in question_values {
        let question_obj = question_value.as_object()?;
        let id = optional_string(question_obj, "id")?;
        let question = question_obj.get("question")?.as_str()?.to_owned();
        let option_values = question_obj.get("options")?.as_array()?;
        let mut options = Vec::with_capacity(option_values.len());
        for option_value in option_values {
            let option_obj = option_value.as_object()?;
            let label = option_obj.get("label")?.as_str()?.to_owned();
            options.push(XAiAskUserQuestionOption {
                label,
                description: optional_string(option_obj, "description")?,
                preview: optional_string(option_obj, "preview")?,
                id: optional_string(option_obj, "id")?,
            });
        }
        let multi_select = optional_nullable_bool(question_obj, "multiSelect")?;
        questions.push(XAiAskUserQuestion {
            id,
            question,
            options,
            multi_select,
        });
    }
    Some(XAiAskUserQuestionRequest {
        session_id,
        tool_call_id,
        questions,
        mode,
    })
}

fn parse_exit_plan_params(value: &Value) -> Option<XAiExitPlanModeRequest> {
    let obj = value.as_object()?;
    let session_id = obj.get("sessionId")?.as_str()?.to_owned();
    let tool_call_id = obj.get("toolCallId")?.as_str()?.to_owned();
    let plan_content = match obj.get("planContent") {
        None | Some(Value::Null) => None,
        Some(Value::String(content)) => Some(content.clone()),
        Some(_) => return None,
    };
    Some(XAiExitPlanModeRequest {
        session_id,
        tool_call_id,
        plan_content,
    })
}

/// Decodes either the bare params or `{"method": ..., "params": ...}`. `None` when neither decodes.
pub fn decode_xai_ask_user_question_request(value: &Value) -> Option<XAiAskUserQuestionRequest> {
    if let Some(request) = parse_ask_params(value) {
        return Some(request);
    }
    let obj = value.as_object()?;
    let method = obj.get("method")?.as_str()?;
    if method != "x.ai/ask_user_question" && method != "_x.ai/ask_user_question" {
        return None;
    }
    parse_ask_params(obj.get("params")?)
}

pub fn decode_xai_exit_plan_mode_request(value: &Value) -> Option<XAiExitPlanModeRequest> {
    if let Some(request) = parse_exit_plan_params(value) {
        return Some(request);
    }
    let obj = value.as_object()?;
    let method = obj.get("method")?.as_str()?;
    if method != "x.ai/exit_plan_mode" && method != "_x.ai/exit_plan_mode" {
        return None;
    }
    parse_exit_plan_params(obj.get("params")?)
}

pub fn extract_xai_ask_user_questions(
    request: &XAiAskUserQuestionRequest,
) -> Vec<UserInputQuestion> {
    request
        .questions
        .iter()
        .map(|question| UserInputQuestion {
            id: question
                .id
                .clone()
                .unwrap_or_else(|| question.question.clone()),
            header: "Question".to_owned(),
            question: question.question.clone(),
            options: if question.options.is_empty() {
                vec![UserInputQuestionOption {
                    label: "OK".to_owned(),
                    description: "Continue".to_owned(),
                }]
            } else {
                question
                    .options
                    .iter()
                    .map(|option| UserInputQuestionOption {
                        label: option.label.clone(),
                        description: option
                            .description
                            .clone()
                            .unwrap_or_else(|| option.label.clone()),
                    })
                    .collect()
            },
            multi_select: question.multi_select == Some(true),
        })
        .collect()
}

fn answer_values(answer: Option<&Value>) -> Vec<String> {
    match answer {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str())
            .filter_map(trimmed)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => trimmed(text).map(str::to_owned).into_iter().collect(),
        _ => Vec::new(),
    }
}

struct NormalizedAnswer {
    question_text: String,
    selected_labels: Vec<String>,
    preview: Option<String>,
    notes: Vec<String>,
}

fn normalize_answer_for_xai(
    question: &XAiAskUserQuestion,
    answer: Option<&Value>,
) -> Option<NormalizedAnswer> {
    let values = answer_values(answer);
    if values.is_empty() {
        return (question.multi_select == Some(true) && matches!(answer, Some(Value::Array(_))))
            .then(|| NormalizedAnswer {
                question_text: question.question.clone(),
                selected_labels: Vec::new(),
                preview: None,
                notes: Vec::new(),
            });
    }

    let mut selected_labels = Vec::new();
    let mut notes = Vec::new();
    let mut preview: Option<String> = None;
    for value in &values {
        let option = question
            .options
            .iter()
            .find(|option| &option.label == value);
        match option {
            Some(option) => {
                selected_labels.push(option.label.clone());
                if preview.is_none() && question.multi_select != Some(true) {
                    preview = option
                        .preview
                        .as_deref()
                        .and_then(trimmed)
                        .map(str::to_owned);
                }
            }
            None => notes.push(value.clone()),
        }
    }
    if selected_labels.is_empty() {
        selected_labels.push("Other".to_owned());
    }
    Some(NormalizedAnswer {
        question_text: question.question.clone(),
        selected_labels,
        preview,
        notes,
    })
}

fn find_question_answer<'a>(
    answers: &'a Map<String, Value>,
    question: &XAiAskUserQuestion,
) -> Option<&'a Value> {
    let key = question.id.as_deref().unwrap_or(&question.question);
    match answers.get(key) {
        Some(value) if !value.is_null() => Some(value),
        _ => answers.get(&question.question),
    }
}

/// `{"outcome":"accepted","answers":{..}[,"annotations":{..}]}`.
pub fn make_xai_ask_user_question_response(
    request: &XAiAskUserQuestionRequest,
    answers: &Map<String, Value>,
) -> Value {
    let mut accepted_answers = Map::new();
    let mut annotations = Map::new();
    for question in &request.questions {
        let answer = find_question_answer(answers, question);
        let Some(normalized) = normalize_answer_for_xai(question, answer) else {
            continue;
        };
        accepted_answers.insert(
            normalized.question_text.clone(),
            Value::Array(
                normalized
                    .selected_labels
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
        if normalized.preview.is_some() || !normalized.notes.is_empty() {
            let mut annotation = Map::new();
            if let Some(preview) = normalized.preview {
                annotation.insert("preview".to_owned(), Value::String(preview));
            }
            if !normalized.notes.is_empty() {
                annotation.insert(
                    "notes".to_owned(),
                    Value::String(normalized.notes.join("\n")),
                );
            }
            annotations.insert(normalized.question_text, Value::Object(annotation));
        }
    }

    let mut response = Map::new();
    response.insert("outcome".to_owned(), Value::String("accepted".to_owned()));
    response.insert("answers".to_owned(), Value::Object(accepted_answers));
    if !annotations.is_empty() {
        response.insert("annotations".to_owned(), Value::Object(annotations));
    }
    Value::Object(response)
}

/// `{"outcome":"cancelled"}`.
pub fn make_xai_ask_user_question_cancelled_response() -> Value {
    let mut response = Map::new();
    response.insert("outcome".to_owned(), Value::String("cancelled".to_owned()));
    Value::Object(response)
}

pub fn extract_xai_exit_plan_markdown(
    request: &XAiExitPlanModeRequest,
    fallback: Option<&str>,
) -> String {
    if let Some(content) = request.plan_content.as_deref().and_then(trimmed) {
        return content.to_owned();
    }
    if let Some(fallback) = fallback.and_then(trimmed) {
        return fallback.to_owned();
    }
    XAI_EMPTY_PLAN_MARKDOWN.to_owned()
}

/// `{"outcome":"abandoned","feedback":..}`.
pub fn make_xai_exit_plan_mode_captured_response(feedback: Option<&str>) -> Value {
    let mut response = Map::new();
    response.insert("outcome".to_owned(), Value::String("abandoned".to_owned()));
    response.insert(
        "feedback".to_owned(),
        Value::String(feedback.unwrap_or(DEFAULT_CAPTURED_FEEDBACK).to_owned()),
    );
    Value::Object(response)
}

fn normalize_fs_path(value: &str) -> String {
    js_trim(value)
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_owned()
}

fn path_has_traversal_segment(normalized: &str) -> bool {
    normalized.split('/').any(|segment| segment == "..")
}

fn add_grok_session_prefix(prefixes: &mut Vec<String>, home_or_root: &str, nested_grok_dir: bool) {
    let root = normalize_fs_path(home_or_root);
    if root.is_empty() {
        return;
    }
    let prefix = if nested_grok_dir {
        format!("{root}/.grok/sessions/")
    } else {
        format!("{root}/sessions/")
    };
    if !prefixes.contains(&prefix) {
        prefixes.push(prefix);
    }
}

fn grok_plan_session_prefixes(host: &GrokPlanPathHost) -> Vec<String> {
    let mut prefixes = Vec::new();
    add_grok_session_prefix(&mut prefixes, &host.home_directory, true);
    add_grok_session_prefix(&mut prefixes, "~", true);
    add_grok_session_prefix(&mut prefixes, host.home.as_deref().unwrap_or(""), true);
    add_grok_session_prefix(
        &mut prefixes,
        host.userprofile.as_deref().unwrap_or(""),
        true,
    );
    add_grok_session_prefix(&mut prefixes, "/tmp/mock-home", true);
    let grok_home = host.grok_home.as_deref().unwrap_or("");
    add_grok_session_prefix(&mut prefixes, grok_home, false);
    add_grok_session_prefix(&mut prefixes, grok_home, true);
    prefixes
}

fn canonical_plan_path(haystack: &str, windows: bool) -> bool {
    let after_user_root = if let Some(rest) = haystack.strip_prefix("/home/") {
        rest
    } else if let Some(rest) = haystack.strip_prefix(if windows { "/users/" } else { "/Users/" }) {
        rest
    } else {
        let bytes = haystack.as_bytes();
        if bytes.len() > 9
            && bytes[0].is_ascii_alphabetic()
            && haystack[1..].starts_with(if windows { ":/users/" } else { ":/Users/" })
        {
            &haystack[9..]
        } else {
            return false;
        }
    };
    let Some((user, tail)) = after_user_root.split_once('/') else {
        return false;
    };
    if user.is_empty() {
        return false;
    }
    let Some(after_sessions) = tail.strip_prefix(".grok/sessions/") else {
        return false;
    };
    let parts: Vec<&str> = after_sessions.split('/').collect();
    parts.len() >= 2
        && parts.last() == Some(&"plan.md")
        && parts[..parts.len() - 1].iter().all(|part| !part.is_empty())
}

pub fn is_grok_plan_markdown_path(path: Option<&str>, host: &GrokPlanPathHost) -> bool {
    let Some(path) = path else {
        return false;
    };
    let normalized = js_trim(path).replace('\\', "/");
    let haystack = if host.windows {
        normalized.to_lowercase()
    } else {
        normalized.clone()
    };
    if normalized.is_empty()
        || !haystack.ends_with("/plan.md")
        || path_has_traversal_segment(&normalized)
    {
        return false;
    }
    for prefix in grok_plan_session_prefixes(host) {
        let needle = if host.windows {
            prefix.to_lowercase()
        } else {
            prefix
        };
        if let Some(rest) = haystack.strip_prefix(&needle)
            && rest != "plan.md"
            && rest.ends_with("plan.md")
        {
            return true;
        }
    }
    canonical_plan_path(&haystack, host.windows)
}

fn take_plan_text(
    value: Option<&str>,
    path: Option<&str>,
    host: &GrokPlanPathHost,
    saw_plan_write: &mut bool,
) -> Option<String> {
    if !is_grok_plan_markdown_path(path, host) {
        return None;
    }
    let value = value?;
    *saw_plan_write = true;
    trimmed(value).map(str::to_owned)
}

/// `data` is an ACP tool call's `data` map.
pub fn extract_grok_plan_markdown_from_tool_call_data(
    data: Option<&Map<String, Value>>,
    host: &GrokPlanPathHost,
) -> Option<String> {
    let data = data?;
    let mut saw_plan_write = false;

    if let Some(raw_input) = data.get("rawInput").and_then(Value::as_object) {
        let file_path = match raw_input.get("file_path") {
            Some(Value::String(value)) => Some(value.as_str()),
            _ => match raw_input.get("path") {
                Some(Value::String(value)) => Some(value.as_str()),
                _ => None,
            },
        };
        let content = match raw_input.get("content") {
            Some(Value::String(value)) => Some(value.as_str()),
            _ => None,
        };
        if let Some(from_raw) = take_plan_text(content, file_path, host, &mut saw_plan_write) {
            return Some(from_raw);
        }
    }

    if let Some(content) = data.get("content").and_then(Value::as_array) {
        for block in content {
            let Some(block) = block.as_object() else {
                continue;
            };
            if block.get("type").and_then(Value::as_str) != Some("diff") {
                continue;
            }
            let path = match block.get("path") {
                Some(Value::String(value)) => Some(value.as_str()),
                _ => None,
            };
            let new_text = match block.get("newText") {
                Some(Value::String(value)) => Some(value.as_str()),
                _ => None,
            };
            if let Some(from_diff) = take_plan_text(new_text, path, host, &mut saw_plan_write) {
                return Some(from_diff);
            }
        }
    }

    saw_plan_write.then(String::new)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const ASK_JSON: &str = r#"{"sessionId":"s1","toolCallId":"tc1","mode":"default","questions":[{"id":"q1","question":"Pick a color","options":[{"label":"Red","description":"warm","preview":" red preview "},{"label":"Blue"}],"multiSelect":null},{"question":"Which files?","options":[{"label":"a.ts"},{"label":"b.ts","preview":"pb"}],"multiSelect":true},{"question":"Anything else?","options":[]}]}"#;

    fn ask() -> XAiAskUserQuestionRequest {
        decode_xai_ask_user_question_request(&serde_json::from_str(ASK_JSON).unwrap()).unwrap()
    }

    fn linux_host() -> GrokPlanPathHost {
        GrokPlanPathHost {
            windows: false,
            home_directory: "/home/me".to_owned(),
            home: Some("/home/me".to_owned()),
            userprofile: None,
            grok_home: Some("/opt/grok/".to_owned()),
        }
    }

    fn answers(text: &str) -> Map<String, Value> {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn decodes_bare_and_wrapped_requests() {
        let request = ask();
        assert_eq!(request.session_id, "s1");
        assert_eq!(request.tool_call_id, "tc1");
        assert_eq!(request.mode, "default");
        assert_eq!(request.questions.len(), 3);
        assert_eq!(request.questions[0].id.as_deref(), Some("q1"));
        assert_eq!(request.questions[0].multi_select, None);
        assert_eq!(request.questions[1].multi_select, Some(true));

        let wrapped = serde_json::from_str::<Value>(
            r#"{"method":"_x.ai/ask_user_question","params":{"sessionId":"s2","toolCallId":"tc2","mode":"plan","questions":[{"question":"Q","options":[]}]}}"#,
        )
        .unwrap();
        let wrapped_request = decode_xai_ask_user_question_request(&wrapped).unwrap();
        assert_eq!(wrapped_request.session_id, "s2");
        assert_eq!(wrapped_request.tool_call_id, "tc2");
        assert_eq!(wrapped_request.mode, "plan");

        assert_eq!(
            decode_xai_ask_user_question_request(
                &json!({"sessionId": "s", "toolCallId": "t", "mode": "other", "questions": []})
            ),
            None
        );
        assert_eq!(
            decode_xai_ask_user_question_request(&json!({
                "method": "x.ai/other",
                "params": {"sessionId": "s", "toolCallId": "t", "mode": "plan", "questions": []}
            })),
            None
        );
        assert_eq!(
            decode_xai_exit_plan_mode_request(
                &json!({"sessionId": "s", "toolCallId": "t", "planContent": 3})
            ),
            None
        );
    }

    #[test]
    fn turns_questions_into_user_input_questions() {
        let questions = extract_xai_ask_user_questions(&ask());
        assert_eq!(
            serde_json::to_string(&questions).unwrap(),
            r#"[{"id":"q1","header":"Question","question":"Pick a color","options":[{"label":"Red","description":"warm"},{"label":"Blue","description":"Blue"}],"multiSelect":false},{"id":"Which files?","header":"Question","question":"Which files?","options":[{"label":"a.ts","description":"a.ts"},{"label":"b.ts","description":"b.ts"}],"multiSelect":true},{"id":"Anything else?","header":"Question","question":"Anything else?","options":[{"label":"OK","description":"Continue"}],"multiSelect":false}]"#
        );
        let wrapped = serde_json::from_str::<Value>(
            r#"{"method":"_x.ai/ask_user_question","params":{"sessionId":"s2","toolCallId":"tc2","mode":"plan","questions":[{"question":"Q","options":[]}]}}"#,
        )
        .unwrap();
        let wrapped_questions = extract_xai_ask_user_questions(
            &decode_xai_ask_user_question_request(&wrapped).unwrap(),
        );
        assert_eq!(
            serde_json::to_string(&wrapped_questions).unwrap(),
            r#"[{"id":"Q","header":"Question","question":"Q","options":[{"label":"OK","description":"Continue"}],"multiSelect":false}]"#
        );
    }

    #[test]
    fn builds_accepted_and_cancelled_responses() {
        let request = ask();
        assert_eq!(
            serde_json::to_string(&make_xai_ask_user_question_response(
                &request,
                &answers(
                    r#"{"q1":" Red ","Which files?":["a.ts"," custom ","",5,"b.ts"],"Anything else?":"  "}"#
                )
            ))
            .unwrap(),
            r#"{"outcome":"accepted","answers":{"Pick a color":["Red"],"Which files?":["a.ts","b.ts"]},"annotations":{"Pick a color":{"preview":"red preview"},"Which files?":{"notes":"custom"}}}"#
        );
        assert_eq!(
            serde_json::to_string(&make_xai_ask_user_question_response(
                &request,
                &answers(r#"{"Pick a color":"Green","Which files?":[]}"#)
            ))
            .unwrap(),
            r#"{"outcome":"accepted","answers":{"Pick a color":["Other"],"Which files?":[]},"annotations":{"Pick a color":{"notes":"Green"}}}"#
        );
        assert_eq!(
            serde_json::to_string(&make_xai_ask_user_question_response(
                &request,
                &answers(r#"{"q1":["Blue","Red"],"Which files?":"a.ts","Anything else?":"no"}"#)
            ))
            .unwrap(),
            r#"{"outcome":"accepted","answers":{"Pick a color":["Blue","Red"],"Which files?":["a.ts"],"Anything else?":["Other"]},"annotations":{"Pick a color":{"preview":"red preview"},"Anything else?":{"notes":"no"}}}"#
        );
        assert_eq!(
            serde_json::to_string(&make_xai_ask_user_question_cancelled_response()).unwrap(),
            r#"{"outcome":"cancelled"}"#
        );
    }

    #[test]
    fn extracts_exit_plan_markdown_and_captured_response() {
        let bare = decode_xai_exit_plan_mode_request(
            &json!({"sessionId": "s", "toolCallId": "t", "planContent": "  # Plan\n- a  "}),
        )
        .unwrap();
        assert_eq!(extract_xai_exit_plan_markdown(&bare, None), "# Plan\n- a");

        let wrapped = decode_xai_exit_plan_mode_request(&json!({
            "method": "x.ai/exit_plan_mode",
            "params": {"sessionId": "s", "toolCallId": "t", "planContent": "  "}
        }))
        .unwrap();
        assert_eq!(
            extract_xai_exit_plan_markdown(&wrapped, Some(" fallback plan ")),
            "fallback plan"
        );

        let null_content = decode_xai_exit_plan_mode_request(
            &json!({"sessionId": "s", "toolCallId": "t", "planContent": null}),
        )
        .unwrap();
        assert_eq!(
            extract_xai_exit_plan_markdown(&null_content, Some("  ")),
            XAI_EMPTY_PLAN_MARKDOWN
        );
        let missing_content =
            decode_xai_exit_plan_mode_request(&json!({"sessionId": "s", "toolCallId": "t"}))
                .unwrap();
        assert_eq!(
            extract_xai_exit_plan_markdown(&missing_content, None),
            XAI_EMPTY_PLAN_MARKDOWN
        );

        assert_eq!(
            make_xai_exit_plan_mode_captured_response(None),
            json!({
                "outcome": "abandoned",
                "feedback": "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn."
            })
        );
        assert_eq!(
            make_xai_exit_plan_mode_captured_response(Some("custom")),
            json!({"outcome": "abandoned", "feedback": "custom"})
        );
    }

    #[test]
    fn recognises_grok_plan_paths_on_linux() {
        let host = linux_host();
        for path in [
            "/home/me/.grok/sessions/abc/plan.md",
            "/opt/grok/sessions/x/y/plan.md",
            "/opt/grok/.grok/sessions/x/plan.md",
            "~/.grok/sessions/z/plan.md",
            "/tmp/mock-home/.grok/sessions/q/plan.md",
            "/home/other/.grok/sessions/s/plan.md",
            " /Users/bob/.grok/sessions/a/b/plan.md ",
        ] {
            assert!(is_grok_plan_markdown_path(Some(path), &host), "{path}");
        }
        for path in [
            "/home/me/.grok/sessions/plan.md",
            "/home/me/.grok/sessions/../x/plan.md",
            "/home/me/.grok/sessions/a/myplan.md",
            "/home/me/.grok/sessions/a/PLAN.md",
            "/srv/.grok/sessions/a/plan.md",
        ] {
            assert!(!is_grok_plan_markdown_path(Some(path), &host), "{path}");
        }
        assert!(!is_grok_plan_markdown_path(None, &host));
    }

    #[test]
    fn recognises_grok_plan_paths_on_windows() {
        let host = GrokPlanPathHost {
            windows: true,
            home_directory: "C:\\Users\\Me".to_owned(),
            home: None,
            userprofile: Some("C:\\Users\\Me".to_owned()),
            grok_home: None,
        };
        assert!(is_grok_plan_markdown_path(
            Some("c:\\users\\me\\.grok\\sessions\\abc\\PLAN.MD"),
            &host
        ));
        assert!(is_grok_plan_markdown_path(
            Some("D:/Users/x/.Grok/Sessions/s/Plan.md"),
            &host
        ));
        assert!(!is_grok_plan_markdown_path(
            Some("C:\\Users\\Me\\.grok\\sessions\\plan.md"),
            &host
        ));
        assert!(is_grok_plan_markdown_path(
            Some("/home/me/.grok/sessions/a/plan.md"),
            &host
        ));
    }

    #[test]
    fn extracts_plan_markdown_from_tool_call_data() {
        let host = linux_host();
        let data = |value: Value| value.as_object().cloned();
        assert_eq!(
            extract_grok_plan_markdown_from_tool_call_data(
                data(json!({"rawInput": {"file_path": "/home/me/.grok/sessions/a/plan.md", "content": "  # P  "}})).as_ref(),
                &host
            ),
            Some("# P".to_owned())
        );
        assert_eq!(
            extract_grok_plan_markdown_from_tool_call_data(
                data(json!({
                    "rawInput": {"path": "/home/me/.grok/sessions/a/plan.md", "content": "  "},
                    "content": [{"type": "diff", "path": "/home/me/.grok/sessions/a/plan.md", "newText": " diff plan "}]
                }))
                .as_ref(),
                &host
            ),
            Some("diff plan".to_owned())
        );
        assert_eq!(
            extract_grok_plan_markdown_from_tool_call_data(
                data(json!({"rawInput": {"file_path": "/x/plan.md", "content": "c"}})).as_ref(),
                &host
            ),
            None
        );
        assert_eq!(
            extract_grok_plan_markdown_from_tool_call_data(
                data(json!({"content": [{"type": "diff", "path": "/home/me/.grok/sessions/a/plan.md", "newText": ""}]})).as_ref(),
                &host
            ),
            Some(String::new())
        );
        assert_eq!(
            extract_grok_plan_markdown_from_tool_call_data(None, &host),
            None
        );
        assert_eq!(
            extract_grok_plan_markdown_from_tool_call_data(
                data(json!({"rawInput": {"file_path": 5, "path": "/home/me/.grok/sessions/a/plan.md", "content": "via path"}})).as_ref(),
                &host
            ),
            Some("via path".to_owned())
        );
    }
}
