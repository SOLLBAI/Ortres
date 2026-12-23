#![allow(dead_code)]

//! Port of `packages/provider-acp-registry/src/server/textGeneration.ts`: one hidden ACP session
//! per request.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::server_probe::acp_registry_probe_result::{
    AcpError, AcpRegistryConfigurationProbeInput, AcpRegistryProbeServices,
    AcpRegistryRuntimeFailure, AcpRuntimeScope, SetConfigOptionOptions, lock,
};
use super::server_probe::management_timeout::make_acp_registry_management_runtime;
use crate::acp_session_config::{
    collect_session_config_option_values, find_model_config_option, js_trim,
};
use crate::custom_models::read_custom_model_entries;
use crate::provider_core::server_text_generation_operations::{
    BranchNames, ProviderTextGeneration, Request, Runner, decode_json_reply, from_runner,
    without_investigation,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;

/// `TIMEOUT`.
const TIMEOUT: Duration = Duration::from_secs(3 * 60);

fn error(request: &Request, detail: &str) -> TextGenerationError {
    TextGenerationError {
        operation: request.operation.as_str().to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn failed(request: &Request, cause: String) -> TextGenerationError {
    TextGenerationError {
        cause: Some(cause),
        ..error(request, "The ACP text generation request failed.")
    }
}

/// The agent's reply so far, after a `SessionNotification`.
fn collect_reply(output: &mut String, notification: &Value) {
    let Some(update) = notification.get("update") else {
        return;
    };
    let block_text = |block: &Value| {
        (block.get("type").and_then(Value::as_str) == Some("text"))
            .then(|| block.get("text").and_then(Value::as_str).map(str::to_owned))
            .flatten()
    };
    let content = update.get("content");
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message") => {
            if let Some(blocks) = content.and_then(Value::as_array) {
                *output = blocks.iter().filter_map(block_text).collect();
            }
        }
        Some("agent_message_chunk") => {
            if let Some(chunk) = content.and_then(block_text) {
                output.push_str(&chunk);
            }
        }
        _ => {}
    }
}

async fn run_in_scope(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryConfigurationProbeInput,
    request: &Request,
    scope: &mut AcpRuntimeScope,
) -> Result<Value, TextGenerationError> {
    let cwd = scope
        .make_temp_directory("t3-acp-text-")
        .map_err(|cause| failed(request, cause.to_string()))?;
    let input = AcpRegistryConfigurationProbeInput {
        cwd,
        ..input.clone()
    };
    let runtime = make_acp_registry_management_runtime(services, &input, scope)
        .await
        .map_err(|cause| {
            let cause = match cause {
                AcpRegistryRuntimeFailure::Acp(error) => error.message,
                AcpRegistryRuntimeFailure::Operation(error) => error.message,
            };
            failed(request, cause)
        })?;
    let output = Arc::new(Mutex::new(String::new()));
    runtime.handle_session_update({
        let output = Arc::clone(&output);
        Arc::new(move |notification| collect_reply(&mut lock(&output), &notification))
    });
    // A hidden session must never act on the checkout.
    runtime.handle_request_permission(Arc::new(|_| {
        Box::pin(async { json!({ "outcome": { "outcome": "cancelled" } }) })
    }));
    let acp_failed = |cause: AcpError| failed(request, cause.message);
    let started = runtime.start().await.map_err(acp_failed)?;
    scope.own_session(&started.session_id);

    let model = request.model_selection.model.as_str();
    let config_options = runtime.get_config_options().await;
    let model_option = find_model_config_option(Some(&config_options));
    let current = model_option
        .and_then(|option| option.get("currentValue"))
        .and_then(Value::as_str);
    if !model.is_empty() && model != "default" && current != Some(model) {
        let is_custom_model =
            read_custom_model_entries(&Value::Array(input.settings.custom_models.clone()))
                .iter()
                .any(|entry| entry.slug == model);
        if let Some(option) = model_option {
            let offered = || {
                collect_session_config_option_values(option)
                    .iter()
                    .any(|choice| choice == model)
            };
            if (is_custom_model || offered())
                && let Some(config_id) = option.get("id").and_then(Value::as_str)
            {
                runtime
                    .set_config_option(
                        config_id,
                        model,
                        SetConfigOptionOptions {
                            allow_unlisted_value: is_custom_model,
                            ..SetConfigOptionOptions::default()
                        },
                    )
                    .await
                    .map_err(acp_failed)?;
            }
        } else if let Some(model_state) = started
            .session_setup_result
            .get("models")
            .filter(|models| !models.is_null())
        {
            let is = |value: Option<&Value>| value.and_then(Value::as_str) == Some(model);
            let offered = || {
                model_state
                    .get("availableModels")
                    .and_then(Value::as_array)
                    .is_some_and(|models| models.iter().any(|choice| is(choice.get("modelId"))))
            };
            if !is(model_state.get("currentModelId")) && (is_custom_model || offered()) {
                runtime.set_session_model(model).await.map_err(acp_failed)?;
            }
        }
    }
    runtime
        .prompt(json!({ "prompt": [{ "type": "text", "text": request.prompt }] }))
        .await
        .map_err(acp_failed)?;
    let text = js_trim(&lock(&output)).to_owned();
    if text.is_empty() {
        return Err(error(request, "The ACP agent returned no text."));
    }
    decode_json_reply(
        request.operation,
        &request.output_schema,
        "ACP agent",
        &text,
    )
}

async fn run_within(
    services: &AcpRegistryProbeServices,
    input: &AcpRegistryConfigurationProbeInput,
    request: &Request,
    timeout: Duration,
) -> Result<Value, TextGenerationError> {
    let mut scope = AcpRuntimeScope::default();
    let generated =
        tokio::time::timeout(timeout, run_in_scope(services, input, request, &mut scope)).await;
    scope.close().await;
    generated.unwrap_or_else(|_| Err(error(request, "The ACP agent did not answer in time.")))
}

fn runner(services: AcpRegistryProbeServices, input: AcpRegistryConfigurationProbeInput) -> Runner {
    let context = Arc::new((services, input));
    Arc::new(move |request| {
        let context = Arc::clone(&context);
        Box::pin(async move {
            let (services, input) = context.as_ref();
            run_within(services, input, &request, TIMEOUT).await
        })
    })
}

/// `makeAcpRegistryTextGeneration`. The `cwd` of `input` is not used.
pub fn make_acp_registry_text_generation(
    services: AcpRegistryProbeServices,
    input: AcpRegistryConfigurationProbeInput,
    branch_names: Arc<dyn BranchNames>,
) -> ProviderTextGeneration {
    from_runner(
        without_investigation("ACP Registry", runner(services, input)),
        branch_names,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;

    use super::super::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
    use super::super::server_probe::acp_registry_probe_result::test_support::{
        FakeRuntime, acp_error, probe_input, services, spawn_input,
    };
    use super::*;
    use crate::provider_core::server_text_generation_operations::{
        Operation, investigation_unsupported,
    };
    use crate::provider_core::server_text_generation_prompts::ReviewGuidePromptInput;
    use crate::provider_options::ModelSelection;

    fn selection(model: &str) -> ModelSelection {
        ModelSelection {
            instance_id: "acpRegistry".to_owned(),
            model: model.to_owned(),
            options: None,
        }
    }

    fn request(model: &str) -> Request {
        Request {
            operation: Operation::GenerateBranchName,
            prompt: "Name it.".to_owned(),
            cwd: "/project".to_owned(),
            output_schema: json!({}),
            model_selection: selection(model),
            attachments: None,
            investigate: None,
        }
    }

    struct PlainBranchNames;

    impl BranchNames for PlainBranchNames {
        fn format_generated_branch_name(&self, raw: &str, _naming: Option<&Value>) -> String {
            raw.to_owned()
        }
        fn sanitize_feature_branch_name(&self, raw: &str) -> String {
            raw.to_owned()
        }
    }

    fn chunk(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        })
    }

    fn runtime(config_options: Value, models: Value, prompt_updates: Vec<Value>) -> FakeRuntime {
        FakeRuntime {
            started: Some(Ok(AcpSessionRuntimeStartResult {
                session_id: "s1".to_owned(),
                initialize_result: json!({}),
                session_setup_result: json!({ "sessionId": "s1", "models": models }),
            })),
            config_options: Mutex::new(config_options),
            prompt_updates,
            ..FakeRuntime::default()
        }
    }

    fn model_option() -> Value {
        json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "a",
            "options": [{ "value": "a", "name": "A" }, { "value": "b", "name": "B" }],
        }])
    }

    async fn generate(
        runtime: &Arc<FakeRuntime>,
        model: &str,
        custom_models: Vec<Value>,
    ) -> Result<Value, TextGenerationError> {
        let mut input = probe_input();
        input.settings.custom_models = custom_models;
        let services = services(runtime, Ok(spawn_input("agent", &[])));
        runner(services, input)(request(model)).await
    }

    const PROMPT_CALL: &str = r#"prompt {"prompt":[{"type":"text","text":"Name it."}]}"#;

    #[tokio::test]
    async fn joins_the_reply_in_a_hidden_session_and_removes_it() {
        let runtime = Arc::new(runtime(
            model_option(),
            Value::Null,
            vec![
                chunk(" {\"branch\":"),
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "image", "data": "", "mimeType": "image/png" },
                }),
                json!({ "sessionUpdate": "plan", "entries": [] }),
                chunk("\"fix\"} "),
            ],
        ));
        let reply = generate(&runtime, "default", Vec::new()).await.unwrap();
        assert_eq!(reply, json!({ "branch": "fix" }));
        assert_eq!(
            runtime.calls(),
            ["start", PROMPT_CALL, "delete s1", "close"]
        );
        let options = lock(&runtime.options).clone().unwrap();
        assert!(options.cwd.contains("t3-acp-text-"));
        assert!(!Path::new(&options.cwd).exists());
        let permission = lock(&runtime.permission).clone().unwrap();
        assert_eq!(
            permission(json!({})).await,
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }

    #[tokio::test]
    async fn a_whole_message_replaces_earlier_chunks() {
        let runtime = Arc::new(runtime(
            json!([]),
            Value::Null,
            vec![
                chunk("ignored"),
                json!({
                    "sessionUpdate": "agent_message",
                    "content": [
                        { "type": "text", "text": "[1" },
                        { "type": "image" },
                        { "type": "text", "text": "]" },
                    ],
                }),
                json!({ "sessionUpdate": "agent_message", "content": null }),
            ],
        ));
        let reply = generate(&runtime, "", Vec::new()).await.unwrap();
        assert_eq!(reply, json!([1]));
    }

    #[tokio::test]
    async fn selects_an_offered_or_custom_model_through_its_option() {
        for (model, custom_models, expected) in [
            ("a", vec![], None),
            ("b", vec![], Some("set model=b false")),
            ("missing", vec![], None),
            (
                "mine",
                vec![json!("mine")],
                Some("set model=mine false unlisted"),
            ),
        ] {
            let runtime = Arc::new(runtime(model_option(), Value::Null, vec![chunk("1")]));
            generate(&runtime, model, custom_models).await.unwrap();
            let selected = runtime
                .calls()
                .into_iter()
                .find(|call| call.starts_with("set"));
            assert_eq!(selected.as_deref(), expected, "{model}");
        }
    }

    #[tokio::test]
    async fn selects_an_offered_or_custom_session_model_without_an_option() {
        let models = json!({ "currentModelId": "a", "availableModels": [{ "modelId": "b" }] });
        for (model, custom_models, expected) in [
            ("a", vec![json!("a")], None),
            ("b", vec![], Some("session model b")),
            ("missing", vec![], None),
            ("mine", vec![json!("mine")], Some("session model mine")),
        ] {
            let runtime = Arc::new(runtime(json!([]), models.clone(), vec![chunk("1")]));
            generate(&runtime, model, custom_models).await.unwrap();
            let selected = runtime
                .calls()
                .into_iter()
                .find(|call| call.starts_with("session model"));
            assert_eq!(selected.as_deref(), expected, "{model}");
        }
    }

    #[tokio::test]
    async fn reports_an_empty_reply_and_keeps_the_decoders_error() {
        for (text, detail) in [
            (" \n", "The ACP agent returned no text."),
            ("nonsense", "ACP agent returned invalid structured output."),
        ] {
            let runtime = Arc::new(runtime(json!([]), Value::Null, vec![chunk(text)]));
            let error = generate(&runtime, "", Vec::new()).await.unwrap_err();
            assert_eq!(error.operation, "generateBranchName");
            assert_eq!(error.detail, detail);
            assert_eq!(runtime.calls().last().unwrap(), "close");
        }
    }

    #[tokio::test]
    async fn hides_an_agent_failure_behind_one_message() {
        let runtime = Arc::new(FakeRuntime {
            build_failure: Some(acp_error("AcpSpawnError", "spawn failed", None)),
            ..FakeRuntime::default()
        });
        let error = generate(&runtime, "", Vec::new()).await.unwrap_err();
        assert_eq!(error.detail, "The ACP text generation request failed.");
        assert_eq!(error.cause.as_deref(), Some("spawn failed"));
    }

    #[tokio::test]
    async fn gives_up_on_a_silent_agent_and_closes_it() {
        let runtime = Arc::new(FakeRuntime::default());
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        let error = run_within(
            &services,
            &probe_input(),
            &request(""),
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        assert_eq!(error.detail, "The ACP agent did not answer in time.");
        assert_eq!(runtime.calls(), ["start", "close"]);
    }

    #[tokio::test]
    async fn refuses_to_investigate() {
        let runtime = Arc::new(FakeRuntime::default());
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        let text_generation =
            make_acp_registry_text_generation(services, probe_input(), Arc::new(PlainBranchNames));
        let review = ReviewGuidePromptInput {
            number: 1,
            title: "t".to_owned(),
            description: String::new(),
            base_branch: "main".to_owned(),
            base_commit: "abc".to_owned(),
            settled_review: String::new(),
            instructions: None,
            stack: None,
        };
        let error = text_generation
            .generate_review_guide(".", ".", &selection(""), review)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            investigation_unsupported("generateReviewGuide", "ACP Registry")
        );
        assert!(runtime.calls().is_empty());
    }

    #[tokio::test]
    async fn the_operations_decode_the_reply_by_their_schema() {
        let reply = chunk(r#"Sure: {"transcription":"hello","extra":1}"#);
        let runtime = Arc::new(runtime(json!([]), Value::Null, vec![reply]));
        let services = services(&runtime, Ok(spawn_input("agent", &[])));
        let text_generation =
            make_acp_registry_text_generation(services, probe_input(), Arc::new(PlainBranchNames));
        let processed = text_generation
            .generate_transcription_post_processing(".", &selection(""), "p")
            .await
            .unwrap();
        assert_eq!(processed.transcription, "hello");
    }
}
