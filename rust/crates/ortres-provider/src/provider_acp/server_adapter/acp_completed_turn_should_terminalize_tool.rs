#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-acp/src/server/adapter.ts` lines 2056–2467.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use ortres_shared::node_runtime::SelfInvocation;

use super::acp_mcp_call_launcher::{AcpMcpContext, acp_mcp_context};
use super::acp_model_selection_error::{AcpEffect, AcpRead};
use super::acp_negotiated_flag::{AcpAdapterV2SubagentUpdate, AcpChildSessionStatus};
use super::node_status::{
    AcpDeferred, AcpOrderedMap, AcpProjectedToolStatus, AcpToolState, AcpTurnRef, tool_status,
};
use crate::acp_tool_call::{AcpToolCallState, AcpToolCallStatus};
use crate::acp_tool_call_emission::tool_call_visible_output_changed;
use crate::provider_adapter_input::ProviderApprovalDecision;
use crate::provider_core::server_library_assets::read_library_mcp_selection;
use crate::provider_core::server_mcp_scope::MarketplaceMcpSessionScope;
use crate::server_acp_session_router::AcpError;
use crate::server_mcp_provider_sessions::McpProviderSessions;

/// TS holds one subagent object from several maps.
pub type AcpSubagentRef = Arc<Mutex<ActiveAcpSubagent>>;

/// `ActiveAcpSubagent`.
pub struct ActiveAcpSubagent {
    /// `OrchestrationV2Subagent`.
    pub task: Value,
    pub child_thread_id: String,
    pub child_root_node_id: String,
    pub turn_item_id: String,
    pub turn_item_ordinal: u64,
    pub provider_turn_id: String,
    pub parent_provider_thread_id: String,
    pub child_session_id: Option<String>,
    pub assistant_text: String,
    pub assistant_messages: AcpOrderedMap<String>,
    /// Messages whose latest text waits for a delayed flush.
    pub pending_assistant_messages: AcpOrderedMap<()>,
    pub child_item_ordinals: HashMap<String, u64>,
    pub next_child_ordinal: u64,
    pub terminal_status_projected: bool,
    pub tool_state: AcpToolState,
    /// ACP has no interrupted tool status; keep forced interruption across late updates.
    pub interrupted_tool_ids: HashSet<String>,
    pub tool_session_ids: HashMap<String, String>,
}

/// `AcpNativeChildSession`.
pub struct AcpNativeChildSession {
    pub parent_session_id: Option<String>,
    pub status: AcpChildSessionStatus,
    pub result: Option<String>,
    pub delegation_id: Option<String>,
    pub prompt: String,
    pub subagent: Option<AcpSubagentRef>,
    pub owner: Option<AcpTurnRef>,
    /// `SessionNotification` values.
    pub pending: Vec<Value>,
}

/// `AcpCarryoverSubagents`.
#[derive(Clone)]
pub struct AcpCarryoverSubagents {
    pub session_id: String,
    /// The root's subscriber keeps ingesting, so late child terminals can still project.
    pub projects_late_terminals: bool,
    pub subagents: Vec<AcpSubagentRef>,
}

/// The `type` arm of `PendingRuntimeRequest`.
#[derive(Clone)]
pub enum PendingRuntimeRequestKind {
    Approval {
        decision: AcpDeferred<ProviderApprovalDecision>,
    },
    UserInput {
        /// `ProviderUserInputAnswers | null`.
        answers: AcpDeferred<Option<Map<String, Value>>>,
    },
}

/// `PendingRuntimeRequest`.
#[derive(Clone)]
pub struct PendingRuntimeRequest {
    pub generation: u64,
    pub native_response_acknowledgement: AcpDeferred<Result<(), AcpError>>,
    pub transport_request_id: String,
    pub request_id: String,
    /// `OrchestrationV2RuntimeRequest`.
    pub runtime_request: Value,
    /// `OrchestrationV2ExecutionNode`.
    pub node: Value,
    /// `OrchestrationV2TurnItem`.
    pub turn_item: Value,
    pub kind: PendingRuntimeRequestKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpLoadingRole {
    User,
    Assistant,
    Thought,
}

/// `SnapshotMessageState`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SnapshotMessageState {
    pub order: Vec<String>,
    /// `OrchestrationV2ConversationMessage` values.
    pub messages: HashMap<String, Value>,
    /// Messages loaded from thought chunks; `messages` stores them as assistant text.
    pub reasoning_ids: HashSet<String>,
    pub loading_role: Option<AcpLoadingRole>,
    pub loading_message_id: Option<String>,
    pub loading_index: u64,
}

/// `emptySnapshotState`.
pub fn empty_snapshot_state() -> SnapshotMessageState {
    SnapshotMessageState::default()
}

/// `acpCompletedTurnShouldTerminalizeTool`, with the flavor's `extractBackgroundTaskId` and
/// `extractSubagentUpdate`.
pub fn acp_completed_turn_should_terminalize_tool(
    tool: &AcpToolCallState,
    background_command_task_id: Option<&str>,
    extract_background_task_id: Option<&AcpRead<AcpToolCallState, Option<String>>>,
    extract_subagent_update: Option<&AcpRead<AcpToolCallState, Option<AcpAdapterV2SubagentUpdate>>>,
) -> bool {
    if !matches!(
        tool_status(tool.status),
        AcpProjectedToolStatus::Pending | AcpProjectedToolStatus::Running
    ) {
        return false;
    }
    // Progress output replaces the start ACK, so the registered task id outlives it.
    if background_command_task_id.is_some() {
        return false;
    }
    if extract_background_task_id.is_some_and(|extract| extract(tool).is_some()) {
        return false;
    }
    extract_subagent_update.is_none_or(|extract| extract(tool).is_none())
}

/// `acpSubagentStatusIsTerminal`.
pub fn acp_subagent_status_is_terminal(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "interrupted" | "cancelled" | "idle"
    )
}

/// `acpSubagentStatusBlocksTurnSettlement`.
pub fn acp_subagent_status_blocks_turn_settlement(status: &str) -> bool {
    status == "running" || status == "pending"
}

/// `acpSubagentHasPendingBackgroundWork`.
pub fn acp_subagent_has_pending_background_work(subagent: &ActiveAcpSubagent) -> bool {
    acp_subagent_status_blocks_turn_settlement(subagent.task["status"].as_str().unwrap_or(""))
        || !subagent.terminal_status_projected
}

/// How long a Stop waits for the agent to confirm before the user is offered Force stop.
pub const ACP_STOP_CONFIRM_TIMEOUT_MS: u64 = 10_000;
pub const TOOL_UPDATE_PERSIST_EVERY: u32 = 10;

/// Agents can resend whole calls while streaming arguments.
pub fn should_persist_tool_update(
    tool_updates_skipped: &mut HashMap<String, u32>,
    key: &str,
    previous: Option<&AcpToolCallState>,
    next: &AcpToolCallState,
    reported_status: Option<AcpToolCallStatus>,
) -> bool {
    let skipped = tool_updates_skipped.get(key).copied().unwrap_or(0);
    let persist = matches!(
        reported_status,
        Some(AcpToolCallStatus::Completed | AcpToolCallStatus::Failed)
    ) || previous.is_none_or(|previous| {
        previous.status != next.status
            || previous.title != next.title
            || tool_call_visible_output_changed(previous, next)
    }) || skipped + 1 >= TOOL_UPDATE_PERSIST_EVERY;
    tool_updates_skipped.insert(key.to_owned(), if persist { 0 } else { skipped + 1 });
    persist
}

/// The `readMcpContext` of `makeAcpAdapterV2`, with what the constructor resolved once.
pub struct AcpMcpContextReader {
    pub self_invocation: SelfInvocation,
    pub mcp_over_http: Option<bool>,
    pub defer_mcp_tools: Option<bool>,
    pub supports_multiple_sessions_per_process: bool,
    /// `writeAcpMcpCallLauncher`'s result.
    pub call_launcher: Option<String>,
    /// `resolveNativeAcpMcpBridge`'s result.
    pub native_bridge: Option<String>,
    /// `host.paths.baseDir`.
    pub base_dir: String,
    pub mcp_sessions: McpProviderSessions,
}

impl AcpMcpContextReader {
    pub async fn read_mcp_context(&self, thread_id: Option<&str>) -> AcpMcpContext {
        let session = thread_id.and_then(|thread_id| self.mcp_sessions.read(thread_id));
        // Library servers are shared with every harness and filtered to this session's
        // Marketplace scope.
        let scope = session.as_ref().map(|session| MarketplaceMcpSessionScope {
            project_id: session.project_id.clone(),
            provider_instance_id: Some(session.provider_instance_id.clone()),
            agent_profile_id: session.agent_profile_id.clone(),
        });
        let library = read_library_mcp_selection(&self.base_dir, scope.as_ref()).await;
        acp_mcp_context(
            session.as_ref(),
            &self.self_invocation,
            self.mcp_over_http,
            self.defer_mcp_tools,
            self.call_launcher.as_deref(),
            self.supports_multiple_sessions_per_process,
            self.native_bridge.as_deref(),
            &library.servers,
        )
    }
}

/// The arguments `makeAcpAdapterV2` gives `makeSharedProcessPool`; `None` without one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSharedProcessPoolArgs {
    pub name: String,
    pub isolate_directories: bool,
}

pub fn acp_shared_process_pool_args(
    instance_id: &str,
    supports_multiple_sessions_per_process: bool,
    shared_process_needs_distinct_directories: Option<bool>,
) -> Option<AcpSharedProcessPoolArgs> {
    supports_multiple_sessions_per_process.then(|| AcpSharedProcessPoolArgs {
        name: format!("acp:{instance_id}"),
        isolate_directories: shared_process_needs_distinct_directories != Some(false),
    })
}

/// `readCapabilities`: the flavor's capabilities, with what `supports_native_goals` answers now.
pub async fn read_capabilities(
    capabilities: &Value,
    supports_native_goals: Option<&AcpEffect<bool>>,
) -> Value {
    let Some(supports_native_goals) = supports_native_goals else {
        return capabilities.clone();
    };
    let supports = supports_native_goals().await;
    let mut capabilities = capabilities.clone();
    if let Some(turns) = capabilities.get_mut("turns").and_then(Value::as_object_mut) {
        turns.insert("supportsNativeGoals".to_owned(), Value::Bool(supports));
    }
    capabilities
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingTerminalEnvironment {
    environment: Option<HashMap<String, String>>,
    claim_unknown_session: bool,
    session_id: Option<String>,
}

/// `openSession`'s client terminal environments: `terminalEnvironmentBySessionId` and
/// `pendingTerminalEnvironment`.
#[derive(Debug)]
pub struct AcpTerminalEnvironments {
    by_session_id: HashMap<String, HashMap<String, String>>,
    pending: Option<PendingTerminalEnvironment>,
}

impl AcpTerminalEnvironments {
    /// The state a session opens with.
    pub fn new(
        environment: Option<HashMap<String, String>>,
        initial_native_thread_id: Option<String>,
    ) -> Self {
        Self {
            by_session_id: HashMap::new(),
            pending: Some(PendingTerminalEnvironment {
                environment,
                claim_unknown_session: initial_native_thread_id.is_none(),
                session_id: initial_native_thread_id,
            }),
        }
    }

    /// `prepareTerminalEnvironment`.
    pub fn prepare(&mut self, mcp_context: &AcpMcpContext, session_id: Option<&str>) {
        self.pending = Some(PendingTerminalEnvironment {
            environment: mcp_context.process_environment.clone(),
            claim_unknown_session: false,
            session_id: session_id.map(str::to_owned),
        });
    }

    /// `prepareClaimableTerminalEnvironment`.
    pub fn prepare_claimable(&mut self, mcp_context: &AcpMcpContext) {
        self.pending = Some(PendingTerminalEnvironment {
            environment: mcp_context.process_environment.clone(),
            claim_unknown_session: true,
            session_id: None,
        });
    }

    /// `rememberTerminalEnvironment`.
    pub fn remember(&mut self, session_id: &str, mcp_context: &AcpMcpContext) {
        self.pending = None;
        match &mcp_context.process_environment {
            Some(environment) => {
                self.by_session_id
                    .insert(session_id.to_owned(), environment.clone());
            }
            None => {
                self.by_session_id.remove(session_id);
            }
        }
    }

    /// The `environmentForSession` of `makeAcpClientTerminals`.
    pub fn environment_for_session(&mut self, session_id: &str) -> Option<HashMap<String, String>> {
        if let Some(remembered) = self.by_session_id.get(session_id) {
            return Some(remembered.clone());
        }
        let pending = self.pending.as_mut()?;
        if pending.session_id.is_none() && pending.claim_unknown_session {
            pending.session_id = Some(session_id.to_owned());
        }
        if pending.session_id.as_deref() == Some(session_id) {
            pending.environment.clone()
        } else {
            None
        }
    }
}

/// `sessionScopedId`: `JSON.stringify([sessionId, nativeId])`.
pub fn session_scoped_id(session_id: &str, native_id: &str) -> String {
    json!([session_id, native_id]).to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpEmbeddedTerminals {
    pub session_id: String,
    pub terminal_ids: Vec<String>,
    pub tool_call_id: String,
}

const EMBEDDED_TERMINAL_TOOL_CALLS: usize = 256;

/// `embeddedTerminalsByToolCallId` and `toolCallIdsByAgentTerminalId`.
#[derive(Debug, Default)]
pub struct AcpEmbeddedTerminalIndex {
    by_tool_call_id: AcpOrderedMap<AcpEmbeddedTerminals>,
    /// Keyed by `sessionScopedId(sessionId, terminalId)`.
    pub tool_call_ids_by_agent_terminal_id: HashMap<String, AcpOrderedMap<()>>,
}

impl AcpEmbeddedTerminalIndex {
    fn forget_links(&mut self, session_id: &str, terminal_ids: &[String], tool_call_id: &str) {
        for terminal_id in terminal_ids {
            let key = session_scoped_id(session_id, terminal_id);
            if let Some(ids) = self.tool_call_ids_by_agent_terminal_id.get_mut(&key) {
                ids.remove(tool_call_id);
                if ids.is_empty() {
                    self.tool_call_ids_by_agent_terminal_id.remove(&key);
                }
            }
        }
    }

    /// `rememberEmbeddedTerminals`.
    pub fn remember(&mut self, input: AcpEmbeddedTerminals) {
        let key = session_scoped_id(&input.session_id, &input.tool_call_id);
        // Removed first, so the call moves to the newest place.
        if let Some(previous) = self.by_tool_call_id.remove(&key) {
            self.forget_links(
                &input.session_id,
                &previous.terminal_ids,
                &input.tool_call_id,
            );
        }
        for terminal_id in &input.terminal_ids {
            self.tool_call_ids_by_agent_terminal_id
                .entry(session_scoped_id(&input.session_id, terminal_id))
                .or_default()
                .insert(input.tool_call_id.clone(), ());
        }
        self.by_tool_call_id.insert(key, input);
        while self.by_tool_call_id.len() > EMBEDDED_TERMINAL_TOOL_CALLS {
            let Some(oldest) = self.by_tool_call_id.keys().next().map(str::to_owned) else {
                break;
            };
            if let Some(dropped) = self.by_tool_call_id.remove(&oldest) {
                self.forget_links(
                    &dropped.session_id,
                    &dropped.terminal_ids,
                    &dropped.tool_call_id,
                );
            }
        }
    }

    /// `embeddedTerminalCommands`; `command_of(sessionId, terminalId)` reads the client terminal's
    /// command line, else the agent terminal's.
    pub fn commands(
        &self,
        session_id: &str,
        tool_call_id: &str,
        command_of: impl Fn(&str, &str) -> Option<String>,
    ) -> Vec<String> {
        self.by_tool_call_id
            .get(&session_scoped_id(session_id, tool_call_id))
            .into_iter()
            .flat_map(|terminals| &terminals.terminal_ids)
            .filter_map(|terminal_id| command_of(session_id, terminal_id))
            .collect()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use pretty_assertions::assert_eq;

    use super::super::acp_negotiated_flag::AcpSubagentUpdateStatus;
    use super::*;
    use crate::xai_tool_calls::{extract_xai_acp_subagent_update, extract_xai_monitor_task_id};

    fn tool(id: &str, title: &str, data: Value) -> AcpToolCallState {
        AcpToolCallState {
            tool_call_id: id.to_owned(),
            kind: None,
            title: Some(title.to_owned()),
            status: Some(AcpToolCallStatus::InProgress),
            command: None,
            detail: None,
            data: data.as_object().cloned().unwrap(),
        }
    }

    #[test]
    fn terminalizes_only_foreground_tools_under_the_grok_extractors() {
        let task_id: AcpRead<AcpToolCallState, Option<String>> =
            Arc::new(extract_xai_monitor_task_id);
        let subagent: AcpRead<AcpToolCallState, Option<AcpAdapterV2SubagentUpdate>> =
            Arc::new(|call: &AcpToolCallState| {
                extract_xai_acp_subagent_update(call).map(|update| AcpAdapterV2SubagentUpdate {
                    native_task_id: update.native_task_id,
                    prompt: update.prompt,
                    title: update.title,
                    model: update.model,
                    status: AcpSubagentUpdateStatus::Running,
                    child_session_id: update.child_session_id,
                    result: update.result,
                    suppress_normal_tool: update.suppress_normal_tool == Some(true),
                })
            });
        let terminalizes = |call: &AcpToolCallState| {
            acp_completed_turn_should_terminalize_tool(call, None, Some(&task_id), Some(&subagent))
        };
        let foreground = tool(
            "foreground-1",
            "Terminal",
            json!({"rawInput": {"command": "true"}, "rawOutput": {"type": "Bash", "exit_code": 0}}),
        );
        let monitor = tool(
            "monitor-1",
            "Monitor",
            json!({
                "rawInput": {"variant": "Monitor", "command": "sleep 30"},
                "rawOutput": {"type": "Monitor", "taskId": "019f44b8-8e98-7c80-a40e-df1e26a5f9e3"},
            }),
        );
        let task = tool(
            "subagent-1",
            "Task",
            json!({"rawInput": {
                "description": "Inspect interrupt handling",
                "prompt": "Review the adapter.",
                "subagent_type": "generalPurpose",
            }}),
        );
        assert!(terminalizes(&foreground));
        assert!(!terminalizes(&monitor));
        assert!(!terminalizes(&task));
        assert!(!acp_completed_turn_should_terminalize_tool(
            &foreground,
            Some("task"),
            None,
            None
        ));
    }

    #[test]
    fn persists_every_tenth_unchanged_tool_update() {
        let call = tool("t", "Terminal", json!({}));
        let mut skipped = HashMap::new();
        let mut persist =
            |previous| should_persist_tool_update(&mut skipped, "t", previous, &call, call.status);
        assert!(persist(None));
        for _ in 0..9 {
            assert!(!persist(Some(&call)));
        }
        assert!(persist(Some(&call)));
    }

    #[test]
    fn names_the_statuses_that_hold_a_turn() {
        assert!(acp_subagent_status_is_terminal("idle"));
        assert!(!acp_subagent_status_is_terminal("running"));
        assert!(acp_subagent_status_blocks_turn_settlement("pending"));
        assert!(!acp_subagent_status_blocks_turn_settlement("idle"));
        assert_eq!(empty_snapshot_state(), SnapshotMessageState::default());
    }

    #[tokio::test]
    async fn reads_capabilities_and_the_shared_pool_arguments() {
        let base = json!({"turns": {"supportsInterrupt": true}});
        assert_eq!(read_capabilities(&base, None).await, base);
        let goals: AcpEffect<bool> = Arc::new(|| Box::pin(std::future::ready(true)));
        assert_eq!(
            read_capabilities(&base, Some(&goals)).await["turns"]["supportsNativeGoals"],
            true
        );
        assert_eq!(acp_shared_process_pool_args("i", false, None), None);
        assert_eq!(
            acp_shared_process_pool_args("i", true, None),
            Some(AcpSharedProcessPoolArgs {
                name: "acp:i".to_owned(),
                isolate_directories: true
            })
        );
    }

    #[test]
    fn the_first_unknown_session_claims_the_pending_environment() {
        let environment = HashMap::from([("A".to_owned(), "1".to_owned())]);
        let mut environments = AcpTerminalEnvironments::new(Some(environment.clone()), None);
        assert_eq!(
            environments.environment_for_session("s"),
            Some(environment.clone())
        );
        assert_eq!(environments.environment_for_session("other"), None);
        let context = AcpMcpContext {
            process_environment: Some(environment.clone()),
            ..AcpMcpContext::default()
        };
        environments.remember("s", &context);
        assert_eq!(
            environments.environment_for_session("s"),
            Some(environment.clone())
        );
        assert_eq!(environments.environment_for_session("other"), None);
        environments.prepare(&context, Some("other"));
        assert_eq!(environments.environment_for_session("third"), None);
        assert_eq!(
            environments.environment_for_session("other"),
            Some(environment)
        );
    }

    #[test]
    fn keeps_the_latest_256_tool_calls_with_terminals() {
        let mut index = AcpEmbeddedTerminalIndex::default();
        let terminals = |call: usize| AcpEmbeddedTerminals {
            session_id: "s".to_owned(),
            terminal_ids: vec![format!("term{call}")],
            tool_call_id: format!("call{call}"),
        };
        for call in 0..256 {
            index.remember(terminals(call));
        }
        index.remember(terminals(0));
        index.remember(terminals(256));
        let command = |_: &str, terminal: &str| Some(terminal.to_owned());
        assert_eq!(index.commands("s", "call0", command), ["term0"]);
        assert!(index.commands("s", "call1", command).is_empty());
        assert_eq!(index.tool_call_ids_by_agent_terminal_id.len(), 256);
        assert_eq!(session_scoped_id("a", "b\""), "[\"a\",\"b\\\"\"]");
    }
}
