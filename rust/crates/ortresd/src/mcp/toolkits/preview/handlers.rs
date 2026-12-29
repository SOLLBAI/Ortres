//! Port of `apps/server/src/mcp/toolkits/preview/handlers.ts`: the tools that drive the browser of
//! this server. The browser runs in Node, which is the host of this process's broker.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use futures::FutureExt as _;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::input::{self, Request};
use super::{recording, snapshot};
use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, McpThreadInvocationScope, require_thread_mcp_capability,
};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::preview_automation_broker::{
    PreviewAutomationBroker, PreviewAutomationError, PreviewAutomationInvokeInput,
    PreviewAutomationOperation as Operation, rpc,
};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};

pub fn handler(tool: &str) -> Option<ToolHandler> {
    Some(match tool {
        "preview_act" => |call| run(call, Tool::Act).boxed(),
        "preview_dialog" => |call| run(call, Tool::Dialog).boxed(),
        "preview_status" => |call| run(call, Tool::Status).boxed(),
        "preview_open" => |call| run(call, Tool::Open).boxed(),
        "preview_navigate" => |call| run(call, Tool::Navigate).boxed(),
        "preview_resize" => |call| run(call, Tool::Resize).boxed(),
        "preview_set_appearance" => |call| run(call, Tool::SetAppearance).boxed(),
        "preview_snapshot" => |call| run(call, Tool::Snapshot).boxed(),
        "preview_evaluate" => |call| run(call, Tool::Evaluate).boxed(),
        "preview_wait_for" => |call| run(call, Tool::WaitFor).boxed(),
        "preview_recording_start" => |call| run(call, Tool::RecordingStart).boxed(),
        "preview_recording_stop" => |call| run(call, Tool::RecordingStop).boxed(),
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Tool {
    Act,
    Dialog,
    Status,
    Open,
    Navigate,
    Resize,
    SetAppearance,
    Snapshot,
    Evaluate,
    WaitFor,
    RecordingStart,
    RecordingStop,
}

/// The success schemas, in their order. A `?` ends the name of an optional field.
const STATUS: &[&str] = &[
    "available",
    "visible",
    "tabId",
    "url",
    "title",
    "loading",
    "loadError?",
    "control?",
    "dialog?",
    "viewportSetting?",
    "viewport?",
    "fileChooser?",
    "downloads?",
    "tabs?",
    "profiles?",
    "defaultProfileId?",
];
const RESIZED: &[&str] = &["tabId", "setting", "viewport?"];
const APPEARANCE: &[&str] = &["tabId", "colorScheme"];
const RECORDING: &[&str] = &["tabId", "recording", "startedAt"];

impl Tool {
    fn access(self) -> Access<'static> {
        match self {
            Self::Status | Self::Snapshot | Self::WaitFor => Access::ReadsAsCaller,
            _ => Access::ActsAsCaller,
        }
    }

    fn fields(self) -> &'static [&'static str] {
        match self {
            Self::Dialog | Self::Status | Self::Open | Self::Navigate => STATUS,
            Self::Resize => RESIZED,
            Self::SetAppearance => APPEARANCE,
            Self::RecordingStart => RECORDING,
            Self::Act => &["selected?"],
            Self::Snapshot | Self::Evaluate | Self::WaitFor | Self::RecordingStop => &[],
        }
    }
}

/// No browser of this server runs without Node. The broker's own refusal says to retry.
const NEEDS_NODE: &str = "Browser tabs on the server need Node, and this Ortres server runs without it. No preview tool can work here, so do not retry them. To check a page, use a headless browser from the shell, such as Playwright, or curl.";

/// A failure the tools declare.
#[derive(Debug)]
pub(crate) struct Refused {
    pub message: String,
    pub encoded: Value,
}

impl Refused {
    pub(crate) fn new(message: String, error: impl Serialize) -> Self {
        Self {
            message,
            encoded: serde_json::to_value(error).unwrap_or_default(),
        }
    }
}

impl From<PreviewAutomationError> for Refused {
    fn from(error: PreviewAutomationError) -> Self {
        Self::new(error.message(), error)
    }
}

/// Why a call has no result.
#[derive(Debug)]
pub(super) enum Stop {
    ToNode,
    Refused(Refused),
    /// Logged where it happened.
    Defect,
}

impl From<Refused> for Stop {
    fn from(refused: Refused) -> Self {
        Self::Refused(refused)
    }
}

/// The access rule of a tool, and then the capability all of them need. Without Node none is given
/// it, and the refusal of a missing one would send the user to a setting that does not help.
pub(crate) async fn admit<'a>(
    access: Access<'static>,
    scope: &'a McpInvocationScope,
    threads: &dyn ThreadAccessReads,
    without_node: bool,
) -> Result<McpThreadInvocationScope<'a>, Refused> {
    if let Err(failure) = check_here(&access, scope, threads).await {
        return Err(Refused::new(failure.message.clone(), failure));
    }
    if without_node {
        let error = json!({ "_tag": "PreviewBrowserNeedsNodeError", "message": NEEDS_NODE });
        return Err(Refused::new(NEEDS_NODE.to_owned(), error));
    }
    require_thread_mcp_capability(scope, McpCapability::Preview)
        .map_err(|error| Refused::new(error.to_string(), error))
}

/// The fields of a success schema. A missing one is a defect, as it is for Node's encoder.
pub(super) fn picked(result: &Value, fields: &[&str]) -> Result<Map<String, Value>, Stop> {
    let mut kept = Map::new();
    for field in fields {
        let name = field.strip_suffix('?').unwrap_or(field);
        match result.get(name) {
            Some(value) => {
                kept.insert(name.to_owned(), value.clone());
            }
            None if name == *field => {
                tracing::error!(
                    field = name,
                    "the browser's answer to an MCP tool lacks a field"
                );
                return Err(Stop::Defect);
            }
            None => {}
        }
    }
    Ok(kept)
}

/// `toolIcon` of the page a tab shows.
fn website_icon(status: &Value) -> Option<Value> {
    let url = status.get("url")?.as_str()?;
    let start: String = url.chars().take(8).collect();
    let start = start.to_ascii_lowercase();
    let is_website = start.starts_with("http://") || start == "https://";
    (is_website && url.encode_utf16().count() <= 4096)
        .then(|| json!({ "_tag": "website", "pageUrl": url }))
}

fn with_icon(mut result: Map<String, Value>, icon: Option<Value>) -> Value {
    if let Some(icon) = icon {
        result.insert("toolIcon".to_owned(), icon);
    }
    Value::Object(result)
}

struct Preview<'a> {
    scope: &'a McpInvocationScope,
    threads: &'a dyn ThreadAccessReads,
    broker: &'a PreviewAutomationBroker,
    state_dir: &'a Path,
    without_node: bool,
}

async fn run(call: ToolCall, tool: Tool) -> ToolOutcome {
    let Some(running) = call.host.threads() else {
        return ToolOutcome::ToNode;
    };
    let broker = rpc::broker();
    let preview = Preview {
        scope: &call.scope,
        threads: &*running.runtime.threads,
        broker: &broker,
        state_dir: Path::new(&call.host.state_dir),
        without_node: call.host.node.answers_here(),
    };
    preview.answer(tool, &call.arguments).await
}

impl Preview<'_> {
    async fn answer(&self, tool: Tool, arguments: &Map<String, Value>) -> ToolOutcome {
        match self.call(tool, arguments).await {
            Ok(outcome) => outcome,
            Err(Stop::ToNode) => ToolOutcome::ToNode,
            Err(Stop::Defect) => ToolOutcome::Defect,
            Err(Stop::Refused(refused)) if matches!(tool, Tool::Snapshot) => {
                snapshot::failure(&refused)
            }
            Err(Stop::Refused(refused)) => ToolOutcome::ErrorText(refused.message),
        }
    }

    async fn call(&self, tool: Tool, arguments: &Map<String, Value>) -> Result<ToolOutcome, Stop> {
        let decoded = input::decode(tool, arguments);
        // Node words the refusal of other arguments, unless there is none.
        if decoded.is_none() && !self.without_node {
            return Err(Stop::ToNode);
        }
        let scope = admit(tool.access(), self.scope, self.threads, self.without_node).await?;
        let mut request = decoded.ok_or(Stop::ToNode)?;
        let then_target = request.then_target.take();
        let (result, icon) = self.invoke(scope, request).await?;
        let answer = match tool {
            Tool::Open => {
                let opened = match then_target {
                    Some(target) if result.get("tabId") != Some(&Value::Null) => {
                        let tab_id = result.get("tabId").and_then(Value::as_str);
                        let navigate = Request {
                            operation: Operation::Navigate,
                            tab_id: tab_id.map(str::to_owned),
                            input: Map::from_iter([("target".to_owned(), target)]),
                            timeout_ms: None,
                            then_target: None,
                        };
                        self.invoke(scope, navigate).await?.0
                    }
                    _ => result,
                };
                Value::Object(picked(&opened, tool.fields())?)
            }
            // Its schema has no icon.
            Tool::Dialog => Value::Object(picked(&result, tool.fields())?),
            Tool::Evaluate => {
                let mut answer = Map::new();
                if let Some(icon) = icon {
                    answer.insert("toolIcon".to_owned(), icon);
                }
                answer.insert("value".to_owned(), result);
                Value::Object(answer)
            }
            Tool::Snapshot => {
                let wanted = snapshot::Wanted::of(arguments);
                return snapshot::answer(&result, wanted, self.state_dir).await;
            }
            Tool::RecordingStop => {
                let thread_id = &scope.thread.thread_id;
                let claimed = recording::claim(self.state_dir, thread_id, &result).await?;
                with_icon(claimed, icon)
            }
            _ => with_icon(picked(&result, tool.fields())?, icon),
        };
        Ok(ToolOutcome::Success(answer))
    }

    /// `PreviewToolkit.invoke`: the browser's answer, and the icon of the page it acted on.
    async fn invoke(
        &self,
        scope: McpThreadInvocationScope<'_>,
        request: Request,
    ) -> Result<(Value, Option<Value>), Refused> {
        let Request {
            operation,
            tab_id,
            input,
            timeout_ms,
            ..
        } = request;
        let target = Mutex::new(None);
        let on_target_tab = |tab_id: Option<&str>| {
            *target.lock().unwrap_or_else(PoisonError::into_inner) = tab_id.map(str::to_owned);
        };
        let invoked = self
            .broker
            .invoke(PreviewAutomationInvokeInput {
                scope,
                operation,
                input: Value::Object(input),
                tab_id,
                timeout_ms,
                update_current_tab: None,
                on_target_tab: Some(&on_target_tab),
            })
            .await;
        let result = invoked?;
        if matches!(
            operation,
            Operation::Status | Operation::Open | Operation::Navigate | Operation::Snapshot
        ) {
            return Ok((result, None));
        }
        // What a page evaluated to is the page's: a `tabId` in it means nothing.
        let named = result
            .get("tabId")
            .and_then(Value::as_str)
            .filter(|_| operation != Operation::Evaluate)
            .map(str::to_owned);
        let target = target.into_inner().unwrap_or_else(PoisonError::into_inner);
        let status = self
            .broker
            .invoke(PreviewAutomationInvokeInput {
                scope,
                operation: Operation::Status,
                input: json!({}),
                tab_id: named.or(target),
                timeout_ms: Some(500),
                update_current_tab: Some(false),
                on_target_tab: None,
            })
            .await;
        let icon = status.ok().as_ref().and_then(website_icon);
        Ok((result, icon))
    }
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;
