#![allow(dead_code)]

//! Port of `packages/provider-muse/src/server/adapter.ts` lines 1–306 (part 1): the types and
//! constants `makeMuseAdapterV2` uses. Muse protocol and orchestration values stay decoded JSON,
//! as in `crate::muse` and `server_provider_adapter`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::adapter_event::OrchestrationV2ProviderRetry;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2TurnInput;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;

/// `MuseSessionMcpServer`; `mode` is always `optional`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "transport", rename_all = "camelCase")]
pub enum MuseSessionMcpServer {
    Stdio {
        mode: MuseMcpServerMode,
        command: String,
        args: Vec<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        env: Option<BTreeMap<String, String>>,
    },
    StreamableHttp {
        mode: MuseMcpServerMode,
        url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        headers: Option<BTreeMap<String, String>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MuseMcpServerMode {
    Optional,
}

pub const MUSE_PROVIDER: &str = "muse";

/// `isOpenSessionError`.
pub fn is_open_session_error(error: &ProviderAdapterV2Error) -> bool {
    error.tag() == "ProviderAdapterOpenSessionError"
}

/// `isProtocolError`.
pub fn is_protocol_error(error: &ProviderAdapterV2Error) -> bool {
    error.tag() == "ProviderAdapterProtocolError"
}

/// `MuseProviderCapabilitiesV2`.
pub static MUSE_PROVIDER_CAPABILITIES_V2: LazyLock<Value> = LazyLock::new(|| {
    json!({
        "runtimePolicy": { "enforcement": "native" },
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": false,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": false,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": false,
            "canForkThread": false,
            "canForkFromTurn": false,
            "canForkFromSubagentThread": false,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": true,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": false,
            "supportsActiveSteering": true,
            "supportsSteeringByInterruptRestart": false,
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
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": false,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": false,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": true,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": false,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": false,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": false,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": false,
            "canCloseSubagents": false,
            "canForkSubagentThread": false,
        },
        "context": {
            "acceptsSystemContext": false,
            "acceptsDeveloperContext": false,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": false,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": false,
            "providerCanRollbackConversation": false,
            "providerRollbackReturnsSnapshot": false,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
    })
});

/// `MuseSettings` (`packages/provider-muse/src/settings.ts`), decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct MuseSettings {
    pub enabled: bool,
    pub binary_path: String,
    /// `CustomModelSetting` values.
    pub custom_models: Vec<Value>,
}

/// `Effect.Effect<ReadonlyArray<ServerProviderModel>>`.
pub type MuseModelCatalogFn = Arc<dyn Fn() -> BoxFuture<'static, Vec<Value>> + Send + Sync>;

/// `ProcessExit` from `@muse-code/sdk`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MuseProcessExit {
    pub code: Option<i64>,
    pub signal: Option<String>,
}

/// An error a Muse RPC rejected with. `kind` is set for the SDK's `MspError`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MuseRpcError {
    pub message: String,
    pub code: Option<i64>,
    pub kind: Option<String>,
}

/// The third argument of the SDK connection's `command`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MuseCommandOptions {
    pub max_attempts: Option<u32>,
    pub command_id: Option<String>,
}

pub type MuseRpcFuture = BoxFuture<'static, Result<Value, MuseRpcError>>;

/// Called with a notification's method and params.
pub type MuseNotificationHandler = Box<dyn Fn(String, Value) + Send + Sync>;

/// Called with the error's message.
pub type MuseProtocolErrorHandler = Box<dyn Fn(String) + Send + Sync>;

/// Called with a server request's method; an `Err` is the message the request is rejected with.
pub type MuseServerRequestHandler = Box<dyn Fn(&str) -> Result<Value, String> + Send + Sync>;

/// `MuseSdkHost` with its `@muse-code/sdk` connection. The SDK has no Rust port, so whoever opens
/// the process implements this. `exited` and `closed` may be called any number of times. `close`
/// is spawned as its own task, so it always runs to its end.
pub trait MuseHost: Send + Sync {
    fn mint_command_id(&self) -> String;
    fn command(&self, method: &str, params: Value, options: MuseCommandOptions) -> MuseRpcFuture;
    fn request(&self, method: &str, params: Value) -> MuseRpcFuture;
    fn on_notification(&self, handler: MuseNotificationHandler);
    fn on_protocol_error(&self, handler: MuseProtocolErrorHandler);
    fn on_server_request(&self, handler: MuseServerRequestHandler);
    fn closed(&self) -> BoxFuture<'static, ()>;
    /// `initializeResult.grantedCapabilities`.
    fn granted_capabilities(&self) -> Vec<String>;
    fn exited(&self) -> BoxFuture<'static, MuseProcessExit>;
    fn stderr_tail(&self) -> Vec<String>;
    fn close(&self) -> BoxFuture<'static, Result<(), String>>;
}

/// `MuseSdkHostOptions["onProcessExit"]`: must be called on the raw process exit, even while the
/// host is still starting.
pub type OnMuseProcessExit = Arc<dyn Fn(MuseProcessExit) + Send + Sync>;

/// `createMuseSdkHostEffect` with its `createHost`: resolves the launch and starts the host.
pub type CreateMuseHostFn = Arc<
    dyn Fn(
            crate::server_sdk::MuseSdkHostOptions,
            OnMuseProcessExit,
        )
            -> BoxFuture<'static, Result<Arc<dyn MuseHost>, crate::server_sdk::MuseSdkError>>
        + Send
        + Sync,
>;

/// `EventNdjsonLogger["write"]`: the event and the thread it belongs to.
pub type MuseNativeEventLogFn = Arc<dyn Fn(Value, String) -> BoxFuture<'static, ()> + Send + Sync>;

/// `ManagedServerProvider["applyUsageLimits"]`.
pub type ApplyUsageLimitsFn = Arc<
    dyn Fn(
            crate::provider_muse::server_usage_limits::ProviderUsageLimitsReport,
        ) -> BoxFuture<'static, ()>
        + Send
        + Sync,
>;

/// `continuationRequests.offer`.
pub type OfferContinuationFn =
    Arc<dyn Fn(ProviderContinuationRequest) -> BoxFuture<'static, ()> + Send + Sync>;

/// `MuseAdapterV2Options`.
#[derive(Clone)]
pub struct MuseAdapterV2Options {
    pub instance_id: String,
    pub settings: MuseSettings,
    pub environment: HashMap<String, String>,
    pub model_catalog: Option<MuseModelCatalogFn>,
    /// Required: there is no Rust port of the SDK to default to.
    pub create_host: CreateMuseHostFn,
    pub request_timeout_ms: Option<u64>,
    pub native_event_logger: Option<MuseNativeEventLogFn>,
    /// Receives every account-wide usage report, whichever session's host sent it.
    pub on_usage_limits: Option<ApplyUsageLimitsFn>,
    pub continuation_requests: Option<OfferContinuationFn>,
}

/// `ActiveTurn`.
#[derive(Debug)]
pub struct ActiveTurn {
    pub input: ProviderAdapterV2TurnInput,
    /// `OrchestrationV2ProviderTurn`.
    pub provider_turn: Value,
    pub native_id: String,
    /// A set in insertion order.
    pub joined: Vec<String>,
    /// `MuseItem` values by item id, in arrival order.
    pub items: Map<String, Value>,
    pub ordinals: HashMap<String, u64>,
    /// ISO timestamps.
    pub started: HashMap<String, String>,
    /// A set in insertion order: add an id only when it is missing.
    pub dirty: Vec<String>,
    pub settled_requests: HashSet<String>,
    pub retries: Vec<MuseRetryRow>,
    /// Holds `true` once the turn is done.
    pub done: watch::Sender<bool>,
    pub todo_plan_id: Option<String>,
    pub next_ordinal: u64,
    pub flush_scheduled: bool,
    pub interrupt_requested: bool,
    pub compact: bool,
}

/// `MuseRetryRow`.
#[derive(Debug, Clone, PartialEq)]
pub struct MuseRetryRow {
    pub method: String,
    pub native_id: String,
    pub retry: OrchestrationV2ProviderRetry,
    pub cause: String,
    pub code: Option<String>,
    pub running: bool,
}

/// `PendingRequest["native"]`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "camelCase")]
pub enum MuseNativeRequest {
    /// `MuseApproval`.
    Approval(Value),
    /// `MuseUserInput`.
    Question(Value),
}

/// `Pick<OrchestrationV2RuntimeRequest, "decision" | "answers">`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MuseRequestResponse {
    pub decision: Option<Value>,
    pub answers: Option<Value>,
}

/// `PendingRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingRequest {
    /// Tells this entry from a later one for the same request (object identity in the TS).
    pub revision: u64,
    pub native: MuseNativeRequest,
    /// `OrchestrationV2RuntimeRequest`.
    pub request: Value,
    /// `OrchestrationV2ExecutionNode`.
    pub node: Value,
    /// `OrchestrationV2TurnItem`.
    pub item: Value,
    pub response: Option<MuseRequestResponse>,
    pub shown: bool,
}

/// `ChildContext`. Muse 1.4.4 cannot read/subscribe to inline child sessions; retain prompt, root
/// status, and result here.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildContext {
    pub child_session_id: String,
    pub child_thread_id: String,
    /// `OrchestrationV2AppThread`.
    pub app_thread: Value,
    pub root_node_id: String,
    pub parent_thread_id: String,
    /// `OrchestrationV2TurnItemStatus`.
    pub status: String,
    pub result: Option<String>,
}

/// `nativeRef`.
pub fn native_ref(native_id: &str) -> Value {
    json!({ "driver": MUSE_PROVIDER, "nativeId": native_id, "strength": "strong" })
}

/// `backgroundTaskId`. The roster lists a child under its turn item's native id, so readers can
/// pair the two.
pub fn background_task_id(item: &Value) -> &str {
    let text = |key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let child = if text("kind") == Some("subagent") {
        text("childSessionId").or_else(|| text("subagentId"))
    } else {
        None
    };
    child.or_else(|| text("itemId")).unwrap_or_default()
}

/// `recordSchema`: the record in `value`.
pub fn record_schema(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

pub const INFORMATIONAL_NOTIFICATIONS: [&str; 6] = [
    "session/contextUsage",
    "session/tokenUsage",
    "session/todoListChanged",
    "turn/retryScheduled",
    "turn/modelRetryScheduled",
    "usage/changed",
];

pub const TOOLS_WITH_NATIVE_ROWS: [&str; 3] = ["write_todos", "request_user_input", "workflow"];

/// Reminder children and other runtime items can start while the model is still retrying.
pub const MODEL_OUTPUT_KINDS: [&str; 3] = ["agentMessage", "reasoning", "toolCall"];

/// `responseAnswerSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResponseAnswer {
    One(String),
    Many(Vec<String>),
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod adapter_tests;
pub mod launch_host;
pub mod muse_schema;
pub mod provider_turn_id;
pub mod snapshot;
pub mod sync_background;
pub mod tools_with_native_rows;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn mcp_servers_use_the_sdk_shape() {
        let stdio = MuseSessionMcpServer::Stdio {
            mode: MuseMcpServerMode::Optional,
            command: "node".to_owned(),
            args: vec!["server.js".to_owned()],
            env: None,
        };
        assert_eq!(
            serde_json::to_value(stdio).unwrap(),
            json!({
                "transport": "stdio",
                "mode": "optional",
                "command": "node",
                "args": ["server.js"],
            })
        );
        let http = MuseSessionMcpServer::StreamableHttp {
            mode: MuseMcpServerMode::Optional,
            url: "http://127.0.0.1:1/mcp".to_owned(),
            headers: Some(BTreeMap::from([("a".to_owned(), "b".to_owned())])),
        };
        assert_eq!(
            serde_json::to_value(http).unwrap(),
            json!({
                "transport": "streamableHttp",
                "mode": "optional",
                "url": "http://127.0.0.1:1/mcp",
                "headers": { "a": "b" },
            })
        );
    }

    #[test]
    fn a_subagent_is_tracked_under_its_child_session() {
        let item = |child: &str, subagent: &str| {
            json!({
                "kind": "subagent",
                "itemId": "item",
                "childSessionId": child,
                "subagentId": subagent,
            })
        };
        assert_eq!(background_task_id(&item("child", "agent")), "child");
        assert_eq!(background_task_id(&item("", "agent")), "agent");
        assert_eq!(background_task_id(&item("", "")), "item");
        let tool = json!({ "kind": "toolCall", "itemId": "item", "childSessionId": "child" });
        assert_eq!(background_task_id(&tool), "item");
    }

    #[test]
    fn native_references_are_strong() {
        assert_eq!(
            native_ref("turn-1"),
            json!({ "driver": "muse", "nativeId": "turn-1", "strength": "strong" })
        );
    }

    #[test]
    fn answers_are_one_string_or_several() {
        let decode = |value: Value| serde_json::from_value::<ResponseAnswer>(value).ok();
        assert_eq!(
            decode(json!("a")),
            Some(ResponseAnswer::One("a".to_owned()))
        );
        assert_eq!(
            decode(json!(["a"])),
            Some(ResponseAnswer::Many(vec!["a".to_owned()]))
        );
        assert_eq!(decode(json!(1)), None);
    }

    #[test]
    fn capabilities_have_every_section() {
        let sections: Vec<&String> = MUSE_PROVIDER_CAPABILITIES_V2
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(
            sections,
            [
                "runtimePolicy",
                "sessions",
                "threads",
                "turns",
                "streaming",
                "tools",
                "approvals",
                "planning",
                "subagents",
                "context",
                "checkpointing",
                "identity",
            ]
        );
    }
}
