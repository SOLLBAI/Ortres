use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrchestrationV2ProviderFailureClass {
    UsageLimit,
    ProviderError,
    TransportError,
    PermissionError,
    ValidationError,
    Unknown,
}

/// `OrchestrationV2ProviderFailure`. `code` and `retryable` are always written (as `null`
/// when `None`); `reset_at` is left out when `None` and written as `null` when `Some(None)`
/// (`resetAt: null`, which a usage-limited Claude turn without a known reset carries).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2ProviderFailure {
    pub class: OrchestrationV2ProviderFailureClass,
    pub message: String,
    pub code: Option<String>,
    pub retryable: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub reset_at: Option<Option<String>>,
}

/// A field that is present (possibly `null`) deserializes as `Some`; a missing one is `None`
/// through `#[serde(default)]`.
fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// `OrchestrationV2ProviderRetry`. Both counts are always written (`null` when `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2ProviderRetry {
    pub attempt: u64,
    pub max_attempts: Option<u64>,
    pub retry_delay_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThreadDisposition {
    Reusable,
    Broken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SteerStatus {
    Pending,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettledTurnStatus {
    Completed,
    Interrupted,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailedTurnStatus {
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadModelSelectionChange {
    pub id: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ProviderAdapterV2Event {
    #[serde(rename = "app_thread.created")]
    AppThreadCreated(AppThreadCreated),
    #[serde(rename = "provider_session.updated")]
    ProviderSessionUpdated(ProviderSessionUpdated),
    #[serde(rename = "provider_thread.updated")]
    ProviderThreadUpdated(ProviderThreadUpdated),
    #[serde(rename = "thread_model_selection.updated")]
    ThreadModelSelectionUpdated(ThreadModelSelectionUpdated),
    #[serde(rename = "provider_turn.updated")]
    ProviderTurnUpdated(ProviderTurnUpdated),
    #[serde(rename = "node.updated")]
    NodeUpdated(NodeUpdated),
    #[serde(rename = "subagent.updated")]
    SubagentUpdated(SubagentUpdated),
    #[serde(rename = "message.updated")]
    MessageUpdated(MessageUpdated),
    #[serde(rename = "turn_item.updated")]
    TurnItemUpdated(TurnItemUpdated),
    #[serde(rename = "steer.updated")]
    SteerUpdated(SteerUpdated),
    #[serde(rename = "background_work.updated")]
    BackgroundWorkUpdated(BackgroundWorkUpdated),
    #[serde(rename = "background_work.lost")]
    BackgroundWorkLost(BackgroundWorkLost),
    #[serde(rename = "command_output.delta")]
    CommandOutputDelta(CommandOutputDelta),
    #[serde(rename = "prompt_suggestion.updated")]
    PromptSuggestionUpdated(PromptSuggestionUpdated),
    #[serde(rename = "runtime_request.updated")]
    RuntimeRequestUpdated(RuntimeRequestUpdated),
    #[serde(rename = "plan.updated")]
    PlanUpdated(PlanUpdated),
    #[serde(rename = "turn.terminal")]
    TurnTerminal(TurnTerminal),
}

/// Both `turn.terminal` members. `Failed` is tried first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TurnTerminal {
    Failed(TurnTerminalFailed),
    Settled(TurnTerminalSettled),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppThreadCreated {
    pub driver: String,
    pub app_thread: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSessionUpdated {
    pub driver: String,
    pub provider_session: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderThreadUpdated {
    pub driver: String,
    pub provider_thread: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_background_work: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scoped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_native_turn_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadModelSelectionUpdated {
    pub driver: String,
    pub thread_id: String,
    pub instance_id: String,
    pub changes: Vec<ThreadModelSelectionChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTurnUpdated {
    pub driver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub provider_turn: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_runtime_request_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeUpdated {
    pub driver: String,
    pub node: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentUpdated {
    pub driver: String,
    pub subagent: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageUpdated {
    pub driver: String,
    pub message: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnItemUpdated {
    pub driver: String,
    pub turn_item: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_scoped: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SteerUpdated {
    pub driver: String,
    pub thread_id: String,
    pub run_id: String,
    pub message_id: String,
    pub status: SteerStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundWorkUpdated {
    pub driver: String,
    pub provider_turn_id: String,
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundWorkLost {
    pub driver: String,
    pub thread_id: String,
    pub provider_thread_id: String,
    pub tasks: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutputDelta {
    pub driver: String,
    pub thread_id: String,
    pub item_id: String,
    pub chunk: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSuggestionUpdated {
    pub driver: String,
    pub thread_id: String,
    pub run_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRequestUpdated {
    pub driver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub runtime_request: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUpdated {
    pub driver: String,
    pub plan: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnTerminalSettled {
    pub driver: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub run_ordinal: u64,
    pub status: SettledTurnStatus,
    /// Always `null` on the wire for this member.
    pub failure: Option<OrchestrationV2ProviderFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub thread_disposition: ThreadDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_dropped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_runtime_request_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnTerminalFailed {
    pub driver: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub run_ordinal: u64,
    pub failure_item_ordinal: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_item_id: Option<String>,
    pub status: FailedTurnStatus,
    pub failure: OrchestrationV2ProviderFailure,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<OrchestrationV2ProviderRetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_started_at: Option<String>,
    pub thread_disposition: ThreadDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_dropped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_turns_continue: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_runtime_request_ids: Option<Vec<String>>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn round_trip(line: &str) -> ProviderAdapterV2Event {
        let event: ProviderAdapterV2Event = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_string(&event).unwrap(), line);
        event
    }

    #[test]
    fn round_trips_every_union_member_as_node_encoded_it() {
        assert!(matches!(
            round_trip(
                r#"{"type":"steer.updated","driver":"codex","threadId":"thread:a","runId":"run:a","messageId":"message:a","status":"pending"}"#
            ),
            ProviderAdapterV2Event::SteerUpdated(_)
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"background_work.updated","driver":"claudeAgent","providerTurnId":"pt","pending":true}"#
            ),
            ProviderAdapterV2Event::BackgroundWorkUpdated(_)
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"command_output.delta","driver":"codex","threadId":"thread:a","itemId":"turn-item:x","chunk":"line\n"}"#
            ),
            ProviderAdapterV2Event::CommandOutputDelta(_)
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"prompt_suggestion.updated","driver":"claudeAgent","threadId":"thread:a","runId":"run:a","text":"Run the tests"}"#
            ),
            ProviderAdapterV2Event::PromptSuggestionUpdated(_)
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"thread_model_selection.updated","driver":"claudeAgent","threadId":"thread:a","instanceId":"claudeAgent","changes":[{"id":"mode","from":"plan","to":"default"}]}"#
            ),
            ProviderAdapterV2Event::ThreadModelSelectionUpdated(_)
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"background_work.lost","driver":"claudeAgent","threadId":"thread:a","providerThreadId":"provider-thread:a","tasks":[{"command":"npm test","taskId":"task-1","description":"npm test","kind":"command"},{"taskId":"task-2","kind":"subagent"}]}"#
            ),
            ProviderAdapterV2Event::BackgroundWorkLost(_)
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"turn.terminal","driver":"codex","providerThreadId":"provider-thread:a","providerTurnId":"pt","runOrdinal":2,"status":"completed","failure":null,"threadDisposition":"reusable"}"#
            ),
            ProviderAdapterV2Event::TurnTerminal(TurnTerminal::Settled(_))
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"turn.terminal","driver":"codex","providerThreadId":"provider-thread:a","providerTurnId":"pt","runOrdinal":2,"status":"interrupted","failure":null,"reason":"user","threadDisposition":"broken","promptDropped":true,"retainedRuntimeRequestIds":["req-1"]}"#
            ),
            ProviderAdapterV2Event::TurnTerminal(TurnTerminal::Settled(_))
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"turn.terminal","driver":"codex","providerThreadId":"provider-thread:a","providerTurnId":"pt","runOrdinal":2,"failureItemOrdinal":9,"failureItemId":"turn-item:f","status":"failed","failure":{"class":"provider_error","message":"Provider failed","code":null,"retryable":true},"retry":{"attempt":2,"maxAttempts":5,"retryDelayMs":1000},"retryStartedAt":"2026-06-22T12:00:00.000Z","threadDisposition":"reusable","childTurnsContinue":true}"#
            ),
            ProviderAdapterV2Event::TurnTerminal(TurnTerminal::Failed(_))
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"turn.terminal","driver":"codex","providerThreadId":"provider-thread:a","providerTurnId":"pt","runOrdinal":1,"failureItemOrdinal":4,"status":"failed","failure":{"class":"usage_limit","message":"limit","code":null,"retryable":null,"resetAt":"2026-06-23T00:00:00.000Z"},"threadDisposition":"broken"}"#
            ),
            ProviderAdapterV2Event::TurnTerminal(TurnTerminal::Failed(_))
        ));
        assert!(matches!(
            round_trip(
                r#"{"type":"turn_item.updated","driver":"codex","turnItem":{"id":"turn-item:provider:codex:native-item:terminal-failure%3Apt","threadId":"thread:f","runId":"run:f","nodeId":null,"providerThreadId":"provider-thread:f","providerTurnId":"pt","nativeItemRef":null,"parentItemId":null,"ordinal":3,"status":"failed","title":"Provider error","startedAt":"2026-06-22T12:05:00.000Z","completedAt":"2026-06-22T12:05:00.000Z","updatedAt":"2026-06-22T12:05:00.000Z","type":"error","failure":{"class":"provider_error","message":"Provider failed","code":null,"retryable":true}},"sessionScoped":true}"#
            ),
            ProviderAdapterV2Event::TurnItemUpdated(_)
        ));
    }

    #[test]
    fn writes_built_events_in_wire_key_order() {
        let event = ProviderAdapterV2Event::SteerUpdated(SteerUpdated {
            status: SteerStatus::Completed,
            message_id: "message:a".to_owned(),
            run_id: "run:a".to_owned(),
            thread_id: "thread:a".to_owned(),
            driver: "codex".to_owned(),
        });
        assert_eq!(
            serde_json::to_string(&event).unwrap(),
            r#"{"type":"steer.updated","driver":"codex","threadId":"thread:a","runId":"run:a","messageId":"message:a","status":"completed"}"#
        );
        assert_eq!(
            serde_json::to_value(SteerStatus::Completed).unwrap(),
            json!("completed")
        );
    }

    #[test]
    fn rejects_what_node_rejects() {
        for line in [
            r#"{"type":"turn.terminal","driver":"codex","providerThreadId":"p","providerTurnId":"t","runOrdinal":1,"status":"failed","failure":null,"threadDisposition":"reusable"}"#,
            r#"{"type":"nope","driver":"codex"}"#,
            r#"{"type":"steer.updated","driver":"codex","threadId":"t","runId":"r","messageId":"m","status":"done"}"#,
        ] {
            assert!(
                serde_json::from_str::<ProviderAdapterV2Event>(line).is_err(),
                "{line}"
            );
        }
    }

    #[test]
    fn ignores_unknown_keys() {
        let plain = r#"{"type":"background_work.updated","driver":"claudeAgent","providerTurnId":"pt","pending":true}"#;
        let extra = r#"{"type":"background_work.updated","driver":"claudeAgent","providerTurnId":"pt","pending":true,"extra":1}"#;
        let plain_event: ProviderAdapterV2Event = serde_json::from_str(plain).unwrap();
        let extra_event: ProviderAdapterV2Event = serde_json::from_str(extra).unwrap();
        assert_eq!(extra_event, plain_event);
        assert_eq!(serde_json::to_string(&extra_event).unwrap(), plain);
    }
}
