#![allow(dead_code)]

//! `agentSessions.import` of `ws.ts`.

use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_text::js_trim;
use ortres_store::control_reads::ControlReadError;
use ortres_store::errors::PersistenceSqlError;
use ortres_store::project_store::ProjectStoreV2Error;
use serde_json::{Value, json};

use super::agent_session_importer::inputs::AgentSessionScanError;
use super::agent_session_importer::recent_threads::check_project;
use super::agent_session_importer::{
    AgentSessionImportError, AgentSessionImportInput, AgentSessionImportResult,
    AgentSessionImporter, BoxError,
};
use super::project_service::ProjectServiceError;
use super::project_service::defect::{projection_defect, store_defect};
use crate::nested_defect::{caused_by, defect, sql_failure};

/// A `TrimmedNonEmptyString`.
fn text(value: &Value) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

/// `None` is a payload Node refuses.
pub fn read_input(payload: &Value) -> Option<AgentSessionImportInput> {
    Some(AgentSessionImportInput {
        project_id: text(payload.get("projectId")?)?,
        expected_workspace_root: match payload.get("expectedWorkspaceRoot") {
            None => None,
            Some(root) => Some(text(root)?),
        },
    })
}

/// What a scan stopped at, for the errors the importer passes on.
fn scan_cause(cause: &BoxError) -> Value {
    if let Some(error) = cause.downcast_ref::<ProjectServiceError>() {
        return error.to_defect();
    }
    if let Some(error) = cause.downcast_ref::<ProjectStoreV2Error>() {
        return store_defect(error);
    }
    if let Some(error) = cause.downcast_ref::<PersistenceSqlError>() {
        let native = error.cause.as_ref().map(sql_failure);
        return with_cause("PersistenceSqlError", &error.message(), native);
    }
    if let Some(error) = cause.downcast_ref::<OrchestratorError>() {
        let read = (error.cause()).map(|cause| match cause.downcast_ref::<ControlReadError>() {
            Some(read) => projection_defect(read),
            None => error_defect("Error", &cause.to_string()),
        });
        return with_cause(error.tag(), &error.to_string(), read);
    }
    // The settings fail with an error as JSON, which the importer keeps as its text.
    defect(&Value::String(cause.to_string()))
}

fn with_cause(name: &str, message: &str, cause: Option<Value>) -> Value {
    match cause {
        Some(cause) => caused_by(name, message, cause),
        None => error_defect(name, message),
    }
}

pub fn scan_failure(error: &AgentSessionScanError) -> Failure {
    Failure::Fail(json!({
        "_tag": "AgentSessionScanError",
        "operation": error.operation.as_str(),
        "cause": scan_cause(&error.cause),
    }))
}

fn answer(
    imported: Result<AgentSessionImportResult, AgentSessionImportError>,
) -> Result<Value, Failure> {
    let failed = match imported {
        Ok(result) => {
            return Ok(json!({
                "importedCount": result.imported_count,
                "skippedCount": result.skipped_count,
            }));
        }
        Err(AgentSessionImportError::ProjectNotFound { project_id }) => json!({
            "_tag": "AgentSessionImportProjectNotFoundError",
            "projectId": project_id,
        }),
        Err(AgentSessionImportError::ProjectChanged { project_id }) => json!({
            "_tag": "AgentSessionImportProjectChangedError",
            "projectId": project_id,
        }),
        Err(AgentSessionImportError::Scan(error)) => return Err(scan_failure(&error)),
    };
    Err(Failure::Fail(failed))
}

pub async fn import_agent_sessions(
    importer: &AgentSessionImporter,
    input: &AgentSessionImportInput,
) -> Result<Value, Failure> {
    answer(importer.import_recent_agent_threads(input).await)
}

/// The answer for this project, or none, while history import is off.
pub fn import_nothing(
    project: Option<&Value>,
    input: &AgentSessionImportInput,
) -> Result<Value, Failure> {
    let checked = check_project(project, input);
    answer(checked.map(|_| AgentSessionImportResult::default()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ortres_store::errors::{sqlite_error_cause, to_persistence_sql_error};
    use pretty_assertions::assert_eq;

    use super::super::agent_session_importer::inputs::ScanOperation;
    use super::*;

    #[test]
    fn reads_what_node_decodes() {
        let input = |project_id: &str, root: Option<&str>| {
            Some(AgentSessionImportInput {
                project_id: project_id.to_owned(),
                expected_workspace_root: root.map(str::to_owned),
            })
        };
        assert_eq!(read_input(&json!({ "projectId": " p " })), input("p", None));
        assert_eq!(
            read_input(&json!({ "projectId": "p", "expectedWorkspaceRoot": "/repo\n" })),
            input("p", Some("/repo"))
        );
        for refused in [
            json!({}),
            json!({ "projectId": " " }),
            json!({ "projectId": "p", "expectedWorkspaceRoot": null }),
            json!({ "projectId": "p", "expectedWorkspaceRoot": "" }),
        ] {
            assert_eq!(read_input(&refused), None, "{refused}");
        }
    }

    #[test]
    fn answers_the_counts_and_the_errors_of_the_contract() {
        let result = AgentSessionImportResult {
            imported_count: 2,
            skipped_count: 1,
        };
        assert_eq!(
            answer(Ok(result)),
            Ok(json!({ "importedCount": 2, "skippedCount": 1 }))
        );
        let project_id = || "p".to_owned();
        for (error, tag) in [
            (
                AgentSessionImportError::ProjectNotFound {
                    project_id: project_id(),
                },
                "AgentSessionImportProjectNotFoundError",
            ),
            (
                AgentSessionImportError::ProjectChanged {
                    project_id: project_id(),
                },
                "AgentSessionImportProjectChangedError",
            ),
        ] {
            let told = json!({ "_tag": tag, "projectId": "p" });
            assert_eq!(answer(Err(error)), Err(Failure::Fail(told)));
        }
    }

    /// Node with one session of the project on its disk, imported once.
    #[test]
    fn answers_as_node_was_recorded_to_answer() {
        let recorded = include_str!("../../../../fixtures/golden/agentSessions.import/node.ndjson");
        let counted = |imported_count| {
            Ok(AgentSessionImportResult {
                imported_count,
                skipped_count: 0,
            })
        };
        let mut answered = 0;
        for line in recorded.lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let project_id = read_input(&case["payload"]).unwrap().project_id;
            let imported = match case["name"].as_str().unwrap() {
                "import.notFound" => Err(AgentSessionImportError::ProjectNotFound { project_id }),
                "import.changed" => Err(AgentSessionImportError::ProjectChanged { project_id }),
                "import.one" => counted(1),
                _ => counted(0),
            };
            let exit = &case["exit"];
            let expected = match exit.get("err") {
                Some(cause) => Err(Failure::Fail(cause["reasons"][0]["error"].clone())),
                None => Ok(exit["ok"].clone()),
            };
            assert_eq!(answer(imported), expected, "{line}");
            answered += 1;
        }
        assert_eq!(answered, 5);
    }

    #[test]
    fn tells_what_a_scan_stopped_at() {
        let told = |operation: ScanOperation, cause: BoxError| {
            let error = AgentSessionScanError { operation, cause };
            let Err(Failure::Fail(told)) = answer(Err(error.into())) else {
                return Value::Null;
            };
            told
        };
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        let missing = connection.prepare("SELECT 1 FROM b").unwrap_err();
        let sql = to_persistence_sql_error("List")(sqlite_error_cause(&missing));
        let message = sql.message();
        assert_eq!(
            told(ScanOperation::ReadProjects, Box::new(sql)),
            json!({
                "_tag": "AgentSessionScanError",
                "operation": "read-projects",
                "cause": {
                    "name": "PersistenceSqlError",
                    "message": message,
                    "cause": {
                        "name": "effect/sql/SqlError",
                        "message": "Failed to prepare statement",
                        "cause": {
                            "name": "effect/sql/SqlError/UnknownError",
                            "message": "Failed to prepare statement",
                            "cause": { "name": "Error", "message": "no such table: b" },
                        },
                    },
                },
            })
        );

        let unread = OrchestratorError::Projection {
            thread_id: "t".to_owned(),
            cause: Some(Box::new(ControlReadError::thread_not_found("t"))),
        };
        let cause = &told(ScanOperation::ReadProjects, Box::new(unread))["cause"];
        assert_eq!(cause["name"], "OrchestratorProjectionError");
        assert_eq!(cause["cause"]["name"], "ProjectionStoreThreadNotFoundError");

        let settings = json!({ "_tag": "ServerSettingsError", "message": "Unreadable." });
        assert_eq!(
            told(ScanOperation::ReadSettings, settings.to_string().into()),
            json!({
                "_tag": "AgentSessionScanError",
                "operation": "read-settings",
                "cause": { "name": "ServerSettingsError", "message": "Unreadable." },
            })
        );
    }
}
