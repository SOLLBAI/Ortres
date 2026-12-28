#![allow(dead_code)]

//! ortresd's own services as the orchestrator's `HostPorts` ask for them.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::provider_session_manager::{
    OpenedSession, ProviderSessionHostResources, ProviderSessionInstallationGate,
    ProviderSessionProjects,
};
use ortres_orchestration::provider_turn_start_service::{
    ProviderTurnStartLeases, ProviderTurnStartProjects, ProviderTurnStartSetupScripts,
    ProviderTurnStartWorktrees, RecreatedWorktree, SetupScriptCompletion, SetupScriptInput,
    StartedSetupScript,
};
use ortres_orchestration::run_execution_service::{
    RunExecutionAgentProfiles, RunExecutionCause, RunExecutionMcpAppModelContext,
    RunExecutionPreviewAgentActivity,
};
use ortres_orchestration::run_finalization_service::RunFinalizationVcsStatus;
use ortres_orchestration::session_admission::HostMemory;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_management_service::ThreadWorktreeRestore as RestoreBeforeSend;
use ortres_protocol::message::error_defect;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use serde_json::{Value, json};

use crate::agent_profiles::agent_profile_service::AgentProfileService;
use crate::agent_profiles::agent_profile_service::delete_profile::agent_profile_model_context;
use crate::mcp_apps::mcp_app_model_context;
use crate::preview_agent_activity::PreviewAgentActivity;
use crate::project::project_service::ProjectService;
use crate::project::project_setup_script_runner::{
    ObserveCompletion, ProjectSetupScriptProject, ProjectSetupScriptRunner,
    ProjectSetupScriptRunnerInput, ProjectSetupScriptRunnerResult, ProjectSetupScriptTrigger,
};
use crate::provider_installation_gate::ExecutionGate;
use crate::resource_monitor::host_resources::HostResources;
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner;
use crate::workspace::restore_missing_worktree::{
    self, RestoreMissingWorktree, ThreadWorktreeRestore, WorktreeRestoreError, WorktreeThread,
};
use crate::workspace::workspace_lease;
use crate::workspace_paths::path_resolve;

pub struct TurnStartLeases;

impl ProviderTurnStartLeases for TurnStartLeases {
    fn with_turn_start_reservation<'a>(
        &'a self,
        cwd: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            workspace_lease::with_turn_start_reservation(&path_resolve(&[cwd]), startup).await;
        })
    }

    fn with_workspace_lease<'a>(
        &'a self,
        worktree_path: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            workspace_lease::with_workspace_lease(&path_resolve(&[worktree_path]), startup).await;
        })
    }
}

pub struct Projects(pub Arc<ProjectService>);

impl ProviderSessionProjects for Projects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        Box::pin(async move {
            let project = (self.0.get_by_id(project_id, false).await)
                .map_err(|error| Arc::new(error) as BoxError)?;
            (project.map(serde_json::to_value).transpose())
                .map_err(|error| Arc::new(error) as BoxError)
        })
    }
}

impl ProviderTurnStartProjects for Projects {
    fn get_workspace_root<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, RunExecutionCause>> {
        Box::pin(async move {
            match self.0.get_by_id(project_id, true).await {
                Ok(project) => Ok(project.map(|project| project.workspace_root)),
                Err(error) => Err(RunExecutionCause(error.to_defect())),
            }
        })
    }
}

pub struct InstallationGate(pub Arc<dyn ExecutionGate>);

impl ProviderSessionInstallationGate for InstallationGate {
    fn execute(
        &self,
        instance_id: &str,
        effect: BoxFuture<'static, OpenedSession>,
    ) -> BoxFuture<'static, OpenedSession> {
        let (gate, instance_id) = (Arc::clone(&self.0), instance_id.to_owned());
        Box::pin(async move {
            let _pass = gate.enter(&instance_id).await.map_err(|detail| {
                ProviderAdapterV2Error::Protocol {
                    driver: instance_id.clone(),
                    // The error ends its text with a full stop of its own.
                    detail: detail.trim_end_matches('.').to_owned(),
                    reason: None,
                    payload: None,
                    cause: None,
                }
            })?;
            effect.await
        })
    }
}

pub struct AgentProfiles(pub Arc<AgentProfileService>);

impl RunExecutionAgentProfiles for AgentProfiles {
    fn agent_profile_model_context<'a>(
        &'a self,
        profile_id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        let context = agent_profile_model_context(&self.0, profile_id);
        let entry = context.map(|context| ProviderAdapterV2AppContextEntry {
            key: context.key.to_owned(),
            text: context.text,
            trusted: Some(context.trusted),
        });
        Box::pin(std::future::ready(entry.into_iter().collect()))
    }
}

/// The notes apps left on a thread, in the orchestrator's own database.
pub struct AppModelContext(pub SqlClient);

impl RunExecutionMcpAppModelContext for AppModelContext {
    fn for_provider<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        Box::pin(self.0.read(move |connection| {
            let context = mcp_app_model_context::layer(connection);
            (mcp_app_model_context::for_provider(&context, thread_id).into_iter())
                .map(|entry| ProviderAdapterV2AppContextEntry {
                    key: entry.key,
                    text: entry.text,
                    trusted: None,
                })
                .collect()
        }))
    }
}

pub struct AgentTurns(pub PreviewAgentActivity);

impl RunExecutionPreviewAgentActivity for AgentTurns {
    fn begin(&self, thread_id: &str) -> Box<dyn FnOnce() + Send> {
        Box::new(self.0.begin(thread_id))
    }
}

pub struct Memory(pub Arc<HostResources>);

impl ProviderSessionHostResources for Memory {
    fn read(&self) -> BoxFuture<'_, Result<HostMemory, BoxError>> {
        Box::pin(async move {
            let now = self.0.read().await;
            let bytes = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
            Ok(HostMemory {
                available_memory_bytes: bytes(now.available_memory_bytes),
                total_memory_bytes: bytes(now.total_memory_bytes),
            })
        })
    }
}

pub struct Worktrees {
    pub missing: Arc<RestoreMissingWorktree>,
    /// Built over `missing`; it keeps what a send recreated for the turn start after it.
    pub before_send: Arc<ThreadWorktreeRestore>,
}

fn worktree_thread(thread: &Value) -> WorktreeThread {
    let text = |key: &str| thread[key].as_str().map(str::to_owned);
    WorktreeThread {
        id: text("id").unwrap_or_default(),
        project_id: text("projectId").unwrap_or_default(),
        worktree_path: text("worktreePath"),
        branch: text("branch"),
        link_origin: thread.get("linkOrigin").filter(|it| !it.is_null()).cloned(),
    }
}

fn recreated(worktree: restore_missing_worktree::RecreatedWorktree) -> RecreatedWorktree {
    RecreatedWorktree {
        project: json!(worktree.project),
        worktree_path: worktree.worktree_path,
    }
}

fn restore_failed(error: &WorktreeRestoreError) -> RunExecutionCause {
    RunExecutionCause(error_defect(error.tag(), &error.message()))
}

impl ProviderTurnStartWorktrees for Worktrees {
    fn restore_missing_worktree<'a>(
        &'a self,
        thread: &'a Value,
    ) -> BoxFuture<'a, Result<Option<RecreatedWorktree>, RunExecutionCause>> {
        Box::pin(async move {
            let restored = self.missing.restore(&worktree_thread(thread)).await;
            (restored.map(|worktree| worktree.map(recreated)))
                .map_err(|error| restore_failed(&error))
        })
    }

    fn take_recreated(&self, thread_id: &str) -> Option<RecreatedWorktree> {
        self.before_send.take_recreated(thread_id).map(recreated)
    }
}

impl RestoreBeforeSend for Worktrees {
    fn restore<'a>(&'a self, thread: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            let restored = self.before_send.restore(&worktree_thread(thread)).await;
            restored.map_err(WriteCause::from)
        })
    }
}

pub struct SetupScripts(pub Arc<ProjectSetupScriptRunner>);

impl ProviderTurnStartSetupScripts for SetupScripts {
    fn run_for_thread(
        &self,
        input: SetupScriptInput,
    ) -> BoxFuture<'_, Result<Option<StartedSetupScript>, RunExecutionCause>> {
        Box::pin(async move {
            // The runner's own reading of the project when this one has scripts it cannot read.
            let scripts = serde_json::from_value(input.project["scripts"].clone()).ok();
            let project = scripts.map(|scripts| ProjectSetupScriptProject {
                id: input.project_id.clone(),
                workspace_root: input.project_cwd.clone(),
                scripts,
            });
            let started = self.0.run_for_thread(ProjectSetupScriptRunnerInput {
                thread_id: input.thread_id,
                project_id: Some(input.project_id),
                project_cwd: Some(input.project_cwd),
                worktree_path: input.worktree_path,
                trigger: ProjectSetupScriptTrigger::Setup,
                project,
                observe_completion: Some(ObserveCompletion::default()),
            });
            let started = match started.await {
                Ok(ProjectSetupScriptRunnerResult::Started(started)) => started,
                Ok(_) => return Ok(None),
                Err(error) => {
                    return Err(RunExecutionCause(error_defect(
                        error.tag(),
                        &error.message(),
                    )));
                }
            };
            let r#async = started.r#async;
            Ok(started.completion.map(|completion| StartedSetupScript {
                r#async,
                completion: Box::pin(async move {
                    SetupScriptCompletion {
                        exit_code: completion.await.exit_code,
                    }
                }),
            }))
        })
    }
}

pub struct VcsStatus(pub Arc<VcsState>);

/// What ortresd cannot read like Node it leaves to Node, whose next poll refreshes the status.
fn status_unread() -> BoxError {
    Arc::new(std::io::Error::other(
        "ortresd could not read the status of the checkout",
    ))
}

impl RunFinalizationVcsStatus for VcsStatus {
    fn refresh_local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<Value, BoxError>> {
        Box::pin(async move {
            let status = owner::refresh_local_status(&self.0, cwd.to_owned()).await;
            status.map_err(|_| status_unread())
        })
    }

    fn refresh_pull_request_status<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        Box::pin(async move {
            let status = owner::refresh_pull_request_status(&self.0, cwd.to_owned()).await;
            status.map(drop).map_err(|_| status_unread())
        })
    }
}
