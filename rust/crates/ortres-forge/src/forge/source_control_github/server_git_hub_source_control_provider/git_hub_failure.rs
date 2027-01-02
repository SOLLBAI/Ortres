//! `GitHubSourceControlProvider.ts`, lines 369-818: the provider's failures, and the reads of
//! repositories and pull requests.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, join_all};
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::git_remote::normalize_git_remote_url;
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use super::source_control_provider_graphql::{PULL_REQUEST_BY_NUMBER, PULL_REQUESTS_BY_HEAD};
use super::{LenientPullRequestsByHead, decode_pull_request_node, host_of};
use crate::forge::source_control_core::server_source_control_rate_limit::is_interactive;
use crate::forge::source_control_core::shared_definition::http_url::{
    parse_git_remote_host, unknown_remote_provider,
};
use crate::forge::source_control_github::server_git_hub_change_request_template::ExecuteGit;
use crate::forge::source_control_github::server_git_hub_credentials::{
    GitHubCredentialUnavailableError, is_git_hub_dot_com, missing_credential_message,
};
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    ExecutionResult, GitHubGraphQlClient, GitHubGraphQlError, GitHubGraphQlTarget,
    GraphQlClientError, GraphQlErrorReason, GraphQlRequest, batch_key, decode_strict,
};
use crate::forge::source_control_github::server_git_hub_pull_requests::{
    NormalizedGitHubPullRequestRecord, decode_git_hub_pull_request_list_json,
};
use crate::forge::source_control_github::server_git_hub_repository_resolution::{
    GitHubRepositoryLocator, PullRequestReference, ResolveGitHubRepositoryInput,
    parse_git_hub_repository_selector, parse_pull_request_reference, resolve_git_hub_repository,
};
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRest, GitHubRestInput, GitHubRestResponse,
};
use crate::server_source_control_host::{
    SourceControlHost, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::{
    RepositoryIdentity, SourceControlProviderContext, SourceControlProviderError,
    SourceControlRepositoryCloneUrls,
};

pub(super) const PULL_REQUEST_NOT_FOUND: &str =
    "Pull request not found. Check the PR number or URL and try again.";
pub(super) const REPOSITORY_NOT_FOUND: &str =
    "Repository not found. Check the owner and name and try again.";
const INVALID_LIST: &str = "GitHub returned an invalid change request list.";
const INVALID_PULL_REQUEST: &str = "GitHub returned an invalid pull request.";
/// 50 lookups keeps responses near 0.5s at the same one-point cost as 100.
const HEAD_LOOKUPS_PER_DOCUMENT: usize = 50;
/// Git reads stagger background lookups by ~300ms; gather batches before spending quota.
const HEAD_LOOKUP_BATCH_WINDOW: Duration = Duration::from_millis(50);
const BACKGROUND_HEAD_LOOKUP_BATCH_WINDOW: Duration = Duration::from_millis(500);
/// For heads matching 100 PRs each, 50 lookups approached GitHub's ~10s limit; 25 took ~7s.
const BACKGROUND_HEAD_LOOKUPS_PER_DOCUMENT: usize = 25;
const HEAD_LOOKUP_MAX_RESPONSE_BYTES: usize = 16_000_000;
const OWNER_HEAD_SCAN_LIMIT: usize = 100;

/// `GitHubFailure`: what the client reads, and the cause as JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GitHubFailure {
    pub(super) detail: String,
    pub(super) cause: Option<String>,
    /// Whether the cause is GitHub answering that there is no such thing.
    pub(super) not_found: bool,
}

pub(super) fn failure(detail: impl Into<String>) -> GitHubFailure {
    GitHubFailure {
        detail: detail.into(),
        cause: None,
        not_found: false,
    }
}

pub(super) fn failure_because(detail: impl Into<String>, cause: impl ToString) -> GitHubFailure {
    GitHubFailure {
        cause: Some(cause.to_string()),
        ..failure(detail)
    }
}

pub(super) fn from_api_error(error: GitHubApiError, not_found: &str) -> GitHubFailure {
    let retry_at = match &error {
        GitHubApiError::RateLimit(limit) => limit.retry_at,
        GitHubApiError::RateLimitPaused(paused) => Some(paused.retry_at),
        _ => None,
    };
    let message = error.message();
    let mut cause = json!({ "_tag": error.tag(), "message": message });
    if let Some(retry_at) = retry_at {
        cause["retryAt"] = json!(retry_at);
    }
    let is_not_found = matches!(error, GitHubApiError::NotFound(_));
    let detail = match &error {
        GitHubApiError::CredentialUnavailable(
            GitHubCredentialUnavailableError::GitHubCliMissingError { host },
        ) => {
            if is_git_hub_dot_com(host) {
                "No GitHub credential on the server. Set GH_TOKEN, or install the GitHub CLI and run `gh auth login`.".to_owned()
            } else {
                missing_credential_message(host)
            }
        }
        GitHubApiError::CredentialUnavailable(_) => message,
        GitHubApiError::Authentication(_) => {
            "GitHub is not authenticated. Run `gh auth login` (or set GH_TOKEN) and retry."
                .to_owned()
        }
        GitHubApiError::RateLimit(_) | GitHubApiError::RateLimitPaused(_) => {
            "GitHub API rate limit exceeded. Requests resume when the limit resets.".to_owned()
        }
        GitHubApiError::NotFound(_) => not_found.to_owned(),
        GitHubApiError::AppSession(_)
        | GitHubApiError::Response(_)
        | GitHubApiError::Request(_) => match js_trim(&message) {
            "" => "GitHub request failed.".to_owned(),
            said => said.to_owned(),
        },
    };
    GitHubFailure {
        detail,
        cause: Some(cause.to_string()),
        not_found: is_not_found,
    }
}

fn graphql_failure(error: GitHubGraphQlError, decode_detail: &str) -> GitHubFailure {
    match error {
        GitHubGraphQlError::Api(error) => from_api_error(error, PULL_REQUEST_NOT_FOUND),
        GitHubGraphQlError::Client(error) => failure_because(
            decode_detail,
            json!({ "_tag": "GraphQLClientError", "message": error.message() }),
        ),
    }
}

pub(super) fn not_found(cause: &str) -> GitHubFailure {
    failure_because(
        PULL_REQUEST_NOT_FOUND,
        json!({ "_tag": "Error", "message": cause }),
    )
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RawRepository {
    full_name: String,
    html_url: String,
    ssh_url: String,
    #[serde(default)]
    pub(super) default_branch: Option<String>,
}

impl RawRepository {
    pub(super) fn clone_urls(self) -> SourceControlRepositoryCloneUrls {
        SourceControlRepositoryCloneUrls {
            name_with_owner: self.full_name,
            url: self.html_url,
            ssh_url: self.ssh_url,
        }
    }
}

/// The decode failure is not kept: it could quote the answer.
fn decode_failure(detail: &str) -> GitHubFailure {
    failure_because(detail, json!({ "_tag": "SchemaError" }))
}

pub(super) fn decode_repository(body: &str) -> Result<RawRepository, GitHubFailure> {
    let invalid = || decode_failure("GitHub returned an invalid repository.");
    let mut raw: RawRepository = serde_json::from_str(body).map_err(|_| invalid())?;
    for field in [&mut raw.full_name, &mut raw.html_url, &mut raw.ssh_url] {
        *field = js_trim(field).to_owned();
        if field.is_empty() {
            return Err(invalid());
        }
    }
    Ok(raw)
}

pub(super) fn decode_viewer_login(body: &str) -> Result<String, GitHubFailure> {
    #[derive(Deserialize)]
    struct Login {
        login: String,
    }
    serde_json::from_str::<Login>(body)
        .ok()
        .map(|viewer| js_trim(&viewer.login).to_owned())
        .filter(|login| !login.is_empty())
        .ok_or_else(|| decode_failure("GitHub request failed."))
}

#[derive(Deserialize)]
struct RestPullRequest {
    number: i64,
    title: String,
    html_url: String,
    state: String,
    #[serde(default)]
    draft: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    merged_at: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    closed_at: Option<String>,
    updated_at: String,
    base: RestBase,
    head: RestHead,
}

#[derive(Deserialize)]
struct RestBase {
    #[serde(rename = "ref")]
    name: String,
    repo: RestBaseRepository,
}

#[derive(Deserialize)]
struct RestBaseRepository {
    full_name: String,
}

#[derive(Deserialize)]
struct RestHead {
    #[serde(rename = "ref")]
    name: String,
    sha: String,
    #[serde(deserialize_with = "Option::deserialize")]
    repo: Option<RestHeadRepository>,
}

#[derive(Deserialize)]
struct RestHeadRepository {
    name: String,
    full_name: String,
    owner: RestOwner,
}

#[derive(Deserialize)]
struct RestOwner {
    login: String,
    #[serde(rename = "type")]
    kind: String,
}

/// Reshapes a REST pull request into the GraphQL node so both decode the same way.
pub(super) fn rest_pull_request_node(entry: &Value) -> Option<Value> {
    let pr = RestPullRequest::deserialize(entry).ok()?;
    let state = match pr.merged_at {
        None => pr.state.to_uppercase(),
        Some(_) => "MERGED".to_owned(),
    };
    let head = pr.head.repo.as_ref();
    Some(json!({
        "number": pr.number,
        "title": pr.title,
        "url": pr.html_url,
        "baseRefName": pr.base.name,
        "headRefName": pr.head.name,
        "headRefOid": pr.head.sha,
        "state": state,
        "isDraft": pr.draft == Some(true),
        "mergedAt": pr.merged_at,
        "closedAt": pr.closed_at,
        "updatedAt": pr.updated_at,
        "isCrossRepository": head.map(|repo| &repo.full_name) != Some(&pr.base.repo.full_name),
        "headRepository": head
            .map(|repo| json!({ "name": repo.name, "nameWithOwner": repo.full_name })),
        "headRepositoryOwner": head
            .map(|repo| json!({ "__typename": repo.owner.kind, "login": repo.owner.login })),
    }))
}

/// `None` isolates unusable pull requests from the rest of a listing.
pub(super) fn to_pull_request_record(node: &Value) -> Option<NormalizedGitHubPullRequestRecord> {
    decode_pull_request_node(node)?;
    decode_git_hub_pull_request_list_json(&json!([node]).to_string())
        .ok()?
        .pop()
        .filter(|record| record.updated_at.is_some())
}

pub fn pull_request_checkout_branch_name(
    head_ref_name: &str,
    head_owner: Option<&str>,
    is_cross_repository: bool,
    default_branch: Option<&str>,
) -> String {
    match head_owner {
        Some(owner) if is_cross_repository && default_branch == Some(head_ref_name) => {
            format!("{owner}/{head_ref_name}")
        }
        _ => head_ref_name.to_owned(),
    }
}

/// `new URL(provider.baseUrl).host` of a context.
pub(super) fn context_host(context: Option<&SourceControlProviderContext>) -> Option<String> {
    host_of(&Url::parse(&context?.provider.base_url).ok()?)
}

type ResolveContext = dyn Fn(
        &str,
        &SourceControlProviderContext,
    ) -> BoxFuture<
        'static,
        Result<Option<SourceControlProviderContext>, SourceControlProviderError>,
    > + Send
    + Sync;

/// A gh login confirms a GitHub Enterprise Server whose hostname does not identify its provider.
pub(super) async fn refine_repository_identity(
    identity: RepositoryIdentity,
    resolve_context: Arc<ResolveContext>,
) -> Result<RepositoryIdentity, SourceControlProviderError> {
    let Some(root_path) = identity
        .root_path
        .as_deref()
        .filter(|path| !path.is_empty())
    else {
        return Ok(identity);
    };
    if identity
        .provider
        .as_deref()
        .is_some_and(|provider| provider != "unknown")
    {
        return Ok(identity);
    }
    let Some(remote) = parse_git_remote_host(&identity.locator.remote_url) else {
        return Ok(identity);
    };
    let context = SourceControlProviderContext {
        provider: unknown_remote_provider(&remote),
        remote_name: identity.locator.remote_name.clone(),
        remote_url: identity.locator.remote_url.clone(),
        requested_host: None,
    };
    let resolved = resolve_context(root_path, &context).await?;
    Ok(match resolved {
        Some(context) if context.provider.kind == super::KIND => RepositoryIdentity {
            provider: Some(super::KIND.to_owned()),
            ..identity
        },
        _ => identity,
    })
}

/// What the references of the running task say about a request.
pub(super) fn request_context() -> GitHubRequestContext {
    GitHubRequestContext {
        interactive: is_interactive(),
        ..GitHubRequestContext::default()
    }
}

pub(super) struct Inner {
    pub(super) rest: GitHubRest,
    pub(super) graphql: Arc<GitHubGraphQlClient>,
    pub(super) host: Arc<dyn SourceControlHost>,
    pub(super) environment: HashMap<String, String>,
    pub(super) execute_git: ExecuteGit,
    pub(super) interactive_heads: Arc<HeadLookups>,
    pub(super) background_heads: Arc<HeadLookups>,
}

impl Inner {
    pub(super) fn new(
        rest: GitHubRest,
        graphql: GitHubGraphQlClient,
        host: Arc<dyn SourceControlHost>,
        environment: HashMap<String, String>,
        execute_git: ExecuteGit,
    ) -> Self {
        let graphql = Arc::new(graphql);
        let heads = |window, size| {
            Arc::new(HeadLookups {
                client: Arc::clone(&graphql),
                window,
                size,
                waiting: Mutex::default(),
            })
        };
        Self {
            rest,
            interactive_heads: heads(HEAD_LOOKUP_BATCH_WINDOW, HEAD_LOOKUPS_PER_DOCUMENT),
            background_heads: heads(
                BACKGROUND_HEAD_LOOKUP_BATCH_WINDOW,
                BACKGROUND_HEAD_LOOKUPS_PER_DOCUMENT,
            ),
            graphql,
            host,
            environment,
            execute_git,
        }
    }

    pub(super) async fn git_read(
        &self,
        cwd: &str,
        args: &[&str],
    ) -> Result<SourceControlProcessOutput, Value> {
        self.host
            .run(SourceControlProcessInput {
                operation: "GitHubSourceControlProvider.resolveRepository".to_owned(),
                command: "git".to_owned(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
                cwd: cwd.to_owned(),
                spawn_cwd: None,
                stdin: None,
                on_stdout_chunk: None,
                env: None,
                allow_non_zero_exit: Some(true),
                timeout_ms: Some(5_000),
                max_output_bytes: None,
                output_mode: None,
                append_truncation_marker: None,
                classify_failure: None,
                concurrency: None,
                not_found_detail: None,
            })
            .await
    }

    /// `git remote -v` and the `gh-resolved` marks; empty when git cannot be read.
    pub(super) async fn read_remotes(&self, cwd: &str) -> (String, String) {
        let answers = tokio::try_join!(
            self.git_read(cwd, &["remote", "-v"]),
            self.git_read(
                cwd,
                &["config", "--get-regexp", "^remote\\..*\\.gh-resolved$"]
            ),
        );
        let stdout = |output: SourceControlProcessOutput| {
            if output.exit_code.as_i64() == Some(0) {
                output.stdout
            } else {
                String::new()
            }
        };
        match answers {
            Ok((remotes, resolved)) => (stdout(remotes), stdout(resolved)),
            Err(_) => Default::default(),
        }
    }

    pub(super) async fn resolve_repository(
        &self,
        cwd: &str,
        host: Option<&str>,
        context: Option<&SourceControlProviderContext>,
    ) -> Result<GitHubRepositoryLocator, GitHubFailure> {
        let hint = host.map(str::to_owned).or_else(|| context_host(context));
        let default_host = hint
            .as_deref()
            .or(self.environment.get("GH_HOST").map(String::as_str))
            .unwrap_or(super::GITHUB_DOT_COM)
            .to_lowercase();
        let from_environment = self
            .environment
            .get("GH_REPO")
            .map(|value| js_trim(value))
            .filter(|value| !value.is_empty())
            .and_then(|value| parse_git_hub_repository_selector(value, &default_host));
        if let Some(locator) = from_environment {
            return Ok(locator);
        }
        let (remotes, resolved) = self.read_remotes(cwd).await;
        let found = resolve_git_hub_repository(&ResolveGitHubRepositoryInput {
            remotes: &remotes,
            resolved: &resolved,
            host_hint: hint.as_deref(),
            default_host: &default_host,
        });
        if let Some(locator) = found.locator {
            return Ok(locator);
        }
        let host = found.host;
        let fallback = context.and_then(|context| {
            let remote = normalize_git_remote_url(&context.remote_url);
            let path = remote
                .split_once('/')
                .map_or(remote.as_str(), |(_, path)| path);
            parse_git_hub_repository_selector(&format!("{host}/{path}"), &host)
        });
        fallback.ok_or_else(|| {
            failure(format!(
                "No GitHub repository on {host} was found among this checkout's git remotes."
            ))
        })
    }

    pub(super) async fn send(
        &self,
        input: GitHubRestInput,
        not_found_detail: &str,
    ) -> Result<GitHubRestResponse, GitHubFailure> {
        self.rest
            .rest(&request_context(), input)
            .await
            .map_err(|error| from_api_error(error, not_found_detail))
    }

    pub(super) async fn list_by_head(
        &self,
        query: HeadQuery<'_>,
    ) -> Result<Vec<NormalizedGitHubPullRequestRecord>, GitHubFailure> {
        let base = self
            .resolve_repository(query.cwd, query.host, query.context)
            .await?;
        let locator = match query.repository {
            None => base,
            Some(repository) => parse_git_hub_repository_selector(repository, &base.host)
                .ok_or_else(|| failure(format!("{repository} is not a GitHub repository.")))?,
        };
        let limit = query.limit.clamp(1, 100);
        let selector = js_trim(query.head_selector);
        let owned = selector.split_once(':').filter(|(owner, head)| {
            !owner.is_empty()
                && !head.is_empty()
                && !owner.contains(|c: char| c == '/' || c.is_whitespace())
        });
        if let Some((owner, head)) = owned {
            // GraphQL cannot filter heads by owner, and names like a fork's `main` match
            // thousands.
            let mut url = Url::parse("https://api.invalid/")
                .map_err(|error| failure_because(INVALID_LIST, error))?;
            url.query_pairs_mut()
                .append_pair("head", &format!("{owner}:{head}"))
                .append_pair(
                    "state",
                    match query.state {
                        "all" | "open" => query.state,
                        _ => "closed",
                    },
                )
                .append_pair("sort", "created")
                .append_pair("direction", "desc")
                .append_pair("per_page", &OWNER_HEAD_SCAN_LIMIT.to_string());
            let response = self
                .send(
                    GitHubRestInput {
                        host: locator.host.clone(),
                        operation: "listPullRequestsByHead".to_owned(),
                        allow_reserve: Some(query.allow_reserve),
                        path: format!(
                            "repos/{}/{}/pulls?{}",
                            encode_uri_component(&locator.owner),
                            encode_uri_component(&locator.name),
                            url.query().unwrap_or_default()
                        ),
                        ..GitHubRestInput::default()
                    },
                    PULL_REQUEST_NOT_FOUND,
                )
                .await?;
            let entries: Vec<Value> =
                serde_json::from_str(&response.body).map_err(|_| decode_failure(INVALID_LIST))?;
            return Ok(entries
                .iter()
                .filter_map(|entry| to_pull_request_record(&rest_pull_request_node(entry)?))
                .filter(|row| query.state == "all" || row.state == query.state)
                .take(limit)
                .collect());
        }
        let states = match query.state {
            "open" => json!(["OPEN"]),
            "closed" => json!(["CLOSED"]),
            "merged" => json!(["MERGED"]),
            _ => json!(["OPEN", "CLOSED", "MERGED"]),
        };
        let lookups = if query.allow_reserve {
            &self.interactive_heads
        } else {
            &self.background_heads
        };
        let result = lookups
            .load(
                GitHubGraphQlTarget {
                    host: locator.host.clone(),
                    operation: "listPullRequestsByHead".to_owned(),
                    allow_reserve: Some(query.allow_reserve),
                    // 50 default-branch lookups can each match 100 fork PRs and exceed the
                    // usual cap.
                    max_response_bytes: Some(HEAD_LOOKUP_MAX_RESPONSE_BYTES),
                },
                json!({
                    "owner": locator.owner,
                    "name": locator.name,
                    "head": selector,
                    "states": states,
                    "first": limit,
                }),
            )
            .await
            .map_err(|error| graphql_failure(error, INVALID_LIST))?;
        let Some(repository) = result.repository else {
            return Err(not_found("The repository could not be read."));
        };
        Ok(repository
            .pull_requests
            .nodes
            .unwrap_or_default()
            .iter()
            .filter_map(to_pull_request_record)
            .collect())
    }

    pub(super) async fn read_pull_request(
        &self,
        cwd: &str,
        reference: &str,
        host: Option<&str>,
        context: Option<&SourceControlProviderContext>,
    ) -> Result<NormalizedGitHubPullRequestRecord, GitHubFailure> {
        let (locator, number) = match parse_pull_request_reference(reference) {
            PullRequestReference::Branch { head_selector } => {
                // `gh pr view <branch>` prefers an open pull request, then the newest of any
                // state.
                for state in ["open", "all"] {
                    let found = self
                        .list_by_head(HeadQuery {
                            cwd,
                            head_selector: &head_selector,
                            state,
                            limit: 1,
                            host,
                            context,
                            repository: None,
                            allow_reserve: true,
                        })
                        .await?;
                    if let Some(found) = found.into_iter().next() {
                        return Ok(found);
                    }
                }
                return Err(not_found("No pull request has this head branch."));
            }
            PullRequestReference::Url { locator, number } => (locator, number),
            PullRequestReference::Number { number } => {
                (self.resolve_repository(cwd, host, context).await?, number)
            }
        };
        let answer: Value = self
            .graphql
            .call(
                &request_context(),
                &GitHubGraphQlTarget {
                    host: locator.host,
                    operation: "getPullRequest".to_owned(),
                    allow_reserve: Some(true),
                    max_response_bytes: None,
                },
                &GraphQlRequest {
                    query: PULL_REQUEST_BY_NUMBER.query.to_owned(),
                    operation_name: PULL_REQUEST_BY_NUMBER.name.to_owned(),
                    variables: json!({
                        "owner": locator.owner,
                        "name": locator.name,
                        "number": number,
                    }),
                },
            )
            .await
            .map_err(|error| graphql_failure(error, INVALID_PULL_REQUEST))?;
        let node = &answer["repository"]["pullRequest"];
        if node.is_null() {
            return Err(not_found("The pull request does not exist."));
        }
        to_pull_request_record(node).ok_or_else(|| {
            failure_because(
                INVALID_PULL_REQUEST,
                json!({ "_tag": "Error", "message": "Malformed pull request." }),
            )
        })
    }

    pub(super) async fn read_repository(
        &self,
        locator: &GitHubRepositoryLocator,
    ) -> Result<RawRepository, GitHubFailure> {
        let response = self
            .send(
                GitHubRestInput {
                    host: locator.host.clone(),
                    operation: "getRepository".to_owned(),
                    path: format!(
                        "repos/{}/{}",
                        encode_uri_component(&locator.owner),
                        encode_uri_component(&locator.name)
                    ),
                    allow_reserve: Some(true),
                    ..GitHubRestInput::default()
                },
                REPOSITORY_NOT_FOUND,
            )
            .await?;
        decode_repository(&response.body)
    }
}

/// What `listByHead` is asked.
pub(super) struct HeadQuery<'a> {
    pub(super) cwd: &'a str,
    pub(super) head_selector: &'a str,
    pub(super) state: &'a str,
    pub(super) limit: usize,
    pub(super) context: Option<&'a SourceControlProviderContext>,
    pub(super) host: Option<&'a str>,
    pub(super) repository: Option<&'a str>,
    pub(super) allow_reserve: bool,
}

type HeadAnswer = Result<LenientPullRequestsByHead, GitHubGraphQlError>;

struct Waiting {
    context: GitHubRequestContext,
    target: GitHubGraphQlTarget,
    variables: Value,
    reply: oneshot::Sender<HeadAnswer>,
}

/// Head lookups of separate callers that arrive within one window, sent as aliases of one request
/// per host and credential.
pub(super) struct HeadLookups {
    client: Arc<GitHubGraphQlClient>,
    window: Duration,
    size: usize,
    waiting: Mutex<HashMap<String, Vec<Waiting>>>,
}

fn client_error(reason: GraphQlErrorReason) -> GitHubGraphQlError {
    GitHubGraphQlError::Client(GraphQlClientError {
        operation: PULL_REQUESTS_BY_HEAD.name.to_owned(),
        reason,
    })
}

fn batch_without_answer() -> GitHubGraphQlError {
    client_error(GraphQlErrorReason::TransportError {
        description: "The batch ended without an answer.".to_owned(),
        status: None,
        headers: HashMap::new(),
        body: None,
    })
}

impl HeadLookups {
    fn load(
        self: &Arc<Self>,
        target: GitHubGraphQlTarget,
        variables: Value,
    ) -> Pin<Box<dyn Future<Output = HeadAnswer> + Send>> {
        let context = request_context();
        let key = json!([target.host.to_lowercase(), batch_key(&context)]).to_string();
        let (reply, answer) = oneshot::channel();
        let first = {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            let batch = waiting.entry(key.clone()).or_default();
            batch.push(Waiting {
                context,
                target,
                variables,
                reply,
            });
            batch.len() == 1
        };
        if first {
            // A task of its own, so a caller that goes away does not strand the others.
            let lookups = Arc::clone(self);
            tokio::spawn(async move { lookups.flush(&key).await });
        }
        Box::pin(async move { answer.await.unwrap_or_else(|_| Err(batch_without_answer())) })
    }

    async fn flush(&self, key: &str) {
        tokio::time::sleep(self.window).await;
        let mut batch = self
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
            .unwrap_or_default();
        let mut chunks = Vec::new();
        while !batch.is_empty() {
            let rest = batch.split_off(batch.len().min(self.size));
            chunks.push(std::mem::replace(&mut batch, rest));
        }
        join_all(chunks.into_iter().map(|chunk| self.send(chunk))).await;
    }

    async fn send(&self, chunk: Vec<Waiting>) {
        let Some(first) = chunk.first() else { return };
        // Equal lookups are sent once.
        let mut slices: Vec<&Value> = Vec::new();
        let slice_of: Vec<usize> = chunk
            .iter()
            .map(|one| {
                slices
                    .iter()
                    .position(|slice| **slice == one.variables)
                    .unwrap_or_else(|| {
                        slices.push(&one.variables);
                        slices.len() - 1
                    })
            })
            .collect();
        let answers = match head_request(&slices) {
            Some(request) => match self
                .client
                .execute(&first.context, &first.target, &request)
                .await
            {
                Ok(result) => split_head_result(slices.len(), result),
                Err(error) => vec![Err(error); slices.len()],
            },
            None => {
                let error = client_error(GraphQlErrorReason::DecodeError {
                    description: "The head lookup document could not be batched.".to_owned(),
                });
                vec![Err(error); slices.len()]
            }
        };
        for (one, slice) in chunk.into_iter().zip(slice_of) {
            if let Some(answer) = answers.get(slice) {
                // The caller may have gone.
                let _ = one.reply.send(answer.clone());
            }
        }
    }
}

/// `PullRequestsByHead`, its `repository` selection repeated under `_0_`, `_1_`, ….
pub(super) fn head_request(lookups: &[&Value]) -> Option<GraphQlRequest> {
    let (header, rest) = PULL_REQUESTS_BY_HEAD.query.split_once('(')?;
    let (declarations, rest) = rest.split_once("){")?;
    let (selection, fragment) = rest.split_once("}fragment ")?;
    let mut declared = String::new();
    let mut selected = String::new();
    let mut variables = Map::new();
    for (index, lookup) in lookups.iter().enumerate() {
        let prefix = format!("_{index}_");
        let named = format!("${prefix}");
        declared.push_str(&declarations.replace('$', &named));
        let selection = selection.replace('$', &named);
        selected.push_str(&format!("{prefix}repository:{selection}"));
        for (name, value) in lookup.as_object().into_iter().flatten() {
            variables.insert(format!("{prefix}{name}"), value.clone());
        }
    }
    Some(GraphQlRequest {
        query: format!("{header}({declared}){{{selected}}}fragment {fragment}"),
        operation_name: PULL_REQUESTS_BY_HEAD.name.to_owned(),
        variables: Value::Object(variables),
    })
}

/// A missing or malformed repository fails only the slices that asked for it.
fn split_head_result(count: usize, result: ExecutionResult) -> Vec<HeadAnswer> {
    let prefixes: Vec<String> = (0..count).map(|index| format!("_{index}_")).collect();
    let mut errors: Vec<Vec<Value>> = vec![Vec::new(); count];
    let mut unmatched = false;
    for error in &result.errors {
        let key = error["path"][0].as_str();
        let found = key.and_then(|key| {
            let index = prefixes.iter().position(|prefix| key.starts_with(prefix))?;
            Some((index, key.strip_prefix(prefixes[index].as_str())?))
        });
        match found {
            Some((index, field)) => {
                let mut error = error.clone();
                error["path"][0] = Value::String(field.to_owned());
                errors[index].push(error);
            }
            None => unmatched = true,
        }
    }
    let data = result.data.as_ref().filter(|data| !data.is_null());
    let Some(data) = data.filter(|_| !unmatched) else {
        let reason = match decode_strict::<Value>(result) {
            Err(reason) => reason,
            Ok(_) => GraphQlErrorReason::DecodeError {
                description: "The batch could not be split.".to_owned(),
            },
        };
        return vec![Err(client_error(reason)); count];
    };
    prefixes
        .iter()
        .zip(errors)
        .map(|(prefix, errors)| {
            let mut slice = Map::new();
            if let Some(value) = data.get(format!("{prefix}repository")) {
                slice.insert("repository".to_owned(), value.clone());
            }
            decode_strict(ExecutionResult {
                data: Some(Value::Object(slice)),
                errors,
                status: result.status,
                headers: result.headers.clone(),
            })
            .map_err(client_error)
        })
        .collect()
}
