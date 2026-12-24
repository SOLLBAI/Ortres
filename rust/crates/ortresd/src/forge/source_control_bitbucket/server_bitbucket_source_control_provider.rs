#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketSourceControlProvider.ts`.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::json;

use super::server_bitbucket_api::BitbucketApiError;
use super::server_bitbucket_api::origin_of::{BitbucketApi, BitbucketRequestContext};
use super::server_bitbucket_api::raw_bitbucket_branching_model_schema as api_input;
use super::server_bitbucket_pull_requests::NormalizedBitbucketPullRequestRecord;
use crate::forge::source_control_core::server_discovery::SourceControlApiDiscoverySpec;
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, SourceControlProvider, SourceControlProviderError,
    SourceControlRepositoryCloneUrls, source_control_ref_from_input,
    transport_safe_source_control_error_value,
};

const KIND: &str = "bitbucket";

/// Reads `SourceControlRateLimit.CredentialScope` and `Interactive` of the call being made.
pub type RequestContext = Arc<dyn Fn() -> BitbucketRequestContext + Send + Sync>;

/// A repository named some other way than `workspace/repository` is the user's to fix.
fn repository_detail(error: &BitbucketApiError, fallback: &str) -> String {
    if matches!(
        error,
        BitbucketApiError::BitbucketRepositoryLocatorError { .. }
    ) {
        error.detail()
    } else {
        fallback.to_string()
    }
}

fn to_change_request(summary: NormalizedBitbucketPullRequestRecord) -> ChangeRequest {
    ChangeRequest {
        provider: KIND.to_string(),
        // The decoders accept positive ids only.
        number: summary.number.unsigned_abs(),
        title: summary.title,
        url: summary.url,
        base_ref_name: summary.base_ref_name,
        head_ref_name: summary.head_ref_name,
        head_sha: summary.head_sha,
        state: summary.state,
        is_draft: summary.is_draft.then_some(true),
        updated_at: summary.updated_at,
        is_cross_repository: summary.is_cross_repository.then_some(true),
        head_repository_name_with_owner: summary.head_repository_name_with_owner.map(Some),
        head_repository_owner_login: summary.head_repository_owner_login.map(Some),
        ..ChangeRequest::default()
    }
}

/// The input of an operation its error names.
#[derive(Default)]
struct Named {
    repository: Option<String>,
    reference: Option<String>,
}

impl Named {
    fn repository(value: &str) -> Self {
        Self {
            repository: Some(transport_safe_source_control_error_value(value)),
            reference: None,
        }
    }

    fn reference(value: &str) -> Self {
        Self {
            repository: None,
            reference: Some(transport_safe_source_control_error_value(value)),
        }
    }
}

fn provider_error(
    operation: &str,
    cwd: String,
    named: Named,
    detail: String,
    cause: &BitbucketApiError,
) -> SourceControlProviderError {
    SourceControlProviderError {
        provider: KIND.to_string(),
        operation: operation.to_string(),
        cwd,
        command: None,
        repository: named.repository,
        reference: named.reference,
        detail,
        cause: Some(
            json!({
                "_tag": cause.tag(),
                "message": cause.message(),
                "userFacingDetail": cause.user_facing_detail(),
            })
            .to_string(),
        ),
    }
}

pub struct BitbucketSourceControlProvider {
    bitbucket: Arc<BitbucketApi>,
    request_context: RequestContext,
}

impl BitbucketSourceControlProvider {
    /// `make`.
    pub fn make(bitbucket: Arc<BitbucketApi>, request_context: RequestContext) -> Self {
        Self {
            bitbucket,
            request_context,
        }
    }
}

impl SourceControlProvider for BitbucketSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>> {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
            let state = match input.state.as_str() {
                "open" => api_input::BitbucketPullRequestStateFilter::Open,
                "closed" => api_input::BitbucketPullRequestStateFilter::Closed,
                "merged" => api_input::BitbucketPullRequestStateFilter::Merged,
                _ => api_input::BitbucketPullRequestStateFilter::All,
            };
            bitbucket
                .list_pull_requests(
                    &context,
                    api_input::ListPullRequestsInput {
                        cwd: input.cwd.clone(),
                        context: input.context,
                        head_selector: input.head_selector.clone(),
                        source,
                        state,
                        limit: input.limit,
                    },
                )
                .await
                .map(|items| items.into_iter().map(to_change_request).collect())
                .map_err(|error| {
                    provider_error(
                        "listChangeRequests",
                        input.cwd,
                        Named::reference(&input.head_selector),
                        "Failed to list change requests.".to_string(),
                        &error,
                    )
                })
        })
    }

    fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>> {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            bitbucket
                .get_pull_request(
                    &context,
                    api_input::GetPullRequestInput {
                        cwd: input.cwd.clone(),
                        context: input.context,
                        reference: input.reference.clone(),
                    },
                )
                .await
                .map(to_change_request)
                .map_err(|error| {
                    provider_error(
                        "getChangeRequest",
                        input.cwd,
                        Named::reference(&input.reference),
                        "Failed to get change request.".to_string(),
                        &error,
                    )
                })
        })
    }

    fn create_change_request(
        &self,
        input: CreateChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
            bitbucket
                .create_pull_request(
                    &context,
                    api_input::CreatePullRequestInput {
                        cwd: input.cwd.clone(),
                        context: input.context,
                        base_branch: input.base_ref_name,
                        head_selector: input.head_selector.clone(),
                        source,
                        target: input.target,
                        title: input.title,
                        body_file: input.body_file,
                    },
                )
                .await
                .map_err(|error| {
                    provider_error(
                        "createChangeRequest",
                        input.cwd,
                        Named::reference(&input.head_selector),
                        "Failed to create change request.".to_string(),
                        &error,
                    )
                })
        })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            bitbucket
                .get_repository_clone_urls(
                    &context,
                    api_input::GetRepositoryCloneUrlsInput {
                        cwd: input.cwd.clone(),
                        context: input.context,
                        repository: input.repository.clone(),
                    },
                )
                .await
                .map_err(|error| {
                    provider_error(
                        "getRepositoryCloneUrls",
                        input.cwd,
                        Named::repository(&input.repository),
                        repository_detail(&error, "Failed to get repository clone URLs."),
                        &error,
                    )
                })
        })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            bitbucket
                .create_repository(
                    &context,
                    api_input::CreateRepositoryInput {
                        cwd: input.cwd.clone(),
                        repository: input.repository.clone(),
                        visibility: input.visibility,
                    },
                )
                .await
                .map_err(|error| {
                    provider_error(
                        "createRepository",
                        input.cwd,
                        Named::repository(&input.repository),
                        repository_detail(&error, "Failed to create repository."),
                        &error,
                    )
                })
        })
    }

    fn get_default_branch(
        &self,
        input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            bitbucket
                .get_default_branch(
                    &context,
                    api_input::GetDefaultBranchInput {
                        cwd: input.cwd.clone(),
                        context: input.context,
                    },
                )
                .await
                .map_err(|error| {
                    provider_error(
                        "getDefaultBranch",
                        input.cwd,
                        Named::default(),
                        "Failed to get default branch.".to_string(),
                        &error,
                    )
                })
        })
    }

    fn checkout_change_request(
        &self,
        input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        let (bitbucket, context) = (Arc::clone(&self.bitbucket), (self.request_context)());
        Box::pin(async move {
            bitbucket
                .checkout_pull_request(
                    &context,
                    api_input::CheckoutPullRequestInput {
                        cwd: input.cwd.clone(),
                        context: input.context,
                        reference: input.reference.clone(),
                        force: input.force,
                    },
                )
                .await
                .map_err(|error| {
                    provider_error(
                        "checkoutChangeRequest",
                        input.cwd,
                        Named::reference(&input.reference),
                        "Failed to check out change request.".to_string(),
                        &error,
                    )
                })
        })
    }
}

/// `makeDiscovery`.
pub fn make_discovery(
    bitbucket: Arc<BitbucketApi>,
    request_context: RequestContext,
) -> SourceControlApiDiscoverySpec {
    SourceControlApiDiscoverySpec {
        kind: KIND.to_string(),
        label: "Bitbucket".to_string(),
        install_hint: "Add a Bitbucket token in Settings → Source control & issues.".to_string(),
        probe_auth: Arc::new(move || {
            let (bitbucket, context) = (Arc::clone(&bitbucket), request_context());
            Box::pin(async move { bitbucket.probe_auth(&context).await })
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::super::server_bitbucket_api::origin_of::test_layer::{
        Layer, LayerInput, bitbucket_pull_request, json_reply, make_layer, reply, repository_json,
    };
    use super::*;
    use crate::server_source_control_provider::user_facing_source_control_detail;

    fn provider(layer: &Layer) -> BitbucketSourceControlProvider {
        BitbucketSourceControlProvider::make(
            Arc::clone(&layer.api),
            Arc::new(BitbucketRequestContext::default),
        )
    }

    #[tokio::test]
    async fn answers_reads_in_the_neutral_shapes() {
        let layer = make_layer(LayerInput::default(), |request| {
            if request.url.contains("/pullrequests/42") {
                json_reply(bitbucket_pull_request())
            } else if request.url.contains("/pullrequests") {
                json_reply(serde_json::json!({ "values": [bitbucket_pull_request()] }))
            } else {
                json_reply(repository_json())
            }
        });
        let provider = provider(&layer);
        let listed = provider
            .list_change_requests(ListChangeRequestsInput {
                cwd: "/repo".to_string(),
                head_selector: "octocat:feature/source-control".to_string(),
                state: "open".to_string(),
                ..ListChangeRequestsInput::default()
            })
            .await
            .unwrap();
        let one = provider
            .get_change_request(GetChangeRequestInput {
                cwd: "/repo".to_string(),
                context: None,
                reference: "42".to_string(),
            })
            .await
            .unwrap();
        assert_eq!(listed, vec![one.clone()]);
        assert_eq!((one.provider.as_str(), one.number), ("bitbucket", 42));
        assert_eq!(one.is_cross_repository, Some(true));
        assert_eq!(one.is_draft, None);
        assert_eq!(
            one.head_repository_owner_login,
            Some(Some("octocat".to_string()))
        );
    }

    #[tokio::test]
    async fn names_the_operation_and_its_subject_in_a_failure() {
        let layer = make_layer(LayerInput::default(), |_| reply(500, "{}"));
        let provider = provider(&layer);
        let cwd = || "/repo".to_string();
        let failures = [
            provider
                .list_change_requests(ListChangeRequestsInput {
                    cwd: cwd(),
                    head_selector: "branch".to_string(),
                    state: "all".to_string(),
                    ..ListChangeRequestsInput::default()
                })
                .await
                .unwrap_err(),
            provider
                .get_change_request(GetChangeRequestInput {
                    cwd: cwd(),
                    context: None,
                    reference: "42".to_string(),
                })
                .await
                .unwrap_err(),
            provider
                .create_change_request(CreateChangeRequestInput {
                    cwd: cwd(),
                    head_selector: "branch".to_string(),
                    body_file: "missing.md".to_string(),
                    ..CreateChangeRequestInput::default()
                })
                .await
                .unwrap_err(),
            provider
                .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
                    cwd: cwd(),
                    repository: "team/repo".to_string(),
                    ..GetRepositoryCloneUrlsInput::default()
                })
                .await
                .unwrap_err(),
            provider
                .create_repository(CreateRepositoryInput {
                    cwd: cwd(),
                    repository: "team/repo".to_string(),
                    visibility: "private".to_string(),
                })
                .await
                .unwrap_err(),
            provider
                .get_default_branch(GetDefaultBranchInput {
                    cwd: cwd(),
                    context: None,
                })
                .await
                .unwrap_err(),
            provider
                .checkout_change_request(CheckoutChangeRequestInput {
                    cwd: cwd(),
                    context: None,
                    reference: "42".to_string(),
                    force: None,
                })
                .await
                .unwrap_err(),
        ];
        let named: Vec<_> = failures
            .iter()
            .map(|error| {
                (
                    error.operation.as_str(),
                    error.detail.as_str(),
                    error.repository.as_deref(),
                    error.reference.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            named,
            vec![
                (
                    "listChangeRequests",
                    "Failed to list change requests.",
                    None,
                    Some("branch")
                ),
                (
                    "getChangeRequest",
                    "Failed to get change request.",
                    None,
                    Some("42")
                ),
                (
                    "createChangeRequest",
                    "Failed to create change request.",
                    None,
                    Some("branch")
                ),
                (
                    "getRepositoryCloneUrls",
                    "Failed to get repository clone URLs.",
                    Some("team/repo"),
                    None
                ),
                (
                    "createRepository",
                    "Failed to create repository.",
                    Some("team/repo"),
                    None
                ),
                (
                    "getDefaultBranch",
                    "Failed to get default branch.",
                    None,
                    None
                ),
                (
                    "checkoutChangeRequest",
                    "Failed to check out change request.",
                    None,
                    Some("42")
                ),
            ]
        );
    }

    #[tokio::test]
    async fn tells_the_user_how_to_name_a_repository() {
        let layer = make_layer(LayerInput::default(), |_| reply(500, "{}"));
        let error = provider(&layer)
            .create_repository(CreateRepositoryInput {
                cwd: "/repo".to_string(),
                repository: "repo".to_string(),
                visibility: "private".to_string(),
            })
            .await
            .unwrap_err();
        let detail = "Bitbucket repositories must be specified as workspace/repository.";
        assert_eq!(error.detail, detail);
        let cause: Value = serde_json::from_str(error.cause.as_deref().unwrap()).unwrap();
        assert_eq!(
            user_facing_source_control_detail(&cause).as_deref(),
            Some(detail)
        );
    }

    #[test]
    fn discovery_names_bitbucket_and_how_to_sign_in() {
        let layer = make_layer(LayerInput::default(), |_| reply(500, "{}"));
        let spec = make_discovery(
            Arc::clone(&layer.api),
            Arc::new(BitbucketRequestContext::default),
        );
        assert_eq!(
            (
                spec.kind.as_str(),
                spec.label.as_str(),
                spec.install_hint.as_str()
            ),
            (
                "bitbucket",
                "Bitbucket",
                "Add a Bitbucket token in Settings → Source control & issues."
            )
        );
    }
}
