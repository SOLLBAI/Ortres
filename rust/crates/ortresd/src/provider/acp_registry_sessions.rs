#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/provider/AcpRegistrySessions.ts`.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::OrchestratorV2;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_message_intake::{ThreadLaunchFailure, ThreadLaunches};
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use ortres_provider::provider_acp_registry::server_driver::AcpRegistrySessionManagementService;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryOperationError;
use ortres_provider::provider_core::server_id_allocator::derive;
use rusqlite::OptionalExtension as _;
use serde_json::{Map, Value, json};

use super::built_in_drivers::BuiltInDriverMembers;
use super::provider_instance_registry::{ProviderInstance, ProviderInstanceRegistry};
use crate::project::agent_session_importer::AgentSessionImporter;
use crate::project::agent_session_importer::inputs::ImportProjects;
use crate::project::agent_session_importer::native_history::is_native_history_pending;

/// `importedThreadId`.
pub fn imported_thread_id(driver: &str, instance_id: &str, session_id: &str) -> String {
    derive::thread_from_provider_thread(driver, Some(instance_id), session_id)
}

/// `instance.acpSessionManagement` of a built-in driver's instance.
pub fn acp_session_management(
    instance: &ProviderInstance,
) -> Option<&AcpRegistrySessionManagementService> {
    let members = instance
        .driver_members
        .downcast_ref::<BuiltInDriverMembers>();
    members.and_then(|members| members.acp_session_management.as_ref())
}

/// `ThreadManagementService`.
pub trait SessionThreads: Send + Sync {
    /// `getThreadShell`.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>>;
}

impl SessionThreads for Arc<OrchestratorV2> {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        Box::pin(async move {
            let shell = OrchestratorV2::get_thread_shell(self, thread_id).await;
            shell.map_err(Into::into)
        })
    }
}

/// `AgentSessionImporter`.
pub trait SessionHistory: Send + Sync {
    /// `importNativeHistory`.
    fn import_native_history<'a>(
        &'a self,
        thread_id: &'a str,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>>;
}

impl SessionHistory for AgentSessionImporter {
    fn import_native_history<'a>(
        &'a self,
        thread_id: &'a str,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            let copied =
                AgentSessionImporter::import_native_history(self, thread_id, workspace_root).await;
            copied.map(|_| ()).map_err(Into::into)
        })
    }
}

/// `ServerRuntimeStartup`.
pub trait StartupCommands: Send + Sync {
    /// `enqueueCommand`: runs `command` once the server takes commands.
    fn enqueue_command<'a>(
        &'a self,
        command: BoxFuture<'a, Result<(), WriteCause>>,
    ) -> BoxFuture<'a, Result<(), WriteCause>>;
}

/// `ProviderRegistry.getProviders`, each provider as JSON.
pub type GetProviders = Arc<dyn Fn() -> BoxFuture<'static, Vec<Value>> + Send + Sync>;

/// Whether `instance.acpSessionManagement` is there; see [`acp_session_management`].
pub type HasSessionManagement = Arc<dyn Fn(&ProviderInstance) -> bool + Send + Sync>;

/// `AcpRegistryImportSessionInput`, decoded. `title` and `updated_at` are `None` when absent and
/// `Some(None)` when `null`.
#[derive(Debug, Clone)]
pub struct AcpRegistryImportSessionInput {
    pub instance_id: String,
    pub project_id: String,
    pub session_id: String,
    pub title: Option<Option<String>>,
    pub updated_at: Option<Option<String>>,
}

/// `AcpRegistryImportSessionResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpRegistryImportSessionResult {
    pub thread_id: String,
    pub imported: bool,
}

/// What `make` takes from its context. `AcpRegistrySessions` is its methods.
pub struct AcpRegistrySessions {
    pub projects: Arc<dyn ImportProjects>,
    pub provider_instances: Arc<dyn ProviderInstanceRegistry>,
    pub has_session_management: HasSessionManagement,
    pub get_providers: GetProviders,
    pub coordinator: AcpRegistryRuntimeCoordinator,
    pub thread_management: Arc<dyn SessionThreads>,
    pub thread_launch: Arc<dyn ThreadLaunches>,
    pub startup: Arc<dyn StartupCommands>,
    pub agent_session_importer: Arc<dyn SessionHistory>,
    pub sql: SqlClient,
}

fn operation_error(
    reason: &str,
    message: impl Into<String>,
    cause: Option<String>,
) -> AcpRegistryOperationError {
    AcpRegistryOperationError {
        reason: reason.to_owned(),
        message: message.into(),
        auth_methods: None,
        auth_action: None,
        cause: cause.map(Value::String),
    }
}

fn import_failed(message: &str, cause: &WriteCause) -> AcpRegistryOperationError {
    operation_error("session_import_failed", message, Some(cause.to_string()))
}

fn launch_cause(failure: ThreadLaunchFailure) -> WriteCause {
    match failure {
        ThreadLaunchFailure::Launch { cause, .. }
        | ThreadLaunchFailure::ProviderInstanceDisabled(cause) => cause,
    }
}

impl AcpRegistrySessions {
    /// `findOwner`.
    pub async fn find_owner(
        &self,
        driver: &str,
        instance_id: &str,
        session_id: &str,
    ) -> Result<Option<String>, AcpRegistryOperationError> {
        let owner = self.sql.read(|connection| {
            connection
                .query_row(
                    "
      SELECT provider.thread_id
      FROM orchestration_v2_projection_provider_threads AS provider
      JOIN orchestration_v2_projection_threads AS thread ON thread.thread_id = provider.thread_id
      WHERE provider.driver = ?
        AND provider.provider_instance_id = ?
        AND json_extract(provider.payload_json, '$.nativeThreadRef.nativeId') = ?
        AND thread.deleted_at IS NULL
      ORDER BY thread.updated_at DESC
      LIMIT 1
    ",
                    [driver, instance_id, session_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
        });
        owner.await.map_err(|cause| {
            operation_error(
                "session_import_failed",
                "Could not inspect ACP session ownership.",
                Some(cause.to_string()),
            )
        })
    }

    /// `project`, as JSON.
    pub async fn project(&self, project_id: &str) -> Result<Value, AcpRegistryOperationError> {
        let found = self.projects.get_by_id(project_id).await.map_err(|cause| {
            operation_error(
                "project_not_found",
                format!("Project {project_id} is unavailable."),
                Some(cause.to_string()),
            )
        })?;
        found.ok_or_else(|| {
            operation_error(
                "project_not_found",
                format!("Project {project_id} was not found."),
                None,
            )
        })
    }

    /// `sessionManager`: the instance, whose manager is [`acp_session_management`].
    pub fn session_manager(
        &self,
        instance_id: &str,
    ) -> Result<ProviderInstance, AcpRegistryOperationError> {
        let Some(instance) = self.provider_instances.get_instance(instance_id) else {
            return Err(operation_error(
                "instance_not_found",
                format!("Provider instance {instance_id} was not found."),
                None,
            ));
        };
        if !(self.has_session_management)(&instance) {
            return Err(operation_error(
                "session_list_unsupported",
                format!("Provider instance {instance_id} does not expose ACP session management."),
                None,
            ));
        }
        Ok(instance)
    }

    /// Binds a native ACP session to an Ortres thread and copies its history in. Importing a
    /// session whose thread still lacks its history repairs that thread instead.
    pub async fn import_session(
        self: &Arc<Self>,
        input: AcpRegistryImportSessionInput,
    ) -> Result<AcpRegistryImportSessionResult, AcpRegistryOperationError> {
        let sessions = Arc::clone(self);
        self.coordinator
            .with_session_mutation(move || async move { sessions.import_locked(input).await })
            .await
    }

    async fn thread_shell(
        &self,
        thread_id: &str,
        message: &str,
    ) -> Result<Option<Value>, AcpRegistryOperationError> {
        let shell = self.thread_management.get_thread_shell(thread_id).await;
        shell.map_err(|cause| import_failed(message, &cause))
    }

    async fn default_model(&self, instance_id: &str) -> String {
        let providers = (self.get_providers)().await;
        let models = providers
            .iter()
            .find(|candidate| candidate["instanceId"] == instance_id)
            .and_then(|provider| provider["models"].as_array());
        let model = models.and_then(|models| {
            let default = models.iter().find(|model| model["isDefault"] == true);
            default.or_else(|| models.first())?["slug"].as_str()
        });
        model.unwrap_or("default").to_owned()
    }

    async fn import_locked(
        &self,
        input: AcpRegistryImportSessionInput,
    ) -> Result<AcpRegistryImportSessionResult, AcpRegistryOperationError> {
        let project = self.project(&input.project_id).await?;
        let workspace_root = project["workspaceRoot"].as_str().unwrap_or_default();
        let instance = self.session_manager(&input.instance_id)?;
        let provider_snapshot = (instance.snapshot.get_snapshot)().await;
        let native_sessions = &provider_snapshot["nativeSessions"];
        if native_sessions["canLoad"] != true && native_sessions["canResume"] != true {
            return Err(operation_error(
                "session_resume_unsupported",
                "The ACP agent cannot load or resume native sessions.",
                None,
            ));
        }
        let thread_id =
            imported_thread_id(&instance.driver_kind, &input.instance_id, &input.session_id);
        let owner = self
            .find_owner(&instance.driver_kind, &input.instance_id, &input.session_id)
            .await?;
        if let Some(owner) = owner.filter(|owner| *owner != thread_id) {
            return Ok(AcpRegistryImportSessionResult {
                thread_id: owner,
                imported: false,
            });
        }
        let existing = self
            .thread_shell(
                &thread_id,
                "Could not inspect the imported ACP session mapping.",
            )
            .await?;
        if let Some(existing) = existing {
            let repairing = is_native_history_pending(
                existing["historyOrigin"].as_str(),
                !existing["latestRunId"].is_null(),
            );
            self.agent_session_importer
                .import_native_history(&thread_id, workspace_root)
                .await
                .map_err(|cause| {
                    import_failed("Could not import the ACP session history.", &cause)
                })?;
            return Ok(AcpRegistryImportSessionResult {
                thread_id,
                imported: repairing,
            });
        }

        let model = self.default_model(&input.instance_id).await;
        let mut metadata = Map::new();
        metadata.insert("itemIdentityVersion".to_owned(), json!(2));
        if let Some(title) = &input.title {
            metadata.insert("title".to_owned(), json!(title));
        }
        if let Some(updated_at) = &input.updated_at {
            metadata.insert("updatedAt".to_owned(), json!(updated_at));
        }
        let launch = json!({
            "commandId": uuid::Uuid::new_v4().to_string(),
            "threadId": thread_id,
            "projectId": input.project_id,
            "title": input.title.as_ref().and_then(Option::as_deref).unwrap_or("Imported ACP session"),
            "modelSelection": { "instanceId": input.instance_id, "model": model },
            "runtimeMode": "approval-required",
            "interactionMode": "default",
            "workspaceStrategy": { "type": "root" },
            "importedNativeThread": {
                "ref": {
                    "driver": instance.driver_kind,
                    "nativeId": input.session_id,
                    "strength": "strong",
                },
                "metadata": metadata,
            },
            "createdBy": "user",
            "creationSource": "web",
        });
        let launched = self
            .startup
            .enqueue_command(Box::pin(async {
                let launched = self.thread_launch.launch(&launch).await;
                launched.map(|_| ()).map_err(launch_cause)
            }))
            .await;
        if let Err(failure) = launched {
            let raced_import = self
                .thread_shell(
                    &thread_id,
                    "Could not inspect the imported ACP session after launch failed.",
                )
                .await?;
            if raced_import.is_some() {
                return Ok(AcpRegistryImportSessionResult {
                    thread_id,
                    imported: false,
                });
            }
            return Err(import_failed(
                "Could not create an Ortres thread for the ACP session.",
                &failure,
            ));
        }
        // The thread is usable without its history, so a failed read only logs.
        let copied = self
            .agent_session_importer
            .import_native_history(&thread_id, workspace_root)
            .await;
        if let Err(cause) = copied {
            tracing::warn!(
                instance_id = %input.instance_id,
                session_id = %input.session_id,
                %cause,
                "Could not import ACP session history"
            );
        }
        Ok(AcpRegistryImportSessionResult {
            thread_id,
            imported: true,
        })
    }
}

#[cfg(test)]
#[path = "acp_registry_sessions_tests.rs"]
mod tests;
