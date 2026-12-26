#![allow(dead_code)]

//! `projects.ensureScratch` and `projects.createNew`, as `apps/server/src/ws.ts` answers them.
//!
//! Making a project is an orchestration command, which Node alone runs while it is the hub. Until
//! then only [`existing_scratch_project`] can be asked: it answers for the scratch project that is
//! there already, and leaves making one to Node.

use std::path::Path;
use std::sync::Arc;

use ortres_fs::read_file::node_realpath;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::js_text::js_trim;
use ortres_store::project_store::find_active_project_by_workspace_root;
use serde_json::{Value, json};

use super::{ManagedProjectFolders, make_directory, scratch_folder_root};
use crate::db::Store;
use crate::methods::{HandBack, hand_back_because};
use crate::project::project_service::blocking;
use crate::vcs_driver_registry::VcsDriverRegistry;
use crate::vcs_project_config::VcsProjectConfigResolveInput;

const PROJECT_NAME_MAX_LENGTH: usize = 200;

fn dispatch_failure(tag: &str, message: &str) -> Failure {
    Failure::Fail(json!({
        "_tag": "OrchestrationDispatchCommandError",
        "message": message,
        "cause": error_defect(tag, message),
    }))
}

/// `projects.ensureScratch`.
pub async fn ensure_scratch(folders: &ManagedProjectFolders) -> Result<Value, Failure> {
    let ensured = folders.ensure_scratch_project().await;
    let project = ensured.map_err(|error| dispatch_failure(error.tag(), &error.message()))?;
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
    let project = created.map_err(|error| dispatch_failure(error.tag(), &error.message()))?;
    serde_json::to_value(project)
        .map_err(|error| Failure::Die(error_defect("Error", &error.to_string())))
}

/// `projects.ensureScratch` for a scratch project that exists, below the folder that holds the
/// server's `state_dir` (`deriveServerPaths`). Hands back before it would make a project.
pub async fn existing_scratch_project(
    vcs: &VcsDriverRegistry,
    state_dir: &str,
    db: Arc<Store>,
) -> Result<Value, Failure> {
    let unsupported = || hand_back_because(HandBack::Unsupported);
    let base_dir = Path::new(state_dir).parent().and_then(Path::to_str);
    let base_dir = base_dir.ok_or_else(unsupported)?.to_owned();
    // A data dir inside a checkout has no scratch folder, which is Node's to say and to log.
    let input = VcsProjectConfigResolveInput {
        cwd: base_dir.clone(),
        requested_kind: None,
    };
    if !matches!(vcs.detect(&input).await, Ok(None)) {
        return Err(unsupported());
    }
    let root = scratch_folder_root(&base_dir);
    make_directory(&root).await.map_err(|_| unsupported())?;
    let found = blocking(move || {
        let target = node_realpath(&root).ok();
        db.read(|connection| {
            // The project of a symlinked scratch folder may live at the link or at its target.
            for folder in target.iter().chain([&root]) {
                let project = find_active_project_by_workspace_root(connection, folder).ok()?;
                if let Some(project) = project {
                    return Some(Some(project.project_id));
                }
            }
            Some(None)
        })
    });
    match found.await {
        Some(Some(project_id)) => Ok(json!({ "projectId": project_id })),
        Some(None) => Err(unsupported()),
        None => Err(hand_back_because(HandBack::Db)),
    }
}
