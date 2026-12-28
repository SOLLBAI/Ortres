#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 787–1111.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::node_runtime::SelfInvocation;
use serde_json::{Value, json};

use super::acp_model_selection_error::{AcpAdapterV2Flavor, AcpEffect, AcpForkFromTurn};
use super::{AcpAdapterV2NativeLogging, AcpCallback};
use crate::acp_session_config::find_model_config_option;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_input::ProviderAdapterV2TurnMessage;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2ForkThreadInput;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_failure::encode_uri_component;

/// `AcpNegotiatedFlag`: fixed, or read from the `initialize` result.
#[derive(Clone)]
pub enum AcpNegotiatedFlag {
    Fixed(bool),
    Negotiated(Arc<dyn Fn(&Value) -> bool + Send + Sync>),
}

/// `AcpSubagentSessionEvent["status"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpChildSessionStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl AcpChildSessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `AcpSubagentSessionEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpSubagentSessionEvent {
    State {
        child_session_id: String,
        parent_session_id: String,
        status: AcpChildSessionStatus,
        result: Option<String>,
    },
    Delegation {
        child_session_id: String,
        parent_session_id: Option<String>,
        delegation_id: String,
        prompt: String,
    },
}

/// `AcpAdapterV2SubagentUpdate["status"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpSubagentUpdateStatus {
    Pending,
    Running,
    Idle,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl AcpSubagentUpdateStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Idle => "idle",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `AcpAdapterV2SubagentUpdate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAdapterV2SubagentUpdate {
    pub native_task_id: String,
    pub prompt: String,
    pub title: Option<String>,
    pub model: Option<String>,
    pub status: AcpSubagentUpdateStatus,
    pub child_session_id: Option<String>,
    pub result: Option<String>,
    /// Only a TypeScript `false` shows the tool too, so a flavor that leaves it out means `true`.
    pub suppress_normal_tool: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AcpAdapterV2ClientTerminals {
    pub environment: Option<HashMap<String, String>>,
    pub shell_commands: Option<bool>,
}

/// `testHooks.onNativeResponseLifecycle`'s event; `event_type` is the TS `type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpNativeResponseLifecycleEvent {
    pub generation: Option<u64>,
    pub request_id: Option<String>,
    pub event_type: &'static str,
}

#[derive(Clone, Default)]
pub struct AcpAdapterV2TestHooks {
    pub on_deferred_finalize_scheduled: Option<AcpCallback<Duration>>,
    pub on_cancel_held: Option<AcpEffect<()>>,
    pub after_prompt_wire_settled: Option<AcpEffect<()>>,
    pub after_prompt_settled_with_background_work: Option<AcpEffect<()>>,
    pub after_prompt_callback: Option<AcpEffect<()>>,
    pub on_native_response_lifecycle: Option<AcpCallback<AcpNativeResponseLifecycleEvent>>,
}

/// `AcpAdapterV2Options`.
pub struct AcpAdapterV2Options<Runtime, Pool = ()> {
    pub instance_id: String,
    pub flavor: Arc<AcpAdapterV2Flavor<Runtime, Pool>>,
    pub self_invocation: SelfInvocation,
    pub client_terminals: Option<AcpAdapterV2ClientTerminals>,
    /// Receives the thread id.
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
    /// `continuationRequests.offer`.
    pub continuation_requests: Option<AcpCallback<ProviderContinuationRequest>>,
    pub test_hooks: Option<AcpAdapterV2TestHooks>,
}

/// `readNegotiatedFlag`.
pub fn read_negotiated_flag(flag: Option<&AcpNegotiatedFlag>, initialize_result: &Value) -> bool {
    match flag {
        Some(AcpNegotiatedFlag::Negotiated(read)) => read(initialize_result),
        Some(AcpNegotiatedFlag::Fixed(value)) => *value,
        None => false,
    }
}

/// `acpSupportsImagePrompts`.
pub fn acp_supports_image_prompts(
    flavor_supports_image_prompts: Option<bool>,
    negotiated_image: Option<bool>,
) -> bool {
    flavor_supports_image_prompts == Some(true) || negotiated_image == Some(true)
}

/// `acpScopedNativeId`.
pub fn acp_scoped_native_id(instance_id: &str, native_id: &str) -> String {
    format!(
        "provider-instance:{}:{native_id}",
        encode_uri_component(instance_id)
    )
}

/// `acpProviderItemNativeId`.
pub fn acp_provider_item_native_id(
    instance_id: &str,
    item_identity_version: Option<u8>,
    native_id: &str,
) -> String {
    if item_identity_version == Some(2) {
        acp_scoped_native_id(instance_id, native_id)
    } else {
        native_id.to_owned()
    }
}

/// `AcpProviderCapabilitiesV2`.
pub fn acp_provider_capabilities_v2() -> Value {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": false,
            "supportsModelSwitchInSession": false,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": false,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": false,
            "canRollbackThread": true,
            "canForkThread": false,
            "canForkFromTurn": false,
            "canForkFromSubagentThread": false,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": false,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": false,
            "supportsActiveSteering": false,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": false,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": false,
            "supportsDynamicToolCallbacks": false,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": false,
            "approvalsHaveNativeRequestIds": false,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": false,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": false,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": false,
        },
        "subagents": {
            "supportsSubagents": false,
            "exposesSubagentThreadIds": false,
            "emitsSubagentLifecycle": false,
            "canWaitForSubagents": false,
            "canCloseSubagents": false,
            "canForkSubagentThread": false,
        },
        "context": {
            "acceptsSystemContext": false,
            "acceptsDeveloperContext": false,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": true,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            // ACP lacks truncation; rollback starts a fresh agent session and turn start replays
            // the kept history.
            "providerCanRollbackConversation": false,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": false,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "weak",
            "nativeItemIds": "weak",
            "nativeRequestIds": "weak",
        },
        "runtimePolicy": {
            "enforcement": "client-boundary",
        },
    })
}

/// `canSwitchModelInSession`.
pub fn can_switch_model_in_session(config_options: Option<&Value>, models: Option<&Value>) -> bool {
    find_model_config_option(config_options).is_some()
        || models.is_some_and(|models| !models.is_null())
}

pub const STEER_DELIVERY_BOUND: Duration = Duration::from_secs(2);

/// What `forkFromTurnMetaFor` answers: `undefined`, the flavor's `_meta`, or `null`.
#[derive(Debug, Clone, PartialEq)]
pub enum AcpForkFromTurnMeta {
    /// Fork the session head.
    Head,
    Turn(Value),
    /// The agent can't fork there.
    Unavailable,
}

fn text_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `session/fork` `_meta` for a fork from `provider_turn_id`.
pub fn fork_from_turn_meta_for(
    driver: &str,
    fork_from_turn: Option<&AcpForkFromTurn>,
    can_fork_from_turn: bool,
    fork_input: &ProviderAdapterV2ForkThreadInput,
) -> AcpForkFromTurnMeta {
    let Some(provider_turn_id) = fork_input.provider_turn_id.as_deref() else {
        return AcpForkFromTurnMeta::Head;
    };
    let thread_id = text_field(&fork_input.source_provider_thread, "id");
    let turns: Vec<&Value> = fork_input
        .source_provider_turns
        .iter()
        .flatten()
        .filter(|turn| text_field(turn, "providerThreadId") == thread_id)
        .collect();
    let Some(target) = turns
        .iter()
        .find(|turn| text_field(turn, "id") == Some(provider_turn_id))
    else {
        return AcpForkFromTurnMeta::Unavailable;
    };
    let ordinal = |turn: &Value| turn.get("ordinal").and_then(Value::as_f64);
    let last = ordinal(target);
    if turns.iter().all(|turn| ordinal(turn) <= last) {
        return AcpForkFromTurnMeta::Head;
    }
    let Some(fork_from_turn) = fork_from_turn.filter(|_| can_fork_from_turn) else {
        return AcpForkFromTurnMeta::Unavailable;
    };
    let Some(native) = target.get("nativeTurnRef").filter(|value| !value.is_null()) else {
        return AcpForkFromTurnMeta::Unavailable;
    };
    match text_field(native, "nativeId") {
        Some(native_id)
            if text_field(native, "driver") == Some(driver)
                && text_field(native, "strength") == Some("strong") =>
        {
            AcpForkFromTurnMeta::Turn((fork_from_turn.fork_meta)(native_id))
        }
        _ => AcpForkFromTurnMeta::Unavailable,
    }
}

/// `isCompactionMessage`.
pub fn is_compaction_message(message: &ProviderAdapterV2TurnMessage) -> bool {
    js_trim(&message.text) == "/compact" && message.attachments.is_empty()
}

/// `/compact`, optionally followed by preservation instructions that some agents accept.
pub fn is_compact_command(message: &ProviderAdapterV2TurnMessage) -> bool {
    js_trim(&message.text)
        .strip_prefix("/compact")
        .is_some_and(|rest| rest.chars().next().is_none_or(is_js_space))
        && message.attachments.is_empty()
}

/// `negotiatedCapabilities`.
pub fn negotiated_capabilities(
    base: &Value,
    started: &AcpSessionRuntimeStartResult,
    model_option_arrives_late: bool,
    forks_from_turn: bool,
    steers_with_prompt: bool,
) -> Value {
    let agent = started.initialize_result.get("agentCapabilities");
    let session = agent.and_then(|agent| agent.get("sessionCapabilities"));
    let setup = &started.session_setup_result;
    let can_switch_model = model_option_arrives_late
        || can_switch_model_in_session(setup.get("configOptions"), setup.get("models"));
    let can_load = agent.and_then(|agent| agent.get("loadSession")) == Some(&Value::Bool(true));
    let can_fork = session
        .and_then(|session| session.get("fork"))
        .is_some_and(|fork| !fork.is_null());
    let active_steering = base["turns"]["supportsActiveSteering"] == true || steers_with_prompt;
    let mut capabilities = base.as_object().cloned().unwrap_or_default();
    let mut patch = |section: &str, values: &[(&str, bool)]| {
        let mut object = capabilities
            .get(section)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in values {
            object.insert((*key).to_owned(), Value::Bool(*value));
        }
        capabilities.insert(section.to_owned(), Value::Object(object));
    };
    patch(
        "sessions",
        &[("supportsModelSwitchInSession", can_switch_model)],
    );
    patch(
        "threads",
        &[
            ("canReadThreadSnapshot", can_load),
            ("canForkThread", can_fork),
            ("canForkFromTurn", can_fork && forks_from_turn),
        ],
    );
    patch("turns", &[("supportsActiveSteering", active_steering)]);
    patch("tools", &[("supportsMcpTools", true)]);
    patch(
        "checkpointing",
        &[("providerCanReadConversationSnapshot", can_load)],
    );
    Value::Object(capabilities)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider_adapter_input::{OrchestrationV2Actor, OrchestrationV2CreationSource};

    #[test]
    fn reads_fixed_and_negotiated_flags() {
        let result = json!({"agentInfo": {"name": "kiro"}});
        let named = AcpNegotiatedFlag::Negotiated(Arc::new(|result: &Value| {
            result["agentInfo"]["name"] == "kiro"
        }));
        assert!(read_negotiated_flag(Some(&named), &result));
        assert!(read_negotiated_flag(
            Some(&AcpNegotiatedFlag::Fixed(true)),
            &result
        ));
        assert!(!read_negotiated_flag(
            Some(&AcpNegotiatedFlag::Fixed(false)),
            &result
        ));
        assert!(!read_negotiated_flag(None, &result));
        assert!(acp_supports_image_prompts(Some(true), None));
        assert!(acp_supports_image_prompts(None, Some(true)));
        assert!(!acp_supports_image_prompts(Some(false), None));
    }

    #[test]
    fn scopes_native_ids_to_the_instance() {
        assert_eq!(
            acp_scoped_native_id("a b:c", "s:1"),
            "provider-instance:a%20b%3Ac:s:1"
        );
        assert_eq!(acp_provider_item_native_id("a", None, "n"), "n");
        assert_eq!(
            acp_provider_item_native_id("a", Some(2), "n"),
            "provider-instance:a:n"
        );
    }

    fn message(text: &str, attachments: Vec<Value>) -> ProviderAdapterV2TurnMessage {
        ProviderAdapterV2TurnMessage {
            message_id: "m".to_owned(),
            text: text.to_owned(),
            attachments,
            created_by: OrchestrationV2Actor::User,
            creation_source: OrchestrationV2CreationSource::Web,
            scheduled_task_id: None,
            sender_thread_id: None,
        }
    }

    #[test]
    fn recognizes_compact_messages() {
        assert!(is_compaction_message(&message(" /compact\n", vec![])));
        assert!(!is_compaction_message(&message("/compact keep", vec![])));
        assert!(is_compact_command(&message("/compact keep", vec![])));
        assert!(!is_compact_command(&message("/compactor", vec![])));
        assert!(!is_compact_command(&message("/compact", vec![json!({})])));
    }

    #[test]
    fn forks_from_a_turn_only_when_the_agent_named_it() {
        let fork = AcpForkFromTurn {
            supported: Arc::new(|_| true),
            native_turn_id: Arc::new(|_| None),
            fork_meta: Arc::new(|id| json!({ "turn": id })),
        };
        let turn = |id: &str, ordinal: u64, native: Value| json!({"id": id, "providerThreadId": "t", "ordinal": ordinal, "nativeTurnRef": native});
        let named = json!({"driver": "kiro", "strength": "strong", "nativeId": "n1"});
        let input = |turn_id: Option<&str>| ProviderAdapterV2ForkThreadInput {
            source_provider_thread: json!({"id": "t"}),
            source_provider_turns: Some(vec![
                turn("one", 1, named.clone()),
                turn("two", 2, Value::Null),
                turn("three", 3, Value::Null),
            ]),
            provider_turn_id: turn_id.map(str::to_owned),
            target_thread_id: "target".to_owned(),
            owner_node_id: None,
            model_selection: None,
            runtime_policy: None,
        };
        let meta = |driver: &str, can: bool, turn_id: Option<&str>| {
            fork_from_turn_meta_for(driver, Some(&fork), can, &input(turn_id))
        };
        assert_eq!(meta("kiro", true, None), AcpForkFromTurnMeta::Head);
        assert_eq!(meta("kiro", true, Some("three")), AcpForkFromTurnMeta::Head);
        assert_eq!(
            meta("kiro", true, Some("none")),
            AcpForkFromTurnMeta::Unavailable
        );
        assert_eq!(
            meta("kiro", true, Some("two")),
            AcpForkFromTurnMeta::Unavailable
        );
        assert_eq!(
            meta("kiro", false, Some("one")),
            AcpForkFromTurnMeta::Unavailable
        );
        assert_eq!(
            meta("other", true, Some("one")),
            AcpForkFromTurnMeta::Unavailable
        );
        assert_eq!(
            meta("kiro", true, Some("one")),
            AcpForkFromTurnMeta::Turn(json!({"turn": "n1"}))
        );
    }

    #[test]
    fn negotiates_capabilities_from_the_started_session() {
        let base = acp_provider_capabilities_v2();
        let started = AcpSessionRuntimeStartResult {
            session_id: "s".to_owned(),
            initialize_result: json!({
                "agentCapabilities": {"loadSession": true, "sessionCapabilities": {"fork": {}}},
            }),
            session_setup_result: json!({"models": {"currentModelId": "a"}}),
        };
        let negotiated = negotiated_capabilities(&base, &started, false, true, true);
        assert_eq!(negotiated["sessions"]["supportsModelSwitchInSession"], true);
        assert_eq!(negotiated["threads"]["canReadThreadSnapshot"], true);
        assert_eq!(negotiated["threads"]["canForkThread"], true);
        assert_eq!(negotiated["threads"]["canForkFromTurn"], true);
        assert_eq!(negotiated["turns"]["supportsActiveSteering"], true);
        assert_eq!(negotiated["tools"]["supportsMcpTools"], true);
        assert_eq!(
            negotiated["checkpointing"]["providerCanReadConversationSnapshot"],
            true
        );
        let bare = AcpSessionRuntimeStartResult {
            session_id: "s".to_owned(),
            initialize_result: json!({}),
            session_setup_result: json!({"models": null}),
        };
        let negotiated = negotiated_capabilities(&base, &bare, false, true, false);
        assert_eq!(
            negotiated["sessions"]["supportsModelSwitchInSession"],
            false
        );
        assert_eq!(negotiated["threads"]["canForkFromTurn"], false);
        assert_eq!(negotiated["turns"]["supportsActiveSteering"], false);
        let late = negotiated_capabilities(&base, &bare, true, false, false);
        assert_eq!(late["sessions"]["supportsModelSwitchInSession"], true);
    }
}
