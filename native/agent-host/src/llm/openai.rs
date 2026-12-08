//! OpenAI-compatible `/chat/completions` streaming with tool calls.

use serde_json::{Value, json};

use super::{ChatRequest, Finish, Role, StreamEvent, ToolCallReq, check_status, sse};
use crate::config::LlmConfig;

pub fn build_body(cfg: &LlmConfig, req: &ChatRequest<'_>) -> Value {
    let mut messages = Vec::with_capacity(req.messages.len() + 1);
    messages.push(json!({"role": "system", "content": req.system}));
    for m in req.messages {
        match m.role {
            Role::User => messages.push(json!({"role": "user", "content": m.content})),
            Role::Assistant => {
                let mut v = json!({"role": "assistant", "content": if m.content.is_empty() { Value::Null } else { Value::String(m.content.clone()) }});
                if !m.tool_calls.is_empty() {
                    v["tool_calls"] = m
                        .tool_calls
                        .iter()
                        .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.arguments}}))
                        .collect();
                }
                messages.push(v);
            }
            Role::Tool => messages.push(json!({
                "role": "tool",
                "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content,
            })),
        }
    }
    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_tokens": cfg.max_tokens,
    });
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
            .collect();
    }
    body
}

#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}

pub async fn stream(
    client: &reqwest::Client,
    cfg: &LlmConfig,
    req: &ChatRequest<'_>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> anyhow::Result<Finish> {
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let mut rb = client.post(url).json(&build_body(cfg, req));
    if let Some(key) = &cfg.api_key {
        rb = rb.bearer_auth(key);
    }
    let resp = check_status(rb.send().await?).await?;
    let mut calls: Vec<PendingCall> = Vec::new();
    let mut finish = Finish::Other;
    sse::for_each_event(resp, |ev| {
        if ev.data == "[DONE]" {
            return Ok(false);
        }
        let v: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(_) => return Ok(true),
        };
        if let Some(err) = v.get("error") {
            anyhow::bail!("LLM stream error: {err}");
        }
        if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
            on_event(StreamEvent::Usage {
                input: u["prompt_tokens"].as_u64().unwrap_or(0),
                output: u["completion_tokens"].as_u64().unwrap_or(0),
            });
        }
        let Some(choice) = v["choices"].get(0) else {
            return Ok(true);
        };
        let delta = &choice["delta"];
        if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
            on_event(StreamEvent::Text(t.to_string()));
        }
        if let Some(tcs) = delta["tool_calls"].as_array() {
            for tc in tcs {
                let idx = tc["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
                while calls.len() <= idx {
                    calls.push(PendingCall::default());
                }
                let c = &mut calls[idx];
                if let Some(id) = tc["id"].as_str() {
                    c.id.push_str(id);
                }
                if let Some(n) = tc["function"]["name"].as_str() {
                    c.name.push_str(n);
                }
                if let Some(a) = tc["function"]["arguments"].as_str() {
                    c.arguments.push_str(a);
                }
            }
        }
        if let Some(fr) = choice["finish_reason"].as_str() {
            finish = match fr {
                "stop" => Finish::Stop,
                "tool_calls" | "function_call" => Finish::ToolCalls,
                "length" => Finish::Length,
                _ => Finish::Other,
            };
        }
        Ok(true)
    })
    .await?;
    let had_calls = !calls.is_empty();
    for (i, c) in calls.into_iter().enumerate() {
        if c.name.is_empty() {
            continue;
        }
        let id = if c.id.is_empty() {
            format!("call_{i}")
        } else {
            c.id
        };
        let arguments = if c.arguments.trim().is_empty() {
            "{}".to_string()
        } else {
            c.arguments
        };
        on_event(StreamEvent::ToolCall(ToolCallReq {
            id,
            name: c.name,
            arguments,
        }));
    }
    if had_calls {
        finish = Finish::ToolCalls;
    }
    Ok(finish)
}
