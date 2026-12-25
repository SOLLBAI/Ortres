//! Port of `packages/source-control-github/src/server/githubStackActions.ts`.
#![allow(dead_code)]
// The errors carry their whole TS values.
#![allow(clippy::result_large_err)]

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::encode_uri_component;
use crate::forge::source_control_core::server_discovery::ProcessRun;
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_app_sign_in::present;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    GitHubGraphQlClient, GitHubGraphQlError, GitHubGraphQlTarget,
};
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{GitHubRest, GitHubRestInput};
use crate::forge::source_control_github::server_github_stack_rebase::{
    CascadeLayer, CascadeRebaseError, CascadeRebaseInput, cascade_rebase_stack,
};
use crate::server_git_hub_pull_request_api::{
    GitHubPullRequestApiError, GitHubStackActionError, RunPullRequestActionInput, Selection,
    StackActionRunner, Template, aliased_in_chunks,
};
use crate::server_git_hub_pull_request_json::to_files_patch::decode_pull_request_stacks_json;
use crate::server_git_hub_pull_request_json::to_review_thread_comments_page::to_can_write;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestMergeMethod,
};

const OPERATION: &str = "runGitHubStackAction";
const MERGE_DEADLINE: Duration = Duration::from_secs(5 * 60);

/// `stackErrorIdentity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackIdentity {
    pub repository: String,
    pub number: i64,
    pub stack_number: Option<u64>,
}

/// What one of the TS `GitHubStack…Error` classes adds to the identity.
#[derive(Debug, Clone, PartialEq)]
pub enum StackFailure {
    Changed { completed: usize },
    Unsupported,
    ResponseInvalid { cause: Option<String> },
    MergeRejected { cause: Value },
    MergePending,
    Permission,
    RebaseFailed { completed: usize, cause: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct StackError {
    pub identity: StackIdentity,
    pub failure: StackFailure,
}

impl StackError {
    /// `_tag`.
    pub fn tag(&self) -> &'static str {
        match self.failure {
            StackFailure::Changed { .. } => "GitHubStackChangedError",
            StackFailure::Unsupported => "GitHubStackUnsupportedError",
            StackFailure::ResponseInvalid { .. } => "GitHubStackResponseInvalidError",
            StackFailure::MergeRejected { .. } => "GitHubStackMergeRejectedError",
            StackFailure::MergePending => "GitHubStackMergePendingError",
            StackFailure::Permission => "GitHubStackPermissionError",
            StackFailure::RebaseFailed { .. } => "GitHubStackRebaseFailedError",
        }
    }

    pub fn message(&self) -> String {
        let number = self.identity.number;
        match &self.failure {
            StackFailure::Changed { completed } if *completed > 0 => format!(
                "The stack changed at PR #{number} after {completed} layers. Earlier updates remain on GitHub. Refresh it before trying again."
            ),
            StackFailure::Changed { .. } => {
                "The stack changed. Refresh it before trying again.".to_owned()
            }
            StackFailure::Unsupported => {
                "This operation is not supported for this stack.".to_owned()
            }
            StackFailure::ResponseInvalid { .. } => {
                "GitHub returned an unreadable stack operation response.".to_owned()
            }
            StackFailure::MergeRejected { .. } => {
                "GitHub refused the stack merge. Check the stack's branch rules and merge requirements."
                    .to_owned()
            }
            StackFailure::MergePending => {
                "The merge is still running on GitHub. Check its status there before submitting another request."
                    .to_owned()
            }
            StackFailure::Permission => {
                "You cannot update every branch in this stack. Check write access and fork maintainer permissions before retrying."
                    .to_owned()
            }
            StackFailure::RebaseFailed { cause, .. } if !cause.is_empty() => cause.clone(),
            StackFailure::RebaseFailed { completed, .. } => format!(
                "Stack rebase stopped at PR #{number} after {completed} layers. Earlier updates remain on GitHub; resolve the failing layer before retrying."
            ),
        }
    }
}

/// What `runGitHubStackAction` fails with.
#[derive(Debug, Clone, PartialEq)]
pub enum RunStackActionError {
    Stack(StackError),
    Api(GitHubApiError),
}

impl From<GitHubApiError> for RunStackActionError {
    fn from(error: GitHubApiError) -> Self {
        Self::Api(error)
    }
}

impl From<RunStackActionError> for GitHubPullRequestApiError {
    fn from(error: RunStackActionError) -> Self {
        match error {
            RunStackActionError::Api(error) => error.into(),
            RunStackActionError::Stack(error) => GitHubStackActionError {
                tag: error.tag(),
                message: error.message(),
            }
            .into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum MergeStatus {
    Pending,
    Merged,
    Enqueued,
    Failed,
}

#[derive(Debug, Deserialize, Serialize)]
struct MergeDetails {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    uuid: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    message: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct MergeResponse {
    status: MergeStatus,
    details: MergeDetails,
}

/// `PullRequestBranchAccess` of `stackActions.graphql.ts`.
const PULL_REQUEST_BRANCH_ACCESS: Template = Template {
    kind: "query",
    name: "PullRequestBranchAccess",
    variables: &[
        ("owner", "String!"),
        ("name", "String!"),
        ("number", "Int!"),
    ],
    selections: &[Selection {
        alias: None,
        name: "repository",
        body: &[
            "(owner:$",
            "owner",
            " name:$",
            "name",
            "){pullRequest(number:$",
            "number",
            "){headRepository{viewerPermission}maintainerCanModify}}",
        ],
    }],
    fragments: &[],
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchAccess {
    repository: Option<AccessRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessRepository {
    pull_request: Option<AccessPullRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccessPullRequest {
    head_repository: Option<HeadRepository>,
    maintainer_can_modify: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeadRepository {
    viewer_permission: Option<String>,
}

impl BranchAccess {
    fn can_update(&self) -> bool {
        let pull_request =
            (self.repository.as_ref()).and_then(|repository| repository.pull_request.as_ref());
        pull_request.is_some_and(|pull_request| {
            pull_request.head_repository.as_ref().is_some_and(|head| {
                pull_request.maintainer_can_modify
                    || to_can_write(Some(head.viewer_permission.as_deref()))
            })
        })
    }
}

/// What `runGitHubStackAction` takes from its layers.
#[derive(Clone)]
pub struct StackActionServices {
    pub api: Arc<GitHubRest>,
    pub client: Arc<GitHubGraphQlClient>,
    pub app_access: Arc<GitHubAppAccess>,
    /// The host's `process.run`, which runs git for a rebase.
    pub process: ProcessRun,
    pub clock: Clock,
}

/// The time a merge is polled by.
#[derive(Clone)]
pub struct Clock {
    pub now: Arc<dyn Fn() -> Instant + Send + Sync>,
    pub sleep: Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>,
}

impl Clock {
    pub fn system() -> Self {
        Self {
            now: Arc::new(Instant::now),
            sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
        }
    }
}

/// `runGitHubStackAction`, for `GitHubPullRequestApiServices`.
pub fn make_runner(services: StackActionServices) -> StackActionRunner {
    Arc::new(move |context, input| {
        let services = services.clone();
        Box::pin(async move { Ok(run_git_hub_stack_action(&services, &context, &input).await?) })
    })
}

/// `runGitHubStackAction`.
pub async fn run_git_hub_stack_action(
    services: &StackActionServices,
    context: &GitHubRequestContext,
    input: &RunPullRequestActionInput,
) -> Result<(), RunStackActionError> {
    let pull_request = &input.pull_request;
    let (host, repository) = (&pull_request.host, &pull_request.repository);
    let identity = StackIdentity {
        repository: repository.clone(),
        number: i64::try_from(pull_request.number).unwrap_or(i64::MAX),
        stack_number: input.stack_number,
    };
    let number = identity.number;
    let fail = |failure: StackFailure| {
        RunStackActionError::Stack(StackError {
            identity: identity.clone(),
            failure,
        })
    };
    let changed = || fail(StackFailure::Changed { completed: 0 });
    let invalid = |cause: String| fail(StackFailure::ResponseInvalid { cause: Some(cause) });
    let updates_branch = input.action == PullRequestAction::UpdateBranch;
    if !updates_branch
        && !matches!(
            input.action,
            PullRequestAction::Merge | PullRequestAction::EnableAutoMerge
        )
    {
        return Err(fail(StackFailure::Unsupported));
    }

    let request = |path: String| GitHubRestInput {
        host: host.clone(),
        operation: OPERATION.to_owned(),
        path,
        ..GitHubRestInput::default()
    };
    let endpoint = format!("repos/{repository}");
    let read = request(format!("{endpoint}/stacks?pull_request={number}"));
    let read = services.api.rest(context, read).await?;
    let stack = decode_pull_request_stacks_json(&read.body)
        .map_err(|cause| invalid(cause.to_string()))?
        .ok_or_else(changed)?;
    let target_index = (stack.layers.iter())
        .position(|layer| layer.number == number)
        .ok_or_else(changed)?;
    let same_stack = u64::try_from(stack.number).ok() == input.stack_number;
    if !same_stack || (updates_branch && target_index + 1 != stack.layers.len()) {
        return Err(changed());
    }
    let target = &stack.layers[target_index];
    let open: Vec<(usize, _)> = (stack.layers.iter().enumerate())
        .take(target_index + 1)
        .filter(|(_, layer)| layer.state != "merged")
        .collect();
    if !updates_branch && target.state != "open" {
        return Err(fail(StackFailure::Unsupported));
    }
    let expected = input.expected_stack_heads.as_ref().ok_or_else(changed)?;
    let distinct: HashSet<i64> = expected.iter().map(|layer| layer.number).collect();
    // Pins every affected layer to the head the user reviewed.
    let reviewed: Option<Vec<CascadeLayer>> = (open.iter())
        .map(|(_, layer)| {
            let head_sha = layer.head_sha.clone().filter(|sha| !sha.is_empty())?;
            expected
                .iter()
                .any(|head| head.number == layer.number && head.head_sha == head_sha)
                .then(|| CascadeLayer {
                    number: layer.number,
                    head_branch: layer.head_branch.clone(),
                    head_sha,
                })
        })
        .collect();
    let reviewed = reviewed
        .filter(|_| expected.len() == open.len() && distinct.len() == open.len())
        .ok_or_else(changed)?;
    let Some((first_open, _)) = open.first() else {
        return Err(fail(StackFailure::Unsupported));
    };
    if open.iter().any(|(_, layer)| layer.state != "open") {
        return Err(fail(StackFailure::Unsupported));
    }

    if updates_branch {
        let mut names = repository.split('/');
        let (owner, name) = (names.next(), names.next());
        let lookups: Vec<Value> = (reviewed.iter())
            .map(|layer| json!({ "owner": owner, "name": name, "number": layer.number }))
            .collect();
        let target = GitHubGraphQlTarget {
            host: host.clone(),
            operation: OPERATION.to_owned(),
            allow_reserve: Some(true),
            max_response_bytes: None,
        };
        let access = aliased_in_chunks(
            &services.client,
            &PULL_REQUEST_BRANCH_ACCESS,
            context,
            &target,
            &lookups,
            lookups.len(),
        )
        .await;
        let mut permitted = true;
        for answer in access {
            let answer = answer.map_err(|error| match error {
                GitHubGraphQlError::Api(error) => RunStackActionError::Api(error),
                GitHubGraphQlError::Client(error) => invalid(error.message()),
            })?;
            let answer: BranchAccess =
                serde_json::from_value(answer).map_err(|error| invalid(error.to_string()))?;
            // Current layers report viewerCanUpdateBranch=false even if restacking could make them
            // stale.
            permitted &= answer.can_update();
        }
        if !permitted {
            return Err(fail(StackFailure::Permission));
        }
        let merged_head_sha = first_open
            .checked_sub(1)
            .and_then(|below| stack.layers[below].head_sha.clone());
        // GitHub has no stack-rebase API; per-PR updates replay lower layers' old commits.
        let rebase = CascadeRebaseInput {
            host: host.clone(),
            repository: repository.clone(),
            base: stack.base.clone(),
            layers: reviewed,
            merged_head_sha,
            remote: None,
        };
        let rebased =
            cascade_rebase_stack(&services.app_access, context, &services.process, &rebase).await;
        return rebased.map(drop).map_err(|cause| {
            let message = cause.message();
            let (number, completed) = match cause {
                CascadeRebaseError::Api(error) => return error.into(),
                CascadeRebaseError::Conflict(error) => (error.number, error.completed),
                CascadeRebaseError::Git(error) => (error.number, error.completed),
            };
            RunStackActionError::Stack(StackError {
                identity: StackIdentity {
                    number,
                    ..identity.clone()
                },
                failure: StackFailure::RebaseFailed {
                    completed,
                    cause: message,
                },
            })
        });
    }

    if open.iter().any(|(_, layer)| layer.is_draft == Some(true)) {
        return Err(fail(StackFailure::Unsupported));
    }
    // Auto-merge is armed by the caller's GraphQL mutation once the layers are pinned here.
    if input.action == PullRequestAction::EnableAutoMerge {
        return Ok(());
    }
    let decode = |raw: &str| {
        serde_json::from_str::<MergeResponse>(raw).map_err(|cause| invalid(cause.to_string()))
    };
    let method = input.merge_method.unwrap_or(PullRequestMergeMethod::Merge);
    let merge = format!("{endpoint}/pulls/{number}/merge-async");
    let submitted = services
        .api
        .rest(
            context,
            GitHubRestInput {
                method: Some(Method::PUT),
                body: Some(json!({
                    "merge_method": method,
                    "merge_action": "default",
                    "sha": target.head_sha,
                })),
                ..request(merge.clone())
            },
        )
        .await?;
    let mut result = decode(&submitted.body)?;
    let now = &services.clock.now;
    let deadline = now() + MERGE_DEADLINE;
    let mut wait = Duration::from_secs(1);
    while result.status == MergeStatus::Pending && now() < deadline {
        let uuid = (result.details.uuid.as_deref())
            .filter(|uuid| !uuid.is_empty())
            .ok_or_else(|| fail(StackFailure::ResponseInvalid { cause: None }))?;
        let poll = request(format!("{merge}/{}", encode_uri_component(uuid)));
        (services.clock.sleep)(wait).await;
        wait = (wait * 2).min(Duration::from_secs(10));
        result = decode(&services.api.rest(context, poll).await?.body)?;
    }
    match result.status {
        MergeStatus::Pending => Err(fail(StackFailure::MergePending)),
        MergeStatus::Failed => Err(fail(StackFailure::MergeRejected {
            cause: json!(result),
        })),
        MergeStatus::Merged | MergeStatus::Enqueued => Ok(()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_github_stack_actions_tests.rs"]
mod tests;
