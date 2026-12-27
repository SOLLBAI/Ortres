#![allow(dead_code)]
//! Port of `packages/source-control-azure-devops/src/server/AzureDevOpsSourceControlProvider.ts`.
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::forge::source_control_azure_devops::server_azure_dev_ops_change_request_template::{
    ExecuteGit, ExecuteGitResult, detect,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    AzureDevOpsCli, CreatePullRequestInput,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::{
    AzureDevOpsCliError, AzureDevOpsRepositoryCloneUrls,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_pull_requests::NormalizedAzureDevOpsPullRequestRecord;
use crate::forge::source_control_core::server_discovery::{
    ProviderAuthInput, SourceControlAuthProbeInput, SourceControlCliDiscoverySpec,
    SourceControlProviderAuth, SourceControlProviderAuthStatus, combined_auth_output,
    first_safe_auth_line, provider_auth,
};
use crate::server_source_control_host::{SourceControlGitRemoteBranch, SourceControlHost};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    HeadBranchProbeInput, HeadBranchProbeResult, ListChangeRequestsInput,
    ReadChangeRequestTemplateInput, SourceControlProvider, SourceControlProviderContext,
    SourceControlProviderError, SourceControlRepositoryCloneUrls, error_cause, source_control_ref_from_input,
    transport_safe_source_control_error_value,
};

const KIND: &str = "azure-devops";
const HOST: &str = "dev.azure.com";

fn parse_azure_auth(input: &SourceControlAuthProbeInput) -> SourceControlProviderAuth {
    if input.exit_code.as_i64() != Some(0) {
        let detail = first_safe_auth_line(&combined_auth_output(input))
            .unwrap_or_else(|| "Run `az login` to authenticate Azure CLI.".to_owned());
        return provider_auth(ProviderAuthInput {
            detail: Some(&detail),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unauthenticated)
        });
    }
    let account = js_trim(js_trim(&input.stdout).split('\n').next().unwrap_or(""));
    if !account.is_empty() {
        return provider_auth(ProviderAuthInput {
            account: Some(account),
            host: Some(HOST),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Authenticated)
        });
    }
    provider_auth(ProviderAuthInput {
        host: Some(HOST),
        detail: Some("Azure CLI account status could not be parsed."),
        ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unknown)
    })
}

/// `discovery`.
pub fn discovery() -> SourceControlCliDiscoverySpec {
    let strings = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    SourceControlCliDiscoverySpec {
        kind: KIND.to_owned(),
        label: "Azure DevOps".to_owned(),
        executable: "az".to_owned(),
        version_args: strings(&["--version"]),
        auth_args: strings(&["account", "show", "--query", "user.name", "-o", "tsv"]),
        auth_retry_args: None,
        probe_env: None,
        remote_refinement_args: None,
        // `az --version` starts Python and takes ~6s on Windows, exceeding the default probe timeout.
        probe_timeout_ms: Some(20_000),
        parse_auth: Arc::new(parse_azure_auth),
        refine_unknown_remote: None,
        install_hint: "Install the Azure command-line tools (`az`), then enable Azure DevOps support with `az extension add --name azure-devops`.".to_owned(),
    }
}

/// `decodeURIComponent`; `None` where it throws.
fn decode_uri_component(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        decoded.push(u8::try_from(high * 16 + low).ok()?);
    }
    String::from_utf8(decoded).ok()
}

/// The repository name a remote ends in; `az` takes it decoded and finds org and project itself.
/// Azure clone URLs carry no `.git` suffix, so a trailing `.git` is part of the name.
fn repository_name_from_remote(remote_url: &str) -> Option<String> {
    let remote_url = js_trim(remote_url);
    let path = reqwest::Url::parse(remote_url)
        .map_or_else(|_| remote_url.to_owned(), |url| url.path().to_owned());
    let encoded = path.trim_end_matches('/').rsplit(['/', ':']).next()?;
    if encoded.is_empty() {
        return None;
    }
    let name = decode_uri_component(encoded).unwrap_or_else(|| encoded.to_owned());
    // `az` replaces any argument value starting with `@` by the contents of that local file.
    (!name.starts_with('@')).then_some(name)
}

/// The remote T3 selected, which scopes `az` instead of the checkout's primary remote.
fn remote_of(context: Option<&SourceControlProviderContext>) -> Option<String> {
    context.map(|context| context.remote_url.clone())
}

fn to_change_request(summary: NormalizedAzureDevOpsPullRequestRecord) -> ChangeRequest {
    ChangeRequest {
        provider: KIND.to_owned(),
        // Azure numbers pull requests from 1.
        number: summary.number.unsigned_abs(),
        title: summary.title,
        url: summary.url,
        base_ref_name: summary.base_ref_name,
        head_ref_name: summary.head_ref_name,
        head_sha: summary.head_sha,
        state: summary.state,
        is_draft: summary.is_draft.then_some(true),
        closed_at: Some(summary.closed_at),
        merged_at: Some(summary.merged_at),
        updated_at: summary.updated_at,
        is_cross_repository: Some(summary.is_cross_repository),
        head_repository_name_with_owner: None,
        head_repository_owner_login: None,
    }
}

fn to_clone_urls(urls: AzureDevOpsRepositoryCloneUrls) -> SourceControlRepositoryCloneUrls {
    SourceControlRepositoryCloneUrls {
        name_with_owner: urls.name_with_owner,
        url: urls.url,
        ssh_url: urls.ssh_url,
    }
}

/// What a `SourceControlProviderError` names besides the failed operation.
enum Subject<'a> {
    None,
    Reference(&'a str),
    Repository(&'a str),
}

fn provider_error(
    operation: &str,
    cwd: &str,
    subject: Subject<'_>,
    detail: String,
) -> SourceControlProviderError {
    let (reference, repository) = match subject {
        Subject::None => (None, None),
        Subject::Reference(value) => (Some(value), None),
        Subject::Repository(value) => (None, Some(value)),
    };
    SourceControlProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        cwd: cwd.to_owned(),
        command: None,
        repository: repository.map(transport_safe_source_control_error_value),
        reference: reference.map(transport_safe_source_control_error_value),
        detail,
        cause: None,
    }
}

fn command_of(error: &AzureDevOpsCliError) -> &str {
    match error {
        AzureDevOpsCliError::Unavailable(error) => &error.context.command,
        AzureDevOpsCliError::Authentication(error) => &error.context.command,
        AzureDevOpsCliError::RateLimit(error) => &error.context.command,
        AzureDevOpsCliError::NotFound(error) => &error.context.command,
        AzureDevOpsCliError::CommandFailed(error) => &error.context.command,
        AzureDevOpsCliError::PullRequestListDecode(error) => &error.context.command,
        AzureDevOpsCliError::PullRequestDecode(error) => &error.context.command,
        AzureDevOpsCliError::RepositoryDecode(error) => &error.context.command,
    }
}

fn azure_error(
    operation: &str,
    cwd: &str,
    subject: Subject<'_>,
    error: &AzureDevOpsCliError,
) -> SourceControlProviderError {
    SourceControlProviderError {
        command: Some(command_of(error).to_owned()),
        cause: Some(error_cause(
            error.tag(),
            &error.message(),
            error.cause().map(Value::from).as_ref(),
        )),
        ..provider_error(operation, cwd, subject, error.detail())
    }
}

/// The host reports a git failure as the encoded `GitCommandError`.
fn git_error(
    operation: &str,
    cwd: &str,
    reference: &str,
    error: &Value,
) -> SourceControlProviderError {
    let text = |field: &str| error.get(field).and_then(Value::as_str).map(str::to_owned);
    SourceControlProviderError {
        command: text("command"),
        cause: Some(error.to_string()),
        ..provider_error(
            operation,
            cwd,
            Subject::Reference(reference),
            text("detail").unwrap_or_default(),
        )
    }
}

fn execute_git(host: Arc<dyn SourceControlHost>) -> ExecuteGit {
    Arc::new(move |input| {
        let host = host.clone();
        Box::pin(async move {
            host.execute(
                input.operation.to_owned(),
                input.cwd,
                input.args,
                Some(input.max_output_bytes),
                Some(input.append_truncation_marker),
            )
            .await
            .map(|output| ExecuteGitResult {
                stdout: output.stdout,
                stdout_truncated: output.stdout_truncated,
            })
            .map_err(|error| error.to_string())
        })
    })
}

pub struct AzureDevOpsSourceControlProvider {
    azure: Arc<AzureDevOpsCli>,
    host: Arc<dyn SourceControlHost>,
}

/// `make`.
pub fn make(
    azure: Arc<AzureDevOpsCli>,
    host: Arc<dyn SourceControlHost>,
) -> AzureDevOpsSourceControlProvider {
    AzureDevOpsSourceControlProvider { azure, host }
}

impl SourceControlProvider for AzureDevOpsSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    /// Azure lists fork pull requests by source branch with no owner filter, so read a full page.
    fn head_branch_probe(&self, input: HeadBranchProbeInput) -> Option<HeadBranchProbeResult> {
        Some(HeadBranchProbeResult {
            head_selectors: input
                .head_selectors
                .into_iter()
                .filter(|selector| !selector.contains(':'))
                .collect(),
            limit: 100,
        })
    }

    fn read_change_request_template(
        &self,
        input: ReadChangeRequestTemplateInput,
    ) -> Option<BoxFuture<'static, Option<String>>> {
        let host = self.host.clone();
        Some(Box::pin(async move {
            let cwd = input.cwd;
            // Azure uses the repository default branch even when the PR targets another branch.
            let remote_name = host.resolve_primary_remote_name(cwd.clone()).await.ok()?;
            let default_ref = host
                .execute(
                    "AzureDevOpsSourceControlProvider.resolveDefaultBranch".to_owned(),
                    cwd.clone(),
                    vec![
                        "symbolic-ref".to_owned(),
                        format!("refs/remotes/{remote_name}/HEAD"),
                    ],
                    None,
                    None,
                )
                .await
                .ok()?;
            let git = execute_git(host);
            detect(&cwd, js_trim(&default_ref.stdout), &git).await
        }))
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>> {
        let azure = self.azure.clone();
        Box::pin(async move {
            let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
            azure
                .list_pull_requests(
                    &input.cwd,
                    &input.head_selector,
                    source.as_ref(),
                    &input.state,
                    input
                        .limit
                        .map(|limit| u64::try_from(limit).unwrap_or(u64::MAX)),
                    remote_of(input.context.as_ref()),
                )
                .await
                .map(|items| items.into_iter().map(to_change_request).collect())
                .map_err(|error| {
                    let subject = Subject::Reference(&input.head_selector);
                    azure_error("listChangeRequests", &input.cwd, subject, &error)
                })
        })
    }

    fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>> {
        let azure = self.azure.clone();
        Box::pin(async move {
            let remote_url = remote_of(input.context.as_ref());
            azure
                .get_pull_request(&input.cwd, &input.reference, remote_url)
                .await
                .map(to_change_request)
                .map_err(|error| {
                    let subject = Subject::Reference(&input.reference);
                    azure_error("getChangeRequest", &input.cwd, subject, &error)
                })
        })
    }

    fn creates_draft_change_requests(&self) -> bool {
        true
    }

    fn create_change_request(
        &self,
        input: CreateChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        let azure = self.azure.clone();
        Box::pin(async move {
            let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
            azure
                .create_pull_request(CreatePullRequestInput {
                    cwd: input.cwd.clone(),
                    base_branch: input.base_ref_name,
                    head_selector: input.head_selector.clone(),
                    source,
                    target: input.target,
                    title: input.title,
                    body_file: input.body_file,
                    draft: input.draft.filter(|draft| *draft),
                    remote_url: remote_of(input.context.as_ref()),
                })
                .await
                .map_err(|error| {
                    let subject = Subject::Reference(&input.head_selector);
                    azure_error("createChangeRequest", &input.cwd, subject, &error)
                })
        })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        let azure = self.azure.clone();
        Box::pin(async move {
            let remote_url = remote_of(input.context.as_ref());
            azure
                .get_repository_clone_urls(&input.cwd, &input.repository, remote_url)
                .await
                .map(to_clone_urls)
                .map_err(|error| {
                    let subject = Subject::Repository(&input.repository);
                    azure_error("getRepositoryCloneUrls", &input.cwd, subject, &error)
                })
        })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        let azure = self.azure.clone();
        Box::pin(async move {
            azure
                .create_repository(&input.cwd, &input.repository)
                .await
                .map(to_clone_urls)
                .map_err(|error| {
                    let subject = Subject::Repository(&input.repository);
                    azure_error("createRepository", &input.cwd, subject, &error)
                })
        })
    }

    fn get_default_branch(
        &self,
        input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        let azure = self.azure.clone();
        Box::pin(async move {
            let Some(remote_url) = remote_of(input.context.as_ref()) else {
                return Ok(None);
            };
            let Some(repository) = repository_name_from_remote(&remote_url) else {
                return Ok(None);
            };
            azure
                .get_default_branch(&input.cwd, &repository, Some(remote_url))
                .await
                .map_err(|error| azure_error("getDefaultBranch", &input.cwd, Subject::None, &error))
        })
    }

    /// `az repos pr checkout` ignores git failures: in a single-branch clone its checkout fails
    /// and its pull then merges the pull request into the current branch.
    fn checkout_change_request(
        &self,
        input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        const OPERATION: &str = "checkoutChangeRequest";
        let (azure, host) = (self.azure.clone(), self.host.clone());
        Box::pin(async move {
            let (cwd, reference) = (&input.cwd, &input.reference);
            let git_failed = |error: Value| git_error(OPERATION, cwd, reference, &error);
            let pull_request = azure
                .get_pull_request(cwd, reference, remote_of(input.context.as_ref()))
                .await
                .map_err(|error| {
                    azure_error(OPERATION, cwd, Subject::Reference(reference), &error)
                })?;
            if pull_request.is_cross_repository {
                return Err(provider_error(
                    OPERATION,
                    cwd,
                    Subject::Reference(reference),
                    "Checking out an Azure DevOps pull request from a fork is not supported."
                        .to_owned(),
                ));
            }
            let branch = pull_request.head_ref_name;
            let remote_branch = SourceControlGitRemoteBranch {
                cwd: cwd.clone(),
                remote_name: input.context.as_ref().map_or_else(
                    || "origin".to_owned(),
                    |context| context.remote_name.clone(),
                ),
                remote_branch: branch.clone(),
            };
            let local_branches = host
                .list_local_branch_names(cwd.clone())
                .await
                .map_err(git_failed)?;
            // An existing branch is only switched to; the caller advances it without losing commits.
            if local_branches.contains(&branch) {
                host.fetch_remote_tracking_branch(remote_branch).await
            } else {
                host.fetch_remote_branch(remote_branch, branch.clone())
                    .await
            }
            .map_err(git_failed)?;
            host.switch_ref(json!({ "cwd": cwd, "refName": branch }))
                .await
                .map_err(git_failed)?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "server_azure_dev_ops_source_control_provider_tests.rs"]
mod tests;
