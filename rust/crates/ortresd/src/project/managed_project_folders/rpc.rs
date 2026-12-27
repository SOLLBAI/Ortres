//! `projects.ensureScratch` and `projects.createNew`, as `apps/server/src/ws.ts` answers them.
//!
//! Making a project is an orchestration command, which `node_projects` has Node dispatch.

use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::ManagedProjectFolders;

const PROJECT_NAME_MAX_LENGTH: usize = 200;

fn dispatch_failure(message: &str, cause: Value) -> Failure {
    Failure::Fail(json!({
        "_tag": "OrchestrationDispatchCommandError",
        "message": message,
        "cause": cause,
    }))
}

/// `projects.ensureScratch`.
pub async fn ensure_scratch(folders: &ManagedProjectFolders) -> Result<Value, Failure> {
    let ensured = folders.ensure_scratch_project().await;
    let project = ensured.map_err(|error| dispatch_failure(&error.message(), error.to_defect()))?;
    Ok(json!({ "projectId": project.project_id }))
}

/// `ProjectCreateNewInput`; `None` is a payload Node refuses.
pub fn read_name(payload: &Value) -> Option<String> {
    let name = js_trim(payload.get("name")?.as_str()?);
    let fits = !name.is_empty() && name.encode_utf16().count() <= PROJECT_NAME_MAX_LENGTH;
    fits.then(|| name.to_owned())
}

/// `projects.createNew`.
pub async fn create_new(folders: &ManagedProjectFolders, name: String) -> Result<Value, Failure> {
    let created = folders.create_named_project(name).await;
    let project = created.map_err(|error| dispatch_failure(&error.message(), error.to_defect()))?;
    serde_json::to_value(project)
        .map_err(|error| Failure::Die(error_defect("Error", &error.to_string())))
}
