//! `git.preparePullRequestThread`: the handler of `apps/server/src/ws.ts`, `ensureGit` and the
//! checkout lease of `GitWorkflowService.ts`, and `preparePullRequestThread` of `GitManager.ts`.
//! It makes branches and worktrees in the user's repository: whatever must be left to Node is
//! left to it before the first write.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::branch_names::sanitize_branch_fragment;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde_json::{Value, json};

use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::forge::source_control_github::server_git_hub_repository_resolution::is_ssh_remote_url;
use crate::git_command_error::{context_error, exit_error};
use crate::git_execute::{GitFailure, GitRun};
use crate::git_resolve_pull_request::{
    normalize_pull_request_reference, provider_failure, to_resolved_pull_request,
    unresolved_repository,
};
use crate::git_worktree_run::{
    CreateWorktreeInput, CreateWorktreeOptions, create_worktree_claimed, plans_plain_parent,
    reads_project_file,
};
use crate::list_refs::{has_project_vcs_config, trim_ascii};
use crate::methods::{Deferred, hand_back_because};
use crate::nested_defect::{caused_by, defect};
use crate::pull_request::pull_request_review_guide_service::change_request_head_ref;
use crate::server_source_control_host::SourceControlGitRemoteBranch;
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, GetChangeRequestInput, GetRepositoryCloneUrlsInput,
    SourceControlProviderError,
};
use crate::source_control::server_source_control_host::git::{
    HostGit, LeaseCheck, checkout_still_held, under_checkout,
};
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;
use crate::vcs_driver_registry::VcsDriverRegistry;
use crate::vcs_write::WorktreePlan;
use crate::workspace::workspace_lease::outlive;
use crate::worktree_checkout_cache::WorktreeCheckoutCache;

const OPERATION: &str = "preparePullRequestThread";
const WORKFLOW_OPERATION: &str = "GitWorkflowService.preparePullRequestThread";
const CHECKED_OUT_HERE: &str = "This PR branch is already checked out in the main repo. Use Local, or switch the main repo off that branch before creating a worktree thread.";

const LEFT: &str = "The request was interrupted before anything was changed.";
const NOT_AFTER_WRITES: &str = "The worktree could not be prepared. Try again.";
const LEASE_LOST: &str = "The server's lock on this checkout was lost.";

/// One request at a time for a pull request's worktree: a retry would otherwise be handed the
/// worktree the first request is still filling.
static WORKTREE_TURNS: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// Longer than a slow checkout; a hook that hangs must not leave later requests silent.
const TURN_LIMIT: Duration = Duration::from_secs(5 * 60);
const STILL_PREPARING: &str =
    "Another request is still preparing a worktree for this pull request. Try again.";

/// `None`: the request ahead took longer than `TURN_LIMIT`.
async fn worktree_turn(key: String) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let turn = {
        let mut turns = WORKTREE_TURNS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        turns.retain(|_, turn| turn.strong_count() > 0);
        turns.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
            let turn = Arc::default();
            turns.insert(key, Arc::downgrade(&turn));
            turn
        })
    };
    tokio::time::timeout(TURN_LIMIT, turn.lock_owned())
        .await
        .ok()
}

static HEAD_SHA: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("(?i)^[0-9a-f]{7,64}$").ok());

/// `GitPreparePullRequestThreadInput`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparePullRequestThreadInput {
    pub cwd: String,
    pub reference: String,
    pub local: bool,
    pub thread_id: Option<String>,
}

impl PreparePullRequestThreadInput {
    /// `None` is a payload Node refuses.
    pub fn read(payload: &Value) -> Option<Self> {
        let trimmed = |value: &Value| {
            let text = js_trim(value.as_str()?);
            (!text.is_empty()).then(|| text.to_owned())
        };
        Some(Self {
            cwd: trimmed(payload.get("cwd")?)?,
            reference: trimmed(payload.get("reference")?)?,
            local: match payload.get("mode")?.as_str()? {
                "local" => true,
                "worktree" => false,
                _ => return None,
            },
            thread_id: match payload.get("threadId") {
                None => None,
                Some(value) => Some(trimmed(value)?),
            },
        })
    }
}

/// `worktreeCreationOptions`, with the folders `createWorktree` of the driver knows itself.
pub type PullRequestWorktreePlan = WorktreePlan;

/// A lease of Node's; dropping it gives it back too.
pub trait Lease: Send {
    fn check(&self) -> LeaseCheck;
    fn release(self: Box<Self>) -> BoxFuture<'static, ()>;
}

/// What Node still owns around this method.
pub trait PreparePullRequestInputs: Send + Sync {
    /// `assertCheckoutIdle` of `sharedCheckoutGuard.ts`; a hand-back where it does not pass.
    fn assert_checkout_idle<'a>(
        &'a self,
        operation: &'a str,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<(), Failure>>;

    /// `withCheckoutLease` on the root of `cwd`'s repository.
    fn with_checkout_lease<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>>;

    /// No lock: its give-back makes Node forget what it knows of the repository's refs, as
    /// `withListRefsInvalidation` does after each of Node's writes.
    fn with_ref_writes<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn Lease>, Failure>>;

    /// `refreshStatusUpstream` of `statusDetails`; its failures are only logged.
    fn refresh_status_upstream<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()>;

    /// Asked before anything is written; a hand-back where Node cannot say, or where it could not
    /// run the thread's setup script.
    fn worktree_creation_options<'a>(
        &'a self,
        cwd: &'a str,
        thread_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<PullRequestWorktreePlan, Failure>>;

    /// The clone cache of `fastWorktreeCheckout`, where checkouts can be cloned.
    fn checkout_cache(&self) -> Option<Arc<WorktreeCheckoutCache>> {
        None
    }

    /// `ProjectSetupScriptRunner.runForThread`, its failure as text.
    fn run_for_thread<'a>(
        &'a self,
        thread_id: &'a str,
        project_cwd: &'a str,
        worktree_path: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;

    /// `GitManager.invalidateStatus`. Not async: it also runs when the request is dropped.
    fn invalidate_status(&self, cwd: &str);

    /// `refreshGitStatus` of `ws.ts`.
    fn refresh_git_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()>;
}

#[derive(Clone)]
pub struct PreparePullRequestServices {
    pub vcs: Arc<VcsDriverRegistry>,
    pub providers: Arc<SourceControlProviderRegistry>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
    pub git: Arc<HostGit>,
    pub inputs: Arc<dyn PreparePullRequestInputs>,
}

/// A failure of one step, kept so that it can also be the cause of a later one.
#[derive(Debug)]
enum Fault {
    /// An encoded `GitCommandError`, `GitManagerError` or `GitPullRequestMaterializationError`.
    Git(Value),
    Provider(Box<SourceControlProviderError>),
}

impl From<Value> for Fault {
    fn from(error: Value) -> Self {
        Self::Git(error)
    }
}

impl From<SourceControlProviderError> for Fault {
    fn from(error: SourceControlProviderError) -> Self {
        Self::Provider(Box::new(error))
    }
}

impl From<Fault> for Failure {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Git(error) => Failure::Fail(error),
            Fault::Provider(error) => provider_failure(*error),
        }
    }
}

impl Fault {
    fn defect(&self) -> Value {
        match self {
            Self::Git(error) if error["_tag"] == "GitManagerError" => {
                let message = format!(
                    "Git manager failed in {}: {}",
                    error["operation"].as_str().unwrap_or_default(),
                    error["detail"].as_str().unwrap_or_default()
                );
                error_defect("GitManagerError", &message)
            }
            Self::Git(error) => defect(error),
            Self::Provider(error) => match &error.cause {
                Some(cause) => caused_by(
                    error.tag(),
                    &error.message(),
                    defect(&Value::String(cause.clone())),
                ),
                None => error_defect(error.tag(), &error.message()),
            },
        }
    }
}

fn manager_error(operation: &str, cwd: &str, detail: &str) -> Value {
    json!({ "_tag": "GitManagerError", "operation": operation, "cwd": cwd, "detail": detail })
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn is_commit_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.chars().all(|character| character.is_ascii_hexdigit())
}

fn canonicalize_existing_path(value: &str) -> String {
    ortres_fs::read_file::node_realpath(value).unwrap_or_else(|_| value.to_owned())
}

/// The head repository's `owner/name`; `None` when the host did not name it.
fn head_repository(pull_request: &ChangeRequest) -> Option<&str> {
    let name = js_trim(
        pull_request
            .head_repository_name_with_owner
            .as_ref()?
            .as_deref()?,
    );
    (!name.is_empty()).then_some(name)
}

fn worktree_local_branch_name(
    pull_request: &ChangeRequest,
    local_branches: &HashSet<String>,
) -> String {
    if pull_request.is_cross_repository != Some(true) {
        return pull_request.head_ref_name.clone();
    }
    let sanitized = sanitize_branch_fragment(&pull_request.head_ref_name);
    let suffix = match js_trim(&sanitized) {
        "" => "head",
        suffix => suffix,
    };
    // Git cannot create a ref whose path is a parent or a child of an existing one.
    let is_creatable = |name: &str| {
        let below = format!("{name}/");
        !name
            .match_indices('/')
            .any(|(index, _)| local_branches.contains(&name[..index]))
            && !local_branches
                .iter()
                .any(|branch| branch.starts_with(&below))
    };
    let number = pull_request.number;
    let preferred = format!("ortres/pr-{number}/{suffix}");
    if is_creatable(&preferred) {
        return preferred;
    }
    let flat = format!("ortres-pr-{number}-{}", suffix.replace('/', "-"));
    let mut candidate = flat.clone();
    let mut attempt = 1u64;
    while !is_creatable(&candidate) {
        attempt += 1;
        candidate = format!("{flat}-{attempt}");
    }
    candidate
}

struct LocalRef {
    name: String,
    worktree_path: Option<String>,
}

/// What `materialize` and `configure_upstream` need of a repository the head lives in.
struct ForkRemote {
    name: String,
}

struct Invalidate<'a> {
    inputs: &'a dyn PreparePullRequestInputs,
    cwd: &'a str,
}

impl Drop for Invalidate<'_> {
    fn drop(&mut self) {
        self.inputs.invalidate_status(self.cwd);
    }
}

struct Prepared {
    branch: String,
    worktree_path: Option<String>,
    on_head: bool,
}

#[derive(Clone)]
struct Request {
    services: PreparePullRequestServices,
    input: PreparePullRequestThreadInput,
    pull_request: ChangeRequest,
    /// `localPullRequestBranch`, set for a worktree only.
    local_branch: String,
    /// Read for a worktree only.
    plan: PullRequestWorktreePlan,
    /// The caller went away.
    left: Arc<AtomicBool>,
}

impl Request {
    fn git(&self) -> &HostGit {
        &self.services.git
    }

    /// Asked right before the first write: a caller who left by then gets none.
    fn still_wanted(&self) -> Result<(), Failure> {
        if self.left.load(Ordering::SeqCst) {
            return Err(Fault::Git(manager_error(OPERATION, &self.input.cwd, LEFT)).into());
        }
        Ok(())
    }

    async fn read_remote_url(&self, cwd: &str, remote: &str) -> Result<Option<String>, Value> {
        let key = format!("remote.{remote}.url");
        let mut run = GitRun::new(
            "GitManager.readRemoteUrl",
            cwd,
            strings(&["config", "--get-all", &key]),
        );
        run.allow_non_zero_exit = true;
        // Git fetches from a remote's first URL.
        let stdout = self.git().run(run).await?.stdout;
        let first = js_trim(stdout.split('\n').next().unwrap_or_default());
        Ok((!first.is_empty()).then(|| first.to_owned()))
    }

    /// The remote of the repository the head lives in, added when missing.
    async fn fork_remote(&self, cwd: &str, repository: &str) -> Result<ForkRemote, Fault> {
        let provider = self.services.providers.resolve(cwd).await?;
        // `URL.parse(url)?.host`, which keeps a port.
        let host = reqwest::Url::parse(&self.pull_request.url)
            .ok()
            .and_then(|url| {
                let host = url.host_str().filter(|host| !host.is_empty())?;
                Some(match url.port() {
                    Some(port) => format!("{host}:{port}"),
                    None => host.to_owned(),
                })
            });
        let urls = provider
            .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
                cwd: cwd.to_owned(),
                context: None,
                repository: repository.to_owned(),
                host,
            })
            .await?;
        let origin = self.read_remote_url(cwd, "origin").await?;
        let url = if origin.as_deref().is_some_and(is_ssh_remote_url) {
            urls.ssh_url
        } else {
            urls.url
        };
        let owner = self
            .pull_request
            .head_repository_owner_login
            .as_ref()
            .and_then(Option::as_deref)
            .map(js_trim)
            .filter(|owner| !owner.is_empty());
        let preferred = owner
            .or_else(|| {
                repository
                    .split('/')
                    .next()
                    .map(js_trim)
                    .filter(|owner| !owner.is_empty())
            })
            .unwrap_or("fork");
        let name = self.git().ensure_remote(cwd, preferred, &url).await?;
        Ok(ForkRemote { name })
    }

    fn remote_branch(&self, cwd: &str, remote: &str) -> SourceControlGitRemoteBranch {
        SourceControlGitRemoteBranch {
            cwd: cwd.to_owned(),
            remote_name: remote.to_owned(),
            remote_branch: self.pull_request.head_ref_name.clone(),
        }
    }

    async fn try_configure_upstream(&self, cwd: &str, branch: &str) -> Result<(), Fault> {
        let remote = match head_repository(&self.pull_request) {
            Some(repository) => self.fork_remote(cwd, repository).await?.name,
            None if self.pull_request.is_cross_repository == Some(true) => return Ok(()),
            None => self.git().resolve_primary_remote_name(cwd).await?,
        };
        let remote = self.remote_branch(cwd, &remote);
        self.git().fetch_remote_tracking_branch(&remote).await?;
        self.git().set_branch_upstream(&remote, branch).await?;
        Ok(())
    }

    /// `configurePullRequestHeadUpstream`: best effort.
    async fn configure_upstream(&self, cwd: &str, branch: &str) {
        if let Err(cause) = self.try_configure_upstream(cwd, branch).await {
            tracing::warn!(
                cwd,
                local_branch = branch,
                head_branch = %self.pull_request.head_ref_name,
                cause = %cause.defect(),
                "GitManager.configurePullRequestHeadUpstream failed"
            );
        }
    }

    async fn change_request_head_ref(&self, cwd: &str) -> Result<String, Fault> {
        let provider = self.services.providers.resolve(cwd).await?;
        let number = i64::try_from(self.pull_request.number).unwrap_or(-1);
        change_request_head_ref(provider.kind(), number).ok_or_else(|| {
            Fault::Git(manager_error(
                "changeRequestHeadRef",
                cwd,
                "This host publishes no ref for a change request's head.",
            ))
        })
    }

    async fn fetch_head_into_branch(&self, cwd: &str) -> Result<(), Fault> {
        let git_ref = self.change_request_head_ref(cwd).await?;
        self.git()
            .fetch_ref_into_branch(cwd, &git_ref, &self.local_branch)
            .await?;
        Ok(())
    }

    async fn try_materialize(&self) -> Result<(), Fault> {
        let cwd = self.input.cwd.as_str();
        if let Some(repository) = head_repository(&self.pull_request) {
            let remote = self.fork_remote(cwd, repository).await?.name;
            let remote = self.remote_branch(cwd, &remote);
            self.git()
                .fetch_remote_branch(&remote, &self.local_branch)
                .await?;
            self.git()
                .set_branch_upstream(&remote, &self.local_branch)
                .await?;
            return Ok(());
        }
        let Err(cause) = self.fetch_head_into_branch(cwd).await else {
            return Ok(());
        };
        // Only an open pull request of the primary remote's own repository: a host can resolve a
        // number from another one, and a closed one's branch may have moved on.
        if self.pull_request.is_cross_repository == Some(true) || self.pull_request.state != "open"
        {
            return Err(cause);
        }
        let name = self.git().resolve_primary_remote_name(cwd).await?;
        let url = self.read_remote_url(cwd, &name).await?;
        let definitions = &self.services.definitions;
        let key = definitions
            .parse_change_request_url(&self.pull_request.url)
            .map(|parsed| definitions.repository_key_from_remote(&parsed.link.repository_url));
        let same = url.zip(key).is_some_and(|(url, key)| {
            definitions.canonical_repository_key(&key)
                == definitions
                    .canonical_repository_key(&definitions.repository_key_from_remote(&url))
        });
        if !same {
            return Err(cause);
        }
        self.git()
            .fetch_remote_branch(&self.remote_branch(cwd, &name), &self.local_branch)
            .await?;
        Ok(())
    }

    /// A closed or merged pull request's source branch can move on without it, so its branch
    /// starts at the commit the host recorded, not at a tip.
    async fn materialize_settled_head(&self, head_sha: &str) -> Result<String, Fault> {
        let cwd = self.input.cwd.as_str();
        let mut head = self.git().resolve_commit(cwd, head_sha).await.ok();
        if head.is_none() {
            let fetched = async {
                let git_ref = self.change_request_head_ref(cwd).await?;
                self.git().fetch_ref_commit(cwd, &git_ref).await?;
                Ok::<_, Fault>(())
            };
            let _ = fetched.await;
            head = self.git().resolve_commit(cwd, head_sha).await.ok();
        }
        if head.is_none() {
            let fetched = async {
                let repository = head_repository(&self.pull_request);
                if repository.is_none() && self.pull_request.is_cross_repository == Some(true) {
                    return Ok(());
                }
                let remote = match repository {
                    Some(repository) => self.fork_remote(cwd, repository).await?.name,
                    None => self.git().resolve_primary_remote_name(cwd).await?,
                };
                let remote = self.remote_branch(cwd, &remote);
                self.git().fetch_remote_tracking_branch(&remote).await?;
                Ok::<_, Fault>(())
            };
            let _ = fetched.await;
            head = self.git().resolve_commit(cwd, head_sha).await.ok();
        }
        let Some(commit) = head else {
            return Err(Fault::Git(manager_error(
                OPERATION,
                cwd,
                &format!(
                    "Pull request #{} is no longer open, and the commit it ended on is gone from its host, so it can't be checked out.",
                    self.pull_request.number
                ),
            )));
        };
        self.git()
            .create_branch(cwd, &self.local_branch, &commit)
            .await?;
        Ok(commit)
    }

    fn settled_head_sha(&self) -> Option<String> {
        if self.pull_request.state == "open" {
            return None;
        }
        let head_sha = js_trim(self.pull_request.head_sha.as_deref()?);
        is_commit_sha(head_sha).then(|| head_sha.to_owned())
    }

    /// `materializePullRequestHeadBranch`.
    async fn materialize(&self) -> Result<(), Fault> {
        let Err(primary) = self.try_materialize().await else {
            return Ok(());
        };
        if self.fetch_head_into_branch(&self.input.cwd).await.is_ok() {
            return Ok(());
        }
        let message = format!(
            "Repository-head and pull-request-ref fetches both failed for pull request #{}.",
            self.pull_request.number
        );
        Err(Fault::Git(json!({
            "_tag": "GitPullRequestMaterializationError",
            "cwd": self.input.cwd,
            "pullRequestNumber": self.pull_request.number,
            "headRepository": head_repository(&self.pull_request),
            "headBranch": trim_ascii(&self.pull_request.head_ref_name),
            "localBranch": trim_ascii(&self.local_branch),
            "cause": caused_by("AggregateError", &message, primary.defect()),
        })))
    }

    /// The branch and upstream of `statusDetails`, which fails where Git's index is locked.
    async fn status_details(&self, cwd: &str) -> Result<(Option<String>, Option<String>), Value> {
        self.services.inputs.refresh_status_upstream(cwd).await;
        let mut index = GitRun::new(
            "GitVcsDriver.statusDetails.indexPath",
            cwd,
            strings(&["rev-parse", "--git-path", "index"]),
        );
        index.allow_non_zero_exit = true;
        index.env = vec![("LANGUAGE".to_owned(), "C".to_owned())];
        let index = self.git().run(index).await?;
        if index.exit_code != Some(0) && index.stderr.contains("not a git repository") {
            return Ok((None, None));
        }
        let index_path = index.stdout.trim_end_matches(['\r', '\n']);
        if index.exit_code == Some(0) && Path::new(cwd).join(format!("{index_path}.lock")).exists()
        {
            let mut error = context_error(
                "GitVcsDriver.statusDetails.indexPath",
                cwd,
                &[],
                "Git index is locked. Status will resume when the index lock is removed.",
            );
            if let Some(error) = error.as_object_mut() {
                error.remove("argumentCount");
            }
            return Err(error);
        }
        let args = strings(&["status", "--porcelain=2", "--branch"]);
        let mut status = GitRun::new("GitVcsDriver.statusDetails.status", cwd, args.clone());
        status.allow_non_zero_exit = true;
        status.env = vec![("LANGUAGE".to_owned(), "C".to_owned())];
        status.max_output = 16 * 1024 * 1024;
        let status = self.git().run(status).await?;
        if status.exit_code != Some(0) {
            if status.stderr.contains("not a git repository") {
                return Ok((None, None));
            }
            return Err(exit_error(
                "GitVcsDriver.statusDetails.status",
                cwd,
                &args,
                status.exit_code,
                &status.stdout,
                &status.stderr,
                Some("Git status failed."),
            ));
        }
        let (mut branch, mut upstream) = (None, None);
        let (mut upstream_exists, mut unborn) = (false, false);
        for line in status.stdout.lines() {
            if line == "# branch.oid (initial)" {
                unborn = true;
            } else if let Some(head) = line.strip_prefix("# branch.head ") {
                let head = trim_ascii(head);
                branch = (head != "(detached)" && head != "(unknown)").then(|| head.to_owned());
            } else if let Some(name) = line.strip_prefix("# branch.upstream ") {
                let name = trim_ascii(name);
                upstream = (!name.is_empty()).then(|| name.to_owned());
            } else if line.starts_with("# branch.ab ") {
                upstream_exists = true;
            }
        }
        // Git still names an upstream that is gone.
        if !upstream_exists && !unborn {
            upstream = None;
        }
        Ok((branch, upstream))
    }

    async fn ensure_no_tracked_changes(&self) -> Result<(), Value> {
        let cwd = self.input.cwd.as_str();
        let run = GitRun::new(
            "GitManager.preparePullRequestThread.trackedChanges",
            cwd,
            strings(&["status", "--porcelain", "--untracked-files=no"]),
        );
        if js_trim(&self.git().run(run).await?.stdout).is_empty() {
            return Ok(());
        }
        let number = self.pull_request.number;
        Err(manager_error(
            OPERATION,
            cwd,
            &format!(
                "This repository has uncommitted changes. Commit or stash them before checking out pull request #{number} here, or check it out in its own folder."
            ),
        ))
    }

    /// Some hosts only switch branches on checkout, so the branch is then moved without loss.
    async fn move_to_head(&self) -> bool {
        let cwd = self.input.cwd.as_str();
        let Some(head) = self.pull_request.head_sha.as_deref().filter(|head| {
            HEAD_SHA
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(head))
        }) else {
            return false;
        };
        let Ok(commit) = self.git().resolve_commit(cwd, head).await else {
            return false;
        };
        self.git()
            .refresh_checked_out_branch(cwd, &commit, None)
            .await
            .is_ok_and(|refreshed| refreshed.on_target)
    }

    async fn local_checkout(&self) -> Result<Prepared, Failure> {
        let cwd = self.input.cwd.as_str();
        self.ensure_no_tracked_changes().await.map_err(Fault::Git)?;
        let provider = (self.services.providers.resolve(cwd).await).map_err(Fault::from)?;
        self.still_wanted()?;
        // The host's CLI writes outside `HostGit`.
        if !checkout_still_held().await {
            return Err(Fault::Git(manager_error(OPERATION, cwd, LEASE_LOST)).into());
        }
        provider
            .checkout_change_request(CheckoutChangeRequestInput {
                cwd: cwd.to_owned(),
                context: None,
                reference: normalize_pull_request_reference(&self.input.reference).to_owned(),
                force: None,
            })
            .await
            .map_err(Fault::from)?;
        let (branch, _) = self.status_details(cwd).await.map_err(Fault::Git)?;
        let branch = branch.unwrap_or_else(|| self.pull_request.head_ref_name.clone());
        self.configure_upstream(cwd, &branch).await;
        Ok(Prepared {
            branch,
            worktree_path: None,
            on_head: self.move_to_head().await,
        })
    }

    async fn configure_worktree_upstream(&self, worktree_path: &str) -> Result<(), Value> {
        let (branch, _) = self.status_details(worktree_path).await?;
        let branch = branch.unwrap_or_else(|| self.pull_request.head_ref_name.clone());
        self.configure_upstream(worktree_path, &branch).await;
        Ok(())
    }

    async fn run_setup_script(&self, worktree_path: &str) {
        let Some(thread_id) = self.input.thread_id.as_deref() else {
            return;
        };
        let ran = self
            .services
            .inputs
            .run_for_thread(thread_id, &self.input.cwd, worktree_path);
        if let Err(cause) = ran.await {
            tracing::warn!(
                thread_id,
                worktree_path,
                cause,
                "GitManager.preparePullRequestThread setup script failed"
            );
        }
    }

    async fn reused_head(&self, worktree_path: &str) -> Result<String, Fault> {
        let fetched = async {
            let git_ref = self.change_request_head_ref(worktree_path).await?;
            let commit = self.git().fetch_ref_commit(worktree_path, &git_ref).await?;
            Ok::<_, Fault>(commit)
        };
        if let Ok(commit) = fetched.await {
            return Ok(commit);
        }
        // Without a head ref, the remote-tracking branch, only where it is the head branch's own
        // and not whatever the checkout was cut from.
        let expected = format!("refs/heads/{}", self.local_branch);
        let format =
            "--format=%(refname)%00%(upstream)%00%(upstream:remotename)%00%(upstream:remoteref)";
        let mut run = GitRun::new(
            "GitManager.preparePullRequestThread.upstreamRef",
            worktree_path,
            strings(&["for-each-ref", format, &expected]),
        );
        run.timeout = Some(Duration::from_secs(5));
        let stdout = self.git().run(run).await?.stdout;
        match upstream_head_commit(&stdout, &expected, &self.pull_request.head_ref_name) {
            Some(upstream) => Ok(self.git().resolve_commit(worktree_path, &upstream).await?),
            None => Err(Fault::Git(manager_error(
                OPERATION,
                worktree_path,
                "The pull request head could not be resolved for this checkout.",
            ))),
        }
    }

    /// Git refuses to move a checked-out branch, so a reused checkout is moved from inside it.
    async fn reuse_worktree(&self, worktree_path: String) -> Result<Prepared, Failure> {
        let prepared = |on_head| Prepared {
            branch: self.local_branch.clone(),
            worktree_path: Some(worktree_path.clone()),
            on_head,
        };
        // Read before the forced fetch, to tell a rewritten head from local commits.
        let upstream_before = self
            .git()
            .resolve_commit(&worktree_path, "@{upstream}")
            .await
            .ok();
        self.configure_worktree_upstream(&worktree_path)
            .await
            .map_err(Fault::Git)?;
        let refreshed = async {
            let target = self.reused_head(&worktree_path).await?;
            let refreshed = self
                .git()
                .refresh_checked_out_branch(&worktree_path, &target, upstream_before.as_deref())
                .await?;
            Ok::<_, Fault>(refreshed)
        };
        let (moved, on_target) = match refreshed.await {
            Ok(refreshed) => (refreshed.moved, refreshed.on_target),
            Err(cause) => {
                tracing::warn!(
                    worktree_path,
                    local_branch = %self.local_branch,
                    cause = %cause.defect(),
                    "GitManager.preparePullRequestThread reused worktree refresh failed"
                );
                (false, false)
            }
        };
        // The script can disturb other threads there, so only after a move.
        if moved {
            self.run_setup_script(&worktree_path).await;
        }
        Ok(prepared(on_target))
    }

    /// `wrote`: the request can no longer be handed to Node.
    async fn find_local_head_branch(&self, wrote: bool) -> Result<Option<LocalRef>, Failure> {
        let name = self.local_branch.as_str();
        let mut cursor = None::<u64>;
        loop {
            let mut payload = json!({ "cwd": self.input.cwd, "refKind": "local", "query": name });
            if let Some(cursor) = cursor {
                payload["cursor"] = json!(cursor);
            }
            let listed = crate::list_refs::answer(self.git().executable(), &payload).await;
            let Some(Ok(listed)) = listed else {
                return Err(match wrote || ortres_fs::collation::alone() {
                    true => self.not_prepared(),
                    false => hand_back_because(Deferred::Unsupported),
                });
            };
            for branch in listed["refs"].as_array().into_iter().flatten() {
                if branch["name"] == name {
                    let worktree_path = branch["worktreePath"].as_str();
                    return Ok(Some(LocalRef {
                        name: name.to_owned(),
                        worktree_path: worktree_path.map(str::to_owned),
                    }));
                }
            }
            cursor = listed["nextCursor"].as_u64();
            if cursor.is_none() {
                break;
            }
        }
        Ok(None)
    }

    fn not_prepared(&self) -> Failure {
        Fault::Git(manager_error(OPERATION, &self.input.cwd, NOT_AFTER_WRITES)).into()
    }

    /// The found branch's checkout: reused elsewhere, refused in the main repository.
    async fn answer_for_checkout(
        &self,
        branch: Option<&LocalRef>,
        root: &str,
    ) -> Result<Option<Prepared>, Failure> {
        let Some((_name, path)) =
            branch.and_then(|branch| Some((&branch.name, branch.worktree_path.as_ref()?)))
        else {
            return Ok(None);
        };
        if canonicalize_existing_path(path) == root {
            return Err(
                Fault::Git(manager_error(OPERATION, &self.input.cwd, CHECKED_OUT_HERE)).into(),
            );
        }
        self.reuse_worktree(path.clone()).await.map(Some)
    }

    /// `wrote`: the request can no longer be handed to Node.
    async fn create_worktree<C, F>(
        &self,
        claim: Option<C>,
        wrote: bool,
    ) -> Result<(String, String), Failure>
    where
        C: FnOnce(String) -> F + Send,
        F: Future<Output = ()> + Send,
    {
        let cwd = self.input.cwd.as_str();
        let plan = &self.plan;
        let input = CreateWorktreeInput {
            cwd,
            ref_name: &self.local_branch,
            new_ref_name: None,
            base_ref_name: None,
            path: None,
        };
        let cache = self.services.inputs.checkout_cache();
        let mut options = worktree_options(plan);
        options.checkout_cache = cache.as_ref().filter(|_| plan.fast_checkout);
        let lock = self.git().config_lock(cwd);
        let created =
            create_worktree_claimed(self.git().executable(), input, options, &lock, claim)
                .await
                .map_err(|cause| match (cause, wrote) {
                    (GitFailure::Deferred, _) if wrote || ortres_fs::collation::alone() => {
                        self.not_prepared()
                    }
                    (cause, _) => crate::vcs_write::failure(cause),
                })?;
        let text = |key: &str| {
            created["worktree"][key]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        Ok((text("path"), text("refName")))
    }

    async fn try_refresh_new_worktree(&self, cwd: &str) -> Result<bool, Fault> {
        let git = self.git();
        let upstream_before = git.resolve_commit(cwd, "@{upstream}").await.ok();
        self.configure_upstream(cwd, &self.local_branch).await;
        let head_sha = self.pull_request.head_sha.as_deref();
        let fetched = async {
            let git_ref = self.change_request_head_ref(cwd).await?;
            let commit = git.fetch_ref_commit(cwd, &git_ref).await?;
            Ok::<_, Fault>(commit)
        };
        let target = match fetched.await {
            Ok(commit) if head_sha.is_none_or(|head| head == commit) => commit,
            _ => {
                let commit = git.resolve_commit(cwd, "@{upstream}").await?;
                if Some(commit.as_str()) != head_sha {
                    return Err(Fault::Git(manager_error(
                        OPERATION,
                        cwd,
                        "The configured upstream does not match the pull request head.",
                    )));
                }
                commit
            }
        };
        let head = git.resolve_commit(cwd, "HEAD").await?;
        // A head that was ever published loses nothing when reset.
        let contained = self
            .published_lines(cwd, &["for-each-ref", "--contains", &head, "refs/remotes"])
            .await?;
        let published = !contained.is_empty()
            || self
                .published_lines(
                    cwd,
                    &["log", "--walk-reflogs", "--format=%H", "@{upstream}"],
                )
                .await?
                .contains(&head);
        let reset_when = if published {
            Some(head.as_str())
        } else {
            upstream_before.as_deref()
        };
        let refreshed = git
            .refresh_checked_out_branch(cwd, &target, reset_when)
            .await?;
        Ok(refreshed.on_target)
    }

    async fn published_lines(&self, cwd: &str, args: &[&str]) -> Result<Vec<String>, Value> {
        let mut run = GitRun::new(
            "GitManager.preparePullRequestThread.publishedHead",
            cwd,
            strings(args),
        );
        run.allow_non_zero_exit = true;
        run.timeout = Some(Duration::from_secs(5));
        let result = self.git().run(run).await?;
        if result.exit_code != Some(0) {
            return Ok(Vec::new());
        }
        Ok(result
            .stdout
            .split('\n')
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect())
    }

    async fn refresh_new_worktree(&self, cwd: &str) -> bool {
        self.try_refresh_new_worktree(cwd)
            .await
            .unwrap_or_else(|cause| {
                tracing::warn!(
                    local_branch = %self.local_branch,
                    cause = %cause.defect(),
                    "GitManager.preparePullRequestThread existing branch refresh failed"
                );
                false
            })
    }

    async fn local_branches(&self) -> Result<HashSet<String>, Value> {
        if self.pull_request.is_cross_repository != Some(true) {
            return Ok(HashSet::new());
        }
        let mut run = GitRun::new(
            "GitManager.preparePullRequestThread.localBranches",
            &self.input.cwd,
            strings(&["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"]),
        );
        run.timeout = Some(Duration::from_secs(5));
        let stdout = self.git().run(run).await?.stdout;
        Ok(stdout
            .split('\n')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Hands back, before any branch is written, a head whose `t3.json` only Node reads. A head
    /// that cannot be fetched by its ref is not looked at.
    async fn ensure_project_file_readable(
        &self,
        existing: Option<&LocalRef>,
    ) -> Result<(), Failure> {
        let cwd = self.input.cwd.as_str();
        let git_ref = match existing {
            // A checkout there is reused, so no worktree is made.
            Some(LocalRef {
                worktree_path: Some(_),
                ..
            }) => return Ok(()),
            Some(branch) => format!("refs/heads/{}", branch.name),
            None => {
                let Ok(head) = self.change_request_head_ref(cwd).await else {
                    return Ok(());
                };
                match self.git().fetch_ref_commit(cwd, &head).await {
                    Ok(commit) => commit,
                    Err(_) => return Ok(()),
                }
            }
        };
        match reads_project_file(self.git().executable(), cwd, &git_ref).await {
            true => Ok(()),
            // Git did not start, as `parsers_may_differ` never holds without Node.
            false if ortres_fs::collation::alone() => Err(self.not_prepared()),
            false => Err(hand_back_because(Deferred::Unsupported)),
        }
    }

    async fn worktree_checkout(mut self, root: &str) -> Result<Prepared, Failure> {
        let local_branches = self.local_branches().await.map_err(Fault::Git)?;
        self.local_branch = worktree_local_branch_name(&self.pull_request, &local_branches);

        let mut existing = self.find_local_head_branch(false).await?;
        self.still_wanted()?;
        self.ensure_project_file_readable(existing.as_ref()).await?;
        if existing.is_none() {
            // That fetched, and a branch made meanwhile must not be forced onto the head.
            existing = self.find_local_head_branch(false).await?;
            self.still_wanted()?;
            if existing.is_some() {
                self.ensure_project_file_readable(existing.as_ref()).await?;
            }
        }
        if let Some(prepared) = self.answer_for_checkout(existing.as_ref(), root).await? {
            return Ok(prepared);
        }
        // Materializing would force an existing branch onto the head.
        if existing.is_some() {
            let on_head = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (request, told) = (self.clone(), Arc::clone(&on_head));
            // Uninterruptible in Node: a request that goes away lets the refresh finish.
            let claim = move |path: String| async move {
                let refresh = outlive(interactively(async move {
                    let on_head = request.refresh_new_worktree(&path).await;
                    told.store(on_head, std::sync::atomic::Ordering::SeqCst);
                }));
                if let Err(cause) = refresh.await {
                    tracing::warn!(%cause, "the new worktree's refresh stopped");
                }
            };
            let (path, branch) = self.create_worktree(Some(claim), false).await?;
            self.run_setup_script(&path).await;
            return Ok(Prepared {
                branch,
                worktree_path: Some(path),
                on_head: on_head.load(std::sync::atomic::Ordering::SeqCst),
            });
        }

        let settled_commit = match self.settled_head_sha() {
            Some(head_sha) => Some(self.materialize_settled_head(&head_sha).await?),
            None => None,
        };
        if settled_commit.is_none() {
            self.materialize().await?;
        }
        let fetched = self.find_local_head_branch(true).await?;
        if let Some(prepared) = self.answer_for_checkout(fetched.as_ref(), root).await? {
            return Ok(prepared);
        }
        let unclaimed = None::<fn(String) -> std::future::Ready<()>>;
        let (path, branch) = self.create_worktree(unclaimed, true).await?;
        self.configure_worktree_upstream(&path)
            .await
            .map_err(Fault::Git)?;
        self.run_setup_script(&path).await;
        let on_head = match &settled_commit {
            None => true,
            Some(commit) => self
                .git()
                .resolve_commit(&path, "HEAD")
                .await
                .is_ok_and(|head| head == *commit),
        };
        Ok(Prepared {
            branch,
            worktree_path: Some(path),
            on_head,
        })
    }
}

fn worktree_options(plan: &PullRequestWorktreePlan) -> CreateWorktreeOptions<'_> {
    CreateWorktreeOptions {
        worktrees_directory: &plan.worktrees_directory,
        default_worktrees_dir: &plan.default_worktrees_dir,
        home: &plan.home,
        submodules: plan.submodules.as_deref(),
        checkout_cache: None,
        on_checked_out: None,
        progress: None,
        attempt: None,
    }
}

/// `GitManager.preparePullRequestThread`.
async fn prepare(
    services: &PreparePullRequestServices,
    input: PreparePullRequestThreadInput,
    left: Arc<AtomicBool>,
) -> Result<Value, Failure> {
    let cwd = input.cwd.clone();
    let _invalidate = Invalidate {
        inputs: services.inputs.as_ref(),
        cwd: &cwd,
    };
    let root = canonicalize_existing_path(&cwd);
    let handle = (services.providers.resolve_handle(&cwd, None).await).map_err(provider_failure)?;
    // Asked before anything is written, so Node can still answer the whole request.
    let mut plan = PullRequestWorktreePlan::default();
    if !input.local {
        plan = services
            .inputs
            .worktree_creation_options(&cwd, input.thread_id.as_deref())
            .await?;
        if !ortres_fs::read_file::is_plain_root(&cwd)
            || has_project_vcs_config(&cwd)
            || !plans_plain_parent(&worktree_options(&plan))
        {
            if ortres_fs::collation::alone() {
                let error = manager_error(OPERATION, &cwd, NOT_AFTER_WRITES);
                return Err(Fault::Git(error).into());
            }
            return Err(hand_back_because(Deferred::Unsupported));
        }
    }
    let pull_request = handle
        .provider
        .get_change_request(GetChangeRequestInput {
            cwd: cwd.clone(),
            context: None,
            reference: normalize_pull_request_reference(&input.reference).to_owned(),
        })
        .await
        .map_err(provider_failure)?;
    let resolved = to_resolved_pull_request(&pull_request);
    let url = pull_request.url.clone();
    let request = Request {
        services: services.clone(),
        input,
        pull_request,
        local_branch: String::new(),
        plan,
        left,
    };
    let prepared = if request.input.local {
        request.local_checkout().await?
    } else {
        let key = format!("{root}\n{}", request.pull_request.number);
        let Some(_turn) = worktree_turn(key).await else {
            return Err(Fault::Git(manager_error(OPERATION, &cwd, STILL_PREPARING)).into());
        };
        request.worktree_checkout(&root).await?
    };
    let key = format!("branch.{}.t3-pull-request", prepared.branch);
    if let Err(cause) = services.git.write_config_value(&cwd, &key, &url).await {
        tracing::warn!(
            branch = %prepared.branch,
            cause = %defect(&cause),
            "GitManager.preparePullRequestThread could not mark the branch"
        );
    }
    Ok(json!({
        "pullRequest": resolved,
        "branch": trim_ascii(&prepared.branch),
        "worktreePath": prepared.worktree_path,
        "isOnPullRequestHead": prepared.on_head,
    }))
}

/// Sets its flag when the request is dropped.
struct Leaving(Arc<AtomicBool>);

impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// `git.preparePullRequestThread`.
pub async fn prepare_pull_request_thread(
    services: &PreparePullRequestServices,
    input: PreparePullRequestThreadInput,
) -> Result<Value, Failure> {
    let services = services.clone();
    let left = Arc::new(AtomicBool::new(false));
    let _leaving = Leaving(Arc::clone(&left));
    // A caller who goes away does not stop it once it writes: Git or a host's CLI killed half way
    // leaves a locked worktree, an index.lock or a half-written tree, and frees the lease early.
    outlive(async move { run(&services, input, left).await })
        .await
        .unwrap_or_else(|error| {
            let message = error.to_string();
            Err(Failure::Die(error_defect("Error", &message)))
        })
}

async fn run(
    services: &PreparePullRequestServices,
    input: PreparePullRequestThreadInput,
    left: Arc<AtomicBool>,
) -> Result<Value, Failure> {
    // Git runs here without an inherited config, where Node's still has it.
    if !ortres_fs::collation::alone()
        && std::env::vars_os().any(|(key, _)| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    {
        return Err(hand_back_because(Deferred::Unsupported));
    }
    let cwd = input.cwd.clone();
    if input.local {
        services
            .inputs
            .assert_checkout_idle(WORKFLOW_OPERATION, &cwd)
            .await?;
    }
    unresolved_repository(&services.vcs, &cwd)
        .await
        .map_err(|failure| match failure {
            Failure::Fail(cause) => {
                let mut error = manager_error(
                    WORKFLOW_OPERATION,
                    &cwd,
                    "Failed to resolve the VCS driver for this Git workflow.",
                );
                error["cause"] = cause;
                Failure::Fail(error)
            }
            other => other,
        })?;
    let local = input.local;
    let lease = match local {
        true => services.inputs.with_checkout_lease(&cwd).await?,
        false => services.inputs.with_ref_writes(&cwd).await?,
    };
    let held = lease.check();
    let work = interactively(Box::pin(prepare(services, input, left)));
    let result = match local {
        true => under_checkout(held, work).await,
        false => work.await,
    };
    lease.release().await;
    let result = result?;
    services.inputs.refresh_git_status(&cwd).await;
    Ok(result)
}

/// The upstream of `expected` from `for-each-ref`, when it is a published remote's own copy of
/// `head_branch` rather than another branch whose name merely ends the same way.
fn upstream_head_commit(stdout: &str, expected: &str, head_branch: &str) -> Option<String> {
    let line = stdout
        .split('\n')
        .find(|line| line.split('\0').next() == Some(expected))?;
    let fields: Vec<&str> = line.split('\0').collect();
    let upstream = fields.get(1).copied().unwrap_or_default();
    let remote_name = fields.get(2).copied().unwrap_or_default();
    let remote_ref = fields.get(3).copied().unwrap_or_default();
    // A branch remote of "." tracks another local branch, not a change request head.
    if upstream.is_empty() || remote_name.is_empty() || remote_name == "." {
        return None;
    }
    (remote_ref == format!("refs/heads/{head_branch}")).then(|| upstream.to_owned())
}

#[cfg(test)]
mod reused_upstream_checks {
    use super::upstream_head_commit;

    #[test]
    fn only_the_heads_own_upstream_branch_matches() {
        let line = |upstream: &str, remote: &str, remote_ref: &str| {
            format!("refs/heads/fix\0{upstream}\0{remote}\0{remote_ref}\0")
        };
        assert_eq!(
            upstream_head_commit(
                &line("origin/feature/fix", "origin", "refs/heads/feature/fix"),
                "refs/heads/fix",
                "fix"
            ),
            None
        );
        assert_eq!(
            upstream_head_commit(
                &line("origin/fix", "origin", "refs/heads/fix"),
                "refs/heads/fix",
                "fix"
            )
            .as_deref(),
            Some("origin/fix")
        );
        assert_eq!(
            upstream_head_commit(
                &line("fork/seed/fix", "fork/seed", "refs/heads/fix"),
                "refs/heads/fix",
                "fix"
            )
            .as_deref(),
            Some("fork/seed/fix")
        );
        assert_eq!(
            upstream_head_commit(&line("fix", ".", "refs/heads/fix"), "refs/heads/fix", "fix"),
            None
        );
    }
}

#[cfg(test)]
#[path = "git_prepare_pull_request_thread_tests.rs"]
mod tests;
