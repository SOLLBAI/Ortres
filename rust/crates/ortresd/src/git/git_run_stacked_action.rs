//! `git.runStackedAction`: `GitManager.runStackedAction` under `GitWorkflowService`'s checkout
//! lease, for a commit whose message the user wrote, a push and a pull request.
//!
//! Node keeps a commit message a model writes and a feature branch, which stage files before
//! anything is decided. It also keeps a commit in a repository where something is staged or a
//! merge, cherry-pick or revert is under way, and a remote it alone can name a host for. That is
//! decided before the first event, while nothing is written, so no step ever runs twice.
//!
//! Node still writes the text of a pull request, links it to its thread and refreshes what it
//! keeps of the pull requests (`OrtresdStackedActions.ts`, `OrtresdDispatch.ts`).

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_fs::read_file::is_plain_root;
use ortres_protocol::{Failure, Router};
use ortres_provider::acp_content::{utf16_len, utf16_prefix};
use ortres_provider::node_child_process::{ChildCommand, chunks, spawn_child};
use ortres_shared::js_text::{js_trim, js_trim_end};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::git_command_error::{
    context_error, exit_error, message_of, output_exceeded_error, timed_out_error,
};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::git_resolve_pull_request::provider_failure;
use crate::git_stacked_pull_request::{Asker, HeadOf, OpenedPullRequest, PullRequests};
use crate::git_stacked_push::{Details, Pushed, StackedGit};
use crate::methods::{HandBack, hand_back_because, is_untrimmed, require_scope};
use crate::project::project_clone_git::environment;
use crate::server_source_control_provider::SourceControlProviderError;
use crate::source_control::server_source_control_host::git::{HostGit, under_checkout};
use crate::source_control::source_control_services::SourceControlServices;
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner::INVALIDATE_STATUS;
use crate::vcs_write::{WriteLease, WriteLock, refresh_status_after, share_branch_base};
use crate::workspace::workspace_lease::outlive;

pub const GIT_RUN_STACKED_ACTION: &str = "git.runStackedAction";

/// Links the pull request to its thread and refreshes the pushed ones (`OrtresdDispatch.ts`).
const FINISHED: &str = "stackedActionFinished";
const INVALIDATE_TIMEOUT: Duration = Duration::from_secs(10);
const COMMIT_OPERATION: &str = "GitVcsDriver.commit.commit";
/// `COMMIT_TIMEOUT_MS`.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const FORCE_KILL_AFTER: Duration = Duration::from_secs(1);
/// `REVIEW_METADATA_MAX_OUTPUT_BYTES`.
const MAX_OUTPUT: usize = 16 * 1024 * 1024;
const MAX_MESSAGE_LENGTH: usize = 10_000;
/// `MAX_PROGRESS_TEXT_LENGTH`.
const MAX_PROGRESS_LENGTH: usize = 500;
/// `TOAST_DESCRIPTION_MAX`.
const MAX_TOAST_LENGTH: usize = 72;
/// How often the hooks Git reports are read while it prints nothing.
const HOOK_POLL: Duration = Duration::from_millis(100);
const DIFF_CACHED: [&str; 6] = [
    "-c",
    "diff.relative=false",
    "diff",
    "--cached",
    "--no-ext-diff",
    "--no-textconv",
];

type Events = mpsc::UnboundedSender<Result<Vec<Value>, Failure>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commit,
    Push,
    CreatePr,
    CommitPush,
    CommitPushPr,
}

impl Kind {
    fn read(name: &str) -> Option<Self> {
        Some(match name {
            "commit" => Self::Commit,
            "push" => Self::Push,
            "create_pr" => Self::CreatePr,
            "commit_push" => Self::CommitPush,
            "commit_push_pr" => Self::CommitPushPr,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Push => "push",
            Self::CreatePr => "create_pr",
            Self::CommitPush => "commit_push",
            Self::CommitPushPr => "commit_push_pr",
        }
    }

    fn commits(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }

    fn opens(self) -> bool {
        matches!(self, Self::CreatePr | Self::CommitPushPr)
    }
}

/// A `GitRunStackedActionInput` this server runs itself.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActionInput {
    action_id: String,
    cwd: String,
    kind: Kind,
    /// Empty for an action that commits nothing.
    subject: String,
    body: String,
    file_paths: Vec<String>,
    thread_id: Option<String>,
    project_id: Option<String>,
}

impl ActionInput {
    fn read(payload: &Value) -> Option<Self> {
        let text = |key: &str| {
            let text = payload.get(key)?.as_str()?;
            (!text.is_empty() && is_untrimmed(text) && !text.contains('\0')).then_some(text)
        };
        let optional = |key: &str| payload.get(key).is_none() || text(key).is_some();
        if !(payload.get("featureBranch")).is_none_or(|value| *value == Value::Bool(false))
            || !optional("threadId")
            || !optional("projectId")
            || !optional("commitMessage")
        {
            return None;
        }
        let kind = Kind::read(payload.get("action")?.as_str()?)?;
        let cwd = text("cwd").filter(|cwd| is_plain_root(cwd))?;
        let message = text("commitMessage").unwrap_or_default();
        if utf16_len(message) > MAX_MESSAGE_LENGTH || (kind.commits() && message.is_empty()) {
            return None;
        }
        let file_paths = match payload.get("filePaths") {
            None => Vec::new(),
            Some(paths) => {
                let paths = paths.as_array().filter(|paths| !paths.is_empty())?;
                (paths.iter())
                    .map(|path| {
                        let path = path.as_str()?;
                        (!path.is_empty() && !path.contains('\0')).then(|| path.to_owned())
                    })
                    .collect::<Option<_>>()?
            }
        };
        let message = message.replace("\r\n", "\n");
        let (subject, body) = message.split_once('\n').unwrap_or((&message, ""));
        Some(Self {
            action_id: text("actionId")?.to_owned(),
            cwd: cwd.to_owned(),
            kind,
            subject: js_trim(subject).to_owned(),
            body: js_trim(body).to_owned(),
            file_paths,
            thread_id: text("threadId").map(str::to_owned),
            project_id: text("projectId").map(str::to_owned),
        })
    }

    /// As `clientRpcRequiredScopes`: a pull request's text is written from the thread.
    fn reads_the_thread(&self) -> bool {
        self.kind.opens() && self.thread_id.is_some()
    }

    /// Whether Node would run the plain steps of `commit` here: nothing is staged, and nothing is
    /// under way that a commit of selected files would lose.
    async fn is_plain_commit(&self, git: &str) -> bool {
        self.read_plain_commit(git).await == Some(true)
    }

    async fn read_plain_commit(&self, git: &str) -> Option<bool> {
        let layout = [
            "rev-parse",
            "--is-inside-work-tree",
            "--git-path",
            "MERGE_HEAD",
            "--git-path",
            "CHERRY_PICK_HEAD",
            "--git-path",
            "REVERT_HEAD",
            "--git-path",
            "sequencer",
        ];
        let layout = self.look(git, &layout).await?;
        let mut lines = layout.stdout.lines();
        if layout.exit_code != Some(0) || lines.next() != Some("true") {
            return None;
        }
        let paths: Vec<&str> = lines.collect();
        if paths.len() != 4 {
            return None;
        }
        for path in paths {
            if Path::new(&self.cwd).join(path).try_exists().ok()? {
                return Some(false);
            }
        }
        if !self.file_paths.is_empty() {
            // Reftable keeps these as refs, with no file.
            for head in ["CHERRY_PICK_HEAD", "REVERT_HEAD"] {
                let found = self
                    .look(git, &["rev-parse", "--verify", "--quiet", head])
                    .await?;
                if found.exit_code == Some(0) {
                    return Some(false);
                }
            }
            if !supports_pathspec_from_file(&self.look(git, &["version"]).await?.stdout) {
                return Some(false);
            }
        }
        let staged = [&DIFF_CACHED[..], &["--quiet"]].concat();
        Some(self.look(git, &staged).await?.exit_code == Some(0))
    }

    async fn look(&self, git: &str, args: &[&str]) -> Option<GitResult> {
        let mut run = GitRun::new("GitVcsDriver.commit", &self.cwd, strings(args));
        run.allow_non_zero_exit = true;
        execute_git(git, &run).await.ok()
    }
}

pub fn is_valid_input(payload: &Value) -> bool {
    ActionInput::read(payload).is_some()
}

pub fn mount(
    router: Router,
    scopes: &Arc<Vec<String>>,
    services: Option<&Arc<SourceControlServices>>,
    vcs: &Arc<VcsState>,
    git: Arc<Option<String>>,
) -> Router {
    let (scopes, services, vcs) = (scopes.clone(), services.cloned(), vcs.clone());
    router.stream(GIT_RUN_STACKED_ACTION, move |payload, _| {
        let started = require_scope(&scopes, "source-control:write").and_then(|()| {
            let input = ActionInput::read(&payload);
            let input = input.ok_or_else(|| hand_back_because(HandBack::Gate))?;
            if input.reads_the_thread() {
                require_scope(&scopes, "orchestration:read")?;
            }
            let git = (*git).clone();
            let git = git.ok_or_else(|| hand_back_because(HandBack::NoGit))?;
            Ok(stream(services.clone(), vcs.clone(), git, input))
        });
        started.unwrap_or_else(|failure| stream::once(async { Err(failure) }).boxed())
    })
}

/// The events of the action. A caller that leaves stops it between two steps, and ends a commit,
/// a push or a request to the host that runs.
fn stream(
    services: Option<Arc<SourceControlServices>>,
    vcs: Arc<VcsState>,
    git: String,
    input: ActionInput,
) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
    let (events, received) = mpsc::unbounded_channel();
    outlive(async move { run(services, &vcs, git, input, events).await });
    stream::unfold(received, |mut received| async move {
        received.recv().await.map(|event| (event, received))
    })
    .boxed()
}

async fn run(
    services: Option<Arc<SourceControlServices>>,
    vcs: &Arc<VcsState>,
    git: String,
    input: ActionInput,
    events: Events,
) {
    let lease = WriteLease::acquire(vcs.node(), &input.cwd, WriteLock::Checkout).await;
    let Some(lease) = lease else {
        let _ = events.send(Err(hand_back_because(HandBack::Lease)));
        return;
    };
    let planned = async {
        if input.kind.commits() && !input.is_plain_commit(&git).await {
            return Err(hand_back_because(HandBack::Unsupported));
        }
        if input.kind == Kind::Commit {
            return Ok(None);
        }
        let services = services.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
        Published::plan(&services, vcs, &git, input.kind, &input.cwd)
            .await
            .map(Some)
    };
    let published = match interactively(planned).await {
        Ok(published) => published,
        Err(failure) => {
            lease.release().await;
            let _ = events.send(Err(failure));
            return;
        }
    };
    let cwd = input.cwd.clone();
    let node = Arc::clone(vcs.node());
    let is_commit = published.is_none();
    let mut action = Action {
        git,
        progress: Progress {
            events: events.clone(),
            action_id: input.action_id.clone(),
            cwd: cwd.clone(),
            kind: input.kind,
        },
        input,
        phase: None,
        hook: None,
    };
    let answer = under_checkout(lease.check(), interactively(action.run(published))).await;
    if !is_commit {
        let payload = json!({ "cwd": cwd });
        let _ = node
            .call(INVALIDATE_STATUS, payload, INVALIDATE_TIMEOUT)
            .await;
    }
    if let Err(Stop::Failed(failed)) = &answer {
        action.progress.emit(json!({
            "kind": "action_failed",
            "phase": action.phase,
            "message": failed.message,
        }));
    }
    lease.release().await;
    if let Ok(result) = &answer
        && !is_commit
    {
        action.finished(&node, result).await;
    }
    refresh_status_after(vcs, &cwd);
    if let Err(Stop::Failed(failed)) = answer {
        let _ = events.send(Err(Failure::Fail(failed.error)));
    }
}

/// What an action that leaves the checkout works with.
struct Published {
    pull_requests: PullRequests,
    details: Details,
    needs_push: bool,
}

impl Published {
    /// Reads what the steps depend on. Fails with a hand-back, before anything is written, where
    /// only Node can answer.
    async fn plan(
        services: &SourceControlServices,
        vcs: &Arc<VcsState>,
        git: &str,
        kind: Kind,
        cwd: &str,
    ) -> Result<Self, Failure> {
        let unsupported = || hand_back_because(HandBack::Unsupported);
        services.require_settings()?;
        crate::node_dispatch::ready(vcs.node()).await?;
        let handle = services.providers.resolve_handle(cwd, None).await;
        let handle = handle.map_err(|_| unsupported())?;
        // A rescan of the hosts may still name it, and Node answers those.
        if (handle.context.as_ref()).is_some_and(|context| context.provider.kind == "unknown") {
            return Err(unsupported());
        }
        let host = HostGit::new(git.to_owned(), Arc::clone(&services.definitions))
            .locked_by(Arc::clone(vcs.node()));
        let git = StackedGit {
            vcs: Arc::clone(vcs),
            host,
            cwd: cwd.to_owned(),
        };
        git.refresh_upstream().await;
        let details = git.details().await;
        let details = details.filter(|details| details.is_repo);
        let details = details.ok_or_else(unsupported)?;
        let needs_push = match kind {
            Kind::CreatePr => needs_push(&git, &details).await,
            _ => true,
        };
        Ok(Self {
            pull_requests: PullRequests {
                git,
                providers: Arc::clone(&services.providers),
                definitions: Arc::clone(&services.definitions),
            },
            details,
            needs_push,
        })
    }
}

/// `createPrNeedsPush`, for a branch that may have no upstream.
async fn needs_push(git: &StackedGit, details: &Details) -> bool {
    let Some(upstream_ref) = details.upstream_ref.as_deref() else {
        return true;
    };
    let Some(branch) = details.branch.as_deref() else {
        return false;
    };
    if details.ahead_count > 0 {
        return true;
    }
    // A current upstream says nothing about a separate push remote, which may lack HEAD.
    let destination = git.destination(branch, Some(upstream_ref)).await;
    matches!(destination, Ok(Some(to)) if to.via_push_remote)
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `gitSupportsPathspecFromFile`.
fn supports_pathspec_from_file(version: &str) -> bool {
    let Some(version) = version.strip_prefix("git version ") else {
        return false;
    };
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    let mut number = || parts.next()?.parse::<u32>().ok();
    match (number(), number()) {
        (Some(major), Some(minor)) => (major, minor) >= (2, 25),
        _ => false,
    }
}

/// `truncateText`.
fn truncated(text: &str) -> String {
    if utf16_len(text) <= MAX_TOAST_LENGTH {
        return text.to_owned();
    }
    let kept = utf16_prefix(text, MAX_TOAST_LENGTH - 3);
    format!("{}...", js_trim_end(kept))
}

/// A `GitManagerServiceError`, encoded, and its `message`.
#[derive(Debug, Clone, PartialEq)]
pub struct StepError {
    pub error: Value,
    pub message: String,
}

impl StepError {
    /// A `GitManagerError`.
    pub fn manager(operation: &str, cwd: &str, detail: &str) -> Self {
        Self {
            error: json!({
                "_tag": "GitManagerError",
                "operation": operation,
                "cwd": cwd,
                "detail": detail,
            }),
            message: format!("Git manager failed in {operation}: {detail}"),
        }
    }

    pub fn of_git(failure: GitFailure, operation: &str, cwd: &str) -> Self {
        Self::from(match failure {
            GitFailure::Error(error) => error,
            GitFailure::HandBack => spawn_failed(operation, cwd, &[]),
        })
    }
}

/// Of a `GitCommandError`.
impl From<Value> for StepError {
    fn from(error: Value) -> Self {
        Self {
            message: message_of(&error),
            error,
        }
    }
}

impl From<SourceControlProviderError> for StepError {
    fn from(error: SourceControlProviderError) -> Self {
        let message = error.message();
        let encoded = match provider_failure(error) {
            Failure::Fail(encoded) => encoded,
            _ => Value::Null,
        };
        Self {
            error: encoded,
            message,
        }
    }
}

enum Stop {
    /// The caller left. Nobody hears of it.
    Cancelled,
    Failed(StepError),
}

impl From<StepError> for Stop {
    fn from(error: StepError) -> Self {
        Self::Failed(error)
    }
}

impl From<Value> for Stop {
    fn from(error: Value) -> Self {
        Self::Failed(error.into())
    }
}

/// Tells the caller how far the action is.
pub struct Progress {
    events: Events,
    action_id: String,
    cwd: String,
    kind: Kind,
}

impl Progress {
    fn emit(&self, event: Value) {
        let mut full = json!({
            "actionId": self.action_id,
            "cwd": self.cwd,
            "action": self.kind.name(),
        });
        if let (Some(full), Value::Object(event)) = (full.as_object_mut(), event) {
            full.extend(event);
        }
        let _ = self.events.send(Ok(vec![full]));
    }

    pub fn phase(&self, phase: &str, label: &str) {
        self.emit(json!({ "kind": "phase_started", "phase": phase, "label": label }));
    }

    /// Runs `work` until the caller leaves.
    async fn or_cancelled<T, E>(&self, work: impl Future<Output = Result<T, E>>) -> Result<T, Stop>
    where
        Stop: From<E>,
    {
        tokio::select! {
            biased;
            () = self.events.closed() => Err(Stop::Cancelled),
            done = work => done.map_err(Stop::from),
        }
    }
}

/// `GitRunStackedActionResult` before its toast.
#[derive(Default)]
struct Outcome {
    commit: Option<Committed>,
    push: Option<Pushed>,
    pull_request: Option<OpenedPullRequest>,
}

/// The new commit; `None` where there was nothing to commit.
struct Committed {
    sha: Option<String>,
}

#[derive(Clone, Copy)]
enum Pipe {
    Stdout,
    Stderr,
}

impl Pipe {
    fn name(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

struct Action {
    git: String,
    input: ActionInput,
    progress: Progress,
    /// The phase that a failure is reported in.
    phase: Option<&'static str>,
    /// The hook that runs now.
    hook: Option<String>,
}

impl Action {
    fn refused(&self, detail: &str) -> Stop {
        Stop::Failed(StepError::manager(
            "runStackedAction",
            &self.input.cwd,
            detail,
        ))
    }

    /// Runs the steps and answers with the result it told of.
    async fn run(&mut self, published: Option<Published>) -> Result<Value, Stop> {
        let kind = self.input.kind;
        let needs_push = published
            .as_ref()
            .is_some_and(|published| published.needs_push);
        let phases: Vec<&str> = [
            kind.commits().then_some("commit"),
            needs_push.then_some("push"),
            kind.opens().then_some("pr"),
        ]
        .into_iter()
        .flatten()
        .collect();
        self.progress
            .emit(json!({ "kind": "action_started", "phases": phases }));
        if let Some(published) = &published {
            if needs_push && published.details.branch.is_none() {
                return Err(self.refused("Cannot push from detached HEAD."));
            }
            if kind.opens() {
                if published.details.branch.is_none() {
                    return Err(self.refused("Cannot create a pull request from detached HEAD."));
                }
                // A stale `origin/HEAD` hides the default branch from the status.
                let checked = published
                    .pull_requests
                    .ensure_head_is_not_base(&published.details);
                self.progress.or_cancelled(checked).await?;
            }
        }
        let mut outcome = Outcome::default();
        if kind.commits() {
            self.phase = Some("commit");
            self.progress.phase("commit", "Committing...");
            let sha = self.commit().await?;
            outcome.commit = Some(Committed { sha });
        }
        let toast = match &published {
            None => self.toast_of_commit(&outcome),
            Some(published) => self.publish(published, &mut outcome).await?,
        };
        let skipped = json!({ "status": "skipped_not_requested" });
        let commit = match &outcome.commit {
            None => skipped.clone(),
            Some(Committed { sha: None }) => json!({ "status": "skipped_no_changes" }),
            Some(Committed { sha: Some(sha) }) => json!({
                "status": "created",
                "commitSha": sha,
                "subject": self.input.subject,
            }),
        };
        let push = outcome.push.as_ref().map(Pushed::encode);
        let pull_request = outcome.pull_request.as_ref().map(OpenedPullRequest::encode);
        let result = json!({
            "action": kind.name(),
            "branch": skipped,
            "commit": commit,
            "push": push.unwrap_or_else(|| skipped.clone()),
            "pr": pull_request.unwrap_or_else(|| skipped.clone()),
            "toast": toast,
        });
        self.progress
            .emit(json!({ "kind": "action_finished", "result": result }));
        Ok(result)
    }

    /// The push and the pull request, and the toast that tells of them.
    async fn publish(
        &mut self,
        published: &Published,
        outcome: &mut Outcome,
    ) -> Result<Value, Stop> {
        let pull_requests = &published.pull_requests;
        let git = &pull_requests.git;
        let branch = published.details.branch.as_deref();
        if published.needs_push {
            self.phase = Some("push");
            self.progress.phase("push", "Pushing...");
            let pushed = self.progress.or_cancelled(git.push(branch)).await?;
            if pushed.is_pushed() {
                share_branch_base(git.vcs.node(), &git.cwd, &pushed.branch).await;
            }
            outcome.push = Some(pushed);
        }
        if self.input.kind.opens() {
            let label = pull_requests.terms().await.short_label;
            self.phase = Some("pr");
            self.progress.phase("pr", &format!("Preparing {label}..."));
            let pushed_to = outcome.push.as_ref().and_then(|pushed| {
                (pushed.push_remote.as_deref()).zip(pushed.upstream_branch.as_deref())
            });
            let asker = Asker {
                thread_id: self.input.thread_id.as_deref(),
                project_id: self.input.project_id.as_deref(),
            };
            let opened = pull_requests.open(branch, pushed_to, &asker, &self.progress);
            outcome.pull_request = Some(self.progress.or_cancelled(opened).await?);
        }
        let toast = self.toast(pull_requests, outcome);
        let toast = async { Ok::<_, StepError>(toast.await) };
        self.progress.or_cancelled(toast).await
    }

    /// `linkCreatedPullRequest` and `refreshPushedPullRequests` of `ws.ts`, which never fail.
    async fn finished(&self, node: &crate::node_calls::NodeCalls, result: &Value) {
        let opened =
            self.input.thread_id.is_some() && result["pr"]["status"] != "skipped_not_requested";
        if !opened && result["push"]["status"] != "pushed" {
            return;
        }
        let mut input = json!({ "cwd": self.input.cwd, "result": result });
        if let Some(thread_id) = &self.input.thread_id {
            input["threadId"] = json!(thread_id);
        }
        if let Some(project_id) = &self.input.project_id {
            input["projectId"] = json!(project_id);
        }
        if (crate::node_dispatch::dispatch(node, FINISHED, input).await).is_err() {
            tracing::warn!("the server was not told of a pushed branch");
        }
    }

    /// The description names the commit's subject even when the title tells of the push.
    fn with_subject(&self, title: String, committed: bool) -> Value {
        let mut toast = json!({ "title": title });
        if committed {
            toast["description"] = json!(truncated(&self.input.subject));
        }
        toast
    }

    fn toast_of_commit(&self, outcome: &Outcome) -> Value {
        let sha = outcome
            .commit
            .as_ref()
            .and_then(|commit| commit.sha.as_deref());
        let Some(sha) = sha else {
            return json!({ "title": "Done", "cta": { "kind": "none" } });
        };
        let mut toast = self.with_subject(format!("Committed {}", utf16_prefix(sha, 7)), true);
        toast["cta"] = json!({
            "kind": "run_action",
            "label": "Push",
            "action": { "kind": "push" },
        });
        toast
    }

    /// `buildCompletionToast` of an action that published.
    async fn toast(&self, pull_requests: &PullRequests, outcome: &Outcome) -> Value {
        let terms = pull_requests.terms().await;
        let sha = outcome
            .commit
            .as_ref()
            .and_then(|commit| commit.sha.as_deref());
        let pushed = outcome.push.as_ref().filter(|pushed| pushed.is_pushed());
        let mut toast = if let Some(opened) = &outcome.pull_request {
            let verb = if opened.created { "Created" } else { "Opened" };
            let number = opened.number.map(|number| format!(" #{number}"));
            let number = number.unwrap_or_default();
            let mut toast = json!({ "title": format!("{verb} {}{number}", terms.short_label) });
            if !opened.title.is_empty() {
                toast["description"] = json!(truncated(&opened.title));
            }
            toast
        } else if let Some(pushed) = pushed {
            let commit = sha.map(|sha| format!(" {}", utf16_prefix(sha, 7)));
            let to = pushed.upstream_branch.as_ref().unwrap_or(&pushed.branch);
            let title = format!("Pushed{} to {to}", commit.unwrap_or_default());
            self.with_subject(title, sha.is_some())
        } else if let Some(sha) = sha {
            self.with_subject(format!("Committed {}", utf16_prefix(sha, 7)), true)
        } else {
            json!({ "title": "Done" })
        };

        let details = pull_requests.git.details().await;
        let is_default = details
            .as_ref()
            .is_some_and(|details| details.is_default_branch);
        let opened = outcome
            .pull_request
            .as_ref()
            .and_then(|opened| opened.url.clone());
        let mut url = opened.clone();
        if let Some(details) = &details
            && !self.input.kind.opens()
            && pushed.is_some()
            && !is_default
            && details.upstream_ref.is_some()
        {
            url = open_url(pull_requests, details).await;
        }
        let url =
            url.filter(|url| !url.is_empty() && (!is_default || outcome.pull_request.is_some()));
        toast["cta"] = if let Some(url) = url {
            json!({
                "kind": "open_pr",
                "label": format!("View {}", terms.short_label),
                "url": url,
            })
        } else if !self.input.kind.opens() && pushed.is_some() && details.is_some() && !is_default {
            json!({
                "kind": "run_action",
                "label": format!("Create {}", terms.short_label),
                "action": { "kind": "create_pr" },
            })
        } else {
            json!({ "kind": "none" })
        };
        toast
    }

    async fn step(
        &self,
        operation: &str,
        args: &[&str],
        stdin: Option<String>,
        allow_non_zero_exit: bool,
    ) -> Result<GitResult, Stop> {
        if self.progress.events.is_closed() {
            return Err(Stop::Cancelled);
        }
        let mut run = GitRun::new(operation, &self.input.cwd, strings(args));
        run.stdin = stdin;
        run.max_output = MAX_OUTPUT;
        run.allow_non_zero_exit = allow_non_zero_exit;
        execute_git(&self.git, &run).await.map_err(|error| {
            Stop::from(match error {
                GitFailure::Error(error) => error,
                GitFailure::HandBack => spawn_failed(operation, &self.input.cwd, &run.args),
            })
        })
    }

    /// The driver's `commit`, staging included. `None`: there was nothing to commit.
    async fn commit(&mut self) -> Result<Option<String>, Stop> {
        if self.input.file_paths.is_empty() {
            let operation = "GitVcsDriver.commit.addAll";
            self.step(operation, &["add", "-A"], None, false).await?;
        } else {
            let operation = "GitVcsDriver.commit.reset";
            self.step(operation, &["reset", "--quiet"], None, false)
                .await?;
            // Status paths are repository-relative, while cwd can be a subdirectory.
            let pathspecs = (self.input.file_paths.iter())
                .map(|path| format!(":(top,literal){path}\0"))
                .collect();
            let args = ["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"];
            let operation = "GitVcsDriver.commit.addSelected";
            self.step(operation, &args, Some(pathspecs), false).await?;
        }
        if !self.has_staged_changes().await? {
            return Ok(None);
        }
        self.run_commit().await?;
        if let Some(hook) = self.hook.take() {
            self.progress.emit(json!({
                "kind": "hook_finished",
                "hookName": hook,
                "exitCode": 0,
                "durationMs": null,
            }));
        }
        let operation = "GitVcsDriver.commit.revParseHead";
        let args = ["rev-parse", "HEAD"];
        let head = self.step(operation, &args, None, false).await?;
        Ok(Some(js_trim(&head.stdout).to_owned()))
    }

    /// Of selected files, only those named count: a folder among them commits nothing.
    async fn has_staged_changes(&self) -> Result<bool, Stop> {
        let operation = "GitVcsDriver.commit.stagedChanges";
        if self.input.file_paths.is_empty() {
            let args = [&DIFF_CACHED[..], &["--quiet"]].concat();
            let staged = self.step(operation, &args, None, true).await?;
            return Ok(staged.exit_code != Some(0));
        }
        let args = [&DIFF_CACHED[..], &["--no-renames", "--name-only", "-z"]].concat();
        let staged = self.step(operation, &args, None, false).await?;
        Ok((staged.stdout.split('\0'))
            .any(|file| self.input.file_paths.iter().any(|path| path == file)))
    }

    /// `git commit`, telling what it and its hooks print and when a hook starts and ends.
    async fn run_commit(&mut self) -> Result<(), Stop> {
        let cwd = self.input.cwd.clone();
        let mut args = strings(&["commit", "-m", &self.input.subject]);
        if !self.input.body.is_empty() {
            args.extend(["-m".to_owned(), self.input.body.clone()]);
        }
        let failed =
            |detail: &str| Stop::from(context_error(COMMIT_OPERATION, &cwd, &args, detail));
        // Closed at once: on Windows Git could not write to it otherwise.
        let trace_file = tempfile::Builder::new()
            .prefix("ortres-git-trace2-")
            .suffix(".json")
            .tempfile()
            .map_err(|_| failed("Failed to create Git trace monitor."))?
            .into_temp_path();
        let mut trace = HookTrace::new(trace_file.to_path_buf());
        let trace_env = trace_file.to_string_lossy().into_owned();
        let child = spawn_child(&ChildCommand {
            command: self.git.clone(),
            args: args.clone(),
            cwd: Some(cwd.clone()),
            env: Some(environment(vec![(
                "GIT_TRACE2_EVENT".to_owned(),
                trace_env,
            )])),
            force_kill_after: Some(FORCE_KILL_AFTER),
            ..ChildCommand::default()
        })
        .map_err(|_| failed("Failed to spawn Git process."))?;
        let scope = child.scope;
        let exit = scope.exit_code().fuse();
        let deadline = tokio::time::sleep(COMMIT_TIMEOUT);
        tokio::pin!(exit, deadline);
        let mut poll = tokio::time::interval(HOOK_POLL);
        let mut output = stream::select(
            chunks(child.stdout).map(|chunk| (Pipe::Stdout, chunk)),
            chunks(child.stderr).map(|chunk| (Pipe::Stderr, chunk)),
        );
        let events = self.progress.events.clone();
        let (mut stdout, mut stderr) = (Lines::default(), Lines::default());
        let mut drained = false;
        let ended = loop {
            tokio::select! {
                () = events.closed() => break Err(Stop::Cancelled),
                () = &mut deadline => {
                    break Err(Stop::from(timed_out_error(COMMIT_OPERATION, &cwd, &args)));
                }
                _ = poll.tick() => self.tell_hooks(trace.read(false)),
                chunk = output.next(), if !drained => {
                    self.tell_hooks(trace.read(false));
                    let Some((pipe, chunk)) = chunk else {
                        drained = true;
                        self.tell_lines(Pipe::Stdout, stdout.end());
                        self.tell_lines(Pipe::Stderr, stderr.end());
                        continue;
                    };
                    let lines = match pipe {
                        Pipe::Stdout => &mut stdout,
                        Pipe::Stderr => &mut stderr,
                    };
                    let length = lines.bytes.len() + chunk.len();
                    if length > MAX_OUTPUT {
                        break Err(Stop::from(output_exceeded_error(
                            COMMIT_OPERATION, &cwd, &args, MAX_OUTPUT, length,
                        )));
                    }
                    let complete = lines.push(&chunk);
                    self.tell_lines(pipe, complete);
                }
                exit = &mut exit, if drained => break Ok(exit),
            }
        };
        scope.close().await;
        let exit = ended?;
        self.tell_hooks(trace.read(true));
        match exit {
            Ok(0) => Ok(()),
            Ok(code) => Err(Stop::from(exit_error(
                COMMIT_OPERATION,
                &cwd,
                &args,
                Some(code),
                &String::from_utf8_lossy(&stdout.bytes),
                &String::from_utf8_lossy(&stderr.bytes),
                None,
            ))),
            Err(_) => Err(failed("Failed to read Git process exit code.")),
        }
    }

    fn tell_lines(&self, pipe: Pipe, lines: Vec<String>) {
        for line in lines {
            let text = js_trim(&line);
            if text.is_empty() {
                continue;
            }
            self.progress.emit(json!({
                "kind": "hook_output",
                "hookName": self.hook,
                "stream": pipe.name(),
                "text": js_trim_end(utf16_prefix(text, MAX_PROGRESS_LENGTH)),
            }));
        }
    }

    fn tell_hooks(&mut self, hooks: Vec<HookEvent>) {
        for hook in hooks {
            match hook {
                HookEvent::Started(name) => {
                    self.progress
                        .emit(json!({ "kind": "hook_started", "hookName": name }));
                    self.hook = Some(name);
                }
                HookEvent::Finished {
                    name,
                    exit_code,
                    duration_ms,
                } => {
                    if self.hook.as_ref() == Some(&name) {
                        self.hook = None;
                    }
                    self.progress.emit(json!({
                        "kind": "hook_finished",
                        "hookName": name,
                        "exitCode": exit_code,
                        "durationMs": duration_ms,
                    }));
                }
            }
        }
    }
}

/// The open pull request of the pushed branch; a failed lookup finds none.
async fn open_url(pull_requests: &PullRequests, details: &Details) -> Option<String> {
    let head = HeadOf {
        branch: details.branch.as_deref()?,
        upstream_ref: details.upstream_ref.as_deref(),
        remote_name: None,
    };
    let head = pull_requests.head_context(&head).await.ok()?;
    let found = pull_requests.find_open(&head).await.ok()??;
    Some(found.url)
}

fn spawn_failed(operation: &str, cwd: &str, args: &[String]) -> Value {
    context_error(operation, cwd, args, "Failed to spawn Git process.")
}

/// What one stream printed, handed out line by line. Git redraws progress with a bare CR.
#[derive(Default)]
struct Lines {
    bytes: Vec<u8>,
    line_start: usize,
}

impl Lines {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        let from = self.bytes.len();
        self.bytes.extend_from_slice(chunk);
        let mut lines = Vec::new();
        for index in from..self.bytes.len() {
            if matches!(self.bytes.get(index), Some(b'\r' | b'\n')) {
                lines.extend(self.take_to(index));
                self.line_start = index + 1;
            }
        }
        lines
    }

    fn end(&mut self) -> Vec<String> {
        let line = self.take_to(self.bytes.len());
        self.line_start = self.bytes.len();
        line.into_iter().collect()
    }

    fn take_to(&self, end: usize) -> Option<String> {
        let line = self.bytes.get(self.line_start..end)?;
        (!line.is_empty()).then(|| String::from_utf8_lossy(line).into_owned())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum HookEvent {
    Started(String),
    Finished {
        name: String,
        exit_code: Option<i64>,
        duration_ms: u64,
    },
}

/// `createTrace2Monitor`: the hooks in the event log Git appends to.
struct HookTrace {
    path: PathBuf,
    read: u64,
    pending: Vec<u8>,
    running: HashMap<String, (String, Instant)>,
}

impl HookTrace {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            read: 0,
            pending: Vec::new(),
            running: HashMap::new(),
        }
    }

    /// What the log gained since the last call. `end` also takes a last line without its break.
    fn read(&mut self, end: bool) -> Vec<HookEvent> {
        let mut added = Vec::new();
        let read = std::fs::File::open(&self.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.read))?;
            file.read_to_end(&mut added)
        });
        if let Err(error) = read {
            tracing::warn!(%error, "could not read the hooks of a commit");
        }
        self.read += added.len() as u64;
        self.pending.append(&mut added);
        let complete = match self.pending.iter().rposition(|byte| *byte == b'\n') {
            _ if end => self.pending.len(),
            Some(index) => index + 1,
            None => 0,
        };
        let lines: Vec<u8> = self.pending.drain(..complete).collect();
        (lines.split(|byte| *byte == b'\n'))
            .filter_map(|line| self.event(&serde_json::from_slice(line).ok()?))
            .collect()
    }

    fn event(&mut self, record: &Value) -> Option<HookEvent> {
        let hook_name = (record["hook_name"].as_str())
            .map(js_trim)
            .filter(|name| !name.is_empty());
        // Git processes that a hook starts write to the same log and count their children anew.
        let child = match &record["child_id"] {
            Value::String(id) => Some(id.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        };
        let key = match (child, record["sid"].as_str()) {
            (Some(id), Some(session)) => format!("{session}\n{id}"),
            (Some(id), None) => id,
            (None, _) => hook_name?.to_owned(),
        };
        match record["event"].as_str()? {
            "child_start" if record["child_class"] == "hook" => {
                let started = self.running.get(&key).map(|(name, _)| name.as_str());
                let name = hook_name.or(started)?.to_owned();
                self.running.insert(key, (name.clone(), Instant::now()));
                Some(HookEvent::Started(name))
            }
            "child_exit" => {
                let (name, started) = self.running.remove(&key)?;
                Some(HookEvent::Finished {
                    name,
                    exit_code: record["code"].as_i64(),
                    duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "git_run_stacked_action_tests.rs"]
mod tests;
