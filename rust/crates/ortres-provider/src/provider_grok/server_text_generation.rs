#![allow(dead_code)]
//! Port of `packages/provider-grok/src/server/textGeneration.ts`.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::provider_core::server_text_generation_operations::{
    Request, Runner, decode_json_reply, without_investigation,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;
use crate::provider_grok::server_acp_support::{
    AcpSessionRuntime, apply_grok_acp_model_selection, current_grok_model_id_from_session_setup,
    current_grok_reasoning_effort_from_session_setup,
};
use crate::provider_grok::server_status::resolve_grok_acp_base_model_id;
use crate::provider_options::get_model_selection_string_option_value;

pub const GROK_TIMEOUT_MS: u64 = 180_000;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub type PermissionHandler = Box<dyn Fn(&Value) -> Value + Send + Sync>;
pub type SessionUpdateHandler = Box<dyn Fn(&Value) + Send + Sync>;

/// The part of `AcpSessionRuntime` this file uses. Errors are the ACP error's message.
/// Dropping the runtime closes it.
pub trait GrokTextRuntime: Send {
    fn handle_request_permission(&mut self, handler: PermissionHandler);
    fn handle_session_update(&mut self, handler: SessionUpdateHandler);
    /// Resolves to the `sessionSetupResult`.
    fn start(&mut self) -> BoxFuture<'_, Result<Value, String>>;
    fn set_session_model<'a>(
        &'a mut self,
        model_id: &'a str,
        meta: Option<Value>,
    ) -> BoxFuture<'a, Result<(), String>>;
    /// Resolves to the `PromptResponse`.
    fn prompt(&mut self, payload: Value) -> BoxFuture<'_, Result<Value, String>>;
}

/// `makeGrokAcpRuntime` with this file's `clientInfo` and `runtimeMode`, bound to the
/// instance's settings and environment.
pub type MakeGrokTextRuntime = Arc<
    dyn Fn(GrokTextRuntimeInput) -> BoxFuture<'static, Result<Box<dyn GrokTextRuntime>, String>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokTextRuntimeInput {
    pub cwd: String,
    pub client_name: &'static str,
    pub client_version: &'static str,
    pub runtime_mode: &'static str,
}

#[derive(Default)]
struct SelectedModel(Option<(String, Option<Value>)>);

impl AcpSessionRuntime for SelectedModel {
    type Error = String;

    fn set_session_model(&mut self, model_id: &str, meta: Option<Value>) -> Result<Value, String> {
        self.0 = Some((model_id.to_owned(), meta));
        Ok(Value::Null)
    }
}

fn failure(request: &Request, detail: &str, cause: Option<String>) -> TextGenerationError {
    TextGenerationError {
        operation: request.operation.as_str().to_string(),
        detail: detail.to_string(),
        cause,
    }
}

async fn run_prompt(
    runtime: &mut dyn GrokTextRuntime,
    request: &Request,
) -> Result<Value, TextGenerationError> {
    let request_failed = |cause| failure(request, "Grok ACP request failed.", Some(cause));
    let resolved_model = resolve_grok_acp_base_model_id(&request.model_selection.model);
    let setup = runtime.start().await.map_err(request_failed)?;
    let requested_reasoning_effort =
        get_model_selection_string_option_value(Some(&request.model_selection), "reasoningEffort");
    let set_model_failed = |cause| {
        failure(
            request,
            "Failed to set Grok ACP base model for text generation.",
            Some(cause),
        )
    };
    let mut selected = SelectedModel::default();
    apply_grok_acp_model_selection(
        &mut selected,
        current_grok_model_id_from_session_setup(&setup).as_deref(),
        current_grok_reasoning_effort_from_session_setup(&setup).as_deref(),
        Some(resolved_model),
        requested_reasoning_effort.as_deref(),
        set_model_failed,
    )?;
    if let Some((model_id, meta)) = selected.0 {
        runtime
            .set_session_model(&model_id, meta)
            .await
            .map_err(set_model_failed)?;
    }
    runtime
        .prompt(json!({ "prompt": [{ "type": "text", "text": request.prompt }] }))
        .await
        .map_err(request_failed)
}

async fn run_grok_json(
    make_runtime: MakeGrokTextRuntime,
    timeout: Duration,
    request: Request,
) -> Result<Value, TextGenerationError> {
    let output = Arc::new(Mutex::new(String::new()));
    let mut runtime = make_runtime(GrokTextRuntimeInput {
        cwd: request.cwd.clone(),
        client_name: "t3-code-git-text",
        client_version: "0.0.0",
        // Grok config may always-approve; ask mode sends tool approvals here, and none are granted.
        runtime_mode: "approval-required",
    })
    .await
    .map_err(|cause| failure(&request, "Grok ACP text generation failed.", Some(cause)))?;

    runtime.handle_request_permission(Box::new(
        |_| json!({ "outcome": { "outcome": "cancelled" } }),
    ));
    let chunks = Arc::clone(&output);
    runtime.handle_session_update(Box::new(move |notification| {
        let update = &notification["update"];
        if update["sessionUpdate"] != "agent_message_chunk" || update["content"]["type"] != "text" {
            return;
        }
        if let Some(text) = update["content"]["text"].as_str()
            && let Ok(mut current) = chunks.lock()
        {
            current.push_str(text);
        }
    }));

    let prompt_result = tokio::time::timeout(timeout, run_prompt(runtime.as_mut(), &request))
        .await
        .map_err(|_| failure(&request, "Grok ACP request timed out.", None))??;

    let text = output.lock().map(|text| text.clone()).unwrap_or_default();
    let trimmed = js_trim(&text);
    if trimmed.is_empty() {
        let detail = if prompt_result["stopReason"] == "cancelled" {
            "Grok ACP request was cancelled."
        } else {
            "Grok Agent returned empty output."
        };
        return Err(failure(&request, detail, None));
    }
    decode_json_reply(
        request.operation,
        &request.output_schema,
        "Grok Agent",
        trimmed,
    )
}

fn grok_runner(make_runtime: MakeGrokTextRuntime, timeout: Duration) -> Runner {
    Arc::new(move |request| Box::pin(run_grok_json(Arc::clone(&make_runtime), timeout, request)))
}

/// `makeGrokTextGeneration`, up to `fromRunner`: the caller passes the runner to
/// `from_runner` with its branch-name formatters.
pub fn make_grok_text_generation(make_runtime: MakeGrokTextRuntime) -> Runner {
    without_investigation(
        "Grok",
        grok_runner(make_runtime, Duration::from_millis(GROK_TIMEOUT_MS)),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_core::server_text_generation_operations::{Investigate, Operation};
    use crate::provider_options::ModelSelection;

    #[derive(Clone, Default)]
    struct Script {
        make_error: Option<String>,
        start_error: Option<String>,
        set_model_error: Option<String>,
        prompt_error: Option<String>,
        hang: bool,
        stop_reason: &'static str,
        reply: &'static [&'static str],
        calls: Arc<Mutex<Vec<String>>>,
    }

    struct Fake {
        script: Script,
        permission: Option<PermissionHandler>,
        update: Option<SessionUpdateHandler>,
    }

    impl Fake {
        fn log(&self, entry: String) {
            self.script.calls.lock().expect("calls").push(entry);
        }
    }

    impl GrokTextRuntime for Fake {
        fn handle_request_permission(&mut self, handler: PermissionHandler) {
            self.permission = Some(handler);
        }
        fn handle_session_update(&mut self, handler: SessionUpdateHandler) {
            self.update = Some(handler);
        }
        fn start(&mut self) -> BoxFuture<'_, Result<Value, String>> {
            Box::pin(async move {
                match self.script.start_error.clone() {
                    Some(error) => Err(error),
                    None => Ok(json!({ "models": { "currentModelId": "grok-a" } })),
                }
            })
        }
        fn set_session_model<'a>(
            &'a mut self,
            model_id: &'a str,
            _meta: Option<Value>,
        ) -> BoxFuture<'a, Result<(), String>> {
            self.log(format!("model {model_id}"));
            Box::pin(async move { self.script.set_model_error.clone().map_or(Ok(()), Err) })
        }
        fn prompt(&mut self, payload: Value) -> BoxFuture<'_, Result<Value, String>> {
            self.log(format!("prompt {payload}"));
            if let Some(permission) = &self.permission {
                self.log(format!("permission {}", permission(&json!({}))));
            }
            if let Some(update) = &self.update {
                update(&json!({ "update": { "sessionUpdate": "agent_thought_chunk",
                    "content": { "type": "text", "text": "ignored" } } }));
                for text in self.script.reply {
                    update(&json!({ "update": { "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": text } } }));
                }
            }
            Box::pin(async move {
                if self.script.hang {
                    std::future::pending::<()>().await;
                }
                match self.script.prompt_error.clone() {
                    Some(error) => Err(error),
                    None => Ok(json!({ "stopReason": self.script.stop_reason })),
                }
            })
        }
    }

    fn factory(script: Script) -> MakeGrokTextRuntime {
        Arc::new(move |input| {
            let script = script.clone();
            Box::pin(async move {
                assert_eq!(input.runtime_mode, "approval-required");
                if let Some(error) = script.make_error.clone() {
                    return Err(error);
                }
                Ok(Box::new(Fake {
                    script,
                    permission: None,
                    update: None,
                }) as Box<dyn GrokTextRuntime>)
            })
        })
    }

    fn request(model: &str) -> Request {
        Request {
            operation: Operation::GenerateThreadTitle,
            cwd: "work".to_string(),
            prompt: "name it".to_string(),
            output_schema: json!({ "type": "object", "properties": { "title": { "type": "string" } },
                "required": ["title"] }),
            model_selection: ModelSelection {
                instance_id: "grok".to_string(),
                model: model.to_string(),
                options: None,
            },
            attachments: None,
            investigate: None,
        }
    }

    async fn detail(script: Script) -> String {
        make_grok_text_generation(factory(script))(request("grok-b"))
            .await
            .expect_err("fails")
            .detail
    }

    #[tokio::test]
    async fn selects_the_model_refuses_permissions_and_decodes_the_reply() {
        let script = Script {
            reply: &["{\"title\":", "\"Done\"}"],
            ..Script::default()
        };
        let calls = Arc::clone(&script.calls);
        let decoded = make_grok_text_generation(factory(script))(request("grok-b"))
            .await
            .expect("decodes");
        assert_eq!(decoded, json!({ "title": "Done" }));
        let calls = calls.lock().expect("calls").clone();
        assert_eq!(calls[0], "model grok-b");
        assert!(calls[1].contains("name it"));
        assert_eq!(
            calls[2],
            "permission {\"outcome\":{\"outcome\":\"cancelled\"}}"
        );
    }

    #[tokio::test]
    async fn keeps_the_session_model_for_the_default_slug() {
        let script = Script {
            reply: &["{\"title\":\"Done\"}"],
            ..Script::default()
        };
        let calls = Arc::clone(&script.calls);
        make_grok_text_generation(factory(script))(request("grok-build"))
            .await
            .expect("decodes");
        assert!(calls.lock().expect("calls")[0].starts_with("prompt "));
    }

    #[tokio::test]
    async fn reports_each_failure() {
        let error = || Some("boom".to_string());
        let script = Script {
            make_error: error(),
            ..Script::default()
        };
        assert_eq!(detail(script).await, "Grok ACP text generation failed.");
        let script = Script {
            start_error: error(),
            ..Script::default()
        };
        assert_eq!(detail(script).await, "Grok ACP request failed.");
        let script = Script {
            set_model_error: error(),
            ..Script::default()
        };
        assert_eq!(
            detail(script).await,
            "Failed to set Grok ACP base model for text generation."
        );
        let script = Script {
            prompt_error: error(),
            ..Script::default()
        };
        assert_eq!(detail(script).await, "Grok ACP request failed.");
        assert_eq!(
            detail(Script::default()).await,
            "Grok Agent returned empty output."
        );
        let script = Script {
            stop_reason: "cancelled",
            ..Script::default()
        };
        assert_eq!(detail(script).await, "Grok ACP request was cancelled.");
        let script = Script {
            reply: &["not json"],
            ..Script::default()
        };
        assert_eq!(
            detail(script).await,
            "Grok Agent returned invalid structured output."
        );
    }

    #[tokio::test]
    async fn times_out() {
        let script = Script {
            hang: true,
            ..Script::default()
        };
        let error = grok_runner(factory(script), Duration::from_millis(1))(request("grok-b"))
            .await
            .expect_err("times out");
        assert_eq!(error.detail, "Grok ACP request timed out.");
    }

    #[tokio::test]
    async fn refuses_investigation() {
        let mut asked = request("grok-b");
        asked.investigate = Some(Investigate {
            timeout_ms: 1,
            project_cwd: "work".to_string(),
        });
        assert!(
            make_grok_text_generation(factory(Script::default()))(asked)
                .await
                .is_err()
        );
    }
}
