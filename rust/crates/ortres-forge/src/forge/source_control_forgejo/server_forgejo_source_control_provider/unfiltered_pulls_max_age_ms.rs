//! Port of `packages/source-control-forgejo/src/server/ForgejoSourceControlProvider.ts`,
//! lines 301-660.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::super::server_forgejo_change_request_template;
use super::super::server_forgejo_cli::{
    ForgejoApiInput, ForgejoCli, ForgejoCliError, ForgejoExecuteInput, ForgejoRepository,
    ForgejoRepositoryInput, parse_forgejo_remote,
};
use super::super::server_forgejo_issue_tracker::encode_uri_component;
use super::{
    KIND, Repository, clone_urls, refine_repository_identity, repository_name_from_remote_url,
    repository_path, resolve_remote_web_host, unknown_provider_of, updated_millis,
};
use crate::forge::source_control_core::server_discovery::ProcessRun;
use crate::server_forgejo_pull_requests::{
    ForgejoPullRequestSchema as ForgejoPull, to_forgejo_change_request,
};
use crate::server_pull_request_utils::to_iso_utc;
use crate::server_source_control_host::{
    SourceControlHost, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, ReadChangeRequestTemplateInput, RepositoryIdentity,
    SourceControlProvider, SourceControlProviderContext, SourceControlProviderError,
    SourceControlRepositoryCloneUrls, repository_not_found_detail, source_branch,
    source_control_ref_from_input,
};

/// Renaming a fork or deleting a pull request moves nothing in the list, so it is re-read in full.
pub const UNFILTERED_PULLS_MAX_AGE_MS: i64 = 60 * 60_000;

static PULL_REFERENCE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?:^#?|/pulls/)([0-9]+)(?:/[^?#]*)?(?:[?#].*)?$").ok());
static COMMIT_SHA: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("^[0-9a-fA-F]{7,64}$").ok());

/// `ForgejoRepositoryInput` with the `context` its Rust port leaves out.
#[derive(Debug, Clone, Default)]
pub struct ForgejoTarget {
    pub repository: ForgejoRepositoryInput,
    pub context: Option<SourceControlProviderContext>,
}

type CliFuture<T> = BoxFuture<'static, Result<T, ForgejoCliError>>;

/// The operations of the `ForgejoCli` service that `make` calls.
pub trait ForgejoCliService: Send + Sync {
    fn resolve_repository(&self, target: ForgejoTarget) -> CliFuture<ForgejoRepository>;
    fn api(
        &self,
        input: ForgejoApiInput,
        context: Option<SourceControlProviderContext>,
    ) -> CliFuture<SourceControlProcessOutput>;
    fn execute(&self, input: ForgejoExecuteInput) -> CliFuture<SourceControlProcessOutput>;
}

/// The production [`ForgejoCliService`].
pub struct LiveForgejoCli {
    pub cli: Arc<ForgejoCli>,
    /// `ForgejoCli`'s one authentication semaphore.
    pub auth_lock: Arc<tokio::sync::Mutex<()>>,
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

impl ForgejoCliService for LiveForgejoCli {
    fn resolve_repository(&self, target: ForgejoTarget) -> CliFuture<ForgejoRepository> {
        let (cli, auth_lock) = (Arc::clone(&self.cli), Arc::clone(&self.auth_lock));
        Box::pin(async move {
            let ForgejoTarget {
                repository: input,
                context,
            } = target;
            let context = context.as_ref();
            let resolved = cli
                .resolve_repository(
                    &input.cwd,
                    input.repository.as_deref(),
                    input.reference.as_deref(),
                    input.host.as_deref(),
                    context.map(|context| context.remote_url.as_str()),
                    context.and_then(|context| context.requested_host.as_deref()),
                    context.map(|context| context.provider.base_url.as_str()),
                    &auth_lock,
                    now_millis(),
                )
                .await?;
            Ok(ForgejoRepository {
                command: Some(resolved.command),
                login: resolved.login,
                user: resolved.user,
                repository: resolved.repository,
                base_url: resolved.base_url,
            })
        })
    }

    fn api(
        &self,
        input: ForgejoApiInput,
        context: Option<SourceControlProviderContext>,
    ) -> CliFuture<SourceControlProcessOutput> {
        let (cli, auth_lock) = (Arc::clone(&self.cli), Arc::clone(&self.auth_lock));
        Box::pin(async move {
            let context = context.as_ref();
            cli.api(
                &input.base.cwd,
                input.base.repository.as_deref(),
                input.base.reference.as_deref(),
                input.base.host.as_deref(),
                context.map(|context| context.remote_url.as_str()),
                context.and_then(|context| context.requested_host.as_deref()),
                context.map(|context| context.provider.base_url.as_str()),
                &input.path,
                input.method.as_deref(),
                input.body.as_ref(),
                &auth_lock,
                now_millis(),
            )
            .await
        })
    }

    fn execute(&self, input: ForgejoExecuteInput) -> CliFuture<SourceControlProcessOutput> {
        let cli = Arc::clone(&self.cli);
        Box::pin(async move { cli.execute(input).await })
    }
}

/// What fails inside an operation, before `mapError`.
enum Failure {
    Cli(ForgejoCliError),
    /// A process or file system error, as its JSON.
    Other(Value),
}

impl From<ForgejoCliError> for Failure {
    fn from(error: ForgejoCliError) -> Self {
        Self::Cli(error)
    }
}

/// `mapError`.
fn map_error(operation: &str, cwd: &str, failure: Failure) -> SourceControlProviderError {
    let (command, detail, cause) = match failure {
        Failure::Cli(error) => (
            Some(error.command.clone()),
            error.detail.clone(),
            serde_json::to_string(&error).ok(),
        ),
        Failure::Other(cause) => (
            None,
            "Forgejo operation failed.".to_string(),
            Some(cause.to_string()),
        ),
    };
    SourceControlProviderError {
        provider: KIND.to_string(),
        operation: operation.to_string(),
        cwd: cwd.to_string(),
        command,
        repository: None,
        reference: None,
        detail,
        cause,
    }
}

type Pulls = Arc<Mutex<BTreeMap<i64, ForgejoPull>>>;

#[derive(Default)]
struct UnfilteredState {
    pulls: Option<Pulls>,
    /// The newest `updated_at` on the list's first page when it was last read.
    newest: Option<i64>,
    scanned_at: i64,
}

/// Every pull request of a repository whose server ignores `head=` (Gitea, Forgejo before 16).
type UnfilteredPulls = Arc<tokio::sync::Mutex<UnfilteredState>>;

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `toForgejoChangeRequest`, with the date as the contract's schema writes it.
fn change_request(pull: &ForgejoPull) -> ChangeRequest {
    let raw = to_forgejo_change_request(pull);
    ChangeRequest {
        provider: raw.provider,
        number: u64::try_from(raw.number).unwrap_or_default(),
        title: raw.title,
        url: raw.url,
        base_ref_name: raw.base_ref_name,
        head_ref_name: raw.head_ref_name,
        head_sha: raw.head_sha,
        state: raw.state,
        is_draft: raw.is_draft,
        closed_at: raw.closed_at,
        merged_at: raw.merged_at,
        updated_at: raw.updated_at.as_deref().map(to_iso_utc),
        is_cross_repository: raw.is_cross_repository,
        head_repository_name_with_owner: raw.head_repository_name_with_owner,
        head_repository_owner_login: raw.head_repository_owner_login,
    }
}

/// The host's `git.execute`, as `git.execute(operation, cwd, args, max_output_bytes, append)`.
pub type ExecuteGit = Arc<
    dyn Fn(
            &'static str,
            String,
            Vec<String>,
            usize,
            bool,
        ) -> BoxFuture<'static, Result<(String, bool), String>>
        + Send
        + Sync,
>;
/// `Clock.currentTimeMillis`.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

struct Operations {
    cli: Arc<dyn ForgejoCliService>,
    execute_git: ExecuteGit,
    process: ProcessRun,
    clock: Clock,
    unfiltered_pulls: Mutex<HashMap<String, UnfilteredPulls>>,
}

#[derive(Clone)]
pub struct ForgejoSourceControlProvider(Arc<Operations>);

/// `make`, over the host's git and process.
pub fn make(
    cli: Arc<dyn ForgejoCliService>,
    host: Arc<dyn SourceControlHost>,
) -> ForgejoSourceControlProvider {
    let git = Arc::clone(&host);
    make_with(
        cli,
        Arc::new(move |operation, cwd, args, max_output_bytes, append| {
            let git = Arc::clone(&git);
            Box::pin(async move {
                git.execute(
                    operation.to_string(),
                    cwd,
                    args,
                    Some(max_output_bytes),
                    Some(append),
                )
                .await
                .map(|output| (output.stdout, output.stdout_truncated))
                .map_err(|error| error.to_string())
            })
        }),
        Arc::new(move |input| {
            let host = Arc::clone(&host);
            Box::pin(async move { host.run(input).await })
        }),
        Arc::new(|| i64::try_from(now_millis()).unwrap_or(i64::MAX)),
    )
}

pub fn make_with(
    cli: Arc<dyn ForgejoCliService>,
    execute_git: ExecuteGit,
    process: ProcessRun,
    clock: Clock,
) -> ForgejoSourceControlProvider {
    ForgejoSourceControlProvider(Arc::new(Operations {
        cli,
        execute_git,
        process,
        clock,
        unfiltered_pulls: Mutex::new(HashMap::new()),
    }))
}

fn target(
    cwd: &str,
    context: Option<&SourceControlProviderContext>,
    repository: Option<&str>,
    reference: Option<&str>,
    host: Option<&str>,
) -> ForgejoTarget {
    ForgejoTarget {
        repository: ForgejoRepositoryInput {
            cwd: cwd.to_string(),
            repository: repository.map(str::to_string),
            reference: reference.map(str::to_string),
            host: host.map(str::to_string),
        },
        context: context.cloned(),
    }
}

fn read_body_file(path: &str) -> Result<String, Failure> {
    let bytes = std::fs::read(path).map_err(|error| Failure::Other(json!(error.to_string())))?;
    let text = String::from_utf8_lossy(&bytes);
    // `TextDecoder` drops a byte order mark.
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

impl Operations {
    async fn send(
        &self,
        target: &ForgejoTarget,
        path: String,
        post: Option<Value>,
    ) -> Result<SourceControlProcessOutput, ForgejoCliError> {
        let input = ForgejoApiInput {
            base: target.repository.clone(),
            path,
            method: post.is_some().then(|| "POST".to_string()),
            body: post,
        };
        self.cli.api(input, target.context.clone()).await
    }

    /// `request`. A `post` body makes it a POST.
    async fn request<T: DeserializeOwned>(
        &self,
        target: &ForgejoTarget,
        path: String,
        post: Option<Value>,
    ) -> Result<T, ForgejoCliError> {
        let output = self.send(target, path, post).await?;
        serde_json::from_str(&output.stdout).map_err(|cause| {
            ForgejoCliError::new(
                "gt",
                &target.repository.cwd,
                "Forgejo API returned an invalid response.",
            )
            .with_reason("invalid-response")
            .with_cause(cause)
        })
    }

    async fn get_pull(&self, target: &ForgejoTarget) -> Result<ForgejoPull, ForgejoCliError> {
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let reference = target.repository.reference.as_deref().unwrap_or_default();
        let number = PULL_REFERENCE
            .as_ref()
            .and_then(|regex| regex.captures(reference))
            .and_then(|captures| captures.get(1));
        let Some(number) = number else {
            return Err(ForgejoCliError::new(
                "gt",
                &target.repository.cwd,
                "Specify a pull request number or Forgejo pull request URL.",
            ));
        };
        let path = format!(
            "{}/pulls/{}",
            repository_path(&repo.repository),
            number.as_str()
        );
        self.request(target, path, None).await
    }

    /// Call holding the state's lock. The list is sorted newest update first, so after one full
    /// read everything that changed since sits ahead of the first pull request older than `newest`.
    async fn read_unfiltered_pulls(
        &self,
        target: &ForgejoTarget,
        repository: &str,
        state: &mut UnfilteredState,
        first_page: Option<Vec<ForgejoPull>>,
    ) -> Result<Pulls, ForgejoCliError> {
        let now = (self.clock)();
        let known = state.pulls.clone();
        let since = state
            .newest
            .filter(|_| known.is_some() && now - state.scanned_at < UNFILTERED_PULLS_MAX_AGE_MS);
        let mut first_page = first_page.filter(|_| known.is_none());
        let pulls = known.filter(|_| since.is_some()).unwrap_or_default();
        let mut newest = since;
        for page in 1u64.. {
            let items: Vec<ForgejoPull> = match first_page.take() {
                Some(items) => items,
                None => {
                    let path = format!(
                        "{}/pulls?state=all&sort=recentupdate&limit=50&page={page}",
                        repository_path(repository)
                    );
                    self.request(target, path, None).await?
                }
            };
            let updated: Vec<i64> = items.iter().filter_map(updated_millis).collect();
            let done =
                items.is_empty() || since.is_some_and(|since| updated.iter().any(|at| *at < since));
            locked(&pulls).extend(items.into_iter().map(|item| (item.number, item)));
            // Later pages can hold newer updates than a first page read before them, and a mark
            // past the first page's would skip the updates that pushed them down.
            if page == 1 {
                newest = updated.into_iter().max().or(newest);
            }
            if done {
                break;
            }
        }
        if since.is_none() {
            state.scanned_at = now;
        }
        state.pulls = Some(Arc::clone(&pulls));
        state.newest = newest;
        Ok(pulls)
    }

    async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Result<Vec<ChangeRequest>, ForgejoCliError> {
        let target = target(
            &input.cwd,
            input.context.as_ref(),
            input.repository.as_deref(),
            None,
            None,
        );
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
        let branch = source_branch(&input.head_selector, input.source.as_ref());
        let limit = input.limit.unwrap_or(20);
        let wanted = |value: Option<&String>| value.filter(|value| !value.is_empty()).cloned();
        let source_repository = wanted(source.as_ref().and_then(|it| it.repository.as_ref()));
        let source_owner = wanted(source.as_ref().and_then(|it| it.owner.as_ref()));
        let matching = |item: &ForgejoPull| {
            let normalized = change_request(item);
            let head = item.head.repo.as_ref();
            let matches = normalized.head_ref_name == branch
                && source_repository
                    .as_ref()
                    .is_none_or(|name| head.is_some_and(|repo| repo.full_name == *name))
                && source_owner
                    .as_ref()
                    .is_none_or(|owner| head.is_some_and(|repo| repo.owner.login == *owner))
                && (input.state == "all" || normalized.state == input.state);
            matches.then_some(normalized)
        };
        let key = format!("{}\n{}", repo.base_url, repo.repository);
        let known = locked(&self.unfiltered_pulls).get(&key).cloned();
        let mut first_page = None;
        let unfiltered = match known {
            Some(known) => known,
            None => {
                let state = if input.state == "merged" {
                    "closed"
                } else {
                    &input.state
                };
                let mut results = Vec::new();
                let mut page = 1u64;
                loop {
                    if results.len() >= limit {
                        results.truncate(limit);
                        return Ok(results);
                    }
                    let path = format!(
                        "{}/pulls?state={state}&head={}&sort=recentupdate&limit=50&page={page}",
                        repository_path(&repo.repository),
                        encode_uri_component(&branch),
                    );
                    let items: Vec<ForgejoPull> = self.request(&target, path, None).await?;
                    // A deleted head branch keeps its name only in `label`.
                    if items.iter().any(|item| {
                        item.head.r#ref != branch && item.head.label.as_ref() != Some(&branch)
                    }) {
                        if page == 1 && input.state == "all" {
                            first_page = Some(items);
                        }
                        break;
                    }
                    results.extend(items.iter().filter_map(matching));
                    if items.is_empty() {
                        results.truncate(limit);
                        return Ok(results);
                    }
                    page += 1;
                }
                Arc::clone(locked(&self.unfiltered_pulls).entry(key).or_default())
            }
        };
        let pulls = {
            let mut state = unfiltered.lock().await;
            self.read_unfiltered_pulls(&target, &repo.repository, &mut state, first_page)
                .await?
        };
        let mut candidates: Vec<(i64, i64)> = locked(&pulls)
            .values()
            .filter(|item| matching(item).is_some())
            .map(|item| (updated_millis(item).unwrap_or(0), item.number))
            .collect();
        candidates.sort_by(|left, right| right.cmp(left));
        // A deleted pull request leaves the list without moving anything in it, so a remembered
        // match is read again before it is returned.
        let mut results = Vec::new();
        for (_, number) in candidates {
            if results.len() >= limit {
                break;
            }
            let path = format!("{}/pulls/{number}", repository_path(&repo.repository));
            let current: Option<ForgejoPull> = match self.request(&target, path, None).await {
                Ok(current) => Some(current),
                Err(error) if error.http_status == Some(404) => None,
                Err(error) => return Err(error),
            };
            match current.filter(|current| current.number == number) {
                // Not written back: a refresh may have stored a newer copy while this was read.
                Some(current) => results.extend(matching(&current)),
                None => {
                    locked(&pulls).remove(&number);
                }
            }
        }
        Ok(results)
    }

    async fn create_change_request(&self, input: &CreateChangeRequestInput) -> Result<(), Failure> {
        let target = target(&input.cwd, input.context.as_ref(), None, None, None);
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let source = source_control_ref_from_input(&input.head_selector, input.source.as_ref());
        let owner = source.and_then(|source| {
            source.owner.or_else(|| {
                let repository = source.repository?;
                repository.split('/').next().map(str::to_string)
            })
        });
        let head = source_branch(&input.head_selector, input.source.as_ref());
        let base_repository = input
            .target
            .as_ref()
            .and_then(|target| target.repository.as_ref())
            .unwrap_or(&repo.repository);
        let base = input
            .target
            .as_ref()
            .map_or(&input.base_ref_name, |target| &target.ref_name);
        let body = json!({
            "base": base,
            "head": match owner.filter(|owner| !owner.is_empty()) {
                Some(owner) => format!("{owner}:{head}"),
                None => head,
            },
            "title": input.title,
            "body": read_body_file(&input.body_file)?,
        });
        let path = format!("{}/pulls", repository_path(base_repository));
        self.send(&target, path, Some(body)).await?;
        Ok(())
    }

    async fn get_repository_clone_urls(
        &self,
        input: &GetRepositoryCloneUrlsInput,
    ) -> Result<SourceControlRepositoryCloneUrls, ForgejoCliError> {
        let target = target(
            &input.cwd,
            input.context.as_ref(),
            Some(&input.repository),
            None,
            input.host.as_deref(),
        );
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let raw: Repository = self
            .request(&target, repository_path(&repo.repository), None)
            .await
            .map_err(|mut error| {
                if error.reason.as_deref() == Some("not-found") {
                    error.user_facing_detail = Some(repository_not_found_detail(&repo.repository));
                }
                error
            })?;
        Ok(clone_urls(&raw))
    }

    async fn create_repository(
        &self,
        input: &CreateRepositoryInput,
    ) -> Result<SourceControlRepositoryCloneUrls, ForgejoCliError> {
        #[derive(Deserialize)]
        struct User {
            login: String,
        }
        let target = target(&input.cwd, None, Some(&input.repository), None, None);
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let user: User = self.request(&target, "user".to_string(), None).await?;
        let mut segments = repo.repository.split('/');
        let owner = segments.next().unwrap_or_default();
        let mut body = json!({
            "private": input.visibility == "private",
            "auto_init": false,
        });
        if let Some(name) = segments.next() {
            body["name"] = json!(name);
        }
        let path = if owner == user.login {
            "user/repos".to_string()
        } else {
            format!("orgs/{}/repos", encode_uri_component(owner))
        };
        let raw: Repository = self.request(&target, path, Some(body)).await?;
        Ok(clone_urls(&raw))
    }

    async fn get_default_branch(
        &self,
        input: &GetDefaultBranchInput,
    ) -> Result<Option<String>, ForgejoCliError> {
        let target = target(&input.cwd, input.context.as_ref(), None, None, None);
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let raw: Repository = self
            .request(&target, repository_path(&repo.repository), None)
            .await?;
        Ok(raw.default_branch)
    }

    async fn git(
        &self,
        cwd: &str,
        args: &[&str],
        allow_non_zero_exit: bool,
    ) -> Result<SourceControlProcessOutput, Failure> {
        (self.process)(SourceControlProcessInput {
            operation: "ForgejoSourceControlProvider.checkoutChangeRequest".to_string(),
            command: "git".to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: cwd.to_string(),
            spawn_cwd: None,
            stdin: None,
            on_stdout_chunk: None,
            env: None,
            allow_non_zero_exit: allow_non_zero_exit.then_some(true),
            timeout_ms: None,
            max_output_bytes: None,
            output_mode: None,
            append_truncation_marker: None,
            classify_failure: None,
            concurrency: None,
            not_found_detail: None,
        })
        .await
        .map_err(Failure::Other)
    }

    async fn checkout_change_request(
        &self,
        input: &CheckoutChangeRequestInput,
    ) -> Result<(), Failure> {
        let cwd = input.cwd.as_str();
        let context = input.context.as_ref();
        let target = target(cwd, context, None, Some(&input.reference), None);
        let repo = self.cli.resolve_repository(target.clone()).await?;
        let pull = self.get_pull(&target).await?;
        if repo.command.as_deref() == Some("fj") {
            // fj checkout cannot target a repository outside the local remotes.
            let urls: Repository = self
                .request(&target, repository_path(&repo.repository), None)
                .await?;
            let use_ssh = context
                .and_then(|context| parse_forgejo_remote(&context.remote_url))
                .is_some_and(|remote| remote.ssh);
            let url = if use_ssh {
                &urls.ssh_url
            } else {
                &urls.clone_url
            };
            let head = format!("refs/pull/{}/head", pull.number);
            self.git(cwd, &["fetch", "--", url, &head], false).await?;
            let branch = format!("pulls/{}", pull.number);
            let branch_ref = format!("refs/heads/{branch}");
            let existing = self
                .git(cwd, &["show-ref", "--verify", "--quiet", &branch_ref], true)
                .await?;
            if existing.exit_code.as_i64() == Some(0) {
                self.git(cwd, &["checkout", &branch], false).await?;
            } else {
                self.git(cwd, &["checkout", "-b", &branch, "FETCH_HEAD"], false)
                    .await?;
            }
        } else {
            let mut args: Vec<String> = ["pr", "checkout", "--host", &repo.base_url]
                .map(str::to_string)
                .to_vec();
            if let Some(user) = repo.user.filter(|user| !user.is_empty()) {
                args.extend(["--user".to_string(), user]);
            }
            args.extend([
                "--repo".to_string(),
                repo.repository,
                pull.number.to_string(),
            ]);
            self.cli
                .execute(ForgejoExecuteInput {
                    cwd: cwd.to_string(),
                    args,
                    ..Default::default()
                })
                .await?;
        }
        if input.force == Some(true) {
            let sha = pull.head.sha.as_str();
            // Non-commit server input could become git options.
            if !COMMIT_SHA.as_ref().is_some_and(|regex| regex.is_match(sha)) {
                return Err(ForgejoCliError::new(
                    repo.command.as_deref().unwrap_or("gt"),
                    cwd,
                    "Forgejo reported a pull request head that is not a commit.",
                )
                .with_reason("invalid-response")
                .into());
            }
            // Ensure an existing PR branch moves to the head commit without discarding dirty files.
            self.git(cwd, &["reset", "--keep", sha], false).await?;
        }
        Ok(())
    }
}

type ProviderFuture<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;
type ResolveContext = dyn Fn(&str, &SourceControlProviderContext) -> ProviderFuture<Option<SourceControlProviderContext>>
    + Send
    + Sync;

impl SourceControlProvider for ForgejoSourceControlProvider {
    fn kind(&self) -> &str {
        KIND
    }

    fn repository_name_from_remote_url(&self, url: &str) -> Option<Option<String>> {
        Some(repository_name_from_remote_url(url))
    }

    fn refine_repository_identity(
        &self,
        identity: RepositoryIdentity,
        resolve_context: Arc<ResolveContext>,
    ) -> ProviderFuture<RepositoryIdentity> {
        Box::pin(async move {
            refine_repository_identity(identity, &unknown_provider_of, &*resolve_context).await
        })
    }

    fn resolve_remote_web_host(
        &self,
        cwd: String,
        context: SourceControlProviderContext,
        resolve_context: Arc<ResolveContext>,
    ) -> ProviderFuture<Option<String>> {
        Box::pin(async move {
            resolve_remote_web_host(&cwd, &context, &unknown_provider_of, &*resolve_context).await
        })
    }

    fn list_change_requests(
        &self,
        input: ListChangeRequestsInput,
    ) -> ProviderFuture<Vec<ChangeRequest>> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let listed = operations.list_change_requests(&input).await;
            listed.map_err(|error| map_error("listChangeRequests", &input.cwd, error.into()))
        })
    }

    fn read_change_request_template(
        &self,
        input: ReadChangeRequestTemplateInput,
    ) -> Option<BoxFuture<'static, Option<String>>> {
        let execute_git = Arc::clone(&self.0.execute_git);
        Some(Box::pin(async move {
            server_forgejo_change_request_template::detect(
                &input.cwd,
                &input.treeish,
                |operation, cwd, args, max_bytes, append| {
                    execute_git(operation, cwd, args, max_bytes, append)
                },
            )
            .await
        }))
    }

    fn get_change_request(&self, input: GetChangeRequestInput) -> ProviderFuture<ChangeRequest> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let context = input.context.as_ref();
            let target = target(&input.cwd, context, None, Some(&input.reference), None);
            match operations.get_pull(&target).await {
                Ok(pull) => Ok(change_request(&pull)),
                Err(error) => Err(map_error("getChangeRequest", &input.cwd, error.into())),
            }
        })
    }

    fn create_change_request(&self, input: CreateChangeRequestInput) -> ProviderFuture<()> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let created = operations.create_change_request(&input).await;
            created.map_err(|failure| map_error("createChangeRequest", &input.cwd, failure))
        })
    }

    fn get_repository_clone_urls(
        &self,
        input: GetRepositoryCloneUrlsInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let urls = operations.get_repository_clone_urls(&input).await;
            urls.map_err(|error| map_error("getRepositoryCloneUrls", &input.cwd, error.into()))
        })
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> ProviderFuture<SourceControlRepositoryCloneUrls> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let urls = operations.create_repository(&input).await;
            urls.map_err(|error| map_error("createRepository", &input.cwd, error.into()))
        })
    }

    fn get_default_branch(&self, input: GetDefaultBranchInput) -> ProviderFuture<Option<String>> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let branch = operations.get_default_branch(&input).await;
            branch.map_err(|error| map_error("getDefaultBranch", &input.cwd, error.into()))
        })
    }

    fn checkout_change_request(&self, input: CheckoutChangeRequestInput) -> ProviderFuture<()> {
        let operations = Arc::clone(&self.0);
        Box::pin(async move {
            let checked_out = operations.checkout_change_request(&input).await;
            checked_out.map_err(|failure| map_error("checkoutChangeRequest", &input.cwd, failure))
        })
    }
}

#[cfg(test)]
#[path = "unfiltered_pulls_max_age_ms_tests.rs"]
pub(in crate::forge::source_control_forgejo) mod tests;
