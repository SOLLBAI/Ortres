//! What the cases of `ProviderSessionManager.test.ts` share: the manager on an in-memory database,
//! a provider that records what happens to it, and a clock that only the test moves.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2OpenSessionInput, ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_mcp_provider_sessions::{self, McpProviderSessions};
use ortres_shared::agent_scope::{AgentScope, AgentScopeShape};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_projection::{ThreadProjectionRead, read_thread_projection};
use serde_json::{Value, json};

use super::*;
use crate::command_output_hub::{CommandOutputHub, HubDeps};
use crate::event_sink::sql_context::{self, EventSinkOptions, SqlEventSink};
use crate::event_sink::test_fixture::{NoHosts, database};
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::provider_adapter_registry;
use crate::provider_event_ingestor::normalize::{
    self, ProviderEventIngestorServices, no_usage_limit_reset, with,
};
use crate::sql_client::{Clock, SqlClient};
use crate::thread_command_executor;

pub(crate) mod clock;
mod provider;
mod services;
pub(super) mod sinks;

pub(super) use clock::{Latch, Pause, Queue, TestClock, settle};
pub(super) use provider::{EventQueue, FakeProvider};
pub(super) use services::{
    FakeHostResources, FakeMcpSessionRegistry, FakeProjects, FakeServerSettings,
};
pub(super) use sinks::SinkHook;

pub(super) const DRIVER: &str = "codex";
pub(super) const INSTANCE: &str = "codex";

pub(super) type AdapterResult<T> = Result<T, ProviderAdapterV2Error>;
/// An `Effect.Effect<T>` that may run many times.
pub(super) type Hook<T> = Arc<dyn Fn() -> BoxFuture<'static, T> + Send + Sync>;
pub(super) type BeforeOpen =
    Arc<dyn Fn(ProviderAdapterV2OpenSessionInput) -> BoxFuture<'static, ()> + Send + Sync>;

pub(super) fn hook<T, F>(run: impl Fn() -> F + Send + Sync + 'static) -> Hook<T>
where
    F: Future<Output = T> + Send + 'static,
{
    Arc::new(move || Box::pin(run()))
}

pub(super) fn before_open<F>(
    run: impl Fn(ProviderAdapterV2OpenSessionInput) -> F + Send + Sync + 'static,
) -> BeforeOpen
where
    F: Future<Output = ()> + Send + 'static,
{
    Arc::new(move |input| Box::pin(run(input)))
}

/// The options of `layerTest`.
#[derive(Clone, Default)]
pub(super) struct LayerTest {
    pub(super) idle_timeout_ms: Option<i64>,
    pub(super) max_idle_pin_ms: Option<i64>,
    pub(super) max_live_sessions: Option<i64>,
    pub(super) without_browser: bool,
    pub(super) fail_event_stream: bool,
    pub(super) normalize_thread_load_model_selection: Option<fn(ModelSelection) -> ModelSelection>,
    /// `CodexCapabilities` without one.
    pub(super) capabilities: Option<Value>,
    pub(super) extension_statuses: Option<Value>,
    pub(super) before_open: Option<BeforeOpen>,
    pub(super) sink: Option<SinkHook>,
    /// Stops the next `McpSessionRegistry.resolve` for good.
    pub(super) pause_resolve: Option<Arc<Pause>>,
    pub(super) has_pending_background_work: Option<Hook<bool>>,
    pub(super) has_pending_background_work_for_thread: Option<Hook<bool>>,
    /// `backgroundTasksEndWithProcess: false`
    pub(super) background_tasks_outlive_process: bool,
    /// `hangSessionScopeClose`; opened once the close hangs.
    pub(super) hang_session_scope_close: Option<Latch>,
    /// Runs when a session's scope closes, before its process ends.
    pub(super) before_close: Option<Hook<()>>,
    pub(super) start_turn: Option<Hook<AdapterResult<()>>>,
    pub(super) interrupt_turn: Option<Hook<()>>,
    pub(super) before_unload: Option<Hook<()>>,
    pub(super) archive: Option<Hook<AdapterResult<()>>>,
    /// The process exists before `before_open`, so an open that stops there has to end it.
    pub(super) spawn_before_open: bool,
    /// The one process that every session shares.
    pub(super) shared_process_key: Option<&'static str>,
    pub(super) server_settings: Option<Arc<FakeServerSettings>>,
    pub(super) project_service: Option<Arc<dyn ProviderSessionProjects>>,
    /// Stats on a blocking thread, as the server does. Then `settle` does not wait for an open.
    pub(super) host_file_system: bool,
    pub(super) installation_gate: Option<Arc<dyn ProviderSessionInstallationGate>>,
    pub(super) host_memory: Option<Arc<FakeHostResources>>,
    pub(super) agent_scope: Option<Arc<dyn AgentScopeShape>>,
    /// A database to share with another layer, for testing a restart.
    pub(super) projections: Option<SqlClient>,
}

pub(super) struct World {
    pub(super) manager: ProviderSessionManagerV2,
    pub(super) provider: Arc<FakeProvider>,
    pub(super) clock: Arc<TestClock>,
    pub(super) sink: Arc<SqlEventSink>,
    pub(super) projections: SqlClient,
    pub(super) mcp_registry: Arc<FakeMcpSessionRegistry>,
    pub(super) mcp_sessions: McpProviderSessions,
}

impl LayerTest {
    pub(super) fn build(self) -> World {
        let clock = Arc::new(TestClock::default());
        let now: Clock = {
            let clock = Arc::clone(&clock);
            Arc::new(move || clock.now())
        };
        let projections = self
            .projections
            .clone()
            .unwrap_or_else(|| SqlClient::new(database()));
        let sink = Arc::new(sql_context::layer(
            projections.clone(),
            EventSinkOptions {
                hosts: Arc::new(NoHosts),
                now: Arc::clone(&now),
                batch_provider_commits: true,
                is_viewed: Arc::new(|_| false),
            },
        ));
        let hooked = Arc::new(sinks::HookedSink {
            inner: Arc::clone(&sink),
            hook: self.sink.clone(),
        });
        let ingestor = normalize::layer(ProviderEventIngestorServices {
            event_sink: hooked.clone(),
            projections: projections.clone(),
            resolve_branch_name: Arc::new(|_, _| Box::pin(async { Ok(None) })),
            thread_commands: Arc::new(thread_command_executor::layer()),
            agent_scope: Arc::new(AgentScope),
            get_instance: Arc::new(|_| Box::pin(async { None })),
            usage_limit_reset_at: no_usage_limit_reset(),
            now,
        });
        let mcp_sessions = server_mcp_provider_sessions::make();
        let mcp_registry = Arc::new(FakeMcpSessionRegistry::new(self.pause_resolve.clone()));
        let options = ProviderSessionManagerV2LayerOptions {
            idle_timeout_ms: self.idle_timeout_ms,
            max_idle_pin_ms: self.max_idle_pin_ms,
            max_live_sessions: self.max_live_sessions,
            configure_mcp: None,
            without_browser: self.without_browser,
        };
        let (settings, projects) = (self.server_settings.clone(), self.project_service.clone());
        let (gate, host) = (self.installation_gate.clone(), self.host_memory.clone());
        let agent_scope = self.agent_scope.clone();
        let file_system: Arc<dyn ProviderSessionFileSystem> = if self.host_file_system {
            Arc::new(HostFileSystem)
        } else {
            Arc::new(services::InlineFileSystem)
        };
        let provider = FakeProvider::new(self, Arc::clone(&clock), mcp_sessions.clone());
        let manager = layer_with_options(
            ProviderSessionManagerV2Services {
                registry: provider_adapter_registry::single(provider.adapter()),
                file_system,
                mcp_session_registry: mcp_registry.clone(),
                routes_alike: |left, right| left == right,
                mcp_sessions: mcp_sessions.clone(),
                server_settings: settings.map(|settings| settings as _),
                project_service: projects,
                team_workspaces: None,
                event_sink: hooked,
                command_output: Arc::new(CommandOutputHub::new(HubDeps::new(
                    Arc::clone(&sink),
                    projections.clone(),
                ))),
                provider_event_ingestor: Arc::new(ingestor),
                projection_store: projections.clone(),
                agent_scope: agent_scope.unwrap_or_else(|| Arc::new(AgentScope)),
                installation_gate: gate.unwrap_or_else(|| Arc::new(services::OpenGate)),
                host_resources: host.map(|host| host as _),
                clock: clock.clone(),
            },
            options,
        );
        World {
            manager,
            provider,
            clock,
            sink,
            projections,
            mcp_registry,
            mcp_sessions,
        }
    }
}

pub(super) fn model_selection() -> ModelSelection {
    ModelSelection {
        instance_id: INSTANCE.to_owned(),
        model: "gpt-5.4".to_owned(),
        options: None,
    }
}

pub(super) fn cwd() -> String {
    std::env::current_dir()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

pub(super) fn runtime_policy() -> ProviderAdapterV2RuntimePolicy {
    let policy =
        json!({ "runtimeMode": "full-access", "interactionMode": "default", "cwd": cwd() });
    serde_json::from_value(policy).unwrap()
}

pub(super) fn derive_provider_thread(native_thread_id: &str) -> String {
    derive::provider_thread(DRIVER, None, native_thread_id)
}

/// What a case changes about `makeThreadCreatedEvent`.
#[derive(Debug, Clone, Default)]
pub(super) struct ThreadCreated<'a> {
    pub(super) project_id: Option<&'a str>,
    pub(super) delegated_by: Option<&'a str>,
}

impl World {
    /// The clock's time as the wire writes it.
    pub(super) fn now(&self) -> String {
        format_iso_millis(self.clock.now())
    }

    pub(super) async fn write(&self, events: Vec<Value>) {
        let input = WriteWithEffectsInput {
            events,
            ..WriteWithEffectsInput::default()
        };
        SqlEventSink::write(&self.sink, input).await.unwrap();
    }

    /// An event of the thread at the current time.
    pub(super) fn event(&self, event_type: &str, thread_id: &str, payload: Value) -> Value {
        json!({
            "id": allocate::event(allocate::EventInput {
                thread_id: Some(thread_id),
                ..allocate::EventInput::default()
            }),
            "type": event_type,
            "threadId": thread_id,
            "occurredAt": self.now(),
            "payload": payload,
        })
    }

    /// `makeThreadCreatedEvent`
    pub(super) fn thread_created(&self, thread_id: &str, input: &ThreadCreated<'_>) -> Value {
        let project_id = input.project_id.map(str::to_owned);
        let root_thread_id = input.delegated_by.unwrap_or(thread_id);
        let payload = json!({
            "createdBy": "user",
            "creationSource": "web",
            "id": thread_id,
            "projectId": project_id
                .unwrap_or_else(|| allocate::project("provider-session-manager")),
            "title": "Provider session manager",
            "providerInstanceId": INSTANCE,
            "modelSelection": model_selection(),
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": derive_provider_thread("native-thread"),
            "lineage": {
                "parentThreadId": input.delegated_by,
                "relationshipToParent": input.delegated_by.map(|_| "subagent"),
                "rootThreadId": root_thread_id,
            },
            "forkedFrom": null,
            "createdAt": self.now(),
            "updatedAt": self.now(),
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        });
        self.event("thread.created", thread_id, payload)
    }

    /// Stores a new thread and answers the id for its session.
    pub(super) async fn create_thread(&self, thread_id: &str) -> String {
        let created = self.thread_created(thread_id, &ThreadCreated::default());
        self.write(vec![created]).await;
        allocate::provider_session(INSTANCE, thread_id)
    }

    pub(super) fn open_input(
        &self,
        thread_id: &str,
        provider_session_id: &str,
    ) -> OpenProviderSessionInput {
        OpenProviderSessionInput {
            thread_id: thread_id.to_owned(),
            provider_session_id: provider_session_id.to_owned(),
            model_selection: model_selection(),
            runtime_policy: runtime_policy(),
            resume_from_session: None,
            initial_native_thread_id: None,
            initial_provider_item_identity_version: None,
            on_waiting_for_capacity: None,
        }
    }

    pub(super) fn opening(
        &self,
        thread_id: &str,
        provider_session_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>>
    {
        self.manager
            .open(self.open_input(thread_id, provider_session_id))
    }

    pub(super) async fn open(
        &self,
        thread_id: &str,
        provider_session_id: &str,
    ) -> Arc<dyn ProviderAdapterV2SessionRuntime> {
        self.opening(thread_id, provider_session_id).await.unwrap()
    }

    pub(super) fn close(
        &self,
        provider_session_id: &str,
    ) -> BoxFuture<'static, ProviderSessionManagerV2Result<()>> {
        self.manager.close(provider_session_id)
    }

    pub(super) async fn get(
        &self,
        provider_session_id: &str,
    ) -> Option<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        self.manager.get(provider_session_id).await.unwrap()
    }

    /// The queue the provider's events of a session come from.
    pub(super) fn events_of(&self, provider_session_id: &str) -> EventQueue {
        self.provider.state().event_queues[provider_session_id].clone()
    }

    /// `projectionStore.getThreadProjection`
    pub(super) async fn projection(&self, thread_id: &str) -> Value {
        let read = |connection: &_| read_thread_projection(connection, thread_id);
        match self.projections.run(read).await.unwrap() {
            ThreadProjectionRead::Projection(projection) => projection,
            ThreadProjectionRead::ThreadNotFound(id) => panic!("no thread {id}"),
            ThreadProjectionRead::ReadError(id) => panic!("no projection of {id}"),
            ThreadProjectionRead::Deferred => panic!("handed back {thread_id}"),
        }
    }

    /// `makeProviderThread`
    pub(super) fn provider_thread(
        &self,
        thread_id: &str,
        provider_session_id: &str,
        native_thread_id: &str,
    ) -> Value {
        json!({
            "id": derive_provider_thread(native_thread_id),
            "driver": DRIVER,
            "providerInstanceId": INSTANCE,
            "providerSessionId": provider_session_id,
            "appThreadId": thread_id,
            "ownerNodeId": null,
            "nativeThreadRef": {
                "driver": DRIVER,
                "nativeId": native_thread_id,
                "strength": "strong",
            },
            "nativeConversationHeadRef": null,
            "status": "idle",
            "firstRunOrdinal": null,
            "lastRunOrdinal": null,
            "handoffIds": [],
            "forkedFrom": null,
            "createdAt": self.now(),
            "updatedAt": self.now(),
        })
    }

    /// The input of a `startTurn` of the thread's first run.
    pub(super) fn turn_input(
        &self,
        thread_id: &str,
        provider_thread: &Value,
        run_ordinal: u64,
    ) -> ProviderAdapterV2TurnInput {
        let run_id = derive::run(thread_id, i64::try_from(run_ordinal).unwrap());
        let input = json!({
            "appThread": self.thread_created(thread_id, &ThreadCreated::default())["payload"],
            "threadId": thread_id,
            "runId": run_id,
            "runOrdinal": run_ordinal,
            "providerTurnOrdinal": run_ordinal,
            "attemptId": derive::run_attempt(&run_id, 1),
            "rootNodeId": derive::root_node(&run_id),
            "providerThread": provider_thread,
            "message": {
                "messageId": format!("message:{run_id}"),
                "text": "Work",
                "attachments": [],
                "createdBy": "user",
                "creationSource": "web",
            },
            "modelSelection": model_selection(),
            "runtimePolicy": runtime_policy(),
        });
        serde_json::from_value(input).unwrap()
    }

    /// The `turn.terminal` of a run of the provider thread.
    pub(super) fn turn_terminal(&self, provider_thread_id: &str, run_ordinal: u64) -> Value {
        json!({
            "type": "turn.terminal",
            "driver": DRIVER,
            "providerThreadId": provider_thread_id,
            "providerTurnId": derive::provider_turn(DRIVER, "native-turn"),
            "runOrdinal": run_ordinal,
            "status": "completed",
            "failure": null,
            "threadDisposition": "reusable",
        })
    }

    /// A `provider_session.updated` of the live session.
    pub(super) fn session_updated(
        &self,
        runtime: &Arc<dyn ProviderAdapterV2SessionRuntime>,
        status: &str,
    ) -> Value {
        let changed = [("status", json!(status)), ("updatedAt", json!(self.now()))];
        json!({
            "type": "provider_session.updated",
            "driver": DRIVER,
            "providerSession": with(runtime.provider_session().clone(), changed),
        })
    }
}

/// `CodexProviderCapabilitiesV2`
pub(crate) fn codex_capabilities() -> Value {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": true,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": true,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkWhileSourceRunning": true,
            "canForkFromSubagentThread": true,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": true,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            "activeSteeringDuringCompaction": true,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": true,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": true,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": true,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": true,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": true,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": true,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": true,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": true,
            "canCloseSubagents": true,
            "canForkSubagentThread": true,
        },
        "context": {
            "acceptsSystemContext": true,
            "acceptsDeveloperContext": true,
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
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": { "enforcement": "native" },
    })
}

/// `ExclusiveCapabilities`
pub(super) fn exclusive_capabilities() -> Value {
    let mut capabilities = codex_capabilities();
    capabilities["sessions"]["supportsMultipleProviderThreadsPerSession"] = json!(false);
    capabilities
}
