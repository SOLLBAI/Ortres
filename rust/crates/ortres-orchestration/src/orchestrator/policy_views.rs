//! Records as [`crate::command_policy`] and [`crate::model_switch`] declare them.

use ortres_shared::js_text::js_trim;

use super::prelude::*;
use crate::command_policy::{
    ChatAttachment, IdentityCapabilities, OrchestrationMessage,
    OrchestrationV2ProviderCapabilities, OrchestrationV2ThreadProjection, ProviderSession,
    ProviderThread, ProviderTurn, ThreadsCapabilities, TurnsCapabilities,
};
use crate::model_switch::{self, ModelSelection, ThreadProjection};

/// `isActiveRun`.
pub(crate) fn is_active_run(run: &Value) -> bool {
    matches!(
        text(run, "status"),
        Some("preparing" | "starting" | "running" | "waiting")
    )
}

/// `isNativeMaintenanceCommand`: `message` has a `text` and `attachments`.
pub(crate) fn is_native_maintenance_command(message: &Value) -> bool {
    list(message, "attachments").is_empty()
        && matches!(
            js_trim(required(message, "text")).to_lowercase().as_str(),
            "/compact" | "/logout"
        )
}

/// `OrchestrationV2ProviderCapabilities`, as [`crate::command_policy`] asks about it.
pub(crate) fn policy_capabilities(capabilities: &Value) -> OrchestrationV2ProviderCapabilities {
    let turns = &capabilities["turns"];
    let threads = &capabilities["threads"];
    OrchestrationV2ProviderCapabilities {
        turns: TurnsCapabilities {
            supports_active_steering: turns["supportsActiveSteering"] == true,
            supports_queued_messages: turns["supportsQueuedMessages"] == true,
            supports_steering_by_interrupt_restart: turns["supportsSteeringByInterruptRestart"]
                == true,
            supports_interrupt: turns["supportsInterrupt"] == true,
            exposes_native_turn_id: turns["exposesNativeTurnId"] == true,
        },
        threads: ThreadsCapabilities {
            can_fork_while_source_running: threads["canForkWhileSourceRunning"].as_bool(),
            can_fork_thread: threads["canForkThread"] == true,
            can_fork_from_turn: threads["canForkFromTurn"] == true,
        },
        identity: IdentityCapabilities {
            native_thread_ids: required(&capabilities["identity"], "nativeThreadIds").to_owned(),
        },
    }
}

/// The projection that [`crate::command_policy`] resolves a message's mode against.
pub(crate) fn policy_projection(
    projection: &ThreadRecords,
) -> Dispatched<OrchestrationV2ThreadProjection> {
    let owned = |row: &Value, key: &str| text(row, key).map(str::to_owned);
    Ok(OrchestrationV2ThreadProjection {
        runs: projection
            .runs
            .iter()
            .map(command_policy_run)
            .collect::<Result<_, _>>()?,
        messages: projection
            .messages
            .iter()
            .map(|message| OrchestrationMessage {
                id: required(message, "id").to_owned(),
                text: required(message, "text").to_owned(),
                attachments: policy_attachments(message),
            })
            .collect(),
        provider_threads: projection
            .provider_threads
            .iter()
            .map(|thread| ProviderThread {
                id: required(thread, "id").to_owned(),
                provider_session_id: owned(thread, "providerSessionId"),
            })
            .collect(),
        provider_sessions: projection
            .provider_sessions
            .iter()
            .map(|session| ProviderSession {
                id: required(session, "id").to_owned(),
                capabilities: policy_capabilities(&session["capabilities"]),
            })
            .collect(),
        provider_turns: projection
            .provider_turns
            .iter()
            .filter_map(|turn| {
                Some(ProviderTurn {
                    run_attempt_id: owned(turn, "runAttemptId")?,
                    status: required(turn, "status").to_owned(),
                })
            })
            .collect(),
    })
}

pub(crate) fn policy_attachments(message: &Value) -> Vec<ChatAttachment> {
    list(message, "attachments")
        .iter()
        .map(|attachment| ChatAttachment {
            extra: attachment.as_object().cloned().unwrap_or_default(),
        })
        .collect()
}

fn decoded_selection(thread: &Value, selection: &Value) -> Dispatched<ModelSelection> {
    serde_json::from_value(selection.clone()).map_err(projection_error(required(thread, "id")))
}

/// `modelSelectionsEqual`.
pub(crate) fn model_selections_equal(left: &Value, right: &Value) -> bool {
    match (
        serde_json::from_value(left.clone()),
        serde_json::from_value(right.clone()),
    ) {
        (Ok(left), Ok(right)) => model_switch::model_selections_equal(&left, &right),
        _ => left == right,
    }
}

/// `modelSwitchSince`, as the fields to spread into a user message's turn item.
pub(crate) fn model_switch_since(
    projection: &ThreadRecords,
    to: &Value,
    baseline: Option<&Value>,
) -> Dispatched<Value> {
    let thread = &projection.thread;
    let recorded = ThreadProjection {
        runs: projection
            .runs
            .iter()
            .map(model_switch_run)
            .collect::<Result<_, _>>()?,
        turn_items: projection
            .turn_items
            .iter()
            .filter(|item| text(item, "type") == Some("user_message"))
            .map(|item| {
                serde_json::from_value(item.clone())
                    .map_err(projection_error(required(thread, "id")))
            })
            .collect::<Result<_, _>>()?,
    };
    let to = decoded_selection(thread, to)?;
    let baseline = baseline
        .map(|baseline| decoded_selection(thread, baseline))
        .transpose()?;
    let switched = model_switch::model_switch_since(&recorded, &to, baseline.as_ref());
    Ok(match switched {
        None => json!({}),
        Some(switched) => {
            json!({"modelSwitch": serde_json::to_value(switched).map_err(projection_error(required(thread, "id")))?})
        }
    })
}

/// The records as the JSON of `OrchestrationV2ThreadProjection`, for the services that take one.
pub(crate) fn projection_value(projection: &ThreadRecords) -> Value {
    json!({
        "thread": projection.thread,
        "runs": projection.runs,
        "attempts": projection.attempts,
        "nodes": projection.nodes,
        "subagents": projection.subagents,
        "plans": projection.plans,
        "messages": projection.messages,
        "turnItems": projection.turn_items,
        "providerSessions": projection.provider_sessions,
        "providerThreads": projection.provider_threads,
        "providerTurns": projection.provider_turns,
        "runtimeRequests": projection.runtime_requests,
        "checkpointScopes": projection.checkpoint_scopes,
        "checkpoints": projection.checkpoints,
        "contextHandoffs": projection.context_handoffs,
        "contextTransfers": projection.context_transfers,
    })
}
