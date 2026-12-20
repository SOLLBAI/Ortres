#![allow(dead_code)]

//! Port of `packages/provider-noname/src/server/bridge.ts`.
//!
//! The TS file registers handlers on `effect-acp`'s `AcpAgent` service. That service is not
//! ported yet, so the Rust port keeps the same handler bodies behind explicit `AcpAgent` /
//! `AcpAgentClient` traits over JSON requests and notifications; callers pass the agent in.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::provider_noname::server_api::{
    NoNameChatInput, NoNameEvent, NoNameHealth, NoNameModels, NoNameRequestError,
    no_name_done_error, no_name_model_choices, no_name_tool_kind,
};

pub const NONAME_MODEL_CONFIG_ID: &str = "model";
/// NoName's own choice: the model its last turn in this conversation used, or its default.
pub const NONAME_DEFAULT_MODEL: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeSession {
    pub cwd: String,
    pub model: String,
}

/// `ApprovalDecision`; `None` from `approval_decision` is TS `"cancelled"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Allow,
    Deny,
}

impl ApprovalDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }
}

/// NoName's `always` is saved with its conversation and outlives the thread, so it is not offered.
pub const PERMISSION_OPTIONS: [(&str, &str, &str); 2] = [
    ("allow", "Allow once", "allow_once"),
    ("deny", "Deny", "reject_once"),
];

/// `AcpRequestError` from `effect-acp/errors`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct AcpRequestError {
    pub code: i64,
    #[serde(rename = "errorMessage")]
    pub error_message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for AcpRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.error_message)
    }
}

impl std::error::Error for AcpRequestError {}

impl AcpRequestError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            error_message: message.into(),
            data: None,
        }
    }

    fn internal_error(message: impl Into<String>) -> Self {
        Self {
            code: -32603,
            error_message: message.into(),
            data: None,
        }
    }
}

/// `NoNameClient` from `packages/provider-noname/src/server/api.ts`.
pub trait NoNameClient: Send + Sync {
    fn models(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<NoNameModels, NoNameRequestError>> + Send + '_>>;
    fn health(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<NoNameHealth, NoNameRequestError>> + Send + '_>>;
    fn chat(
        &self,
        input: NoNameChatInput,
    ) -> BoxStream<'static, Result<NoNameEvent, NoNameRequestError>>;
    fn approve<'a>(
        &'a self,
        session_id: &'a str,
        call_id: &'a str,
        decision: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), NoNameRequestError>> + Send + 'a>>;
    fn answer<'a>(
        &'a self,
        session_id: &'a str,
        call_id: &'a str,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), NoNameRequestError>> + Send + 'a>>;
    fn cancel<'a>(
        &'a self,
        session_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<(), NoNameRequestError>> + Send + 'a>>;
}

/// The client side of `AcpAgent["Service"]` (`sessionUpdate`, `requestPermission`, `elicit`).
pub trait AcpAgentClient: Send + Sync {
    fn session_update(
        &self,
        notification: Value,
    ) -> Pin<Box<dyn Future<Output = Result<(), AcpRequestError>> + Send + '_>>;
    fn request_permission(
        &self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, AcpRequestError>> + Send + '_>>;
    fn elicit(
        &self,
        request: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, AcpRequestError>> + Send + '_>>;
}

/// A handler registered by `EffectAcpAgent.AcpAgent["Service"]`.
pub type AcpAgentHandler = Arc<
    dyn Fn(Value) -> Pin<Box<dyn Future<Output = Result<Value, AcpRequestError>> + Send>>
        + Send
        + Sync,
>;

/// `EffectAcpAgent.AcpAgent["Service"]` handler registration surface (JSON in/out).
pub trait AcpAgent: Send + Sync {
    fn handle_initialize(&self, handler: AcpAgentHandler);
    fn handle_create_session(&self, handler: AcpAgentHandler);
    fn handle_resume_session(&self, handler: AcpAgentHandler);
    fn handle_set_session_config_option(&self, handler: AcpAgentHandler);
    fn handle_cancel(&self, handler: AcpAgentHandler);
    fn handle_prompt(&self, handler: AcpAgentHandler);
    fn client(&self) -> Arc<dyn AcpAgentClient>;
}

/// `approvalDecision`. Returns `None` for TS `"cancelled"`.
pub fn approval_decision(response: &Value) -> Option<ApprovalDecision> {
    let outcome = response.get("outcome")?;
    if outcome.get("outcome").and_then(Value::as_str) != Some("selected") {
        return None;
    }
    let option_id = outcome.get("optionId")?;
    Some(if option_id.as_str() == Some("allow") {
        ApprovalDecision::Allow
    } else {
        ApprovalDecision::Deny
    })
}

/// `absolutePath`.
pub fn absolute_path(cwd: &str, path: &str) -> String {
    if path.starts_with('/') {
        return path.to_string();
    }
    let cwd = cwd.trim_end_matches('/');
    let path = path.strip_prefix("./").unwrap_or(path);
    format!("{cwd}/{path}")
}

/// `toolLocations`.
pub fn tool_locations(cwd: &str, args: &Value) -> Vec<Value> {
    let Some(object) = args.as_object() else {
        return Vec::new();
    };
    let Some(path) = object.get("path") else {
        return Vec::new();
    };
    match path.as_str() {
        Some(path) if !path.is_empty() && !path.starts_with("ssh://") => {
            vec![json!({ "path": absolute_path(cwd, path) })]
        }
        _ => Vec::new(),
    }
}

/// `toolTitle`.
pub fn tool_title(name: &str, label: Option<&str>) -> String {
    match label.map(str::trim).filter(|label| !label.is_empty()) {
        Some(label) => format!("{name} {label}"),
        None => name.to_string(),
    }
}

/// NoName says `pending`, `in_progress` and `completed`; anything else reads as pending.
pub fn plan_status(status: &str) -> &'static str {
    match status {
        "in_progress" => "in_progress",
        "completed" => "completed",
        _ => "pending",
    }
}

/// `noNamePromptContent`.
pub fn no_name_prompt_content(prompt: &[Value]) -> Value {
    let mut text: Vec<String> = Vec::new();
    let mut images: Vec<Value> = Vec::new();
    for block in prompt {
        let Some(part) = block.as_object() else {
            continue;
        };
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(value) = part.get("text").and_then(Value::as_str) {
                    text.push(value.to_string());
                }
            }
            Some("image") => {
                if let (Some(data), Some(mime_type)) = (
                    part.get("data").and_then(Value::as_str),
                    part.get("mimeType").and_then(Value::as_str),
                ) {
                    images.push(json!({
                        "type": "image_url",
                        "image_url": { "url": format!("data:{mime_type};base64,{data}") }
                    }));
                }
            }
            Some("resource_link") => {
                if let Some(uri) = part.get("uri").and_then(Value::as_str) {
                    text.push(uri.to_string());
                }
            }
            Some("resource") => {
                if let Some(resource) = part.get("resource")
                    && let Some(value) = resource.get("text").and_then(Value::as_str)
                {
                    text.push(value.to_string());
                }
            }
            _ => {}
        }
    }
    let joined = text.join("\n\n");
    if images.is_empty() {
        Value::String(joined)
    } else {
        let mut content = vec![json!({ "type": "text", "text": joined })];
        content.extend(images);
        Value::Array(content)
    }
}

/// `asJson`: `(value ?? {})`.
pub fn as_json(value: Option<&Value>) -> Value {
    match value {
        Some(value) if !value.is_null() => value.clone(),
        _ => json!({}),
    }
}

/// `requestError`.
pub fn request_error(error: &NoNameRequestError) -> AcpRequestError {
    AcpRequestError {
        code: -32603,
        error_message: error.detail.clone(),
        data: None,
    }
}

/// `NoNameAcpBridgeOptions`.
#[derive(Clone)]
pub struct NoNameAcpBridgeOptions {
    pub client: Arc<dyn NoNameClient>,
    pub version: String,
}

fn permission_options_json() -> Value {
    Value::Array(
        PERMISSION_OPTIONS
            .iter()
            .map(|(id, name, kind)| json!({ "optionId": id, "name": name, "kind": kind }))
            .collect(),
    )
}

fn new_session_id() -> String {
    let bytes = Uuid::new_v4().into_bytes();
    (0..4)
        .map(|index| {
            let value = u16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]);
            format!("{value:04x}")
        })
        .collect::<String>()
}

async fn config_options(client: &Arc<dyn NoNameClient>, session: &BridgeSession) -> Vec<Value> {
    let choices = match client.models().await {
        Ok(models) => no_name_model_choices(&models),
        Err(_) => Vec::new(),
    };
    let listed = choices.iter().any(|choice| choice.value == session.model);
    let mut options = vec![json!({
        "value": NONAME_DEFAULT_MODEL,
        "name": "NoName default",
    })];
    if !listed && session.model != NONAME_DEFAULT_MODEL {
        options.push(json!({ "value": session.model, "name": session.model }));
    }
    for choice in choices {
        options.push(json!({ "value": choice.value, "name": choice.name }));
    }
    vec![json!({
        "configId": NONAME_MODEL_CONFIG_ID,
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": session.model,
        "options": options,
    })]
}

struct Ended {
    cancelled: bool,
    error: Option<String>,
}

/// `registerNoNameAcpBridge`.
pub async fn register_no_name_acp_bridge<A: AcpAgent>(
    options: NoNameAcpBridgeOptions,
    agent: &A,
) -> Result<(), AcpRequestError> {
    let client = Arc::clone(&options.client);
    let sessions: Arc<Mutex<HashMap<String, BridgeSession>>> = Arc::new(Mutex::new(HashMap::new()));
    let cancelled: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let prompt_count = Arc::new(Mutex::new(0u64));
    let version = options.version.clone();

    let initialize: AcpAgentHandler = Arc::new(move |_request| {
        let version = version.clone();
        Box::pin(async move {
            Ok(json!({
                "protocolVersion": 2,
                "info": { "name": "noname-acp", "version": version },
                "capabilities": { "session": { "prompt": { "image": {} } } },
            }))
        })
    });
    agent.handle_initialize(initialize);

    let create_client = Arc::clone(&client);
    let create_sessions = Arc::clone(&sessions);
    let create: AcpAgentHandler = Arc::new(move |request| {
        let client = Arc::clone(&create_client);
        let sessions = Arc::clone(&create_sessions);
        Box::pin(async move {
            let session_id = new_session_id();
            let session = BridgeSession {
                cwd: request
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                model: NONAME_DEFAULT_MODEL.to_string(),
            };
            sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(session_id.clone(), session.clone());
            let config_options = config_options(&client, &session).await;
            Ok(json!({
                "sessionId": session_id,
                "configOptions": config_options,
            }))
        })
    });
    agent.handle_create_session(create);

    let resume_client = Arc::clone(&client);
    let resume_sessions = Arc::clone(&sessions);
    let resume: AcpAgentHandler = Arc::new(move |request| {
        let client = Arc::clone(&resume_client);
        let sessions = Arc::clone(&resume_sessions);
        Box::pin(async move {
            let session_id = request
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let session = sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&session_id)
                .cloned()
                .unwrap_or_else(|| BridgeSession {
                    cwd: request
                        .get("cwd")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    model: NONAME_DEFAULT_MODEL.to_string(),
                });
            sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(session_id, session.clone());
            let config_options = config_options(&client, &session).await;
            Ok(json!({ "configOptions": config_options }))
        })
    });
    agent.handle_resume_session(resume);

    let set_client = Arc::clone(&client);
    let set_sessions = Arc::clone(&sessions);
    let set_config: AcpAgentHandler = Arc::new(move |request| {
        let client = Arc::clone(&set_client);
        let sessions = Arc::clone(&set_sessions);
        Box::pin(async move {
            let session_id = request
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let session = {
                let mut guard = sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(session) = guard.get_mut(session_id) else {
                    return Err(AcpRequestError::invalid_params(format!(
                        "Unknown session {session_id}"
                    )));
                };
                if request.get("configId").and_then(Value::as_str) == Some(NONAME_MODEL_CONFIG_ID)
                    && let Some(value) = request.get("value").and_then(Value::as_str)
                {
                    session.model = value.to_string();
                }
                session.clone()
            };
            let config_options = config_options(&client, &session).await;
            Ok(json!({ "configOptions": config_options }))
        })
    });
    agent.handle_set_session_config_option(set_config);

    let cancel_client = Arc::clone(&client);
    let cancel_cancelled = Arc::clone(&cancelled);
    let cancel: AcpAgentHandler = Arc::new(move |request| {
        let client = Arc::clone(&cancel_client);
        let cancelled = Arc::clone(&cancel_cancelled);
        Box::pin(async move {
            let session_id = request
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            cancelled
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(session_id.clone());
            let _ = client.cancel(&session_id).await;
            Ok(Value::Null)
        })
    });
    agent.handle_cancel(cancel);

    let prompt_agent_client = agent.client();
    let prompt_client = Arc::clone(&client);
    let prompt_sessions = Arc::clone(&sessions);
    let prompt_cancelled = Arc::clone(&cancelled);
    let prompt: AcpAgentHandler = Arc::new(move |request| {
        let client = Arc::clone(&prompt_client);
        let sessions = Arc::clone(&prompt_sessions);
        let cancelled = Arc::clone(&prompt_cancelled);
        let agent_client = Arc::clone(&prompt_agent_client);
        let prompt_count = Arc::clone(&prompt_count);
        Box::pin(async move {
            prompt_handler(
                &client,
                &agent_client,
                &sessions,
                &cancelled,
                &prompt_count,
                request,
            )
            .await
        })
    });
    agent.handle_prompt(prompt);
    Ok(())
}

async fn prompt_handler(
    client: &Arc<dyn NoNameClient>,
    agent_client: &Arc<dyn AcpAgentClient>,
    sessions: &Arc<Mutex<HashMap<String, BridgeSession>>>,
    cancelled: &Arc<Mutex<HashSet<String>>>,
    prompt_count: &Arc<Mutex<u64>>,
    request: Value,
) -> Result<Value, AcpRequestError> {
    let session_id = request
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let session = {
        let guard = sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(&session_id).cloned()
    };
    let Some(session) = session else {
        return Err(AcpRequestError::invalid_params(format!(
            "Unknown session {session_id}"
        )));
    };
    cancelled
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&session_id);
    let turn = {
        let mut guard = prompt_count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard += 1;
        *guard
    };
    let segment = Arc::new(Mutex::new(0u64));
    let ended: Arc<Mutex<Option<Ended>>> = Arc::new(Mutex::new(None));
    let last_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let update = |session_update: Value| {
        let session_id = session_id.clone();
        let agent_client = Arc::clone(agent_client);
        async move {
            agent_client
                .session_update(json!({ "sessionId": session_id, "update": session_update }))
                .await
        }
    };

    let prompt = request
        .get("prompt")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let content = no_name_prompt_content(&prompt);
    let chat_input = NoNameChatInput {
        session_id: session_id.clone(),
        workspace: session.cwd.clone(),
        content,
        model: (session.model != NONAME_DEFAULT_MODEL).then(|| session.model.clone()),
    };
    let mut stream = client.chat(chat_input);
    while let Some(item) = stream.next().await {
        let event = match item {
            Ok(event) => event,
            Err(error) => return Err(request_error(&error)),
        };
        match event {
            NoNameEvent::Content { delta } => {
                let id = message_id(&segment, "content", turn);
                update(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": id,
                    "content": { "type": "text", "text": delta },
                }))
                .await?;
            }
            NoNameEvent::Reasoning { delta } => {
                let id = message_id(&segment, "reasoning", turn);
                update(json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": id,
                    "content": { "type": "text", "text": delta },
                }))
                .await?;
            }
            NoNameEvent::ToolCall(event) => {
                next_segment(&segment);
                update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": event.id,
                    "name": event.name,
                    "title": tool_title(&event.name, event.label.as_deref()),
                    "kind": no_name_tool_kind(&event.name),
                    "status": "in_progress",
                    "rawInput": as_json(event.args.as_ref()),
                    "locations": tool_locations(&session.cwd, event.args.as_ref().unwrap_or(&Value::Null)),
                }))
                .await?;
            }
            NoNameEvent::ToolResult(event) => {
                let output = event.output.unwrap_or_default();
                let effect = event.effect.as_ref();
                let diff = effect
                    .and_then(|effect| effect.get("diff"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|diff| !diff.is_empty());
                let target = effect
                    .and_then(|effect| effect.get("target"))
                    .and_then(Value::as_str);
                let mut content: Vec<Value> = Vec::new();
                if let (Some(diff), Some(target)) = (diff, target) {
                    let operation = if effect
                        .and_then(|effect| effect.get("shape"))
                        .and_then(Value::as_str)
                        .is_some_and(|shape| shape.starts_with("new file"))
                    {
                        "add"
                    } else {
                        "modify"
                    };
                    content.push(json!({
                        "type": "diff",
                        "changes": [{
                            "operation": operation,
                            "path": absolute_path(&session.cwd, target),
                            "fileType": "text",
                        }],
                        "patch": { "format": "git_patch", "text": format!("{diff}\n") },
                    }));
                }
                if !output.is_empty() {
                    content.push(json!({
                        "type": "content",
                        "content": { "type": "text", "text": output },
                    }));
                }
                update(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": event.id,
                    "status": if event.ok { "completed" } else { "failed" },
                    "rawOutput": output,
                    "content": content,
                }))
                .await?;
            }
            NoNameEvent::Approval(event) => {
                let title = tool_title(&event.name, event.label.as_deref());
                let response = agent_client
                    .request_permission(json!({
                        "sessionId": session_id,
                        "title": title,
                        "subject": {
                            "type": "tool_call",
                            "toolCall": {
                                "toolCallId": event.id,
                                "title": title,
                                "kind": no_name_tool_kind(&event.name),
                                "status": "pending",
                                "rawInput": as_json(event.args.as_ref()),
                            },
                        },
                        "options": permission_options_json(),
                    }))
                    .await?;
                match approval_decision(&response) {
                    None => {
                        client
                            .approve(&session_id, &event.id, "deny")
                            .await
                            .map_err(|error| request_error(&error))?;
                        client
                            .cancel(&session_id)
                            .await
                            .map_err(|error| request_error(&error))?;
                    }
                    Some(decision) => {
                        client
                            .approve(&session_id, &event.id, decision.as_str())
                            .await
                            .map_err(|error| request_error(&error))?;
                    }
                }
            }
            NoNameEvent::Question(event) => {
                let labels: Vec<Value> = event
                    .options
                    .as_ref()
                    .map(|options| {
                        options
                            .iter()
                            .filter_map(|option| {
                                option
                                    .get("label")
                                    .and_then(Value::as_str)
                                    .map(|label| Value::String(label.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let title = event
                    .header
                    .as_deref()
                    .map(str::trim)
                    .filter(|header| !header.is_empty())
                    .unwrap_or("Question");
                let mut answer_property = json!({
                    "type": "string",
                    "title": title,
                    "description": event.question,
                });
                if !labels.is_empty() {
                    answer_property["enum"] = Value::Array(labels);
                }
                let response = agent_client
                    .elicit(json!({
                        "sessionId": session_id,
                        "mode": "form",
                        "message": event.question,
                        "requestedSchema": {
                            "type": "object",
                            "properties": { "answer": answer_property },
                            "required": ["answer"],
                        },
                    }))
                    .await?;
                let content = if response.get("action").and_then(Value::as_str) == Some("accept") {
                    response.get("content").filter(|content| !content.is_null())
                } else {
                    None
                };
                let answer = content
                    .filter(|content| !content.is_array())
                    .and_then(|content| content.get("answer"))
                    .and_then(Value::as_str);
                match answer {
                    Some(answer) => {
                        client
                            .answer(&session_id, &event.id, answer)
                            .await
                            .map_err(|error| request_error(&error))?;
                    }
                    None => {
                        client
                            .answer(&session_id, &event.id, "")
                            .await
                            .map_err(|error| request_error(&error))?;
                        client
                            .cancel(&session_id)
                            .await
                            .map_err(|error| request_error(&error))?;
                    }
                }
            }
            NoNameEvent::Plan(event) => {
                let entries: Vec<Value> = event
                    .items
                    .iter()
                    .map(|item| {
                        json!({
                            "content": item.get("content").and_then(Value::as_str).unwrap_or(""),
                            "priority": "medium",
                            "status": plan_status(
                                item.get("status").and_then(Value::as_str).unwrap_or("")
                            ),
                        })
                    })
                    .collect();
                update(json!({
                    "sessionUpdate": "plan_update",
                    "plan": { "type": "items", "planId": "noname-plan", "entries": entries },
                }))
                .await?;
            }
            NoNameEvent::Error { message } => {
                *last_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message);
            }
            NoNameEvent::Done {
                failed,
                cancelled: event_cancelled,
                error,
            } => {
                let last = last_error
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let is_cancelled = event_cancelled == Some(true)
                    || cancelled
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .contains(&session_id);
                let error = if failed == Some(true) {
                    no_name_done_error(error.as_ref().unwrap_or(&Value::Null))
                        .or(last)
                        .or_else(|| Some("NoName could not finish.".to_string()))
                } else {
                    None
                };
                *ended
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Ended {
                    cancelled: is_cancelled,
                    error,
                });
            }
            _ => {}
        }
    }
    let outcome = ended
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    let was_cancelled = cancelled
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&session_id);
    if outcome.is_none() && !was_cancelled {
        let last = last_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        return Err(AcpRequestError::internal_error(last.unwrap_or_else(|| {
            "NoName stopped answering before the turn finished.".to_string()
        })));
    }
    if let Some(outcome) = &outcome
        && let Some(error) = &outcome.error
        && !outcome.cancelled
    {
        return Err(AcpRequestError::internal_error(error.clone()));
    }
    let stop_reason = match &outcome {
        None => "cancelled",
        Some(outcome) if outcome.cancelled => "cancelled",
        Some(_) => "end_turn",
    };
    update(json!({
        "sessionUpdate": "state_update",
        "state": "idle",
        "stopReason": stop_reason,
    }))
    .await?;
    Ok(json!({}))
}

fn message_id(segment: &Arc<Mutex<u64>>, kind: &str, turn: u64) -> String {
    let current = *segment
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    format!("{kind}-{turn}-{current}")
}

fn next_segment(segment: &Arc<Mutex<u64>>) {
    *segment
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) += 1;
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::result_large_err
)]
mod tests {
    use super::*;
    use crate::provider_noname::server_api::NoNameProvider;
    use futures::stream;
    use pretty_assertions::assert_eq;

    struct TestAcpClient {
        updates: Arc<Mutex<Vec<Value>>>,
        permission: Value,
        answer: Value,
    }

    impl AcpAgentClient for TestAcpClient {
        fn session_update(
            &self,
            notification: Value,
        ) -> Pin<Box<dyn Future<Output = Result<(), AcpRequestError>> + Send + '_>> {
            Box::pin(async move {
                if let Some(update) = notification.get("update") {
                    self.updates.lock().unwrap().push(update.clone());
                }
                Ok(())
            })
        }

        fn request_permission(
            &self,
            _request: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, AcpRequestError>> + Send + '_>> {
            Box::pin(async move { Ok(self.permission.clone()) })
        }

        fn elicit(
            &self,
            _request: Value,
        ) -> Pin<Box<dyn Future<Output = Result<Value, AcpRequestError>> + Send + '_>> {
            Box::pin(async move { Ok(self.answer.clone()) })
        }
    }

    struct TestAgent {
        handlers: Mutex<HashMap<String, AcpAgentHandler>>,
        client: Arc<dyn AcpAgentClient>,
    }

    impl AcpAgent for TestAgent {
        fn handle_initialize(&self, handler: AcpAgentHandler) {
            self.handlers
                .lock()
                .unwrap()
                .insert("initialize".to_string(), handler);
        }
        fn handle_create_session(&self, handler: AcpAgentHandler) {
            self.handlers
                .lock()
                .unwrap()
                .insert("createSession".to_string(), handler);
        }
        fn handle_resume_session(&self, handler: AcpAgentHandler) {
            self.handlers
                .lock()
                .unwrap()
                .insert("resumeSession".to_string(), handler);
        }
        fn handle_set_session_config_option(&self, handler: AcpAgentHandler) {
            self.handlers
                .lock()
                .unwrap()
                .insert("setConfig".to_string(), handler);
        }
        fn handle_cancel(&self, handler: AcpAgentHandler) {
            self.handlers
                .lock()
                .unwrap()
                .insert("cancel".to_string(), handler);
        }
        fn handle_prompt(&self, handler: AcpAgentHandler) {
            self.handlers
                .lock()
                .unwrap()
                .insert("prompt".to_string(), handler);
        }
        fn client(&self) -> Arc<dyn AcpAgentClient> {
            Arc::clone(&self.client)
        }
    }

    struct TestNoNameClient {
        events: Vec<Value>,
        calls: Arc<Mutex<Vec<String>>>,
        chats: Arc<Mutex<Vec<NoNameChatInput>>>,
    }

    impl NoNameClient for TestNoNameClient {
        fn models(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<NoNameModels, NoNameRequestError>> + Send + '_>>
        {
            Box::pin(async move {
                Ok(NoNameModels {
                    providers: vec![NoNameProvider {
                        id: "spark1".to_string(),
                        name: Some("Spark1".to_string()),
                        models: Some(vec!["GLM".to_string()]),
                        default_model: None,
                        off: None,
                    }],
                })
            })
        }

        fn health(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<NoNameHealth, NoNameRequestError>> + Send + '_>>
        {
            Box::pin(async move {
                Ok(NoNameHealth {
                    ok: Some(true),
                    title: None,
                })
            })
        }

        fn chat(
            &self,
            input: NoNameChatInput,
        ) -> BoxStream<'static, Result<NoNameEvent, NoNameRequestError>> {
            self.chats.lock().unwrap().push(input);
            let events = self.events.clone();
            Box::pin(stream::iter(events.into_iter().map(|value| {
                Ok(serde_json::from_value::<NoNameEvent>(value).unwrap())
            })))
        }

        fn approve<'a>(
            &'a self,
            _session_id: &'a str,
            call_id: &'a str,
            decision: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<(), NoNameRequestError>> + Send + 'a>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("approve {call_id} {decision}"));
                Ok(())
            })
        }

        fn answer<'a>(
            &'a self,
            _session_id: &'a str,
            call_id: &'a str,
            text: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<(), NoNameRequestError>> + Send + 'a>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("answer {call_id} {text}"));
                Ok(())
            })
        }

        fn cancel<'a>(
            &'a self,
            _session_id: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<(), NoNameRequestError>> + Send + 'a>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push("cancel".to_string());
                Ok(())
            })
        }
    }

    struct Harness {
        calls: Arc<Mutex<Vec<String>>>,
        chats: Arc<Mutex<Vec<NoNameChatInput>>>,
        updates: Arc<Mutex<Vec<Value>>>,
        handlers: Arc<Mutex<HashMap<String, AcpAgentHandler>>>,
    }

    impl Harness {
        async fn call(&self, name: &str, request: Value) -> Result<Value, AcpRequestError> {
            let handler = self
                .handlers
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .unwrap_or_else(|| panic!("no {name} handler"));
            handler(request).await
        }
    }

    async fn harness(input: Value) -> Harness {
        let updates = Arc::new(Mutex::new(Vec::new()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let chats = Arc::new(Mutex::new(Vec::new()));
        let client = Arc::new(TestNoNameClient {
            events: input
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            calls: Arc::clone(&calls),
            chats: Arc::clone(&chats),
        });
        let agent = TestAgent {
            handlers: Mutex::new(HashMap::new()),
            client: Arc::new(TestAcpClient {
                updates: Arc::clone(&updates),
                permission: input.get("permission").cloned().unwrap_or(
                    json!({ "outcome": { "outcome": "selected", "optionId": "allow" } }),
                ),
                answer: input
                    .get("answer")
                    .cloned()
                    .unwrap_or(json!({ "action": "cancel" })),
            }),
        };
        register_no_name_acp_bridge(
            NoNameAcpBridgeOptions {
                client,
                version: "test".to_string(),
            },
            &agent,
        )
        .await
        .unwrap();
        let handlers = Arc::new(Mutex::new(agent.handlers.into_inner().unwrap()));
        Harness {
            calls,
            chats,
            updates,
            handlers,
        }
    }

    async fn new_session(bridge: &Harness) -> String {
        let response = bridge
            .call("createSession", json!({ "cwd": "/work", "mcpServers": [] }))
            .await
            .unwrap();
        response["sessionId"].as_str().unwrap().to_string()
    }

    async fn prompt(bridge: &Harness, session_id: &str) -> Result<Value, AcpRequestError> {
        bridge
            .call(
                "prompt",
                json!({ "sessionId": session_id, "prompt": [{ "type": "text", "text": "go" }] }),
            )
            .await
    }

    #[tokio::test]
    async fn turns_a_noname_turn_into_acp_updates_and_answers_noname_asks() {
        let bridge = harness(json!({
            "answer": { "action": "accept", "content": { "answer": "HTML" } },
            "events": [
                { "type": "reasoning", "delta": "thinking" },
                { "type": "content", "delta": "Writing it." },
                { "type": "tool_call", "id": "c1", "name": "write_file", "args": { "path": "a.md" }, "label": "a.md" },
                { "type": "approval", "id": "c1", "name": "write_file", "label": "a.md", "args": { "path": "a.md" } },
                {
                    "type": "tool_result",
                    "id": "c1",
                    "ok": true,
                    "output": "wrote a.md",
                    "effect": { "kind": "file", "target": "a.md", "diff": "+# A", "shape": "new file, 1 line" }
                },
                { "type": "question", "id": "q1", "question": "Which format?", "options": [{ "label": "HTML" }] },
                { "type": "plan", "items": [{ "content": "write", "status": "completed" }] },
                { "type": "content", "delta": "Done." },
                { "type": "done", "failed": false, "cancelled": false }
            ]
        }))
        .await;
        let session_id = new_session(&bridge).await;
        prompt(&bridge, &session_id).await.unwrap();
        let chat = bridge.chats.lock().unwrap()[0].clone();
        assert_eq!(chat.session_id, session_id);
        assert_eq!(chat.workspace, "/work");
        assert_eq!(chat.content, Value::String("go".to_string()));
        assert_eq!(chat.model, None);
        assert_eq!(
            bridge.calls.lock().unwrap().as_slice(),
            &["approve c1 allow".to_string(), "answer q1 HTML".to_string()]
        );
        assert_eq!(
            bridge.updates.lock().unwrap().as_slice(),
            &[
                json!({ "sessionUpdate": "agent_thought_chunk", "messageId": "reasoning-1-0", "content": { "type": "text", "text": "thinking" } }),
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "content-1-0", "content": { "type": "text", "text": "Writing it." } }),
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "c1",
                    "name": "write_file",
                    "title": "write_file a.md",
                    "kind": "edit",
                    "status": "in_progress",
                    "rawInput": { "path": "a.md" },
                    "locations": [{ "path": "/work/a.md" }],
                }),
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": "c1",
                    "status": "completed",
                    "rawOutput": "wrote a.md",
                    "content": [
                        {
                            "type": "diff",
                            "changes": [{ "operation": "add", "path": "/work/a.md", "fileType": "text" }],
                            "patch": { "format": "git_patch", "text": "+# A\n" },
                        },
                        { "type": "content", "content": { "type": "text", "text": "wrote a.md" } },
                    ],
                }),
                json!({
                    "sessionUpdate": "plan_update",
                    "plan": {
                        "type": "items",
                        "planId": "noname-plan",
                        "entries": [{ "content": "write", "priority": "medium", "status": "completed" }],
                    },
                }),
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "content-1-1", "content": { "type": "text", "text": "Done." } }),
                json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn" }),
            ]
        );
    }

    #[tokio::test]
    async fn a_dismissed_approval_denies_the_call_and_stops_the_turn() {
        let bridge = harness(json!({
            "permission": { "outcome": { "outcome": "cancelled" } },
            "events": [
                { "type": "approval", "id": "c1", "name": "run_command", "label": "rm -rf x" },
                { "type": "done", "cancelled": true }
            ]
        }))
        .await;
        prompt(&bridge, &new_session(&bridge).await).await.unwrap();
        assert_eq!(
            bridge.calls.lock().unwrap().as_slice(),
            &["approve c1 deny".to_string(), "cancel".to_string()]
        );
        assert_eq!(
            bridge.updates.lock().unwrap().last(),
            Some(
                &json!({ "sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled" })
            )
        );
    }

    #[tokio::test]
    async fn fails_a_prompt_on_a_failed_turn() {
        let bridge = harness(json!({
            "events": [
                { "type": "error", "message": "model server is down" },
                { "type": "done", "failed": true }
            ]
        }))
        .await;
        let error = prompt(&bridge, &new_session(&bridge).await)
            .await
            .unwrap_err();
        assert_eq!(error.error_message, "model server is down");
    }

    #[tokio::test]
    async fn fails_a_prompt_when_the_stream_ends_without_done() {
        let bridge = harness(json!({
            "events": [{ "type": "content", "delta": "half" }]
        }))
        .await;
        let error = prompt(&bridge, &new_session(&bridge).await)
            .await
            .unwrap_err();
        assert_eq!(
            error.error_message,
            "NoName stopped answering before the turn finished."
        );
    }

    #[tokio::test]
    async fn sends_the_chosen_model_and_a_resumed_session_keeps_noname_id() {
        let bridge = harness(json!({ "events": [{ "type": "done" }] })).await;
        let configured = bridge
            .call(
                "resumeSession",
                json!({ "sessionId": "abc", "cwd": "/work" }),
            )
            .await
            .unwrap();
        let option = &configured["configOptions"][0];
        assert_eq!(option["configId"], "model");
        assert_eq!(option["currentValue"], "default");
        assert_eq!(
            option["options"][0],
            json!({ "value": "default", "name": "NoName default" })
        );
        assert_eq!(
            option["options"][1],
            json!({ "value": "spark1/GLM", "name": "GLM · Spark1" })
        );
        bridge
            .call(
                "setConfig",
                json!({ "sessionId": "abc", "configId": "model", "value": "spark1/GLM" }),
            )
            .await
            .unwrap();
        prompt(&bridge, "abc").await.unwrap();
        let chats = bridge.chats.lock().unwrap();
        assert_eq!(chats[0].session_id, "abc");
        assert_eq!(chats[0].model.as_deref(), Some("spark1/GLM"));
    }
}
