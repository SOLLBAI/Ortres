//! The projects over HTTP (`apps/server/src/project/http.ts`), which the `t3 project` commands use,
//! and the diff of a pull request (`apps/server/src/pullRequest/http.ts`).

use std::sync::Arc;

use axum::body::Body;
use ortres_protocol::Failure;
use serde_json::Value;

use super::{Answer, READ, Refusal, Request, answer_with, failed, internal, invalid, json_answer};
use crate::orchestrator_runtime::project_methods;
use crate::orchestrator_runtime::run;
use crate::project::project_service::ProjectServiceError;
use crate::pull_request::pull_request_service::live::PullRequestLive;

pub(super) async fn snapshot(request: &Request) -> Answer {
    const FAILED: &str = "project_snapshot_failed";
    request.admit().await?.require(READ)?;
    let threads = run::running().map_err(|error| internal(FAILED, &error))?;
    let snapshot = threads.projects.snapshot().await;
    let snapshot = snapshot.map_err(|error| internal(FAILED, &error.message()))?;
    let encoded = serde_json::to_value(snapshot).map_err(|_| failed())?;
    answer_with(move || encoded).await
}

fn refused(error: &ProjectServiceError) -> Refusal {
    match error {
        ProjectServiceError::NotFound(_)
        | ProjectServiceError::Conflict(_)
        | ProjectServiceError::NotEmpty(_)
        | ProjectServiceError::Invalid(_) => invalid("invalid_command"),
        ProjectServiceError::Operation(_) | ProjectServiceError::Node(_) => {
            internal("project_mutation_failed", &error.message())
        }
    }
}

pub(super) async fn mutate(request: &Request, body: Body) -> Answer {
    let caller = request.admit().await?;
    let payload = request.json(body).await?;
    let mutation = project_methods::read(&payload).ok_or_else(super::undecodable)?;
    for scope in mutation.required_scopes() {
        caller.require(scope)?;
    }
    let unanswered = |error: String| internal("project_mutation_failed", &error);
    let threads = run::running().map_err(unanswered)?;
    let mutated = project_methods::mutate_for_http(Arc::clone(&threads.projects), mutation).await;
    let project = mutated
        .map_err(unanswered)?
        .map_err(|error| refused(&error))?;
    let encoded = serde_json::to_value(project).map_err(|_| failed())?;
    answer_with(move || encoded).await
}

/// The status of an error in the contract of the diff, `None` for one that is not in it.
fn status_of(error: &Value) -> Option<u16> {
    match error["_tag"].as_str()? {
        "PullRequestUnavailableError" => Some(503),
        "PullRequestOperationError" => Some(502),
        _ => None,
    }
}

pub(super) async fn pull_request_diff(
    pull_requests: Option<&PullRequestLive>,
    request: &Request,
    body: Body,
) -> Answer {
    let caller = request.admit().await?;
    let payload = request.json(body).await?;
    let pull_requests = pull_requests.ok_or_else(failed)?;
    if !PullRequestLive::reads_diff(&payload) {
        return Err(super::undecodable());
    }
    caller.require(READ)?;
    match pull_requests.diff_for_http(&payload).await {
        Some(Ok(diff)) => answer_with(move || diff).await,
        Some(Err(Failure::Fail(error))) => {
            let status = status_of(&error).ok_or_else(failed)?;
            Ok(json_answer(status, error.to_string().into_bytes()))
        }
        Some(Err(Failure::Die(_))) => Err(failed()),
        None => Err(super::undecodable()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use axum::http::StatusCode;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::project::project_service::{ProjectInvalidError, ProjectNotFoundError};

    #[test]
    fn an_error_has_the_status_of_its_contract() {
        for (tag, status) in [
            ("PullRequestUnavailableError", Some(503)),
            ("PullRequestOperationError", Some(502)),
            ("PullRequestProjectError", None),
        ] {
            assert_eq!(status_of(&json!({ "_tag": tag })), status, "{tag}");
        }
        let missing = ProjectServiceError::NotFound(ProjectNotFoundError {
            project_id: "project:none".to_owned(),
        });
        assert_eq!(refused(&missing).status(), StatusCode::BAD_REQUEST);
        let refusal = ProjectServiceError::Invalid(ProjectInvalidError {
            project_id: "project:none".to_owned(),
            detail: "made up".to_owned(),
        });
        assert_eq!(refused(&refusal).status(), StatusCode::BAD_REQUEST);
    }
}
