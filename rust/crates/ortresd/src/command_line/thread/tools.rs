//! The tools of the running server, and what `t3 thread` says when one cannot be called.

use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use regex::Regex;
use serde_json::{Value, json};

use super::Stop;
use super::results::{FAILURE, PROJECTS, Shape, TOOL_RESULT, take_list};
use crate::mcp::acp_commands::{ToolCallError, ToolSession};

/// JSON-RPC's invalid params: the arguments failed the tool's schema.
const INVALID_PARAMS: i64 = -32602;

type Call = dyn Fn(String, Value) -> BoxFuture<'static, Result<Value, ToolCallError>>;

pub struct Tools {
    origin: String,
    send: Box<Call>,
}

pub fn unreachable(origin: &str, error: &ToolCallError) -> Stop {
    Stop::told(format!(
        "Could not reach the Ortres server at {origin}. {}",
        error.message
    ))
}

fn unexpected(tool: &str) -> Stop {
    Stop::told(format!(
        "The server sent an unexpected {tool} result. Update the t3 CLI to match the server."
    ))
}

fn on_one_line(message: &str) -> String {
    static LINE_END: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\s*\n\s*").ok());
    match LINE_END.as_ref() {
        Some(line_end) => line_end.replace_all(message, " ").into_owned(),
        None => message.to_owned(),
    }
}

/// `toolFailureDetail`.
fn failure_text(result: &Value) -> String {
    let parts = result.get("content").and_then(Value::as_array);
    let mut texts = parts.into_iter().flatten();
    let text = texts.find_map(|part| part.get("text")?.as_str());
    let text = text.unwrap_or_default();
    let failure = serde_json::from_str(text)
        .ok()
        .and_then(|failure| FAILURE.decode(failure));
    match failure
        .as_ref()
        .and_then(|failure| failure["message"].as_str())
    {
        Some(message) => message.to_owned(),
        None if text.is_empty() => "The tool call failed.".to_owned(),
        None => text.to_owned(),
    }
}

impl Tools {
    pub fn of(session: &Arc<ToolSession>, origin: &str) -> Self {
        let session = Arc::clone(session);
        Self::over(origin, move |tool, arguments| {
            let session = Arc::clone(&session);
            Box::pin(async move { session.call(&tool, arguments).await })
        })
    }

    pub fn over(
        origin: &str,
        send: impl Fn(String, Value) -> BoxFuture<'static, Result<Value, ToolCallError>> + 'static,
    ) -> Self {
        Self {
            origin: origin.to_owned(),
            send: Box::new(send),
        }
    }

    pub async fn call(&self, tool: &str, arguments: Value, shape: &Shape) -> Result<Value, Stop> {
        let called = (self.send)(tool.to_owned(), arguments).await;
        let result = called.map_err(|error| match &error.rpc {
            None => unreachable(&self.origin, &error),
            // How Node's MCP server words an unknown or hidden tool.
            Some((INVALID_PARAMS, message)) if *message == format!("Tool '{tool}' not found") => {
                Stop::told(format!(
                    "This Ortres server has no {tool} tool. Update Ortres, then retry."
                ))
            }
            Some((code, message)) => {
                let refused = if *code == INVALID_PARAMS {
                    "arguments"
                } else {
                    "request"
                };
                let message = on_one_line(message);
                Stop::told(format!("The server refused the {refused}: {message}"))
            }
        })?;
        let mut result = TOOL_RESULT.decode(result).ok_or_else(|| unexpected(tool))?;
        if result.get("isError") == Some(&Value::Bool(true)) {
            return Err(Stop::told(failure_text(&result)));
        }
        let content = result.get_mut("structuredContent").map(Value::take);
        content
            .and_then(|content| shape.decode(content))
            .ok_or_else(|| unexpected(tool))
    }

    /// `listAllProjects`.
    pub async fn projects(&self) -> Result<Vec<Value>, Stop> {
        let mut projects = Vec::new();
        let mut cursor = json!(0);
        while !cursor.is_null() {
            let asked = json!({ "cursor": cursor, "limit": 100 });
            let mut page = self.call("t3_project_list", asked, &PROJECTS).await?;
            projects.append(&mut take_list(&mut page, "projects"));
            cursor = page["nextCursor"].take();
        }
        Ok(projects)
    }
}
