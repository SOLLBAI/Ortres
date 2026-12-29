#![allow(dead_code)]

//! The GitHub provider as the service calls it: the wire JSON of
//! `packages/source-control-github/src/server/GitHubPullRequestProvider.ts` over the typed Rust
//! one. Only the methods behind the mounted RPCs are answered; `supports` speaks for all of them.

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use serde::Serialize;
use serde_json::{Value, json};

use super::caller_context::verified_credential;
use super::github_reads;
use super::github_writes;
use super::provider_api::{
    ProviderAnswer, ProviderMethod, PullRequestProviderApi, VerifiedCredential,
};
use crate::forge::source_control_core::server_source_control_rate_limit::is_interactive;
use crate::forge::source_control_github::server_git_hub_pull_request_provider::{
    self as github, GitHubPullRequestProvider,
};
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestContext;
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, UnavailableRequirement,
};
use ortres_forge::server_git_hub_pull_request_api::DiffChangeType;

pub struct GitHubApi {
    provider: Arc<GitHubPullRequestProvider>,
    capabilities: Value,
}

impl GitHubApi {
    pub fn new(provider: GitHubPullRequestProvider) -> Result<Self, String> {
        Ok(Self {
            provider: Arc::new(provider),
            capabilities: serde_json::to_value(github::capabilities())
                .map_err(|error| error.to_string())?,
        })
    }
}

pub(super) fn failed(method: ProviderMethod, detail: &str) -> PullRequestProviderError {
    PullRequestProviderError {
        provider: GitHubPullRequestProvider::KIND.to_owned(),
        operation: method.name().to_owned(),
        reason: "failed".to_owned(),
        detail: detail.to_owned(),
        retry_at: None,
        access_hint: None,
        cause: None,
    }
}

#[allow(clippy::result_large_err)]
pub(super) fn encoded<T: Serialize>(
    method: ProviderMethod,
    value: T,
) -> Result<Value, PullRequestProviderError> {
    serde_json::to_value(value)
        .map_err(|_| failed(method, "The answer of GitHub could not be encoded."))
}

/// The request context Node provides as services: a verified credential pins the account.
fn request_context() -> GitHubRequestContext {
    let pinned = verified_credential()
        .and_then(|credential| credential.context.clone())
        .and_then(|context| context.downcast::<GitHubRequestContext>().ok());
    GitHubRequestContext {
        interactive: is_interactive(),
        ..pinned.map(|context| (*context).clone()).unwrap_or_default()
    }
}

pub(super) fn owned(input: &Value, key: &str) -> String {
    input[key].as_str().unwrap_or_default().to_owned()
}

pub(super) fn repository(input: &Value) -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: owned(input, "cwd"),
        repository: owned(input, "repository"),
        host: owned(input, "host"),
    }
}

fn change_type(input: &Value) -> Option<DiffChangeType> {
    match input["changeType"].as_str()? {
        "change" => Some(DiffChangeType::Change),
        "rename-pure" => Some(DiffChangeType::RenamePure),
        "rename-changed" => Some(DiffChangeType::RenameChanged),
        "new" => Some(DiffChangeType::New),
        "deleted" => Some(DiffChangeType::Deleted),
        _ => None,
    }
}

#[allow(clippy::result_large_err)]
async fn answer(
    provider: Arc<GitHubPullRequestProvider>,
    context: GitHubRequestContext,
    method: ProviderMethod,
    input: Value,
) -> Result<Value, PullRequestProviderError> {
    use ProviderMethod as M;
    let at = repository(&input);
    let number = input["number"].as_i64().unwrap_or_default();
    let commit = input["commit"].as_str();
    match method {
        M::GetViewer => provider
            .get_viewer(&context, &at.cwd, input["host"].as_str())
            .await
            .map(Value::String),
        M::GetRoutingIdentity => provider
            .get_routing_identity(&context, &at.cwd, &at.host)
            .await
            .map(|(account_id, viewer)| json!({ "accountId": account_id, "viewer": viewer })),
        M::GetChangeRequestStack => {
            let include_details = input["includeDetails"] != false;
            let stack = provider
                .get_change_request_stack(&context, &at, number, include_details)
                .await?;
            encoded(method, stack)
        }
        M::GetChangeRequestActivity => {
            let activity = provider
                .get_change_request_activity(&context, &at, number)
                .await?;
            encoded(method, activity).map(github_reads::activity_nulls)
        }
        M::GetViewerPermissions => {
            let update_branch = input["includeUpdateBranch"].as_bool();
            let permissions = provider
                .get_viewer_permissions(&context, &at, number, update_branch)
                .await?;
            encoded(method, permissions)
        }
        M::GetDiff => {
            let slice = provider
                .get_diff(
                    &context,
                    &at,
                    number,
                    input["cursor"].as_str(),
                    commit,
                    input["path"].as_str(),
                )
                .await?;
            let mut answer = json!({
                "patch": slice.patch,
                "truncated": slice.truncated,
                "nextCursor": slice.next_cursor,
            });
            if let Some(stats) = slice.omitted_file_stats {
                answer["omittedFileStats"] = encoded(method, stats)?;
            }
            if let Some(readable) = slice.withheld_files_readable {
                answer["withheldFilesReadable"] = json!(readable);
            }
            Ok(answer)
        }
        M::GetDiffFileContents => {
            let Some(change_type) = change_type(&input) else {
                return Err(failed(method, "Unknown change type."));
            };
            provider
                .get_diff_file_contents(
                    &context,
                    &at,
                    number,
                    commit,
                    change_type,
                    input["oldPath"].as_str().unwrap_or_default(),
                    input["newPath"].as_str().unwrap_or_default(),
                )
                .await
                .map(|contents| {
                    json!({
                        "oldContents": contents.old_contents,
                        "newContents": contents.new_contents,
                    })
                })
        }
        M::GetFilesViewed => {
            let viewed = provider.get_files_viewed(&context, &at, number).await?;
            Ok(json!({
                "files": encoded(method, viewed.files)?,
                "truncated": viewed.truncated,
            }))
        }
        M::SetFilesViewed => {
            let files: Vec<(String, bool)> = input["files"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|file| (owned(file, "path"), file["viewed"] == true))
                .collect();
            provider
                .set_files_viewed(&context, &at, number, &files)
                .await
                .map(|()| Value::Null)
        }
        M::SetThreadResolution => provider
            .set_thread_resolution(
                &context,
                &at,
                number,
                input["threadId"].as_str().unwrap_or_default(),
                input["resolved"] == true,
            )
            .await
            .map(|()| Value::Null),
        M::RunAction
        | M::RerunChecks
        | M::UpdateChangeRequest
        | M::Comment
        | M::UpdateComment
        | M::SubmitReview
        | M::ReplyToThread
        | M::SetReaction
        | M::SetReviewerRequest
        | M::SetLabels => Box::pin(github_writes::answer(provider, context, method, input)).await,
        _ => {
            Box::pin(github_reads::answer(
                &provider, &context, method, &at, &input,
            ))
            .await
        }
    }
}

impl PullRequestProviderApi for GitHubApi {
    fn kind(&self) -> &str {
        GitHubPullRequestProvider::KIND
    }

    fn capabilities(&self) -> &Value {
        &self.capabilities
    }

    fn rewrites_merge_messages(&self) -> bool {
        true
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        Some(github::unavailable_requirement())
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        GitHubPullRequestProvider::READS_PUBLIC_HOST_WITHOUT_CHECKOUT
    }

    fn batches_reads(&self) -> bool {
        GitHubPullRequestProvider::BATCHES_READS
    }

    fn supports(&self, method: ProviderMethod) -> bool {
        !matches!(
            method,
            ProviderMethod::GetDiffFilePaths | ProviderMethod::GetFileRevisions
        )
    }

    fn call(&self, method: ProviderMethod, input: Value) -> ProviderAnswer {
        let provider = Arc::clone(&self.provider);
        Box::pin(answer(provider, request_context(), method, input))
    }

    fn change_request_events(&self, input: Value) -> Option<BoxStream<'static, ()>> {
        let number = input["number"].as_i64()?;
        let provider = &self.provider;
        Some(provider.change_request_events(&request_context(), &repository(&input), number))
    }

    fn verifies_credentials(&self) -> bool {
        true
    }

    fn verify_credential(
        &self,
        input: Value,
    ) -> BoxFuture<'static, Result<VerifiedCredential, PullRequestProviderError>> {
        let provider = Arc::clone(&self.provider);
        let context = request_context();
        Box::pin(async move {
            let at = repository(&input);
            provider
                .with_verified_credential(
                    &context,
                    &at.cwd,
                    &at.host,
                    input["repository"].as_str(),
                    |identity, pinned| async move {
                        Ok::<_, PullRequestProviderError>(VerifiedCredential {
                            identity,
                            credential_scope: pinned.credential_scope.clone(),
                            context: Some(Arc::new(pinned)),
                        })
                    },
                )
                .await
        })
    }
}
