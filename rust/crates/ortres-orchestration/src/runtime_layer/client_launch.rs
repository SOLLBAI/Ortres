//! `orchestration.launchThread` of `apps/server/src/ws.ts`, for a payload that
//! [`super::is_client_launch`] takes.

use ortres_store::thread_projection_wire::project_thread_projection_for_wire_by_value;
use serde::Deserialize;
use serde_json::{Value, json};

use super::ClientCommandError;
use crate::thread_launch_service::{
    CheckWorktreeBaseInput, ThreadLaunchFailure, ThreadLaunchInput, ThreadLaunchService,
};
use crate::thread_management_service::errors::encoded;
use crate::thread_management_service::{ThreadManagementError, ThreadManagementFailure};

const FAILED: &str = "Failed to launch thread";

/// `OrchestrationV2ThreadLaunchError`, whose `cause` is a `Schema.Defect`.
fn refused(launch: &Value, message: &str, cause: Value) -> ClientCommandError {
    ClientCommandError::Refused(json!({
        "_tag": "OrchestrationV2ThreadLaunchError",
        "commandId": launch["commandId"],
        "projectId": launch["projectId"],
        "message": message,
        "cause": cause,
    }))
}

fn launch_refused(launch: &Value, failure: &ThreadLaunchFailure) -> ClientCommandError {
    let message = failure.to_string();
    match failure {
        ThreadLaunchFailure::Launch(error) => {
            let cause = json!({ "name": "ThreadLaunchError", "message": message });
            refused(launch, FAILED, encoded(cause, Some(&error.cause)))
        }
        ThreadLaunchFailure::Management(ThreadManagementFailure::Management(
            error @ ThreadManagementError::ProviderInstanceDisabled { .. },
        )) => {
            let cause = json!({ "name": error.tag(), "message": message });
            refused(launch, &message, cause)
        }
        // `launch` in Node has no such error.
        ThreadLaunchFailure::Management(_) => ClientCommandError::Defect(message),
    }
}

/// Answers an `OrchestrationV2ThreadLaunchResult`. The caller checks the scopes, and lets it end
/// once it has begun.
pub async fn launch_for_client(
    launches: &ThreadLaunchService,
    mut launch: Value,
) -> Result<Value, ClientCommandError> {
    launch["createdBy"] = json!("user");
    if launch.get("creationSource").is_none() {
        launch["creationSource"] = json!("web");
    }
    let invalid = || ClientCommandError::Defect("Invalid launch input.".to_owned());
    let input = ThreadLaunchInput::read(&launch).ok_or_else(invalid)?;
    let base = CheckWorktreeBaseInput::deserialize(&launch).map_err(|_| invalid())?;
    if let Err(error) = launches.check_worktree_base(&base).await {
        let message = error.to_string();
        let cause = json!({ "name": error.tag(), "message": message });
        return Err(refused(&launch, &message, cause));
    }
    let launched = launches.launch(input).await;
    let launched = launched.map_err(|failure| launch_refused(&launch, &failure))?;
    let mut result = launched.to_receipt();
    let projection = launched.projection;
    // Without a wire form it goes out as it is stored.
    let wire = project_thread_projection_for_wire_by_value(&projection);
    result["projection"] = wire.unwrap_or(projection);
    Ok(result)
}
