#![allow(dead_code)]

use std::collections::HashSet;
use std::fmt;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};

pub const NONAME_UI_HEADER: [(&str, &str); 1] = [("X-Simplex-UI", "1")];

#[derive(Debug, Clone, PartialEq)]
pub struct NoNameRequestError {
    pub path: String,
    pub status: Option<i64>,
    pub detail: String,
    pub cause: Option<Value>,
}

impl fmt::Display for NoNameRequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for NoNameRequestError {}

pub type NoNameErrorBody = Value;

pub fn decode_no_name_error_body(body: &str) -> Option<NoNameErrorBody> {
    let value: Value = serde_json::from_str(body).ok()?;
    let error = value.get("error")?.as_object()?;
    let message = error.get("message")?.as_str()?;
    let mut decoded_error = Map::new();
    decoded_error.insert("message".to_string(), Value::String(message.to_string()));
    if let Some(hint) = error.get("hint") {
        if hint.is_null() || hint.is_string() {
            decoded_error.insert("hint".to_string(), hint.clone());
        } else {
            return None;
        }
    }
    Some(json!({ "error": decoded_error }))
}

pub fn no_name_error_text(status: i64, body: &str) -> String {
    let Some(decoded) = decode_no_name_error_body(body) else {
        return format!("NoName answered HTTP {status}.");
    };
    let message = decoded["error"]["message"].as_str().unwrap_or("");
    let hint = decoded["error"]
        .get("hint")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|hint| !hint.is_empty());
    match hint {
        Some(hint) => format!("{message}. {hint}"),
        None => message.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoNameProvider {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoNameModels {
    pub providers: Vec<NoNameProvider>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoNameHealth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoNameModelChoice {
    pub value: String,
    pub name: String,
    #[serde(rename = "isDefault")]
    pub is_default: bool,
}

pub fn no_name_model_choices(models: &NoNameModels) -> Vec<NoNameModelChoice> {
    let mut choices = Vec::new();
    let mut seen = HashSet::new();
    for provider in &models.providers {
        if provider.off == Some(true) || provider.id.is_empty() {
            continue;
        }
        let mut listed = provider.models.clone().unwrap_or_default();
        if let Some(default_model) = &provider.default_model
            && !default_model.is_empty()
            && !listed.contains(default_model)
        {
            listed.insert(0, default_model.clone());
        }
        for model in listed {
            let value = format!("{}/{}", provider.id, model);
            if model.is_empty() || !seen.insert(value.clone()) {
                continue;
            }
            let provider_name = provider
                .name
                .as_deref()
                .filter(|name| !name.is_empty())
                .unwrap_or(&provider.id);
            choices.push(NoNameModelChoice {
                value,
                name: format!("{model} · {provider_name}"),
                is_default: choices.is_empty(),
            });
        }
    }
    choices
}

pub fn split_no_name_model(value: &str) -> Option<(String, String)> {
    let slash = value.find('/')?;
    if slash == 0 || slash == value.len() - 1 {
        return None;
    }
    Some((value[..slash].to_string(), value[slash + 1..].to_string()))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallEvent {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalEvent {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionEvent {
    pub id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolProgressEvent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<Vec<Vec<Value>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolResultEvent {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanEvent {
    pub items: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TokensEvent {
    pub prompt: Number,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<Number>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum NoNameEvent {
    #[serde(rename = "content")]
    Content { delta: String },
    #[serde(rename = "reasoning")]
    Reasoning { delta: String },
    #[serde(rename = "tool_call")]
    ToolCall(ToolCallEvent),
    #[serde(rename = "tool_progress")]
    ToolProgress(ToolProgressEvent),
    #[serde(rename = "tool_result")]
    ToolResult(ToolResultEvent),
    #[serde(rename = "approval")]
    Approval(ApprovalEvent),
    #[serde(rename = "question")]
    Question(QuestionEvent),
    #[serde(rename = "plan")]
    Plan(PlanEvent),
    #[serde(rename = "tokens")]
    Tokens(TokensEvent),
    #[serde(rename = "session")]
    Session(SessionEvent),
    #[serde(rename = "error")]
    Error { message: String },
    #[serde(rename = "done")]
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cancelled: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Value>,
    },
}

pub fn decode_no_name_event(body: &str) -> Option<NoNameEvent> {
    serde_json::from_str(body).ok()
}

pub fn parse_no_name_sse_line(line: &str) -> Option<NoNameEvent> {
    if !line.starts_with("data:") {
        return None;
    }
    decode_no_name_event(js_trim(&line[5..]))
}

pub fn no_name_done_error(error: &Value) -> Option<String> {
    match error {
        Value::String(message) => {
            let trimmed = js_trim(message);
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Object(object) => object
            .get("message")
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|message| !message.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

pub type NoNameToolKind = &'static str;

pub fn no_name_tool_kind(name: &str) -> NoNameToolKind {
    match name {
        "list_dir" | "read_file" | "view_image" | "skill_view" | "load_skill" => "read",
        "find_files" | "search_text" => "search",
        "write_file" | "edit_file" | "save_skill" => "edit",
        "run_command" | "run_python" | "job_output" | "job_kill" | "check_page" => "execute",
        "web_search" | "web_fetch" => "fetch",
        "update_plan" | "update_criteria" => "think",
        _ => "other",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NoNameChatInput {
    pub session_id: String,
    pub workspace: String,
    pub content: Value,
    pub model: Option<String>,
}

pub type NoNameContentPart = Value;

pub fn no_name_chat_body(input: &NoNameChatInput) -> Value {
    let selected = input.model.as_deref().and_then(split_no_name_model);
    let mut body = Map::new();
    body.insert(
        "session_id".to_string(),
        Value::String(input.session_id.clone()),
    );
    body.insert("mode".to_string(), Value::String("agent".to_string()));
    body.insert(
        "workspace".to_string(),
        Value::String(input.workspace.clone()),
    );
    body.insert("content".to_string(), input.content.clone());
    if let Some((provider, model)) = selected {
        body.insert("provider".to_string(), Value::String(provider));
        body.insert("model".to_string(), Value::String(model));
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn lists_every_model_of_each_switched_on_provider_default_first_without_repeats() {
        let models = NoNameModels {
            providers: vec![
                NoNameProvider {
                    id: "spark1".to_string(),
                    name: Some("Spark1".to_string()),
                    models: Some(vec![
                        "deepseek-v4.1-flash".to_string(),
                        "GLM-5.3-EXL3".to_string(),
                    ]),
                    default_model: Some("GLM-5.3-Flash-EXL3".to_string()),
                    off: None,
                },
                NoNameProvider {
                    id: "old".to_string(),
                    name: Some("Old".to_string()),
                    models: Some(vec!["x".to_string()]),
                    default_model: None,
                    off: Some(true),
                },
                NoNameProvider {
                    id: "chatgpt".to_string(),
                    name: None,
                    models: Some(vec!["gpt-6-sol".to_string(), "gpt-6-sol".to_string()]),
                    default_model: None,
                    off: None,
                },
            ],
        };
        assert_eq!(
            no_name_model_choices(&models),
            vec![
                NoNameModelChoice {
                    value: "spark1/GLM-5.3-Flash-EXL3".to_string(),
                    name: "GLM-5.3-Flash-EXL3 · Spark1".to_string(),
                    is_default: true,
                },
                NoNameModelChoice {
                    value: "spark1/deepseek-v4.1-flash".to_string(),
                    name: "deepseek-v4.1-flash · Spark1".to_string(),
                    is_default: false,
                },
                NoNameModelChoice {
                    value: "spark1/GLM-5.3-EXL3".to_string(),
                    name: "GLM-5.3-EXL3 · Spark1".to_string(),
                    is_default: false,
                },
                NoNameModelChoice {
                    value: "chatgpt/gpt-6-sol".to_string(),
                    name: "gpt-6-sol · chatgpt".to_string(),
                    is_default: false,
                },
            ]
        );
    }

    #[test]
    fn splits_at_the_first_slash_since_model_ids_can_contain_more() {
        assert_eq!(
            split_no_name_model("hf/org/model"),
            Some(("hf".to_string(), "org/model".to_string()))
        );
        assert_eq!(split_no_name_model("default"), None);
        assert_eq!(split_no_name_model("/x"), None);
    }

    #[test]
    fn runs_an_agent_turn_in_the_threads_folder_naming_the_model_only_when_chosen() {
        let with_model = no_name_chat_body(&NoNameChatInput {
            session_id: "s1".to_string(),
            workspace: "/w".to_string(),
            content: Value::String("hi".to_string()),
            model: Some("spark1/GLM".to_string()),
        });
        assert_eq!(
            with_model,
            json!({
                "session_id": "s1",
                "mode": "agent",
                "workspace": "/w",
                "content": "hi",
                "provider": "spark1",
                "model": "GLM",
            })
        );
        let without_model = no_name_chat_body(&NoNameChatInput {
            session_id: "s1".to_string(),
            workspace: "/w".to_string(),
            content: Value::String("hi".to_string()),
            model: None,
        });
        assert!(!without_model.as_object().unwrap().contains_key("provider"));
    }

    #[test]
    fn reads_the_events_the_bridge_maps_and_drops_the_rest() {
        let content = parse_no_name_sse_line("data: {\"type\": \"content\", \"delta\": \"Hi\"}")
            .expect("content");
        assert_eq!(
            serde_json::to_value(&content).unwrap(),
            json!({ "type": "content", "delta": "Hi" })
        );

        let approval = parse_no_name_sse_line(
            "data: {\"type\": \"approval\", \"id\": \"c1\", \"name\": \"write_file\", \"label\": \"a.md\", \"args\": {\"path\": \"a.md\"}, \"risk\": \"write\"}",
        )
        .expect("approval");
        let approval_json = serde_json::to_value(&approval).unwrap();
        assert_eq!(approval_json["type"], "approval");
        assert_eq!(approval_json["id"], "c1");
        assert_eq!(approval_json["name"], "write_file");
        assert_eq!(approval_json["label"], "a.md");
        assert_eq!(approval_json["args"], json!({ "path": "a.md" }));

        assert_eq!(
            parse_no_name_sse_line("data: {\"type\": \"step\", \"n\": 1, \"max\": 200}"),
            None
        );
        assert_eq!(parse_no_name_sse_line(": keepalive"), None);
        assert_eq!(parse_no_name_sse_line("data: not json"), None);
    }

    #[test]
    fn shows_noname_message_and_hint_such_as_a_turn_already_running() {
        assert_eq!(
            no_name_error_text(
                409,
                "{\"error\": {\"message\": \"this conversation is still working\", \"hint\": \"press Stop first\"}}",
            ),
            "this conversation is still working. press Stop first"
        );
        assert_eq!(
            no_name_error_text(502, "<html>"),
            "NoName answered HTTP 502."
        );
    }
}
