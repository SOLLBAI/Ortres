//! `GitHubSourceControlProvider.ts`, lines 819-1293: the signed-in login, checkout, and the
//! provider itself.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::git_remote::normalize_git_remote_url;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::git_hub_failure::{
    GitHubFailure, HeadQuery, Inner, PULL_REQUEST_NOT_FOUND, context_host, decode_repository,
    decode_viewer_login, failure, failure_because, pull_request_checkout_branch_name,
    refine_repository_identity, request_context,
};
use super::{decode_link_subject, host_of, to_change_request};
use crate::forge::source_control_github::server_git_hub_change_request_template::{
    ExecuteGit, detect,
};
use crate::forge::source_control_github::server_git_hub_graph_ql_client::GitHubGraphQlClient;
use crate::forge::source_control_github::server_git_hub_repository_resolution::{
    FetchRemote, GitHubRepositoryLocator, PullRequestReference, ResolveGitHubRepositoryInput,
    git_hub_api_host_for_remote, parse_fetch_remotes, parse_git_hub_repository_selector,
    parse_pull_request_reference, resolve_git_hub_repository,
};
use crate::forge::source_control_github::server_git_hub_rest::{GitHubRest, GitHubRestInput};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::server_source_control_host::{SourceControlGitRemoteBranch, SourceControlHost};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    HeadBranchProbeInput, HeadBranchProbeResult, ListChangeRequestsInput,
    ReadChangeRequestTemplateInput, RepositoryIdentity, SourceControlLinkSubject,
    SourceControlProvider, SourceControlProviderContext, SourceControlProviderError,
    SourceControlRepositoryCloneUrls, repository_not_found_detail,
    transport_safe_source_control_error_value,
};
use crate::vcs_status::local::userless_scp_host;

static LINK_PATH: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^/([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)/(?:pull|issues)/([1-9][0-9]*)(?:/.*)?$").ok()
});
static SCP_SSH_REMOTE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+@[^:/]+:").ok());

/// `isSshRemoteUrl`.
fn is_ssh_remote_url(remote_url: &str) -> bool {
    let trimmed = js_trim(remote_url);
    SCP_SSH_REMOTE
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(trimmed))
        || trimmed.to_lowercase().starts_with("ssh://")
        || userless_scp_host(trimmed).is_some()
}

fn execute_git_default<'a, 'b>(
    run: &'a GitRun<'b>,
) -> Pin<Box<dyn Future<Output = Result<GitResult, GitFailure>> + Send + 'a>> {
    Box::pin(execute_git("git", run))
}

/// Keep paths, argv and stderr in the cause; expose only a fixed checkout error to clients.
fn git_failure(cause: impl ToString) -> GitHubFailure {
    failure_because("The pull request could not be checked out with git.", cause)
}

#[derive(Default)]
struct Named<'a> {
    reference: Option<&'a str>,
    repository: Option<&'a str>,
}

fn provider_error(
    operation: &str,
    cwd: &str,
    named: Named<'_>,
    error: GitHubFailure,
) -> SourceControlProviderError {
    SourceControlProviderError {
        provider: super::KIND.to_owned(),
        operation: operation.to_owned(),
        cwd: cwd.to_owned(),
        command: None,
        reference: named
            .reference
            .map(transport_safe_source_control_error_value),
        repository: named
            .repository
            .map(transport_safe_source_control_error_value),
        detail: error.detail,
        cause: error.cause,
    }
}

impl Inner {
    async fn read_viewer_login(&self, host: &str) -> Result<String, GitHubFailure> {
        let response = self
            .send(
                GitHubRestInput {
                    host: host.to_owned(),
                    operation: "getViewer".to_owned(),
                    path: "user".to_owned(),
                    allow_reserve: Some(true),
                    ..GitHubRestInput::default()
                },
                PULL_REQUEST_NOT_FOUND,
            )
            .await?;
        decode_viewer_login(&response.body)
    }

    async fn run_git(&self, cwd: &str, operation: &str, args: &[&str]) -> Result<String, Value> {
        let output = self
            .host
            .execute(
                format!("GitHubSourceControlProvider.checkoutPullRequest.{operation}"),
                cwd.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
                None,
                None,
            )
            .await?;
        Ok(output.stdout)
    }

    async fn checkout_pull_request(
        &self,
        input: &CheckoutChangeRequestInput,
    ) -> Result<(), GitHubFailure> {
        let cwd = input.cwd.as_str();
        let context = input.context.as_ref();
        let pull_request = self
            .read_pull_request(cwd, &input.reference, None, context)
            .await?;
        let base = match parse_pull_request_reference(&input.reference) {
            PullRequestReference::Url { locator, .. } => locator,
            _ => self.resolve_repository(cwd, None, context).await?,
        };
        let base_name = format!("{}/{}", base.owner, base.name).to_lowercase();
        let head_name = pull_request.head_repository_name_with_owner.as_deref();
        let is_cross_repository = pull_request
            .is_cross_repository
            .unwrap_or_else(|| head_name.is_some_and(|name| name.to_lowercase() != base_name));
        let head_owner = pull_request
            .head_repository_owner_login
            .as_deref()
            .or_else(|| head_name.and_then(|name| name.split('/').next()));

        let remotes = self
            .git_read(cwd, &["remote", "-v"])
            .await
            .map_err(git_failure)?;
        let remotes = if remotes.exit_code.as_i64() == Some(0) {
            parse_fetch_remotes(&remotes.stdout)
        } else {
            Vec::new()
        };
        // Avoid resetting the default branch; prefix colliding forks and fail if it is unknown.
        let default_branch = if is_cross_repository {
            self.read_repository(&base).await?.default_branch
        } else {
            None
        };
        let local_branch = pull_request_checkout_branch_name(
            &pull_request.head_ref_name,
            head_owner,
            is_cross_repository,
            default_branch.as_deref(),
        );
        let exists = self
            .host
            .list_local_branch_names(cwd.to_owned())
            .await
            .map_err(git_failure)?
            .contains(&local_branch);

        let checkout = Checkout {
            cwd,
            base: &base,
            remotes: &remotes,
            head_name,
            head_owner,
            is_cross_repository,
        };
        let remote_branch = pull_request.head_ref_name.as_str();
        let tracked = async {
            let remote_name = self.head_remote(&checkout).await?;
            let upstream = SourceControlGitRemoteBranch {
                cwd: cwd.to_owned(),
                remote_name,
                remote_branch: remote_branch.to_owned(),
            };
            self.host
                .fetch_remote_tracking_branch(upstream.clone())
                .await
                .map_err(git_failure)?;
            let target = format!("refs/remotes/{}/{remote_branch}", upstream.remote_name);
            Ok::<_, GitHubFailure>((target, upstream))
        };
        let (target, upstream) = match tracked.await {
            Ok((target, upstream)) => (target, Some(upstream)),
            Err(_) => {
                let remote = self.base_remote(&checkout).await?;
                let pull_ref = format!("refs/pull/{}/head", pull_request.number);
                self.run_git(
                    cwd,
                    "fetchPullRef",
                    &["fetch", "--quiet", "--no-tags", "--", &remote, &pull_ref],
                )
                .await
                .map_err(git_failure)?;
                let commit = self
                    .host
                    .resolve_commit(cwd.to_owned(), "FETCH_HEAD".to_owned())
                    .await
                    .map_err(git_failure)?;
                (commit, None)
            }
        };

        if !exists {
            self.host
                .create_branch(cwd.to_owned(), local_branch.clone(), target.clone())
                .await
                .map_err(git_failure)?;
        }
        self.host
            .switch_ref(json!({ "cwd": cwd, "refName": local_branch }))
            .await
            .map_err(git_failure)?;
        if exists {
            let args: [&str; 4] = if input.force == Some(true) {
                ["reset", "--hard", "--quiet", &target]
            } else {
                ["merge", "--ff-only", "--quiet", &target]
            };
            self.run_git(cwd, "sync", &args)
                .await
                .map_err(git_failure)?;
        }
        // Set tracking after sync succeeds so a failed checkout preserves the existing upstream.
        if let Some(upstream) = upstream {
            self.host
                .set_branch_upstream(upstream, local_branch)
                .await
                .map_err(git_failure)?;
        }
        Ok(())
    }

    async fn base_remote(&self, checkout: &Checkout<'_>) -> Result<String, GitHubFailure> {
        let base = checkout.base;
        let known = checkout.remote_for(&format!("{}/{}", base.owner, base.name));
        match known {
            Some(name) => Ok(name),
            None => self
                .host
                .resolve_primary_remote_name(checkout.cwd.to_owned())
                .await
                .map_err(git_failure),
        }
    }

    async fn head_remote(&self, checkout: &Checkout<'_>) -> Result<String, GitHubFailure> {
        if !checkout.is_cross_repository {
            return self.base_remote(checkout).await;
        }
        let Some(head_name) = checkout.head_name else {
            return Err(failure("The fork is gone."));
        };
        if let Some(known) = checkout.remote_for(head_name) {
            return Ok(known);
        }
        let mut parts = head_name.split('/');
        let fork = self
            .read_repository(&GitHubRepositoryLocator {
                host: checkout.base.host.clone(),
                owner: parts.next().unwrap_or_default().to_owned(),
                name: parts.next().unwrap_or_default().to_owned(),
            })
            .await?
            .clone_urls();
        // Git fetches from a remote's first URL; `config --get` returns the last of several, and
        // `git remote -v` applies `insteadOf` rewrites.
        let origin = self
            .run_git(
                checkout.cwd,
                "readOriginUrl",
                &["config", "--get-all", "remote.origin.url"],
            )
            .await
            .ok();
        let is_ssh = origin
            .as_deref()
            .and_then(|stdout| stdout.split('\n').next())
            .is_some_and(is_ssh_remote_url);
        self.host
            .ensure_remote(
                checkout.cwd.to_owned(),
                checkout.head_owner.unwrap_or("fork").to_owned(),
                if is_ssh { fork.ssh_url } else { fork.url },
            )
            .await
            .map_err(git_failure)
    }

    async fn get_repository_clone_urls(
        &self,
        input: &GetRepositoryCloneUrlsInput,
    ) -> Result<SourceControlRepositoryCloneUrls, GitHubFailure> {
        let fallback_host = match &input.host {
            Some(host) => host.clone(),
            None => match self
                .resolve_repository(&input.cwd, None, input.context.as_ref())
                .await
            {
                Ok(locator) => locator.host,
                Err(_) => self
                    .environment
                    .get("GH_HOST")
                    .map_or(super::GITHUB_DOT_COM, String::as_str)
                    .to_owned(),
            },
        }
        .to_lowercase();
        let trimmed = js_trim(&input.repository);
        let bare_name = trimmed
            .len()
            .checked_sub(4)
            .and_then(|end| {
                let suffix = trimmed.get(end..)?;
                suffix.eq_ignore_ascii_case(".git").then(|| &trimmed[..end])
            })
            .unwrap_or(trimmed);
        let locator = match parse_git_hub_repository_selector(&input.repository, &fallback_host) {
            Some(locator) => locator,
            None if !bare_name.is_empty()
                && !bare_name.contains(|c: char| c == '/' || c.is_whitespace()) =>
            {
                GitHubRepositoryLocator {
                    owner: self.read_viewer_login(&fallback_host).await?,
                    name: bare_name.to_owned(),
                    host: fallback_host,
                }
            }
            None => {
                return Err(lookup_failure("Repositories are named owner/name.", None));
            }
        };
        match self.read_repository(&locator).await {
            Ok(repository) => Ok(repository.clone_urls()),
            Err(error) if error.not_found => {
                let name = format!("{}/{}", locator.owner, locator.name);
                Err(lookup_failure(
                    &repository_not_found_detail(&name),
                    error.cause,
                ))
            }
            Err(error) => Err(error),
        }
    }

    async fn create_repository(
        &self,
        input: &CreateRepositoryInput,
    ) -> Result<SourceControlRepositoryCloneUrls, GitHubFailure> {
        let environment_host = self.environment.get("GH_HOST").map(String::as_str);
        let locator = parse_git_hub_repository_selector(
            &input.repository,
            &environment_host
                .unwrap_or(super::GITHUB_DOT_COM)
                .to_lowercase(),
        );
        let viewer = match &locator {
            Some(locator) => Some(self.read_viewer_login(&locator.host).await?),
            None => None,
        };
        let owner = locator
            .as_ref()
            .map(|locator| locator.owner.clone())
            .or_else(|| viewer.clone());
        let name = match &locator {
            Some(locator) => locator.name.clone(),
            None => js_trim(&input.repository).to_owned(),
        };
        let host = match &locator {
            Some(locator) => locator.host.clone(),
            None => environment_host
                .map(|host| js_trim(host).to_lowercase())
                .filter(|host| !host.is_empty())
                .unwrap_or_else(|| super::GITHUB_DOT_COM.to_owned()),
        };
        let is_viewer = match (&viewer, &owner) {
            (Some(viewer), Some(owner)) => viewer.to_lowercase() == owner.to_lowercase(),
            _ => false,
        };
        let path = match &owner {
            Some(owner) if !is_viewer => format!("orgs/{}/repos", encode_uri_component(owner)),
            _ => "user/repos".to_owned(),
        };
        let response = self
            .send(
                GitHubRestInput {
                    host,
                    operation: "createRepository".to_owned(),
                    method: Some(Method::POST),
                    allow_reserve: Some(true),
                    path,
                    body: Some(json!({ "name": name, "private": input.visibility == "private" })),
                    ..GitHubRestInput::default()
                },
                &format!(
                    "No organization named {} that this account can create repositories in.",
                    owner.as_deref().unwrap_or("that")
                ),
            )
            .await?;
        Ok(decode_repository(&response.body)?.clone_urls())
    }

    async fn create_change_request(
        &self,
        input: &CreateChangeRequestInput,
    ) -> Result<(), GitHubFailure> {
        let locator = self
            .resolve_repository(&input.cwd, None, input.context.as_ref())
            .await?;
        let body = tokio::fs::read_to_string(&input.body_file)
            .await
            .map_err(|error| {
                failure_because("The pull request description could not be read.", error)
            })?;
        // Explicitly allow maintainer edits to match gh; the API default is undocumented.
        let mut request = json!({
            "base": input.base_ref_name,
            "head": input.head_selector,
            "title": input.title,
            "body": body,
            "maintainer_can_modify": true,
        });
        if input.draft == Some(true) {
            request["draft"] = json!(true);
        }
        self.send(
            GitHubRestInput {
                host: locator.host,
                operation: "createPullRequest".to_owned(),
                method: Some(Method::POST),
                allow_reserve: Some(true),
                path: format!(
                    "repos/{}/{}/pulls",
                    encode_uri_component(&locator.owner),
                    encode_uri_component(&locator.name)
                ),
                body: Some(request),
                ..GitHubRestInput::default()
            },
            PULL_REQUEST_NOT_FOUND,
        )
        .await?;
        Ok(())
    }

    async fn creates_change_requests_in(
        &self,
        cwd: &str,
        context: &SourceControlProviderContext,
        repository: Option<&str>,
    ) -> bool {
        let host = Url::parse(&context.provider.base_url)
            .ok()
            .and_then(|url| host_of(&url));
        let target = repository.map(str::to_lowercase);
        let is_target = |locator: &GitHubRepositoryLocator| {
            Some(format!("{}/{}", locator.owner, locator.name).to_lowercase()) == target
        };
        let from_environment = parse_git_hub_repository_selector(
            self.environment.get("GH_REPO").map_or("", String::as_str),
            host.as_deref().unwrap_or_default(),
        );
        if let Some(locator) = from_environment {
            let their_host = Url::parse(&format!("https://{}", locator.host))
                .ok()
                .and_then(|url| host_of(&url));
            return host.is_some() && their_host == host && is_target(&locator);
        }
        let (remotes, resolved) = self.read_remotes(cwd).await;
        let found = resolve_git_hub_repository(&ResolveGitHubRepositoryInput {
            remotes: &remotes,
            resolved: &resolved,
            host_hint: host.as_deref(),
            default_host: host.as_deref().unwrap_or(super::GITHUB_DOT_COM),
        });
        found.locator.as_ref().is_none_or(is_target)
    }

    async fn read_link_subject(
        &self,
        cwd: String,
        host: String,
        endpoint: String,
    ) -> Result<SourceControlLinkSubject, SourceControlProviderError> {
        let unreadable = |operation: &str, cause: Value| SourceControlProviderError {
            provider: super::KIND.to_owned(),
            operation: operation.to_owned(),
            cwd: cwd.clone(),
            command: None,
            repository: None,
            reference: None,
            detail: "The linked subject could not be read.".to_owned(),
            cause: Some(cause.to_string()),
        };
        let context = request_context();
        let read = self.rest.rest(
            &context,
            GitHubRestInput {
                host,
                operation: "resolveLink".to_owned(),
                path: endpoint,
                max_response_bytes: Some(1_000_000),
                ..GitHubRestInput::default()
            },
        );
        let response = match tokio::time::timeout(Duration::from_secs(3), read).await {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                let cause = json!({ "_tag": error.tag(), "message": error.message() });
                return Err(unreadable("resolveLink", cause));
            }
            Err(_) => {
                return Err(unreadable("resolveLink", json!({ "_tag": "TimeoutError" })));
            }
        };
        let subject = decode_link_subject(&response.body)
            .map_err(|_| unreadable("resolveLink.decode", json!({ "_tag": "SchemaError" })))?;
        Ok(SourceControlLinkSubject {
            title: subject.title,
            body: subject.body,
        })
    }
}

/// `GitHubRepositoryLookupError`: its detail is one the client may show.
fn lookup_failure(detail: &str, cause: Option<String>) -> GitHubFailure {
    let cause =
        cause.map(|cause| serde_json::from_str::<Value>(&cause).unwrap_or(Value::String(cause)));
    failure_because(
        detail,
        json!({
            "_tag": "GitHubRepositoryLookupError",
            "userFacingDetail": detail,
            "cause": cause,
        }),
    )
}

/// What the checkout knows about the two repositories.
struct Checkout<'a> {
    cwd: &'a str,
    base: &'a GitHubRepositoryLocator,
    remotes: &'a [FetchRemote],
    head_name: Option<&'a str>,
    head_owner: Option<&'a str>,
    is_cross_repository: bool,
}

impl Checkout<'_> {
    /// The remote that fetches `name_with_owner` from the base's host.
    fn remote_for(&self, name_with_owner: &str) -> Option<String> {
        let wanted = name_with_owner.to_lowercase();
        self.remotes
            .iter()
            .find(|remote| {
                let normalized = normalize_git_remote_url(&remote.url);
                let (first, path) = normalized
                    .split_once('/')
                    .unwrap_or((normalized.as_str(), ""));
                let host = git_hub_api_host_for_remote(&remote.url);
                host.as_deref().unwrap_or(first) == self.base.host && path == wanted
            })
            .map(|remote| remote.name.clone())
    }
}

/// `GitHubSourceControlProvider.make`.
pub struct GitHubSourceControlProvider {
    inner: Arc<Inner>,
}

impl GitHubSourceControlProvider {
    /// `environment` is the server's, which may name `GH_REPO` and `GH_HOST`.
    pub fn new(
        rest: GitHubRest,
        graphql: GitHubGraphQlClient,
        host: Arc<dyn SourceControlHost>,
        environment: HashMap<String, String>,
    ) -> Self {
        Self::with_git(rest, graphql, host, environment, execute_git_default)
    }

    /// `execute_git` reads the change request template.
    pub fn with_git(
        rest: GitHubRest,
        graphql: GitHubGraphQlClient,
        host: Arc<dyn SourceControlHost>,
        environment: HashMap<String, String>,
        execute_git: ExecuteGit,
    ) -> Self {
        Self {
            inner: Arc::new(Inner::new(rest, graphql, host, environment, execute_git)),
        }
    }
}

type ProviderFuture<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;
type ResolveContext = dyn Fn(&str, &SourceControlProviderContext) -> ProviderFuture<Option<SourceControlProviderContext>>
    + Send
    + Sync;

impl SourceControlProvider for GitHubSourceControlProvider {
    fn kind(&self) -> &str {
        super::KIND
    }

    fn refine_repository_identity(
        &self,
        identity: RepositoryIdentity,
        resolve_context: Arc<ResolveContext>,
    ) -> ProviderFuture<RepositoryIdentity> {
        Box::pin(refine_repository_identity(identity, resolve_context))
    }

    /// `resolveLink`; `None` for a URL this provider does not read.
    fn resolve_link(
        &self,
        cwd: &str,
        url: &Url,
    ) -> Option<BoxFuture<'static, Result<SourceControlLinkSubject, SourceControlProviderError>>>
    {
        // Automatic enrichment must not send ambient CLI credentials to a host from message text.
        let host = url
            .host_str()
            .filter(|host| *host == super::GITHUB_DOT_COM)?;
        if url.port().is_some() {
            return None;
        }
        let found = LINK_PATH.as_ref()?.captures(url.path())?;
        let endpoint = format!(
            "repos/{}/{}/issues/{}",
            found.get(1)?.as_str(),
            found.get(2)?.as_str(),
            found.get(3)?.as_str()
        );
        let inner = Arc::clone(&self.inner);
        let (cwd, host) = (cwd.to_owned(), host.to_owned());
        Some(Box::pin(async move {
            inner.read_link_subject(cwd, host, endpoint).await
        }))
    }

    fn resolve_remote_web_host(
        &self,
        _cwd: String,
        context: SourceControlProviderContext,
        _resolve_context: Arc<ResolveContext>,
    ) -> ProviderFuture<Option<String>> {
        Box::pin(async move { Ok(git_hub_api_host_for_remote(&context.remote_url)) })
    }

    /// GitHub matches bare heads; read a full page to disambiguate forks by owner. A default
    /// branch collides with most forks, so its owner-qualified lookup has GitHub filter by owner
    /// instead.
    fn head_branch_probe(&self, input: HeadBranchProbeInput) -> Option<HeadBranchProbeResult> {
        let head_selectors = match input.owner_head_selector {
            Some(owned) if !owned.is_empty() => vec![owned],
            _ => input
                .head_selectors
                .into_iter()
                .filter(|selector| !selector.contains(':'))
                .collect(),
        };
        Some(HeadBranchProbeResult {
            head_selectors,
            limit: 100,
        })
    }

    fn read_change_request_template(
        &self,
        input: ReadChangeRequestTemplateInput,
    ) -> Option<BoxFuture<'static, Option<String>>> {
        let execute_git = self.inner.execute_git;
        Some(Box::pin(async move {
            detect(&input.cwd, &input.treeish, execute_git).await
        }))
    }

    /// `createChangeRequest` targets what `resolveRepository` picks: GH_REPO when it parses, else
    /// gh's pick among the checkout's remotes, led by the one `gh repo set-default` marked
    /// (`gh-resolved`). An HTTPS remote keeps a non-default port in the context's host, and the
    /// mark is then ignored.
    fn creates_change_requests_in(
        &self,
        cwd: String,
        context: SourceControlProviderContext,
        repository: Option<String>,
    ) -> ProviderFuture<bool> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            Ok(inner
                .creates_change_requests_in(&cwd, &context, repository.as_deref())
                .await)
        })
    }

    /// `gh pr create` run in the checkout, as an agent in a T3 worktree often does, takes its
    /// base from this key.
    fn record_branch_base(
        &self,
        cwd: String,
        branch: String,
        base_branch: String,
    ) -> ProviderFuture<()> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let key = format!("branch.{branch}.gh-merge-base");
            if let Err(cause) = inner.host.write_config_value(cwd, key, base_branch).await {
                tracing::warn!(%cause, "Could not record the branch base for gh");
            }
            Ok(())
        })
    }

    fn creates_draft_change_requests(&self) -> bool {
        true
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> ProviderFuture<Vec<ChangeRequest>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let open = input.state == "open";
            let host = context_host(input.context.as_ref());
            inner
                .list_by_head(HeadQuery {
                    cwd: &input.cwd,
                    head_selector: &input.head_selector,
                    state: &input.state,
                    limit: input.limit.unwrap_or(if open { 1 } else { 20 }),
                    host: host.as_deref(),
                    context: input.context.as_ref(),
                    repository: input.repository.as_deref(),
                    allow_reserve: open || request_context().interactive,
                })
                .await
                .map(|records| records.into_iter().map(to_change_request).collect())
                .map_err(|error| {
                    let named = Named {
                        reference: Some(&input.head_selector),
                        ..Named::default()
                    };
                    provider_error("listChangeRequests", &input.cwd, named, error)
                })
        })
    }

    fn get_change_request(&self, input: GetChangeRequestInput) -> ProviderFuture<ChangeRequest> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let host = context_host(input.context.as_ref());
            inner
                .read_pull_request(
                    &input.cwd,
                    &input.reference,
                    host.as_deref(),
                    input.context.as_ref(),
                )
                .await
                .map(to_change_request)
                .map_err(|error| {
                    let named = Named {
                        reference: Some(&input.reference),
                        ..Named::default()
                    };
                    provider_error("getChangeRequest", &input.cwd, named, error)
                })
        })
    }

    fn create_change_request(&self, input: CreateChangeRequestInput) -> ProviderFuture<()> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner.create_change_request(&input).await.map_err(|error| {
                let named = Named {
                    reference: Some(&input.head_selector),
                    ..Named::default()
                };
                provider_error("createChangeRequest", &input.cwd, named, error)
            })
        })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner
                .get_repository_clone_urls(&input)
                .await
                .map_err(|error| {
                    let named = Named {
                        repository: Some(&input.repository),
                        ..Named::default()
                    };
                    provider_error("getRepositoryCloneUrls", &input.cwd, named, error)
                })
        })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner.create_repository(&input).await.map_err(|error| {
                let named = Named {
                    repository: Some(&input.repository),
                    ..Named::default()
                };
                provider_error("createRepository", &input.cwd, named, error)
            })
        })
    }

    fn get_default_branch(&self, input: GetDefaultBranchInput) -> ProviderFuture<Option<String>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            let read = async {
                let host = context_host(input.context.as_ref());
                let locator = inner
                    .resolve_repository(&input.cwd, host.as_deref(), input.context.as_ref())
                    .await?;
                let repository = inner.read_repository(&locator).await?;
                Ok::<_, GitHubFailure>(
                    repository
                        .default_branch
                        .map(|branch| js_trim(&branch).to_owned())
                        .filter(|branch| !branch.is_empty()),
                )
            };
            read.await.map_err(|error| {
                provider_error("getDefaultBranch", &input.cwd, Named::default(), error)
            })
        })
    }

    fn checkout_change_request(&self, input: CheckoutChangeRequestInput) -> ProviderFuture<()> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner.checkout_pull_request(&input).await.map_err(|error| {
                let named = Named {
                    reference: Some(&input.reference),
                    ..Named::default()
                };
                provider_error("checkoutChangeRequest", &input.cwd, named, error)
            })
        })
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod provider_tests;
