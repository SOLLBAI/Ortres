#![allow(dead_code, clippy::result_large_err, clippy::type_complexity)]

//! Port of `packages/provider-kiro/src/server/adapter.ts` lines 1–310: Kiro's flavor of the ACP
//! adapter. The rest of the file is in `apply_kiro_agent`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, Either, select};
use futures::{FutureExt, StreamExt};
use ortres_shared::js_text::js_trim;
use ortres_shared::node_runtime::SelfInvocation;
use serde_json::{Value, json};

use super::super::server_acp_support::{KIRO_EFFORT_CONFIG_ID, KIRO_MODEL_CONFIG_ID};
use super::super::settings::KiroSettings;
use crate::acp_session_config::collect_session_config_option_values;
use crate::kiro_cli::KIRO_DEFAULT_MODEL_SLUG;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpCompactSession, AcpEffect, AcpForkFromTurn, AcpSteerSendInput, AcpSteering, AcpTask,
};
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2TestHooks, acp_provider_capabilities_v2,
};
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpRuntimeRef, AcpSetConfigOptionOptions, AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session::AcpSessionHost;
use crate::provider_acp::server_adapter::{AcpAdapterV2NativeLogging, AcpAdapterV2RuntimeInput};
use crate::provider_options::{
    ModelSelection, OptionValue, get_model_selection_string_option_value,
};
use crate::server_acp_session_router::AcpError;

pub const KIRO_PROVIDER: &str = "kiro";
const KIRO_COMPACT_METHOD: &str = "_kiro/session/compact";
const KIRO_STEER_METHOD: &str = "_session/steer";

/// `KiroProviderCapabilitiesV2`.
pub(super) fn kiro_provider_capabilities_v2() -> Value {
    let mut capabilities = acp_provider_capabilities_v2();
    for (group, name, value) in [
        ("sessions", "supportsModelSwitchInSession", true),
        // Kiro 2.27 and later fork at a turn's prompt (`_meta.kiro.messageId`); see
        // `kiro_fork_from_turn`.
        ("threads", "canForkThread", true),
        ("threads", "canForkFromTurn", true),
        // `_session/steer` waits for the running tool, then Kiro reads the message at its next
        // step.
        ("turns", "supportsActiveSteering", true),
        ("turns", "activeSteeringInterruptsTools", false),
        // `_session/steer` takes a string, so a message with images restarts the turn.
        ("turns", "activeSteeringAcceptsAttachments", false),
        ("tools", "supportsMcpTools", true),
        ("subagents", "supportsSubagents", true),
        ("subagents", "emitsSubagentLifecycle", true),
    ] {
        capabilities[group][name] = json!(value);
    }
    capabilities
}

fn request_error(method: &str, message: &str, data: Value) -> AcpError {
    AcpError {
        code: -32603,
        method: Some(method.to_owned()),
        data: Some(data),
        ..AcpError::invalid_params(message)
    }
}

/// Kiro answers a `/compact` prompt as chat, so T3 compacts with Kiro's own request, on deployments
/// whose `initialize` result lists it among Kiro's extension methods.
pub(super) fn kiro_compact_session() -> AcpCompactSession<AcpRuntimeRef> {
    AcpCompactSession {
        supported: Arc::new(|initialize_result| {
            let methods =
                &initialize_result["agentCapabilities"]["_meta"]["kiro"]["extensionMethods"];
            methods.as_array().is_some_and(|methods| {
                methods.iter().all(Value::is_string)
                    && methods.iter().any(|method| method == KIRO_COMPACT_METHOD)
            })
        }),
        compact: Arc::new(|runtime, session_id| {
            async move {
                let result = runtime
                    .request(KIRO_COMPACT_METHOD, json!({ "sessionId": session_id }))
                    .await?;
                if result["success"] == true {
                    return Ok(());
                }
                Err(request_error(
                    KIRO_COMPACT_METHOD,
                    "Kiro could not compact the conversation.",
                    result,
                ))
            }
            .boxed()
        }),
    }
}

/// Kiro's info update of `kind`, with its `_meta.kiro[key]`.
fn kiro_info(notification: &Value, kind: &str, key: &str) -> Option<String> {
    let update = &notification["update"];
    let kiro = &update["_meta"]["kiro"];
    (update["sessionUpdate"] == "session_info_update" && kiro["kind"] == kind)
        .then(|| kiro[key].as_str().map(str::to_owned))
        .flatten()
}

/// Kiro queues a steer, then reports `steering_injected` with its id once the model reads it.
pub(super) fn kiro_steering() -> AcpSteering<AcpRuntimeRef> {
    AcpSteering {
        send: Arc::new(|input: AcpSteerSendInput<AcpRuntimeRef>| {
            async move {
                let result = input
                    .runtime
                    .request(
                        KIRO_STEER_METHOD,
                        json!({ "sessionId": input.session_id, "message": input.text }),
                    )
                    .await?;
                match result["messageId"].as_str() {
                    Some(message_id) if result["queued"] == true => Ok(Some(message_id.to_owned())),
                    _ => Err(request_error(
                        KIRO_STEER_METHOD,
                        "Kiro did not queue the steering message.",
                        result,
                    )),
                }
            }
            .boxed()
        }),
        injected_steer_id: Some(Arc::new(|notification| {
            kiro_info(notification, "steering_injected", "messageId")
        })),
    }
}

/// Kiro assigns each prompt a `userMessageId`, and `session/fork` with that id keeps the session up
/// to and including the reply to that prompt.
pub(super) fn kiro_fork_from_turn() -> AcpForkFromTurn {
    AcpForkFromTurn {
        supported: Arc::new(|initialize_result| {
            let fork = &initialize_result["agentCapabilities"]["sessionCapabilities"]["fork"];
            fork["_meta"]["kiro"]["messageId"] == true
        }),
        native_turn_id: Arc::new(|notification| {
            kiro_info(notification, "user_message_id_assigned", "userMessageId")
        }),
        fork_meta: Arc::new(|message_id| json!({ "kiro": { "messageId": message_id } })),
    }
}

pub type KiroRuntimeInput = AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>;

/// Kiro's id for "Kiro default" (the provider snapshot's `--list-models` default).
pub type KiroDefaultModel = Arc<dyn Fn() -> BoxFuture<'static, String> + Send + Sync>;

/// `KiroAdapterV2Options`.
pub struct KiroAdapterV2Options {
    pub instance_id: String,
    pub settings: KiroSettings,
    pub environment: HashMap<String, String>,
    pub self_invocation: SelfInvocation,
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
    /// Absent, it is `auto`.
    pub default_model: Option<KiroDefaultModel>,
    /// Replaces the `kiro-cli` launch (replay tests). Kiro's session setup still applies.
    pub make_runtime: Option<AcpTask<KiroRuntimeInput, Result<AcpRuntimeRef, AcpError>>>,
    pub assert_complete: Option<AcpEffect<Result<(), AcpError>>>,
    pub test_hooks: Option<AcpAdapterV2TestHooks>,
}

/// Kiro's `model` option once it advertises one.
fn find_kiro_model_option(config_options: &[Value]) -> Option<&Value> {
    config_options
        .iter()
        .find(|option| option["id"] == KIRO_MODEL_CONFIG_ID || option["category"] == "model")
}

/// The model that Kiro's `model` select runs.
fn current_kiro_model(config_options: &[Value]) -> Option<&str> {
    find_kiro_model_option(config_options)
        .filter(|option| option["type"] == "select")?["currentValue"]
        .as_str()
}

/// Kiro selects models only through its `model` config option; "default" is Kiro's own default. The
/// write goes to `model` even before Kiro advertises it, and for unlisted ids: Kiro fails the next
/// prompt on a model it can't use.
pub(super) async fn apply_kiro_model(
    runtime: &AcpRuntimeRef,
    model_selection: &ModelSelection,
    default_model: &KiroDefaultModel,
    agent_switched: bool,
) -> Result<Option<String>, AcpError> {
    let options = runtime.get_config_options().await;
    let current = current_kiro_model(&options).map(str::to_owned);
    let selected = js_trim(&model_selection.model);
    let is_default = selected.is_empty() || selected == KIRO_DEFAULT_MODEL_SLUG;
    // Before Kiro advertises `model` the session is new, so it already runs Kiro's default, unless
    // an agent switch just moved it to the agent's model.
    if is_default && current.is_none() && !agent_switched {
        return Ok(None);
    }
    let requested = if is_default {
        default_model().await
    } else {
        selected.to_owned()
    };
    if current.as_ref() == Some(&requested) {
        return Ok(current);
    }
    let config_id = find_kiro_model_option(&options)
        .and_then(|option| option["id"].as_str())
        .unwrap_or(KIRO_MODEL_CONFIG_ID);
    runtime
        .set_config_option(
            config_id,
            OptionValue::String(requested.clone()),
            AcpSetConfigOptionOptions {
                allow_unlisted_value: true,
                ..AcpSetConfigOptionOptions::default()
            },
        )
        .await?;
    Ok(Some(requested))
}

/// Bound on waiting for Kiro to advertise the model T3 just wrote. Kiro 2.27.0 sent it 40-90 ms
/// after the write's result.
const KIRO_MODEL_ADVERT_BOUND: Duration = Duration::from_secs(2);

/// Writes the thread's effort to Kiro's `effortLevel` once Kiro advertises the written model, since
/// Kiro ignores the option before then and resets it on a model change. Levels the model doesn't
/// offer are not sent. A rejected write or no advert within the bound keeps Kiro's level rather than
/// failing the turn.
pub(super) async fn apply_kiro_effort(
    runtime: &AcpRuntimeRef,
    model_selection: &ModelSelection,
    applied_model: Option<&str>,
    host: &Arc<dyn AcpSessionHost>,
) -> Result<(), AcpError> {
    let Some(requested) =
        get_model_selection_string_option_value(Some(model_selection), "reasoningEffort")
    else {
        return Ok(());
    };
    let mut advertised = runtime.config_option_changes().filter(|options| {
        let runs_it = applied_model.is_none() || current_kiro_model(options) == applied_model;
        std::future::ready(runs_it)
    });
    let advertised = match select(advertised.next(), host.sleep(KIRO_MODEL_ADVERT_BOUND)).await {
        Either::Left((options, _)) => options,
        Either::Right(_) => None,
    };
    let Some(advertised) = advertised else {
        host.log_warning(
            "Kiro did not advertise the model's reasoning effort",
            json!({ "waitedForWrittenModel": applied_model.is_some() }),
        );
        return Ok(());
    };
    let offered = advertised
        .iter()
        .find(|option| option["id"] == KIRO_EFFORT_CONFIG_ID)
        .is_some_and(|option| {
            option["type"] == "select"
                && collect_session_config_option_values(option).contains(&requested)
        });
    if !offered {
        return Ok(());
    }
    let written = runtime
        .set_config_option(
            KIRO_EFFORT_CONFIG_ID,
            OptionValue::String(requested.clone()),
            AcpSetConfigOptionOptions::default(),
        )
        .await;
    match written {
        Err(error) if error.tag() == "AcpRequestError" => {
            // `requested` is one of the levels Kiro just advertised, so it is safe to log.
            host.log_warning(
                "Kiro rejected the reasoning effort",
                json!({ "value": requested, "code": error.code }),
            );
            Ok(())
        }
        written => written.map(|_| ()),
    }
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod adapter_tests;
