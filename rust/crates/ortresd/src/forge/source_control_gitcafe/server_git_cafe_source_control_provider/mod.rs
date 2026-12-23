//! Port of `packages/source-control-gitcafe/src/server/GitCafeSourceControlProvider.ts`.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::{Method, Url};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::server_git_cafe_api::{
    GitCafeApi, GitCafeApiError, GitCafeApiFailure, GitCafeApiRequest, search_params,
};
use super::server_git_cafe_credentials::GitCafeCredentials;
use super::server_git_cafe_hosts::{
    GitCafeRemote, git_cafe_host, git_cafe_repository_path, parse_git_cafe_remote,
};
use super::shared_definition::{KIND, parse_pull_request_url};
use crate::forge::source_control_core::server_discovery::is_vcs_process_spawn_error::HostServices;
use crate::forge::source_control_core::server_discovery::{
    ProcessRun, ProviderAuthInput, SourceControlAuthProbeInput, SourceControlCliDiscoverySpec,
    SourceControlManagedCliDiscoverySpec, SourceControlProviderAuth,
    SourceControlProviderAuthStatus, SourceControlProviderDiscoveryItem,
    SourceControlProviderDiscoverySpec, probe_source_control_provider, provider_auth,
};
use crate::server_pull_request_utils::to_iso_utc;
use crate::server_source_control_host::{SourceControlGitRemoteBranch, SourceControlHost};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, SourceControlProvider, SourceControlProviderContext,
    SourceControlProviderError, SourceControlRepositoryCloneUrls, repository_not_found_detail,
    source_branch, source_control_ref_from_input,
};
use crate::vcs_status::local::userless_scp_host;

const AUTH_HOST: &str = "git.cafe";
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(30);
const ADMISSION_POLL_INTERVAL: Duration = Duration::from_millis(500);

fn cli_args(host: &str) -> Vec<String> {
    vec![
        "--host".to_string(),
        format!("https://{host}/api"),
        "--no-input".to_string(),
        "--no-update-check".to_string(),
    ]
}

fn trimmed_non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    match js_trim(&value) {
        "" => Err(D::Error::custom("expected a non-empty string")),
        trimmed => Ok(trimmed.to_string()),
    }
}

/// `Schema.NullOr`: null is allowed, a missing key is not.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

fn nullable_trimmed_non_empty<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Text(#[serde(deserialize_with = "trimmed_non_empty")] String);
    Ok(Option::<Text>::deserialize(deserializer)?.map(|text| text.0))
}

/// `PositiveInt`.
fn positive<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    match u64::deserialize(deserializer)? {
        0 => Err(D::Error::custom("expected a positive integer")),
        value => Ok(value),
    }
}

/// `Schema.OptionFromNullOr(Schema.DateTimeUtcFromString)`, kept as the contract writes it.
fn nullable_utc<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let Some(value) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let utc = to_iso_utc(&value);
    if crate::iso::parse(&utc).is_none() {
        return Err(D::Error::custom("expected a date"));
    }
    Ok(Some(utc))
}

/// `Schema.Literal(1)`.
fn schema_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    match u64::deserialize(deserializer)? {
        1 => Ok(()),
        _ => Err(D::Error::custom("expected 1")),
    }
}

#[derive(Deserialize)]
struct AuthAnswer {
    #[serde(rename = "schemaVersion", deserialize_with = "schema_version")]
    _schema_version: (),
    data: AuthData,
}

#[derive(Deserialize)]
struct AuthData {
    #[serde(rename = "host")]
    _host: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    username: String,
}

fn decode_auth(output: &str) -> Option<AuthData> {
    serde_json::from_str::<AuthAnswer>(output)
        .ok()
        .map(|answer| answer.data)
}

#[derive(Deserialize)]
struct FailureAnswer {
    #[serde(rename = "schemaVersion", deserialize_with = "schema_version")]
    _schema_version: (),
    error: CliFailure,
}

#[derive(Deserialize)]
struct CliFailure {
    code: String,
    message: String,
    #[serde(deserialize_with = "nullable")]
    status: Option<f64>,
}

fn decode_failure(output: &str) -> Option<CliFailure> {
    serde_json::from_str::<FailureAnswer>(output)
        .ok()
        .map(|answer| answer.error)
}

fn cli_failure(output: &str) -> Option<CliFailure> {
    std::iter::once(output)
        .chain(output.split('\n').rev())
        .find_map(|line| decode_failure(js_trim(line)))
}

fn install_hint() -> String {
    format!(
        "Install the GitCafe CLI with `bun install -g @gitcafe/cli`, then run `cafe auth login --host https://{AUTH_HOST}/api`, save a token in Settings, or set CAFE_TOKEN on the server."
    )
}

/// `cliDiscovery`.
fn cli_discovery() -> SourceControlCliDiscoverySpec {
    let mut auth_args = cli_args(AUTH_HOST);
    auth_args.extend(["auth", "status", "--json"].map(str::to_string));
    SourceControlCliDiscoverySpec {
        kind: KIND.to_string(),
        label: "GitCafe".to_string(),
        install_hint: install_hint(),
        executable: "cafe".to_string(),
        version_args: vec!["--version".to_string()],
        auth_args,
        auth_retry_args: None,
        probe_env: None,
        remote_refinement_args: None,
        probe_timeout_ms: None,
        parse_auth: Arc::new(parse_auth),
        refine_unknown_remote: None,
    }
}

pub fn parse_auth(input: &SourceControlAuthProbeInput) -> SourceControlProviderAuth {
    let auth = |status, account, detail| {
        provider_auth(ProviderAuthInput {
            account,
            host: Some(AUTH_HOST),
            detail,
            ..ProviderAuthInput::new(status)
        })
    };
    let signed_in = decode_auth(js_trim(&input.stdout));
    if let Some(signed_in) = signed_in.filter(|_| input.exit_code.as_i64() == Some(0)) {
        return auth(
            SourceControlProviderAuthStatus::Authenticated,
            Some(signed_in.username.as_str()),
            None,
        );
    }
    if let Some(failure) = cli_failure(&input.stderr).or_else(|| cli_failure(&input.stdout)) {
        // Forbidden/offline responses do not establish that a login is gone.
        let status = if failure.code == "AUTHENTICATION_REQUIRED" || failure.status == Some(401.0) {
            SourceControlProviderAuthStatus::Unauthenticated
        } else {
            SourceControlProviderAuthStatus::Unknown
        };
        return auth(status, None, Some(failure.message.as_str()));
    }
    let detail = format!(
        "GitCafe authentication status could not be read. Run `cafe auth login --host https://{AUTH_HOST}/api`."
    );
    auth(
        SourceControlProviderAuthStatus::Unknown,
        None,
        Some(detail.as_str()),
    )
}

/// `makeDiscovery`. `process` is the host's `process.run`.
pub fn make_discovery(
    process: ProcessRun,
    credentials: Arc<GitCafeCredentials>,
    host: Arc<HostServices>,
) -> SourceControlProviderDiscoverySpec {
    let spec = cli_discovery();
    SourceControlProviderDiscoverySpec::ManagedCli(SourceControlManagedCliDiscoverySpec {
        kind: spec.kind.clone(),
        label: spec.label.clone(),
        install_hint: spec.install_hint.clone(),
        probe: Arc::new(move |cwd| {
            let (process, credentials) = (Arc::clone(&process), Arc::clone(&credentials));
            let (host, spec) = (Arc::clone(&host), spec.clone());
            Box::pin(async move { probe(&cwd, spec, process, &credentials, &host).await })
        }),
        refine_unknown_remote: Arc::new(|_, _| Box::pin(async { Ok(None) })),
    })
}

async fn probe(
    cwd: &str,
    spec: SourceControlCliDiscoverySpec,
    process: ProcessRun,
    credentials: &GitCafeCredentials,
    host: &HostServices,
) -> SourceControlProviderDiscoveryItem {
    let env = credentials.cli_env(AUTH_HOST).await;
    let overrides = env.as_ref().cloned().unwrap_or_default();
    let signed_in: ProcessRun = Arc::new(move |mut input| {
        let values = overrides
            .iter()
            .map(|(name, value)| (name.clone(), Some(value.clone())));
        input.env.get_or_insert_default().extend(values);
        process(input)
    });
    let spec = SourceControlProviderDiscoverySpec::Cli(spec);
    let mut item = probe_source_control_provider(&spec, &signed_in, host, cwd).await;
    if let Err(error) = env {
        item.auth = provider_auth(ProviderAuthInput {
            host: Some(AUTH_HOST),
            detail: Some(error.message().as_str()),
            ..ProviderAuthInput::new(SourceControlProviderAuthStatus::Unauthenticated)
        });
    }
    item
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    #[serde(rename = "name", deserialize_with = "trimmed_non_empty")]
    _name: String,
    #[serde(deserialize_with = "nullable_trimmed_non_empty")]
    default_branch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PullState {
    Open,
    Closed,
    Merged,
}

impl PullState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    #[serde(deserialize_with = "positive")]
    number: u64,
    #[serde(deserialize_with = "trimmed_non_empty")]
    title: String,
    state: PullState,
    draft: bool,
    #[serde(deserialize_with = "trimmed_non_empty")]
    source_branch: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    target_branch: String,
    head_oid: Option<String>,
    #[serde(deserialize_with = "nullable_utc")]
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullDetail {
    #[serde(flatten)]
    pull: Pull,
    #[serde(deserialize_with = "nullable")]
    source_repo: Option<SourceRepo>,
    #[serde(deserialize_with = "nullable")]
    closed_at: Option<String>,
    #[serde(deserialize_with = "nullable")]
    merged_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SourceRepo {
    #[serde(deserialize_with = "trimmed_non_empty")]
    owner: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct Pulls {
    items: Vec<Pull>,
    #[serde(deserialize_with = "nullable")]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryAdmission {
    #[serde(deserialize_with = "trimmed_non_empty")]
    repo_id: String,
    state: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    owner: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    name: String,
}

impl RepositoryAdmission {
    fn is_settled(&self) -> bool {
        self.state == "complete" || self.state == "blocked"
    }
}

#[derive(Debug, Deserialize)]
struct RepositoryId {
    #[serde(deserialize_with = "trimmed_non_empty")]
    id: String,
}

#[derive(Debug, Deserialize)]
struct CreatedPull {
    #[serde(rename = "number", deserialize_with = "positive")]
    _number: u64,
}

fn encode_branches(branches: &[&str]) -> String {
    json!(branches).to_string()
}

/// `Target`.
type Target = GitCafeRemote;

fn clone_urls(host: &str, repository: &str) -> SourceControlRepositoryCloneUrls {
    SourceControlRepositoryCloneUrls {
        name_with_owner: repository.to_string(),
        url: format!("https://{host}/{repository}"),
        ssh_url: format!("ssh@{host}:{repository}.git"),
    }
}

static SCP_SSH_REMOTE_PATTERN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._-]+@([^:/]+):").ok());
static PULL_NUMBER: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^#?([1-9][0-9]*)$").ok());

/// `isSshRemoteUrl` in packages/shared/src/sourceControl.ts.
fn is_ssh_remote_url(remote_url: &str) -> bool {
    let trimmed = js_trim(remote_url);
    SCP_SSH_REMOTE_PATTERN
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(trimmed))
        || trimmed.to_lowercase().starts_with("ssh://")
        || userless_scp_host(trimmed).is_some()
}

fn is_ssh_remote(remote_url: Option<&str>) -> bool {
    remote_url.is_some_and(is_ssh_remote_url)
}

fn error(
    operation: &str,
    cwd: &str,
    detail: impl Into<String>,
    cause: Option<String>,
) -> SourceControlProviderError {
    SourceControlProviderError {
        provider: KIND.to_string(),
        operation: operation.to_string(),
        cwd: cwd.to_string(),
        command: None,
        repository: None,
        reference: None,
        detail: detail.into(),
        cause,
    }
}

/// What `read` fails with, before it becomes a provider error.
enum ReadFailure {
    Api(GitCafeApiError),
    Unreadable(String),
}

impl ReadFailure {
    fn into_error(self, operation: &str, cwd: &str) -> SourceControlProviderError {
        match self {
            Self::Api(api) => error(operation, cwd, api.detail.clone(), Some(api.to_cause())),
            Self::Unreadable(cause) => error(
                operation,
                cwd,
                "GitCafe returned an unreadable response.",
                Some(cause),
            ),
        }
    }
}

fn filled(value: Option<&String>) -> Option<&String> {
    value.filter(|value| !value.is_empty())
}

fn read_body_file(path: &str) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    // `TextDecoder` drops a byte order mark.
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

type Provided<T> = Result<T, SourceControlProviderError>;

struct Operations {
    api: Arc<GitCafeApi>,
    host: Arc<dyn SourceControlHost>,
}

#[derive(Clone)]
pub struct GitCafeSourceControlProvider(Arc<Operations>);

pub fn make(
    api: Arc<GitCafeApi>,
    host: Arc<dyn SourceControlHost>,
) -> GitCafeSourceControlProvider {
    GitCafeSourceControlProvider(Arc::new(Operations { api, host }))
}

impl Operations {
    /// `read`. A `post` body makes it a POST.
    async fn request<A: DeserializeOwned>(
        &self,
        operation: &str,
        host: &str,
        path: String,
        post: Option<Value>,
    ) -> Result<A, ReadFailure> {
        let request = GitCafeApiRequest {
            host: host.to_string(),
            operation: operation.to_string(),
            method: if post.is_some() {
                Method::POST
            } else {
                Method::GET
            },
            path,
            body: post,
        };
        let raw = self.api.request(request).await.map_err(ReadFailure::Api)?;
        serde_json::from_str(&raw).map_err(|cause| ReadFailure::Unreadable(cause.to_string()))
    }

    async fn read<A: DeserializeOwned>(
        &self,
        operation: &str,
        cwd: &str,
        host: &str,
        path: String,
    ) -> Provided<A> {
        self.request(operation, host, path, None)
            .await
            .map_err(|failure| failure.into_error(operation, cwd))
    }

    async fn read_remote(&self, cwd: &str) -> Result<Option<String>, Value> {
        let remote = self
            .host
            .resolve_primary_remote_name(cwd.to_string())
            .await?;
        self.host
            .read_config_value(cwd.to_string(), format!("remote.{remote}.url"))
            .await
    }

    async fn resolve_target(
        &self,
        operation: &str,
        cwd: &str,
        context: Option<&SourceControlProviderContext>,
        repository: Option<&str>,
    ) -> Provided<Target> {
        if let Some(named) = repository.and_then(parse_git_cafe_remote) {
            return Ok(named);
        }
        let remote_url = match (context, repository) {
            (Some(context), _) => Some(context.remote_url.clone()),
            (None, None) => self.read_remote(cwd).await.map_err(|cause| {
                error(
                    operation,
                    cwd,
                    "Could not read the GitCafe remote.",
                    Some(cause.to_string()),
                )
            })?,
            (None, Some(_)) => self.read_remote(cwd).await.unwrap_or_default(),
        };
        let remote = remote_url.as_deref().and_then(parse_git_cafe_remote);
        let Some(repository) = repository else {
            return remote.ok_or_else(|| {
                error(
                    operation,
                    cwd,
                    "No GitCafe repository remote was found.",
                    None,
                )
            });
        };
        match git_cafe_repository_path(repository) {
            Some(repository) => Ok(Target {
                host: remote.map_or(AUTH_HOST, |remote| remote.host),
                repository,
            }),
            None => Err(error(
                operation,
                cwd,
                "A GitCafe repository is named owner/name or by its git.cafe URL.",
                None,
            )),
        }
    }

    async fn get_pull(
        &self,
        cwd: &str,
        context: Option<&SourceControlProviderContext>,
        reference: &str,
    ) -> Provided<ChangeRequest> {
        let operation = "getChangeRequest";
        let reference = js_trim(reference);
        let link = parse_pull_request_url(reference);
        let url_host = link.as_ref().and_then(|link| git_cafe_host(&link.host));
        let target = match (url_host, &link) {
            (Some(host), Some(link)) => Target {
                host,
                repository: link.repository.clone(),
            },
            _ => self.resolve_target(operation, cwd, context, None).await?,
        };
        let number = match &link {
            Some(link) => url_host.map(|_| link.number.to_string()),
            None => PULL_NUMBER
                .as_ref()
                .and_then(|pattern| pattern.captures(reference))
                .and_then(|captures| captures.get(1))
                .map(|number| number.as_str().to_string()),
        };
        let Some(number) = number else {
            return Err(error(
                operation,
                cwd,
                "A GitCafe pull request is a number or a git.cafe pull request URL.",
                None,
            ));
        };
        let Target { host, repository } = target;
        let PullDetail {
            pull,
            source_repo,
            closed_at,
            merged_at,
        } = self
            .read(
                operation,
                cwd,
                host,
                format!("/repos/{repository}/pulls/{number}"),
            )
            .await?;
        let owner = repository.split('/').next().map(str::to_string);
        Ok(ChangeRequest {
            provider: KIND.to_string(),
            number: pull.number,
            title: pull.title,
            url: format!("https://{host}/{repository}/pulls/{}", pull.number),
            base_ref_name: pull.target_branch,
            head_ref_name: pull.source_branch,
            head_sha: pull.head_oid.filter(|oid| !oid.is_empty()),
            state: pull.state.as_str().to_string(),
            is_draft: pull.draft.then_some(true),
            closed_at: Some(closed_at),
            merged_at: Some(merged_at),
            updated_at: pull.updated_at,
            is_cross_repository: Some(source_repo.is_some()),
            head_repository_name_with_owner: Some(Some(match &source_repo {
                Some(repo) => format!("{}/{}", repo.owner, repo.name),
                None => repository,
            })),
            head_repository_owner_login: Some(source_repo.map(|repo| repo.owner).or(owner)),
        })
    }

    async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Provided<Vec<ChangeRequest>> {
        let operation = "listChangeRequests";
        let Target { host, repository } = self
            .resolve_target(
                operation,
                &input.cwd,
                input.context.as_ref(),
                input.repository.as_deref(),
            )
            .await?;
        let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
        let wanted_repository = filled(
            source
                .as_ref()
                .and_then(|source| source.repository.as_ref()),
        );
        let wanted_owner = filled(source.as_ref().and_then(|source| source.owner.as_ref()));
        let branch = source_branch(&input.head_selector, input.source.as_ref());
        let limit = input.limit.unwrap_or(20);
        let mut items: Vec<ChangeRequest> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut query = vec![
                ("sourceBranches", encode_branches(&[&branch])),
                ("limit", limit.min(100).to_string()),
                ("sort", "newest".to_string()),
            ];
            if input.state != "all" {
                query.push(("state", input.state.clone()));
            }
            query.extend(after.as_ref().map(|after| ("after", after.clone())));
            let path = format!("/repos/{repository}/pulls?{}", search_params(&query));
            let page: Pulls = self.read(operation, &input.cwd, host, path).await?;
            for pull in &page.items {
                if pull.source_branch != branch || items.len() >= limit {
                    continue;
                }
                // List rows omit fork identity; read matching branches in full.
                let reference = format!("https://{host}/{repository}/pulls/{}", pull.number);
                let detail = self.get_pull(&input.cwd, None, &reference).await?;
                let head_repository = detail.head_repository_name_with_owner.as_ref();
                let head_owner = detail.head_repository_owner_login.as_ref();
                let is_wanted = |wanted: Option<&String>, actual: Option<&Option<String>>| {
                    wanted.is_none() || wanted == actual.and_then(Option::as_ref)
                };
                if is_wanted(wanted_repository, head_repository)
                    && is_wanted(wanted_owner, head_owner)
                {
                    items.push(detail);
                }
            }
            after = page
                .next
                .filter(|next| !page.items.is_empty() && after.as_ref() != Some(next));
            if after.is_none() || items.len() >= limit {
                return Ok(items);
            }
        }
    }

    async fn create_change_request(&self, input: &CreateChangeRequestInput) -> Provided<()> {
        let operation = "createChangeRequest";
        let cwd = input.cwd.as_str();
        let into = input.target.as_ref();
        let Target { host, repository } = self
            .resolve_target(
                operation,
                cwd,
                input.context.as_ref(),
                filled(into.and_then(|target| target.repository.as_ref())).map(String::as_str),
            )
            .await?;
        let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
        let named = source.as_ref().and_then(|source| source.repository.clone());
        let owner = filled(source.as_ref().and_then(|source| source.owner.as_ref()));
        let source_repository = match (named, owner) {
            (Some(named), _) => named,
            (None, Some(owner)) => {
                let name = repository.split('/').nth(1).unwrap_or_default();
                format!("{owner}/{name}")
            }
            (None, None) => repository.clone(),
        };
        let branch = source_branch(&input.head_selector, input.source.as_ref());
        // GitCafe names the head by its repository's id, so the head repository is looked up first.
        let head: RepositoryId = self
            .read(operation, cwd, host, format!("/repos/{source_repository}"))
            .await?;
        let description = read_body_file(&input.body_file).map_err(|cause| {
            error(
                operation,
                cwd,
                "Could not read the pull request description.",
                Some(cause.to_string()),
            )
        })?;
        let mut body = json!({
            "repo": head.id,
            "source": branch,
            "target": into.map_or(&input.base_ref_name, |target| &target.ref_name),
            "title": input.title,
        });
        if !js_trim(&description).is_empty() {
            body["description"] = json!(description);
        }
        let path = format!("/repos/{repository}/pulls");
        self.request::<CreatedPull>(operation, host, path, Some(body))
            .await
            .map_err(|failure| failure.into_error(operation, cwd))?;
        Ok(())
    }

    async fn get_repository_clone_urls(
        &self,
        input: &GetRepositoryCloneUrlsInput,
    ) -> Provided<SourceControlRepositoryCloneUrls> {
        let operation = "getRepositoryCloneUrls";
        let Target { host, repository } = self
            .resolve_target(
                operation,
                &input.cwd,
                input.context.as_ref(),
                Some(&input.repository),
            )
            .await?;
        self.request::<Repository>(operation, host, format!("/repos/{repository}"), None)
            .await
            .map_err(|mut failure| {
                if let ReadFailure::Api(api) = &mut failure
                    && api.reason == GitCafeApiFailure::NotFound
                {
                    api.user_facing_detail = Some(repository_not_found_detail(&repository));
                }
                failure.into_error(operation, &input.cwd)
            })?;
        Ok(clone_urls(host, &repository))
    }

    async fn create_repository(
        &self,
        input: &CreateRepositoryInput,
    ) -> Provided<SourceControlRepositoryCloneUrls> {
        let operation = "createRepository";
        let cwd = input.cwd.as_str();
        let Target { host, repository } = self
            .resolve_target(operation, cwd, None, Some(&input.repository))
            .await?;
        let (owner, name) = repository.split_once('/').unwrap_or((&repository, ""));
        let body = json!({
            "name": name,
            "requestKey": uuid::Uuid::new_v4().to_string(),
            "visibility": input.visibility,
            "defaultBranch": "main",
        });
        let pending: RepositoryAdmission = self
            .request(operation, host, format!("/orgs/{owner}/repos"), Some(body))
            .await
            .map_err(|failure| failure.into_error(operation, cwd))?;
        // GitCafe admits a repository asynchronously and answers while admission is still running,
        // so wait for it to settle the way `cafe repo create --clone` does.
        let resource = if pending.is_settled() {
            pending
        } else {
            let path = format!("/orgs/{}/admissions/{}", pending.owner, pending.repo_id);
            let settle = async {
                loop {
                    let admission: RepositoryAdmission =
                        self.read(operation, cwd, host, path.clone()).await?;
                    if admission.is_settled() {
                        return Ok::<_, SourceControlProviderError>(admission);
                    }
                    tokio::time::sleep(ADMISSION_POLL_INTERVAL).await;
                }
            };
            match tokio::time::timeout(ADMISSION_TIMEOUT, settle).await {
                Ok(admission) => admission?,
                Err(_) => pending,
            }
        };
        if resource.state != "complete" {
            return Err(error(
                operation,
                cwd,
                format!(
                    "GitCafe repository {repository} is {}. Check it on GitCafe before retrying.",
                    resource.state
                ),
                None,
            ));
        }
        Ok(clone_urls(
            host,
            &format!("{}/{}", resource.owner, resource.name),
        ))
    }

    async fn get_default_branch(&self, input: &GetDefaultBranchInput) -> Provided<Option<String>> {
        let operation = "getDefaultBranch";
        let Target { host, repository } = self
            .resolve_target(operation, &input.cwd, input.context.as_ref(), None)
            .await?;
        let repository: Repository = self
            .read(operation, &input.cwd, host, format!("/repos/{repository}"))
            .await?;
        Ok(repository.default_branch)
    }

    /// `cafe` has no forced checkout.
    async fn checkout_change_request(&self, input: &CheckoutChangeRequestInput) -> Provided<()> {
        let operation = "checkoutChangeRequest";
        let cwd = input.cwd.as_str();
        let context = input.context.as_ref();
        let pull = self.get_pull(cwd, context, &input.reference).await?;
        let pull_host = Url::parse(&pull.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_default();
        let source_repository = pull.head_repository_name_with_owner.clone().flatten();
        let Some(source_repository) = source_repository.filter(|name| !name.is_empty()) else {
            return Err(error(
                operation,
                cwd,
                "GitCafe did not name the pull request's source repository.",
                None,
            ));
        };
        self.check_out(input, &pull, &pull_host, &source_repository)
            .await
            .map_err(|cause| {
                error(
                    operation,
                    cwd,
                    "Could not check out the GitCafe pull request.",
                    Some(cause.to_string()),
                )
            })
    }

    async fn check_out(
        &self,
        input: &CheckoutChangeRequestInput,
        pull: &ChangeRequest,
        pull_host: &str,
        source_repository: &str,
    ) -> Result<(), Value> {
        let git = &self.host;
        let cwd = || input.cwd.clone();
        let context = input.context.as_ref();
        let own_remote = context.filter(|context| {
            parse_git_cafe_remote(&context.remote_url).is_some_and(|remote| {
                remote.repository == source_repository && remote.host == pull_host
            })
        });
        let remote_name = match own_remote {
            Some(context) => context.remote_name.clone(),
            None => {
                let url = if is_ssh_remote(context.map(|context| context.remote_url.as_str())) {
                    format!("ssh@{pull_host}:{source_repository}.git")
                } else {
                    format!("https://{pull_host}/{source_repository}.git")
                };
                git.ensure_remote(cwd(), KIND.to_string(), url).await?
            }
        };
        let head = &pull.head_ref_name;
        let local_branch = if pull.is_cross_repository == Some(true) {
            format!("pr-{}/{head}", pull.number)
        } else {
            head.clone()
        };
        let branches = git.list_local_branch_names(cwd()).await?;
        let force = input.force == Some(true);
        let remote_branch = SourceControlGitRemoteBranch {
            cwd: cwd(),
            remote_name: remote_name.clone(),
            remote_branch: head.clone(),
        };
        if !force && !branches.contains(&local_branch) {
            git.fetch_remote_branch(remote_branch.clone(), local_branch.clone())
                .await?;
        } else {
            git.fetch_remote_tracking_branch(remote_branch.clone())
                .await?;
        }
        if force {
            // The upstream is recorded next, through the host's serialized config write.
            let args = vec![
                "checkout".to_string(),
                "--no-track".to_string(),
                "-B".to_string(),
                local_branch.clone(),
                format!("refs/remotes/{remote_name}/{head}"),
                "--".to_string(),
            ];
            git.execute(
                "GitCafeSourceControlProvider.checkoutChangeRequest".to_string(),
                cwd(),
                args,
                None,
                None,
            )
            .await?;
        }
        git.set_branch_upstream(remote_branch, local_branch.clone())
            .await?;
        git.switch_ref(json!({ "cwd": input.cwd, "refName": local_branch }))
            .await?;
        Ok(())
    }
}

type ProviderFuture<T> = BoxFuture<'static, Provided<T>>;

impl SourceControlProvider for GitCafeSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    fn repository_name_from_remote_url(&self, url: &str) -> Option<Option<String>> {
        Some(parse_git_cafe_remote(url).map(|remote| remote.repository))
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> ProviderFuture<Vec<ChangeRequest>> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move { operations.list_change_requests(&input).await })
    }

    fn get_change_request(&self, input: GetChangeRequestInput) -> ProviderFuture<ChangeRequest> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            operations
                .get_pull(&input.cwd, input.context.as_ref(), &input.reference)
                .await
        })
    }

    fn create_change_request(&self, input: CreateChangeRequestInput) -> ProviderFuture<()> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move { operations.create_change_request(&input).await })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move { operations.get_repository_clone_urls(&input).await })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move { operations.create_repository(&input).await })
    }

    fn get_default_branch(&self, input: GetDefaultBranchInput) -> ProviderFuture<Option<String>> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move { operations.get_default_branch(&input).await })
    }

    fn checkout_change_request(&self, input: CheckoutChangeRequestInput) -> ProviderFuture<()> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move { operations.checkout_change_request(&input).await })
    }
}

#[cfg(test)]
pub(super) mod tests;
