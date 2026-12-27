#![allow(dead_code)]
//! Port of `packages/source-control-gitlab/src/server/GitLabSourceControlProvider.ts`.
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::future::Future;
use std::sync::{Arc, LazyLock};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::forge::source_control_core::server_discovery::{
    ProviderAuthInput, SourceControlAuthProbeInput, SourceControlCliDiscoverySpec,
    SourceControlProviderAuth, SourceControlProviderAuthStatus,
    SourceControlUnknownRemoteRefinementInput, combined_auth_output, first_safe_auth_line,
    match_first, parse_cli_host, provider_auth,
};
use crate::forge::source_control_core::shared_definition::http_url::{
    parse_git_remote_host, unknown_remote_provider as unknown_host_provider,
};
use crate::forge::source_control_gitlab::server_git_lab_auth_status::{
    find_authenticated_git_lab_host, parse_git_lab_auth_status_hosts,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::{
    ExecuteInput, GitLabCli, default_host, encode_uri_component, has_environment_token, host_of,
    without_environment_token,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::namespace_id::CreateMergeRequestInput;
use crate::forge::source_control_gitlab::server_git_lab_cli::{
    GitLabCliError, GitLabMergeRequestSummary, GitLabRepositoryCloneUrls,
};
use crate::server_git_lab_change_request_template::{ExecuteGit, detect};
use crate::server_source_control_host::SourceControlHost;
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    HeadBranchProbeInput, HeadBranchProbeResult, ListChangeRequestsInput,
    ReadChangeRequestTemplateInput, RepositoryIdentity, SourceControlLinkSubject,
    SourceControlProvider, SourceControlProviderContext, SourceControlProviderError,
    SourceControlProviderInfo, SourceControlRepositoryCloneUrls, explained_error_cause,
    source_branch, source_control_ref_from_input, transport_safe_source_control_error_value,
};

const KIND: &str = "gitlab";

#[derive(Deserialize)]
struct LinkSubject {
    title: String,
    /// `NullOr`, not optional: the key must be there.
    #[serde(deserialize_with = "nullable")]
    description: Option<String>,
}

fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(deserializer)
}

fn decode_link_subject(json: &str) -> Result<LinkSubject, serde_json::Error> {
    serde_json::from_str(json)
}

fn to_change_request(summary: GitLabMergeRequestSummary) -> ChangeRequest {
    ChangeRequest {
        provider: KIND.to_owned(),
        // GitLab numbers merge requests from 1.
        number: summary.number.unsigned_abs(),
        title: summary.title,
        url: summary.url,
        base_ref_name: summary.base_ref_name,
        head_ref_name: summary.head_ref_name,
        head_sha: summary.head_sha,
        state: summary.state.unwrap_or_else(|| "open".to_owned()),
        is_draft: summary.is_draft.filter(|draft| *draft),
        closed_at: Some(summary.closed_at.flatten()),
        merged_at: Some(summary.merged_at.flatten()),
        updated_at: summary.updated_at.flatten(),
        is_cross_repository: summary.is_cross_repository,
        head_repository_name_with_owner: summary.head_repository_name_with_owner,
        head_repository_owner_login: summary.head_repository_owner_login,
    }
}

fn pattern(source: &str) -> Option<Regex> {
    Regex::new(source).ok()
}

static ACCOUNT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)Logged in to .* as\s+([^\s(]+)",
        r"(?i)Logged in to .* account\s+([^\s(]+)",
        r"(?i)account:\s*([^\s(]+)",
    ]
    .into_iter()
    .filter_map(pattern)
    .collect()
});

fn parse_git_lab_auth(input: &SourceControlAuthProbeInput) -> SourceControlProviderAuth {
    let output = combined_auth_output(input);
    let authenticated_host =
        find_authenticated_git_lab_host(&parse_git_lab_auth_status_hosts(&output));
    let account = authenticated_host
        .as_ref()
        .and_then(|host| host.account.clone())
        .or_else(|| match_first(&output, &ACCOUNT_PATTERNS.iter().collect::<Vec<_>>()));
    let host = authenticated_host
        .map(|host| host.host)
        .or_else(|| parse_cli_host(&output));

    if let Some(account) = account.filter(|account| !account.is_empty()) {
        return provider_auth(ProviderAuthInput {
            account: Some(&account),
            host: host.as_deref(),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Authenticated)
        });
    }

    let (status, fallback) = if input.exit_code.as_i64() != Some(0) {
        (
            SourceControlProviderAuthStatus::Unauthenticated,
            "Run `glab auth login` to authenticate GitLab CLI.",
        )
    } else {
        (
            SourceControlProviderAuthStatus::Unknown,
            "GitLab CLI auth status could not be parsed.",
        )
    };
    let detail = first_safe_auth_line(&output).unwrap_or_else(|| fallback.to_owned());
    provider_auth(ProviderAuthInput {
        host: host.as_deref(),
        detail: Some(&detail),
        ..ProviderAuthInput::new(status)
    })
}

static GITLAB_HOST_NOT_LOGGED_IN_PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(
        r"(?i)\bnot (?:been )?authenticated with glab\b|\bno gitlab instances? ha(?:s|ve) been authenticated\b",
    )
});

/// `Some(None)` is the TS `null`, `None` its `undefined`.
fn refine_unknown_git_lab_remote(
    input: SourceControlUnknownRemoteRefinementInput<'_>,
) -> Option<Option<SourceControlProviderInfo>> {
    let host = input.context.provider.name.to_lowercase();
    let output = combined_auth_output(&input.auth);
    let authenticated = parse_git_lab_auth_status_hosts(&output)
        .iter()
        .any(|entry| entry.account.is_some() && entry.host == host);

    if !authenticated {
        return GITLAB_HOST_NOT_LOGGED_IN_PATTERN
            .as_ref()
            .is_some_and(|regex| regex.is_match(&output))
            .then_some(None);
    }

    Some(Some(SourceControlProviderInfo {
        kind: KIND.to_owned(),
        name: "GitLab Self-Hosted".to_owned(),
        base_url: input.context.provider.base_url.clone(),
    }))
}

/// The caller refines only an identity no host recognised, so its remote is on an unknown host.
fn unknown_remote_provider(remote_url: &str) -> Option<SourceControlProviderInfo> {
    parse_git_remote_host(remote_url).map(|remote| unknown_host_provider(&remote))
}

/// A glab login confirms a self-hosted GitLab whose hostname does not identify its provider.
pub async fn refine_repository_identity<E, F>(
    identity: RepositoryIdentity,
    resolve_context: impl FnOnce(String, SourceControlProviderContext) -> F,
) -> Result<RepositoryIdentity, E>
where
    F: Future<Output = Result<Option<SourceControlProviderContext>, E>>,
{
    let Some(root_path) = identity.root_path.clone().filter(|path| !path.is_empty()) else {
        return Ok(identity);
    };
    if identity
        .provider
        .as_deref()
        .is_some_and(|provider| provider != "unknown")
    {
        return Ok(identity);
    }
    let Some(provider) = unknown_remote_provider(&identity.locator.remote_url) else {
        return Ok(identity);
    };
    let context = SourceControlProviderContext {
        provider,
        remote_name: identity.locator.remote_name.clone(),
        remote_url: identity.locator.remote_url.clone(),
        requested_host: None,
    };
    let context = resolve_context(root_path, context).await?;
    Ok(match context {
        Some(context) if context.provider.kind == KIND => RepositoryIdentity {
            provider: Some(KIND.to_owned()),
            ..identity
        },
        _ => identity,
    })
}

static AUTHORITY: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"(?i)^[a-z][a-z0-9+.-]*://([^/]+)"));
static SCP_USER: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"^[^@:/]+@"));

/// glab host matching requires the remote's exact spelling.
fn remote_refinement_args(context: &SourceControlProviderContext) -> Vec<String> {
    let name = &context.provider.name;
    let remote_url = js_trim(&context.remote_url);
    let authority = AUTHORITY
        .as_ref()
        .and_then(|regex| regex.captures(remote_url))
        .and_then(|captures| captures.get(1));
    let remote_host = match authority {
        Some(authority) => {
            let authority = authority.as_str();
            authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host)
                .to_owned()
        }
        None => SCP_USER.as_ref().map_or_else(
            || remote_url.to_owned(),
            |regex| regex.replace(remote_url, "").into_owned(),
        ),
    };
    let host = if remote_host.to_lowercase().starts_with(&name.to_lowercase()) {
        remote_host.chars().take(name.chars().count()).collect()
    } else {
        name.clone()
    };
    ["auth", "status", "--hostname", &host]
        .map(str::to_owned)
        .to_vec()
}

/// `discovery`.
pub fn discovery() -> SourceControlCliDiscoverySpec {
    let strings = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    SourceControlCliDiscoverySpec {
        kind: KIND.to_owned(),
        label: "GitLab".to_owned(),
        executable: "glab".to_owned(),
        version_args: strings(&["--version"]),
        // Without --all, glab 1.79+ checks only the current host unless that is gitlab.com; older
        // glab lists every host and rejects --all. --all waits on every host, so ask it only after
        // the current host reports signed out.
        auth_args: strings(&["auth", "status"]),
        // A probe that names no host covers every host glab has a login for, so it runs without
        // the environment token; the default host is asked with it last, by name.
        auth_retry_args: Some(Arc::new(|environment| {
            let mut retries = vec![["auth", "status", "--all"].map(str::to_owned).to_vec()];
            if has_environment_token(environment) {
                let host = default_host(environment);
                retries.push(
                    ["auth", "status", "--hostname", &host]
                        .map(str::to_owned)
                        .to_vec(),
                );
            }
            retries
        })),
        probe_env: Some(Arc::new(|args, environment| {
            let named = args.iter().position(|arg| arg == "--hostname");
            let is_default = named.is_some_and(|named| {
                let host = args.get(named + 1).map_or("", String::as_str);
                host_of(host) == default_host(environment)
            });
            if is_default {
                Default::default()
            } else {
                without_environment_token()
                    .into_iter()
                    .filter_map(|(name, value)| Some((name, value?)))
                    .collect()
            }
        })),
        remote_refinement_args: Some(Arc::new(remote_refinement_args)),
        probe_timeout_ms: None,
        parse_auth: Arc::new(parse_git_lab_auth),
        refine_unknown_remote: Some(Arc::new(refine_unknown_git_lab_remote)),
        install_hint: "Install the GitLab command-line tool (`glab`) from https://gitlab.com/gitlab-org/cli or your package manager (for example `brew install glab`).".to_owned(),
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
    error: &GitLabCliError,
) -> SourceControlProviderError {
    let (reference, repository) = match subject {
        Subject::None => (None, None),
        Subject::Reference(reference) => (Some(reference), None),
        Subject::Repository(repository) => (None, Some(repository)),
    };
    SourceControlProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        cwd: cwd.to_owned(),
        command: Some("glab".to_owned()),
        repository: repository.map(transport_safe_source_control_error_value),
        reference: reference.map(transport_safe_source_control_error_value),
        detail: error.detail(),
        cause: Some(explained_error_cause(
            error.tag(),
            &error.message(),
            error.cause().map(Value::from).as_ref(),
            error.user_facing_detail(),
        )),
    }
}

fn link_error(operation: &str, cwd: &str, cause: String) -> SourceControlProviderError {
    SourceControlProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        cwd: cwd.to_owned(),
        command: None,
        repository: None,
        reference: None,
        detail: "The linked subject could not be read.".to_owned(),
        cause: Some(cause),
    }
}

/// What the trait hands `refine_repository_identity`; its own alias is private.
type ResolveContext = dyn Fn(
        &str,
        &SourceControlProviderContext,
    ) -> BoxFuture<
        'static,
        Result<Option<SourceControlProviderContext>, SourceControlProviderError>,
    > + Send
    + Sync;

static LINK_PATH: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^/(.+)/-/(merge_requests|issues)/([1-9][0-9]*)(?:/.*)?$"));

struct HostGit(Arc<dyn SourceControlHost>);

impl ExecuteGit for HostGit {
    async fn execute(
        &self,
        operation: &str,
        cwd: &str,
        args: &[&str],
        max_output_bytes: usize,
        append_truncation_marker: bool,
    ) -> Option<(String, bool)> {
        let output = self.0.execute(
            operation.to_owned(),
            cwd.to_owned(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            Some(max_output_bytes),
            Some(append_truncation_marker),
        );
        let output = output.await.ok()?;
        Some((output.stdout, output.stdout_truncated))
    }
}

pub struct GitLabSourceControlProvider {
    gitlab: Arc<GitLabCli>,
    host: Arc<dyn SourceControlHost>,
}

/// `make`.
pub fn make(
    gitlab: Arc<GitLabCli>,
    host: Arc<dyn SourceControlHost>,
) -> GitLabSourceControlProvider {
    GitLabSourceControlProvider { gitlab, host }
}

async fn read_link_subject(
    gitlab: Arc<GitLabCli>,
    cwd: String,
    host: String,
    endpoint: String,
) -> Result<SourceControlLinkSubject, SourceControlProviderError> {
    let input = ExecuteInput {
        cwd: cwd.clone(),
        caller_named_host: Some(host.clone()),
        args: vec!["api".to_owned(), "--hostname".to_owned(), host, endpoint],
        timeout_ms: Some(3_000),
        max_output_bytes: Some(32_000),
        ..ExecuteInput::default()
    };
    let result = gitlab
        .execute(input)
        .await
        .map_err(|cause| link_error("resolveLink", &cwd, cause.message()))?;
    let subject = decode_link_subject(&result.stdout).map_err(|cause| {
        let cause = json!({ "_tag": "SchemaError", "message": cause.to_string() });
        link_error("resolveLink.decode", &cwd, cause.to_string())
    })?;
    Ok(SourceControlLinkSubject {
        title: subject.title,
        body: subject.description,
    })
}

fn to_clone_urls(urls: GitLabRepositoryCloneUrls) -> SourceControlRepositoryCloneUrls {
    SourceControlRepositoryCloneUrls {
        name_with_owner: urls.name_with_owner,
        url: urls.url,
        ssh_url: urls.ssh_url,
    }
}

impl SourceControlProvider for GitLabSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    /// GitLab lists fork merge requests by source branch with no owner filter, so read a full page
    /// once per branch. The first selector wins: GitManager puts `owner:branch` first for a fork
    /// head, which tells the list to name fork source projects.
    fn head_branch_probe(&self, input: HeadBranchProbeInput) -> Option<HeadBranchProbeResult> {
        let mut by_branch: Vec<(String, String)> = Vec::new();
        for selector in input.head_selectors {
            let branch = source_branch(&selector, None);
            if !by_branch.iter().any(|(seen, _)| *seen == branch) {
                by_branch.push((branch, selector));
            }
        }
        Some(HeadBranchProbeResult {
            head_selectors: by_branch
                .into_iter()
                .map(|(_, selector)| selector)
                .collect(),
            limit: 100,
        })
    }

    fn read_change_request_template(
        &self,
        input: ReadChangeRequestTemplateInput,
    ) -> Option<BoxFuture<'static, Option<String>>> {
        let git = HostGit(Arc::clone(&self.host));
        Some(Box::pin(async move {
            detect(&input.cwd, &input.treeish, &git).await
        }))
    }

    fn refine_repository_identity(
        &self,
        identity: RepositoryIdentity,
        resolve_context: Arc<ResolveContext>,
    ) -> BoxFuture<'static, Result<RepositoryIdentity, SourceControlProviderError>> {
        Box::pin(refine_repository_identity(identity, move |cwd, context| {
            resolve_context(&cwd, &context)
        }))
    }

    fn resolve_link(
        &self,
        cwd: &str,
        url: &reqwest::Url,
    ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
    {
        // Automatic enrichment must not send ambient CLI credentials to a host from message text.
        let host = url.host_str().filter(|host| *host == "gitlab.com")?;
        if url.port().is_some() {
            return None;
        }
        let found = LINK_PATH.as_ref()?.captures(url.path())?;
        let endpoint = format!(
            "projects/{}/{}/{}",
            encode_uri_component(found.get(1)?.as_str()),
            found.get(2)?.as_str(),
            found.get(3)?.as_str()
        );
        Some(Box::pin(read_link_subject(
            Arc::clone(&self.gitlab),
            cwd.to_owned(),
            host.to_owned(),
            endpoint,
        )))
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> BoxFuture<'static, Result<Vec<ChangeRequest>, SourceControlProviderError>> {
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            let (cwd, head_selector) = (&input.cwd, &input.head_selector);
            let source = source_control_ref_from_input(head_selector, input.source.as_ref());
            gitlab
                .list_merge_requests(
                    cwd,
                    head_selector,
                    source.as_ref(),
                    &input.state,
                    input.limit,
                )
                .await
                .map(|items| items.into_iter().map(to_change_request).collect())
                .map_err(|error| {
                    let subject = Subject::Reference(head_selector);
                    provider_error("listChangeRequests", cwd, subject, &error)
                })
        })
    }

    fn get_change_request(
        &self,
        input: GetChangeRequestInput,
    ) -> BoxFuture<'static, Result<ChangeRequest, SourceControlProviderError>> {
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            gitlab
                .get_merge_request(&input.cwd, &input.reference)
                .await
                .map(to_change_request)
                .map_err(|error| {
                    let subject = Subject::Reference(&input.reference);
                    provider_error("getChangeRequest", &input.cwd, subject, &error)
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
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
            gitlab
                .create_merge_request(CreateMergeRequestInput {
                    cwd: input.cwd.clone(),
                    base_branch: input.base_ref_name,
                    head_selector: input.head_selector.clone(),
                    source,
                    target: input.target,
                    title: input.title,
                    body_file: input.body_file,
                    draft: input.draft.filter(|draft| *draft),
                })
                .await
                .map_err(|error| {
                    let subject = Subject::Reference(&input.head_selector);
                    provider_error("createChangeRequest", &input.cwd, subject, &error)
                })
        })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            gitlab
                .get_repository_clone_urls(&input.cwd, &input.repository)
                .await
                .map(to_clone_urls)
                .map_err(|error| {
                    let subject = Subject::Repository(&input.repository);
                    provider_error("getRepositoryCloneUrls", &input.cwd, subject, &error)
                })
        })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> BoxFuture<'static, Result<SourceControlRepositoryCloneUrls, SourceControlProviderError>>
    {
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            gitlab
                .create_repository(&input.cwd, &input.repository, &input.visibility)
                .await
                .map(to_clone_urls)
                .map_err(|error| {
                    let subject = Subject::Repository(&input.repository);
                    provider_error("createRepository", &input.cwd, subject, &error)
                })
        })
    }

    fn get_default_branch(
        &self,
        input: GetDefaultBranchInput,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>> {
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            gitlab
                .get_default_branch(&input.cwd)
                .await
                .map_err(|error| {
                    provider_error("getDefaultBranch", &input.cwd, Subject::None, &error)
                })
        })
    }

    fn checkout_change_request(
        &self,
        input: CheckoutChangeRequestInput,
    ) -> BoxFuture<'static, Result<(), SourceControlProviderError>> {
        let gitlab = Arc::clone(&self.gitlab);
        Box::pin(async move {
            gitlab
                .checkout_merge_request(&input.cwd, &input.reference)
                .await
                .map_err(|error| {
                    let subject = Subject::Reference(&input.reference);
                    provider_error("checkoutChangeRequest", &input.cwd, subject, &error)
                })
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod git_tests;
