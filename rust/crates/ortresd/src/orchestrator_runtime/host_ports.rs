#![allow(dead_code)]

//! ortresd's own services as the orchestrator's `HostPorts` ask for them.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::provider_session_manager::{
    OpenedSession, ProviderSessionHostResources, ProviderSessionInstallationGate,
    ProviderSessionProjects,
};
use ortres_orchestration::provider_turn_start_service::{
    ProviderTurnStartLeases, ProviderTurnStartProjects,
};
use ortres_orchestration::run_execution_service::{
    RunExecutionAgentProfiles, RunExecutionCause, RunExecutionMcpAppModelContext,
    RunExecutionPreviewAgentActivity,
};
use ortres_orchestration::session_admission::HostMemory;
use ortres_orchestration::sql_client::SqlClient;
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use serde_json::Value;

use crate::agent_profiles::agent_profile_service::AgentProfileService;
use crate::agent_profiles::agent_profile_service::delete_profile::agent_profile_model_context;
use crate::mcp_apps::mcp_app_model_context;
use crate::preview_agent_activity::PreviewAgentActivity;
use crate::project::project_service::ProjectService;
use crate::provider_installation_gate::ProviderInstallationGate;
use crate::resource_monitor::host_resources::HostResources;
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

pub struct InstallationGate(pub Arc<ProviderInstallationGate>);

impl ProviderSessionInstallationGate for InstallationGate {
    fn execute(
        &self,
        instance_id: &str,
        effect: BoxFuture<'static, OpenedSession>,
    ) -> BoxFuture<'static, OpenedSession> {
        let (gate, instance_id) = (Arc::clone(&self.0), instance_id.to_owned());
        Box::pin(async move { gate.execute(&instance_id, effect).await })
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
