#![allow(dead_code)]
//! Port of packages/provider-opencode/src/server/gateway.ts 159 lines
//! Declarations: OPENCODE_GATEWAY_TOKEN_ENV, openCodeGatewayProviderId, parseConfigObject, withOpenCodeGateway, OpenCodeGatewaySource, unmanagedOpenCodeGatewaySource, makeOpenCodeGatewaySource, openCodeGatewayStatusNote

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::provider_core::server_inference_gateway::ManagedServerCredential;
pub use crate::provider_core::server_inference_gateway::ManagedServerResolution;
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

/// Adds `t3-<serverId>` to the OPENCODE_CONFIG_CONTENT overlay, keeping the user's overlay.
/// OpenCode merges it over its config files; 2.x still reads this `provider` shape.
pub fn with_open_code_gateway(
    mut environment: ProcessEnv,
    gateway: Option<&ManagedServerCredential>,
) -> ProcessEnv {
    let Some(ManagedServerCredential { server, credential }) = gateway else {
        return environment;
    };
    let content = environment
        .get("OPENCODE_CONFIG_CONTENT")
        .and_then(Option::as_deref);
    // An overlay T3 cannot parse stays the user's; OpenCode then runs unmanaged.
    let Some(mut overlay) = parse_config_object(content.unwrap_or("{}")) else {
        return environment;
    };
    let mut providers = match overlay.get("provider") {
        Some(Value::Object(providers)) => providers.clone(),
        // `{ ...array }` keeps the items under their index.
        Some(Value::Array(items)) => (0..)
            .zip(items)
            .map(|(index, item): (usize, _)| (index.to_string(), item.clone()))
            .collect(),
        _ => Map::new(),
    };
    let models: Map<String, Value> = server
        .models
        .iter()
        .map(|model| {
            let mut entry = json!({ "name": model.id });
            let efforts = model.reasoning_efforts.as_ref();
            if efforts.is_some_and(|efforts| !efforts.is_empty()) {
                entry["reasoning"] = json!(true);
            }
            if model.images != Some(false) {
                entry["attachment"] = json!(true);
                entry["modalities"] = json!({ "input": ["text", "image"], "output": ["text"] });
            }
            if let Some(context) = model.context_window {
                let output = model.max_output_tokens.unwrap_or(context).min(context);
                entry["limit"] = json!({ "context": context, "output": output });
            }
            (model.id.clone(), entry)
        })
        .collect();
    providers.insert(
        open_code_gateway_provider_id(&server.server_id),
        json!({
            "npm": "@ai-sdk/openai-compatible",
            "name": format!("{} (T3)", server.display_name),
            "options": {
                "baseURL": credential.base_url,
                "apiKey": format!("{{env:{OPENCODE_GATEWAY_TOKEN_ENV}}}"),
            },
            "models": models,
        }),
    );
    overlay.insert("provider".to_string(), Value::Object(providers));
    environment.insert(
        OPENCODE_GATEWAY_TOKEN_ENV.to_string(),
        Some(credential.token.clone()),
    );
    environment.insert(
        "OPENCODE_CONFIG_CONTENT".to_string(),
        Some(Value::Object(overlay).to_string()),
    );
    environment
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
    let server = match resolution {
        ManagedServerResolution::Unmanaged { reason, .. } => {
            return Some(format!("{reason} OpenCode runs unmanaged."));
        }
        ManagedServerResolution::Managed { server } => server,
    };
    let count = server.models.len();
    Some(format!(
        "Ortres manages {} with {count} model{}.",
        open_code_gateway_provider_id(&server.server_id),
        if count == 1 { "" } else { "s" }
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(in crate::provider_opencode) mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_core::server_inference_gateway::{
        ManagedInferenceModel, ManagedInferenceServer,
    };
    use crate::server_mcp_session::InferenceGatewayCredential;

    pub fn server() -> ManagedInferenceServer {
        let model = |id: &str| ManagedInferenceModel {
            id: id.to_owned(),
            context_window: None,
            max_output_tokens: None,
            reasoning_efforts: None,
            images: Some(false),
        };
        ManagedInferenceServer {
            server_id: "rtx".to_owned(),
            display_name: "rtx".to_owned(),
            models: vec![
                ManagedInferenceModel {
                    context_window: Some(813_056),
                    max_output_tokens: Some(32_768),
                    reasoning_efforts: Some(vec!["high".to_owned()]),
                    images: Some(true),
                    ..model("GLM-5.3-Flash")
                },
                model("tiny"),
            ],
        }
    }

    pub fn credential(token: &str) -> InferenceGatewayCredential {
        InferenceGatewayCredential {
            server_id: "rtx".to_owned(),
            base_url: "http://t3/inference/rtx/v1".to_owned(),
            token: token.to_owned(),
        }
    }

    #[test]
    fn parse_config_object_valid_and_invalid() {
        assert!(parse_config_object("{}").is_some());
        assert!(parse_config_object(r#"{"a":1}"#).is_some());
        assert!(parse_config_object("[]").is_none());
        assert!(parse_config_object("not json").is_none());
        assert!(parse_config_object("null").is_none());
    }

    // gateway.test.ts:32
    #[test]
    fn adds_the_managed_provider_to_the_users_config_overlay_without_writing_the_token_into_it() {
        let gateway = ManagedServerCredential {
            server: server(),
            credential: credential("secret"),
        };
        let overlay = json!({
            "model": "local/glm",
            "provider": { "local": { "npm": "@ai-sdk/openai-compatible" } },
        });
        let environment = ProcessEnv::from([
            ("PATH".to_owned(), Some("/bin".to_owned())),
            (
                "OPENCODE_CONFIG_CONTENT".to_owned(),
                Some(overlay.to_string()),
            ),
        ]);
        assert_eq!(
            with_open_code_gateway(environment.clone(), None),
            environment
        );
        let environment = with_open_code_gateway(environment, Some(&gateway));
        let value = |name: &str| environment[name].as_deref().unwrap();
        assert_eq!(value("PATH"), "/bin");
        assert_eq!(value(OPENCODE_GATEWAY_TOKEN_ENV), "secret");
        let content = value("OPENCODE_CONFIG_CONTENT");
        assert!(!content.contains("secret"));
        assert_eq!(
            serde_json::from_str::<Value>(content).unwrap(),
            json!({
                "model": "local/glm",
                "provider": {
                    "local": { "npm": "@ai-sdk/openai-compatible" },
                    "t3-rtx": {
                        "npm": "@ai-sdk/openai-compatible",
                        "name": "rtx (T3)",
                        "options": {
                            "baseURL": "http://t3/inference/rtx/v1",
                            "apiKey": "{env:T3_INFERENCE_TOKEN}",
                        },
                        "models": {
                            "GLM-5.3-Flash": {
                                "name": "GLM-5.3-Flash",
                                "reasoning": true,
                                "attachment": true,
                                "modalities": { "input": ["text", "image"], "output": ["text"] },
                                "limit": { "context": 813_056, "output": 32_768 },
                            },
                            "tiny": { "name": "tiny" },
                        },
                    },
                },
            })
        );

        let unparseable = ProcessEnv::from([(
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            Some("{ // jsonc".to_owned()),
        )]);
        assert_eq!(
            with_open_code_gateway(unparseable.clone(), Some(&gateway)),
            unparseable
        );
    }

    // gateway.test.ts:131
    #[test]
    fn the_status_says_what_t3_manages_or_why_not() {
        let managed = ManagedServerResolution::Managed { server: server() };
        let unmanaged = ManagedServerResolution::Unmanaged {
            reason: "No Chat API.".to_owned(),
            local: None,
        };
        assert_eq!(open_code_gateway_status_note(None, false), None);
        assert_eq!(
            open_code_gateway_status_note(Some(&managed), false).unwrap(),
            "Ortres manages t3-rtx with 2 models."
        );
        assert_eq!(
            open_code_gateway_status_note(Some(&unmanaged), false).unwrap(),
            "No Chat API. OpenCode runs unmanaged."
        );
        assert!(
            open_code_gateway_status_note(Some(&managed), true)
                .unwrap()
                .contains("clear the server URL")
        );
    }
}
