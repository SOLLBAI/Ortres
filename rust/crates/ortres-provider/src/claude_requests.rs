use serde_json::{Map, Value};

use crate::codex_stderr::strip_vt_control_characters;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderApprovalDecision {
    Accept,
    AcceptForSession,
    AcceptAlways,
    Decline,
    Cancel,
}

/// JavaScript whitespace: U+0009–U+000D, U+0020, U+00A0, U+1680, U+2000–U+200A,
/// U+2028, U+2029, U+202F, U+205F, U+3000, U+FEFF.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// Returns JSON in contract key order: `[{"id":..,"header":..,"question":..,"options":[..],"multiSelect":..}]`.
pub fn claude_user_input_questions(input: &Value) -> Vec<Value> {
    let value = match input {
        Value::Object(map) if map.get("type").and_then(Value::as_str) == Some("record") => {
            map.get("value")
        }
        _ => Some(input),
    };
    let Some(Value::Object(value_object)) = value else {
        return Vec::new();
    };
    let Some(Value::Array(questions)) = value_object.get("questions") else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for (index, entry) in questions.iter().enumerate() {
        let Value::Object(record) = entry else {
            continue;
        };
        let question = record
            .get("question")
            .and_then(Value::as_str)
            .map_or("", js_trim);
        if question.is_empty() {
            continue;
        }
        let header = match record.get("header").and_then(Value::as_str) {
            Some(header) if !js_trim(header).is_empty() => js_trim(header).to_owned(),
            _ => format!("Question {}", index + 1),
        };
        let options = match record.get("options") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|option| {
                    let Value::Object(option) = option else {
                        return None;
                    };
                    let label = option
                        .get("label")
                        .and_then(Value::as_str)
                        .map_or("", js_trim);
                    if label.is_empty() {
                        return None;
                    }
                    let description = option
                        .get("description")
                        .and_then(Value::as_str)
                        .map_or("", js_trim);
                    let description = if description.is_empty() {
                        label
                    } else {
                        description
                    };
                    let mut out = Map::new();
                    out.insert("label".to_owned(), Value::String(label.to_owned()));
                    out.insert(
                        "description".to_owned(),
                        Value::String(description.to_owned()),
                    );
                    if let Some(preview) = option.get("preview").and_then(Value::as_str) {
                        out.insert("preview".to_owned(), Value::String(preview.to_owned()));
                    }
                    Some(Value::Object(out))
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut out = Map::new();
        out.insert("id".to_owned(), Value::String(question.to_owned()));
        out.insert("header".to_owned(), Value::String(header));
        out.insert("question".to_owned(), Value::String(question.to_owned()));
        out.insert("options".to_owned(), Value::Array(options));
        out.insert(
            "multiSelect".to_owned(),
            Value::Bool(record.get("multiSelect") == Some(&Value::Bool(true))),
        );
        result.push(Value::Object(out));
    }
    result
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "true".to_owned(),
        Value::Bool(false) => "false".to_owned(),
        Value::Number(number) => {
            let text = number.to_string();
            match text.strip_suffix(".0") {
                Some(stripped) => stripped.to_owned(),
                None => text,
            }
        }
        Value::Object(_) => "[object Object]".to_owned(),
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// `answers` is the `ProviderUserInputAnswers` object; result keeps its key order.
pub fn claude_sdk_user_input_answers(answers: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (question, answer) in answers {
        out.insert(
            question.clone(),
            Value::String(match answer {
                Value::Array(items) => items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                other => js_string(other),
            }),
        );
    }
    out
}

pub struct ClaudeApprovalCallbackOptions<'a> {
    pub decision_reason: Option<&'a str>,
    /// Only whether it is present matters.
    pub matched_ask_rule: Option<&'a Value>,
    pub suppress_always_allow_rule: Option<bool>,
}

/// `{"reason"?,"fullAccessOverride"?,"options"?}`, keys left out when absent.
pub fn claude_approval_presentation(
    permission_mode: &str,
    prompt: &str,
    callback_options: &ClaudeApprovalCallbackOptions<'_>,
) -> Map<String, Value> {
    let stripped = strip_vt_control_characters(callback_options.decision_reason.unwrap_or(""));
    let reason = js_trim(&stripped);
    let mut out = Map::new();
    if !reason.is_empty() && reason != prompt {
        out.insert("reason".to_owned(), Value::String(reason.to_owned()));
    }
    if permission_mode == "bypassPermissions" {
        let override_kind = if callback_options.matched_ask_rule.is_none() {
            "provider_check"
        } else {
            "ask_rule"
        };
        out.insert(
            "fullAccessOverride".to_owned(),
            Value::String(override_kind.to_owned()),
        );
    }
    if callback_options.suppress_always_allow_rule == Some(true) {
        let mut decline = Map::new();
        decline.insert("decision".to_owned(), Value::String("decline".to_owned()));
        decline.insert("label".to_owned(), Value::String("Decline".to_owned()));
        let mut accept = Map::new();
        accept.insert("decision".to_owned(), Value::String("accept".to_owned()));
        accept.insert("label".to_owned(), Value::String("Approve".to_owned()));
        out.insert(
            "options".to_owned(),
            Value::Array(vec![Value::Object(decline), Value::Object(accept)]),
        );
    }
    out
}

pub struct PermissionResultInput<'a> {
    pub tool_name: &'a str,
    pub decision: ProviderApprovalDecision,
    pub tool_input: &'a Map<String, Value>,
    pub tool_use_id: &'a str,
    /// The SDK's `suggestions` array (each a `PermissionUpdate` object), if any.
    pub suggestions: Option<&'a [Value]>,
    pub feedback: Option<&'a str>,
    pub managed_ceiling: Option<bool>,
}

pub fn permission_result_from_decision(input: &PermissionResultInput<'_>) -> Value {
    match input.decision {
        ProviderApprovalDecision::Accept | ProviderApprovalDecision::AcceptForSession => {
            let mut out = Map::new();
            out.insert("behavior".to_owned(), Value::String("allow".to_owned()));
            out.insert(
                "updatedInput".to_owned(),
                Value::Object(input.tool_input.clone()),
            );
            out.insert(
                "toolUseID".to_owned(),
                Value::String(input.tool_use_id.to_owned()),
            );
            out.insert(
                "decisionClassification".to_owned(),
                Value::String(
                    if input.decision == ProviderApprovalDecision::AcceptForSession {
                        "user_permanent"
                    } else {
                        "user_temporary"
                    }
                    .to_owned(),
                ),
            );
            if input.decision == ProviderApprovalDecision::AcceptForSession {
                let filtered_suggestions: Option<Vec<Value>> = if input.managed_ceiling
                    == Some(true)
                {
                    input.suggestions.map(|items| {
                        items
                            .iter()
                            .filter(|suggestion| {
                                suggestion.get("type").and_then(Value::as_str) != Some("setMode")
                            })
                            .cloned()
                            .collect()
                    })
                } else {
                    None
                };
                let effective_suggestions = if input.managed_ceiling == Some(true) {
                    filtered_suggestions.as_deref()
                } else {
                    input.suggestions
                };
                out.insert(
                    "updatedPermissions".to_owned(),
                    Value::Array(to_session_permission_updates(
                        input.tool_name,
                        effective_suggestions,
                    )),
                );
            }
            Value::Object(out)
        }
        ProviderApprovalDecision::AcceptAlways
        | ProviderApprovalDecision::Decline
        | ProviderApprovalDecision::Cancel => {
            let feedback = input.feedback.map(js_trim).filter(|text| !text.is_empty());
            let message = match feedback {
                Some(feedback) => format!("The user declined this tool call and said:\n{feedback}"),
                None if input.decision == ProviderApprovalDecision::Cancel => {
                    "User cancelled tool execution.".to_owned()
                }
                None => "User declined tool execution.".to_owned(),
            };
            let mut out = Map::new();
            out.insert("behavior".to_owned(), Value::String("deny".to_owned()));
            out.insert("message".to_owned(), Value::String(message));
            out.insert(
                "toolUseID".to_owned(),
                Value::String(input.tool_use_id.to_owned()),
            );
            out.insert(
                "decisionClassification".to_owned(),
                Value::String("user_reject".to_owned()),
            );
            if input.decision == ProviderApprovalDecision::Cancel {
                out.insert("interrupt".to_owned(), Value::Bool(true));
            }
            Value::Object(out)
        }
    }
}

pub fn to_session_permission_updates(tool_name: &str, suggestions: Option<&[Value]>) -> Vec<Value> {
    let mut updates = Vec::new();
    for suggestion in suggestions.unwrap_or(&[]) {
        match suggestion {
            Value::Object(object) => {
                let mut cloned = object.clone();
                cloned.insert(
                    "destination".to_owned(),
                    Value::String("session".to_owned()),
                );
                updates.push(Value::Object(cloned));
            }
            other => updates.push(other.clone()),
        }
    }
    if !updates.is_empty() {
        return updates;
    }
    vec![serde_json::json!({
        "type": "addRules",
        "rules": [{"toolName": tool_name}],
        "behavior": "allow",
        "destination": "session",
    })]
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn rendered(value: &Value) -> String {
        serde_json::to_string(value).expect("serializes")
    }

    #[test]
    fn maps_questions() {
        let input = json!({
            "questions": [
                {
                    "question": " Which DB? ",
                    "header": " Storage ",
                    "options": [
                        {"label": " Postgres ", "description": " Relational "},
                        {"label": "SQLite"},
                        {"label": "  "},
                        "x",
                        {"label": "Mongo", "description": "  ", "preview": "db.use()"}
                    ],
                    "multiSelect": true
                },
                {"question": "   "},
                {"question": "Proceed?", "header": "", "options": "none", "multiSelect": "yes"},
                null
            ]
        });
        assert_eq!(
            rendered(&Value::Array(claude_user_input_questions(&input))),
            rendered(&json!([
                {
                    "id": "Which DB?",
                    "header": "Storage",
                    "question": "Which DB?",
                    "options": [
                        {"label": "Postgres", "description": "Relational"},
                        {"label": "SQLite", "description": "SQLite"},
                        {"label": "Mongo", "description": "Mongo", "preview": "db.use()"}
                    ],
                    "multiSelect": true
                },
                {
                    "id": "Proceed?",
                    "header": "Question 3",
                    "question": "Proceed?",
                    "options": [],
                    "multiSelect": false
                }
            ]))
        );
        assert_eq!(
            rendered(&Value::Array(claude_user_input_questions(&json!({
                "type": "record",
                "value": {"questions": [{"question": "A?"}]}
            })))),
            rendered(&json!([{
                "id": "A?",
                "header": "Question 1",
                "question": "A?",
                "options": [],
                "multiSelect": false
            }]))
        );
        assert_eq!(
            claude_user_input_questions(&json!({"questions": "x"})),
            Vec::<Value>::new()
        );
        assert_eq!(
            claude_user_input_questions(&Value::Null),
            Vec::<Value>::new()
        );
    }

    #[test]
    fn maps_sdk_answers() {
        let answers = json!({
            "Which DB?": ["Postgres", 5, "SQLite"],
            "Proceed?": "Yes",
            "n": 3,
            "b": false,
            "z": null,
            "o": {"a": 1}
        });
        let map = answers.as_object().expect("object");
        assert_eq!(
            rendered(&Value::Object(claude_sdk_user_input_answers(map))),
            rendered(&json!({
                "Which DB?": "Postgres, SQLite",
                "Proceed?": "Yes",
                "n": "3",
                "b": "false",
                "z": "",
                "o": "[object Object]"
            }))
        );
    }

    #[test]
    fn presents_approvals() {
        fn presentation(
            mode: &str,
            prompt: &str,
            decision_reason: Option<&str>,
            matched_ask_rule: Option<&Value>,
            suppress_always_allow_rule: Option<bool>,
        ) -> String {
            rendered(&Value::Object(claude_approval_presentation(
                mode,
                prompt,
                &ClaudeApprovalCallbackOptions {
                    decision_reason,
                    matched_ask_rule,
                    suppress_always_allow_rule,
                },
            )))
        }

        assert_eq!(
            presentation(
                "default",
                "Bash: ls",
                Some("\u{1b}[1mNeeds approval\u{1b}[0m  "),
                None,
                None
            ),
            rendered(&json!({"reason": "Needs approval"}))
        );
        assert_eq!(
            presentation("default", "Bash: ls", Some(" Bash: ls "), None, None),
            "{}"
        );
        assert_eq!(
            presentation("bypassPermissions", "p", None, None, None),
            rendered(&json!({"fullAccessOverride": "provider_check"}))
        );
        let ask_rule = json!({"toolName": "Bash"});
        assert_eq!(
            presentation("bypassPermissions", "p", None, Some(&ask_rule), Some(true)),
            rendered(&json!({
                "fullAccessOverride": "ask_rule",
                "options": [
                    {"decision": "decline", "label": "Decline"},
                    {"decision": "accept", "label": "Approve"}
                ]
            }))
        );
        assert_eq!(
            presentation("acceptEdits", "p", Some(""), None, Some(false)),
            "{}"
        );
    }

    #[test]
    fn builds_permission_results_and_updates() {
        let suggestions = vec![
            json!({
                "type": "addRules",
                "rules": [{"toolName": "Bash", "ruleContent": "ls"}],
                "behavior": "allow",
                "destination": "localSettings"
            }),
            json!({
                "type": "setMode",
                "mode": "acceptEdits",
                "destination": "userSettings"
            }),
        ];
        let command_input = json!({"command": "ls"});
        let command_map = command_input.as_object().expect("object");
        let empty_input = json!({});
        let empty_map = empty_input.as_object().expect("object");

        let mut input = PermissionResultInput {
            tool_name: "Bash",
            decision: ProviderApprovalDecision::Accept,
            tool_input: command_map,
            tool_use_id: "tu1",
            suggestions: None,
            feedback: None,
            managed_ceiling: None,
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&input)),
            rendered(&json!({
                "behavior": "allow",
                "updatedInput": {"command": "ls"},
                "toolUseID": "tu1",
                "decisionClassification": "user_temporary"
            }))
        );
        input.decision = ProviderApprovalDecision::AcceptForSession;
        input.suggestions = Some(suggestions.as_slice());
        assert_eq!(
            rendered(&permission_result_from_decision(&input)),
            rendered(&json!({
                "behavior": "allow",
                "updatedInput": {"command": "ls"},
                "toolUseID": "tu1",
                "decisionClassification": "user_permanent",
                "updatedPermissions": [
                    {
                        "type": "addRules",
                        "rules": [{"toolName": "Bash", "ruleContent": "ls"}],
                        "behavior": "allow",
                        "destination": "session"
                    },
                    {
                        "type": "setMode",
                        "mode": "acceptEdits",
                        "destination": "session"
                    }
                ]
            }))
        );
        input.managed_ceiling = Some(true);
        assert_eq!(
            rendered(&permission_result_from_decision(&input)),
            rendered(&json!({
                "behavior": "allow",
                "updatedInput": {"command": "ls"},
                "toolUseID": "tu1",
                "decisionClassification": "user_permanent",
                "updatedPermissions": [{
                    "type": "addRules",
                    "rules": [{"toolName": "Bash", "ruleContent": "ls"}],
                    "behavior": "allow",
                    "destination": "session"
                }]
            }))
        );

        let default_edit = json!({
            "behavior": "allow",
            "updatedInput": {},
            "toolUseID": "tu2",
            "decisionClassification": "user_permanent",
            "updatedPermissions": [{
                "type": "addRules",
                "rules": [{"toolName": "Edit"}],
                "behavior": "allow",
                "destination": "session"
            }]
        });
        let mut edit_input = PermissionResultInput {
            tool_name: "Edit",
            decision: ProviderApprovalDecision::AcceptForSession,
            tool_input: empty_map,
            tool_use_id: "tu2",
            suggestions: None,
            feedback: None,
            managed_ceiling: None,
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&edit_input)),
            rendered(&default_edit)
        );
        let plan = vec![json!({"type": "setMode", "mode": "plan", "destination": "session"})];
        edit_input.suggestions = Some(plan.as_slice());
        edit_input.managed_ceiling = Some(true);
        assert_eq!(
            rendered(&permission_result_from_decision(&edit_input)),
            rendered(&default_edit)
        );

        let directories = vec![json!({"type": "addDirectories", "directories": ["/a"]})];
        let directory_input = PermissionResultInput {
            tool_name: "Read",
            decision: ProviderApprovalDecision::AcceptForSession,
            tool_input: empty_map,
            tool_use_id: "t",
            suggestions: Some(directories.as_slice()),
            feedback: None,
            managed_ceiling: None,
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&directory_input)),
            rendered(&json!({
                "behavior": "allow",
                "updatedInput": {},
                "toolUseID": "t",
                "decisionClassification": "user_permanent",
                "updatedPermissions": [{
                    "type": "addDirectories",
                    "directories": ["/a"],
                    "destination": "session"
                }]
            }))
        );

        let deny = PermissionResultInput {
            tool_name: "Bash",
            decision: ProviderApprovalDecision::Decline,
            tool_input: command_map,
            tool_use_id: "tu3",
            suggestions: None,
            feedback: None,
            managed_ceiling: None,
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&deny)),
            rendered(&json!({
                "behavior": "deny",
                "message": "User declined tool execution.",
                "toolUseID": "tu3",
                "decisionClassification": "user_reject"
            }))
        );
        let accept_always = PermissionResultInput {
            decision: ProviderApprovalDecision::AcceptAlways,
            tool_use_id: "t",
            ..deny
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&accept_always)),
            rendered(&json!({
                "behavior": "deny",
                "message": "User declined tool execution.",
                "toolUseID": "t",
                "decisionClassification": "user_reject"
            }))
        );
        let cancel = PermissionResultInput {
            decision: ProviderApprovalDecision::Cancel,
            ..deny
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&cancel)),
            rendered(&json!({
                "behavior": "deny",
                "message": "User cancelled tool execution.",
                "toolUseID": "tu3",
                "decisionClassification": "user_reject",
                "interrupt": true
            }))
        );
        let cancel_blank = PermissionResultInput {
            feedback: Some("   "),
            ..cancel
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&cancel_blank)),
            rendered(&permission_result_from_decision(&cancel))
        );
        let decline_feedback = PermissionResultInput {
            feedback: Some("  use rg instead  "),
            ..deny
        };
        assert_eq!(
            rendered(&permission_result_from_decision(&decline_feedback)),
            rendered(&json!({
                "behavior": "deny",
                "message": "The user declined this tool call and said:\nuse rg instead",
                "toolUseID": "tu3",
                "decisionClassification": "user_reject"
            }))
        );
    }
}
