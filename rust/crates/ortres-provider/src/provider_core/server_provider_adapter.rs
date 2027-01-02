#![allow(dead_code, clippy::type_complexity)]

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::adapter_event::ProviderAdapterV2Event;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::{
    ProviderAdapterV2EnsureThreadInput, ProviderAdapterV2InterruptInput,
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2ResumeTurnInput,
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2RuntimeRequestResponseInput,
    ProviderAdapterV2SteerInput, ProviderAdapterV2TurnInput,
};
use crate::provider_options::ModelSelection;

pub type ProviderInstanceId = String;
pub type ProviderSessionId = String;
pub type ProviderThreadId = String;
pub type ProviderTurnId = String;
pub type ThreadId = String;
pub type NodeId = String;
pub type CheckpointId = String;
pub type RuntimeRequestId = String;
pub type Timestamp = String;

pub type OrchestrationV2ProviderThread = Value;
pub type OrchestrationV2ProviderSession = Value;
pub type OrchestrationV2ProviderCapabilities = Value;
pub type OrchestrationV2ConversationMessage = Value;
pub type OrchestrationV2RuntimeRequest = Value;
pub type OrchestrationV2ProviderTurn = Value;
pub type OrchestrationV2HistoricalMessage = Value;
pub type OrchestrationV2Subagent = Value;

/// Selection-transition contracts are ported separately; signatures carry the wire shape until then.
pub type ProviderSelectionTransitionInput = Value;
pub type ProviderSelectionTransitionPlan = Value;

pub type ProviderAdapterV2EventStream =
    BoxStream<'static, Result<ProviderAdapterV2Event, ProviderAdapterV2Error>>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ThreadSnapshot {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub messages: Vec<OrchestrationV2ConversationMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_message_ids: Option<Vec<String>>,
    pub runtime_requests: Vec<OrchestrationV2RuntimeRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_payload: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ReadThreadSnapshotInput {
    pub provider_thread: OrchestrationV2ProviderThread,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderAdapterV2RollbackMessageRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2RollbackMessage {
    pub role: ProviderAdapterV2RollbackMessageRole,
    pub text: String,
    pub attachments: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ProviderAdapterV2RollbackTarget {
    ThreadStart {
        checkpoint_id: CheckpointId,
        app_run_ordinal: u64,
    },
    ProviderTurn {
        checkpoint_id: CheckpointId,
        app_run_ordinal: u64,
        provider_turn: OrchestrationV2ProviderTurn,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<ProviderAdapterV2RollbackMessage>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2RollbackThreadInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub target: ProviderAdapterV2RollbackTarget,
    pub provider_thread_turns: Vec<OrchestrationV2ProviderTurn>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ForkThreadInput {
    pub source_provider_thread: OrchestrationV2ProviderThread,
    #[serde(default)]
    pub source_provider_turns: Option<Vec<OrchestrationV2ProviderTurn>>,
    #[serde(default)]
    pub provider_turn_id: Option<ProviderTurnId>,
    pub target_thread_id: ThreadId,
    #[serde(default)]
    pub owner_node_id: Option<NodeId>,
    #[serde(default)]
    pub model_selection: Option<ModelSelection>,
    #[serde(default)]
    pub runtime_policy: Option<ProviderAdapterV2RuntimePolicy>,
}

pub struct ProviderAdapterV2EventSubscription {
    pub events: ProviderAdapterV2EventStream,
    pub close: Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2HistoricalContext {
    pub messages: Vec<OrchestrationV2HistoricalMessage>,
    pub context: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpTool {
    pub name: String,
    pub input_schema: Value,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub _meta: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
    /// What else the agent said of the tool, such as its description. Apps get it as it is.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpCallToolResult {
    pub content: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub _meta: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpListToolsInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub server: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpCallToolInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub server: String,
    pub tool: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpReadResourceInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub server: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpResourceContents {
    pub contents: Vec<Value>,
}

pub trait ProviderAdapterV2McpApps: Send + Sync {
    fn list_tools(
        &self,
        input: ProviderAdapterV2McpListToolsInput,
    ) -> BoxFuture<'static, Result<Vec<ProviderAdapterV2McpTool>, ProviderAdapterV2Error>>;

    fn call_tool(
        &self,
        input: ProviderAdapterV2McpCallToolInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2McpCallToolResult, ProviderAdapterV2Error>>;

    fn read_resource(
        &self,
        input: ProviderAdapterV2McpReadResourceInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2McpResourceContents, ProviderAdapterV2Error>>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderMcpSignInError {
    pub server: String,
    pub detail: String,
}

impl Serialize for ProviderMcpSignInError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("ProviderMcpSignInError", 3)?;
        state.serialize_field("_tag", "ProviderMcpSignInError")?;
        state.serialize_field("server", &self.server)?;
        state.serialize_field("detail", &self.detail)?;
        state.end()
    }
}

impl std::fmt::Display for ProviderMcpSignInError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ProviderMcpSignInError {}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ProviderAdapterV2McpSignInError {
    SignIn(ProviderMcpSignInError),
    Adapter(ProviderAdapterV2Error),
}

impl From<ProviderMcpSignInError> for ProviderAdapterV2McpSignInError {
    fn from(error: ProviderMcpSignInError) -> Self {
        Self::SignIn(error)
    }
}

impl From<ProviderAdapterV2Error> for ProviderAdapterV2McpSignInError {
    fn from(error: ProviderAdapterV2Error) -> Self {
        Self::Adapter(error)
    }
}

impl std::fmt::Display for ProviderAdapterV2McpSignInError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SignIn(error) => error.fmt(f),
            Self::Adapter(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ProviderAdapterV2McpSignInError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpSignInStartInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub server: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpSignInStartResult {
    pub authorization_url: Option<String>,
}

/// The URL carries the sign-in's `state`, so it stays out.
impl std::fmt::Debug for ProviderAdapterV2McpSignInStartResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderAdapterV2McpSignInStartResult")
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2McpSignInCompleteInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub server: String,
    pub callback_url: String,
}

/// The URL carries the authorization code, so it stays out.
impl std::fmt::Debug for ProviderAdapterV2McpSignInCompleteInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderAdapterV2McpSignInCompleteInput")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

pub trait ProviderAdapterV2McpSignIn: Send + Sync {
    fn start(
        &self,
        input: ProviderAdapterV2McpSignInStartInput,
    ) -> BoxFuture<
        'static,
        Result<ProviderAdapterV2McpSignInStartResult, ProviderAdapterV2McpSignInError>,
    >;

    fn complete(
        &self,
        input: ProviderAdapterV2McpSignInCompleteInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2McpSignInError>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderAdapterV2SubagentOutcomeStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2SubagentOutcome {
    pub status: ProviderAdapterV2SubagentOutcomeStatus,
    pub completed_at: Timestamp,
    pub result: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ResumeThreadInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    #[serde(default)]
    pub thread_id: Option<ThreadId>,
    #[serde(default)]
    pub model_selection: Option<ModelSelection>,
    #[serde(default)]
    pub runtime_policy: Option<ProviderAdapterV2RuntimePolicy>,
    #[serde(default)]
    pub imported_native_session: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2InjectHistoryInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub messages: Vec<OrchestrationV2HistoricalMessage>,
    pub context: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ApplyModelSelectionInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub model_selection: ModelSelection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2ApplyThreadTitleInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2StopTaskInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2AwaitBackgroundTasksInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub task_ids: Vec<String>,
    pub awaited: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2AwaitBackgroundTasksResult {
    pub matched: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2StopSubagentInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    pub native_task_id: String,
    #[serde(default)]
    pub requested_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2UnloadThreadInput {
    pub provider_thread: OrchestrationV2ProviderThread,
    #[serde(default)]
    pub archive: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions {
    #[serde(default)]
    pub include_subagents: Option<bool>,
}

pub trait ProviderAdapterV2SessionRuntime: Send + Sync {
    fn instance_id(&self) -> &str;
    fn driver(&self) -> &str;
    fn provider_session_id(&self) -> &str;
    /// The session as it is now; a driver may change it while it runs.
    fn provider_session(&self) -> OrchestrationV2ProviderSession;

    fn can_resume_after_restart(&self) -> Option<bool> {
        None
    }

    fn shared_process_key(&self) -> Option<&str> {
        None
    }

    fn will_share_process_with(&self, _cwd: &str) -> Option<bool> {
        None
    }

    fn events(&self) -> ProviderAdapterV2EventStream;

    /// Ends a session that otherwise ends when it is dropped, and waits until its work has stopped.
    fn close(&self) -> Option<BoxFuture<'static, ()>> {
        None
    }

    fn subscribe_events(
        &self,
    ) -> Option<
        BoxFuture<'static, Result<ProviderAdapterV2EventSubscription, ProviderAdapterV2Error>>,
    > {
        None
    }

    fn has_pending_background_work(&self) -> Option<BoxFuture<'static, bool>> {
        None
    }

    fn has_pending_background_work_for_thread(
        &self,
        _provider_thread: OrchestrationV2ProviderThread,
        _options: Option<ProviderAdapterV2HasPendingBackgroundWorkForThreadOptions>,
    ) -> Option<BoxFuture<'static, bool>> {
        None
    }

    /// Whether the session still owes a wake for background work its roster dropped.
    fn owes_background_wake(&self, _provider_thread: Value) -> Option<BoxFuture<'static, bool>> {
        None
    }

    fn background_tasks_end_with_process(&self) -> Option<bool> {
        None
    }

    fn get_model_context_window(
        &self,
        _model_selection: &ModelSelection,
        _cwd: Option<&str>,
    ) -> Option<u64> {
        None
    }

    fn can_reuse_context_usage(
        &self,
        _previous: &ModelSelection,
        _next: &ModelSelection,
    ) -> Option<bool> {
        None
    }

    fn normalize_thread_load_model_selection(
        &self,
        _selection: ModelSelection,
    ) -> Option<ModelSelection> {
        None
    }

    fn ensure_thread(
        &self,
        input: ProviderAdapterV2EnsureThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>>;

    fn resume_thread(
        &self,
        input: ProviderAdapterV2ResumeThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>>;

    fn inject_history(
        &self,
        _input: ProviderAdapterV2InjectHistoryInput,
    ) -> Option<BoxFuture<'static, Result<bool, ProviderAdapterV2Error>>> {
        None
    }

    fn start_turn(
        &self,
        input: ProviderAdapterV2TurnInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>>;

    fn resume_turn(
        &self,
        _input: ProviderAdapterV2ResumeTurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }

    fn compact_thread(
        &self,
        _input: ProviderAdapterV2TurnInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }

    fn steer_turn(
        &self,
        input: ProviderAdapterV2SteerInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>>;

    fn apply_model_selection(
        &self,
        _input: ProviderAdapterV2ApplyModelSelectionInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }

    fn apply_thread_title(
        &self,
        _input: ProviderAdapterV2ApplyThreadTitleInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }

    fn stop_task(
        &self,
        _input: ProviderAdapterV2StopTaskInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }

    fn await_background_tasks(
        &self,
        _input: ProviderAdapterV2AwaitBackgroundTasksInput,
    ) -> Option<
        BoxFuture<
            'static,
            Result<ProviderAdapterV2AwaitBackgroundTasksResult, ProviderAdapterV2Error>,
        >,
    > {
        None
    }

    fn interrupt_turn(
        &self,
        input: ProviderAdapterV2InterruptInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>>;

    fn stop_subagent(
        &self,
        _input: ProviderAdapterV2StopSubagentInput,
    ) -> Option<
        BoxFuture<
            'static,
            Result<Option<ProviderAdapterV2SubagentOutcome>, ProviderAdapterV2Error>,
        >,
    > {
        None
    }

    /// `None` when unsupported. The session manager also calls this only to learn that, and drops
    /// the future: nothing may happen before it is awaited.
    fn unload_thread(
        &self,
        _input: ProviderAdapterV2UnloadThreadInput,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }

    fn respond_to_runtime_request(
        &self,
        input: ProviderAdapterV2RuntimeRequestResponseInput,
    ) -> BoxFuture<'static, Result<(), ProviderAdapterV2Error>>;

    fn read_thread_snapshot(
        &self,
        input: ProviderAdapterV2ReadThreadSnapshotInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>>;

    fn mcp_apps(&self) -> Option<Arc<dyn ProviderAdapterV2McpApps>> {
        None
    }

    fn mcp_sign_in(&self) -> Option<Arc<dyn ProviderAdapterV2McpSignIn>> {
        None
    }

    fn rollback_thread(
        &self,
        input: ProviderAdapterV2RollbackThreadInput,
    ) -> BoxFuture<'static, Result<ProviderAdapterV2ThreadSnapshot, ProviderAdapterV2Error>>;

    fn fork_thread(
        &self,
        input: ProviderAdapterV2ForkThreadInput,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderThread, ProviderAdapterV2Error>>;
}

pub trait ProviderAdapterV2: Send + Sync {
    fn instance_id(&self) -> &str;
    fn driver(&self) -> &str;

    fn supports_shared_processes(&self) -> Option<bool> {
        None
    }

    fn checks_version_at_handshake(&self) -> Option<bool> {
        None
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>;

    fn plan_selection_transition(
        &self,
        input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>>;

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>;

    /// `deleteNativeThread`: removes a thread from the provider's own history, for an app thread
    /// deleted with its history. `None` means the provider keeps it.
    fn delete_native_thread(
        &self,
        _native_thread_id: String,
    ) -> Option<BoxFuture<'static, Result<(), ProviderAdapterV2Error>>> {
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_adapter_input::RuntimeMode;
    use serde_json::json;

    fn assert_object_safe(_: &dyn ProviderAdapterV2, _: &dyn ProviderAdapterV2SessionRuntime) {}

    #[test]
    fn traits_are_object_safe() {
        let _ = assert_object_safe;
    }

    #[test]
    fn snapshot_skips_only_absent_optional_fields() {
        let snapshot = ProviderAdapterV2ThreadSnapshot {
            provider_thread: json!({ "id": "pt-1" }),
            messages: vec![json!({ "id": "msg-1", "role": "user", "text": "hi" })],
            reasoning_message_ids: None,
            runtime_requests: vec![],
            provider_payload: Some(json!(null)),
        };
        let encoded = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(
            encoded,
            json!({
                "providerThread": { "id": "pt-1" },
                "messages": [{ "id": "msg-1", "role": "user", "text": "hi" }],
                "runtimeRequests": [],
                "providerPayload": null,
            })
        );
    }

    #[test]
    fn rollback_target_serializes_thread_start() {
        let target = ProviderAdapterV2RollbackTarget::ThreadStart {
            checkpoint_id: "cp-1".into(),
            app_run_ordinal: 0,
        };
        assert_eq!(
            serde_json::to_value(&target).unwrap(),
            json!({
                "type": "thread_start",
                "checkpointId": "cp-1",
                "appRunOrdinal": 0,
            })
        );
    }

    #[test]
    fn rollback_target_serializes_provider_turn_with_message() {
        let target = ProviderAdapterV2RollbackTarget::ProviderTurn {
            checkpoint_id: "cp-2".into(),
            app_run_ordinal: 3,
            provider_turn: json!({ "id": "turn-2", "ordinal": 2 }),
            message: Some(ProviderAdapterV2RollbackMessage {
                role: ProviderAdapterV2RollbackMessageRole::Assistant,
                text: "answer".into(),
                attachments: vec![json!({ "type": "file", "path": "/repo/a.txt" })],
            }),
        };
        assert_eq!(
            serde_json::to_value(&target).unwrap(),
            json!({
                "type": "provider_turn",
                "checkpointId": "cp-2",
                "appRunOrdinal": 3,
                "providerTurn": { "id": "turn-2", "ordinal": 2 },
                "message": {
                    "role": "assistant",
                    "text": "answer",
                    "attachments": [{ "type": "file", "path": "/repo/a.txt" }],
                },
            })
        );
    }

    #[test]
    fn fork_thread_input_round_trips_optional_fields() {
        let encoded = json!({
            "sourceProviderThread": { "id": "pt-1" },
            "sourceProviderTurns": [{ "id": "turn-1" }],
            "providerTurnId": "turn-1",
            "targetThreadId": "thread-2",
            "ownerNodeId": "node-1",
            "modelSelection": {
                "instanceId": "claude",
                "model": "claude-sonnet-4-5",
            },
            "runtimePolicy": {
                "runtimeMode": "full-access",
                "interactionMode": "default",
                "cwd": null,
            },
        });
        let input: ProviderAdapterV2ForkThreadInput =
            serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(input.target_thread_id, "thread-2");
        assert_eq!(
            input.runtime_policy.as_ref().unwrap().runtime_mode,
            RuntimeMode::FullAccess
        );
        assert_eq!(serde_json::to_value(&input).unwrap(), encoded);
    }

    #[test]
    fn mcp_types_keep_wire_field_names() {
        let tool = ProviderAdapterV2McpTool {
            name: "search".into(),
            input_schema: json!({ "type": "object" }),
            _meta: Some(json!({ "version": 1 })),
            annotations: None,
            rest: Map::from_iter([("description".into(), json!("Searches."))]),
        };
        let encoded = json!({
            "name": "search",
            "inputSchema": { "type": "object" },
            "_meta": { "version": 1 },
            "description": "Searches.",
        });
        assert_eq!(serde_json::to_value(&tool).unwrap(), encoded);
        assert_eq!(
            serde_json::from_value::<ProviderAdapterV2McpTool>(encoded).unwrap(),
            tool
        );

        let result = ProviderAdapterV2McpCallToolResult {
            content: vec![json!({ "type": "text", "text": "ok" })],
            structured_content: None,
            is_error: Some(false),
            _meta: None,
        };
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({
                "content": [{ "type": "text", "text": "ok" }],
                "isError": false,
            })
        );
    }

    #[test]
    fn subagent_outcome_keeps_null_result() {
        let outcome = ProviderAdapterV2SubagentOutcome {
            status: ProviderAdapterV2SubagentOutcomeStatus::Cancelled,
            completed_at: "2026-12-20T00:00:00.000Z".into(),
            result: None,
        };
        assert_eq!(
            serde_json::to_value(&outcome).unwrap(),
            json!({
                "status": "cancelled",
                "completedAt": "2026-12-20T00:00:00.000Z",
                "result": null,
            })
        );
    }

    #[test]
    fn mcp_sign_in_error_serializes_both_tagged_arms() {
        let sign_in = ProviderAdapterV2McpSignInError::SignIn(ProviderMcpSignInError {
            server: "github".into(),
            detail: "denied".into(),
        });
        assert_eq!(
            serde_json::to_value(&sign_in).unwrap(),
            json!({
                "_tag": "ProviderMcpSignInError",
                "server": "github",
                "detail": "denied",
            })
        );

        let adapter = ProviderAdapterV2McpSignInError::Adapter(ProviderAdapterV2Error::Protocol {
            driver: "claude".into(),
            detail: "bad frame".into(),
            reason: None,
            payload: None,
            cause: None,
        });
        assert_eq!(
            serde_json::to_value(&adapter).unwrap(),
            json!({
                "_tag": "ProviderAdapterProtocolError",
                "driver": "claude",
                "detail": "bad frame",
            })
        );
    }
}
