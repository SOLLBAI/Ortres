#![allow(dead_code)]

//! Port of `packages/provider-grok/src/server/adapter.ts` lines 352–521: the flavor and the
//! adapter driver.

use std::sync::Arc;

use futures::FutureExt;
use serde_json::json;

use super::super::server_acp_support::{
    GrokAcpLaunch, grok_approval_options, make_grok_acp_runtime,
};
use super::super::server_skills::{discover_grok_skills, leading_grok_skill_mention};
use super::super::server_status::resolve_grok_acp_base_model_id;
use super::super::server_xai_acp_extension::{background_task_status, xai_prompt_failure_text};
use super::super::settings::GrokSettings;
use super::grok_adapter::{
    GROK_PROVIDER, GROK_REASONING_EFFORT_OPTION_ID, GrokAdapterV2Options, GrokFlavorServices,
    GrokRuntimeInput, apply_grok_session_model_selection, grok_launch_runtime_mode,
    grok_provider_capabilities_v2, grok_steering, register_grok_acp_extensions,
};
use crate::acp_session_config::session_model_state_from_initialize;
use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpBackgroundToolMutation, AcpCause, AcpSubagentEndNotice,
};
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpNegotiatedFlag, AcpSubagentUpdateStatus,
};
use crate::provider_acp::server_adapter::acp_session::{AcpSessionFlavor, AcpSessionOptions};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services, make_acp_adapter_v2,
};
use crate::provider_acp::server_adapter::prompt_inactivity_paused::acp_error_value;
use crate::provider_acp::server_adapter::update_carryover_subagent_status::acp_runtime_policy;
use crate::provider_acp::server_adapter::{AcpCallback, AcpSubagentStatus};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_options::ModelSelection;
use crate::server_acp_session_router::AcpError;
use crate::server_client_policy::{AcpPermissionDisposition, acp_permission_disposition};
use crate::server_status::SpawnAndCollectFn;
use crate::xai_notifications::{
    X_AI_RATE_LIMITED_ERROR_CODE, XAiAcpBackgroundToolMutation, XAiTaskStatus,
    extract_xai_acp_background_tool_mutation, extract_xai_acp_subagent_end_notice,
    is_xai_task_completed_wake_notification,
};
use crate::xai_requests::{GrokPlanPathHost, extract_grok_plan_markdown_from_tool_call_data};
use crate::xai_tool_calls::{
    extract_xai_acp_subagent_update, extract_xai_background_task_completion,
    extract_xai_killed_background_tasks, extract_xai_monitor_task_id, is_xai_persistent_monitor,
    normalize_xai_acp_tool_call_state, xai_background_shell_task_id,
};

fn background_tool_mutation(mutation: XAiAcpBackgroundToolMutation) -> AcpBackgroundToolMutation {
    AcpBackgroundToolMutation {
        task_id: mutation.task_id,
        status: background_task_status(mutation.status),
        append_output: mutation.append_output,
    }
}

fn subagent_update(tool_call: &AcpToolCallState) -> Option<AcpAdapterV2SubagentUpdate> {
    let update = extract_xai_acp_subagent_update(tool_call)?;
    Some(AcpAdapterV2SubagentUpdate {
        native_task_id: update.native_task_id,
        prompt: update.prompt,
        title: update.title,
        model: update.model,
        status: match update.status {
            XAiTaskStatus::Running => AcpSubagentUpdateStatus::Running,
            XAiTaskStatus::Completed => AcpSubagentUpdateStatus::Completed,
            XAiTaskStatus::Failed => AcpSubagentUpdateStatus::Failed,
        },
        child_session_id: update.child_session_id,
        result: update.result,
        suppress_normal_tool: update.suppress_normal_tool == Some(true),
    })
}

fn subagent_end_notice(text: &str) -> Option<AcpSubagentEndNotice> {
    let notice = extract_xai_acp_subagent_end_notice(text)?;
    Some(AcpSubagentEndNotice {
        child_session_id: notice.child_session_id,
        status: match notice.status {
            // The reader yields only the other two.
            XAiTaskStatus::Running => return None,
            XAiTaskStatus::Completed => AcpSubagentStatus::Completed,
            XAiTaskStatus::Failed => AcpSubagentStatus::Failed,
        },
    })
}

fn model_context_window(
    selection: &ModelSelection,
    session: &AcpSessionRuntimeStartResult,
) -> Option<u64> {
    let model_id = resolve_grok_acp_base_model_id(&selection.model);
    let models = session
        .session_setup_result
        .get("models")
        .filter(|models| !models.is_null())
        .cloned()
        .or_else(|| session_model_state_from_initialize(&session.initialize_result))?;
    // contextWindows includes selectable larger windows; totalContextTokens is the default.
    let window = models["availableModels"]
        .as_array()?
        .iter()
        .find(|model| model["modelId"] == model_id)?["_meta"]["totalContextTokens"]
        .as_f64()?;
    let safe = window.fract() == 0.0 && window > 0.0 && window <= 9_007_199_254_740_991.0;
    safe.then_some(window as u64)
}

fn grok_prompt_failure(cause: &AcpCause) -> OrchestrationV2ProviderFailure {
    let error = cause.downcast_ref::<AcpError>();
    let value = error.map_or_else(|| json!({ "message": cause.to_string() }), acp_error_value);
    let request_error = error.filter(|error| error.tag() == "AcpRequestError");
    let code = request_error.map(|error| error.code.to_string());
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&value),
        message: request_error
            .map(|error| xai_prompt_failure_text(error).unwrap_or(&error.error_message)),
        code: code.as_deref(),
        class: Some(match request_error {
            Some(error) if error.code == X_AI_RATE_LIMITED_ERROR_CODE => {
                OrchestrationV2ProviderFailureClass::UsageLimit
            }
            _ => OrchestrationV2ProviderFailureClass::ProviderError,
        }),
        ..ProviderFailureInput::default()
    })
}

/// `makeGrokAcpAdapterFlavor`.
pub fn make_grok_acp_adapter_flavor(
    options: &GrokAdapterV2Options,
    services: GrokFlavorServices,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpSessionFlavor {
    let make_runtime = options.make_runtime.clone().unwrap_or_else(|| {
        let (settings, environment) = (options.settings.clone(), options.environment.clone());
        let platform = options.host_platform.clone();
        Arc::new(move |input: GrokRuntimeInput| {
            let (cwd, runtime_mode) = (
                input.cwd.clone(),
                grok_launch_runtime_mode(&input.runtime_policy),
            );
            let launch = GrokAcpLaunch {
                binary_path: &settings.binary_path,
                environment: environment.clone(),
                cwd: &cwd,
                runtime_mode: Some(&runtime_mode),
                platform: &platform,
            };
            make_grok_acp_runtime(&session_runtime, launch, |spawn| {
                let interrupt = input.interrupt_prompt_on_cancel.unwrap_or(false);
                AcpSessionRuntimeOptions {
                    interrupt_prompt_on_cancel: Some(interrupt),
                    ..AcpSessionRuntimeOptions::from_adapter_input(input, spawn)
                }
            })
        })
    });
    let GrokFlavorServices {
        host,
        home_directory,
        spawn_and_collect,
    } = services;
    let mut flavor = AcpSessionFlavor::new(
        GROK_PROVIDER.to_owned(),
        grok_provider_capabilities_v2(),
        make_runtime,
    );
    flavor.runtime_harness = Some("Grok".to_owned());
    flavor.interrupt_prompt_on_cancel = Some(false);
    // User Stop restarts the process group; steering cancels softly to preserve background work.
    flavor.restart_runtime_after_interrupt = true;
    flavor.terminate_runtime_process_group_on_interrupt = true;
    // Settled Grok sessions accept concurrent prompts; skip cancel to preserve background
    // subagents.
    flavor.preserve_runtime_on_settled_interrupt = true;
    // Grok accepts image blocks despite advertising promptCapabilities.image:false.
    flavor.supports_image_prompts = true;
    flavor.supports_compaction = true;
    flavor.steering = Some(grok_steering());
    // Grok expands only a leading `/name`, while the `$` picker inserts `$name` from the
    // `grok inspect` catalog. Ask that catalog again so other `$` text is left alone.
    flavor.rewrite_user_text = Some({
        let (binary_path, environment) = (
            options.settings.binary_path.clone(),
            options.environment.clone(),
        );
        Arc::new(move |text, turn_input| {
            let Some(mention) = leading_grok_skill_mention(&text) else {
                return std::future::ready(text).boxed();
            };
            let (spawn, binary_path) = (Arc::clone(&spawn_and_collect), binary_path.clone());
            let environment = environment.clone();
            async move {
                let cwd = turn_input.runtime_policy.cwd.as_deref();
                let skills = discover_grok_skills(&spawn, &binary_path, &environment, cwd).await;
                let listed = skills.is_ok_and(|skills| {
                    skills
                        .iter()
                        .any(|skill| skill.enabled && skill.name == mention.name)
                });
                if listed {
                    format!("/{}{}", mention.name, mention.rest)
                } else {
                    text
                }
            }
            .boxed()
        })
    });
    flavor.resolve_model_id = Some(Arc::new(|selection| {
        Some(resolve_grok_acp_base_model_id(&selection.model).to_owned())
    }));
    flavor.get_model_context_window = Some({
        let instance_id = options.instance_id.clone();
        Arc::new(move |selection, session| {
            (selection.instance_id == instance_id)
                .then(|| model_context_window(selection, session))
                .flatten()
        })
    });
    flavor.apply_model_selection = Some(Arc::new(move |input| {
        apply_grok_session_model_selection(input, Arc::clone(&host)).boxed()
    }));
    flavor.owned_model_option_ids = Some(vec![GROK_REASONING_EFFORT_OPTION_ID.to_owned()]);
    // Auto prompts represent classifier refusals and must reach the user.
    flavor.permission_disposition = Some(Arc::new(|policy, request| {
        if grok_launch_runtime_mode(policy) == "auto" {
            AcpPermissionDisposition::Ask
        } else {
            acp_permission_disposition(&acp_runtime_policy(policy), request)
        }
    }));
    flavor.approval_options = Some(Arc::new(grok_approval_options));
    flavor.prompt_failure = Some(Arc::new(grok_prompt_failure));
    flavor.register_extensions = Some(Arc::new(register_grok_acp_extensions));
    flavor.extract_subagent_update = Some(Arc::new(subagent_update));
    flavor.extract_subagent_end_notice = Some(Arc::new(subagent_end_notice));
    flavor.normalize_tool_call = Some(Arc::new(normalize_xai_acp_tool_call_state));
    flavor.extract_proposed_plan_markdown = Some({
        let variable = |name: &str| options.environment.get(name).cloned();
        let plan_host = GrokPlanPathHost {
            windows: options.host_platform == "win32",
            home_directory,
            home: variable("HOME"),
            userprofile: variable("USERPROFILE"),
            grok_home: variable("GROK_HOME"),
        };
        Arc::new(move |tool_call| {
            extract_grok_plan_markdown_from_tool_call_data(Some(&tool_call.data), &plan_host)
        })
    });
    flavor.extract_background_task_id = Some(Arc::new(extract_xai_monitor_task_id));
    flavor.is_background_command_tool = Some(Arc::new(|tool_call| {
        xai_background_shell_task_id(tool_call).is_some()
    }));
    flavor.extract_background_tool_mutation = Some(Arc::new(|text| {
        extract_xai_acp_background_tool_mutation(text)
            .into_iter()
            .map(background_tool_mutation)
            .collect()
    }));
    flavor.extract_background_task_completion = Some(Arc::new(|tool_call| {
        extract_xai_background_task_completion(tool_call)
            .into_iter()
            .chain(extract_xai_killed_background_tasks(tool_call))
            .map(background_tool_mutation)
            .collect()
    }));
    flavor.is_persistent_background_tool = Some(Arc::new(is_xai_persistent_monitor));
    flavor.is_provider_wake_notification = Some(Arc::new(is_xai_task_completed_wake_notification));
    flavor.defer_finalize_for_background_work = Some(AcpNegotiatedFlag::Fixed(true));
    flavor.enable_post_settle_continuation = Some(AcpNegotiatedFlag::Fixed(true));
    flavor.assert_complete = options.assert_complete.clone();
    flavor
}

/// `makeGrokAdapterV2`.
pub async fn make_grok_adapter_v2(
    options: GrokAdapterV2Options,
    services: AcpAdapterV2Services,
    session_runtime: AcpSessionRuntimeLayer,
    home_directory: String,
    spawn_and_collect: SpawnAndCollectFn,
) -> AcpAdapterV2 {
    let flavor_services = GrokFlavorServices {
        host: Arc::clone(&services.host),
        home_directory,
        spawn_and_collect,
    };
    let flavor = make_grok_acp_adapter_flavor(&options, flavor_services, session_runtime);
    make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id: options.instance_id,
            flavor: Arc::new(flavor),
            self_invocation: options.self_invocation,
            client_terminals: None,
            native_logging: options.native_logging,
            continuation_requests: options.continuation_requests,
            test_hooks: options.test_hooks,
        },
        services,
    )
    .await
}

/// `create` of `GrokAdapterV2Driver`. Nothing in it can fail here, so it has no
/// `ProviderAdapterDriverCreateError`.
pub async fn create_grok_adapter_v2(
    input: &ProviderDriverCreateInput<GrokSettings>,
    services: &AcpDriverServices,
    continuation_requests: AcpCallback<ProviderContinuationRequest>,
    spawn_and_collect: SpawnAndCollectFn,
) -> AcpAdapterV2 {
    make_grok_adapter_v2(
        GrokAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: GrokSettings {
                enabled: input.enabled,
                ..input.config.clone()
            },
            environment: services.merge_environment(&input.environment),
            host_platform: services.platform.clone(),
            self_invocation: services.self_invocation.clone(),
            native_logging: Some(services.native_logging(GROK_PROVIDER)),
            continuation_requests: Some(continuation_requests),
            test_hooks: None,
            make_runtime: None,
            assert_complete: None,
        },
        services.adapter.clone(),
        Arc::clone(&services.session_runtime),
        services.home.clone(),
        spawn_and_collect,
    )
    .await
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod adapter_tests;
