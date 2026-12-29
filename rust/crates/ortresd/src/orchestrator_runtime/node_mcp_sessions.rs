//! What the tools of Node's `/mcp` server did, for the agent sessions that run here.
//!
//! An adapter shows a page or a tool's result from these when its agent reported the call without
//! them. The payloads hold the agent's own text: never log one.

use futures::FutureExt as _;
use ortres_protocol::{Failure, Router};
use ortres_provider::server_mcp_provider_sessions::{
    HtmlRenderReference, McpProviderSessions, PageInput,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::run;

const PREFIX: &str = "internal.mcpSessions.";
const METHODS: [&str; 4] = [
    "recordHtmlRender",
    "takeHtmlRender",
    "toolResultEpoch",
    "recordToolResult",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlReference {
    attachment_id: String,
    title: String,
    height: f64,
    #[serde(default)]
    heights: Option<Vec<(f64, f64)>>,
}

impl From<HtmlReference> for HtmlRenderReference {
    fn from(reference: HtmlReference) -> Self {
        Self {
            attachment_id: reference.attachment_id,
            title: reference.title,
            height: reference.height,
            heights: reference.heights,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HtmlRender {
    thread_id: String,
    html: String,
    #[serde(default)]
    path: Option<String>,
    title: String,
    height: f64,
    reference: HtmlReference,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TakeHtmlRender {
    thread_id: String,
    reference: HtmlReference,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfThread {
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolResult {
    thread_id: String,
    tool_name: String,
    input: Value,
    output: Value,
    #[serde(default)]
    provider_session_id: Option<String>,
    #[serde(default)]
    epoch: Option<u64>,
}

fn invalid(prefix: &str, method: &str) -> Failure {
    // The reason may quote a value.
    Failure::Die(json!(format!("Invalid payload for {prefix}{method}")))
}

/// One of `METHODS`; `prefix` is that of the caller's method.
pub(crate) fn tell(
    sessions: &McpProviderSessions,
    prefix: &str,
    method: &str,
    payload: Value,
) -> Result<Value, Failure> {
    fn read<T: DeserializeOwned>(prefix: &str, method: &str, payload: Value) -> Result<T, Failure> {
        serde_json::from_value(payload).map_err(|_| invalid(prefix, method))
    }
    match method {
        "recordHtmlRender" => {
            let render: HtmlRender = read(prefix, method, payload)?;
            sessions.record_html_render(
                &render.thread_id,
                &render.html,
                render.path.as_deref(),
                &render.title,
                render.height,
                render.reference.into(),
            );
            Ok(Value::Null)
        }
        // Node takes back the page of a publish that was interrupted.
        "takeHtmlRender" => {
            let taken: TakeHtmlRender = read(prefix, method, payload)?;
            let reference = taken.reference.into();
            let page = sessions.take_html_render(
                &taken.thread_id,
                &PageInput::default(),
                Some(&reference),
            );
            Ok(json!(page.is_some()))
        }
        "toolResultEpoch" => {
            let OfThread { thread_id } = read(prefix, method, payload)?;
            Ok(json!(sessions.tool_result_epoch(&thread_id)))
        }
        "recordToolResult" => {
            let result: ToolResult = read(prefix, method, payload)?;
            sessions.record_tool_result(
                &result.thread_id,
                &result.tool_name,
                &result.input,
                &result.output,
                result.provider_session_id.as_deref(),
                result.epoch,
            );
            Ok(Value::Null)
        }
        _ => Err(invalid(prefix, method)),
    }
}

pub fn routes(router: Router) -> Router {
    METHODS.into_iter().fold(router, |router, method| {
        router.unary(&format!("{PREFIX}{method}"), move |payload, _| {
            let told = run::running()
                .map_err(|error| Failure::Die(json!(error)))
                .and_then(|threads| tell(&threads.mcp_sessions, PREFIX, method, payload));
            std::future::ready(told).boxed()
        })
    })
}

#[cfg(test)]
#[path = "node_mcp_sessions_tests.rs"]
mod tests;
