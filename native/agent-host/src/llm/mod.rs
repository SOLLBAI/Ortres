//! LLM clients: OpenAI-compatible streaming chat completions and Anthropic
//! Messages, both over one shared `reqwest` client (HTTP/2 where the server
//! offers it). Each call streams [`StreamEvent`]s to a callback.

mod anthropic;
mod openai;
mod sse;

use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{LlmConfig, ProviderKind, redact};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallReq {
    pub id: String,
    pub name: String,
    /// Raw JSON arguments, as the model produced them.
    pub arguments: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    Tool,
}

/// Provider-neutral history entry. The system prompt is not part of history.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallReq>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Message {
            role: Role::User,
            content: text.into(),
            tool_calls: vec![],
            tool_call_id: None,
        }
    }
    pub fn assistant(text: impl Into<String>, tool_calls: Vec<ToolCallReq>) -> Self {
        Message {
            role: Role::Assistant,
            content: text.into(),
            tool_calls,
            tool_call_id: None,
        }
    }
    pub fn tool(id: impl Into<String>, text: impl Into<String>) -> Self {
        Message {
            role: Role::Tool,
            content: text.into(),
            tool_calls: vec![],
            tool_call_id: Some(id.into()),
        }
    }
    /// Rough token estimate (4 bytes per token) used for the compaction threshold.
    pub fn estimated_tokens(&self) -> usize {
        let calls: usize = self
            .tool_calls
            .iter()
            .map(|c| c.name.len() + c.arguments.len())
            .sum();
        (self.content.len() + calls) / 4 + 4
    }
}

#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Text(String),
    ToolCall(ToolCallReq),
    Usage { input: u64, output: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Finish {
    Stop,
    ToolCalls,
    Length,
    Other,
}

pub struct ChatRequest<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
}

/// One process-wide HTTP client: connection pools, TLS sessions and HTTP/2
/// streams are shared by every session.
pub fn http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        #[allow(deprecated)] // ring keeps the build free of cmake/NASM for xwin cross builds
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(60))
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Duration::from_secs(30))
            .tcp_nodelay(true)
            .build()
            .expect("reqwest client")
    })
}

#[derive(Debug)]
pub struct LlmError(pub String);

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for LlmError {}

/// Stream one completion. `on_event` is called for every text delta, finished
/// tool call and usage report, in order.
pub async fn stream_chat(
    cfg: &LlmConfig,
    req: ChatRequest<'_>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> Result<Finish, LlmError> {
    let res = match cfg.provider {
        ProviderKind::OpenAi => openai::stream(http_client(), cfg, &req, on_event).await,
        ProviderKind::Anthropic => anthropic::stream(http_client(), cfg, &req, on_event).await,
    };
    res.map_err(|e| LlmError(redact(&format!("{e:#}"), cfg.api_key.as_deref())))
}

/// Non-streaming convenience used for compaction summaries.
pub async fn complete_text(cfg: &LlmConfig, req: ChatRequest<'_>) -> Result<String, LlmError> {
    let mut out = String::new();
    stream_chat(cfg, req, &mut |ev| {
        if let StreamEvent::Text(t) = ev {
            out.push_str(&t);
        }
    })
    .await?;
    Ok(out)
}

pub(crate) async fn check_status(resp: reqwest::Response) -> anyhow::Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    let body: String = body.chars().take(800).collect();
    anyhow::bail!("LLM request failed with HTTP {status}: {body}")
}
