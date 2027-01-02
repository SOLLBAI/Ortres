#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/provider/AcpRegistrySessions.ts`.

use std::error::Error;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::OrchestratorV2;
use ortres_orchestration::provider_adapter_registry::ProviderAdapterRegistryV2Error;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_launch_service::ThreadLaunchFailure;
use ortres_protocol::message::error_defect;
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::AcpRegistryOperationError;
use ortres_provider::provider_core::server_id_allocator::derive;
use rusqlite::OptionalExtension as _;
use serde_json::{Map, Value, json};

use crate::mcp_apps::mcp_app_rpc::cause_defect;
use crate::nested_defect::{caused_by, defect, sql_defect};
use crate::project::agent_session_importer::NativeHistoryImporter;
use crate::project::agent_session_importer::inputs::ImportProjects;
use crate::project::agent_session_importer::native_history::{
    NativeHistoryError, is_native_history_pending,
};

/// `importedThreadId`.
pub fn imported_thread_id(driver: &str, instance_id: &str, session_id: &str) -> String {
    derive::thread_from_provider_thread(driver, Some(instance_id), session_id)
}

/// What an import reads of a provider instance.
#[derive(Debug, Clone)]
pub struct SessionInstance {
    pub driver_kind: String,
    /// Whether `instance.acpSessionManagement` is there.
    pub has_session_management: bool,
    /// `snapshot.getSnapshot`, as JSON.
    pub snapshot: Value,
}

/// `ProviderInstanceRegistry` and `ProviderRegistry`.
pub trait SessionInstances: Send + Sync {
    fn get_instance(&self, instance_id: &str) -> Option<SessionInstance>;

    /// `getProviders`, each provider as JSON.
    fn get_providers(&self) -> Vec<Value>;
}

/// `ThreadLaunchService`.
pub trait SessionLaunches: Send + Sync {
    fn launch<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>>;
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

impl SessionHistory for NativeHistoryImporter {
    fn import_native_history<'a>(
        &'a self,
        thread_id: &'a str,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            let copied =
                NativeHistoryImporter::import_native_history(self, thread_id, workspace_root).await;
            copied.map(|_| ()).map_err(Into::into)
        })
    }
}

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

/// What `make` takes from its context. `AcpRegistrySessions` is its methods. Node also waits for the
/// server's start before a launch; ortresd takes no import before it runs the threads.
pub struct AcpRegistrySessions {
    pub projects: Arc<dyn ImportProjects>,
    pub instances: Arc<dyn SessionInstances>,
    pub thread_management: Arc<dyn SessionThreads>,
    pub thread_launch: Arc<dyn SessionLaunches>,
    pub agent_session_importer: Arc<dyn SessionHistory>,
    pub sql: SqlClient,
}

fn operation_error(
    reason: &str,
    message: impl Into<String>,
    cause: Option<Value>,
) -> AcpRegistryOperationError {
    AcpRegistryOperationError {
        reason: reason.to_owned(),
        message: message.into(),
        auth_methods: None,
        auth_action: None,
        cause,
    }
}

/// `Schema.Defect` of what an import stopped at.
fn session_defect(error: &(dyn Error + 'static)) -> Value {
    if let Some(ThreadLaunchFailure::Launch(launch)) = error.downcast_ref::<ThreadLaunchFailure>() {
        let cause = cause_defect(&*launch.cause);
        return caused_by("ThreadLaunchError", &launch.to_string(), cause);
    }
    if let Some(ThreadLaunchFailure::Management(refused)) = error.downcast_ref() {
        return cause_defect(refused);
    }
    match error.downcast_ref::<NativeHistoryError>() {
        Some(NativeHistoryError::Threads(error)) => cause_defect(error),
        Some(NativeHistoryError::Write(error)) => {
            let (name, message) = ("EventSinkWriteError", error.message());
            match &error.cause {
                Some(cause) => caused_by(name, &message, defect(cause)),
                None => error_defect(name, &message),
            }
        }
        Some(NativeHistoryError::Registry(error)) => match &**error {
            ProviderAdapterRegistryV2Error::Metadata { cause, .. } => {
                caused_by(error.tag(), "", cause_defect(cause))
            }
            _ => error_defect(error.tag(), &error.to_string()),
        },
        Some(NativeHistoryError::Adapter(error)) => cause_defect(&**error),
        Some(NativeHistoryError::Timeout) => {
            error_defect("TimeoutError", &NativeHistoryError::Timeout.to_string())
        }
        None => cause_defect(error),
    }
}

fn import_failed(message: &str, cause: &WriteCause) -> AcpRegistryOperationError {
    let cause = session_defect(&**cause);
    operation_error("session_import_failed", message, Some(cause))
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
        AND (CASE WHEN json_valid(provider.payload_json)
          THEN json_extract(provider.payload_json, '$.nativeThreadRef.nativeId') END) = ?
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
                Some(sql_defect(&cause)),
            )
        })
    }

    /// `project`, as JSON.
    pub async fn project(&self, project_id: &str) -> Result<Value, AcpRegistryOperationError> {
        let found = self.projects.get_by_id(project_id).await.map_err(|cause| {
            operation_error(
                "project_not_found",
                format!("Project {project_id} is unavailable."),
                Some(session_defect(&*cause)),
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

    /// `sessionManager`: the instance, once it has one.
    pub fn session_manager(
        &self,
        instance_id: &str,
    ) -> Result<SessionInstance, AcpRegistryOperationError> {
        let Some(instance) = self.instances.get_instance(instance_id) else {
            return Err(operation_error(
                "instance_not_found",
                format!("Provider instance {instance_id} was not found."),
                None,
            ));
        };
        if !instance.has_session_management {
            return Err(operation_error(
                "session_list_unsupported",
                format!("Provider instance {instance_id} does not expose ACP session management."),
                None,
            ));
        }
        Ok(instance)
    }

    async fn thread_shell(
        &self,
        thread_id: &str,
        message: &str,
    ) -> Result<Option<Value>, AcpRegistryOperationError> {
        let shell = self.thread_management.get_thread_shell(thread_id).await;
        shell.map_err(|cause| import_failed(message, &cause))
    }

    fn default_model(&self, instance_id: &str) -> String {
        let providers = self.instances.get_providers();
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

    /// Binds a native ACP session to an Ortres thread and copies its history in. Importing a
    /// session whose thread still lacks its history repairs that thread instead. The caller holds
    /// the coordinator's session mutation permit, so that no deletion comes between.
    pub async fn import_session(
        &self,
        input: AcpRegistryImportSessionInput,
    ) -> Result<AcpRegistryImportSessionResult, AcpRegistryOperationError> {
        let project = self.project(&input.project_id).await?;
        let workspace_root = project["workspaceRoot"].as_str().unwrap_or_default();
        let instance = self.session_manager(&input.instance_id)?;
        let native_sessions = &instance.snapshot["nativeSessions"];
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

        let model = self.default_model(&input.instance_id);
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
        let launched = self.thread_launch.launch(&launch).await;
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
pub(crate) mod tests;
