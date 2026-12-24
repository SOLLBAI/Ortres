#![allow(dead_code)]
//! Port of packages/provider-opencode/src/server/gateway.ts 159 lines
//! Declarations: OPENCODE_GATEWAY_TOKEN_ENV, openCodeGatewayProviderId, parseConfigObject, withOpenCodeGateway, OpenCodeGatewaySource, unmanagedOpenCodeGatewaySource, makeOpenCodeGatewaySource, openCodeGatewayStatusNote

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value};

use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::server_mcp_session::McpProviderSessionConfig;

pub const OPENCODE_GATEWAY_TOKEN_ENV: &str = "T3_INFERENCE_TOKEN";

pub fn open_code_gateway_provider_id(server_id: &str) -> String {
    format!("t3-{server_id}")
}

pub fn parse_config_object(content: &str) -> Option<Map<String, Value>> {
    let parsed: Value = serde_json::from_str(content).ok()?;
    match parsed {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct InferenceModel {
    pub id: String,
    pub reasoning_efforts: Option<Vec<String>>,
    pub images: Option<bool>,
    pub context_window: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ManagedServer {
    pub server_id: String,
    pub display_name: String,
    pub models: Vec<InferenceModel>,
}

#[derive(Debug, Clone)]
pub struct ManagedServerCredential {
    pub token: String,
    pub base_url: String,
}

#[derive(Debug, Clone)]
pub struct ManagedServerAndCredential {
    pub server: ManagedServer,
    pub credential: ManagedServerCredential,
}

pub fn with_open_code_gateway(
    mut environment: HashMap<String, String>,
    gateway: Option<&ManagedServerAndCredential>,
) -> HashMap<String, String> {
    let gateway = match gateway {
        Some(g) => g,
        None => return environment,
    };
    let content = environment
        .get("OPENCODE_CONFIG_CONTENT")
        .cloned()
        .unwrap_or_else(|| "{}".to_string());
    let overlay = match parse_config_object(&content) {
        Some(m) => m,
        None => return environment,
    };
    let providers = overlay
        .get("provider")
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();

    let mut models_map = Map::new();
    for model in &gateway.server.models {
        let mut model_obj = Map::new();
        model_obj.insert("name".to_string(), Value::String(model.id.clone()));
        if let Some(efforts) = &model.reasoning_efforts
            && !efforts.is_empty()
        {
            model_obj.insert("reasoning".to_string(), Value::Bool(true));
        }
        let images = model.images.unwrap_or(true);
        if images {
            model_obj.insert("attachment".to_string(), Value::Bool(true));
            let mut modalities = Map::new();
            modalities.insert(
                "input".to_string(),
                Value::Array(vec![
                    Value::String("text".to_string()),
                    Value::String("image".to_string()),
                ]),
            );
            modalities.insert(
                "output".to_string(),
                Value::Array(vec![Value::String("text".to_string())]),
            );
            model_obj.insert("modalities".to_string(), Value::Object(modalities));
        }
        if let Some(ctx) = model.context_window {
            let mut limit = Map::new();
            limit.insert("context".to_string(), Value::Number(ctx.into()));
            let output = std::cmp::min(model.max_output_tokens.unwrap_or(ctx), ctx);
            limit.insert("output".to_string(), Value::Number(output.into()));
            model_obj.insert("limit".to_string(), Value::Object(limit));
        }
        models_map.insert(model.id.clone(), Value::Object(model_obj));
    }

    let provider_id = open_code_gateway_provider_id(&gateway.server.server_id);
    let mut provider_entry = Map::new();
    provider_entry.insert(
        "npm".to_string(),
        Value::String("@ai-sdk/openai-compatible".to_string()),
    );
    provider_entry.insert(
        "name".to_string(),
        Value::String(format!("{} (T3)", gateway.server.display_name)),
    );
    let mut options = Map::new();
    options.insert(
        "baseURL".to_string(),
        Value::String(gateway.credential.base_url.clone()),
    );
    options.insert(
        "apiKey".to_string(),
        Value::String(format!("{{env:{}}}", OPENCODE_GATEWAY_TOKEN_ENV)),
    );
    provider_entry.insert("options".to_string(), Value::Object(options));
    provider_entry.insert("models".to_string(), Value::Object(models_map));

    let mut new_providers = Map::new();
    for (k, v) in providers {
        new_providers.insert(k, v);
    }
    new_providers.insert(provider_id, Value::Object(provider_entry));

    let mut new_overlay = Map::new();
    for (k, v) in overlay {
        if k != "provider" {
            new_overlay.insert(k, v);
        }
    }
    new_overlay.insert("provider".to_string(), Value::Object(new_providers));

    environment.insert(
        OPENCODE_GATEWAY_TOKEN_ENV.to_string(),
        gateway.credential.token.clone(),
    );
    environment.insert(
        "OPENCODE_CONFIG_CONTENT".to_string(),
        Value::Object(new_overlay).to_string(),
    );
    environment
}

#[derive(Debug, Clone)]
pub struct ManagedServerResolution {
    pub managed: bool,
    pub reason: Option<String>,
    pub server: ManagedServer,
}

/// The environment of a server process, and what gives its credential back once it stopped.
pub type ProcessGateway = (ProcessEnv, Box<dyn Fn() + Send + Sync>);

/// `threadOf`: the T3 thread of a harness session.
pub type ThreadOfSessionFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// `OpenCodeGatewaySource`.
pub trait OpenCodeGatewaySource: Send + Sync {
    /// `None` when the instance is not linked to an inference server.
    fn resolution(&self) -> BoxFuture<'static, Option<ManagedServerResolution>>;
    /// For an OpenCode server process T3 starts: one credential per process, attributed to the
    /// instance. The gateway attributes a request to a thread only through the session id
    /// OpenCode 2 sends, which the adapter maps while it tracks the thread.
    fn for_process(&self, environment: ProcessEnv) -> BoxFuture<'static, ProcessGateway>;
    /// Changes when the managed server or its models do, so an idle shared process is restarted.
    fn process_key(&self) -> BoxFuture<'static, String>;
    /// A process serving one thread uses the credential minted with that thread's MCP session.
    fn for_session(
        &self,
        environment: ProcessEnv,
        mcp_session: Option<McpProviderSessionConfig>,
    ) -> BoxFuture<'static, ProcessEnv>;
    /// Attributes a shared process's requests by the session id they name, until the returned
    /// function runs.
    fn attribute_sessions(
        &self,
        thread_of: ThreadOfSessionFn,
    ) -> BoxFuture<'static, Box<dyn FnOnce() + Send>>;
}

/// `unmanagedOpenCodeGatewaySource`.
pub struct UnmanagedOpenCodeGatewaySource;

impl OpenCodeGatewaySource for UnmanagedOpenCodeGatewaySource {
    fn resolution(&self) -> BoxFuture<'static, Option<ManagedServerResolution>> {
        Box::pin(async { None })
    }

    fn for_process(&self, environment: ProcessEnv) -> BoxFuture<'static, ProcessGateway> {
        let release: Box<dyn Fn() + Send + Sync> = Box::new(|| {});
        Box::pin(async move { (environment, release) })
    }

    fn process_key(&self) -> BoxFuture<'static, String> {
        Box::pin(async { String::new() })
    }

    fn for_session(
        &self,
        environment: ProcessEnv,
        _mcp_session: Option<McpProviderSessionConfig>,
    ) -> BoxFuture<'static, ProcessEnv> {
        Box::pin(async move { environment })
    }

    fn attribute_sessions(
        &self,
        _thread_of: ThreadOfSessionFn,
    ) -> BoxFuture<'static, Box<dyn FnOnce() + Send>> {
        let release: Box<dyn FnOnce() + Send> = Box::new(|| {});
        Box::pin(async move { release })
    }
}

pub fn open_code_gateway_status_note(
    resolution: Option<&ManagedServerResolution>,
    external_server: bool,
) -> Option<String> {
    let resolution = resolution?;
    if external_server {
        return Some(
            "Ortres manages the linked inference server only for OpenCode servers it starts; clear the server URL to use it."
                .to_string(),
        );
    }
    if !resolution.managed {
        return Some(format!(
            "{} OpenCode runs unmanaged.",
            resolution.reason.as_deref().unwrap_or("")
        ));
    }
    let models_len = resolution.server.models.len();
    Some(format!(
        "Ortres manages {} with {} model{}.",
        open_code_gateway_provider_id(&resolution.server.server_id),
        models_len,
        if models_len == 1 { "" } else { "s" }
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn open_code_gateway_provider_id_prefixes_t3() {
        assert_eq!(open_code_gateway_provider_id("my-server"), "t3-my-server");
    }

    #[test]
    fn parse_config_object_valid_and_invalid() {
        assert!(parse_config_object("{}").is_some());
        assert!(parse_config_object(r#"{"a":1}"#).is_some());
        assert!(parse_config_object("[]").is_none());
        assert!(parse_config_object("not json").is_none());
        assert!(parse_config_object("null").is_none());
    }

    #[test]
    fn with_open_code_gateway_returns_env_unchanged_when_no_gateway() {
        let mut env = HashMap::new();
        env.insert("FOO".to_string(), "bar".to_string());
        let result = with_open_code_gateway(env.clone(), None);
        assert_eq!(result, env);
    }

    #[test]
    fn with_open_code_gateway_returns_env_unchanged_when_overlay_unparsable() {
        let mut env = HashMap::new();
        env.insert(
            "OPENCODE_CONFIG_CONTENT".to_string(),
            "not json".to_string(),
        );
        let gw = ManagedServerAndCredential {
            server: ManagedServer {
                server_id: "s1".to_string(),
                display_name: "Server 1".to_string(),
                models: vec![],
            },
            credential: ManagedServerCredential {
                token: "tok".to_string(),
                base_url: "https://example.com".to_string(),
            },
        };
        let result = with_open_code_gateway(env.clone(), Some(&gw));
        assert_eq!(result, env);
    }

    #[test]
    fn with_open_code_gateway_adds_token_and_provider() {
        let env = HashMap::new();
        let gw = ManagedServerAndCredential {
            server: ManagedServer {
                server_id: "srv1".to_string(),
                display_name: "My Server".to_string(),
                models: vec![InferenceModel {
                    id: "model-a".to_string(),
                    reasoning_efforts: Some(vec!["high".to_string()]),
                    images: Some(true),
                    context_window: Some(10000),
                    max_output_tokens: Some(2000),
                }],
            },
            credential: ManagedServerCredential {
                token: "secret-token".to_string(),
                base_url: "https://gateway.example.com".to_string(),
            },
        };
        let result = with_open_code_gateway(env, Some(&gw));
        assert_eq!(
            result.get(OPENCODE_GATEWAY_TOKEN_ENV).unwrap(),
            "secret-token"
        );
        let content = result.get("OPENCODE_CONFIG_CONTENT").unwrap();
        let parsed: Value = serde_json::from_str(content).unwrap();
        let provider = &parsed["provider"]["t3-srv1"];
        assert_eq!(provider["npm"], "@ai-sdk/openai-compatible");
        assert_eq!(provider["name"], "My Server (T3)");
        assert_eq!(
            provider["options"]["baseURL"],
            "https://gateway.example.com"
        );
        assert_eq!(provider["models"]["model-a"]["reasoning"], true);
        assert_eq!(provider["models"]["model-a"]["attachment"], true);
        assert_eq!(provider["models"]["model-a"]["limit"]["context"], 10000);
        assert_eq!(provider["models"]["model-a"]["limit"]["output"], 2000);
    }

    #[test]
    fn status_note_cases() {
        assert_eq!(open_code_gateway_status_note(None, false), None);
        let res_unmanaged = ManagedServerResolution {
            managed: false,
            reason: Some("Reason".to_string()),
            server: ManagedServer {
                server_id: "s".to_string(),
                display_name: "d".to_string(),
                models: vec![],
            },
        };
        assert_eq!(
            open_code_gateway_status_note(Some(&res_unmanaged), false).unwrap(),
            "Reason OpenCode runs unmanaged."
        );
        let res_managed = ManagedServerResolution {
            managed: true,
            reason: None,
            server: ManagedServer {
                server_id: "s1".to_string(),
                display_name: "d".to_string(),
                models: vec![
                    InferenceModel {
                        id: "m1".to_string(),
                        reasoning_efforts: None,
                        images: None,
                        context_window: None,
                        max_output_tokens: None,
                    },
                    InferenceModel {
                        id: "m2".to_string(),
                        reasoning_efforts: None,
                        images: None,
                        context_window: None,
                        max_output_tokens: None,
                    },
                ],
            },
        };
        assert_eq!(
            open_code_gateway_status_note(Some(&res_managed), false).unwrap(),
            "Ortres manages t3-s1 with 2 models."
        );
        assert!(
            open_code_gateway_status_note(Some(&res_managed), true)
                .unwrap()
                .contains("Ortres manages the linked inference server only for OpenCode")
        );
    }
}
