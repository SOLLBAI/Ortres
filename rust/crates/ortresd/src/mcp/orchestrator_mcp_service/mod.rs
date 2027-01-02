#![allow(dead_code)]

//! `apps/server/src/mcp/OrchestratorMcpService.ts`: the thread tools of the MCP server, over the
//! threads that run in this process. Thread records are in their encoded form, and results are the
//! encoded success of the tool.

mod capabilities;
mod create_threads;
mod delegated_tasks;
mod inputs;
mod list_threads;
mod node_providers;
mod provider_target;
mod read_thread;
mod request_secret;
mod scheduled_tasks;
mod task_state;
#[cfg(test)]
pub(crate) mod tests;
mod thread_control;
mod timeline;
mod views;

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings;
use ortres_orchestration::thread_management_service::{
    ProjectThread, ThreadManagement, ThreadManagementError, ThreadManagementFailure,
    latest_active_run,
};
use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::project_settings::{LegacyProjectSettingsFields, resolve_project_settings};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::thread_pull_requests::ChangeRequestHosts;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::managed_settings::RuntimeMode;
use crate::mcp::mcp_invocation_context::{
    ClientModes, McpCapability, McpInvocationScope, McpThreadInvocationScope,
    OrchestratorMcpFailure, ProviderInteractionMode, client_mode_ceiling, require_thread_scope,
    thread_link_for,
};
use crate::mcp::thread_access::{is_live_caller_shell, thread_not_found};
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::orchestrator_runtime::run::{self, RunningThreads};
use crate::project::project_service::{Project, ProjectService};

pub use capabilities::CapabilitiesInput;
#[allow(unused_imports)]
pub use create_threads::{CreateThreadRequest, CreateThreadsInput};
#[allow(unused_imports)]
pub use delegated_tasks::{DelegateTaskInput, DelegationWorkspaces, TaskCancelInput};
pub use list_threads::ThreadListInput;
pub use node_providers::{NodeProviders, scan_workspace};
#[allow(unused_imports)]
pub use provider_target::{
    McpTarget, ResolveTarget, ResolvedTarget, require_advertised_model, validate_model_options,
    with_workspace_models,
};

/// `OrchestratorMcpTarget`, including providers that send it as JSON text.
pub(crate) fn target_argument(value: &Value) -> Option<McpTarget> {
    match value {
        Value::String(text) => inputs::target(&serde_json::from_str(text).ok()?),
        value => inputs::target(value),
    }
}
pub use read_thread::{AcknowledgeTaskRead, ThreadReadInput};
pub use request_secret::{RequestSecretInput, request_secret};
pub use scheduled_tasks::summary as scheduled_task_summary;
pub use thread_control::{ThreadInterruptInput, ThreadSendInput, ThreadWaitInput};

/// Why a call has no result.
#[derive(Debug)]
pub enum OrchestratorMcpError {
    /// A declared failure, which the agent reads.
    Failure(OrchestratorMcpFailure),
    /// What `Effect.orDie` or a throw ends with. For the log, not for the agent.
    Defect(String),
    /// Only Node can answer this call. Returned only before the first write.
    DeferredTool,
}

impl From<OrchestratorMcpFailure> for OrchestratorMcpError {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        Self::Failure(failure)
    }
}

pub type Result<T> = std::result::Result<T, OrchestratorMcpError>;

/// `ACTIVE_RUN_STATUSES`.
const ACTIVE_RUN_STATUSES: [&str; 4] = ["preparing", "starting", "running", "waiting"];

/// `failure`.
pub fn failure(code: &'static str, message: impl Into<String>) -> OrchestratorMcpError {
    OrchestratorMcpError::Failure(OrchestratorMcpFailure {
        code,
        message: message.into(),
    })
}

/// `threadManagementFailure`, of one of the service's own errors.
pub fn thread_management_error(error: &ThreadManagementError) -> OrchestratorMcpError {
    use ThreadManagementError as Error;

    let message = error.to_string();
    match error {
        Error::ThreadNotFound { .. } => failure("thread_not_found", message),
        Error::RunNotFound { .. } => failure("run_not_found", message),
        Error::ThreadArchived { .. } | Error::WorktreeRestore { .. } => {
            failure("thread_not_sendable", message)
        }
        Error::NoSteerableRun { .. } => failure(
            "thread_not_sendable",
            format!("{message} Send with mode: \"auto\" or \"queue\" to start a new turn there."),
        ),
        Error::RunOutputRejected { .. } | Error::ProviderInstanceDisabled { .. } => {
            failure("invalid_request", message)
        }
        Error::ThreadNotInterruptible { .. } => failure("thread_not_interruptible", message),
        Error::ProjectionLoad { .. }
        | Error::ProjectThreadsList { .. }
        | Error::DurableRunProjection { .. } => failure("orchestration_error", message),
    }
}

/// `threadManagementFailure`.
pub fn thread_management_failure(error: &ThreadManagementFailure) -> OrchestratorMcpError {
    match error {
        ThreadManagementFailure::Management(error) => thread_management_error(error),
        ThreadManagementFailure::Orchestrator(error) => orchestration_error(error),
        ThreadManagementFailure::Defect(error) => OrchestratorMcpError::Defect(error.to_string()),
    }
}

/// `failure("orchestration_error", errorMessage(error))`.
pub fn orchestration_error(error: &impl std::fmt::Display) -> OrchestratorMcpError {
    failure("orchestration_error", error.to_string())
}

/// What Node knows of the providers, named after `ProviderRegistry.ts`. Every provider is an
/// encoded `ServerProvider`.
pub trait OrchestratorMcpProviders: Send + Sync {
    /// `getProviders`.
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>>;

    /// `refreshInstance`: the providers after another look at the instance.
    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> BoxFuture<'a, Vec<Value>>;

    /// `refreshWorkspaceSnapshot`: the providers after a scan of `cwd`'s models. `None` when this
    /// server cannot scan.
    fn refresh_workspace_snapshot<'a>(
        &'a self,
        instance_id: &'a str,
        cwd: &'a str,
        scan_cwd: &'a str,
    ) -> BoxFuture<'a, Option<Vec<Value>>>;
}

/// The reads of `ProjectService` that the tools make.
pub trait OrchestratorMcpProjects: Send + Sync {
    /// `getById`. The error is the message of `ProjectOperationError`.
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Project>, String>>;

    /// `workspaceScanDirectory`.
    fn workspace_scan_directory<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, String>;
}

impl OrchestratorMcpProjects for ProjectService {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Project>, String>> {
        Box::pin(async move {
            let project = ProjectService::get_by_id(self, project_id, false).await;
            project.map_err(|error| error.to_string())
        })
    }

    fn workspace_scan_directory<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, String> {
        Box::pin(ProjectService::workspace_scan_directory(self, cwd))
    }
}

/// `OrchestratorMcpService`.
#[derive(Clone)]
pub struct OrchestratorMcpService {
    pub threads: Arc<ThreadManagement>,
    pub projects: Arc<dyn OrchestratorMcpProjects>,
    pub adapters: Arc<dyn ProviderAdapterRegistryV2>,
    pub providers: Arc<dyn OrchestratorMcpProviders>,
    pub settings: Arc<dyn RunExecutionServerSettings>,
    pub hosts: Arc<dyn ChangeRequestHosts + Send + Sync>,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Shells requested by list lookups; a page must not read every thread.
    pub(crate) shell_reads: Arc<std::sync::atomic::AtomicUsize>,
}

/// What `loadCaller` answers. A client from outside has no `parent`.
#[derive(Debug)]
pub struct LoadedCaller {
    pub parent: Option<ThreadRecords>,
    pub limits: ClientModes,
}

/// What `loadScopedThread` answers. `target` is the thread record.
#[derive(Debug)]
pub struct ScopedThread {
    pub parent: Option<ThreadRecords>,
    pub limits: ClientModes,
    pub target: Value,
}

/// What `loadReadableThread` answers.
#[derive(Debug)]
pub struct ReadableThread {
    pub parent: Option<ThreadRecords>,
    pub target: ThreadRecords,
    pub shell: Value,
    pub run_count: i64,
}

pub(super) fn field<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

pub(super) fn text_of<'a>(record: &'a Value, key: &str) -> &'a str {
    field(record, key).unwrap_or_default()
}

/// A key that is absent or `null`.
pub(super) fn unset(record: &Value, key: &str) -> bool {
    record.get(key).is_none_or(Value::is_null)
}

pub(super) fn owned(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|&value| value.to_owned()).collect())
}

pub(super) fn runtime_mode_of(literal: &str) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|mode| mode.as_str() == literal)
}

/// The modes of an encoded thread.
pub(super) fn modes_of(thread: &Value) -> Option<ClientModes> {
    let interaction_mode = match field(thread, "interactionMode")? {
        "default" => ProviderInteractionMode::Default,
        "plan" => ProviderInteractionMode::Plan,
        _ => return None,
    };
    Some(ClientModes {
        runtime_mode: runtime_mode_of(field(thread, "runtimeMode")?)?,
        interaction_mode,
    })
}

/// `stableCommandId`.
pub fn stable_command_id(
    scope: &McpInvocationScope,
    request_key: &str,
    operation: &str,
    index: Option<usize>,
) -> String {
    let mut id = format!(
        "command:mcp:{}:{}:{}",
        encode_uri_component(&scope.request_namespace),
        encode_uri_component(operation),
        encode_uri_component(request_key),
    );
    if let Some(index) = index {
        id.push_str(&format!(":{index}"));
    }
    id
}

/// `requestKey`.
pub fn request_key(client_request_id: Option<&str>) -> String {
    client_request_id.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned)
}

/// `threadLinkFor`.
pub fn link_for(scope: &McpInvocationScope, thread_id: &str, title: &str) -> Result<String> {
    let link = thread_link_for(
        &scope.environment_id,
        scope.client.as_ref(),
        thread_id,
        Some(title),
    );
    link.map_err(OrchestratorMcpError::Defect)
}

impl OrchestratorMcpService {
    /// The service over the threads that run in this process.
    pub fn of(running: &RunningThreads, node: Arc<crate::node_calls::NodeCalls>) -> Self {
        Self {
            threads: running.runtime.threads.management(),
            projects: Arc::clone(&running.projects) as _,
            adapters: Arc::clone(&running.provider_adapters),
            providers: Arc::new(NodeProviders::new(
                run::INSTANCES.clone(),
                Arc::clone(&node),
            )),
            settings: Arc::new(NodeServerSettings(node)),
            hosts: Arc::clone(&running.runtime.stores.change_request_hosts),
            now_ms: Arc::new(crate::owned_tables::now_millis),
            shell_reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    pub(super) async fn server_settings(&self) -> Result<ServerSettings> {
        let settings = self.settings.get_settings().await;
        settings.map_err(|_| failure("orchestration_error", "Unable to read server settings."))
    }

    /// `requireProject`.
    pub async fn require_project(&self, project_id: &str) -> Result<Project> {
        match self.projects.get_by_id(project_id).await {
            Err(message) => Err(failure(
                "orchestration_error",
                format!("Unable to read project {project_id}: {message}"),
            )),
            Ok(None) => Err(failure(
                "invalid_request",
                format!("Project {project_id} was not found."),
            )),
            Ok(Some(project)) => Ok(project),
        }
    }

    /// `projectDefaultModelSelection`: an encoded `ModelSelection`.
    pub async fn project_default_model_selection(&self, project: &Project) -> Result<Value> {
        let settings = self.server_settings().await?;
        let legacy = LegacyProjectSettingsFields {
            default_model_selection: project
                .default_model_selection
                .clone()
                .and_then(|selection| serde_json::from_value(selection).ok()),
            default_thread_env_mode: None,
        };
        let resolved = resolve_project_settings(&settings, Some(&project.id), Some(&legacy), None);
        match resolved.settings.get("defaultModelSelection") {
            Some(selection) if !selection.is_null() => Ok(selection.clone()),
            _ => Err(failure(
                "invalid_request",
                format!(
                    "Project {} has no default model, so this caller cannot pick one for it.",
                    project.id
                ),
            )),
        }
    }

    /// `requireCapability`.
    pub fn require_capability(scope: &McpInvocationScope) -> Result<()> {
        if scope.capabilities.contains(&McpCapability::Orchestration) {
            return Ok(());
        }
        Err(failure(
            "capability_denied",
            "This MCP credential does not grant orchestration capabilities.",
        ))
    }

    /// `loadThreadRecords`.
    pub async fn load_thread_records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Result<ThreadRecords> {
        let records = self.threads.get_thread_records(thread_id, fields, filter);
        records.await.map_err(|error| {
            failure(
                "orchestration_error",
                format!("Unable to read thread {thread_id}: {error}"),
            )
        })
    }

    /// `loadCallerRecords`: only the active runs.
    pub async fn load_caller_records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
    ) -> Result<ThreadRecords> {
        let filter = ProjectionRecordFilter {
            run_statuses: owned(&ACTIVE_RUN_STATUSES),
            ..ProjectionRecordFilter::default()
        };
        self.load_thread_records(thread_id, fields, filter).await
    }

    /// `loadTasks`: the named subagents.
    pub async fn load_tasks(&self, thread_id: &str, task_ids: &[String]) -> Result<Vec<Value>> {
        let filter = ProjectionRecordFilter {
            subagent_ids: Some(task_ids.to_vec()),
            ..ProjectionRecordFilter::default()
        };
        let fields = [ProjectionRecordField::Subagents];
        let records = self.load_thread_records(thread_id, &fields, filter).await?;
        Ok(records.subagents)
    }

    /// `loadCaller`.
    pub async fn load_caller(
        &self,
        scope: &McpInvocationScope,
        fields: &[ProjectionRecordField],
    ) -> Result<LoadedCaller> {
        Self::require_capability(scope)?;
        let Some(thread) = &scope.thread else {
            return Ok(LoadedCaller {
                parent: None,
                limits: client_mode_ceiling(scope.client.as_ref()),
            });
        };
        let parent = self.load_caller_records(&thread.thread_id, fields).await?;
        let limits = modes_of(&parent.thread).ok_or_else(|| {
            let id = &thread.thread_id;
            OrchestratorMcpError::Defect(format!("Thread {id} has modes this server cannot read."))
        })?;
        Ok(LoadedCaller {
            parent: Some(parent),
            limits,
        })
    }

    /// `loadThreadCaller`.
    pub async fn load_thread_caller<'a>(
        &self,
        scope: &'a McpInvocationScope,
        operation: &str,
    ) -> Result<(McpThreadInvocationScope<'a>, ThreadRecords)> {
        Self::require_capability(scope)?;
        let thread_scope = require_thread_scope(scope, operation)?;
        let fields = [ProjectionRecordField::Runs];
        let parent = self.load_caller_records(&thread_scope.thread.thread_id, &fields);
        Ok((thread_scope, parent.await?))
    }

    /// `resolveProjectTarget`.
    pub fn resolve_project_target(
        parent: Option<&ThreadRecords>,
        project_id: Option<&str>,
        missing_message: Option<&str>,
    ) -> Result<String> {
        project_id
            .or_else(|| field(&parent?.thread, "projectId"))
            .map(str::to_owned)
            .ok_or_else(|| {
                failure(
                    "target_required",
                    missing_message.unwrap_or(
                        "Pass projectId: this MCP client is not running inside an Ortres thread.",
                    ),
                )
            })
    }

    /// The shell of a thread that is there.
    async fn live_shell(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
        missing: impl FnOnce() -> String,
    ) -> Result<Value> {
        let shell = self.threads.get_thread_shell(thread_id).await;
        match shell.map_err(|error| orchestration_error(&error))? {
            Some(shell) if unset(&shell, "deletedAt") => Ok(shell),
            _ => Err(
                thread_not_found(self.threads.as_ref(), scope, thread_id, &missing())
                    .await
                    .into(),
            ),
        }
    }

    /// `getProjectThreadRecords`, failing as `threadManagementFailure`.
    pub(super) async fn project_records(
        &self,
        project_id: &str,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Result<ThreadRecords> {
        let input = ProjectThread {
            project_id,
            thread_id,
        };
        let records = self
            .threads
            .get_project_thread_records(input, fields, filter);
        records
            .await
            .map_err(|error| thread_management_error(&error))
    }

    /// `loadTargetThread`: the records hold only the thread row.
    pub async fn load_target_thread(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
    ) -> Result<ThreadRecords> {
        let missing = || format!("Thread {thread_id} was not found.");
        let shell = self.live_shell(scope, thread_id, missing).await?;
        let filter = ProjectionRecordFilter::default();
        self.project_records(text_of(&shell, "projectId"), thread_id, &[], filter)
            .await
    }

    /// `loadScopedThread`.
    pub async fn load_scoped_thread(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
        caller_fields: &[ProjectionRecordField],
    ) -> Result<ScopedThread> {
        let LoadedCaller { parent, limits } = self.load_caller(scope, caller_fields).await?;
        let own = parent
            .as_ref()
            .filter(|parent| field(&parent.thread, "id") == Some(thread_id));
        let target = match own {
            Some(parent) => parent.thread.clone(),
            None => self.load_target_thread(scope, thread_id).await?.thread,
        };
        Ok(ScopedThread {
            parent,
            limits,
            target,
        })
    }

    /// `assertLiveCallerForOtherThread`.
    pub async fn assert_live_caller_for_other_thread(
        &self,
        scope: &McpInvocationScope,
        parent: Option<&ThreadRecords>,
        target_thread_id: &str,
    ) -> Result<()> {
        match parent {
            Some(parent) if field(&parent.thread, "id") != Some(target_thread_id) => {
                self.assert_live_caller(scope, parent).await
            }
            _ => Ok(()),
        }
    }

    /// `assertLiveCallerForOtherProject`.
    pub async fn assert_live_caller_for_other_project(
        &self,
        scope: &McpInvocationScope,
        parent: Option<&ThreadRecords>,
        project_id: &str,
    ) -> Result<()> {
        match parent {
            Some(parent) if field(&parent.thread, "projectId") != Some(project_id) => {
                self.assert_live_caller(scope, parent).await
            }
            _ => Ok(()),
        }
    }

    /// `assertLiveCaller`.
    pub async fn assert_live_caller(
        &self,
        scope: &McpInvocationScope,
        parent: &ThreadRecords,
    ) -> Result<()> {
        let not_active = || {
            failure(
                "parent_not_active",
                "The calling provider no longer owns an active thread run.",
            )
        };
        let instance = scope
            .thread
            .as_ref()
            .map(|thread| thread.provider_instance_id.as_str());
        let archived = !unset(&parent.thread, "archivedAt");
        let active_run = latest_active_run(&parent.runs);
        if !archived && active_run.is_none() {
            // Decide from this one fresh snapshot: a run may have started since `parent` was read.
            let shell = self
                .threads
                .get_thread_shell(text_of(&parent.thread, "id"))
                .await;
            let shell = shell.map_err(|error| orchestration_error(&error))?;
            return if is_live_caller_shell(shell.as_ref(), instance) {
                Ok(())
            } else {
                Err(not_active())
            };
        }
        match active_run {
            Some(run) if !archived && field(run, "providerInstanceId") == instance => Ok(()),
            _ => Err(not_active()),
        }
    }

    /// `backgroundSubagentRun`: the settled run that a background subagent still calls for.
    pub async fn background_subagent_run(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
    ) -> Result<Option<Value>> {
        let shell = self.threads.get_thread_shell(thread_id).await;
        let Some(shell) = shell.map_err(|error| orchestration_error(&error))? else {
            return Ok(None);
        };
        let instance = scope
            .thread
            .as_ref()
            .map(|thread| thread.provider_instance_id.as_str());
        let latest = field(&shell, "latestRunId");
        let Some(latest) = latest.filter(|_| {
            shell.get("activeRunId").is_some_and(Value::is_null)
                && is_live_caller_shell(Some(&shell), instance)
        }) else {
            return Ok(None);
        };
        let filter = ProjectionRecordFilter {
            run_ids: owned(&[latest]),
            ..ProjectionRecordFilter::default()
        };
        let fields = [ProjectionRecordField::Runs];
        let records = self.load_thread_records(thread_id, &fields, filter).await?;
        Ok(records.runs.into_iter().next())
    }

    /// `loadReadableThread`.
    pub async fn load_readable_thread(
        &self,
        scope: &McpInvocationScope,
        thread_id: &str,
        run_limit: u32,
    ) -> Result<ReadableThread> {
        use ProjectionRecordField as Field;

        let LoadedCaller { parent, .. } = self.load_caller(scope, &[]).await?;
        let missing = || format!("Thread {thread_id} is no longer available.");
        let shell = self.live_shell(scope, thread_id, missing).await?;
        let project_id = text_of(&shell, "projectId").to_owned();
        // Acknowledging a caller's child-task result matches it against every run and transfer.
        let lineage = &shell["lineage"];
        let is_child = parent.as_ref().is_some_and(|parent| {
            field(lineage, "parentThreadId") == field(&parent.thread, "id")
                && field(lineage, "relationshipToParent") == Some("subagent")
        });
        if is_child {
            let fields = [
                Field::Runs,
                Field::ProviderTurns,
                Field::RuntimeRequests,
                Field::ContextTransfers,
            ];
            let filter = ProjectionRecordFilter::default();
            let target = self
                .project_records(&project_id, thread_id, &fields, filter)
                .await?;
            let run_count = i64::try_from(target.runs.len()).unwrap_or(i64::MAX);
            return Ok(ReadableThread {
                parent,
                target,
                shell,
                run_count,
            });
        }
        // Long threads hold thousands of runs; the read shows only the recent and active ones.
        let filter = ProjectionRecordFilter {
            latest_run_limit: Some(run_limit),
            run_statuses: owned(&ACTIVE_RUN_STATUSES),
            runtime_request_statuses: owned(&["pending"]),
            ..ProjectionRecordFilter::default()
        };
        let fields = [Field::Runs, Field::RuntimeRequests];
        let records = self.project_records(&project_id, thread_id, &fields, filter);
        let run_count = async {
            let count = self.threads.get_run_count(thread_id).await;
            count.map_err(|error| orchestration_error(&error))
        };
        let (mut target, run_count) = futures::future::try_join(records, run_count).await?;
        let attempts = target
            .runs
            .iter()
            .filter_map(|run| field(run, "activeAttemptId"))
            .map(str::to_owned)
            .collect();
        let filter = ProjectionRecordFilter {
            provider_turn_attempt_ids: Some(attempts),
            ..ProjectionRecordFilter::default()
        };
        let fields = [Field::ProviderTurns];
        let turns = self.project_records(&project_id, thread_id, &fields, filter);
        target.provider_turns = turns.await?.provider_turns;
        target.context_transfers = Vec::new();
        Ok(ReadableThread {
            parent,
            target,
            shell,
            run_count,
        })
    }
}
