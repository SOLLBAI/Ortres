#![allow(dead_code)]

//! Extension statuses and dialogs of the Pi adapter: approval kinds, questions, answers and
//! the `rpiv` ask-user reconstruction.

use crate::codex_stderr::strip_vt_control_characters;
use crate::server_rpc::{pi_record_field, pi_record_string};
use serde_json::{Value, json};
use std::collections::HashSet;

/// `MAX_EXTENSION_STATUSES` (line 105).
pub const MAX_EXTENSION_STATUSES: usize = 32;

/// `MAX_EXTENSION_STATUS_KEY_LENGTH` (line 106).
pub const MAX_EXTENSION_STATUS_KEY_LENGTH: usize = 256;

/// `MAX_EXTENSION_STATUS_TEXT_LENGTH` (line 107).
pub const MAX_EXTENSION_STATUS_TEXT_LENGTH: usize = 4_096;

/// `PI_FILE_CHANGE_TOOLS` tool names that classify an approval as file-change
/// (`mcpExtensionSource.ts`); Pi's own tool names reaching `piApprovalRequestKind`.
pub const PI_FILE_CHANGE_TOOLS: &[&str] = &["edit", "write"];

/// `piApprovalRequestKind` (lines 439–445).
pub fn pi_approval_request_kind(title: &str) -> &'static str {
    let tool_name = {
        let trimmed = title
            .strip_prefix("Allow ")
            .and_then(|rest| rest.strip_suffix('?'));
        trimmed.filter(|name| !name.contains(char::is_whitespace))
    };
    match tool_name {
        Some(name) if PI_FILE_CHANGE_TOOLS.contains(&name) => "file-change",
        _ => "command",
    }
}

/// `piExtensionDisplayName` (lines 4448–4455).
pub fn pi_extension_display_name(extension_path: Option<&str>) -> String {
    let Some(path) = extension_path else {
        return "Pi extension".to_string();
    };
    let normalized = path.replace('\\', "/");
    let segments: Vec<&str> = normalized
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let file_name = segments
        .last()
        .map(|name| {
            name.rsplit_once('.')
                .filter(|(_, ext)| !ext.is_empty())
                .map(|(stem, _)| stem)
                .unwrap_or(name)
                .to_string()
        })
        .unwrap_or_default();
    // Pi loads a directory extension from its index file; the folder names it.
    let name = if file_name == "index" {
        segments
            .iter()
            .nth_back(1)
            .map(|segment| segment.to_string())
            .unwrap_or(file_name)
    } else {
        file_name
    };
    if name.is_empty() {
        "Pi extension".to_string()
    } else {
        name
    }
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| {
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
    })
}

pub fn js_string_slice(value: &str, max_units: usize) -> String {
    // String.prototype.slice counts UTF-16 code units.
    let mut units = 0usize;
    let mut out = String::new();
    for character in value.chars() {
        let width = character.len_utf16();
        if units + width > max_units {
            break;
        }
        units += width;
        out.push(character);
    }
    out
}

/// `stripVTControlCharacters` (`node:util`) then `/\p{Cc}/gu` → space, then
/// trim, then slice (lines 846–854): control chars become single spaces.
fn sanitize_extension_status_text(raw: &str) -> String {
    let sliced = js_string_slice(raw, MAX_EXTENSION_STATUS_TEXT_LENGTH * 4);
    let cleaned: String = strip_vt_control_characters(&sliced)
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    js_string_slice(js_trim(&cleaned), MAX_EXTENSION_STATUS_TEXT_LENGTH)
}

/// One extension status entry (`{key, text}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionStatus {
    pub key: String,
    pub text: String,
}

/// `updateExtensionStatus` core (lines 828–876) over the session status list.
/// Returns `Ok(true)` when the list changed (caller emits `provider_session.updated`).
pub fn update_extension_statuses(
    statuses: &mut Vec<ExtensionStatus>,
    previous_reset_keys: &HashSet<String>,
    touched: &mut HashSet<String>,
    event: &Value,
    stopped: bool,
) -> bool {
    if stopped {
        return false;
    }
    let Some(key) = pi_record_string(event, "statusKey") else {
        return false;
    };
    let raw_text = pi_record_field(event, "statusText");
    if js_trim(key).is_empty()
        || key.chars().count() > MAX_EXTENSION_STATUS_KEY_LENGTH
        || matches!(raw_text, Some(value) if !value.is_string())
    {
        return false;
    }
    let text = match raw_text.and_then(Value::as_str) {
        Some(raw) => sanitize_extension_status_text(raw),
        None => String::new(),
    };
    if previous_reset_keys.contains(key) {
        touched.insert(key.to_string());
    }
    let index = statuses.iter().position(|status| status.key == key);
    match index {
        None => {
            if text.is_empty() || statuses.len() >= MAX_EXTENSION_STATUSES {
                return false;
            }
            statuses.push(ExtensionStatus {
                key: key.to_string(),
                text,
            });
            true
        }
        Some(position) => {
            if statuses[position].text == text {
                return false;
            }
            if text.is_empty() {
                statuses.remove(position);
            } else {
                statuses[position].text = text;
            }
            true
        }
    }
}

/// `piQuestion` (lines 4463–4500).
pub fn pi_question(question_id: &str, method: &str, title: &str, event: &Value) -> Value {
    let options: Vec<Value> = if method == "select"
        && let Some(Value::Array(raw_options)) = pi_record_field(event, "options")
    {
        raw_options
            .iter()
            .filter_map(Value::as_str)
            .map(|option| {
                let label = if option.is_empty() {
                    "Empty value"
                } else {
                    option
                };
                json!({"label": label, "description": label, "value": option})
            })
            .collect()
    } else if method == "editor" {
        Vec::new()
    } else {
        vec![json!({
            "label": "Submit empty value",
            "description": "Send an empty string to the extension.",
            "value": "",
        })]
    };
    // Pi's select and editor dialogs carry only a title, so show it once, as the question.
    // Extensions may send a blank placeholder, which is not a valid question.
    let detail = [
        pi_record_string(event, "message"),
        pi_record_string(event, "placeholder"),
    ]
    .into_iter()
    .flatten()
    .find(|value| !js_trim(value).is_empty());
    let question_title = if js_trim(title).is_empty() {
        "Question".to_string()
    } else {
        title.to_string()
    };
    let mut question = json!({
        "id": question_id,
        "header": if detail.is_none() { "Question" } else { question_title.as_str() },
        "question": match detail { Some(text) => text, None => question_title.as_str() },
        "options": options,
    });
    if method == "editor"
        && let Value::Object(map) = &mut question
    {
        map.insert(
            "initialAnswer".to_string(),
            json!(pi_record_string(event, "prefill").unwrap_or("")),
        );
    }
    question
}

fn rpiv_field(input: &Value, key: &str) -> Option<String> {
    pi_record_string(input, key).map(|value| value.replace("\r\n", "\n").replace('\r', ""))
}

/// `${rpivField(input, key)}`: the extension's own template prints a missing field the same way.
fn rpiv_text(input: &Value, key: &str) -> String {
    rpiv_field(input, key).unwrap_or_else(|| "undefined".to_string())
}

fn rpiv_option_line(option: &Value, index: usize) -> String {
    format!(
        "{}. {} — {}",
        index + 1,
        rpiv_text(option, "label"),
        rpiv_text(option, "description")
    )
}

/// The extension folds option previews into the select title, the only place clients show them.
fn rpiv_preview_block(options: &[Value]) -> String {
    let blocks: Vec<String> = options
        .iter()
        .enumerate()
        .filter_map(|(index, option)| {
            let preview = rpiv_field(option, "preview")?;
            if preview.is_empty() {
                return None;
            }
            Some(format!(
                "--- {}. {} preview ---\n{}",
                index + 1,
                rpiv_text(option, "label"),
                js_string_slice(&preview, 600)
            ))
        })
        .collect();
    if blocks.is_empty() {
        String::new()
    } else {
        format!("\n\n{}", blocks.join("\n\n"))
    }
}

/// Mirrors the extension's `prepareQuestionArguments`: some models JSON-encode nested args.
fn rpiv_decoded(value: &Value, expect_array: bool) -> Value {
    let Value::String(text) = value else {
        return value.clone();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return value.clone();
    };
    let matches = if expect_array {
        parsed.is_array()
    } else {
        parsed.is_object()
    };
    if matches { parsed } else { value.clone() }
}

/// `PiCustomAnswerRoute` (lines 433–437).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiCustomAnswerRoute {
    pub lines: Vec<Value>,
    pub sentinel: String,
    pub follow_up_title_prefix: String,
}

/// `@juicesharp/rpiv-ask-user-question` single-select reconstruction
/// (`piAskUserSingleSelectQuestion`, lines 4538–4592).
pub fn pi_ask_user_single_select_question(
    question_id: &str,
    title: &str,
    event: &Value,
    tool_args: &serde_json::Map<String, Value>,
) -> Option<(Value, PiCustomAnswerRoute)> {
    let Value::Array(lines) = pi_record_field(event, "options")? else {
        return None;
    };
    if lines.len() < 2 {
        return None;
    }
    let sentinel = lines.last()?.as_str()?.to_string();
    for args in tool_args.values() {
        let Some(encoded_questions) = pi_record_field(args, "questions") else {
            continue;
        };
        let questions_value = rpiv_decoded(encoded_questions, true);
        let Value::Array(questions) = questions_value else {
            continue;
        };
        for entry in &questions {
            let question = rpiv_decoded(entry, false);
            if !question.is_object() {
                continue;
            }
            let Some(text) = rpiv_field(&question, "question") else {
                continue;
            };
            let header = rpiv_field(&question, "header").filter(|header| !header.is_empty());
            if pi_record_field(&question, "multiSelect") == Some(&Value::Bool(true))
                || js_trim(&text).is_empty()
            {
                continue;
            }
            let prefix = match &header {
                Some(header) => format!("[{header}] "),
                None => String::new(),
            };
            if !title.starts_with(&format!("{prefix}{text}")) {
                continue;
            }
            let options_value = pi_record_field(&question, "options")
                .cloned()
                .unwrap_or(Value::Null);
            let encoded = rpiv_decoded(&options_value, true);
            let Value::Array(encoded_options) = encoded else {
                continue;
            };
            if encoded_options.len() != lines.len() - 1 {
                continue;
            }
            let options: Vec<Value> = encoded_options
                .iter()
                .map(|option| rpiv_decoded(option, false))
                .collect();
            let body = format!("{text}{}", rpiv_preview_block(&options));
            if title != format!("{prefix}{body}") {
                continue;
            }
            if !options.iter().enumerate().all(|(index, option)| {
                lines[index].as_str() == Some(rpiv_option_line(option, index).as_str())
            }) {
                continue;
            }
            let question_value = json!({
                "id": question_id,
                "header": header.as_deref().map(js_trim).filter(|value| !value.is_empty()).unwrap_or("Question"),
                "question": js_trim(&body),
                "options": options.iter().enumerate().map(|(index, option)| {
                    let raw_label = rpiv_field(option, "label");
                    let label = raw_label.as_deref().map(js_trim).filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("Option {}", index + 1));
                    let description = rpiv_field(option, "description")
                        .as_deref()
                        .map(js_trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| label.clone());
                    json!({
                        "label": label,
                        "description": description,
                        "value": rpiv_option_line(option, index),
                    })
                }).collect::<Vec<Value>>(),
            });
            let tail_lines: Vec<&str> = lines[..lines.len() - 1]
                .iter()
                .filter_map(Value::as_str)
                .collect();
            return Some((
                question_value,
                PiCustomAnswerRoute {
                    lines: lines.clone(),
                    sentinel,
                    follow_up_title_prefix: format!(
                        "{prefix}{text}\n\n{}\n\n",
                        tail_lines.join("\n")
                    ),
                },
            ));
        }
    }
    None
}

/// `piUiResponse` (lines 4594–4608).
pub fn pi_ui_response(
    method: &str,
    question_id: &str,
    decision: Option<&str>,
    answers: Option<&Value>,
) -> Value {
    if method == "confirm" {
        return match decision {
            Some("accept") | Some("acceptForSession") => json!({"confirmed": true}),
            Some("decline") => json!({"confirmed": false}),
            _ => json!({"cancelled": true}),
        };
    }
    let answer = answers.and_then(|value| pi_record_field(value, question_id));
    // RPC distinguishes empty dialog values from cancellation (undefined).
    match answer {
        Some(Value::String(text)) => json!({"value": text}),
        _ => json!({"cancelled": true}),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    // TS: piApprovalRequestKind (lines 439-445).
    #[test]
    fn approval_kind_classification() {
        assert_eq!(pi_approval_request_kind("Allow edit?"), "file-change");
        assert_eq!(pi_approval_request_kind("Allow write?"), "file-change");
        assert_eq!(pi_approval_request_kind("Allow bash?"), "command");
        assert_eq!(pi_approval_request_kind("Run tests?"), "command");
        assert_eq!(pi_approval_request_kind("Allow two words?"), "command");
    }

    // TS: piExtensionDisplayName (lines 4448-4455).
    #[test]
    fn extension_display_names() {
        assert_eq!(pi_extension_display_name(None), "Pi extension");
        assert_eq!(
            pi_extension_display_name(Some("/home/u/.pi/agent/extensions/demo/index.ts")),
            "demo"
        );
        assert_eq!(
            pi_extension_display_name(Some("C:\\ext\\my-tool.ts")),
            "my-tool"
        );
        assert_eq!(pi_extension_display_name(Some("")), "Pi extension");
        assert_eq!(pi_extension_display_name(Some("/a/b.ts")), "b");
        assert_eq!(pi_extension_display_name(Some("index.ts")), "index");
        assert_eq!(pi_extension_display_name(Some("/a/foo.")), "foo.");
    }

    #[test]
    fn a_missing_option_field_reads_undefined() {
        let option = json!({"label": "One", "preview": "p"});
        assert_eq!(rpiv_option_line(&option, 0), "1. One — undefined");
        let unnamed = json!({"preview": "p"});
        assert_eq!(
            rpiv_preview_block(&[unnamed]),
            "\n\n--- 1. undefined preview ---\np"
        );
    }

    // TS: piQuestion select/editor/input shapes (lines 4463-4500).
    #[test]
    fn pi_question_shapes() {
        let select = json!({"options": ["a", "", "b"]});
        let question = pi_question("q1", "select", "Pick one", &select);
        // No detail: header defaults to "Question", question is the title (shown once).
        assert_eq!(question["header"], json!("Question"));
        assert_eq!(question["question"], json!("Pick one"));
        assert_eq!(question["options"][0]["value"], json!("a"));
        assert_eq!(question["options"][1]["label"], json!("Empty value"));

        let editor = json!({"message": "Edit it", "prefill": "draft"});
        let question = pi_question("q2", "editor", "", &editor);
        // Blank title falls back to "Question"; detail becomes the question text.
        // Detail exists, but blank title makes the header fall back to "Question".
        assert_eq!(question["header"], json!("Question"));
        assert_eq!(question["question"], json!("Edit it"));
        assert_eq!(question["initialAnswer"], json!("draft"));
        assert_eq!(question["options"], json!([]));

        let empty_detail = json!({"placeholder": "   "});
        let question = pi_question("q3", "input", "Name?", &empty_detail);
        assert_eq!(question["question"], json!("Name?"));
        assert_eq!(question["options"][0]["value"], json!(""));

        let blank_title = pi_question("q4", "input", "  ", &json!({}));
        assert_eq!(blank_title["question"], json!("Question"));
        assert_eq!(blank_title["header"], json!("Question"));
    }

    // TS: piUiResponse confirm/answer/cancel (lines 4594-4608).
    #[test]
    fn ui_response_shapes() {
        assert_eq!(
            pi_ui_response("confirm", "q", Some("accept"), None),
            json!({"confirmed": true})
        );
        assert_eq!(
            pi_ui_response("confirm", "q", Some("acceptForSession"), None),
            json!({"confirmed": true})
        );
        assert_eq!(
            pi_ui_response("confirm", "q", Some("decline"), None),
            json!({"confirmed": false})
        );
        assert_eq!(
            pi_ui_response("confirm", "q", None, None),
            json!({"cancelled": true})
        );
        let answers = json!({"q1": "typed"});
        assert_eq!(
            pi_ui_response("input", "q1", None, Some(&answers)),
            json!({"value": "typed"})
        );
        assert_eq!(
            pi_ui_response("input", "q1", None, Some(&json!({}))),
            json!({"cancelled": true})
        );
    }

    // TS: rpiv single-select reconstruction (lines 4538-4592).
    #[test]
    fn rpiv_single_select_reconstruction() {
        let options = vec![
            json!({"label": "Alpha", "description": "alpha desc"}),
            json!({"label": "Beta", "description": "beta desc"}),
        ];
        let lines: Vec<Value> = options
            .iter()
            .enumerate()
            .map(|(index, option)| {
                json!(format!(
                    "{}. {} — {}",
                    index + 1,
                    option["label"].as_str().expect("label"),
                    option["description"].as_str().expect("desc")
                ))
            })
            .chain(std::iter::once(json!("Type something.")))
            .collect();
        let title = "[Pick] Which one?";
        let event = json!({"method": "select", "id": "req-9", "title": title, "options": lines});
        let mut tool_args = serde_json::Map::new();
        tool_args.insert(
            "call-1".to_string(),
            json!({"questions": [{"header": "Pick", "question": "Which one?", "options": options}]}),
        );
        let (question, route) =
            pi_ask_user_single_select_question("req-9", title, &event, &tool_args)
                .expect("reconstructed");
        assert_eq!(question["header"], json!("Pick"));
        assert_eq!(question["question"], json!("Which one?"));
        assert_eq!(
            question["options"][0]["value"],
            json!("1. Alpha — alpha desc")
        );
        assert_eq!(question["options"][1]["label"], json!("Beta"));
        assert_eq!(route.sentinel, "Type something.");
        assert_eq!(
            route.follow_up_title_prefix,
            "[Pick] Which one?\n\n1. Alpha — alpha desc\n2. Beta — beta desc\n\n"
        );
        // Mismatched option lines do not reconstruct.
        let bad_event =
            json!({"method": "select", "id": "req-9", "title": title, "options": ["x", "y"]});
        assert!(
            pi_ask_user_single_select_question("req-9", title, &bad_event, &tool_args).is_none()
        );
    }

    #[test]
    fn sanitizes_and_bounds_extension_status_text() {
        assert_eq!(
            sanitize_extension_status_text("  \u{1b}[31mred\u{1b}[0m\nnext  "),
            "red next"
        );
    }
}
