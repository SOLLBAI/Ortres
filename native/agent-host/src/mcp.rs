//! Per-session MCP servers (streamable HTTP, bearer token) through the `rmcp`
//! client. Tools are exposed to the model as `mcp__<server>__<tool>`.

use std::collections::HashMap;
use std::sync::Arc;

use agent_client_protocol::v1::schema::McpServer;
use rmcp::ServiceExt;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::Value;

use crate::llm::{ToolSpec, http_client};

type Client = RunningService<RoleClient, ()>;

pub struct McpToolset {
    /// The full tool list for this configuration, including the built-in tools.
    pub specs: Vec<ToolSpec>,
    /// exposed name -> (server, tool)
    pub routes: HashMap<String, (String, String)>,
}

pub struct McpServers {
    clients: HashMap<String, Client>,
    routes: Arc<HashMap<String, (String, String)>>,
    pub specs: Arc<Vec<ToolSpec>>,
    pub errors: Vec<String>,
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl McpServers {
    pub fn empty() -> Self {
        McpServers {
            clients: HashMap::new(),
            routes: Arc::new(HashMap::new()),
            specs: Arc::new(vec![]),
            errors: vec![],
        }
    }

    /// Connect to every HTTP server. Failures are collected, not fatal; stdio
    /// and SSE servers are reported as unsupported. With a cached toolset the
    /// tool schemas and routes are reused instead of listing every tool again.
    pub async fn connect(
        servers: &[McpServer],
        cached: Option<Arc<McpToolset>>,
    ) -> (Self, Option<Arc<McpToolset>>) {
        let mut me = Self::empty();
        if let Some(cached) = &cached {
            me.routes = Arc::new(cached.routes.clone());
            me.specs = Arc::new(cached.specs.clone());
        }
        let mut specs = Vec::new();
        let mut routes = HashMap::new();
        for s in servers {
            let McpServer::Http(h) = s else {
                me.errors
                    .push("only HTTP MCP servers are supported by m3-native".into());
                continue;
            };
            let mut cfg = StreamableHttpClientTransportConfig::with_uri(h.url.clone());
            let mut custom = HashMap::new();
            for hd in &h.headers {
                if hd.name.eq_ignore_ascii_case("authorization") {
                    let v = hd.value.trim();
                    let token = v
                        .strip_prefix("Bearer ")
                        .or_else(|| v.strip_prefix("bearer "))
                        .unwrap_or(v);
                    cfg = cfg.auth_header(token.to_string());
                } else if let (Ok(n), Ok(v)) = (
                    reqwest::header::HeaderName::from_bytes(hd.name.as_bytes()),
                    reqwest::header::HeaderValue::from_str(&hd.value),
                ) {
                    custom.insert(n, v);
                }
            }
            if !custom.is_empty() {
                cfg = cfg.custom_headers(custom);
            }
            let transport = StreamableHttpClientTransport::with_client(http_client().clone(), cfg);
            let client = match ().serve(transport).await {
                Ok(c) => c,
                Err(e) => {
                    me.errors
                        .push(format!("MCP server '{}' failed to start: {e}", h.name));
                    continue;
                }
            };
            if cached.is_none() {
                match client.list_all_tools().await {
                    Ok(tools) => {
                        let server = sanitize(&h.name);
                        for t in tools {
                            let exposed = format!("mcp__{server}__{}", sanitize(&t.name));
                            specs.push(ToolSpec {
                                name: exposed.clone(),
                                description: t.description.as_deref().unwrap_or("").to_string(),
                                parameters: Value::Object((*t.input_schema).clone()),
                            });
                            routes.insert(exposed, (h.name.clone(), t.name.to_string()));
                        }
                    }
                    Err(e) => me
                        .errors
                        .push(format!("MCP server '{}' tools/list failed: {e}", h.name)),
                }
            }
            me.clients.insert(h.name.clone(), client);
        }
        if cached.is_none() {
            me.specs = Arc::new(specs.clone());
            me.routes = Arc::new(routes.clone());
            return (me, Some(Arc::new(McpToolset { specs, routes })));
        }
        (me, None)
    }
    pub fn handles(&self, name: &str) -> bool {
        self.routes.contains_key(name)
    }

    pub async fn call(&self, name: &str, args: &str) -> Result<String, String> {
        let (server, tool) = self
            .routes
            .get(name)
            .ok_or_else(|| format!("unknown MCP tool {name}"))?;
        let client = self
            .clients
            .get(server)
            .ok_or_else(|| format!("MCP server {server} not connected"))?;
        let mut params = CallToolRequestParams::new(tool.clone());
        match serde_json::from_str::<Value>(if args.trim().is_empty() { "{}" } else { args }) {
            Ok(Value::Object(o)) => params = params.with_arguments(o),
            Ok(_) => {}
            Err(e) => return Err(format!("invalid arguments: {e}")),
        }
        let res = client
            .call_tool(params)
            .await
            .map_err(|e| format!("MCP call failed: {e}"))?;
        let v = serde_json::to_value(&res).unwrap_or(Value::Null);
        let mut text = String::new();
        if let Some(items) = v["content"].as_array() {
            for item in items {
                if let Some(t) = item["text"].as_str() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(t);
                } else {
                    text.push_str(&item.to_string());
                }
            }
        }
        if text.is_empty()
            && let Some(sc) = v.get("structuredContent")
        {
            text = sc.to_string();
        }
        if v["isError"].as_bool().unwrap_or(false) {
            Err(text)
        } else {
            Ok(text)
        }
    }

    pub async fn shutdown(self) {
        for (_, c) in self.clients {
            let _ = c.cancel().await;
        }
    }
}
