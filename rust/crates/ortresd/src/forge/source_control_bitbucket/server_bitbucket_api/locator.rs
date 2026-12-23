#![allow(dead_code)]

//! Port of `packages/source-control-bitbucket/src/server/BitbucketApi.ts` lines 1108–1274: the
//! repository, pull request creation and checkout methods of `BitbucketApi`. `layer` is
//! `BitbucketApi::make`.

use reqwest::Method;
use serde_json::{Value, json};

use super::origin_of::{
    BitbucketApi, BitbucketRequestContext, ResolveCheckoutRemoteError, ResolveCheckoutRemoteInput,
    ResolveRepositoryInput,
};
use super::raw_bitbucket_branching_model_schema::{
    CheckoutPullRequestInput, CreatePullRequestInput, CreateRepositoryInput, GetDefaultBranchInput,
    GetRepositoryCloneUrlsInput, checkout_branch_name, default_change_request_target_branch,
    normalize_repository_clone_urls, repository_name_with_owner, require_repository_locator,
    source_workspace,
};
use super::{BitbucketApiError, BitbucketApiOperation, RawBitbucketRepository};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_requests::BitbucketPullRequest;
use crate::server_source_control_host::SourceControlGitRemoteBranch;
use crate::server_source_control_provider::{
    SourceControlRepositoryCloneUrls, repository_not_found_detail, source_branch,
};

/// `readFileString`.
fn read_body_file(cwd: &str, body_file: &str) -> Result<String, BitbucketApiError> {
    let bytes = std::fs::read(body_file).map_err(|cause| {
        BitbucketApiError::BitbucketPullRequestBodyReadError {
            cwd: cwd.to_string(),
            body_file: body_file.to_string(),
            cause: json!({ "message": cause.to_string() }),
        }
    })?;
    let text = String::from_utf8_lossy(&bytes);
    // `TextDecoder` drops a byte order mark.
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

impl BitbucketApi {
    pub async fn get_repository_clone_urls(
        &self,
        context: &BitbucketRequestContext,
        input: GetRepositoryCloneUrlsInput,
    ) -> Result<SourceControlRepositoryCloneUrls, BitbucketApiError> {
        let locator = self
            .resolve_repository(ResolveRepositoryInput {
                cwd: &input.cwd,
                reference: None,
                context: input.context.as_ref(),
                repository: Some(&input.repository),
            })
            .await?;
        let repository = self.get_repository_from_locator(context, &locator).await;
        repository
            .map(|repository| normalize_repository_clone_urls(&repository))
            .map_err(|mut error| {
                if let BitbucketApiError::BitbucketResponseError {
                    status: 404,
                    user_facing_detail,
                    ..
                } = &mut error
                {
                    *user_facing_detail = Some(repository_not_found_detail(&format!(
                        "{}/{}",
                        locator.workspace, locator.repo_slug
                    )));
                }
                error
            })
    }

    pub async fn create_repository(
        &self,
        context: &BitbucketRequestContext,
        input: CreateRepositoryInput,
    ) -> Result<SourceControlRepositoryCloneUrls, BitbucketApiError> {
        let repository = require_repository_locator(&input.repository)?;
        let body = json!({
            "scm": "git",
            "is_private": input.visibility == "private",
        });
        let created: RawBitbucketRepository = self
            .execute_json(
                context,
                BitbucketApiOperation::CreateRepository,
                Method::POST,
                self.repository_url(&repository, ""),
                Some(&body),
            )
            .await?;
        Ok(normalize_repository_clone_urls(&created))
    }

    pub async fn create_pull_request(
        &self,
        context: &BitbucketRequestContext,
        input: CreatePullRequestInput,
    ) -> Result<(), BitbucketApiError> {
        let repository = self
            .resolve_repository(ResolveRepositoryInput {
                cwd: &input.cwd,
                reference: None,
                context: input.context.as_ref(),
                repository: None,
            })
            .await?;
        let description = read_body_file(&input.cwd, &input.body_file)?;
        let mut source = json!({
            "branch": { "name": source_branch(&input.head_selector, input.source.as_ref()) },
        });
        let source_owner = source_workspace(&input.head_selector, input.source.as_ref());
        if let Some(source_owner) = source_owner.filter(|owner| !owner.is_empty()) {
            let name = input
                .source
                .as_ref()
                .and_then(|source| source.repository.as_deref())
                .unwrap_or(&repository.repo_slug);
            source["repository"] = json!({ "full_name": format!("{source_owner}/{name}") });
        }
        let target = input.target.as_ref().map(|target| &target.ref_name);
        let body = json!({
            "title": input.title,
            "description": description,
            "source": source,
            "destination": { "branch": { "name": target.unwrap_or(&input.base_branch) } },
        });
        let _created: BitbucketPullRequest = self
            .execute_json(
                context,
                BitbucketApiOperation::CreatePullRequest,
                Method::POST,
                self.repository_url(&repository, "/pullrequests"),
                Some(&body),
            )
            .await?;
        Ok(())
    }

    pub async fn get_default_branch(
        &self,
        context: &BitbucketRequestContext,
        input: GetDefaultBranchInput,
    ) -> Result<Option<String>, BitbucketApiError> {
        let locator = self
            .resolve_repository(ResolveRepositoryInput {
                cwd: &input.cwd,
                reference: None,
                context: input.context.as_ref(),
                repository: None,
            })
            .await?;
        let branching_model = async {
            let model = self.get_branching_model_from_locator(context, &locator);
            Ok(model.await.ok())
        };
        let (repository, branching_model) = futures::try_join!(
            self.get_repository_from_locator(context, &locator),
            branching_model
        )?;
        Ok(default_change_request_target_branch(
            &repository,
            branching_model.as_ref(),
        ))
    }

    pub async fn checkout_pull_request(
        &self,
        context: &BitbucketRequestContext,
        input: CheckoutPullRequestInput,
    ) -> Result<(), BitbucketApiError> {
        let checkout_error = |cause: Value| BitbucketApiError::BitbucketCheckoutError {
            cwd: input.cwd.clone(),
            reference: input.reference.clone(),
            cause,
        };
        let destination_repository = self
            .resolve_repository(ResolveRepositoryInput {
                cwd: &input.cwd,
                reference: Some(&input.reference),
                context: input.context.as_ref(),
                repository: None,
            })
            .await?;
        let pull_request = self
            .get_raw_pull_request_from_repository(
                context,
                &destination_repository,
                &input.reference,
            )
            .await?;
        let destination_repository_name =
            repository_name_with_owner(pull_request.destination.repository.as_ref())
                .unwrap_or_else(|| {
                    format!(
                        "{}/{}",
                        destination_repository.workspace, destination_repository.repo_slug
                    )
                });
        let source_repository_name =
            repository_name_with_owner(pull_request.source.repository.as_ref())
                .unwrap_or_else(|| destination_repository_name.clone());
        let is_cross_repository = source_repository_name != destination_repository_name;
        let remote_name = self
            .resolve_checkout_remote(
                context,
                ResolveCheckoutRemoteInput {
                    cwd: &input.cwd,
                    context: input.context.as_ref(),
                    destination_repository: &destination_repository,
                    source_repository_name: &source_repository_name,
                    is_cross_repository,
                },
            )
            .await
            .map_err(|error| match error {
                ResolveCheckoutRemoteError::Bitbucket(error) => error,
                ResolveCheckoutRemoteError::Git(cause) => checkout_error(cause),
            })?;
        let remote_branch = pull_request.source.branch.name;
        let local_branch =
            checkout_branch_name(pull_request.id, &remote_branch, is_cross_repository);
        let local_branch_names = self
            .host
            .list_local_branch_names(input.cwd.clone())
            .await
            .map_err(checkout_error)?;
        let local_branch_exists = local_branch_names.contains(&local_branch);

        let remote = SourceControlGitRemoteBranch {
            cwd: input.cwd.clone(),
            remote_name,
            remote_branch,
        };
        if input.force == Some(true) || !local_branch_exists {
            self.host
                .fetch_remote_branch(remote.clone(), local_branch.clone())
                .await
                .map_err(checkout_error)?;
        } else {
            self.host
                .fetch_remote_tracking_branch(remote.clone())
                .await
                .map_err(checkout_error)?;
        }
        self.host
            .set_branch_upstream(remote, local_branch.clone())
            .await
            .map_err(checkout_error)?;
        self.host
            .switch_ref(json!({ "cwd": input.cwd, "refName": local_branch }))
            .await
            .map_err(checkout_error)?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::origin_of::test_layer::*;
    use super::*;
    use crate::server_source_control_provider::SourceControlProviderContext;

    const API: &str = "https://api.test.local/2.0/repositories";

    fn background() -> BitbucketRequestContext {
        BitbucketRequestContext::default()
    }

    fn bitbucket_context(remote_name: &str, remote_url: &str) -> SourceControlProviderContext {
        provider_context("https://bitbucket.org", remote_name, remote_url)
    }

    fn with_and_without(
        context: SourceControlProviderContext,
    ) -> [Option<SourceControlProviderContext>; 2] {
        [None, Some(context)]
    }

    fn clone_input(
        repository: &str,
        context: Option<SourceControlProviderContext>,
    ) -> GetRepositoryCloneUrlsInput {
        GetRepositoryCloneUrlsInput {
            cwd: "/repo".to_string(),
            context,
            repository: repository.to_string(),
        }
    }

    fn checkout_input(reference: &str) -> CheckoutPullRequestInput {
        CheckoutPullRequestInput {
            cwd: "/repo".to_string(),
            reference: reference.to_string(),
            ..CheckoutPullRequestInput::default()
        }
    }

    fn default_branch_input(
        context: Option<SourceControlProviderContext>,
    ) -> GetDefaultBranchInput {
        GetDefaultBranchInput {
            cwd: "/repo".to_string(),
            context,
        }
    }

    fn repository_with_clones(full_name: &str, clone: Value) -> Value {
        let mut repository = repository_json();
        repository["full_name"] = json!(full_name);
        repository["links"] = json!({ "clone": clone });
        repository
    }

    fn octocat_repository() -> Value {
        repository_with_clones(
            "octocat/t3code",
            json!([
                { "name": "https", "href": "https://bitbucket.org/octocat/t3code.git" },
                { "name": "ssh", "href": "git@bitbucket.org:octocat/t3code.git" },
            ]),
        )
    }

    fn remote_branch(remote_name: &str, branch: &str) -> Value {
        json!(SourceControlGitRemoteBranch {
            cwd: "/repo".to_string(),
            remote_name: remote_name.to_string(),
            remote_branch: branch.to_string(),
        })
    }

    #[tokio::test]
    async fn honors_pr_url_repositories() {
        let context = bitbucket_context("origin", "git@bitbucket.org:pingdotgg/t3code.git");
        for context in with_and_without(context) {
            let layer = make_layer(LayerInput::default(), |request| {
                json_reply(if request.url.ends_with("/pullrequests/42") {
                    let mut pull_request = bitbucket_pull_request();
                    pull_request["source"]["repository"] = json!({ "full_name": "another/app" });
                    pull_request["destination"]["repository"] =
                        json!({ "full_name": "another/app" });
                    pull_request
                } else {
                    repository_with_clones(
                        "another/app",
                        json!([{ "name": "ssh", "href": "git@bitbucket.org:another/app.git" }]),
                    )
                })
            });
            layer
                .api
                .checkout_pull_request(
                    &background(),
                    CheckoutPullRequestInput {
                        context,
                        ..checkout_input("https://bitbucket.org/another/app/pull-requests/42")
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                layer.urls()[0],
                format!("{API}/another/app/pullrequests/42")
            );
            assert_eq!(
                layer.host.calls_of("ensureRemote")[0],
                json!([
                    "ensureRemote",
                    "/repo",
                    "another",
                    "git@bitbucket.org:another/app.git"
                ])
            );
            let branch = "feature/source-control";
            let remote = remote_branch("octocat", branch);
            assert_eq!(
                layer.host.calls_of("fetchRemoteBranch")[0],
                json!(["fetchRemoteBranch", remote, branch])
            );
            assert_eq!(
                layer.host.calls_of("setBranchUpstream")[0],
                json!(["setBranchUpstream", remote, branch])
            );
        }
    }

    #[tokio::test]
    async fn adds_a_fork_remote_with_the_protocol_of_the_url_origin_fetches_from() {
        // `git remote -v` shows origin's SSH `insteadOf` rewrite; config holds HTTPS, then an SSH
        // push URL.
        let input = LayerInput {
            origin_urls: "https://bitbucket.org/pingdotgg/t3code.git\ngit@bitbucket.org:pingdotgg/t3code.git\n",
            ..LayerInput::default()
        };
        let layer = make_layer(input, |request| {
            json_reply(if request.url.ends_with("/pullrequests/42") {
                bitbucket_pull_request()
            } else {
                octocat_repository()
            })
        });
        layer
            .api
            .checkout_pull_request(&background(), checkout_input("#42"))
            .await
            .unwrap();
        assert_eq!(
            layer.host.calls_of("ensureRemote")[0],
            json!([
                "ensureRemote",
                "/repo",
                "octocat",
                "https://bitbucket.org/octocat/t3code.git"
            ])
        );
    }

    #[tokio::test]
    async fn reuses_matching_checkout_remotes_for_numeric_references() {
        let context = bitbucket_context("upstream", "git@bitbucket.org:PingDotGG/T3Code.git");
        for context in with_and_without(context) {
            let remote_name = if context.is_some() {
                "upstream"
            } else {
                "origin"
            };
            let layer = make_layer(LayerInput::default(), |_| {
                let mut pull_request = bitbucket_pull_request();
                pull_request["source"]["repository"] = json!({ "full_name": "pingdotgg/t3code" });
                json_reply(pull_request)
            });
            layer
                .api
                .checkout_pull_request(
                    &background(),
                    CheckoutPullRequestInput {
                        context,
                        ..checkout_input("#42")
                    },
                )
                .await
                .unwrap();
            assert!(layer.host.calls_of("ensureRemote").is_empty());
            let branch = "feature/source-control";
            assert_eq!(
                layer.host.calls_of("fetchRemoteBranch")[0],
                json!([
                    "fetchRemoteBranch",
                    remote_branch(remote_name, branch),
                    branch
                ])
            );
        }
    }

    fn with_branching_model(development: Value) -> Layer {
        make_layer(LayerInput::default(), move |request| {
            json_reply(if request.url.ends_with("/branching-model") {
                json!({ "development": development })
            } else {
                repository_json()
            })
        })
    }

    async fn default_branch(layer: &Layer) -> Option<String> {
        let input = default_branch_input(None);
        let branch = layer.api.get_default_branch(&background(), input).await;
        branch.unwrap()
    }

    #[tokio::test]
    async fn reads_repository_clone_urls_and_default_branch() {
        let layer = with_branching_model(
            json!({ "branch": { "name": "main" }, "name": "main", "use_mainbranch": true }),
        );
        let clone_urls = layer
            .api
            .get_repository_clone_urls(&background(), clone_input("pingdotgg/t3code", None))
            .await
            .unwrap();
        assert_eq!(
            clone_urls,
            SourceControlRepositoryCloneUrls {
                name_with_owner: "pingdotgg/t3code".to_string(),
                url: "https://bitbucket.org/pingdotgg/t3code.git".to_string(),
                ssh_url: "git@bitbucket.org:pingdotgg/t3code.git".to_string(),
            }
        );
        assert_eq!(default_branch(&layer).await.as_deref(), Some("main"));
    }

    #[tokio::test]
    async fn rejects_invalid_explicit_repositories_before_fallback() {
        let context = bitbucket_context("origin", "git@bitbucket.org:pingdotgg/t3code.git");
        for context in with_and_without(context) {
            let layer = make_layer(LayerInput::default(), |_| json_reply(repository_json()));
            for repository in ["t3code", "", " \t "] {
                let error = layer
                    .api
                    .get_repository_clone_urls(
                        &background(),
                        clone_input(repository, context.clone()),
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    error,
                    BitbucketApiError::BitbucketRepositoryLocatorError {
                        repository: repository.to_string()
                    }
                );
            }
            assert!(layer.host.calls_of("remotes").is_empty());
            assert!(layer.urls().is_empty());
        }
    }

    #[tokio::test]
    async fn prefers_an_explicit_repository_and_uses_context_when_the_repository_is_omitted() {
        let layer = make_layer(LayerInput::default(), |request| {
            json_reply(if request.url.ends_with("/branching-model") {
                json!({})
            } else {
                repository_json()
            })
        });
        let context = bitbucket_context("origin", "git@bitbucket.org:another/context.git");
        for repository in [
            "pingdotgg/t3code",
            "https://bitbucket.org/pingdotgg/t3code.git",
        ] {
            let input = clone_input(repository, Some(context.clone()));
            let request = background();
            let urls = layer.api.get_repository_clone_urls(&request, input);
            urls.await.unwrap();
        }
        let input = default_branch_input(Some(context));
        let branch = layer.api.get_default_branch(&background(), input).await;
        branch.unwrap();
        let mut urls = layer.urls();
        urls.sort();
        assert_eq!(
            urls,
            [
                format!("{API}/another/context"),
                format!("{API}/another/context/branching-model"),
                format!("{API}/pingdotgg/t3code"),
                format!("{API}/pingdotgg/t3code"),
            ]
        );
        assert!(layer.host.calls_of("remotes").is_empty());
    }

    #[tokio::test]
    async fn prefers_the_branching_model_development_branch_as_the_default_target() {
        let layer = with_branching_model(
            json!({ "branch": { "name": "develop" }, "name": "develop", "use_mainbranch": false }),
        );
        assert_eq!(default_branch(&layer).await.as_deref(), Some("develop"));
        let mut urls = layer.urls();
        urls.sort();
        assert_eq!(
            urls,
            [
                format!("{API}/pingdotgg/t3code"),
                format!("{API}/pingdotgg/t3code/branching-model"),
            ]
        );
    }

    #[tokio::test]
    async fn falls_back_to_the_main_branch_when_the_development_branch_is_invalid() {
        let layer = with_branching_model(
            json!({ "name": "develop", "use_mainbranch": false, "is_valid": false }),
        );
        assert_eq!(default_branch(&layer).await.as_deref(), Some("main"));
    }

    #[tokio::test]
    async fn falls_back_to_the_main_branch_without_a_readable_branching_model() {
        let layer = make_layer(LayerInput::default(), |request| {
            if request.url.ends_with("/branching-model") {
                reply(403, "")
            } else {
                json_reply(repository_json())
            }
        });
        assert_eq!(default_branch(&layer).await.as_deref(), Some("main"));
    }

    #[tokio::test]
    async fn creates_pull_requests_using_the_official_rest_payload_shape() {
        let layer = make_layer(LayerInput::default(), |_| {
            json_reply(bitbucket_pull_request())
        });
        let folder = tempfile::tempdir().unwrap();
        let body_file = folder.path().join("body.md");
        std::fs::write(&body_file, "PR body").unwrap();
        layer
            .api
            .create_pull_request(
                &background(),
                CreatePullRequestInput {
                    cwd: "/repo".to_string(),
                    base_branch: "main".to_string(),
                    head_selector: "owner:feature/provider".to_string(),
                    title: "Provider PR".to_string(),
                    body_file: body_file.to_str().unwrap().to_string(),
                    ..CreatePullRequestInput::default()
                },
            )
            .await
            .unwrap();
        let requests = layer.requests.lock().unwrap();
        assert_eq!(
            requests[0].url,
            format!("{API}/pingdotgg/t3code/pullrequests")
        );
        assert_eq!(requests[0].method, Method::POST);
        let body: Value = serde_json::from_slice(requests[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(
            body,
            json!({
                "title": "Provider PR",
                "description": "PR body",
                "source": {
                    "branch": { "name": "feature/provider" },
                    "repository": { "full_name": "owner/t3code" },
                },
                "destination": { "branch": { "name": "main" } },
            })
        );
    }

    #[tokio::test]
    async fn names_the_body_file_it_cannot_read() {
        let layer = make_layer(LayerInput::default(), |_| json_reply(json!({})));
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("missing.md");
        let input = CreatePullRequestInput {
            cwd: "/repo".to_string(),
            body_file: missing.to_str().unwrap().to_string(),
            ..CreatePullRequestInput::default()
        };
        let created = layer.api.create_pull_request(&background(), input).await;
        assert_eq!(
            created.unwrap_err().tag(),
            "BitbucketPullRequestBodyReadError"
        );
        assert!(layer.urls().is_empty());
    }

    #[tokio::test]
    async fn creates_a_repository_with_its_visibility() {
        let layer = make_layer(LayerInput::default(), |_| json_reply(repository_json()));
        let input = CreateRepositoryInput {
            cwd: "/repo".to_string(),
            repository: "pingdotgg/t3code".to_string(),
            visibility: "private".to_string(),
        };
        let created = layer.api.create_repository(&background(), input).await;
        assert_eq!(created.unwrap().name_with_owner, "pingdotgg/t3code");
        let requests = layer.requests.lock().unwrap();
        assert_eq!(requests[0].url, format!("{API}/pingdotgg/t3code"));
        let body: Value = serde_json::from_slice(requests[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(body, json!({ "scm": "git", "is_private": true }));
    }

    #[tokio::test]
    async fn exposes_repository_lookup_details_only_for_http_404() {
        for status in [404, 403] {
            let layer = make_layer(LayerInput::default(), move |_| {
                reply(status, "raw upstream response must not be shown")
            });
            for repository in ["team/project", "https://bitbucket.org/team/project.git"] {
                let error = layer
                    .api
                    .get_repository_clone_urls(&background(), clone_input(repository, None))
                    .await
                    .unwrap_err();
                assert_eq!(
                    error.user_facing_detail(),
                    (status == 404).then_some(
                        "Repository team/project was not found. Check the owner and name and try again."
                    )
                );
            }
        }
    }

    #[tokio::test]
    async fn keeps_bitbucket_response_bodies_out_of_checkout_diagnostics() {
        let response_body = r#"{"error":{"message":"credential=secret-value"}}"#;
        let layer = make_layer(LayerInput::default(), move |_| reply(403, response_body));
        let error = layer
            .api
            .checkout_pull_request(&background(), checkout_input("42"))
            .await
            .unwrap_err();
        assert_eq!(
            error,
            BitbucketApiError::BitbucketResponseError {
                operation: BitbucketApiOperation::GetPullRequest,
                status: 403,
                response_body_length: response_body.len() as u64,
                retry_at: None,
                user_facing_detail: None,
            }
        );
        assert_eq!(
            error.message(),
            "Bitbucket API failed in getPullRequest: Bitbucket returned HTTP 403."
        );
    }

    fn fork_of_main() -> Layer {
        fork_of_main_with(Vec::new())
    }

    fn fork_of_main_with(local_branches: Vec<String>) -> Layer {
        let input = LayerInput {
            local_branches,
            ..LayerInput::default()
        };
        make_layer(input, |request| {
            if request.url.ends_with("/repositories/octocat/t3code") {
                return json_reply(octocat_repository());
            }
            let mut pull_request = bitbucket_pull_request();
            pull_request["source"]["branch"]["name"] = json!("main");
            json_reply(pull_request)
        })
    }

    #[tokio::test]
    async fn checks_out_fork_pull_requests_through_an_ensured_fork_remote() {
        let layer = fork_of_main();
        layer
            .api
            .checkout_pull_request(
                &background(),
                CheckoutPullRequestInput {
                    force: Some(true),
                    ..checkout_input("42")
                },
            )
            .await
            .unwrap();
        assert_eq!(
            layer.host.calls_of("ensureRemote")[0],
            json!([
                "ensureRemote",
                "/repo",
                "octocat",
                "git@bitbucket.org:octocat/t3code.git"
            ])
        );
        let (remote, local) = (remote_branch("octocat", "main"), "ortres/pr-42/main");
        assert_eq!(
            layer.host.calls_of("fetchRemoteBranch")[0],
            json!(["fetchRemoteBranch", remote, local])
        );
        assert_eq!(
            layer.host.calls_of("setBranchUpstream")[0],
            json!(["setBranchUpstream", remote, local])
        );
        assert_eq!(
            layer.host.calls_of("switchRef")[0],
            json!(["switchRef", { "cwd": "/repo", "refName": local }])
        );
    }

    #[tokio::test]
    async fn an_existing_local_branch_only_updates_its_tracking_branch() {
        let layer = fork_of_main_with(vec!["ortres/pr-42/main".to_string()]);
        layer
            .api
            .checkout_pull_request(&background(), checkout_input("42"))
            .await
            .unwrap();
        assert!(layer.host.calls_of("fetchRemoteBranch").is_empty());
        assert_eq!(
            layer.host.calls_of("fetchRemoteTrackingBranch"),
            [json!([
                "fetchRemoteTrackingBranch",
                remote_branch("octocat", "main")
            ])]
        );
    }

    #[tokio::test]
    async fn sends_a_self_hosted_remote_nowhere_unless_an_api_base_url_is_configured() {
        let remote_url = "https://bitbucket.example.com/scm/proj/repo.git";
        let context = provider_context("https://bitbucket.example.com", "origin", remote_url);
        let cloud = || LayerInput {
            env: vec![
                ("ORTRES_BITBUCKET_EMAIL", "user@example.com"),
                ("ORTRES_BITBUCKET_API_TOKEN", "t"),
            ],
            ..LayerInput::default()
        };
        let layer = |input| {
            make_layer(input, |request| {
                json_reply(if request.url.ends_with("/branching-model") {
                    json!({})
                } else {
                    repository_json()
                })
            })
        };
        let not_found = "BitbucketRepositoryRemoteNotFoundError";

        // A self-hosted remote in the checkout, then a self-hosted context beside a Cloud remote.
        let self_hosted = LayerInput {
            remote_url,
            ..cloud()
        };
        for (layer, context) in [
            (layer(self_hosted), None),
            (layer(cloud()), Some(context.clone())),
        ] {
            let input = default_branch_input(context);
            let branch = layer.api.get_default_branch(&background(), input).await;
            assert_eq!(branch.unwrap_err().tag(), not_found);
            assert!(layer.urls().is_empty());
        }

        // An explicit repository does not let a self-hosted context reach the Cloud API.
        let explicit = layer(cloud());
        let input = clone_input("proj/repo", Some(context.clone()));
        let urls = explicit
            .api
            .get_repository_clone_urls(&background(), input)
            .await;
        assert_eq!(urls.unwrap_err().tag(), not_found);
        assert!(explicit.urls().is_empty());

        let configured = LayerInput {
            remote_url,
            ..LayerInput::default()
        };
        for (layer, context, repository) in [
            (
                layer(cloud()),
                None,
                "https://api.bitbucket.org/2.0/repositories/pingdotgg/t3code",
            ),
            (
                layer(configured),
                Some(context),
                "https://api.test.local/2.0/repositories/proj/repo",
            ),
        ] {
            let input = default_branch_input(context);
            let branch = layer.api.get_default_branch(&background(), input).await;
            branch.unwrap();
            let mut urls = layer.urls();
            urls.sort();
            assert_eq!(
                urls,
                [
                    repository.to_string(),
                    format!("{repository}/branching-model")
                ]
            );
        }
    }
}
