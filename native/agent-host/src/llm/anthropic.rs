//! Anthropic Messages API streaming with tool use.

use serde_json::{Value, json};

use super::{ChatRequest, Finish, Role, StreamEvent, ToolCallReq, check_status, sse};
use crate::config::LlmConfig;

pub fn build_body(cfg: &LlmConfig, req: &ChatRequest<'_>) -> Value {
    let mut messages: Vec<Value> = Vec::with_capacity(req.messages.len());
    for m in req.messages {
        match m.role {
            Role::User => messages
                .push(json!({"role": "user", "content": [{"type": "text", "text": m.content}]})),
            Role::Assistant => {
                let mut content: Vec<Value> = Vec::new();
                if !m.content.is_empty() {
                    content.push(json!({"type": "text", "text": m.content}));
                }
                for c in &m.tool_calls {
                    let input: Value =
                        serde_json::from_str(&c.arguments).unwrap_or_else(|_| json!({}));
                    content.push(
                        json!({"type": "tool_use", "id": c.id, "name": c.name, "input": input}),
                    );
                }
                if content.is_empty() {
                    content.push(json!({"type": "text", "text": "(no output)"}));
                }
                messages.push(json!({"role": "assistant", "content": content}));
            }
            Role::Tool => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                    "content": m.content,
                });
                // Consecutive tool results belong in one user turn.
                let merged = match messages.last_mut() {
                    Some(last)
                        if last["role"] == "user"
                            && last["content"]
                                .as_array()
                                .is_some_and(|a| a.iter().all(|b| b["type"] == "tool_result")) =>
                    {
                        last["content"].as_array_mut().unwrap().push(block.clone());
                        true
                    }
                    _ => false,
                };
                if !merged {
                    messages.push(json!({"role": "user", "content": [block]}));
                }
            }
        }
    }
    let mut body = json!({
        "model": cfg.model,
        "max_tokens": cfg.max_tokens,
        "system": req.system,
        "messages": messages,
        "stream": true,
    });
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters}))
            .collect();
    }
    body
}

pub async fn stream(
    client: &reqwest::Client,
    cfg: &LlmConfig,
    req: &ChatRequest<'_>,
    on_event: &mut (dyn FnMut(StreamEvent) + Send),
) -> anyhow::Result<Finish> {
    let base = cfg.base_url.trim_end_matches('/');
    let url = if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    };
    let mut rb = client
        .post(url)
        .header("anthropic-version", "2023-06-01")
        .json(&build_body(cfg, req));
    if let Some(key) = &cfg.api_key {
        rb = rb.header("x-api-key", key);
    }
    let resp = check_status(rb.send().await?).await?;
    // index -> (id, name, partial json)
    let mut blocks: Vec<Option<(String, String, String)>> = Vec::new();
    let mut finish = Finish::Other;
    let mut input_tokens = 0u64;
    sse::for_each_event(resp, |ev| {
        let v: Value = match serde_json::from_str(&ev.data) {
            Ok(v) => v,
            Err(_) => return Ok(true),
        };
        match v["type"].as_str().unwrap_or_default() {
            "message_start" => {
                input_tokens = v["message"]["usage"]["input_tokens"].as_u64().unwrap_or(0);
            }
            "content_block_start" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                while blocks.len() <= idx {
                    blocks.push(None);
                }
                let cb = &v["content_block"];
                if cb["type"] == "tool_use" {
                    blocks[idx] = Some((
                        cb["id"].as_str().unwrap_or_default().to_string(),
                        cb["name"].as_str().unwrap_or_default().to_string(),
                        String::new(),
                    ));
                } else if let Some(t) = cb["text"].as_str().filter(|t| !t.is_empty()) {
                    on_event(StreamEvent::Text(t.to_string()));
                }
            }
            "content_block_delta" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                let d = &v["delta"];
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        if let Some(t) = d["text"].as_str() {
                            on_event(StreamEvent::Text(t.to_string()));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(Some(b)) = blocks.get_mut(idx) {
                            b.2.push_str(d["partial_json"].as_str().unwrap_or_default());
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                if let Some(slot) = blocks.get_mut(idx)
                    && let Some((id, name, args)) = slot.take()
                {
                    let arguments = if args.trim().is_empty() {
                        "{}".to_string()
                    } else {
                        args
                    };
                    on_event(StreamEvent::ToolCall(ToolCallReq {
                        id,
                        name,
                        arguments,
                    }));
                }
            }
            "message_delta" => {
                if let Some(sr) = v["delta"]["stop_reason"].as_str() {
                    finish = match sr {
                        "end_turn" | "stop_sequence" => Finish::Stop,
                        "tool_use" => Finish::ToolCalls,
                        "max_tokens" => Finish::Length,
                        _ => Finish::Other,
                    };
                }
                if let Some(out) = v["usage"]["output_tokens"].as_u64() {
                    on_event(StreamEvent::Usage {
                        input: input_tokens,
                        output: out,
                    });
                }
            }
            "message_stop" => return Ok(false),
            "error" => anyhow::bail!("LLM stream error: {}", v["error"]),
            _ => {}
        }
        Ok(true)
    })
    .await?;
    Ok(finish)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderKind;
    use crate::llm::{Message, ToolCallReq};

    #[test]
    fn tool_results_merge_into_one_user_turn() {
        let cfg = LlmConfig {
            provider: ProviderKind::Anthropic,
            base_url: "x".into(),
            model: "m".into(),
            api_key: None,
            max_tokens: 10,
        };
        let msgs = vec![
            Message::user("hi"),
            Message::assistant(
                "",
                vec![
                    ToolCallReq {
                        id: "a".into(),
                        name: "read".into(),
                        arguments: "{}".into(),
                    },
                    ToolCallReq {
                        id: "b".into(),
                        name: "list".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            Message::tool("a", "1"),
            Message::tool("b", "2"),
        ];
        let body = build_body(
            &cfg,
            &ChatRequest {
                system: "s",
                messages: &msgs,
                tools: &[],
            },
        );
        let m = body["messages"].as_array().unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m[2]["content"].as_array().unwrap().len(), 2);
    }
}
