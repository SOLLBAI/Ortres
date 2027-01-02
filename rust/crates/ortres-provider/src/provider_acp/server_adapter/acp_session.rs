#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! The shared state of `openSession` in `packages/provider-acp/src/server/adapter.ts` (the closure
//! that starts at line 2259), and its first helpers (lines 2262–2501). The functions of the
//! closure are methods of [`AcpSession`] in the files of this folder.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::acp_completed_turn_should_terminalize_tool::{
    AcpCarryoverSubagents, AcpEmbeddedTerminalIndex, AcpNativeChildSession,
    AcpTerminalEnvironments, PendingRuntimeRequest, SnapshotMessageState, empty_snapshot_state,
    session_scoped_id,
};
use super::acp_mcp_call_launcher::AcpMcpContext;
use super::acp_model_selection_error::AcpAdapterV2Flavor;
use super::acp_negotiated_flag::{
    AcpAdapterV2Options, AcpAdapterV2SubagentUpdate, acp_provider_item_native_id,
    read_negotiated_flag,
};
use super::acp_runtime::{AcpRuntimeRef, AcpSharedProcessPoolRef};
use super::acp_session_parts::AcpSessionParts;
use super::acp_session_scope::{AcpPermit, AcpScope, lock};
use super::node_status::{
    AcpDeferred, AcpNativeBuildConfiguration, AcpOrderedMap, AcpPlans, AcpRuntimeTeardownState,
    AcpTurnRef,
};
use super::{AcpAdapterV2NativeLogging, AcpForegroundState};
use crate::acp_terminal::AcpAgentTerminalState;
use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::ProviderAdapterV2Event;
use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_acp::server_client_terminals::{
    AcpClientTerminals, AcpClientTerminalsOptions, AcpClientTerminalsServices,
    make_acp_client_terminals,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy, ProviderInteractionMode,
    RuntimeMode,
};
use crate::provider_options::ModelSelection;
use crate::server_acp_session_router::AcpError;
use crate::server_client_policy::{AcpClientPolicyGrants, make_acp_client_policy_grants};
use crate::server_mcp_over_acp_bridge::AcpMcpOverAcpBridge;
use crate::server_mcp_provider_sessions::McpProviderSessions;
use crate::server_notification::BackgroundWorkReport;

pub type AcpSessionFlavor = AcpAdapterV2Flavor<AcpRuntimeRef, AcpSharedProcessPoolRef>;
pub type AcpSessionOptions = AcpAdapterV2Options<AcpRuntimeRef, AcpSharedProcessPoolRef>;
/// TypeScript mutates one child object from several functions.
pub type AcpNativeChildRef = Arc<Mutex<AcpNativeChildSession>>;
/// `openAgentRequests`; `Arc::ptr_eq` is the TypeScript `===`.
pub type AcpOpenAgentRequests = Arc<Mutex<HashSet<String>>>;
/// `compactionMarkers`' `Symbol()`: unique in its session.
pub type AcpCompactionMarker = u64;

/// `IdAllocator.IdAllocatorV2`, the members the closure uses. The driver is the flavor's.
pub trait AcpIdAllocator: Send + Sync {
    fn node_from_provider_item(&self, driver: &str, native_item_id: &str) -> String;
    fn message_from_provider_item(&self, driver: &str, native_item_id: &str) -> String;
    fn turn_item_from_provider_item(&self, driver: &str, native_item_id: &str) -> String;
    fn provider_turn(&self, driver: &str, native_turn_id: &str) -> String;
    fn provider_thread(
        &self,
        driver: &str,
        provider_instance_id: &str,
        native_thread_id: &str,
    ) -> String;
    fn subagent_thread(
        &self,
        driver: &str,
        provider_instance_id: &str,
        native_thread_id: &str,
    ) -> String;
    fn approval_node(&self, request_id: &str) -> String;
    fn approval_turn_item(&self, request_id: &str) -> String;
    /// `allocate.plan`.
    fn allocate_plan(&self, thread_id: &str, run_id: &str, driver: &str) -> String;
    /// `allocate.runtimeRequest`.
    fn allocate_runtime_request(
        &self,
        driver: &str,
        provider_turn_id: &str,
        native_request_id: &str,
    ) -> String;
}

/// The services `makeAcpAdapterV2` captures, and the clock.
pub trait AcpSessionHost: Send + Sync {
    /// `Clock.currentTimeMillis`; `DateTime.now` reads the same clock.
    fn now_ms(&self) -> i64;
    /// `Effect.sleep`.
    fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()>;
    /// `random.uuidV4()`.
    fn random_uuid(&self) -> String;
    /// `process.cwd()`.
    fn cwd(&self) -> String;
    /// `new URL(url).href`, or `None` when the URL does not parse.
    fn href(&self, url: &str) -> Option<String>;
    /// `Effect.logInfo`.
    fn log_info(&self, message: &str, annotations: Value);
    /// `Effect.logWarning`.
    fn log_warning(&self, message: &str, annotations: Value);
    /// `Effect.logError`.
    fn log_error(&self, message: &str, annotations: Value);
    /// `t3AcpPromptWithInstructions` (#1143).
    fn t3_acp_prompt_with_instructions(
        &self,
        prompt: &str,
        state: T3AcpInstructionState,
        previous_state: Option<T3AcpInstructionState>,
        user_request_first: bool,
    ) -> String;
    /// `host.resolveAttachmentPath`.
    fn resolve_attachment_path(&self, attachment: &Value) -> Option<String>;
    /// `host.resolveExtractedTextPath`; `None` when the host has none.
    fn resolve_extracted_text_path(&self, path: &str) -> Option<String>;
    /// `readMcpContext(threadId)`.
    fn read_mcp_context(&self, thread_id: Option<String>) -> BoxFuture<'static, AcpMcpContext>;
    /// `readCapabilities`: `OrchestrationV2ProviderCapabilities`.
    fn read_capabilities(&self) -> BoxFuture<'static, Value>;
}

/// A value of `nativeResponseAcknowledgements`.
#[derive(Clone)]
pub struct AcpNativeResponseAcknowledgement {
    pub acknowledgement: AcpDeferred<Result<(), AcpError>>,
    pub generation: u64,
}

/// `lastTurnRoute`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpTurnRoute {
    pub thread_id: String,
    pub provider_thread_id: String,
}

/// `wakeReports`; the default is `noWakeReports`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpWakeReports {
    pub reports: AcpOrderedMap<BackgroundWorkReport>,
    pub offered: HashSet<String>,
}

/// `T3AcpInstructionState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct T3AcpInstructionState {
    pub interaction_mode: ProviderInteractionMode,
    pub has_t3_mcp: bool,
    pub has_device_tools: bool,
    pub tools_instructed_by_mcp: Option<bool>,
}

/// The compact form persisted in `nativeMetadata.deliveredInstructions.instructions`.
pub(super) fn instruction_state_tag(state: T3AcpInstructionState) -> String {
    json!([
        match state.interaction_mode {
            ProviderInteractionMode::Plan => "plan",
            ProviderInteractionMode::Default => "default",
        },
        state.has_t3_mcp,
        state.has_device_tools,
        state.tools_instructed_by_mcp,
    ])
    .to_string()
}

/// `lastCapturedProposedPlan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpCapturedProposedPlan {
    pub native_turn_id: String,
    pub markdown: String,
    pub plan_id: String,
}

/// `lateSessionSetup`.
#[derive(Default)]
pub struct AcpLateSessionSetup {
    pub open_session_configured: bool,
    pub pending: Option<BoxFuture<'static, ()>>,
}

/// The `const`s that follow the first successful start (lines 8366–8407 and 8756).
#[derive(Debug, Clone)]
pub struct AcpStartedSession {
    pub started: AcpSessionRuntimeStartResult,
    pub steers_with_prompt: bool,
    /// `OrchestrationV2ProviderCapabilities`.
    pub capabilities: Value,
    pub can_load_session: bool,
    pub can_resume_session: bool,
    pub supports_image_prompts: bool,
}

/// Every `let`, `Ref` and mutable collection of the closure.
pub struct AcpSessionState {
    /// Only ever 2.
    pub item_identity_version: Option<u8>,

    /// `terminalEnvironmentBySessionId` and `pendingTerminalEnvironment`.
    pub terminal_environments: AcpTerminalEnvironments,
    /// `embeddedTerminalsByToolCallId` and `toolCallIdsByAgentTerminalId`.
    pub embedded_terminals: AcpEmbeddedTerminalIndex,
    pub agent_terminals_by_id: HashMap<String, AcpAgentTerminalState>,

    pub client_policy_grants: AcpClientPolicyGrants,
    pub latest_runtime_policy: ProviderAdapterV2RuntimePolicy,
    pub latest_model_selection: ModelSelection,

    pub active_turn: Option<AcpTurnRef>,
    pub steer_injections: HashMap<String, AcpDeferred>,
    pub pending_stop_close_turn: Option<AcpTurnRef>,
    pub follows_agent_work_state: bool,
    pub post_settle_continuation_enabled: bool,
    pub defers_finalize_for_background_work: bool,
    /// The last `state_update` session update.
    pub agent_work: Option<Value>,
    pub root_foreground_work: Option<AcpForegroundState>,
    /// Tokens from `AcpSession::next_token`.
    pub agent_requests: HashSet<u64>,
    pub native_children: AcpOrderedMap<AcpNativeChildRef>,
    pub turn_attached: AcpDeferred<bool>,

    pub active_session_id: Option<String>,
    pub loading_session_id: Option<String>,
    /// `ThreadTokenUsageSnapshot` values.
    pub context_usage_by_session_id: HashMap<String, Value>,
    /// `OrchestrationV2ProviderThreadNativeMetadata` values.
    pub native_metadata_by_session_id: HashMap<String, Value>,
    /// `OrchestrationV2ProviderThread` values.
    pub provider_thread_by_native_session_id: HashMap<String, Value>,
    /// The `Arc` keeps the identity check of `adoptLateSessionSetup`.
    pub native_build_configuration_by_session_id: HashMap<String, Arc<AcpNativeBuildConfiguration>>,
    pub plans_by_session_id: HashMap<String, AcpPlans>,
    pub initial_session_activation_failure: Option<(String, AcpError)>,
    pub active_session_setup: Option<AcpSessionRuntimeStartResult>,
    pub active_selection: Option<ModelSelection>,
    pub active_interaction_mode: Option<ProviderInteractionMode>,
    pub configured_modes: AcpOrderedMap<String>,
    pub configured_runtime_mode: Option<RuntimeMode>,

    pub prompt_instruction_states: HashMap<String, T3AcpInstructionState>,
    pub prompt_runtime_instructions: HashMap<String, String>,
    /// Sessions whose persisted `deliveredInstructions` was already read.
    pub restored_instruction_sessions: HashSet<String>,
    pub delivered_app_context: HashMap<String, HashMap<String, String>>,
    pub compaction_markers: HashMap<String, AcpCompactionMarker>,
    pub completed_compaction_ids: HashSet<String>,

    pub runtime_restart_required: bool,
    pub runtime_teardown_state: AcpRuntimeTeardownState,
    pub runtime_callback_generation: u64,
    pub runtime_callback_generation_counter: u64,
    pub native_response_acknowledgements: AcpOrderedMap<AcpNativeResponseAcknowledgement>,
    pub pending_runtime_requests: AcpOrderedMap<PendingRuntimeRequest>,
    pub next_elicitation_ordinal: u64,
    pub elicitation_session_nonce: u64,
    pub snapshot: SnapshotMessageState,

    pub last_turn_route: Option<AcpTurnRoute>,
    /// `SessionNotification` values.
    pub wake_buffer: Vec<Value>,
    pub wake_reports: AcpWakeReports,
    pub continuation_requested: bool,
    pub continuation_generation: u64,
    pub continuation_closed: bool,
    pub stopped_run_quarantine: bool,
    pub carryover_subagents: Option<AcpCarryoverSubagents>,
    pub handled_background_task_ids_in_active_turn: HashSet<String>,
    pub mid_turn_unreported_completed_task_ids: HashSet<String>,
    pub suppress_post_settle_monitor_prompt: bool,
    pub running_background_task_ids: HashSet<String>,
    pub detached_background_commands: AcpOrderedMap<AcpTurnRef>,
    pub ended_background_task_ids: AcpOrderedMap<()>,

    pub late_session_setup: AcpLateSessionSetup,
    pub open_agent_requests: AcpOpenAgentRequests,
    pub runtime_scope: Option<AcpScope>,
    pub runtime: Option<AcpRuntimeRef>,
    pub runtime_mcp_bridge: Option<AcpMcpOverAcpBridge>,
    pub last_captured_proposed_plan: Option<AcpCapturedProposedPlan>,
    /// `OrchestrationV2ProviderSession`. `None` until line 8757 assigns it; until then
    /// `refreshModelSwitchCapability` and `reportStartupPhase` do nothing.
    pub provider_session: Option<Value>,
}

/// What [`AcpSession::open`] needs from `makeAcpAdapterV2` and `openSession`.
pub struct AcpSessionInput {
    pub options: AcpSessionOptions,
    pub input: ProviderAdapterV2OpenSessionInput,
    /// `readMcpContext(input.threadId).processEnvironment`, read before the session opens.
    pub initial_process_environment: Option<HashMap<String, String>>,
    pub host: Arc<dyn AcpSessionHost>,
    pub id_allocator: Arc<dyn AcpIdAllocator>,
    pub mcp_sessions: McpProviderSessions,
    pub shared_processes: Option<AcpSharedProcessPoolRef>,
    pub client_terminals_services: AcpClientTerminalsServices,
    pub parts: Arc<dyn AcpSessionParts>,
    /// The scope of `openSession`.
    pub session_scope: AcpScope,
}

/// The `openSession` closure.
pub struct AcpSession {
    pub options: AcpSessionOptions,
    pub input: ProviderAdapterV2OpenSessionInput,
    pub host: Arc<dyn AcpSessionHost>,
    pub id_allocator: Arc<dyn AcpIdAllocator>,
    pub mcp_sessions: McpProviderSessions,
    pub shared_processes: Option<AcpSharedProcessPoolRef>,
    pub client_terminals: Option<AcpClientTerminals>,
    pub native_logging: Option<AcpAdapterV2NativeLogging>,
    pub parts: Arc<dyn AcpSessionParts>,
    pub session_scope: AcpScope,

    events: mpsc::UnboundedSender<ProviderAdapterV2Event>,
    events_receiver: Mutex<Option<mpsc::UnboundedReceiver<ProviderAdapterV2Event>>>,
    /// Command names by session id.
    pub advertised_command_names: watch::Sender<HashMap<String, HashSet<String>>>,

    pub runtime_transition_permit: AcpPermit,
    pub runtime_callback_permit: AcpPermit,
    pub continuation_permit: AcpPermit,
    pub text_emission_permit: AcpPermit,

    /// Set once, after the first successful start.
    pub started: OnceLock<AcpStartedSession>,
    state: Mutex<AcpSessionState>,
    tokens: AtomicU64,
}

/// `providerNativeId`, `providerNodeId`, `providerMessageId`, `providerTurnItemId` and
/// `deriveProviderTurnId` with one read of `itemIdentityVersion`.
pub struct AcpItemIds<'a> {
    session: &'a AcpSession,
    item_identity_version: Option<u8>,
}

impl AcpItemIds<'_> {
    pub fn item_identity_version(&self) -> Option<u8> {
        self.item_identity_version
    }

    /// `providerNativeId`.
    pub fn native(&self, native_id: &str) -> String {
        acp_provider_item_native_id(
            &self.session.options.instance_id,
            self.item_identity_version,
            native_id,
        )
    }

    /// `providerNodeId`.
    pub fn node(&self, native_item_id: &str) -> String {
        self.session
            .id_allocator
            .node_from_provider_item(self.session.driver(), &self.native(native_item_id))
    }

    /// `providerMessageId`.
    pub fn message(&self, native_item_id: &str) -> String {
        self.session
            .id_allocator
            .message_from_provider_item(self.session.driver(), &self.native(native_item_id))
    }

    /// `providerTurnItemId`.
    pub fn turn_item(&self, native_item_id: &str) -> String {
        self.session
            .id_allocator
            .turn_item_from_provider_item(self.session.driver(), &self.native(native_item_id))
    }

    /// `deriveProviderTurnId`.
    pub fn provider_turn(&self, native_turn_id: &str) -> String {
        self.session
            .id_allocator
            .provider_turn(self.session.driver(), &self.native(native_turn_id))
    }
}

static NEXT_ELICITATION_SESSION_NONCE: AtomicU64 = AtomicU64::new(1);

fn next_elicitation_session_nonce() -> u64 {
    NEXT_ELICITATION_SESSION_NONCE.fetch_add(1, Ordering::Relaxed)
}

impl AcpSession {
    /// Lines 2259–2501 of `openSession`, without starting a runtime.
    pub async fn open(input: AcpSessionInput) -> Arc<Self> {
        let AcpSessionInput {
            options,
            input,
            initial_process_environment,
            host,
            id_allocator,
            mcp_sessions,
            shared_processes,
            client_terminals_services,
            parts,
            session_scope,
        } = input;
        let state = AcpSessionState {
            item_identity_version: input
                .initial_provider_item_identity_version
                .or_else(|| input.initial_native_thread_id.is_none().then_some(2)),
            terminal_environments: AcpTerminalEnvironments::new(
                initial_process_environment,
                input.initial_native_thread_id.clone(),
            ),
            embedded_terminals: AcpEmbeddedTerminalIndex::default(),
            agent_terminals_by_id: HashMap::new(),
            client_policy_grants: make_acp_client_policy_grants(),
            latest_runtime_policy: input.runtime_policy.clone(),
            latest_model_selection: input.model_selection.clone(),
            active_turn: None,
            steer_injections: HashMap::new(),
            pending_stop_close_turn: None,
            follows_agent_work_state: false,
            post_settle_continuation_enabled: false,
            defers_finalize_for_background_work: false,
            agent_work: None,
            root_foreground_work: None,
            agent_requests: HashSet::new(),
            native_children: AcpOrderedMap::default(),
            turn_attached: AcpDeferred::new(),
            active_session_id: None,
            loading_session_id: None,
            context_usage_by_session_id: HashMap::new(),
            native_metadata_by_session_id: HashMap::new(),
            provider_thread_by_native_session_id: HashMap::new(),
            native_build_configuration_by_session_id: HashMap::new(),
            plans_by_session_id: HashMap::new(),
            initial_session_activation_failure: None,
            active_session_setup: None,
            active_selection: None,
            active_interaction_mode: None,
            configured_modes: AcpOrderedMap::default(),
            configured_runtime_mode: None,
            prompt_instruction_states: HashMap::new(),
            prompt_runtime_instructions: HashMap::new(),
            restored_instruction_sessions: HashSet::new(),
            delivered_app_context: HashMap::new(),
            compaction_markers: HashMap::new(),
            completed_compaction_ids: HashSet::new(),
            runtime_restart_required: false,
            runtime_teardown_state: AcpRuntimeTeardownState::Idle,
            runtime_callback_generation: 0,
            runtime_callback_generation_counter: 0,
            native_response_acknowledgements: AcpOrderedMap::default(),
            pending_runtime_requests: AcpOrderedMap::default(),
            next_elicitation_ordinal: 0,
            elicitation_session_nonce: next_elicitation_session_nonce(),
            snapshot: empty_snapshot_state(),
            last_turn_route: None,
            wake_buffer: Vec::new(),
            wake_reports: AcpWakeReports::default(),
            continuation_requested: false,
            continuation_generation: 0,
            continuation_closed: false,
            stopped_run_quarantine: false,
            carryover_subagents: None,
            handled_background_task_ids_in_active_turn: HashSet::new(),
            mid_turn_unreported_completed_task_ids: HashSet::new(),
            suppress_post_settle_monitor_prompt: false,
            running_background_task_ids: HashSet::new(),
            detached_background_commands: AcpOrderedMap::default(),
            ended_background_task_ids: AcpOrderedMap::default(),
            late_session_setup: AcpLateSessionSetup::default(),
            open_agent_requests: AcpOpenAgentRequests::default(),
            runtime_scope: None,
            runtime: None,
            runtime_mcp_bridge: None,
            last_captured_proposed_plan: None,
            provider_session: None,
        };
        let native_logging = options
            .native_logging
            .as_ref()
            .map(|logging| logging(&input.thread_id));
        let (events, receiver) = mpsc::unbounded_channel();
        let session = Arc::new_cyclic(|weak: &Weak<Self>| {
            let client_terminals = options.client_terminals.as_ref().map(|terminals| {
                let session = Weak::clone(weak);
                make_acp_client_terminals(
                    AcpClientTerminalsOptions {
                        shell_commands: terminals.shell_commands.unwrap_or(false),
                        default_cwd: input
                            .runtime_policy
                            .cwd
                            .clone()
                            .unwrap_or_else(|| host.cwd()),
                        environment: terminals.environment.clone().map(|environment| {
                            environment
                                .into_iter()
                                .map(|(name, value)| (name, Some(value)))
                                .collect()
                        }),
                        environment_for_session: Some(Arc::new(move |session_id| {
                            let environment = session.upgrade()?.with_state(|state| {
                                state
                                    .terminal_environments
                                    .environment_for_session(session_id)
                            })?;
                            Some(
                                environment
                                    .into_iter()
                                    .map(|(name, value)| (name, Some(value)))
                                    .collect(),
                            )
                        })),
                        force_kill_after: None,
                    },
                    client_terminals_services,
                )
            });
            Self {
                options,
                input,
                host,
                id_allocator,
                mcp_sessions,
                shared_processes,
                client_terminals,
                native_logging,
                parts,
                session_scope,
                events,
                events_receiver: Mutex::new(Some(receiver)),
                advertised_command_names: watch::Sender::new(HashMap::new()),
                runtime_transition_permit: AcpPermit::default(),
                runtime_callback_permit: AcpPermit::default(),
                continuation_permit: AcpPermit::default(),
                text_emission_permit: AcpPermit::default(),
                started: OnceLock::new(),
                state: Mutex::new(state),
                tokens: AtomicU64::new(0),
            }
        });
        if let Some(terminals) = session.client_terminals.clone() {
            session
                .session_scope
                .add_finalizer(async move { terminals.dispose_all().await })
                .await;
        }
        session
    }

    pub fn flavor(&self) -> &AcpSessionFlavor {
        &self.options.flavor
    }

    pub fn driver(&self) -> &str {
        &self.options.flavor.driver
    }

    /// One synchronous step on the state. The closure must not await, must not call another
    /// method of the session, and may lock a turn or a subagent only after this lock.
    pub fn with_state<R>(&self, step: impl FnOnce(&mut AcpSessionState) -> R) -> R {
        step(&mut lock(&self.state))
    }

    /// `Ref.get(activeTurn)`.
    pub fn active_turn(&self) -> Option<AcpTurnRef> {
        self.with_state(|state| state.active_turn.clone())
    }

    /// `runtime`; `None` before `spawnAcpRuntime` first assigned it.
    pub fn runtime(&self) -> Option<AcpRuntimeRef> {
        self.with_state(|state| state.runtime.clone())
    }

    /// The identity of a `{}` or `Symbol()`.
    pub fn next_token(&self) -> u64 {
        self.tokens.fetch_add(1, Ordering::Relaxed)
    }

    /// `DateTime.now`.
    pub fn now(&self) -> String {
        iso_from_epoch_ms(self.host.now_ms())
    }

    /// The consumer side of `events`; `None` once taken.
    pub fn take_events(&self) -> Option<mpsc::UnboundedReceiver<ProviderAdapterV2Event>> {
        lock(&self.events_receiver).take()
    }

    /// `emitProviderEvent`. Nobody reads the queue after the session closed.
    pub fn emit_provider_event(&self, event: ProviderAdapterV2Event) {
        let _ = self.events.send(event);
    }

    /// The session's native item ids under its present identity version. Take it before locking a
    /// turn or a subagent, whose locks come after the state's.
    pub fn item_ids(&self) -> AcpItemIds<'_> {
        AcpItemIds {
            session: self,
            item_identity_version: self.with_state(|state| state.item_identity_version),
        }
    }

    /// `useProviderThreadIdentity`; `thread` is an `OrchestrationV2ProviderThread`.
    pub fn use_provider_thread_identity(&self, thread: &Value) {
        let version = thread
            .pointer("/nativeMetadata/itemIdentityVersion")
            .and_then(Value::as_u64)
            .and_then(|version| u8::try_from(version).ok());
        self.with_state(|state| state.item_identity_version = version);
    }

    /// `embeddedTerminalCommands`.
    pub fn embedded_terminal_commands(&self, session_id: &str, tool_call_id: &str) -> Vec<String> {
        // The client terminals call back into this state, so they are read outside its lock.
        let terminal_ids = self.with_state(|state| {
            state
                .embedded_terminals
                .commands(session_id, tool_call_id, |_, terminal_id| {
                    Some(terminal_id.to_owned())
                })
        });
        terminal_ids
            .iter()
            .filter_map(|terminal_id| {
                self.client_terminals
                    .as_ref()
                    .and_then(|terminals| terminals.read_command_line(terminal_id))
                    .or_else(|| {
                        self.with_state(|state| {
                            state
                                .agent_terminals_by_id
                                .get(&session_scoped_id(session_id, terminal_id))
                                .and_then(|terminal| terminal.command.clone())
                        })
                    })
            })
            .collect()
    }

    /// `steerInjection`.
    pub fn steer_injection(&self, steer_id: &str) -> AcpDeferred {
        self.with_state(|state| {
            state
                .steer_injections
                .entry(steer_id.to_owned())
                .or_default()
                .clone()
        })
    }

    /// `extractSubagentUpdate`.
    pub fn extract_subagent_update(
        &self,
        tool: &AcpToolCallState,
    ) -> Option<AcpAdapterV2SubagentUpdate> {
        let follows = self.with_state(|state| state.follows_agent_work_state);
        if self.flavor().extract_subagent_session_event.is_some() && !follows {
            return None;
        }
        self.flavor()
            .extract_subagent_update
            .as_ref()
            .and_then(|extract| extract(tool))
    }

    /// `setActiveSessionSetup`.
    pub fn set_active_session_setup(&self, setup: AcpSessionRuntimeStartResult) {
        let flavor = self.flavor();
        let continues = self.options.continuation_requests.is_some();
        let initialized = &setup.initialize_result;
        let follows = flavor.follow_agent_work_state
            && continues
            && initialized.get("protocolVersion").and_then(Value::as_u64) == Some(2);
        let post_settle = continues
            && read_negotiated_flag(flavor.enable_post_settle_continuation.as_ref(), initialized);
        let defers = read_negotiated_flag(
            flavor.defer_finalize_for_background_work.as_ref(),
            initialized,
        );
        self.with_state(|state| {
            state.follows_agent_work_state = follows;
            state.post_settle_continuation_enabled = post_settle;
            state.defers_finalize_for_background_work = defers;
            state.agent_work = None;
            state.root_foreground_work = None;
            state.agent_requests.clear();
            state.native_children.clear();
            state.active_session_setup = Some(setup);
        });
    }
}
