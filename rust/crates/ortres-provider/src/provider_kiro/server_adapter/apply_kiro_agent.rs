#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/provider-kiro/src/server/adapter.ts` lines 311–653: the agent write, the
//! notification filters, the sub-agent projection and the flavor.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use ortres_shared::js_text::js_trim_end;
use serde_json::{Value, json};

use super::super::server_acp_support::{
    KIRO_AGENT_CONFIG_ID, KIRO_AUTOPILOT_CONFIG_ID, kiro_approval_options, kiro_autopilot_value,
    kiro_permission_disposition, make_kiro_acp_runtime,
};
use super::super::settings::KiroSettings;
use super::kiro_adapter::{
    KIRO_PROVIDER, KiroAdapterV2Options, KiroDefaultModel, KiroRuntimeInput, apply_kiro_effort,
    apply_kiro_model, kiro_compact_session, kiro_fork_from_turn, kiro_provider_capabilities_v2,
    kiro_steering,
};
use crate::acp_session_config::collect_session_config_option_values;
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::adapter_event::{OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass};
use crate::kiro_cli::KIRO_FALLBACK_DEFAULT_MODEL;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpApplyModelSelectionInput, AcpCancelAfterPromptStarts, AcpCause, AcpSessionConfigValue,
    AcpTask,
};
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2SubagentUpdate, AcpSubagentUpdateStatus,
};
use crate::provider_acp::server_adapter::acp_runtime::{AcpRuntimeRef, AcpSetConfigOptionOptions};
use crate::provider_acp::server_adapter::acp_session::{
    AcpSessionFlavor, AcpSessionHost, AcpSessionOptions,
};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services, make_acp_adapter_v2,
};
use crate::provider_acp::server_adapter::prompt_inactivity_paused::acp_error_value;
use crate::provider_acp::server_adapter::update_carryover_subagent_status::acp_runtime_policy;
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_options::{
    ModelSelection, OptionValue, get_model_selection_string_option_value,
};
use crate::server_acp_session_router::AcpError;

/// Selects the thread's Kiro agent and reports whether a switch went out. It runs before the model
/// write, because switching applies the agent's own model. An agent the session doesn't list is
/// skipped: Kiro would accept it and not switch.
async fn apply_kiro_agent(
    runtime: &AcpRuntimeRef,
    model_selection: &ModelSelection,
    host: &Arc<dyn AcpSessionHost>,
) -> Result<bool, AcpError> {
    let Some(requested) =
        get_model_selection_string_option_value(Some(model_selection), KIRO_AGENT_CONFIG_ID)
    else {
        return Ok(false);
    };
    let options = runtime.get_config_options().await;
    let Some(agent_option) = options
        .iter()
        .find(|option| option["id"] == KIRO_AGENT_CONFIG_ID)
        .filter(|option| {
            option["type"] == "select" && option["currentValue"] != requested.as_str()
        })
    else {
        return Ok(false);
    };
    let agents = collect_session_config_option_values(agent_option);
    if !agents.contains(&requested) {
        host.log_warning(
            "Kiro does not list the thread's agent",
            json!({ "listedAgents": agents.len() }),
        );
        return Ok(false);
    }
    runtime
        .set_config_option(
            KIRO_AGENT_CONFIG_ID,
            OptionValue::String(requested),
            AcpSetConfigOptionOptions::default(),
        )
        .await?;
    Ok(true)
}

/// `applyKiroModelSelection`.
fn apply_kiro_model_selection(
    default_model: KiroDefaultModel,
    host: Arc<dyn AcpSessionHost>,
) -> AcpTask<AcpApplyModelSelectionInput<AcpRuntimeRef>, Result<Option<String>, AcpError>> {
    Arc::new(move |input| {
        let AcpApplyModelSelectionInput {
            runtime,
            model_selection,
            ..
        } = input;
        let (default_model, host) = (Arc::clone(&default_model), Arc::clone(&host));
        async move {
            let agent_switched = apply_kiro_agent(&runtime, &model_selection, &host).await?;
            let applied_model =
                apply_kiro_model(&runtime, &model_selection, &default_model, agent_switched)
                    .await?;
            apply_kiro_effort(&runtime, &model_selection, applied_model.as_deref(), &host).await?;
            Ok(applied_model)
        }
        .boxed()
    })
}

/// Evidence that Kiro started the current prompt, so Stop's `session/cancel` is honored: a
/// `turn_start` info update or output only a running prompt produces. Kiro doesn't promise
/// `turn_start`, so Stop gives up after `KIRO_CANCEL_HOLD_BOUND`.
fn is_kiro_prompt_activity(update: &Value) -> bool {
    match update["sessionUpdate"].as_str() {
        Some(
            "agent_message_chunk"
            | "agent_message"
            | "agent_thought_chunk"
            | "agent_thought"
            | "tool_call"
            | "tool_call_update"
            | "tool_call_content_chunk"
            | "plan_update",
        ) => true,
        Some("session_info_update") => update["_meta"]["kiro"]["kind"] == "turn_start",
        _ => false,
    }
}

/// Past the 0-0.5 s window where TinBane saw cancels dropped, and the 1.5 s cancel they saw
/// honored.
const KIRO_CANCEL_HOLD_BOUND: Duration = Duration::from_secs(2);

/// Kiro 2.31 fetches an Identity Center account's cloud config as a tool call of its own around
/// session start (reported by @hstern), which can land inside the user's turn. Only the call
/// carries this id; its updates name the call.
const KIRO_CLOUD_CONFIG_TOOL_ID: &str = "fetch_cloud_config";

/// `makeKiroCloudConfigFilter`: drops Kiro's cloud-config tool call and every update that follows
/// it.
fn make_kiro_cloud_config_filter() -> impl Fn(&Value) -> bool + Send + Sync {
    let running = Mutex::new(HashSet::new());
    move |notification| {
        let update = &notification["update"];
        if !matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update" | "tool_call_content_chunk")
        ) {
            return false;
        }
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let key = (
            text(&notification["sessionId"]),
            text(&update["toolCallId"]),
        );
        let mut running = lock(&running);
        if update["_meta"]["kiro"]["toolId"] == KIRO_CLOUD_CONFIG_TOOL_ID {
            running.insert(key.clone());
        } else if !running.contains(&key) {
            return false;
        }
        if matches!(update["status"].as_str(), Some("completed" | "failed")) {
            running.remove(&key);
        }
        true
    }
}

const KIRO_STEERING_NOTE: &str = "[STEERING steer-";

/// Length of the longest end of `text` that could still grow into the steering note.
fn steering_note_prefix_length(text: &str) -> usize {
    (1..KIRO_STEERING_NOTE.len())
        .rev()
        .find(|length| text.ends_with(&KIRO_STEERING_NOTE[..*length]))
        .unwrap_or(0)
}

#[derive(Default)]
struct SteeringNote {
    held: String,
    in_note: bool,
}

impl SteeringNote {
    /// What `text` adds to the visible reply.
    fn strip(&mut self, text: &str) -> String {
        let joined = std::mem::take(&mut self.held) + text;
        let mut pending = joined.as_str();
        let mut visible = String::new();
        while !pending.is_empty() {
            if self.in_note {
                let Some(end) = pending.find(']') else { break };
                pending = &pending[end + 1..];
                self.in_note = false;
                continue;
            }
            if let Some(start) = pending.find(KIRO_STEERING_NOTE) {
                visible.push_str(js_trim_end(&pending[..start]));
                pending = &pending[start + KIRO_STEERING_NOTE.len()..];
                self.in_note = true;
                continue;
            }
            let (shown, held) =
                pending.split_at(pending.len() - steering_note_prefix_length(pending));
            visible.push_str(shown);
            held.clone_into(&mut self.held);
            break;
        }
        visible
    }
}

/// `makeKiroSteeringNoteFilter`: after an injected steer, Kiro's model ends its reply with a
/// `[STEERING steer-…: …]` note meant for Kiro's own UI. This drops it from the streamed text,
/// holding back a chunk end that may be the start of the note until the next chunk shows otherwise.
fn make_kiro_steering_note_filter() -> impl Fn(Value) -> Value + Send + Sync {
    let sessions: Mutex<HashMap<String, SteeringNote>> = Mutex::default();
    move |mut notification| {
        let session_id = notification["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let update = &notification["update"];
        let mut sessions = lock(&sessions);
        if update["sessionUpdate"] == "session_info_update" {
            match update["_meta"]["kiro"]["kind"].as_str() {
                Some("steering_injected") => {
                    sessions.insert(session_id, SteeringNote::default());
                }
                Some("steering_cleared") => {
                    sessions.remove(&session_id);
                }
                _ => {}
            }
            return notification;
        }
        if update["sessionUpdate"] == "agent_message_chunk"
            && update["content"]["type"] == "text"
            && let Some(note) = sessions.get_mut(&session_id)
            && let Some(text) = update["content"]["text"].as_str()
        {
            let visible = note.strip(text);
            notification["update"]["content"]["text"] = json!(visible);
        }
        notification
    }
}

struct KiroAgentSubtask {
    id: String,
    kind: Option<String>,
}

fn decode_kiro_agent_subtask(meta: Option<&Value>) -> Option<KiroAgentSubtask> {
    let kiro = meta?.get("kiro")?;
    Some(KiroAgentSubtask {
        id: kiro.get("agentSubtaskId")?.as_str()?.to_owned(),
        kind: match kiro.get("kind") {
            None => None,
            Some(kind) => Some(kind.as_str()?.to_owned()),
        },
    })
}

/// Kiro runs sub-agents inside the parent's session: frames from an `invoke_sub_agent` call carry
/// `_meta.kiro.agentSubtaskId`, and routing them to that id as their session gives the shared
/// adapter the child to project.
fn normalize_kiro_session_update(mut notification: Value) -> Value {
    let subtask = decode_kiro_agent_subtask(notification["update"].get("_meta"));
    if let Some(subtask) = subtask
        && subtask.kind.as_deref() != Some("agent-subtask")
    {
        notification["sessionId"] = json!(subtask.id);
    }
    notification
}

/// The `invoke_sub_agent` call; it completes with the sub-agent's final response.
fn extract_kiro_subagent_update(tool: &AcpToolCallState) -> Option<AcpAdapterV2SubagentUpdate> {
    let subtask = decode_kiro_agent_subtask(tool.data.get("meta"))
        .filter(|subtask| subtask.kind.as_deref() == Some("agent-subtask"))?;
    let input = tool.data.get("rawInput").and_then(|input| {
        let text = |key: &str| input.get(key)?.as_str().map(str::to_owned);
        Some((text("name")?, text("prompt")?))
    });
    let (title, prompt) = match input {
        Some((name, prompt)) => (Some(name), prompt),
        None => (
            None,
            tool.title
                .clone()
                .unwrap_or_else(|| "Kiro sub-agent".to_owned()),
        ),
    };
    Some(AcpAdapterV2SubagentUpdate {
        native_task_id: tool.tool_call_id.clone(),
        prompt,
        title,
        model: None,
        status: match tool.status {
            Some(AcpToolCallStatus::Failed) => AcpSubagentUpdateStatus::Failed,
            Some(AcpToolCallStatus::Completed) => AcpSubagentUpdateStatus::Completed,
            _ => AcpSubagentUpdateStatus::Running,
        },
        child_session_id: Some(subtask.id),
        result: tool
            .data
            .get("rawOutput")
            .and_then(Value::as_str)
            .map(str::to_owned),
        suppress_normal_tool: false,
    })
}

/// Kiro's prompt errors carry a message meant for the user (live 2.27: -32000 "The model 'x' is
/// not available. Please select a different model and try again. (Request ID: …)"). Show it instead
/// of the generic failure text; `makeProviderFailure` bounds and redacts it.
fn kiro_prompt_failure(cause: &AcpCause) -> OrchestrationV2ProviderFailure {
    let request_error = cause
        .downcast_ref::<AcpError>()
        .filter(|error| error.tag() == "AcpRequestError");
    let code = request_error.map(|error| error.code.to_string());
    let cause = cause
        .downcast_ref::<AcpError>()
        .map_or_else(|| json!({ "message": cause.to_string() }), acp_error_value);
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&cause),
        message: request_error.map(|error| error.error_message.as_str()),
        code: code.as_deref(),
        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
        ..ProviderFailureInput::default()
    })
}

/// `makeKiroAcpAdapterFlavor`.
fn make_kiro_acp_adapter_flavor(
    options: &KiroAdapterV2Options,
    services: &AcpAdapterV2Services,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpSessionFlavor {
    let make_runtime = options.make_runtime.clone().unwrap_or_else(|| {
        let (settings, environment) = (options.settings.clone(), options.environment.clone());
        Arc::new(move |input: KiroRuntimeInput| {
            let mut environment = environment.clone();
            environment.extend(input.process_environment.clone().unwrap_or_default());
            let cwd = input.cwd.clone();
            make_kiro_acp_runtime(&session_runtime, &settings, environment, &cwd, |spawn| {
                AcpSessionRuntimeOptions::from_adapter_input(input, spawn)
            })
        })
    });
    let mut flavor = AcpSessionFlavor::new(
        KIRO_PROVIDER.to_owned(),
        kiro_provider_capabilities_v2(),
        make_runtime,
    );
    let strip_steering_note = make_kiro_steering_note_filter();
    flavor.runtime_harness = Some("Kiro".to_owned());
    // Kiro V3 loads the user's hooks only when the client opts in. `v2` makes Kiro run them itself;
    // `enabled` alone hands them to the client as `_kiro/hooks/*` requests, which T3 does not
    // answer.
    flavor.client_capabilities_meta =
        Some(json!({ "kiro": { "hooks": { "enabled": true, "v2": true } } }));
    flavor.prompt_failure = Some(Arc::new(kiro_prompt_failure));
    flavor.ignore_session_update = Some(Arc::new(make_kiro_cloud_config_filter()));
    flavor.normalize_session_update = Some(Arc::new(move |notification| {
        vec![strip_steering_note(normalize_kiro_session_update(
            notification,
        ))]
    }));
    flavor.extract_subagent_update = Some(Arc::new(extract_kiro_subagent_update));
    // See `apply_kiro_model_selection`: `model` arrives after session/new.
    flavor.model_option_arrives_late = true;
    flavor.apply_model_selection = Some(apply_kiro_model_selection(
        options.default_model.clone().unwrap_or_else(|| {
            Arc::new(|| std::future::ready(KIRO_FALLBACK_DEFAULT_MODEL.to_owned()).boxed())
        }),
        Arc::clone(&services.host),
    ));
    // The generic option loop runs after the model write, and an agent write there would put the
    // agent's own model back.
    flavor.owned_model_option_ids = Some(vec![
        "reasoningEffort".to_owned(),
        KIRO_AGENT_CONFIG_ID.to_owned(),
    ]);
    // With Autopilot off (Supervised) Kiro asks the user to accept a turn's changes before it ends.
    // T3's runtime policy answers its per-tool prompts either way, and a runtime-mode change
    // reopens the session to reapply it.
    flavor.session_config_for_policy = Some(Arc::new(|policy| {
        vec![AcpSessionConfigValue {
            id: KIRO_AUTOPILOT_CONFIG_ID.to_owned(),
            value: kiro_autopilot_value(&acp_runtime_policy(policy)).to_owned(),
        }]
    }));
    // See `is_kiro_prompt_activity`: Kiro 2.27.1 can drop a cancel sent just after `session/prompt`
    // and run the turn to completion.
    flavor.cancel_after_prompt_starts = Some(AcpCancelAfterPromptStarts {
        is_start: Arc::new(is_kiro_prompt_activity),
        bound: KIRO_CANCEL_HOLD_BOUND,
    });
    flavor.permission_disposition = Some(Arc::new(|policy, request| {
        kiro_permission_disposition(&acp_runtime_policy(policy), request)
    }));
    flavor.approval_options = Some(Arc::new(kiro_approval_options));
    flavor.compact_session = Some(kiro_compact_session());
    flavor.steering = Some(kiro_steering());
    flavor.fork_from_turn = Some(kiro_fork_from_turn());
    flavor.assert_complete = options.assert_complete.clone();
    flavor
}

/// `makeKiroAdapterV2`.
pub async fn make_kiro_adapter_v2(
    options: KiroAdapterV2Options,
    services: AcpAdapterV2Services,
    session_runtime: AcpSessionRuntimeLayer,
) -> AcpAdapterV2 {
    let flavor = make_kiro_acp_adapter_flavor(&options, &services, session_runtime);
    make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id: options.instance_id,
            flavor: Arc::new(flavor),
            self_invocation: options.self_invocation,
            client_terminals: None,
            native_logging: options.native_logging,
            continuation_requests: None,
            test_hooks: options.test_hooks,
        },
        services,
    )
    .await
}

/// `create` of `makeKiroAdapterV2Driver(defaultModel)`; `default_model` reads Kiro's id for "Kiro
/// default" from the provider snapshot. Nothing in it can fail here, so it has no
/// `ProviderAdapterDriverCreateError`.
pub async fn create_kiro_adapter_v2(
    input: &ProviderDriverCreateInput<KiroSettings>,
    default_model: KiroDefaultModel,
    services: &AcpDriverServices,
) -> AcpAdapterV2 {
    make_kiro_adapter_v2(
        KiroAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: KiroSettings {
                enabled: input.enabled,
                ..input.config.clone()
            },
            environment: services.merge_environment(&input.environment),
            self_invocation: services.self_invocation.clone(),
            native_logging: Some(services.native_logging(KIRO_PROVIDER)),
            default_model: Some(default_model),
            make_runtime: None,
            assert_complete: None,
            test_hooks: None,
        },
        services.adapter.clone(),
        Arc::clone(&services.session_runtime),
    )
    .await
}

#[cfg(test)]
#[path = "filter_tests.rs"]
mod filter_tests;
