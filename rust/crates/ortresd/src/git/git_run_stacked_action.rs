//! `git.runStackedAction` for a commit whose message the user wrote: `GitManager.runStackedAction`
//! under `GitWorkflowService`'s checkout lease, and the driver's `commit`.
//!
//! Node keeps every other action: a message a model writes, a feature branch, a push and a pull
//! request. It also keeps a commit in a repository where something is staged or a merge,
//! cherry-pick or revert is under way. That is decided before the first event, while nothing is
//! written, so no step ever runs twice.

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

use crate::git_command_error::{context_error, exit_error, output_exceeded_error, timed_out_error};
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::methods::{HandBack, hand_back_because, is_untrimmed, require_scope};
use crate::project::project_clone_git::environment;
use crate::vcs_branch::VcsState;
use crate::vcs_write::{WriteLease, WriteLock, refresh_status_after};
use crate::workspace::workspace_lease::outlive;

pub const GIT_RUN_STACKED_ACTION: &str = "git.runStackedAction";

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

/// A `GitRunStackedActionInput` this server runs itself.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CommitInput {
    action_id: String,
    cwd: String,
    subject: String,
    body: String,
    file_paths: Vec<String>,
}

impl CommitInput {
    fn read(payload: &Value) -> Option<Self> {
        let text = |key: &str| {
            let text = payload.get(key)?.as_str()?;
            (!text.is_empty() && is_untrimmed(text) && !text.contains('\0')).then_some(text)
        };
        let optional = |key: &str| payload.get(key).is_none() || text(key).is_some();
        if payload.get("action")?.as_str()? != "commit"
            || !(payload.get("featureBranch")).is_none_or(|value| *value == Value::Bool(false))
            || !optional("threadId")
            || !optional("projectId")
        {
            return None;
        }
        let cwd = text("cwd").filter(|cwd| is_plain_root(cwd))?;
        let message = text("commitMessage").filter(|text| utf16_len(text) <= MAX_MESSAGE_LENGTH)?;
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
            subject: js_trim(subject).to_owned(),
            body: js_trim(body).to_owned(),
            file_paths,
        })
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
    CommitInput::read(payload).is_some()
}

pub fn mount(
    router: Router,
    scopes: &Arc<Vec<String>>,
    vcs: &Arc<VcsState>,
    git: Arc<Option<String>>,
) -> Router {
    let (scopes, vcs) = (scopes.clone(), vcs.clone());
    router.stream(GIT_RUN_STACKED_ACTION, move |payload, _| {
        let started = require_scope(&scopes, "source-control:write").and_then(|()| {
            let input = CommitInput::read(&payload);
            let input = input.ok_or_else(|| hand_back_because(HandBack::Gate))?;
            let git = (*git).clone();
            let git = git.ok_or_else(|| hand_back_because(HandBack::NoGit))?;
            Ok(stream(vcs.clone(), git, input))
        });
        started.unwrap_or_else(|failure| stream::once(async { Err(failure) }).boxed())
    })
}

/// The events of the action. A caller that leaves stops it between two steps, and ends a commit
/// that runs.
fn stream(
    vcs: Arc<VcsState>,
    git: String,
    input: CommitInput,
) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
    let (events, received) = mpsc::unbounded_channel();
    outlive(async move { run(&vcs, git, input, events).await });
    stream::unfold(received, |mut received| async move {
        received.recv().await.map(|event| (event, received))
    })
    .boxed()
}

async fn run(vcs: &Arc<VcsState>, git: String, input: CommitInput, events: Events) {
    let lease = WriteLease::acquire(vcs.node(), &input.cwd, WriteLock::Checkout).await;
    let Some(lease) = lease else {
        let _ = events.send(Err(hand_back_because(HandBack::Lease)));
        return;
    };
    if !input.is_plain_commit(&git).await {
        lease.release().await;
        let _ = events.send(Err(hand_back_because(HandBack::Unsupported)));
        return;
    }
    let cwd = input.cwd.clone();
    let mut action = Action {
        git,
        input,
        events: events.clone(),
        hook: None,
    };
    let answer = action.run().await;
    lease.release().await;
    refresh_status_after(vcs, &cwd);
    if let Err(Stop::Failed(error)) = answer {
        let _ = events.send(Err(Failure::Fail(error)));
    }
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

/// `GitCommandError.message`.
fn message_of(error: &Value) -> String {
    let text = |key: &str| error[key].as_str().unwrap_or_default();
    let reason = (error["reason"].as_str())
        .map(|reason| format!(" ({reason})"))
        .unwrap_or_default();
    format!(
        "Git command failed in {} ({}): {}{reason}",
        text("operation"),
        text("cwd"),
        text("detail"),
    )
}

/// `truncateText`.
fn truncated(text: &str) -> String {
    if utf16_len(text) <= MAX_TOAST_LENGTH {
        return text.to_owned();
    }
    let kept = utf16_prefix(text, MAX_TOAST_LENGTH - 3);
    format!("{}...", js_trim_end(kept))
}

enum Stop {
    /// The caller left. Nobody hears of it.
    Cancelled,
    /// A `GitCommandError`.
    Failed(Value),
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
    input: CommitInput,
    events: Events,
    /// The hook that runs now.
    hook: Option<String>,
}

impl Action {
    fn emit(&self, event: Value) {
        let mut full = json!({
            "actionId": self.input.action_id,
            "cwd": self.input.cwd,
            "action": "commit",
        });
        if let (Some(full), Value::Object(event)) = (full.as_object_mut(), event) {
            full.extend(event);
        }
        let _ = self.events.send(Ok(vec![full]));
    }

    async fn run(&mut self) -> Result<(), Stop> {
        self.emit(json!({ "kind": "action_started", "phases": ["commit"] }));
        self.emit(json!({ "kind": "phase_started", "phase": "commit", "label": "Committing..." }));
        let sha = match self.commit().await {
            Ok(sha) => sha,
            Err(stop) => {
                if let Stop::Failed(error) = &stop {
                    self.emit(json!({
                        "kind": "action_failed",
                        "phase": "commit",
                        "message": message_of(error),
                    }));
                }
                return Err(stop);
            }
        };
        let (commit, toast) = match sha {
            Some(sha) => {
                let subject = &self.input.subject;
                let title = format!("Committed {}", utf16_prefix(&sha, 7));
                (
                    json!({ "status": "created", "commitSha": sha, "subject": subject }),
                    json!({
                        "title": title,
                        "description": truncated(subject),
                        "cta": {
                            "kind": "run_action",
                            "label": "Push",
                            "action": { "kind": "push" },
                        },
                    }),
                )
            }
            None => (
                json!({ "status": "skipped_no_changes" }),
                json!({ "title": "Done", "cta": { "kind": "none" } }),
            ),
        };
        let skipped = json!({ "status": "skipped_not_requested" });
        self.emit(json!({
            "kind": "action_finished",
            "result": {
                "action": "commit",
                "branch": skipped,
                "commit": commit,
                "push": skipped,
                "pr": skipped,
                "toast": toast,
            },
        }));
        Ok(())
    }

    async fn step(
        &self,
        operation: &str,
        args: &[&str],
        stdin: Option<String>,
        allow_non_zero_exit: bool,
    ) -> Result<GitResult, Stop> {
        if self.events.is_closed() {
            return Err(Stop::Cancelled);
        }
        let mut run = GitRun::new(operation, &self.input.cwd, strings(args));
        run.stdin = stdin;
        run.max_output = MAX_OUTPUT;
        run.allow_non_zero_exit = allow_non_zero_exit;
        execute_git(&self.git, &run).await.map_err(|error| {
            Stop::Failed(match error {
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
            self.emit(json!({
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
            |detail: &str| Stop::Failed(context_error(COMMIT_OPERATION, &cwd, &args, detail));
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
        let events = self.events.clone();
        let (mut stdout, mut stderr) = (Lines::default(), Lines::default());
        let mut drained = false;
        let ended = loop {
            tokio::select! {
                () = events.closed() => break Err(Stop::Cancelled),
                () = &mut deadline => {
                    break Err(Stop::Failed(timed_out_error(COMMIT_OPERATION, &cwd, &args)));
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
                        break Err(Stop::Failed(output_exceeded_error(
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
            Ok(code) => Err(Stop::Failed(exit_error(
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
            self.emit(json!({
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
                    self.emit(json!({ "kind": "hook_started", "hookName": name }));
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
                    self.emit(json!({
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
