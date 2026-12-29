//! A `ProjectServiceError` as `Schema.Defect` sends it, and as its own schema encodes it.

use ortres_protocol::message::error_defect;
use ortres_store::control_reads::{ControlReadError, ReadCause};
use ortres_store::project_store::{ProjectStoreCause, ProjectStoreV2Error};
use serde_json::{Value, json};

use super::{ProjectOperation, ProjectOperationCause, ProjectServiceError};
use crate::nested_defect::{caused_by, defect, sql_defect};
use crate::workspace_paths::WorkspacePathsError;

impl ProjectServiceError {
    pub fn to_defect(&self) -> Value {
        match self {
            Self::Operation(error) => {
                caused_by(self.tag(), &self.message(), error.cause.to_defect())
            }
            Self::Node(refusal) => (*refusal.defect).clone(),
            _ => error_defect(self.tag(), &self.message()),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut fields = match self {
            Self::NotFound(error) => json!({ "projectId": error.project_id }),
            Self::NotEmpty(error) => json!({ "projectId": error.project_id }),
            Self::Conflict(error) => json!({
                "projectId": error.project_id,
                "workspaceRoot": error.workspace_root,
                "conflictingProjectId": error.conflicting_project_id,
            }),
            Self::Invalid(error) => json!({
                "projectId": error.project_id,
                "detail": error.detail,
            }),
            Self::Operation(error) => {
                let mut fields = json!({
                    "operation": error.operation.as_str(),
                    "cause": error.cause.to_defect(),
                });
                if let Some(project_id) = &error.project_id {
                    fields["projectId"] = json!(project_id);
                }
                if let Some(workspace_root) = &error.workspace_root {
                    fields["workspaceRoot"] = json!(workspace_root);
                }
                fields
            }
            Self::Node(refusal) => json!({
                "operation": ProjectOperation::DispatchProjectCommand.as_str(),
                "cause": *refusal.defect,
            }),
        };
        fields["_tag"] = json!(self.tag());
        fields
    }
}

impl ProjectOperationCause {
    fn to_defect(&self) -> Value {
        match self {
            Self::Store(error) => store_defect(error),
            Self::EventSink(error) => optionally(
                "EventSinkWriteError",
                &error.message(),
                error.cause.as_ref(),
            ),
            Self::WorkspacePaths(error) => workspace_paths_defect(error),
            Self::LegacyImport(error) => optionally(
                "LegacyV1ThreadImportError",
                &error.message(),
                error.cause.as_ref(),
            ),
            Self::Projection(error) => projection_defect(error),
            Self::Settings(error) => defect(error),
            Self::Project(error) => error.to_defect(),
            Self::Message(text) => Value::from(text.as_str()),
        }
    }
}

fn optionally(name: &str, message: &str, cause: Option<&Value>) -> Value {
    match cause {
        Some(cause) => caused_by(name, message, defect(cause)),
        None => error_defect(name, message),
    }
}

pub fn store_defect(error: &ProjectStoreV2Error) -> Value {
    let cause = match &error.cause {
        ProjectStoreCause::Sql(cause) => sql_defect(cause),
        ProjectStoreCause::Json(cause) => error_defect("SchemaError", &cause.to_string()),
        ProjectStoreCause::StoredColumn(column) => {
            error_defect("SchemaError", &format!("Invalid data\n  at [\"{column}\"]"))
        }
    };
    caused_by("ProjectStoreV2Error", &error.to_string(), cause)
}

pub(crate) fn workspace_paths_defect(error: &WorkspacePathsError) -> Value {
    let (name, cause) = match error {
        WorkspacePathsError::NotExists(_) => ("WorkspaceRootNotExistsError", None),
        WorkspacePathsError::CreateFailed(error) => {
            ("WorkspaceRootCreateFailedError", Some(&error.cause))
        }
        WorkspacePathsError::StatFailed(error) => {
            ("WorkspaceRootStatFailedError", Some(&error.cause))
        }
        WorkspacePathsError::NotDirectory(_) => ("WorkspaceRootNotDirectoryError", None),
        WorkspacePathsError::OutsideRoot(_) => ("WorkspacePathOutsideRootError", None),
    };
    match cause {
        Some(cause) => caused_by(name, &error.message(), error_defect("PlatformError", cause)),
        None => error_defect(name, &error.message()),
    }
}

pub fn projection_defect(error: &ControlReadError) -> Value {
    match error {
        ControlReadError::ThreadNotFound(_) => {
            error_defect("ProjectionStoreThreadNotFoundError", &error.to_string())
        }
        ControlReadError::Read(read) => {
            let cause = match &read.cause {
                ReadCause::Sql(cause) => sql_defect(cause),
                refused => error_defect("SchemaError", &refused.to_string()),
            };
            caused_by("ProjectionStoreReadError", &error.to_string(), cause)
        }
    }
}
