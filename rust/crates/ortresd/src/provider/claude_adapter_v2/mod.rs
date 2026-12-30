#![allow(dead_code, clippy::result_large_err, clippy::type_complexity)]
//! Port of `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`: the adapter around
//! `ClaudeSessionRuntime` (what the CLI's messages mean) and the query runner (how to talk to the
//! CLI). It owns which process serves a turn, with which options, and when one is replaced.
//!
//! [`create::create_claude_adapter_v2`] is the Claude driver's hook, for when ortresd owns the
//! provider instances. Until then [`node_host`] makes the adapter alone.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::claude_catalog_scope::scope_claude_model_catalog;
use ortres_provider::claude_model_catalog::ClaudeModelCatalog;
use ortres_provider::claude_query_runner::{ClaudeLaunchArgFileError, ClaudeQueryTransport};
use ortres_provider::claude_query_runner_layer::{
    ClaudeAgentSdkQueryOpenInput, ClaudeAgentSdkQueryRunner, ClaudeAgentSdkSessionForkInput,
    ClaudeAgentSdkSubagentLookupInput, ClaudeSessionForkResult,
};
use ortres_provider::claude_query_runner_session::{
    ClaudeAgentSdkQueryRunnerError, ClaudeAgentSdkQuerySession,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::selection_transition::turn_scoped_selection_transition;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::provider::drivers::claude_driver::{
    ClaudeAdapterV2Options, ClaudeDriverSettings, ResolveClaudeSettings,
};
use crate::provider::drivers::claude_home::{ClaudeSettings, resolve_claude_home_path};
use crate::provider::drivers::claude_skill_dispatch::ClaudeSkillTarget;
use crate::provider::drivers::claude_skills::resolve_claude_config_dir_path::{
    ClaudeSkillsConfig, SkillHost, discover_claude_skills,
};
use crate::provider_installation_gate::ExecutionGate;

mod background;
mod callbacks;
pub mod create;
mod history;
pub mod local_history;
pub mod mcp;
mod mcp_apps;
mod mcp_sign_in;
pub mod node_host;
mod prompt;
mod query;
mod selection;
#[cfg(debug_assertions)]
pub use callbacks::subagent_start_output;
#[cfg(debug_assertions)]
pub use selection::options_selection;
mod session;
pub mod settings;

use selection::{SharedCatalog, to_json};
use session::ClaudeSession;
use settings::ClaudeSettingsReader;

/// `CLAUDE_PROVIDER`.
pub const DRIVER: &str = "claudeAgent";

/// `DateTime.now`, in milliseconds since 1970.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub type ReadIdleCompaction = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

type RunnerResult<T> = Result<T, ClaudeAgentSdkQueryRunnerError>;

/// `ClaudeAgentSdkQueryRunnerShape`, over any way to start the CLI.
pub trait ClaudeQueryRunner: Send + Sync {
    fn allocate_session_id(&self) -> String;

    fn open(
        self: Arc<Self>,
        input: ClaudeAgentSdkQueryOpenInput,
    ) -> BoxFuture<'static, RunnerResult<ClaudeAgentSdkQuerySession>>;

    fn fork_session(
        self: Arc<Self>,
        input: ClaudeAgentSdkSessionForkInput,
    ) -> BoxFuture<'static, RunnerResult<ClaudeSessionForkResult>>;

    /// The tool call that launched a subagent, from the CLI's own storage.
    fn subagent_launch_tool_use_id(
        self: Arc<Self>,
        input: ClaudeAgentSdkSubagentLookupInput,
    ) -> BoxFuture<'static, RunnerResult<Option<String>>>;

    /// The model a subagent's transcript says it ran on.
    fn subagent_model(
        self: Arc<Self>,
        input: ClaudeAgentSdkSubagentLookupInput,
    ) -> BoxFuture<'static, RunnerResult<Option<String>>>;
}

impl<T: ClaudeQueryTransport + 'static> ClaudeQueryRunner for ClaudeAgentSdkQueryRunner<T> {
    fn allocate_session_id(&self) -> String {
        ClaudeAgentSdkQueryRunner::allocate_session_id(self)
    }

    fn open(
        self: Arc<Self>,
        input: ClaudeAgentSdkQueryOpenInput,
    ) -> BoxFuture<'static, RunnerResult<ClaudeAgentSdkQuerySession>> {
        async move { ClaudeAgentSdkQueryRunner::open(&self, &input).await }.boxed()
    }

    fn fork_session(
        self: Arc<Self>,
        input: ClaudeAgentSdkSessionForkInput,
    ) -> BoxFuture<'static, RunnerResult<ClaudeSessionForkResult>> {
        async move { ClaudeAgentSdkQueryRunner::fork_session(&self, &input).await }.boxed()
    }

    fn subagent_launch_tool_use_id(
        self: Arc<Self>,
        input: ClaudeAgentSdkSubagentLookupInput,
    ) -> BoxFuture<'static, RunnerResult<Option<String>>> {
        async move { ClaudeAgentSdkQueryRunner::subagent_launch_tool_use_id(&self, &input).await }
            .boxed()
    }

    fn subagent_model(
        self: Arc<Self>,
        input: ClaudeAgentSdkSubagentLookupInput,
    ) -> BoxFuture<'static, RunnerResult<Option<String>>> {
        async move { ClaudeAgentSdkQueryRunner::subagent_model(&self, &input).await }.boxed()
    }
}

/// `ClaudeAdapterV2Options` of the adapter, with the services it reads.
#[derive(Clone)]
pub struct ClaudeAdapterV2Input {
    pub instance_id: String,
    /// `binaryPath` is the resolved program.
    pub settings: ClaudeDriverSettings,
    /// The CLI's environment (`makeClaudeEnvironment`).
    pub environment: Vec<(String, String)>,
    /// `HostProcess.Environment`.
    pub host_environment: Vec<(String, String)>,
    pub home_directory: String,
    pub platform: String,
    pub attachments_dir: String,
    /// The shared library of skills and MCP servers.
    pub library_directory: Option<String>,
    pub query_runner: Arc<dyn ClaudeQueryRunner>,
    pub continuation_requests: ProviderContinuationRequests,
    pub mcp_sessions: McpProviderSessions,
    pub installation_gate: Option<Arc<dyn ExecutionGate>>,
    pub resolve_settings: ResolveClaudeSettings,
    /// `claudeProgramReader`: the program the binary path leads to now.
    pub read_program: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    /// `resolveIdleCompaction` of the instance in the server's settings, or `None` when they
    /// cannot be read.
    pub idle_compaction: ReadIdleCompaction,
    pub hooks: ClaudeAdapterV2Options,
    pub clock: Clock,
}

/// What every session of the adapter shares.
struct AdapterState {
    input: ClaudeAdapterV2Input,
    settings: ClaudeSettingsReader,
    /// Reloaded at each turn and steer, so downloaded manifest updates apply without a release.
    catalog: SharedCatalog,
    /// `announcedMcpSignIns`: native session and server. Kept beyond a session, so a process
    /// reopened after an idle release does not ask again.
    announced_mcp_sign_ins: Mutex<HashSet<(String, String)>>,
}

async fn load_model_catalog(
    input: &ClaudeAdapterV2Input,
) -> Result<Arc<ClaudeModelCatalog>, String> {
    let catalog = (input.hooks.model_catalog)().await?;
    let custom_models = &input.settings.custom_models;
    Ok(Arc::new(scope_claude_model_catalog(
        &catalog,
        custom_models,
    )))
}

impl AdapterState {
    async fn reload_catalog(&self) -> Result<(), Box<ProviderAdapterV2Error>> {
        let catalog = load_model_catalog(&self.input).await.map_err(protocol)?;
        *lock(&self.catalog) = catalog;
        Ok(())
    }

    fn catalog(&self) -> Arc<ClaudeModelCatalog> {
        Arc::clone(&lock(&self.catalog))
    }

    /// The catalog with the model ids Claude Code's own settings leave it in one folder.
    async fn routed_catalog(
        &self,
        cwd: Option<&str>,
        launch_settings: Option<&Map<String, Value>>,
    ) -> Result<ClaudeModelCatalog, Box<ProviderAdapterV2Error>> {
        (self.input.hooks.route_model_catalog)(
            self.catalog().as_ref().clone(),
            cwd.map(str::to_owned),
            launch_settings.cloned().map(Value::Object),
        )
        .await
        .map_err(protocol)
    }

    /// `userInvocableSkills`.
    fn user_invocable_skills(&self, cwd: Option<&str>) -> HashMap<String, ClaudeSkillTarget> {
        let settings = &self.input.settings;
        discover_claude_skills(
            &ClaudeSkillsConfig {
                home_path: &settings.home_path,
                launch_args: Some(&settings.launch_args),
            },
            cwd,
            &self.settings.environment_map(),
            &SkillHost {
                home: self.input.home_directory.clone(),
                platform: self.input.platform.clone(),
            },
        )
        .into_iter()
        .filter(|skill| skill.enabled && skill.user_invocable != Some(false))
        .map(|skill| {
            let target = ClaudeSkillTarget {
                path: skill.path,
                user_invocation_only: skill.user_invocation_only,
            };
            (skill.name, target)
        })
        .collect()
    }
}

pub struct ClaudeAdapterV2 {
    state: Arc<AdapterState>,
}

impl ClaudeAdapterV2 {
    /// `makeClaudeAdapterV2`.
    pub async fn make(input: ClaudeAdapterV2Input) -> Result<Self, String> {
        let home = ClaudeSettings {
            binary_path: input.settings.binary_path.clone(),
            home_path: input.settings.home_path.clone(),
        };
        let config_directory = |environment: &[(String, String)]| {
            environment
                .iter()
                .find(|(name, _)| name == "CLAUDE_CONFIG_DIR")
                .map(|(_, value)| value.clone())
        };
        let settings = ClaudeSettingsReader {
            settings: input.settings.clone(),
            environment: input.environment.clone(),
            home_path: resolve_claude_home_path(&home, Some(&input.environment)),
            custom_home: !js_trim(&input.settings.home_path).is_empty()
                || config_directory(&input.environment)
                    != config_directory(&input.host_environment),
            home_directory: input.home_directory.clone(),
            resolve_settings: Arc::clone(&input.resolve_settings),
        };
        let catalog = Arc::new(Mutex::new(load_model_catalog(&input).await?));
        Ok(Self {
            state: Arc::new(AdapterState {
                input,
                settings,
                catalog,
                announced_mcp_sign_ins: Mutex::default(),
            }),
        })
    }
}

impl ProviderAdapterV2 for ClaudeAdapterV2 {
    fn instance_id(&self) -> &str {
        &self.state.input.instance_id
    }

    fn driver(&self) -> &str {
        DRIVER
    }

    fn get_capabilities(&self) -> BoxFuture<'static, Result<Value, ProviderAdapterV2Error>> {
        std::future::ready(Ok(claude_provider_capabilities_v2())).boxed()
    }

    fn plan_selection_transition(
        &self,
        _input: Value,
    ) -> BoxFuture<'static, Result<Value, ProviderAdapterV2Error>> {
        std::future::ready(Ok(to_json(&turn_scoped_selection_transition()))).boxed()
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let state = Arc::clone(&self.state);
        async move {
            // The adapter outlives the link to the server that owns the instance. Without the
            // server no session opens.
            state.reload_catalog().await.map_err(|error| *error)?;
            let session: Arc<dyn ProviderAdapterV2SessionRuntime> =
                Arc::new(ClaudeSession::open(state, input));
            Ok(session)
        }
        .boxed()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `ProviderAdapterProtocolError`.
fn protocol(detail: impl Into<String>) -> Box<ProviderAdapterV2Error> {
    Box::new(ProviderAdapterV2Error::Protocol {
        driver: DRIVER.to_owned(),
        detail: detail.into(),
        reason: None,
        payload: None,
        cause: None,
    })
}

/// An error as the `cause` of another: its tag and its message.
fn failure(tag: &str, message: &dyn std::fmt::Display) -> Value {
    json!({ "_tag": tag, "message": message.to_string() })
}

fn launch_arg_failure(error: &ClaudeLaunchArgFileError) -> Value {
    let tag = match error {
        ClaudeLaunchArgFileError::AppendSystemPromptFile { .. } => {
            "ClaudeAppendSystemPromptFileError"
        }
        ClaudeLaunchArgFileError::AppendSystemPromptMissingValue { .. } => {
            "ClaudeAppendSystemPromptMissingValueError"
        }
        ClaudeLaunchArgFileError::SettingsLaunchArg { .. } => "ClaudeSettingsLaunchArgError",
    };
    failure(tag, error)
}

/// `ClaudeProviderCapabilitiesV2`.
pub fn claude_provider_capabilities_v2() -> Value {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": false,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": false,
            "pendingRequestsSurviveRestart": false
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": false,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkWhileSourceRunning": true,
            "canForkFromSubagentThread": false,
            "exposesNativeThreadId": true
        },
        "turns": {
            "exposesNativeTurnId": false,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            "activeSteeringInterruptsTools": false,
            "supportsSteeringByInterruptRestart": false,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong"
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": false,
            "streamsPlanText": false,
            "emitsMessageCompleted": true
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": true,
            "supportsBackgroundWait": true
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": false,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": false
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": true,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": false
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": false,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": false,
            "canCloseSubagents": false,
            "canForkSubagentThread": false
        },
        "context": {
            "acceptsSystemContext": true,
            "acceptsDeveloperContext": true,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": true,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": false
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "weak",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong"
        },
        "runtimePolicy": {
            "enforcement": "native"
        }
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod adapter_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod background_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod create_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod failure_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod process_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod steer_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod subagent_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
pub(crate) mod test_harness;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tool_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod usage_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod wake_tests;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod workflow_tests;
