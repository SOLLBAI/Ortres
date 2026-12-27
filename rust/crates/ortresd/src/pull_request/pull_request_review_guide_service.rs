#![allow(dead_code)]

//! Port of `apps/server/src/pullRequest/PullRequestReviewGuideService.ts`.
//!
//! Errors are wire JSON, as in `PullRequestService`. The model that writes the guide is the
//! caller's `generate_review_guide`, so nothing here starts a provider.

use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use ortres_provider::provider_core::server_text_generation_prompts::{
    ReviewGuidePromptInput, ReviewGuideStackLayer,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_shared::clone_url::without_remote_url_credentials;
use ortres_shared::js_text::js_trim;
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::{
    ModelSelection, ServerProvider, ServerSettings, resolve_review_guide_model_selection,
};
use ortres_store::errors::{PersistenceSqlError, PullRequestReviewGuideRepositoryError};
use ortres_store::pull_request_review_guides::{
    PullRequestReviewGuideRepository, ThreadPullRequestKey,
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::sync::watch;

use super::pull_request_review_guide_input::review_guide_input_from_pull_request;
use super::pull_request_review_guide_normalize::{
    ReviewGuideChange, normalize_review_guide, parse_review_guide_change,
};
use super::pull_request_service::caller_context::fork;
use super::pull_request_service::effect_cache::{Clock, Read, lock};
use super::pull_request_service::pull_request_merge_event::{ProjectShells, PullRequestService};
use super::pull_request_service::refresh_after_turn::StackOptions;
use super::pull_request_service::verdict_labels::{operation_error, operation_error_caused_by};
use super::pull_request_sync_key::{
    PullRequestRef, own_pull_request_repositories, pull_request_sync_key,
};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::forge::source_control_forgejo::shared_definition as forgejo;
use crate::forge::source_control_github::shared_definition as github;
use crate::forge::source_control_gitlab::shared_definition as gitlab;
use crate::forge::source_control_tanstack_source::shared_definition as tanstack_source;
use crate::git_command_error::context_error;
use crate::git_execute::{
    DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT, GitFailure, GitRun, execute_git,
};
use crate::git_worktree_run::remove_worktree;
use crate::iso;
use crate::server_source_control_provider::{RepositoryIdentity, RepositoryIdentityLocator};

const GENERATE: &str = "generateReviewGuide";
const NETWORK_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const UNWRITTEN: &str = "The review guide could not be written.";

/// The parts of `PullRequestService` the guides read.
pub trait ReviewGuidePullRequests: Send + Sync {
    fn detail<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>>;
    fn activity<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>>;
    fn stack<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>>;
    fn invalidate<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, ()>;
}

impl ReviewGuidePullRequests for PullRequestService {
    fn detail<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>> {
        Box::pin(PullRequestService::detail(self, input))
    }

    fn activity<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>> {
        Box::pin(PullRequestService::activity(self, input))
    }

    fn stack<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, Read<Value>> {
        Box::pin(PullRequestService::stack(
            self,
            input,
            StackOptions::default(),
        ))
    }

    fn invalidate<'a>(&'a self, input: &'a Value) -> BoxFuture<'a, ()> {
        Box::pin(PullRequestService::invalidate(self, input, false))
    }
}

/// `PullRequestReviewGuideRepository`, whose Rust port borrows a connection.
pub trait ReviewGuideStore: Send + Sync {
    fn get(
        &self,
        key: &ThreadPullRequestKey,
    ) -> Result<Option<Value>, PullRequestReviewGuideRepositoryError>;
    fn put(
        &self,
        key: &ThreadPullRequestKey,
        guide: &Value,
    ) -> Result<(), PullRequestReviewGuideRepositoryError>;
}

pub struct SqliteReviewGuides(pub Mutex<Connection>);

impl ReviewGuideStore for SqliteReviewGuides {
    fn get(
        &self,
        key: &ThreadPullRequestKey,
    ) -> Result<Option<Value>, PullRequestReviewGuideRepositoryError> {
        PullRequestReviewGuideRepository::new(&lock(&self.0)).get(key)
    }

    fn put(
        &self,
        key: &ThreadPullRequestKey,
        guide: &Value,
    ) -> Result<(), PullRequestReviewGuideRepositoryError> {
        PullRequestReviewGuideRepository::new(&lock(&self.0)).put(key, guide)
    }
}

pub struct GitCall {
    pub operation: &'static str,
    pub cwd: String,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub max_output: usize,
}

impl GitCall {
    fn new(operation: &'static str, cwd: &str, args: &[&str]) -> Self {
        Self {
            operation,
            cwd: cwd.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout: DEFAULT_TIMEOUT,
            max_output: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }

    fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

/// The parts of `GitVcsDriver` the guides use. An error is the encoded `GitCommandError`.
pub trait ReviewGuideGit: Send + Sync {
    /// `execute`, for its standard output.
    fn execute(&self, call: GitCall) -> BoxFuture<'_, Result<String, Value>>;
    /// `removeWorktree`, forced.
    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>>;
}

/// Runs the Git executable it names.
pub struct GitDriver(pub String);

fn git_error(failure: GitFailure, operation: &str, cwd: &str, args: &[String]) -> Value {
    match failure {
        GitFailure::Error(error) => error,
        GitFailure::HandBack => context_error(operation, cwd, args, "Failed to spawn Git process."),
    }
}

impl ReviewGuideGit for GitDriver {
    fn execute(&self, call: GitCall) -> BoxFuture<'_, Result<String, Value>> {
        Box::pin(async move {
            let mut run = GitRun::new(call.operation, &call.cwd, call.args);
            run.timeout = Some(call.timeout);
            run.max_output = call.max_output;
            match execute_git(&self.0, &run).await {
                Ok(result) => Ok(result.stdout),
                Err(failure) => Err(git_error(failure, run.operation, run.cwd, &run.args)),
            }
        })
    }

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), Value>> {
        Box::pin(async move {
            remove_worktree(&self.0, cwd, path, true)
                .await
                .map_err(|failure| {
                    let args = ["worktree", "remove", "--force", path].map(str::to_owned);
                    git_error(failure, "GitVcsDriver.removeWorktree", cwd, &args)
                })
        })
    }
}

/// `ReviewGuideGenerationInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewGuideGeneration {
    pub cwd: String,
    pub project_cwd: String,
    pub model_selection: ModelSelection,
    pub project_id: String,
    pub prompt: ReviewGuidePromptInput,
}

/// `TextGeneration.generateReviewGuide`.
pub type GenerateReviewGuide = Arc<
    dyn Fn(ReviewGuideGeneration) -> BoxFuture<'static, Result<Value, TextGenerationError>>
        + Send
        + Sync,
>;
type GetSettings = Arc<dyn Fn() -> BoxFuture<'static, Result<ServerSettings, Value>> + Send + Sync>;
type GetProviders = Arc<dyn Fn() -> BoxFuture<'static, Vec<ServerProvider>> + Send + Sync>;

/// The services `make` takes from its context.
pub struct PullRequestReviewGuideDependencies {
    pub pull_requests: Arc<dyn ReviewGuidePullRequests>,
    pub guides: Arc<dyn ReviewGuideStore>,
    pub projects: Arc<dyn ProjectShells>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    /// `ServerSettingsService.getSettings`.
    pub get_settings: GetSettings,
    /// `ProviderRegistry.getProviders`.
    pub get_providers: GetProviders,
    pub generate_review_guide: GenerateReviewGuide,
    pub git: Arc<dyn ReviewGuideGit>,
    /// `ServerConfig.worktreesDir`.
    pub worktrees_dir: String,
    /// Milliseconds since the epoch.
    pub clock: Clock,
}

/// Why a run stopped before its guide was stored.
enum Stop {
    /// The service closed, which interrupts its runs.
    Closed,
    Failed(Value),
}

struct Project {
    key: ThreadPullRequestKey,
    workspace_root: String,
    identity: Option<RepositoryIdentity>,
}

struct Run {
    input: Value,
    project_id: String,
    key: ThreadPullRequestKey,
    run_key: String,
    workspace_root: String,
    locator: RepositoryIdentityLocator,
    detail: Value,
    head_sha: String,
    id: u64,
    /// The claim this run made; another claim replaces it.
    running: Arc<Value>,
}

/// What a run leaves in the workspace, released when its scope ends.
#[derive(Default)]
struct Scratch {
    base_ref: Option<String>,
    directory: Option<TempDir>,
    worktree: Option<String>,
}

struct Checkout {
    path: String,
    base_commit: String,
    stack: Vec<ReviewGuideStackLayer>,
}

struct Inner {
    dependencies: PullRequestReviewGuideDependencies,
    runs: Mutex<HashMap<String, Arc<Value>>>,
    run_counter: AtomicU64,
    /// Serializes claims and guide writes, so a newer claim cannot steal ownership between
    /// checking and storing.
    ownership: tokio::sync::Mutex<()>,
    closing: watch::Sender<bool>,
    active: watch::Sender<usize>,
}

/// `PullRequestReviewGuideService`.
#[derive(Clone)]
pub struct PullRequestReviewGuideService(Arc<Inner>);

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn key_string(key: &ThreadPullRequestKey) -> String {
    format!("{}/{}#{}", key.host, key.repository, key.number)
}

fn is_commit_hash(sha: &str) -> bool {
    (7..=64).contains(&sha.len())
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn refused(detail: &str) -> Value {
    operation_error(GENERATE, detail)
}

/// The encoded cause of a store failure. TypeScript's SQL error names no detail of its own.
fn store_cause(error: &PullRequestReviewGuideRepositoryError) -> Value {
    match error.downcast_ref::<PersistenceSqlError>() {
        Some(sql) => json!({
            "name": "PersistenceSqlError",
            "message": format!("SQL error in {}", sql.operation),
        }),
        None => json!({ "name": "PersistenceDecodeError", "message": error.to_string() }),
    }
}

fn error_detail(error: &Value) -> &str {
    text(error, "detail")
}

/// `failureDetail`.
fn failure_detail(error: &Value) -> String {
    error["detail"].as_str().unwrap_or(UNWRITTEN).to_owned()
}

/// `changeRequestHeadRef` of the provider's definition; the other hosts publish no such ref.
pub(crate) fn change_request_head_ref(provider: &str, number: i64) -> Option<String> {
    let number = u64::try_from(number).ok()?;
    match provider {
        github::KIND => Some(github::Definition::new().change_request_head_ref(number)),
        gitlab::KIND => Some(gitlab::Definition::new().change_request_head_ref(number)),
        forgejo::KIND => Some(forgejo::change_request_head_ref(number)),
        tanstack_source::KIND => {
            Some(tanstack_source::Definition::new().change_request_head_ref(number))
        }
        _ => None,
    }
}

/// `make`.
pub fn make(dependencies: PullRequestReviewGuideDependencies) -> PullRequestReviewGuideService {
    PullRequestReviewGuideService(Arc::new(Inner {
        dependencies,
        runs: Mutex::default(),
        run_counter: AtomicU64::new(0),
        ownership: tokio::sync::Mutex::default(),
        closing: watch::Sender::new(false),
        active: watch::Sender::new(0),
    }))
}

impl PullRequestReviewGuideService {
    /// `get`: a `PullRequestReviewGuideResult`.
    pub async fn get(&self, input: &Value) -> Read<Value> {
        let project = self.0.key_for(input).await?;
        let run = lock(&self.0.runs).get(&key_string(&project.key)).cloned();
        let guide = self.0.read_stored(&project.key)?;
        let detail = self.0.dependencies.pull_requests.detail(input).await?;
        Ok(json!({
            "guide": guide,
            "run": run.as_deref(),
            "currentHeadSha": detail["headSha"],
        }))
    }

    /// `generate`: starts a run unless this head already has one, and answers at once.
    pub async fn generate(&self, input: &Value) -> Read<Value> {
        let inner = &self.0;
        let settings = (inner.dependencies.get_settings)().await.map_err(|cause| {
            operation_error_caused_by(GENERATE, "Could not read the server settings.", cause)
        })?;
        if settings.get("reviewGuidesEnabled") != Some(&Value::Bool(true)) {
            return Err(refused(
                "Review guides are off. Turn them on in Settings → Source control & issues.",
            ));
        }
        let project = inner.key_for(input).await?;
        let locator = inner.require_own_repository(&project)?;
        let run_key = key_string(&project.key);
        let pull_requests = &inner.dependencies.pull_requests;
        pull_requests
            .invalidate(&json!({ "reference": input }))
            .await;
        let stored = inner.read_stored(&project.key)?;
        let detail = pull_requests.detail(input).await?;
        let Some(head_sha) = detail["headSha"].as_str().map(str::to_owned) else {
            return Err(refused(
                "This host did not report the pull request's head commit.",
            ));
        };
        let running = Arc::new(json!({
            "_tag": "Running",
            "headSha": head_sha,
            "startedAt": inner.now_iso(),
        }));
        // Claim atomically and re-read the head so stale clicks cannot replace a newer head's run.
        let claimed = {
            let _held = inner.ownership.lock().await;
            let latest = pull_requests.detail(input).await?;
            if latest["headSha"].as_str() != Some(head_sha.as_str()) {
                return Err(refused(
                    "The pull request changed while the guide was starting. Try again.",
                ));
            }
            let mut runs = lock(&inner.runs);
            match runs.get(&run_key) {
                Some(existing)
                    if existing["_tag"] == "Running" && existing["headSha"] == head_sha =>
                {
                    Arc::clone(existing)
                }
                _ => {
                    runs.insert(run_key.clone(), Arc::clone(&running));
                    Arc::clone(&running)
                }
            }
        };
        let started = Arc::ptr_eq(&claimed, &running);
        let answer = json!({
            "guide": stored,
            "run": *claimed,
            "currentHeadSha": head_sha,
            "started": started,
        });
        if started {
            self.start(Run {
                input: input.clone(),
                project_id: text(input, "projectId").to_owned(),
                key: project.key,
                run_key,
                workspace_root: project.workspace_root,
                locator,
                detail,
                head_sha,
                id: inner.run_counter.fetch_add(1, Ordering::Relaxed),
                running,
            });
        }
        Ok(answer)
    }

    /// Runs outlive the request that started them and keep its verified account.
    fn start(&self, run: Run) {
        let inner = Arc::clone(&self.0);
        inner.active.send_modify(|active| *active += 1);
        fork(async move {
            let next = match inner.write(&run).await {
                Ok(()) | Err(Stop::Closed) => None,
                Err(Stop::Failed(error)) => {
                    tracing::warn!(
                        key = %run.run_key,
                        cause = %error,
                        "Review guide generation failed"
                    );
                    Some(json!({
                        "_tag": "Failed",
                        "headSha": run.head_sha,
                        "failedAt": inner.now_iso(),
                        "detail": failure_detail(&error),
                    }))
                }
            };
            inner.finish(&run, next);
            inner.active.send_modify(|active| *active -= 1);
        });
    }

    /// Waits until no run is left.
    async fn settle(&self) {
        let mut active = self.0.active.subscribe();
        // The sender lives in `self`, so the wait cannot fail.
        let _ = active.wait_for(|active| *active == 0).await;
    }

    /// The end of the service's scope: interrupts its runs and waits for their scratch checkouts
    /// to be removed.
    pub async fn close(&self) {
        self.0.closing.send_replace(true);
        self.settle().await;
    }
}

impl Inner {
    fn now_iso(&self) -> String {
        iso::format((self.dependencies.clock)() as f64).unwrap_or_default()
    }

    fn owns(&self, run: &Run) -> bool {
        lock(&self.runs)
            .get(&run.run_key)
            .is_some_and(|current| Arc::ptr_eq(current, &run.running))
    }

    fn finish(&self, run: &Run, next: Option<Value>) {
        let mut runs = lock(&self.runs);
        if !runs
            .get(&run.run_key)
            .is_some_and(|current| Arc::ptr_eq(current, &run.running))
        {
            return;
        }
        match next {
            None => runs.remove(&run.run_key),
            Some(next) => runs.insert(run.run_key.clone(), Arc::new(next)),
        };
    }

    async fn key_for(&self, input: &Value) -> Read<Project> {
        let project_id = text(input, "projectId").to_owned();
        let shell = self
            .dependencies
            .projects
            .get_shell(project_id.clone())
            .await
            .unwrap_or_default();
        let identity = shell
            .as_ref()
            .and_then(|shell| serde_json::from_value(shell["repositoryIdentity"].clone()).ok());
        let reference = PullRequestRef {
            project_id,
            host: input["host"].as_str().map(str::to_owned),
            repository: text(input, "repository").to_owned(),
            number: input["number"].as_i64().unwrap_or_default(),
        };
        let key = pull_request_sync_key(
            &self.dependencies.definitions,
            &reference,
            identity.as_ref(),
        );
        match (key, shell) {
            (Some(key), Some(shell)) => Ok(Project {
                key,
                workspace_root: text(&shell, "workspaceRoot").to_owned(),
                identity,
            }),
            _ => Err(operation_error(
                "reviewGuide",
                "Could not identify this pull request's host.",
            )),
        }
    }

    fn require_own_repository(&self, project: &Project) -> Read<RepositoryIdentityLocator> {
        own_pull_request_repositories(&self.dependencies.definitions, project.identity.as_ref())
            .into_iter()
            .find(|own| {
                own.host == project.key.host && own.repository == project.key.repository
            })
            .map(|own| own.locator)
            .ok_or_else(|| {
                refused(
                    "Guides are written from this project's checkout, and this pull request is in another repository. Write it from a project that is a checkout of that repository.",
                )
            })
    }

    fn read_stored(&self, key: &ThreadPullRequestKey) -> Read<Option<Value>> {
        self.dependencies.guides.get(key).map_err(|error| {
            operation_error_caused_by(
                "reviewGuide",
                "Could not read the stored review guide.",
                store_cause(&error),
            )
        })
    }

    /// Stops `work` when the service closes. A panic is a defect, which fails the run.
    async fn or_closed<T>(
        &self,
        work: impl Future<Output = Result<T, Value>> + Send,
    ) -> Result<T, Stop> {
        let mut closing = self.closing.subscribe();
        let closed = async { closing.wait_for(|closing| *closing).await.is_ok() };
        tokio::select! {
            biased;
            _ = closed => Err(Stop::Closed),
            result = AssertUnwindSafe(work).catch_unwind() => match result {
                Ok(result) => result.map_err(Stop::Failed),
                Err(_) => Err(Stop::Failed(
                    json!({ "_tag": "Defect", "message": "The review guide run panicked." }),
                )),
            },
        }
    }

    async fn git(&self, operation: &'static str, cwd: &str, args: &[&str]) -> Read<String> {
        self.dependencies
            .git
            .execute(GitCall::new(operation, cwd, args))
            .await
    }

    /// `GitVcsDriver.resolveCommit`.
    async fn resolve_commit(&self, cwd: &str, revision: &str) -> Read<String> {
        let commit = format!("{revision}^{{commit}}");
        let stdout = self
            .git(
                "GitVcsDriver.resolveCommit",
                cwd,
                &["rev-parse", "--verify", &commit],
            )
            .await?;
        Ok(js_trim(&stdout).to_owned())
    }

    async fn has_url(&self, cwd: &str, args: &[&str], url: &str) -> bool {
        self.git("PullRequestReviewGuideService.remoteUrl", cwd, args)
            .await
            .is_ok_and(|stdout| {
                let first = stdout.split('\n').next().unwrap_or_default();
                without_remote_url_credentials(js_trim(first)) == url
            })
    }

    /// Identity names can be stale; the identity keeps a remote's URL before or after insteadOf.
    async fn find_remote(
        &self,
        cwd: &str,
        locator: &RepositoryIdentityLocator,
    ) -> Read<Option<String>> {
        let listed = self
            .git(
                "PullRequestReviewGuideService.listRemotes",
                cwd,
                &["remote"],
            )
            .await?;
        let others = listed
            .split('\n')
            .filter(|name| !name.is_empty() && *name != locator.remote_name);
        for name in std::iter::once(locator.remote_name.as_str()).chain(others) {
            let key = format!("remote.{name}.url");
            let get_url = ["remote", "get-url", "--", name];
            let get_config = ["config", "--get-all", key.as_str()];
            let (rewritten, configured) = tokio::join!(
                self.has_url(cwd, &get_url, &locator.remote_url),
                self.has_url(cwd, &get_config, &locator.remote_url),
            );
            if rewritten || configured {
                return Ok(Some(name.to_owned()));
            }
        }
        Ok(None)
    }

    async fn fetch(&self, cwd: &str, remote: &str, refspec: &str) -> Read<()> {
        let call = GitCall::new(
            "PullRequestReviewGuideService.fetch",
            cwd,
            &["fetch", "--quiet", "--no-tags", "--", remote, refspec],
        );
        self.dependencies
            .git
            .execute(call.timeout(NETWORK_TIMEOUT))
            .await
            .map(|_| ())
    }

    /// `resolveHead`: `rev-parse` prefers same-named branches and tags over short hashes.
    async fn resolve_head(&self, cwd: &str, sha: &str) -> Read<String> {
        let commit = self.resolve_commit(cwd, sha).await?;
        if commit.starts_with(sha) {
            return Ok(commit);
        }
        Err(refused(&format!(
            "{sha} names {commit} here, a branch or tag rather than the commit."
        )))
    }

    async fn fetch_and_resolve(
        &self,
        cwd: &str,
        remote: &str,
        refspec: &str,
        sha: &str,
    ) -> Read<String> {
        self.fetch(cwd, remote, refspec).await?;
        self.resolve_head(cwd, sha).await
    }

    /// `fetchHead`: the commit a reported head names, from the first source that has it.
    async fn fetch_head(
        &self,
        run: &Run,
        remote: &str,
        number: i64,
        reported_sha: &str,
        branch: &str,
    ) -> Read<String> {
        let cwd = run.workspace_root.as_str();
        let sha = reported_sha.to_lowercase();
        if !is_commit_hash(&sha) {
            return Err(refused(&format!(
                "The host reported a head for #{number} that is not a commit hash."
            )));
        }
        let mut failures = Vec::new();
        let mut failed = |source: &str, error: &Value| {
            failures.push(format!("{source}: {}", error_detail(error)))
        };
        match self.resolve_head(cwd, &sha).await {
            Ok(commit) => return Ok(commit),
            Err(error) => failed("local objects", &error),
        }
        if sha.len() == 40 || sha.len() == 64 {
            match self.fetch_and_resolve(cwd, remote, &sha, &sha).await {
                Ok(commit) => return Ok(commit),
                Err(error) => failed("the commit", &error),
            }
        }
        let branch_ref = format!("refs/heads/{branch}");
        let from_branch = async {
            self.git(
                "PullRequestReviewGuideService.checkHeadBranch",
                cwd,
                &["check-ref-format", &branch_ref],
            )
            .await?;
            self.fetch_and_resolve(cwd, remote, &branch_ref, &sha).await
        };
        match from_branch.await {
            Ok(commit) => return Ok(commit),
            Err(error) => failed(&format!("branch {branch}"), &error),
        }
        if let Some(head_ref) = change_request_head_ref(text(&run.detail, "provider"), number) {
            match self.fetch_and_resolve(cwd, remote, &head_ref, &sha).await {
                Ok(commit) => return Ok(commit),
                Err(error) => failed(&head_ref, &error),
            }
        }
        Err(refused(&format!(
            "Could not find head {sha} of #{number}. {}",
            failures.join(" ")
        )))
    }

    async fn stack_layer(&self, run: &Run, remote: &str, layer: &Value) -> ReviewGuideStackLayer {
        let number = layer["number"].as_i64().unwrap_or_default();
        let head_sha = if Some(number) == run.detail["number"].as_i64() {
            Some(run.head_sha.clone())
        } else if let Some(sha) = layer["headSha"].as_str() {
            self.fetch_head(run, remote, number, sha, text(layer, "headBranch"))
                .await
                .inspect_err(|error| {
                    tracing::info!(
                        layer = number,
                        detail = error_detail(error),
                        "Review guide could not read a stack layer's head"
                    );
                })
                .ok()
        } else {
            None
        };
        ReviewGuideStackLayer {
            number,
            title: layer["title"].as_str().map(str::to_owned),
            head_sha,
            state: text(layer, "state").to_owned(),
        }
    }

    /// `checkoutHead`. What it creates goes into `scratch`, also when it fails part way.
    async fn checkout_head(
        &self,
        run: &Run,
        stack: &Value,
        scratch: &Mutex<Scratch>,
    ) -> Read<Checkout> {
        let cwd = run.workspace_root.as_str();
        let Some(remote) = self.find_remote(cwd, &run.locator).await? else {
            return Err(refused(
                "This project's checkout no longer has a remote for the pull request's repository.",
            ));
        };
        let remote = remote.as_str();
        // Reject invalid branch names and refspec operators before fetching host-provided names.
        let base_branch = text(&run.detail, "baseBranch");
        self.git(
            "PullRequestReviewGuideService.checkBaseBranch",
            cwd,
            &["check-ref-format", "--branch", base_branch],
        )
        .await?;
        if base_branch.starts_with('+') || base_branch.contains(':') {
            return Err(refused(
                "The pull request's base branch name is not one git can fetch.",
            ));
        }
        // FETCH_HEAD is workspace-global; isolate this run's base from concurrent fetches.
        let base_ref = format!("refs/t3/review-guide/{}/base", run.id);
        self.fetch(
            cwd,
            remote,
            &format!("+refs/heads/{base_branch}:{base_ref}"),
        )
        .await?;
        lock(scratch).base_ref = Some(base_ref.clone());
        let base_tip = self.resolve_commit(cwd, &base_ref).await?;
        let number = run.detail["number"].as_i64().unwrap_or_default();
        let head = self
            .fetch_head(
                run,
                remote,
                number,
                &run.head_sha,
                text(&run.detail, "headBranch"),
            )
            .await?;
        let layers = stack["layers"].as_array().map_or(&[][..], Vec::as_slice);
        let mut described = Vec::with_capacity(layers.len());
        for layer in layers {
            described.push(self.stack_layer(run, remote, layer));
        }
        let stack = futures::stream::iter(described)
            .buffered(4)
            .collect::<Vec<_>>()
            .await;
        let directory = tempfile::Builder::new()
            .prefix("review-guide-")
            .tempdir_in(Path::new(&self.dependencies.worktrees_dir))
            .map_err(|error| json!({ "_tag": "PlatformError", "message": error.to_string() }))?;
        let path = format!("{}/checkout", directory.path().display());
        lock(scratch).directory = Some(directory);
        // Scratch checkout for reading the change: repository hooks (installs, LFS) only slow or
        // fail it.
        let add = GitCall::new(
            "PullRequestReviewGuideService.addWorktree",
            cwd,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "worktree",
                "add",
                "--detach",
                "--quiet",
                &path,
                &head,
            ],
        );
        self.dependencies
            .git
            .execute(add.timeout(NETWORK_TIMEOUT))
            .await?;
        lock(scratch).worktree = Some(path.clone());
        let merge_base = self
            .git(
                "PullRequestReviewGuideService.mergeBase",
                &path,
                &["merge-base", &base_tip, "HEAD"],
            )
            .await?;
        Ok(Checkout {
            path,
            base_commit: js_trim(&merge_base).to_owned(),
            stack,
        })
    }

    async fn diff(&self, cwd: &str, args: &[&str], range: &str) -> Read<String> {
        // Override user diff prefixes so the parser can find headers.
        let mut all = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--src-prefix=a/",
            "--dst-prefix=b/",
        ];
        all.extend_from_slice(args);
        all.push(range);
        let mut call = GitCall::new("PullRequestReviewGuideService.readChange", cwd, &all)
            .timeout(Duration::from_secs(60));
        call.max_output = 64 * 1024 * 1024;
        self.dependencies.git.execute(call).await
    }

    async fn read_change(&self, cwd: &str, base_commit: &str) -> Read<ReviewGuideChange> {
        let range = format!("{base_commit}...HEAD");
        let (name_only, patch) = tokio::try_join!(
            self.diff(cwd, &["--name-only", "-z"], &range),
            self.diff(
                cwd,
                &[
                    "--unified=0",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv"
                ],
                &range,
            ),
        )?;
        Ok(parse_review_guide_change(&name_only, &patch))
    }

    /// The finalizers of a run's scope, last first. Each is tried whatever the others did.
    async fn release(&self, cwd: &str, scratch: Mutex<Scratch>) {
        let Scratch {
            base_ref,
            directory,
            worktree,
        } = scratch
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(path) = worktree
            && let Err(error) = self.dependencies.git.remove_worktree(cwd, &path).await
        {
            tracing::warn!(cause = %error, "Review guide checkout was not removed");
        }
        if let Some(directory) = directory {
            let removed = tokio::task::spawn_blocking(move || directory.close()).await;
            if !matches!(removed, Ok(Ok(()))) {
                tracing::warn!("Review guide folder was not removed");
            }
        }
        if let Some(base_ref) = base_ref
            && let Err(error) = self
                .git(
                    "PullRequestReviewGuideService.dropBaseRef",
                    cwd,
                    &["update-ref", "-d", &base_ref],
                )
                .await
        {
            tracing::warn!(cause = %error, "Review guide base ref was not dropped");
        }
    }

    async fn write(&self, run: &Run) -> Result<(), Stop> {
        let dependencies = &self.dependencies;
        let (activity, settings, providers, stack) = self
            .or_closed(async {
                tokio::try_join!(
                    dependencies.pull_requests.activity(&run.input),
                    (dependencies.get_settings)(),
                    async { Ok((dependencies.get_providers)().await) },
                    async {
                        Ok(dependencies
                            .pull_requests
                            .stack(&run.input)
                            .await
                            .unwrap_or_default())
                    },
                )
            })
            .await?;
        let project_id = run.project_id.as_str();
        let project_settings =
            resolve_project_settings(&settings, Some(project_id), None, None).settings;
        let model_selection = resolve_review_guide_model_selection(
            &project_settings,
            Some(&providers),
            Some(project_id),
        );
        let scratch = Mutex::new(Scratch::default());
        let written = self
            .or_closed(async {
                let checkout = self.checkout_head(run, &stack, &scratch).await?;
                let mut prompt = review_guide_input_from_pull_request(
                    &run.detail,
                    &activity,
                    checkout.base_commit.clone(),
                );
                prompt.instructions = project_settings
                    .get("reviewGuideInstructions")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                prompt.stack = Some(checkout.stack);
                let generation = (dependencies.generate_review_guide)(ReviewGuideGeneration {
                    cwd: checkout.path.clone(),
                    project_cwd: run.workspace_root.clone(),
                    model_selection: model_selection.clone(),
                    project_id: run.project_id.clone(),
                    prompt,
                });
                tokio::try_join!(
                    async {
                        generation.await.map_err(|error| {
                            json!({
                                "_tag": "TextGenerationError",
                                "operation": error.operation,
                                "detail": error.detail,
                            })
                        })
                    },
                    self.read_change(&checkout.path, &checkout.base_commit),
                )
            })
            .await;
        self.release(&run.workspace_root, scratch).await;
        let (generated, change) = written?;
        let mut guide = Map::new();
        guide.insert("headSha".to_owned(), json!(run.head_sha));
        guide.insert("generatedAt".to_owned(), json!(self.now_iso()));
        guide.insert("modelSelection".to_owned(), json!(model_selection));
        if let Value::Object(normalized) = normalize_review_guide(&generated, &change) {
            guide.extend(normalized);
        }
        let guide = Value::Object(guide);
        self.or_closed(async {
            let _held = self.ownership.lock().await;
            if self.owns(run) {
                dependencies
                    .guides
                    .put(&run.key, &guide)
                    .map_err(|error| store_cause(&error))?;
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
#[path = "pull_request_review_guide_service_tests.rs"]
mod tests;
