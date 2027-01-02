//! `git.runStackedAction`: `GitManager.runStackedAction` under `GitWorkflowService`'s checkout
//! lease: the feature branch, the commit, the push and the pull request.
//!
//! Node keeps a remote it alone can name a host for, and a server whose settings or secrets this
//! one cannot read: both need Node's own discovery or key store. That is decided before the first
//! event, while nothing is written, so no step ever runs twice.
//!
//! Node's model still writes the texts, and Node links a pull request to its thread and refreshes
//! what it keeps of the pull requests (`OrtresdStackedActions.ts`, `OrtresdDispatch.ts`).

use std::collections::HashMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_fs::read_file::is_plain_root;
use ortres_protocol::{Failure, Router};
use ortres_provider::acp_content::{utf16_len, utf16_prefix};
use ortres_provider::node_child_process::{ChildCommand, chunks, spawn_child};
use ortres_shared::branch_names::{
    resolve_auto_feature_branch_name, sanitize_branch_fragment, sanitize_feature_branch_name,
};
use ortres_shared::js_text::{js_trim, js_trim_end};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::git_command_error::{
    context_error, exit_error, message_of, output_exceeded_error, timed_out_error,
};
use crate::git_commit_staging::{CommitGit, MAX_OUTPUT, Pathspecs, strings};
use crate::git_execute::{GitFailure, GitRun, execute_git};
use crate::git_resolve_pull_request::provider_failure;
use crate::git_stacked_pull_request::{Asker, HeadOf, OpenedPullRequest, PullRequests};
use crate::git_stacked_push::{Details, Pushed, StackedGit};
use crate::git_switch_ref_run::create_and_switch_ref_locked;
use crate::git_without_node::refusals::BUSY;
use crate::methods::{Deferred, hand_back_because, is_untrimmed, require_scope};
use crate::project::project_clone_git::environment;
use crate::server_source_control_provider::SourceControlProviderError;
use crate::source_control::server_source_control_host::git::{
    HostGit, LEASE_LOST, LOCK_REFUSED, checkout_still_held, under_checkout,
};
use crate::source_control::source_control_services::SourceControlServices;
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner::INVALIDATE_STATUS;
use crate::vcs_write::{
    LeasedConfigLock, NotGiven, WriteLease, WriteLock, refresh_status_after, share_branch_base,
};
use crate::workspace::workspace_lease::outlive;

pub const GIT_RUN_STACKED_ACTION: &str = "git.runStackedAction";

/// Links the pull request to its thread and refreshes the pushed ones (`OrtresdDispatch.ts`).
const FINISHED: &str = "stackedActionFinished";
const INVALIDATE_TIMEOUT: Duration = Duration::from_secs(10);
const CREATE_REF: &str = "GitVcsDriver.createRef";
const COMMIT_OPERATION: &str = "GitVcsDriver.commit.commit";
/// `COMMIT_TIMEOUT_MS`.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const FORCE_KILL_AFTER: Duration = Duration::from_secs(1);
/// `OrtresdStackedActions.ts`.
const COMMIT_TEXT: &str = "stackedActionCommitText";
/// `limitContext` of the summary and of the patch, in UTF-16 units.
const MAX_SUMMARY: usize = 8_000;
const MAX_PATCH: usize = 50_000;
const MAX_MESSAGE_LENGTH: usize = 10_000;
/// `MAX_PROGRESS_TEXT_LENGTH`.
const MAX_PROGRESS_LENGTH: usize = 500;
/// `TOAST_DESCRIPTION_MAX`.
const MAX_TOAST_LENGTH: usize = 72;
const COMMIT_INDEX_SYNC_FAILED_DESCRIPTION: &str =
    "Git could not update its index after the commit. Check git status before your next commit.";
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct Message {
    subject: String,
    body: String,
}

fn trim_blank_lines(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let start = lines
        .iter()
        .position(|line| !line.trim().is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(start, |index| index + 1);
    lines[start..end].join("\n")
}

impl Message {
    /// `parseCustomCommitMessage`.
    fn read(text: &str) -> Self {
        let text = text.replace("\r\n", "\n");
        let (subject, body) = text.split_once('\n').unwrap_or((&text, ""));
        Self {
            subject: js_trim(subject).to_owned(),
            body: trim_blank_lines(body),
        }
    }
}

/// A `GitRunStackedActionInput`.
/// A branch named from a commit subject treats slashes as text, not as a namespace. Cleaning the
/// fragment first also turns look-alikes such as the full-width slash into a plain one.
fn feature_branch_name_from_subject(subject: &str) -> String {
    let fragment = sanitize_branch_fragment(subject).replace('/', "-");
    sanitize_feature_branch_name(&fragment)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActionInput {
    action_id: String,
    cwd: String,
    kind: Kind,
    /// What the user wrote; else a model writes it.
    message: Option<Message>,
    feature_branch: bool,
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
        let feature_branch = match payload.get("featureBranch") {
            None => false,
            Some(value) => value.as_bool()?,
        };
        if !optional("threadId") || !optional("projectId") || !optional("commitMessage") {
            return None;
        }
        let kind = Kind::read(payload.get("action")?.as_str()?)?;
        let cwd = text("cwd").filter(|cwd| is_plain_root(cwd))?;
        let message = text("commitMessage").unwrap_or_default();
        if utf16_len(message) > MAX_MESSAGE_LENGTH {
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
        Some(Self {
            action_id: text("actionId")?.to_owned(),
            cwd: cwd.to_owned(),
            kind,
            message: (!message.is_empty()).then(|| Message::read(message)),
            feature_branch,
            file_paths,
            thread_id: text("threadId").map(str::to_owned),
            project_id: text("projectId").map(str::to_owned),
        })
    }

    /// As `clientRpcRequiredScopes`: a pull request's text is written from the thread.
    fn reads_the_thread(&self) -> bool {
        self.kind.opens() && self.thread_id.is_some()
    }

    fn asker(&self) -> Asker<'_> {
        Asker {
            thread_id: self.thread_id.as_deref(),
            project_id: self.project_id.as_deref(),
        }
    }

    async fn is_in_work_tree(&self, git: &str) -> bool {
        let args = strings(&["rev-parse", "--is-inside-work-tree"]);
        let mut run = GitRun::new("GitVcsDriver.commit", &self.cwd, args);
        run.allow_non_zero_exit = true;
        let found = execute_git(git, &run).await;
        found.is_ok_and(|found| found.exit_code == Some(0) && js_trim(&found.stdout) == "true")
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
            let input = input.ok_or_else(|| hand_back_because(Deferred::Gate))?;
            if input.reads_the_thread() {
                require_scope(&scopes, "orchestration:read")?;
            }
            let git = (*git).clone();
            let git = git.ok_or_else(|| hand_back_because(Deferred::NoGit))?;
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
    let lease = match WriteLease::ask(vcs.node(), &input.cwd, WriteLock::Checkout).await {
        Ok(lease) => lease,
        Err(why) => {
            let refusal = without_lease(why, &input.cwd);
            let _ = events.send(Err(refusal));
            return;
        }
    };
    let planned = async {
        if input.kind.commits() && !input.is_in_work_tree(&git).await {
            return Err(no_work_tree(&input.cwd));
        }
        if input.kind == Kind::Commit {
            return Ok(None);
        }
        let services = services.ok_or_else(|| hand_back_because(Deferred::Unsupported))?;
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
        vcs: Arc::clone(vcs),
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

fn without_lease(why: NotGiven, cwd: &str) -> Failure {
    match why {
        NotGiven::Busy => Failure::Fail(StepError::manager("runStackedAction", cwd, BUSY).error),
        NotGiven::Refused => no_work_tree(cwd),
    }
}

fn no_work_tree(cwd: &str) -> Failure {
    let detail = "This folder is not a Git working tree.";
    Failure::Fail(StepError::manager("runStackedAction", cwd, detail).error)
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
        services.require_settings_for(GIT_RUN_STACKED_ACTION, &json!({ "cwd": cwd }))?;
        crate::node_dispatch::ready_for_git(vcs.node()).await?;
        let handle = services.providers.resolve_handle(cwd, None).await;
        handle.map_err(provider_failure)?;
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
        let details = details.ok_or_else(|| no_work_tree(cwd))?;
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

/// `limitContext`.
pub(crate) fn limited(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.to_owned();
    }
    format!("{}\n\n[truncated]", utf16_prefix(text, max))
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
            GitFailure::Deferred => spawn_failed(operation, cwd, &[]),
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

pub enum Stop {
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

    pub fn still_wanted(&self) -> Result<(), Stop> {
        if self.events.is_closed() {
            return Err(Stop::Cancelled);
        }
        Ok(())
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
    /// The feature branch that was made for the commit.
    branch: Option<String>,
    commit: Option<Committed>,
    push: Option<Pushed>,
    pull_request: Option<OpenedPullRequest>,
}

/// The new commit; `None` where there was nothing to commit.
struct Committed(Option<NewCommit>);

struct NewCommit {
    sha: String,
    subject: String,
    /// Git recorded the commit, but the real index still holds the pre-commit selection.
    index_sync_failed: bool,
}

impl Outcome {
    fn new_commit(&self) -> Option<&NewCommit> {
        self.commit.as_ref()?.0.as_ref()
    }
}

/// `CommitAndBranchSuggestion`.
struct Suggestion {
    message: Message,
    branch: Option<String>,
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
    vcs: Arc<VcsState>,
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
        if self.input.feature_branch && !kind.commits() {
            let detail = "Feature-branch checkout is only supported for commit actions.";
            return Err(self.refused(detail));
        }
        let needs_push = published
            .as_ref()
            .is_some_and(|published| published.needs_push);
        let phases: Vec<&str> = [
            self.input.feature_branch.then_some("branch"),
            kind.commits().then_some("commit"),
            needs_push.then_some("push"),
            kind.opens().then_some("pr"),
        ]
        .into_iter()
        .flatten()
        .collect();
        self.progress
            .emit(json!({ "kind": "action_started", "phases": phases }));
        if let Some(published) = &published
            && !self.input.feature_branch
        {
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
            let mut branch = match &published {
                Some(published) => published.details.branch.clone(),
                None => self.current_branch().await?,
            };
            let mut suggestion = None;
            if self.input.feature_branch {
                self.phase = Some("branch");
                self.progress.phase("branch", "Preparing feature branch...");
                let (name, suggested) = self.start_branch(branch.as_deref()).await?;
                suggestion = Some(suggested);
                branch = Some(name.clone());
                outcome.branch = Some(name);
            }
            self.phase = Some("commit");
            let commit = self.commit_step(branch.as_deref(), suggestion).await?;
            outcome.commit = Some(Committed(commit));
        }
        let toast = match &published {
            None => self.toast_of_commit(&outcome),
            Some(published) => self.publish(published, &mut outcome).await?,
        };
        let toast = if outcome
            .new_commit()
            .is_some_and(|commit| commit.index_sync_failed)
        {
            let mut toast = toast;
            toast["description"] = json!(COMMIT_INDEX_SYNC_FAILED_DESCRIPTION);
            toast
        } else {
            toast
        };
        let skipped = json!({ "status": "skipped_not_requested" });
        let commit = match &outcome.commit {
            None => skipped.clone(),
            Some(Committed(None)) => json!({ "status": "skipped_no_changes" }),
            Some(Committed(Some(commit))) => json!({
                "status": "created",
                "commitSha": commit.sha,
                "subject": commit.subject,
            }),
        };
        let branch = match &outcome.branch {
            None => skipped.clone(),
            Some(name) => json!({ "status": "created", "name": name }),
        };
        let push = outcome.push.as_ref().map(Pushed::encode);
        let pull_request = outcome.pull_request.as_ref().map(OpenedPullRequest::encode);
        let result = json!({
            "action": kind.name(),
            "branch": branch,
            "commit": commit,
            "push": push.unwrap_or_else(|| skipped.clone()),
            "pr": pull_request.unwrap_or_else(|| skipped.clone()),
            "toast": toast,
        });
        self.progress
            .emit(json!({ "kind": "action_finished", "result": result }));
        Ok(result)
    }

    fn commit_git(&self) -> CommitGit<'_> {
        CommitGit {
            git: &self.git,
            cwd: &self.input.cwd,
            file_paths: &self.input.file_paths,
            progress: &self.progress,
        }
    }

    /// `None`: a detached HEAD.
    async fn current_branch(&self) -> Result<Option<String>, Stop> {
        let git = self.commit_git();
        let mut run = git.command(
            "GitVcsDriver.statusDetails.branch",
            &["branch", "--show-current"],
        );
        run.allow_non_zero_exit = true;
        let shown = git.run(run).await?;
        let branch = js_trim(&shown.stdout);
        Ok((!branch.is_empty()).then(|| branch.to_owned()))
    }

    /// `resolveCommitAndBranchSuggestion`; `None` where there is nothing to commit.
    async fn suggest(
        &self,
        branch: Option<&str>,
        with_branch: bool,
    ) -> Result<Option<Suggestion>, Stop> {
        let context = self
            .commit_git()
            .prepare(self.input.message.is_none())
            .await?;
        let Some(context) = context else {
            return Ok(None);
        };
        if let Some(message) = &self.input.message {
            return Ok(Some(Suggestion {
                message: message.clone(),
                branch: None,
            }));
        }
        let request = json!({
            "cwd": self.input.cwd,
            "branch": branch,
            "includeBranch": with_branch,
            "stagedSummary": limited(&context.summary, MAX_SUMMARY),
            "stagedPatch": limited(&context.patch, MAX_PATCH),
        });
        let asker = self.input.asker();
        let written = asker.ask(self.vcs.node(), COMMIT_TEXT, request);
        let written = self.progress.or_cancelled(written).await?;
        let written = written.unwrap_or_default();
        let (Some(subject), Some(body)) = (written["subject"].as_str(), written["body"].as_str())
        else {
            return Err(self.refused("The server did not write the commit message."));
        };
        // The model takes minutes, in which the checkout may have gone to somebody else.
        if !checkout_still_held().await {
            return Err(self.refused(LEASE_LOST));
        }
        Ok(Some(Suggestion {
            message: Message {
                subject: subject.to_owned(),
                body: body.to_owned(),
            },
            branch: written["branch"].as_str().map(str::to_owned),
        }))
    }

    /// `runFeatureBranchStep`: makes the branch and switches to it, with the changes in place.
    async fn start_branch(&self, current: Option<&str>) -> Result<(String, Suggestion), Stop> {
        let cwd = self.input.cwd.as_str();
        let Some(suggestion) = self.suggest(current, true).await? else {
            return Err(Stop::Failed(StepError::manager(
                "runFeatureBranchStep",
                cwd,
                "Cannot create a feature branch because there are no changes to commit.",
            )));
        };
        let listed = [
            "branch",
            "--list",
            "--no-column",
            "--format=%(refname:lstrip=2)",
        ];
        let git = self.commit_git();
        let listed = git.command("GitVcsDriver.listLocalBranchNames", &listed);
        let listed = git.run(listed).await?.stdout;
        let existing: Vec<String> = (listed.split('\n'))
            .map(|name| js_trim(name).to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        let preferred = suggestion.branch.clone();
        let preferred = preferred
            .unwrap_or_else(|| feature_branch_name_from_subject(&suggestion.message.subject));
        let name = resolve_auto_feature_branch_name(&existing, &preferred);
        self.progress.still_wanted()?;
        // Not cut off when the caller leaves: a checkout killed midway is a half-written tree.
        let config = LeasedConfigLock::new(self.vcs.node(), cwd);
        let made = create_and_switch_ref_locked(&self.git, cwd, &name, None, &config).await;
        self.vcs.status_caches().forget_refs(cwd);
        made.map_err(|failure| match failure {
            GitFailure::Error(error) => Stop::from(error),
            GitFailure::Deferred => Stop::from(context_error(CREATE_REF, cwd, &[], LOCK_REFUSED)),
        })?;
        Ok((name, suggestion))
    }

    /// `runCommitStep`.
    async fn commit_step(
        &mut self,
        branch: Option<&str>,
        suggested: Option<Suggestion>,
    ) -> Result<Option<NewCommit>, Stop> {
        // Changes were looked for before a model wrote or a branch was made.
        let is_unverified = suggested.is_none() && self.input.message.is_some();
        let message = match (suggested, self.input.message.clone()) {
            (Some(suggested), _) => Some(suggested.message),
            (None, Some(message)) => Some(message),
            (None, None) => {
                self.progress
                    .phase("commit", "Generating commit message...");
                let suggested = self.suggest(branch, false).await?;
                suggested.map(|suggested| suggested.message)
            }
        };
        let Some(message) = message else {
            return Ok(None);
        };
        self.progress.phase("commit", "Committing...");
        let committed = self.commit(&message, is_unverified).await?;
        Ok(committed.map(|(sha, index_sync_failed)| NewCommit {
            sha,
            subject: message.subject,
            index_sync_failed,
        }))
    }

    /// The push and the pull request, and the toast that tells of them.
    async fn publish(
        &mut self,
        published: &Published,
        outcome: &mut Outcome,
    ) -> Result<Value, Stop> {
        let pull_requests = &published.pull_requests;
        let git = &pull_requests.git;
        let branch = outcome.branch.clone();
        let branch = branch.as_deref().or(published.details.branch.as_deref());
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
            let asker = self.input.asker();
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

    fn toast_of_commit(&self, outcome: &Outcome) -> Value {
        let Some(commit) = outcome.new_commit() else {
            return json!({ "title": "Done", "cta": { "kind": "none" } });
        };
        let mut toast = committed_toast(commit);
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
        let commit = outcome.new_commit();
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
            let sha = commit.map(|commit| format!(" {}", utf16_prefix(&commit.sha, 7)));
            let to = pushed.upstream_branch.as_ref().unwrap_or(&pushed.branch);
            let mut toast =
                json!({ "title": format!("Pushed{} to {to}", sha.unwrap_or_default()) });
            // The commit's subject, though the title tells of the push.
            if let Some(commit) = commit {
                toast["description"] = json!(truncated(&commit.subject));
            }
            toast
        } else if let Some(commit) = commit {
            committed_toast(commit)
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

    /// The driver's `commit`, staging included. `None`: there was nothing to commit.
    async fn commit(
        &mut self,
        message: &Message,
        is_unverified: bool,
    ) -> Result<Option<(String, bool)>, Stop> {
        let git = self.commit_git();
        let quiet = [&DIFF_CACHED[..], &["--quiet"]].concat();
        if is_unverified {
            let mut index = git.command("GitVcsDriver.commit.indexChanges", &quiet);
            index.allow_non_zero_exit = true;
            let matches_head = git.run(index).await?.exit_code == Some(0);
            // Staging an empty result would overwrite what is already staged.
            if !matches_head && git.prepare(false).await?.is_none() {
                return Ok(None);
            }
        }
        let selection = git.stage(None).await?;
        const STAGED: &str = "GitVcsDriver.commit.stagedChanges";
        let has_changes = if let Some(selection) = &selection {
            let mut args = strings(&[
                "commit",
                "--dry-run",
                "--short",
                "--untracked-files=no",
                "--only",
            ]);
            args.extend(selection.args.iter().cloned());
            let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut staged = git.command(STAGED, &borrowed);
            staged.stdin.clone_from(&selection.stdin);
            staged.allow_non_zero_exit = true;
            staged.append_truncation_marker = true;
            let checked = git.run(staged).await?;
            match checked.exit_code {
                Some(0) => true,
                Some(1) => false,
                _ => {
                    return Err(Stop::from(context_error(
                        STAGED,
                        &self.input.cwd,
                        &args,
                        "Failed to check staged changes.",
                    )));
                }
            }
        } else {
            let mut staged = git.command(STAGED, &quiet);
            staged.allow_non_zero_exit = true;
            git.run(staged).await?.exit_code != Some(0)
        };
        if !has_changes && !git.is_merging("GitVcsDriver.commit.mergeHead").await? {
            return Ok(None);
        }
        self.run_commit(message, selection.as_ref()).await?;
        let git = self.commit_git();
        // --only runs hooks on an index of its own, so a hook's `git add` never reaches the real
        // one. The commit is already recorded, so a failed sync is reported, not raised.
        let index_sync_failed = if let Some(only) = &selection {
            let args = ["reset", "--quiet", "HEAD"];
            let mut reset = git.command("GitVcsDriver.commit.syncSelectedIndex", &args);
            reset.args.extend(only.args.iter().cloned());
            reset.stdin.clone_from(&only.stdin);
            match git.run(reset).await {
                Ok(_) => false,
                Err(Stop::Cancelled) => return Err(Stop::Cancelled),
                Err(Stop::Failed(_)) => {
                    tracing::warn!("committed, but could not sync the selected paths in the index");
                    true
                }
            }
        } else {
            false
        };
        let args = ["rev-parse", "HEAD"];
        let head = git.command("GitVcsDriver.commit.revParseHead", &args);
        let head = js_trim(&git.run(head).await?.stdout).to_owned();
        if let Some(hook) = self.hook.take() {
            self.progress.emit(json!({
                "kind": "hook_finished",
                "hookName": hook,
                "exitCode": 0,
                "durationMs": null,
            }));
        }
        Ok(Some((head, index_sync_failed)))
    }

    /// `git commit`, telling what it and its hooks print and when a hook starts and ends.
    async fn run_commit(
        &mut self,
        message: &Message,
        only: Option<&Pathspecs>,
    ) -> Result<(), Stop> {
        self.progress.still_wanted()?;
        let cwd = self.input.cwd.clone();
        let body = trim_blank_lines(&message.body);
        let git_for_config = self.commit_git();
        let prefix = git_for_config
            .config("core.commentChar")
            .await?
            .filter(|prefix| !prefix.eq_ignore_ascii_case("auto"))
            .unwrap_or_else(|| "#".to_owned());
        let strips_message_line = git_for_config.config("commit.cleanup").await?.as_deref()
            == Some("strip")
            && message
                .subject
                .split('\n')
                .chain(body.split('\n'))
                .any(|line| line.starts_with(&prefix));
        let mut args = strings(&["commit"]);
        if strips_message_line {
            args.push("--cleanup=whitespace".to_owned());
        }
        args.extend(strings(&["-m", &message.subject]));
        if !body.is_empty() {
            args.extend(strings(&["-m", &body]));
        }
        if let Some(only) = only {
            args.push("--only".to_owned());
            args.extend(only.args.iter().cloned());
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
        if let Some(paths) = only.and_then(|only| only.stdin.clone())
            && let Some(mut stdin) = scope.take_stdin()
        {
            // What Git says about an input it did not read is the better answer.
            tokio::spawn(async move {
                let _ = stdin.write_all(paths.as_bytes()).await;
            });
        }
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

fn committed_toast(commit: &NewCommit) -> Value {
    json!({
        "title": format!("Committed {}", utf16_prefix(&commit.sha, 7)),
        "description": truncated(&commit.subject),
    })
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
