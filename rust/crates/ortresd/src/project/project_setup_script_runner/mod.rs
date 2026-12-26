#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/project/ProjectSetupScriptRunner.ts`: runs a project's setup or settle
//! script in a terminal of the thread. `mod.rs` holds the types, how a command is wrapped so its
//! exit code can be read back, and the two terminal listeners; `project.rs` the run itself.

use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::project_commands::ProjectScript;
use ortres_orchestration::sql_client::Clock;
use ortres_provider::provider_core::server_snapshot_probe::Sleep;
use ortres_shared::js_text::js_trim_end;
use ortres_shared::keyed_lock::{self, KeyedLock};
use regex::Regex;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::project_service::{ProjectService, ProjectServiceError, ServerSettingsService};
use crate::terminal_host::{Listener, TerminalHost};
use crate::terminal_session::{OpenInput, TerminalError, WriteInput};
use crate::workspace::restore_missing_worktree::GetThreadShell;

mod project;

#[cfg(test)]
mod tests;

/// `ProjectSetupScriptRunnerResultStarted`.
pub struct ProjectSetupScriptRunnerResultStarted {
    pub script_id: String,
    pub script_name: String,
    pub script_command: String,
    pub terminal_id: String,
    pub cwd: String,
    pub r#async: bool,
    /// Only for an observed run. Dropping it once it was polled stops the setup and closes its
    /// terminal; dropping it before that only ends the observation.
    pub completion: Option<BoxFuture<'static, ProjectSetupScriptCompletion>>,
}

/// `ProjectSetupScriptCompletion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectSetupScriptCompletion {
    /// `None` means the terminal exited or closed before the sentinel.
    pub exit_code: Option<i64>,
    pub duration_ms: i64,
}

/// `ProjectSetupScriptRunnerResult`.
pub enum ProjectSetupScriptRunnerResult {
    NoScript,
    /// A thread a link below full access started does not run this project's setup script: the
    /// script is the user's own code, and such a link only grants T3's tools.
    SkippedForLink,
    Started(ProjectSetupScriptRunnerResultStarted),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectSetupScriptTrigger {
    #[default]
    Setup,
    Settle,
}

/// The project of `ProjectSetupScriptRunnerInput`, when the caller already has it.
#[derive(Clone)]
pub struct ProjectSetupScriptProject {
    pub id: String,
    pub workspace_root: String,
    pub scripts: Vec<ProjectScript>,
}

/// Runs inside the terminals' own lock, so it must not call them.
pub type OnOutputLine = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Default)]
pub struct ObserveCompletion {
    pub on_output_line: Option<OnOutputLine>,
}

/// `ProjectSetupScriptRunnerInput`.
#[derive(Clone, Default)]
pub struct ProjectSetupScriptRunnerInput {
    pub thread_id: String,
    pub project_id: Option<String>,
    pub project_cwd: Option<String>,
    pub worktree_path: String,
    pub trigger: ProjectSetupScriptTrigger,
    pub project: Option<ProjectSetupScriptProject>,
    pub observe_completion: Option<ObserveCompletion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectSetupScriptOperation {
    ReadThread,
    ResolveProject,
    ReadSettings,
    OpenTerminal,
}

impl ProjectSetupScriptOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadThread => "readThread",
            Self::ResolveProject => "resolveProject",
            Self::ReadSettings => "readSettings",
            Self::OpenTerminal => "openTerminal",
        }
    }
}

#[derive(Debug)]
pub enum ProjectSetupScriptOperationCause {
    Project(ProjectServiceError),
    Terminal(TerminalError),
    /// The projection store's or the settings' error as JSON.
    Other(Value),
}

#[derive(Debug)]
pub struct ProjectSetupScriptOperationError {
    pub thread_id: String,
    pub project_id: Option<String>,
    pub project_cwd: Option<String>,
    pub worktree_path: String,
    pub operation: ProjectSetupScriptOperation,
    pub cause: ProjectSetupScriptOperationCause,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSetupScriptProjectNotFoundError {
    pub thread_id: String,
    pub project_id: Option<String>,
    pub project_cwd: Option<String>,
    pub worktree_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSetupScriptUnsupportedShellError {
    pub shell: String,
}

#[derive(Debug)]
pub enum ProjectSetupScriptRunnerError {
    Operation(ProjectSetupScriptOperationError),
    ProjectNotFound(ProjectSetupScriptProjectNotFoundError),
    UnsupportedShell(ProjectSetupScriptUnsupportedShellError),
}

impl ProjectSetupScriptRunnerError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Operation(_) => "ProjectSetupScriptOperationError",
            Self::ProjectNotFound(_) => "ProjectSetupScriptProjectNotFoundError",
            Self::UnsupportedShell(_) => "ProjectSetupScriptUnsupportedShellError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Operation(error) => format!(
                "Project setup script operation '{}' failed for thread '{}' in '{}'.",
                error.operation.as_str(),
                error.thread_id,
                error.worktree_path
            ),
            Self::ProjectNotFound(error) => format!(
                "Project was not found for setup script execution for thread '{}' in '{}'.",
                error.thread_id, error.worktree_path
            ),
            Self::UnsupportedShell(_) => {
                "Project script completion is not supported in cmd.exe. Install PowerShell and retry."
                    .to_owned()
            }
        }
    }
}

impl std::fmt::Display for ProjectSetupScriptRunnerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectSetupScriptRunnerError {}

/// Ends when dropped. Must not be dropped by a listener.
pub type TerminalSubscription = Box<dyn Send>;

/// The `TerminalManager` methods this service calls.
pub trait TerminalManager: Send + Sync {
    fn open(&self, input: OpenInput) -> BoxFuture<'_, Result<Value, TerminalError>>;
    fn get_shell(&self, thread_id: &str, terminal_id: &str) -> Result<String, TerminalError>;
    /// Every event of every terminal. The listener runs under the terminals' lock.
    fn subscribe(&self, listener: Listener) -> TerminalSubscription;
    fn write(&self, input: &WriteInput) -> Result<(), TerminalError>;
    fn close<'a>(
        &'a self,
        thread_id: &'a str,
        terminal_id: &'a str,
    ) -> BoxFuture<'a, Result<(), TerminalError>>;
    fn close_idle<'a>(&'a self, thread_id: &'a str, terminal_id: &'a str) -> BoxFuture<'a, ()>;
}

impl TerminalManager for Arc<TerminalHost> {
    fn open(&self, input: OpenInput) -> BoxFuture<'_, Result<Value, TerminalError>> {
        Box::pin(TerminalHost::open(self, input))
    }

    fn get_shell(&self, thread_id: &str, terminal_id: &str) -> Result<String, TerminalError> {
        self.shell(thread_id, terminal_id)
    }

    fn subscribe(&self, listener: Listener) -> TerminalSubscription {
        Box::new(TerminalHost::subscribe(self, listener))
    }

    fn write(&self, input: &WriteInput) -> Result<(), TerminalError> {
        TerminalHost::write(self, input, None)
    }

    fn close<'a>(
        &'a self,
        thread_id: &'a str,
        terminal_id: &'a str,
    ) -> BoxFuture<'a, Result<(), TerminalError>> {
        Box::pin(TerminalHost::close(
            self,
            thread_id,
            Some(terminal_id),
            false,
        ))
    }

    fn close_idle<'a>(&'a self, thread_id: &'a str, terminal_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(TerminalHost::close_idle(self, thread_id, Some(terminal_id)))
    }
}

/// What `make` takes from its context.
#[derive(Clone)]
pub struct ProjectSetupScriptRunnerDeps {
    pub projects: Arc<ProjectService>,
    /// `ProjectionStoreV2.getThreadShell`.
    pub get_thread_shell: GetThreadShell,
    pub terminal_manager: Arc<dyn TerminalManager>,
    pub server_settings: Arc<dyn ServerSettingsService>,
    /// `SecureRandom.uuidV4`.
    pub uuid_v4: Arc<dyn Fn() -> String + Send + Sync>,
    /// `Clock.currentTimeMillis`.
    pub now: Clock,
    /// `Effect.sleep`.
    pub sleep: Sleep,
}

/// `ProjectSetupScriptRunner`. Dropping it stops the commands it has not typed yet.
pub struct ProjectSetupScriptRunner {
    deps: ProjectSetupScriptRunnerDeps,
    /// By thread and terminal, from closing the surviving terminal to opening the next one.
    starting: Arc<KeyedLock<(String, String)>>,
    command_writers: Mutex<JoinSet<()>>,
}

/// `make`. Its methods must run inside a tokio runtime.
pub fn make(deps: ProjectSetupScriptRunnerDeps) -> ProjectSetupScriptRunner {
    ProjectSetupScriptRunner {
        deps,
        starting: Arc::new(keyed_lock::make()),
        command_writers: Mutex::default(),
    }
}

// Random per-run tokens prevent script output from spoofing completion.
const COMPLETION_SENTINEL_PREFIX: &str = "__T3_SETUP_DONE__";
const OUTPUT_LINE_MAX_LENGTH: usize = 400;
const PARTIAL_LINE_MAX_LENGTH: usize = 4_096;

fn completion_sentinel(token: &str) -> String {
    format!("{COMPLETION_SENTINEL_PREFIX}_{token}:")
}

/// The first match of `completionSentinelPattern`: the exit code printed after the sentinel.
fn completion_sentinel_exit_code(line: &str, sentinel: &str) -> Option<Option<i64>> {
    line.match_indices(sentinel).find_map(|(at, _)| {
        let rest = &line[at + sentinel.len()..];
        let sign = usize::from(rest.starts_with('-'));
        let digits = (rest[sign..].bytes())
            .take_while(u8::is_ascii_digit)
            .count();
        (digits > 0).then(|| rest[..sign + digits].parse().ok())
    })
}

// ECMA-48: CSI, OSC, then any other escape as intermediates (0x20-0x2F) and one final byte.
static ESCAPE_SEQUENCE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[ -/]*[0-~]").ok()
});

fn strip_terminal_control(text: &str) -> String {
    let stripped = match ESCAPE_SEQUENCE.as_ref() {
        Some(pattern) => pattern.replace_all(text, ""),
        None => text.into(),
    };
    (stripped.chars())
        .filter(|character| {
            !matches!(character, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\x7f')
        })
        .collect()
}

/// The first `max_length` UTF-16 units, without half of a character.
fn utf16_head(text: &str, max_length: usize) -> &str {
    let mut length = 0;
    let end = text.char_indices().find(|(_, character)| {
        length += character.len_utf16();
        length > max_length
    });
    end.map_or(text, |(at, _)| &text[..at])
}

/// The last `max_length` UTF-16 units, without half of a character.
fn utf16_tail(text: &str, max_length: usize) -> &str {
    let mut length = 0;
    let before = text.char_indices().rev().find(|(_, character)| {
        length += character.len_utf16();
        length > max_length
    });
    before.map_or(text, |(at, character)| &text[at + character.len_utf8()..])
}

// Line editors (zsh, fish, nu, bash 5.1+) enable bracketed paste when they start reading a command.
const BRACKETED_PASTE_ON: &str = "\x1b[?2004h";
const BRACKETED_PASTE_OFF: &str = "\x1b[?2004l";
// Longer than one subprocess poll plus its ps timeout, so a startup prompt is seen as busy first.
const SHELL_QUIET_FALLBACK: Duration = Duration::from_secs(3);

fn line_editor_reading(text: &str, previous: bool) -> bool {
    let on = text.rfind(BRACKETED_PASTE_ON);
    let off = text.rfind(BRACKETED_PASTE_OFF);
    if on == off { previous } else { on > off }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompletionShell {
    Posix,
    Fish,
    Nushell,
    Powershell,
}

fn resolve_completion_shell(shell: &str) -> Option<CompletionShell> {
    let name = shell.rsplit(['/', '\\']).next().unwrap_or(shell);
    let name = name.to_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "cmd" => None,
        "fish" => Some(CompletionShell::Fish),
        "nu" => Some(CompletionShell::Nushell),
        "pwsh" | "powershell" => Some(CompletionShell::Powershell),
        _ => Some(CompletionShell::Posix),
    }
}

// Canonical TTY input (before a line editor starts reading) caps a line below 1 KiB on Linux.
const POSIX_MAX_LINE_BYTES: usize = 1_023;
const POSIX_APPEND: &str = r#"__t3_command="$__t3_command""#;

fn encode_posix_script(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\'' => encoded.push_str(r"'\''"),
            '\\' | '\0'..='\x1f' | '\x7f' => {
                encoded.push_str(&format!("\\0{:03o}", u32::from(character)));
            }
            _ => encoded.push(character),
        }
    }
    encoded
}

/// Line editors run each submitted line on its own, so every line must be a complete command.
fn wrap_posix_command(command: &str, sentinel: &str) -> String {
    let normalized = command.replace("\r\n", "\n");
    // The `_` suffix keeps trailing newlines; the subshell contains exits and syntax errors.
    let evaluate = |payload: &str| {
        format!(
            r#"( __t3_command=$(printf '%b_' {payload}); eval "${{__t3_command%_}}" ); printf '\n{sentinel}%s\n' "$?""#
        )
    };
    let inline = evaluate(&format!("'{}'", encode_posix_script(&normalized)));
    if format!(" {inline}\r").len() <= POSIX_MAX_LINE_BYTES {
        return inline;
    }

    let max_chunk_bytes = POSIX_MAX_LINE_BYTES - format!(" {POSIX_APPEND}''\r").len();
    let mut lines = Vec::new();
    let mut prefix = "__t3_command=";
    let mut chunk = String::new();
    for character in normalized.chars() {
        let encoded = encode_posix_script(character.encode_utf8(&mut [0; 4]));
        if chunk.len() + encoded.len() > max_chunk_bytes {
            lines.push(format!("{prefix}'{chunk}'"));
            prefix = POSIX_APPEND;
            chunk.clear();
        }
        chunk.push_str(&encoded);
    }
    lines.push(format!("{prefix}'{chunk}'"));
    lines.push(format!(
        "{}; unset __t3_command",
        evaluate(r#""$__t3_command""#)
    ));
    // The leading space gives every line the history suppression a short command gets.
    lines.join("\r ")
}

fn escape_nushell(command: &str) -> String {
    let mut escaped = String::with_capacity(command.len());
    for character in command.chars() {
        match character {
            '"' | '\\' => escaped.extend(['\\', character]),
            '\0'..='\x1f' => escaped.push_str(&format!("\\u{{{:x}}}", u32::from(character))),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn wrap_command_for_completion(command: &str, shell: CompletionShell, sentinel: &str) -> String {
    let body = command.replace("\r\n", "\r").replace('\n', "\r");
    match shell {
        CompletionShell::Powershell => format!(
            "$global:LASTEXITCODE = $null; & {{\r{body}\r}}; if ($null -ne $LASTEXITCODE) {{ $__t3c = $LASTEXITCODE }} elseif ($?) {{ $__t3c = 0 }} else {{ $__t3c = 1 }}; Write-Host \"{sentinel}$__t3c\""
        ),
        CompletionShell::Fish => {
            format!("begin\r{body}\rend; printf '\\n{sentinel}%s\\n' $status")
        }
        CompletionShell::Nushell => {
            let escaped = escape_nushell(command);
            // Nu resolves imports before running cd; source a file rooted in the worktree.
            [
                "$env.LAST_EXIT_CODE = 0",
                "let __t3f = try { mktemp --tmpdir-path $env.ORTRES_WORKTREE_PATH --suffix .nu .t3-setup-XXXXXXXX } catch {|e| print -e $e.msg; null }",
                &format!(
                    r#"if $__t3f == null {{ $env.LAST_EXIT_CODE = 1 }} else {{ try {{ [$"rm --permanent ($__t3f | to nuon)" "{escaped}"] | str join (char newline) | save --force --raw $__t3f; ^$nu.current-exe --login --commands $"cd $env.ORTRES_WORKTREE_PATH; source ($__t3f | to nuon)" }} catch {{|e| if $e != null and $e.exit_code? == null {{ print -e $e.msg }}; if $env.LAST_EXIT_CODE == 0 {{ $env.LAST_EXIT_CODE = 1 }} }} }}"#
                ),
                "let __t3c = $env.LAST_EXIT_CODE",
                "try { if $__t3f != null and ($__t3f | path exists) { rm --permanent $__t3f } } catch {|e| print -e $e.msg }",
                &format!(r#"print $"\n{sentinel}($__t3c)""#),
            ]
            .join("; ")
        }
        CompletionShell::Posix => wrap_posix_command(command, sentinel),
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A value set at most once.
struct Deferred<T>(watch::Sender<Option<T>>);

impl<T: Copy> Deferred<T> {
    fn new() -> Self {
        Self(watch::Sender::new(None))
    }

    fn get(&self) -> Option<T> {
        *self.0.borrow()
    }

    /// `value` is only made for the first call.
    fn succeed_with(&self, value: impl FnOnce() -> T) {
        self.0.send_if_modified(|current| {
            let first = current.is_none();
            if first {
                *current = Some(value());
            }
            first
        });
    }

    async fn wait(&self) -> T {
        let mut receiver = self.0.subscribe();
        loop {
            let value = *receiver.borrow_and_update();
            if let Some(value) = value {
                return value;
            }
            // `self` holds the sender, so this never fails.
            if receiver.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// A subscription more than one owner can end.
#[derive(Clone)]
struct Listening(Arc<Mutex<Option<TerminalSubscription>>>);

impl Listening {
    fn new(subscription: TerminalSubscription) -> Self {
        Self(Arc::new(Mutex::new(Some(subscription))))
    }

    fn unsubscribe(&self) {
        let subscription = locked(&self.0).take();
        drop(subscription);
    }
}

fn is_terminal_event(event: &Value, thread_id: &str, terminal_id: &str) -> bool {
    event["threadId"] == thread_id && event["terminalId"] == terminal_id
}

#[derive(Default)]
struct CompletionLines {
    line_buffer: String,
    /// The shell echoes typed input; lines ending with these are the wrapper, not output.
    echoed_wrapper_lines: Vec<String>,
}

struct TerminalCompletion {
    sentinel: String,
    on_output_line: Option<OnOutputLine>,
    now: Clock,
    sleep: Sleep,
    started_at_ms: i64,
    done: Deferred<ProjectSetupScriptCompletion>,
    /// The prompt redraw; closing earlier mistakes it for activity and preserves an idle shell.
    prompt_returned: Deferred<()>,
    /// Held while a line is handled, so a flushed line cannot pass one that is being read.
    lines: Mutex<CompletionLines>,
}

impl TerminalCompletion {
    fn settle(&self, exit_code: Option<i64>) {
        self.done.succeed_with(|| ProjectSetupScriptCompletion {
            exit_code,
            duration_ms: (self.now)() - self.started_at_ms,
        });
    }

    fn handle_line(&self, raw_line: &str, echoed_wrapper_lines: &[String]) {
        if let Some(exit_code) = completion_sentinel_exit_code(raw_line, &self.sentinel) {
            self.settle(exit_code);
            return;
        }
        let Some(on_output_line) = &self.on_output_line else {
            return;
        };
        let stripped = strip_terminal_control(raw_line);
        let cleaned = js_trim_end(&stripped);
        if cleaned.is_empty()
            || cleaned.contains(&self.sentinel)
            || (echoed_wrapper_lines.iter()).any(|echoed| cleaned.ends_with(echoed.as_str()))
        {
            return;
        }
        on_output_line(utf16_head(cleaned, OUTPUT_LINE_MAX_LENGTH));
    }

    fn on_event(&self, event: &Value) {
        match event["type"].as_str() {
            Some("output") => {
                let mut lines = locked(&self.lines);
                let mut text = std::mem::take(&mut lines.line_buffer);
                text.push_str(event["data"].as_str().unwrap_or_default());
                let mut rest = text.as_str();
                // Bare CR redraws progress in place; split redraws instead of growing one line.
                while let Some(end) = rest.find(['\r', '\n']) {
                    self.handle_line(&rest[..end], &lines.echoed_wrapper_lines);
                    let crlf = rest[end..].starts_with("\r\n");
                    rest = &rest[end + 1 + usize::from(crlf)..];
                }
                // Bound newline-free output; the sentinel has its own line, so retaining the tail
                // is safe.
                rest = utf16_tail(rest, PARTIAL_LINE_MAX_LENGTH);
                if !rest.is_empty() && self.done.get().is_some() {
                    self.prompt_returned.succeed_with(|| ());
                }
                lines.line_buffer = rest.to_owned();
            }
            Some("exited" | "closed") => self.abandon(),
            _ => {}
        }
    }

    /// A startup prompt waits for input on a line that has no newline yet.
    fn flush_partial_line(&self) {
        let mut lines = locked(&self.lines);
        let partial = std::mem::take(&mut lines.line_buffer);
        self.handle_line(&partial, &lines.echoed_wrapper_lines);
    }

    fn abandon(&self) {
        self.settle(None);
        self.prompt_returned.succeed_with(|| ());
    }
}

struct ObservedCompletion {
    run: Arc<TerminalCompletion>,
    subscription: TerminalSubscription,
}

impl ObservedCompletion {
    async fn completion(self) -> ProjectSetupScriptCompletion {
        let completion = self.run.done.wait().await;
        // A shell with an empty prompt never prints one; do not wait forever.
        tokio::select! {
            biased;
            () = self.run.prompt_returned.wait() => {}
            () = (self.run.sleep)(Duration::from_secs(1)) => {}
        }
        drop(self.subscription);
        completion
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellStart {
    Ready,
    Exited,
    Quiet,
}

#[derive(Default)]
struct ShellActivity {
    reading: bool,
    carry: String,
    busy: bool,
    activity: u64,
}

struct ShellStartup {
    outcome: Deferred<ShellStart>,
    shell: Mutex<ShellActivity>,
}

impl ShellStartup {
    fn on_event(&self, event: &Value) {
        let event_type = event["type"].as_str().unwrap_or_default();
        let mut shell = locked(&self.shell);
        shell.activity += 1;
        match event_type {
            // A new shell process starts idle; the manager resets its subprocess state without an
            // event.
            "started" | "restarted" => {
                shell.busy = false;
                shell.reading = false;
                shell.carry.clear();
            }
            "activity" => shell.busy = event["hasRunningSubprocess"] == true,
            "output" => {
                let mut text = std::mem::take(&mut shell.carry);
                text.push_str(event["data"].as_str().unwrap_or_default());
                shell.reading = line_editor_reading(&text, shell.reading);
                shell.carry = utf16_tail(&text, BRACKETED_PASTE_ON.len() - 1).to_owned();
            }
            "exited" | "closed" => {
                self.outcome.succeed_with(|| ShellStart::Exited);
                return;
            }
            _ => {}
        }
        if shell.reading {
            self.outcome.succeed_with(|| ShellStart::Ready);
        }
    }
}

/// Stops listening when dropped.
struct ShellReadiness {
    startup: Arc<ShellStartup>,
    listening: Listening,
    sleep: Sleep,
    /// The completion whose partial line a startup prompt is printed from.
    observed: Option<Arc<TerminalCompletion>>,
}

impl ShellReadiness {
    /// A startup prompt runs as a child process, so a busy shell keeps waiting for the user.
    async fn quiet(&self) -> ShellStart {
        loop {
            let seen = locked(&self.startup.shell).activity;
            (self.sleep)(SHELL_QUIET_FALLBACK).await;
            let (activity, busy) = {
                let shell = locked(&self.startup.shell);
                (shell.activity, shell.busy)
            };
            if activity != seen {
                continue;
            }
            if !busy {
                return ShellStart::Quiet;
            }
            if let Some(observed) = &self.observed {
                observed.flush_partial_line();
            }
        }
    }

    /// Restored history can hold a previous shell's line editor state, so only live output counts.
    async fn wait(&self) -> ShellStart {
        tokio::select! {
            biased;
            outcome = self.startup.outcome.wait() => outcome,
            quiet = self.quiet() => quiet,
        }
    }
}

impl Drop for ShellReadiness {
    fn drop(&mut self) {
        self.listening.unsubscribe();
    }
}

impl ProjectSetupScriptRunner {
    fn observe_terminal_completion(
        &self,
        thread_id: &str,
        terminal_id: &str,
        sentinel: String,
        on_output_line: Option<OnOutputLine>,
    ) -> ObservedCompletion {
        let run = Arc::new(TerminalCompletion {
            sentinel,
            on_output_line,
            started_at_ms: (self.deps.now)(),
            now: Arc::clone(&self.deps.now),
            sleep: Arc::clone(&self.deps.sleep),
            done: Deferred::new(),
            prompt_returned: Deferred::new(),
            lines: Mutex::default(),
        });
        let listener = {
            let (run, thread_id, terminal_id) = (
                Arc::clone(&run),
                thread_id.to_owned(),
                terminal_id.to_owned(),
            );
            Arc::new(move |event: &Value| {
                if is_terminal_event(event, &thread_id, &terminal_id) {
                    run.on_event(event);
                }
            })
        };
        ObservedCompletion {
            run,
            subscription: self.deps.terminal_manager.subscribe(listener),
        }
    }

    /// Input typed during shell startup can be read by an rc-file prompt (fnm, nvm) instead of the
    /// shell, which loses the command. Subscribe before the terminal opens so no activity is
    /// missed.
    fn watch_shell_readiness(
        &self,
        thread_id: &str,
        terminal_id: &str,
        observed: Option<Arc<TerminalCompletion>>,
    ) -> ShellReadiness {
        let startup = Arc::new(ShellStartup {
            outcome: Deferred::new(),
            shell: Mutex::default(),
        });
        let listener = {
            let (startup, thread_id, terminal_id) = (
                Arc::clone(&startup),
                thread_id.to_owned(),
                terminal_id.to_owned(),
            );
            Arc::new(move |event: &Value| {
                if is_terminal_event(event, &thread_id, &terminal_id) {
                    startup.on_event(event);
                }
            })
        };
        ShellReadiness {
            startup,
            listening: Listening::new(self.deps.terminal_manager.subscribe(listener)),
            sleep: Arc::clone(&self.deps.sleep),
            observed,
        }
    }
}
