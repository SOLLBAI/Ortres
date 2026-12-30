//! The parts of `IssueService`, `PullRequestService` and `ProjectService` a workflow step reaches.
//! Their errors come as the text `Error.message` gives in TypeScript.

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::Value;

use crate::issue::issue_service::host_accounts::{
    IssueCommentInput, IssueCreateInput, IssueDetail, IssueRef, IssueSetStateInput,
    ResolvedIssueUrl,
};
use crate::issue::issue_service::{
    IssueError, IssueListInput, IssueListResult, IssueScopeRef, IssueService,
    IssueUnavailableReason,
};
use crate::project::project_service::ProjectService;
use crate::pull_request::pull_request_service::pull_request_merge_event::PullRequestService;
use crate::server_issue_tracker::IssueCreateResult;

type Reply<'a, T> = BoxFuture<'a, Result<T, String>>;

pub trait WorkflowForgeIssues: Send + Sync {
    fn list<'a>(&'a self, input: &'a IssueListInput) -> Reply<'a, IssueListResult>;
    fn detail<'a>(&'a self, input: &'a IssueRef) -> Reply<'a, IssueDetail>;
    fn comment<'a>(&'a self, input: &'a IssueCommentInput) -> Reply<'a, ()>;
    fn set_state<'a>(&'a self, input: &'a IssueSetStateInput) -> Reply<'a, ()>;
    fn create<'a>(&'a self, input: &'a IssueCreateInput) -> Reply<'a, IssueCreateResult>;
    fn project_scope<'a>(&'a self, project_id: &'a str) -> Reply<'a, IssueScopeRef>;
    fn resolve_url<'a>(
        &'a self,
        url: &'a str,
        preferred_project_id: &'a str,
    ) -> Reply<'a, ResolvedIssueUrl>;
}

/// Inputs and answers are the JSON the service's contract types spell.
pub trait WorkflowForgePullRequests: Send + Sync {
    fn list<'a>(&'a self, input: &'a Value) -> Reply<'a, Value>;
    fn detail<'a>(&'a self, input: &'a Value) -> Reply<'a, Value>;
    fn comment<'a>(&'a self, input: &'a Value) -> Reply<'a, ()>;
    fn run_action<'a>(&'a self, input: &'a Value) -> Reply<'a, ()>;
}

pub trait WorkflowForgeProjects: Send + Sync {
    /// The id of the project registered at a folder.
    fn get_by_workspace_root<'a>(&'a self, workspace_root: &'a str) -> Reply<'a, Option<String>>;
}

/// `IssueError.message`.
fn issue_error_message(error: IssueError) -> String {
    match error {
        IssueError::Unavailable { reason, .. } => match reason {
            IssueUnavailableReason::ToolMissing => {
                "The tool this tracker is read through is not installed or set up."
            }
            IssueUnavailableReason::Unauthenticated => "This tracker has no working credentials.",
            IssueUnavailableReason::TrackerUnsupported => {
                "Issues cannot be browsed for this project yet."
            }
        }
        .to_owned(),
        IssueError::Operation {
            operation, detail, ..
        } => format!("Issue operation {operation} failed: {detail}"),
    }
}

/// `PullRequestError.message`, of the error as the service encodes it.
pub(super) fn pull_request_error_message(error: Value) -> String {
    let text = |key: &str| error[key].as_str();
    if error["_tag"] == "PullRequestOperationError" {
        return format!(
            "Pull request operation {} failed: {}",
            text("operation").unwrap_or_default(),
            text("detail").unwrap_or_default()
        );
    }
    let requirement = text("requirement");
    match text("reason") {
        Some("cli-missing") => requirement
            .unwrap_or("The tool this host is read through is not installed or set up.")
            .to_owned(),
        Some("cli-unauthenticated") => requirement
            .unwrap_or("This host has no working credentials.")
            .to_owned(),
        Some("provider-unsupported") => {
            "Change requests cannot be browsed for this project's host yet.".to_owned()
        }
        Some("repository-without-project") => match text("host") {
            Some(host) => format!(
                "No project in Ortres is on {host}. Add any {host} project to read its change requests."
            ),
            None => format!(
                "{} is not a project in Ortres. Add it as a project to read its change requests.",
                text("repository").unwrap_or("This repository")
            ),
        },
        _ => text("message").unwrap_or_default().to_owned(),
    }
}

impl WorkflowForgeIssues for IssueService {
    fn list<'a>(&'a self, input: &'a IssueListInput) -> Reply<'a, IssueListResult> {
        async move { self.list(input).await.map_err(issue_error_message) }.boxed()
    }

    fn detail<'a>(&'a self, input: &'a IssueRef) -> Reply<'a, IssueDetail> {
        async move { self.detail(input).await.map_err(issue_error_message) }.boxed()
    }

    fn comment<'a>(&'a self, input: &'a IssueCommentInput) -> Reply<'a, ()> {
        async move { self.comment(input).await.map_err(issue_error_message) }.boxed()
    }

    fn set_state<'a>(&'a self, input: &'a IssueSetStateInput) -> Reply<'a, ()> {
        async move { self.set_state(input).await.map_err(issue_error_message) }.boxed()
    }

    fn create<'a>(&'a self, input: &'a IssueCreateInput) -> Reply<'a, IssueCreateResult> {
        async move { self.create(input).await.map_err(issue_error_message) }.boxed()
    }

    fn project_scope<'a>(&'a self, project_id: &'a str) -> Reply<'a, IssueScopeRef> {
        async move {
            self.project_scope(project_id, None, None)
                .await
                .map_err(issue_error_message)
        }
        .boxed()
    }

    fn resolve_url<'a>(
        &'a self,
        url: &'a str,
        preferred_project_id: &'a str,
    ) -> Reply<'a, ResolvedIssueUrl> {
        async move {
            self.resolve_url(url, Some(preferred_project_id))
                .await
                .map_err(issue_error_message)
        }
        .boxed()
    }
}

impl WorkflowForgePullRequests for PullRequestService {
    fn list<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        async move { self.list(input).await.map_err(pull_request_error_message) }.boxed()
    }

    fn detail<'a>(&'a self, input: &'a Value) -> Reply<'a, Value> {
        async move { self.detail(input).await.map_err(pull_request_error_message) }.boxed()
    }

    fn comment<'a>(&'a self, input: &'a Value) -> Reply<'a, ()> {
        async move {
            self.comment(input)
                .await
                .map_err(pull_request_error_message)
        }
        .boxed()
    }

    fn run_action<'a>(&'a self, input: &'a Value) -> Reply<'a, ()> {
        async move {
            let acted = self.run_action(input).await;
            acted.map(drop).map_err(pull_request_error_message)
        }
        .boxed()
    }
}

impl WorkflowForgeProjects for ProjectService {
    fn get_by_workspace_root<'a>(&'a self, workspace_root: &'a str) -> Reply<'a, Option<String>> {
        async move {
            let project = ProjectService::get_by_workspace_root(self, workspace_root, false).await;
            let project = project.map_err(|cause| cause.to_string())?;
            Ok(project.map(|project| project.id))
        }
        .boxed()
    }
}
