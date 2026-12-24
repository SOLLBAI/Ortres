#![allow(clippy::result_large_err, clippy::type_complexity)]
#![allow(dead_code)]

//! Port of `packages/provider-grok/src/server/adapter.ts` lines 1–351: the parts of Grok's flavor
//! of the ACP adapter. The flavor itself is in `make_grok_acp_adapter_flavor`.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_shared::node_runtime::SelfInvocation;
use serde_json::{Value, json};

use super::super::server_acp_support::{
    GROK_DEFAULT_MODEL_SLUG, current_grok_model_id_from_session_setup, select_grok_acp_model,
};
use super::super::server_status::{
    grok_reasoning_options_from_model, resolve_grok_acp_base_model_id,
};
use super::super::server_xai_acp_extension::{
    register_xai_background_task_tracking, register_xai_subagent_finished,
};
use super::super::settings::GrokSettings;
use crate::acp_session_config::{find_model_config_option, js_trim};
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpApplyModelSelectionInput, AcpEffect, AcpSteerSendInput, AcpSteering, AcpTask,
};
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2TestHooks, acp_provider_capabilities_v2,
};
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpRequestHandler, AcpRuntimeRef, AcpSetConfigOptionOptions, AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session::AcpSessionHost;
use crate::provider_acp::server_adapter::update_carryover_subagent_status::acp_runtime_policy;
use crate::provider_acp::server_adapter::{
    AcpAdapterV2ExtensionContext, AcpAdapterV2NativeLogging, AcpAdapterV2RuntimeInput,
    AcpAdapterV2UserInputRequest, AcpCallback, AcpRequestUserInputFn,
};
use crate::provider_adapter_input::ProviderAdapterV2RuntimePolicy;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_options::{OptionValue, get_model_selection_string_option_value};
use crate::server_acp_session_router::AcpError;
use crate::server_status::SpawnAndCollectFn;
use crate::xai_requests::{
    decode_xai_ask_user_question_request, decode_xai_exit_plan_mode_request,
    extract_xai_ask_user_questions, extract_xai_exit_plan_markdown,
    make_xai_ask_user_question_cancelled_response, make_xai_ask_user_question_response,
    make_xai_exit_plan_mode_captured_response,
};

pub const GROK_PROVIDER: &str = "grok";
/// `defaultInstanceIdForDriver(GROK_DRIVER_KIND)`.
pub const GROK_DEFAULT_INSTANCE_ID: &str = GROK_PROVIDER;

/// `GrokProviderCapabilitiesV2`.
pub(super) fn grok_provider_capabilities_v2() -> Value {
    let mut capabilities = acp_provider_capabilities_v2();
    for (group, name, value) in [
        ("sessions", "supportsModelSwitchInSession", true),
        ("sessions", "supportsRuntimeModeSwitchInSession", false),
        ("threads", "canReadThreadSnapshot", true),
        ("threads", "canForkThread", false),
        ("threads", "canForkFromTurn", false),
        ("subagents", "supportsSubagents", true),
        ("subagents", "exposesSubagentThreadIds", true),
        ("subagents", "emitsSubagentLifecycle", true),
        ("tools", "supportsMcpTools", true),
        ("checkpointing", "providerCanReadConversationSnapshot", true),
        // `_x.ai/interject` lets the running tool finish; the model reads the message at its next
        // step.
        ("turns", "supportsActiveSteering", true),
        ("turns", "activeSteeringInterruptsTools", false),
        // Cancelling a Grok prompt kills its running foreground tool.
        ("turns", "supportsSteeringByInterruptRestart", false),
    ] {
        capabilities[group][name] = json!(value);
    }
    capabilities
}

const XAI_INTERJECT_METHOD: &str = "_x.ai/interject";

/// A queued interjection joins the running prompt, so its acceptance is the delivery.
pub(super) fn grok_steering() -> AcpSteering<AcpRuntimeRef> {
    AcpSteering {
        send: Arc::new(|input: AcpSteerSendInput<AcpRuntimeRef>| {
            async move {
                let mut params = json!({ "sessionId": input.session_id, "text": input.text });
                if !input.images.is_empty() {
                    params["content"] = Value::from(input.images);
                }
                let result = input.runtime.request(XAI_INTERJECT_METHOD, params).await?;
                if result["result"]["status"] == "queued" {
                    return Ok(None);
                }
                Err(AcpError {
                    code: -32603,
                    method: Some(XAI_INTERJECT_METHOD.to_owned()),
                    data: Some(result),
                    ..AcpError::invalid_params("Grok did not queue the interjection.")
                })
            }
            .boxed()
        }),
        injected_steer_id: None,
    }
}

pub type GrokRuntimeInput = AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>;

/// `GrokAdapterV2Options`.
pub struct GrokAdapterV2Options {
    pub instance_id: String,
    pub settings: GrokSettings,
    pub environment: HashMap<String, String>,
    /// `process.platform`.
    pub host_platform: String,
    pub self_invocation: SelfInvocation,
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
    /// `continuationRequests.offer`.
    pub continuation_requests: Option<AcpCallback<ProviderContinuationRequest>>,
    pub test_hooks: Option<AcpAdapterV2TestHooks>,
    pub make_runtime: Option<AcpTask<GrokRuntimeInput, Result<AcpRuntimeRef, AcpError>>>,
    pub assert_complete: Option<AcpEffect<Result<(), AcpError>>>,
}

/// The services `makeGrokAcpAdapterFlavor` reads besides its options.
pub struct GrokFlavorServices {
    pub host: Arc<dyn AcpSessionHost>,
    /// `HostProcess.HomeDirectory`.
    pub home_directory: String,
    /// Runs `grok inspect`.
    pub spawn_and_collect: SpawnAndCollectFn,
}

/// `registerGrokAcpExtensions`.
pub(super) fn register_grok_acp_extensions(
    context: AcpAdapterV2ExtensionContext<AcpRuntimeRef>,
) -> BoxFuture<'static, Result<(), AcpError>> {
    async move {
        let runtime = &context.runtime;
        register_xai_background_task_tracking(runtime, context.apply_background_task_mutation)
            .await;
        register_xai_subagent_finished(runtime, context.finish_subagent).await;
        register_grok_ask_user_question_extensions(runtime, &context.request_user_input).await;
        register_grok_exit_plan_mode_extensions(
            runtime,
            &context.capture_proposed_plan,
            &context.last_proposed_plan_markdown,
        )
        .await;
        Ok(())
    }
    .boxed()
}

/// Captures the reverse-requested plan, then abandons the native gate to finish the turn.
async fn register_grok_exit_plan_mode_extensions(
    runtime: &AcpRuntimeRef,
    capture_proposed_plan: &AcpCallback<String>,
    last_proposed_plan_markdown: &AcpEffect<Option<String>>,
) {
    for method in ["x.ai/exit_plan_mode", "_x.ai/exit_plan_mode"] {
        let capture = Arc::clone(capture_proposed_plan);
        let last_plan = Arc::clone(last_proposed_plan_markdown);
        let handler: AcpRequestHandler = Arc::new(move |params, _| {
            let (capture, last_plan) = (Arc::clone(&capture), Arc::clone(&last_plan));
            async move {
                let request = decode_xai_exit_plan_mode_request(&params).ok_or_else(|| {
                    AcpError::invalid_extension_payload(method, "XAiExitPlanModeRequest")
                })?;
                let fallback = last_plan().await;
                capture(extract_xai_exit_plan_markdown(
                    &request,
                    fallback.as_deref(),
                ))
                .await;
                Ok(make_xai_exit_plan_mode_captured_response(None))
            }
            .boxed()
        });
        runtime.handle_ext_request(method, handler).await;
    }
}

async fn register_grok_ask_user_question_extensions(
    runtime: &AcpRuntimeRef,
    request_user_input: &AcpRequestUserInputFn,
) {
    for method in ["x.ai/ask_user_question", "_x.ai/ask_user_question"] {
        let request_user_input = Arc::clone(request_user_input);
        let handler: AcpRequestHandler = Arc::new(move |params, request_context| {
            let request_user_input = Arc::clone(&request_user_input);
            async move {
                let request = decode_xai_ask_user_question_request(&params).ok_or_else(|| {
                    AcpError::invalid_extension_payload(method, "XAiAskUserQuestionRequest")
                })?;
                let input = AcpAdapterV2UserInputRequest {
                    native_item_id: format!(
                        "{}:xai-question:{}",
                        request.session_id, request.tool_call_id
                    ),
                    native_request_id: request.tool_call_id.clone(),
                    questions: extract_xai_ask_user_questions(&request)
                        .iter()
                        .map(|question| json!(question))
                        .collect(),
                };
                let answered = request_user_input(input, request_context).await?;
                let response = match &answered.answers {
                    None => make_xai_ask_user_question_cancelled_response(),
                    Some(answers) => make_xai_ask_user_question_response(&request, answers),
                };
                answered.acknowledge_native_response.await?;
                Ok(response)
            }
            .boxed()
        });
        runtime.handle_ext_request(method, handler).await;
    }
}

/// Explicit policy overrides launch in ask mode so Grok cannot bypass T3 approval checks.
pub fn grok_launch_runtime_mode(runtime_policy: &ProviderAdapterV2RuntimePolicy) -> String {
    if runtime_policy.approval_policy.is_none() && runtime_policy.sandbox_policy.is_none() {
        acp_runtime_policy(runtime_policy).runtime_mode
    } else {
        "approval-required".to_owned()
    }
}

/// The capability id the composer stores Grok's reasoning effort under.
pub(super) const GROK_REASONING_EFFORT_OPTION_ID: &str = "reasoningEffort";

/// Protocol 1 sends the effort as `session/set_model` metadata on every call: that response
/// carries no config options, so there is no live effort to compare against. Newer protocols
/// write the `thought_level` config option after the model switch. An effort the model does
/// not offer, or that Grok refuses, is skipped with a warning and Grok's default applies.
pub(super) async fn apply_grok_session_model_selection(
    input: AcpApplyModelSelectionInput<AcpRuntimeRef>,
    host: Arc<dyn AcpSessionHost>,
) -> Result<Option<String>, AcpError> {
    let AcpApplyModelSelectionInput {
        runtime,
        start_result,
        model_selection,
    } = input;
    let requested_model_id = resolve_grok_acp_base_model_id(&model_selection.model);
    let requested_effort = get_model_selection_string_option_value(
        Some(&model_selection),
        GROK_REASONING_EFFORT_OPTION_ID,
    );
    let skip_effort = |detail: &str| {
        host.log_warning(
            "Grok session skipped the requested reasoning effort",
            json!({
                "sessionId": start_result.session_id,
                "reasoningEffort": requested_effort,
                "detail": detail,
            }),
        );
    };

    if start_result.initialize_result["protocolVersion"] == 1 {
        let setup = &start_result.session_setup_result;
        let current_model_id = current_grok_model_id_from_session_setup(setup);
        let target_model_id = if requested_model_id == GROK_DEFAULT_MODEL_SLUG {
            current_model_id.as_deref()
        } else {
            Some(requested_model_id)
        };
        let target_model = setup["models"]["availableModels"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|model| model["modelId"].as_str().map(js_trim) == target_model_id);
        let offered_efforts = target_model
            .map(|model| grok_reasoning_options_from_model(model).options)
            .unwrap_or_default();
        let effort = requested_effort.as_deref().filter(|effort| {
            offered_efforts.is_empty()
                || offered_efforts.iter().any(|option| option.value == *effort)
        });
        if requested_effort.is_some() && effort.is_none() {
            skip_effort(&format!(
                "{} does not offer it",
                target_model_id.unwrap_or("undefined")
            ));
        }
        let apply = |effort| {
            let runtime = Arc::clone(&runtime);
            select_grok_acp_model(
                move |model_id: String, meta| async move {
                    runtime.set_session_model(&model_id, meta).await.map(|_| ())
                },
                current_model_id.as_deref(),
                Some(requested_model_id),
                effort,
            )
        };
        return match apply(effort).await {
            Err(error) if effort.is_some() && error.tag() == "AcpRequestError" => {
                skip_effort(&error.error_message);
                apply(None).await
            }
            applied => applied,
        };
    }

    let options = Value::from(runtime.get_config_options().await);
    let current_model_id =
        find_model_config_option(Some(&options)).and_then(|option| option["currentValue"].as_str());
    let writer = Arc::clone(&runtime);
    let applied_model_id = select_grok_acp_model(
        move |model_id: String, _| async move { writer.set_model(&model_id).await },
        current_model_id,
        Some(requested_model_id),
        None,
    )
    .await?;
    let Some(requested) = &requested_effort else {
        return Ok(applied_model_id);
    };
    // Read after the model switch: the effort choices belong to the new model.
    let options = runtime.get_config_options().await;
    let effort_option_id = options
        .iter()
        .find(|option| option["type"] == "select" && option["category"] == "thought_level")
        .and_then(|option| option["id"].as_str());
    let Some(effort_option_id) = effort_option_id else {
        skip_effort("the session has no reasoning effort option");
        return Ok(applied_model_id);
    };
    // set_config_option rejects a value the option does not offer and skips the current one.
    let written = runtime
        .set_config_option(
            effort_option_id,
            OptionValue::String(requested.clone()),
            AcpSetConfigOptionOptions::default(),
        )
        .await;
    match written {
        Err(error) if error.tag() == "AcpRequestError" => skip_effort(&error.error_message),
        written => {
            written?;
        }
    }
    Ok(applied_model_id)
}
