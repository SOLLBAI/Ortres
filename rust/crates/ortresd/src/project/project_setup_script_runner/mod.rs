#![allow(dead_code, clippy::result_large_err)]

//! Port of `apps/server/src/project/ProjectSetupScriptRunner.ts` lines 1–463.
//!
//! Part 1 holds the shared types, the completion shell wrappers and the terminal observers used
//! by `runForThread`. The rest of `runForThread` and `layer` belong to part 2.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use ortres_orchestration::project_commands::ProjectScript;
use ortres_shared::assistant_citations::splits_surrogate_pair;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::project::project_service::Project;

pub const COMPLETION_SENTINEL_PREFIX: &str = "__T3_SETUP_DONE__";
pub const OUTPUT_LINE_MAX_LENGTH: usize = 400;
pub const PARTIAL_LINE_MAX_LENGTH: usize = 4_096;
pub const BRACKETED_PASTE_ON: &str = "\x1b[?2004h";
pub const BRACKETED_PASTE_OFF: &str = "\x1b[?2004l";
pub const SHELL_QUIET_FALLBACK: &str = "3 seconds";
pub const POSIX_MAX_LINE_BYTES: usize = 1_023;
const POSIX_APPEND: &str = "__t3_command=\"$__t3_command\"";
const SHELL_QUIET_FALLBACK_DURATION: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptRunnerResultNoScript {
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptRunnerResultSkippedForLink {
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptCompletion {
    pub exit_code: Option<i64>,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptOutputLine {
    pub line: String,
}

/// `ProjectSetupScriptRunnerResultStarted`. `completion` is the observed run's completion future.
pub struct ProjectSetupScriptRunnerResultStarted {
    pub status: String,
    pub script_id: String,
    pub script_name: String,
    pub script_command: String,
    pub terminal_id: String,
    pub cwd: String,
    pub r#async: bool,
    pub completion: Option<Shared<BoxFuture<'static, ProjectSetupScriptCompletion>>>,
}

/// `ProjectSetupScriptRunnerResult`.
pub enum ProjectSetupScriptRunnerResult {
    NoScript(ProjectSetupScriptRunnerResultNoScript),
    SkippedForLink(ProjectSetupScriptRunnerResultSkippedForLink),
    Started(Box<ProjectSetupScriptRunnerResultStarted>),
}

/// The inline `project` field of `ProjectSetupScriptRunnerInput`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptRunnerProject {
    pub id: String,
    pub workspace_root: String,
    pub scripts: Vec<ProjectScript>,
}

/// The inline `observeCompletion` field of `ProjectSetupScriptRunnerInput`.
pub struct ProjectSetupScriptRunnerObserveCompletion {
    pub on_output_line: Option<Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>>,
}

/// `ProjectSetupScriptRunnerInput`.
pub struct ProjectSetupScriptRunnerInput {
    pub thread_id: String,
    pub project_id: Option<String>,
    pub project_cwd: Option<String>,
    pub worktree_path: String,
    pub trigger: Option<String>,
    pub project: Option<ProjectSetupScriptRunnerProject>,
    pub observe_completion: Option<ProjectSetupScriptRunnerObserveCompletion>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptOperationError {
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_cwd: Option<String>,
    pub worktree_path: String,
    pub operation: String,
    pub cause: Value,
}

impl ProjectSetupScriptOperationError {
    pub fn message(&self) -> String {
        format!(
            "Project setup script operation '{}' failed for thread '{}' in '{}'.",
            self.operation, self.thread_id, self.worktree_path
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSetupScriptProjectNotFoundError {
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_cwd: Option<String>,
    pub worktree_path: String,
}

impl ProjectSetupScriptProjectNotFoundError {
    pub fn message(&self) -> String {
        format!(
            "Project was not found for setup script execution for thread '{}' in '{}'.",
            self.thread_id, self.worktree_path
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectSetupScriptUnsupportedShellError {
    pub shell: String,
}

impl ProjectSetupScriptUnsupportedShellError {
    pub fn message(&self) -> String {
        "Project script completion is not supported in cmd.exe. Install PowerShell and retry."
            .to_owned()
    }
}

/// `ProjectSetupScriptRunnerError`.
#[derive(Debug, Clone, PartialEq)]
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
            Self::Operation(error) => error.message(),
            Self::ProjectNotFound(error) => error.message(),
            Self::UnsupportedShell(error) => error.message(),
        }
    }
}

impl std::fmt::Display for ProjectSetupScriptRunnerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectSetupScriptRunnerError {}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `completionSentinel`.
pub fn completion_sentinel(token: &str) -> String {
    format!("{COMPLETION_SENTINEL_PREFIX}_{token}:")
}

/// `completionSentinelPattern`.
pub fn completion_sentinel_pattern(token: &str) -> String {
    format!("{COMPLETION_SENTINEL_PREFIX}_{token}:(-?\\d+)")
}

fn match_completion_sentinel(raw_line: &str, sentinel: &str) -> Option<Option<i64>> {
    let start = raw_line.find(sentinel)?;
    let rest = &raw_line[start + sentinel.len()..];
    let mut chars = rest.chars().peekable();
    let mut number = String::new();
    if chars.peek() == Some(&'-') {
        number.push('-');
        chars.next();
    }
    while let Some(character) = chars.peek().copied() {
        if !character.is_ascii_digit() {
            break;
        }
        number.push(character);
        chars.next();
    }
    if number.is_empty() || number == "-" {
        return None;
    }
    let parsed = number.parse::<f64>().ok().filter(|value| value.is_finite());
    Some(parsed.map(|value| value as i64))
}

/// `stripTerminalControl`: removes ECMA-48 CSI, OSC and other escape sequences, then control
/// characters other than tab, line feed and carriage return.
pub fn strip_terminal_control(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut kept: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b {
            let mut skip = None;
            if bytes.get(index + 1) == Some(&b'[') {
                let mut cursor = index + 2;
                while bytes
                    .get(cursor)
                    .is_some_and(|byte| (0x30..=0x3f).contains(byte))
                {
                    cursor += 1;
                }
                while bytes
                    .get(cursor)
                    .is_some_and(|byte| (0x20..=0x2f).contains(byte))
                {
                    cursor += 1;
                }
                if bytes
                    .get(cursor)
                    .is_some_and(|byte| (0x40..=0x7e).contains(byte))
                {
                    skip = Some(cursor + 1);
                }
            }
            if skip.is_none() && bytes.get(index + 1) == Some(&b']') {
                let mut cursor = index + 2;
                while let Some(byte) = bytes.get(cursor) {
                    if *byte == 0x07 {
                        skip = Some(cursor + 1);
                        break;
                    }
                    if *byte == 0x1b {
                        if bytes.get(cursor + 1) == Some(&b'\\') {
                            skip = Some(cursor + 2);
                        }
                        break;
                    }
                    cursor += 1;
                }
            }
            if skip.is_none() {
                let mut cursor = index + 1;
                while bytes
                    .get(cursor)
                    .is_some_and(|byte| (0x20..=0x2f).contains(byte))
                {
                    cursor += 1;
                }
                if bytes
                    .get(cursor)
                    .is_some_and(|byte| (0x30..=0x7e).contains(byte))
                {
                    skip = Some(cursor + 1);
                }
            }
            if let Some(skip) = skip {
                index = skip;
                continue;
            }
        }
        let byte = bytes[index];
        let remove = matches!(byte, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f);
        if !remove {
            kept.push(byte);
        }
        index += 1;
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// `lineEditorReading`.
pub fn line_editor_reading(text: &str, previous: bool) -> bool {
    let on = text.rfind(BRACKETED_PASTE_ON);
    let off = text.rfind(BRACKETED_PASTE_OFF);
    if on == off {
        return previous;
    }
    on > off
}

/// `CompletionShell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionShell {
    Posix,
    Fish,
    Nushell,
    Powershell,
}

/// `resolveCompletionShell`.
pub fn resolve_completion_shell(shell: &str) -> Option<CompletionShell> {
    let name = shell
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(shell)
        .to_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    if name == "cmd" {
        return None;
    }
    if name == "fish" {
        return Some(CompletionShell::Fish);
    }
    if name == "nu" {
        return Some(CompletionShell::Nushell);
    }
    if name == "pwsh" || name == "powershell" {
        return Some(CompletionShell::Powershell);
    }
    Some(CompletionShell::Posix)
}

/// `encodePosixScript`.
pub fn encode_posix_script(text: &str) -> String {
    let mut encoded = String::new();
    for character in text.chars() {
        let code = character as u32;
        if character == '\'' {
            encoded.push_str("'\\''");
        } else if character == '\\' || code <= 0x1f || code == 0x7f {
            encoded.push_str(&format!("\\0{code:03o}"));
        } else {
            encoded.push(character);
        }
    }
    encoded
}

fn evaluate_posix(payload: &str, sentinel: &str) -> String {
    format!(
        "( __t3_command=$(printf '%b_' {payload}); eval \"${{__t3_command%_}}\" ); printf '\\n{sentinel}%s\\n' \"$?\""
    )
}

/// `wrapPosixCommand`.
pub fn wrap_posix_command(command: &str, sentinel: &str) -> String {
    let normalized = command.replace("\r\n", "\n");
    let inline = evaluate_posix(&format!("'{}'", encode_posix_script(&normalized)), sentinel);
    if format!(" {inline}\r").len() <= POSIX_MAX_LINE_BYTES {
        return inline;
    }
    let max_chunk_bytes = POSIX_MAX_LINE_BYTES - format!(" {POSIX_APPEND}''\r").len();
    let mut lines: Vec<String> = Vec::new();
    let mut prefix = "__t3_command=";
    let mut chunk = String::new();
    let mut chunk_bytes = 0;
    for character in normalized.chars() {
        let encoded = encode_posix_script(&character.to_string());
        let bytes = encoded.len();
        if chunk_bytes + bytes > max_chunk_bytes {
            lines.push(format!("{prefix}'{chunk}'"));
            prefix = POSIX_APPEND;
            chunk.clear();
            chunk_bytes = 0;
        }
        chunk.push_str(&encoded);
        chunk_bytes += bytes;
    }
    lines.push(format!("{prefix}'{chunk}'"));
    lines.push(format!(
        "{}; unset __t3_command",
        evaluate_posix("\"$__t3_command\"", sentinel)
    ));
    lines.join("\r ")
}

fn escape_nushell(command: &str) -> String {
    let mut escaped = String::new();
    for character in command.chars() {
        if character == '"' || character == '\\' {
            escaped.push('\\');
            escaped.push(character);
        } else if (character as u32) <= 0x1f {
            escaped.push_str(&format!("\\u{{{:x}}}", character as u32));
        } else {
            escaped.push(character);
        }
    }
    escaped
}

/// `wrapCommandForCompletion`.
pub fn wrap_command_for_completion(
    command: &str,
    shell: CompletionShell,
    sentinel: &str,
) -> String {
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
            [
                "$env.LAST_EXIT_CODE = 0".to_owned(),
                "let __t3f = try { mktemp --tmpdir-path $env.ORTRES_WORKTREE_PATH --suffix .nu .t3-setup-XXXXXXXX } catch {|e| print -e $e.msg; null }".to_owned(),
                format!("if $__t3f == null {{ $env.LAST_EXIT_CODE = 1 }} else {{ try {{ [$\"rm --permanent ($__t3f | to nuon)\" \"{escaped}\"] | str join (char newline) | save --force --raw $__t3f; ^$nu.current-exe --login --commands $\"cd $env.ORTRES_WORKTREE_PATH; source ($__t3f | to nuon)\" }} catch {{|e| if $e != null and $e.exit_code? == null {{ print -e $e.msg }}; if $env.LAST_EXIT_CODE == 0 {{ $env.LAST_EXIT_CODE = 1 }} }} }}"),
                "let __t3c = $env.LAST_EXIT_CODE".to_owned(),
                "try { if $__t3f != null and ($__t3f | path exists) { rm --permanent $__t3f } } catch {|e| print -e $e.msg }".to_owned(),
                format!("print $\"\\n{sentinel}($__t3c)\""),
            ]
            .join("; ")
        }
        CompletionShell::Posix => wrap_posix_command(command, sentinel),
    }
}

/// The `EventListener` a `TerminalManager.subscribe` registration receives.
pub type TerminalEventListener = Arc<dyn Fn(&Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// `TerminalManager.TerminalManager`.
pub trait TerminalManager: Send + Sync {
    fn subscribe(&self, listener: TerminalEventListener) -> Box<dyn Fn() + Send + Sync>;
    fn open(&self, input: Value) -> BoxFuture<'static, Result<Value, Value>>;
    fn get_shell<'a>(
        &'a self,
        thread_id: &'a str,
        terminal_id: &'a str,
    ) -> BoxFuture<'a, Result<String, Value>>;
    fn write(&self, input: Value) -> BoxFuture<'static, Result<(), Value>>;
    fn close(
        &self,
        thread_id: String,
        terminal_id: String,
    ) -> BoxFuture<'static, Result<(), Value>>;
    fn close_idle(&self, thread_id: String, terminal_id: String) -> BoxFuture<'static, ()>;
}

/// `ProjectService.ProjectService`.
pub trait ProjectService: Send + Sync {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, Value>>;
    fn get_by_workspace_root<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, Value>>;
}

/// `ProjectionStore.ProjectionStoreV2.getThreadShell`.
pub trait ProjectionStore: Send + Sync {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, Value>>;
}

/// `ServerSettings.ServerSettingsService.getSettings`.
pub trait ServerSettings: Send + Sync {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>>;
}

/// `SecureRandom.SecureRandom.uuidV4`.
pub trait SecureRandom: Send + Sync {
    fn uuid_v4(&self) -> String;
}

/// `linkOriginIsFenced`: a thread from a link paired below full access does not run setup
/// scripts.
pub fn link_origin_is_fenced(origin: &Value) -> bool {
    origin.get("access").and_then(Value::as_str) != Some("full-access")
}

pub(crate) type EchoedWrapperLines = Arc<Mutex<Vec<String>>>;
type OutputLineCallback = Arc<dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync>;
type CompletionFuture = Shared<BoxFuture<'static, ProjectSetupScriptCompletion>>;

struct ObserveInput {
    thread_id: String,
    terminal_id: String,
    sentinel: String,
    sentinel_pattern: String,
    echoed_wrapper_lines: EchoedWrapperLines,
    on_output_line: Option<OutputLineCallback>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellReadinessOutcome {
    Ready,
    Exited,
    Quiet,
}

struct CompletionShared {
    started_at_ms: i64,
    line_buffer: String,
    settled: bool,
    sentinel: String,
    sentinel_pattern: String,
    echoed_wrapper_lines: EchoedWrapperLines,
    on_output_line: Option<OutputLineCallback>,
    done_tx: watch::Sender<Option<ProjectSetupScriptCompletion>>,
    prompt_tx: watch::Sender<bool>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut units = 0;
    let mut truncated = String::new();
    for character in text.chars() {
        let size = character.len_utf16();
        if units + size > max_units {
            break;
        }
        units += size;
        truncated.push(character);
    }
    truncated
}

fn slice_utf16_from(text: &str, start_unit: usize) -> String {
    let mut units = 0;
    let mut sliced = String::new();
    for character in text.chars() {
        let size = character.len_utf16();
        if units >= start_unit {
            sliced.push(character);
        } else if units + size > start_unit {
            // The cut splits a surrogate pair; keep the whole character rather than half of it.
            sliced.push(character);
        }
        units += size;
    }
    sliced
}

fn take_last_utf16(text: &str, max_units: usize) -> String {
    let total = utf16_len(text);
    if total <= max_units {
        return text.to_owned();
    }
    slice_utf16_from(text, total - max_units)
}

fn split_lines(text: &str) -> Vec<String> {
    let characters: Vec<char> = text.chars().collect();
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        if character == '\r' {
            if characters.get(index + 1) == Some(&'\n') {
                index += 2;
            } else {
                index += 1;
            }
            lines.push(std::mem::take(&mut current));
        } else if character == '\n' {
            index += 1;
            lines.push(std::mem::take(&mut current));
        } else {
            current.push(character);
            index += 1;
        }
    }
    lines.push(current);
    lines
}

fn settle(shared: &Arc<Mutex<CompletionShared>>, exit_code: Option<i64>) {
    let mut state = lock(shared);
    if state.settled {
        return;
    }
    state.settled = true;
    let duration_ms = now_ms() - state.started_at_ms;
    state
        .done_tx
        .send_replace(Some(ProjectSetupScriptCompletion {
            exit_code,
            duration_ms,
        }));
}

fn handle_line(shared: &Arc<Mutex<CompletionShared>>, raw_line: String) -> BoxFuture<'static, ()> {
    {
        let state = lock(shared);
        let sentinel = state.sentinel.clone();
        if let Some(parsed) = match_completion_sentinel(&raw_line, &sentinel) {
            drop(state);
            settle(shared, parsed);
            return Box::pin(async {});
        }
        let cleaned = strip_terminal_control(&raw_line).trim_end().to_owned();
        let echoed = lock(&state.echoed_wrapper_lines)
            .iter()
            .any(|line| cleaned.ends_with(line));
        if cleaned.is_empty()
            || cleaned.contains(&state.sentinel)
            || echoed
            || state.on_output_line.is_none()
        {
            return Box::pin(async {});
        }
        let limit = if splits_surrogate_pair(&cleaned, OUTPUT_LINE_MAX_LENGTH) {
            OUTPUT_LINE_MAX_LENGTH - 1
        } else {
            OUTPUT_LINE_MAX_LENGTH
        };
        let line = truncate_utf16(&cleaned, limit);
        let callback = state.on_output_line.clone();
        Box::pin(async move {
            if let Some(callback) = callback {
                callback(line).await;
            }
        })
    }
}

struct ObservedTerminalCompletion {
    completion: CompletionFuture,
    unsubscribe: Arc<dyn Fn() + Send + Sync>,
    shared: Arc<Mutex<CompletionShared>>,
}

impl ObservedTerminalCompletion {
    fn unsubscribe(&self) {
        (self.unsubscribe)();
    }

    async fn flush_partial_line(&self) {
        let partial = {
            let mut state = lock(&self.shared);
            std::mem::take(&mut state.line_buffer)
        };
        handle_line(&self.shared, partial).await;
    }

    async fn abandon(&self) {
        settle(&self.shared, None);
        lock(&self.shared).prompt_tx.send_replace(true);
    }
}

struct WatchShared {
    reading: bool,
    carry: String,
    busy: bool,
    activity: u64,
    outcome_tx: watch::Sender<Option<ShellReadinessOutcome>>,
}

struct WatchShellReadiness {
    wait: Shared<BoxFuture<'static, ShellReadinessOutcome>>,
    unsubscribe: Arc<dyn Fn() + Send + Sync>,
}

impl WatchShellReadiness {
    fn unsubscribe(&self) {
        (self.unsubscribe)();
    }
}

/// `ProjectSetupScriptRunner` (`Context.Service` port).
pub struct ProjectSetupScriptRunner {
    projects: Arc<dyn ProjectService>,
    threads: Arc<dyn ProjectionStore>,
    terminal_manager: Arc<dyn TerminalManager>,
    server_settings: Arc<dyn ServerSettings>,
    random: Arc<dyn SecureRandom>,
}

/// `make`.
pub fn make(
    projects: Arc<dyn ProjectService>,
    threads: Arc<dyn ProjectionStore>,
    terminal_manager: Arc<dyn TerminalManager>,
    server_settings: Arc<dyn ServerSettings>,
    random: Arc<dyn SecureRandom>,
) -> ProjectSetupScriptRunner {
    ProjectSetupScriptRunner {
        projects,
        threads,
        terminal_manager,
        server_settings,
        random,
    }
}

impl ProjectSetupScriptRunner {
    fn observe_terminal_completion(&self, input: ObserveInput) -> ObservedTerminalCompletion {
        let started_at_ms = now_ms();
        let (done_tx, done_rx) = watch::channel(None);
        let (prompt_tx, prompt_rx) = watch::channel(false);
        let shared = Arc::new(Mutex::new(CompletionShared {
            started_at_ms,
            line_buffer: String::new(),
            settled: false,
            sentinel: input.sentinel.clone(),
            sentinel_pattern: input.sentinel_pattern.clone(),
            echoed_wrapper_lines: Arc::clone(&input.echoed_wrapper_lines),
            on_output_line: input.on_output_line.clone(),
            done_tx,
            prompt_tx,
        }));
        let thread_id = input.thread_id.clone();
        let terminal_id = input.terminal_id.clone();
        let listener_shared = Arc::clone(&shared);
        let listener: TerminalEventListener = Arc::new(move |event: &Value| {
            let event = event.clone();
            let shared = Arc::clone(&listener_shared);
            let thread_id = thread_id.clone();
            let terminal_id = terminal_id.clone();
            Box::pin(async move {
                if event.get("threadId").and_then(Value::as_str) != Some(thread_id.as_str())
                    || event.get("terminalId").and_then(Value::as_str) != Some(terminal_id.as_str())
                {
                    return;
                }
                match event.get("type").and_then(Value::as_str) {
                    Some("output") => {
                        let data = event
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let lines = {
                            let mut state = lock(&shared);
                            state.line_buffer.push_str(&data);
                            let mut parts = split_lines(&state.line_buffer);
                            state.line_buffer = parts.pop().unwrap_or_default();
                            if state.line_buffer.len() > PARTIAL_LINE_MAX_LENGTH {
                                let start = utf16_len(&state.line_buffer) - PARTIAL_LINE_MAX_LENGTH;
                                let start = if splits_surrogate_pair(&state.line_buffer, start) {
                                    start + 1
                                } else {
                                    start
                                };
                                state.line_buffer = slice_utf16_from(&state.line_buffer, start);
                            }
                            parts
                        };
                        for line in lines {
                            handle_line(&shared, line).await;
                        }
                        let should_prompt = {
                            let state = lock(&shared);
                            state.settled && !state.line_buffer.is_empty()
                        };
                        if should_prompt {
                            lock(&shared).prompt_tx.send_replace(true);
                        }
                    }
                    Some("exited") | Some("closed") => {
                        settle(&shared, None);
                        lock(&shared).prompt_tx.send_replace(true);
                    }
                    _ => {}
                }
            })
        });
        let subscription = self.terminal_manager.subscribe(listener);
        let unsubscribe: Arc<dyn Fn() + Send + Sync> = Arc::new(subscription);
        let future_unsubscribe = Arc::clone(&unsubscribe);
        let completion = async move {
            let mut done_rx = done_rx;
            let result = loop {
                if let Some(completion) = done_rx.borrow().clone() {
                    break completion;
                }
                if done_rx.changed().await.is_err() {
                    break ProjectSetupScriptCompletion {
                        exit_code: None,
                        duration_ms: 0,
                    };
                }
            };
            let mut prompt_rx = prompt_rx;
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                loop {
                    if *prompt_rx.borrow() {
                        return;
                    }
                    if prompt_rx.changed().await.is_err() {
                        return;
                    }
                }
            })
            .await;
            future_unsubscribe();
            result
        }
        .boxed()
        .shared();
        ObservedTerminalCompletion {
            completion,
            unsubscribe,
            shared,
        }
    }

    fn watch_shell_readiness(
        &self,
        thread_id: String,
        terminal_id: String,
        on_startup_prompt: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    ) -> WatchShellReadiness {
        let (outcome_tx, outcome_rx) = watch::channel(None);
        let shared = Arc::new(Mutex::new(WatchShared {
            reading: false,
            carry: String::new(),
            busy: false,
            activity: 0,
            outcome_tx,
        }));
        let listener_shared = Arc::clone(&shared);
        let listener: TerminalEventListener = Arc::new(move |event: &Value| {
            let event = event.clone();
            let shared = Arc::clone(&listener_shared);
            let thread_id = thread_id.clone();
            let terminal_id = terminal_id.clone();
            Box::pin(async move {
                if event.get("threadId").and_then(Value::as_str) != Some(thread_id.as_str())
                    || event.get("terminalId").and_then(Value::as_str) != Some(terminal_id.as_str())
                {
                    return;
                }
                let mut state = lock(&shared);
                state.activity += 1;
                match event.get("type").and_then(Value::as_str) {
                    Some("started") | Some("restarted") => {
                        state.busy = false;
                        state.reading = false;
                        state.carry.clear();
                    }
                    Some("activity") => {
                        state.busy = event.get("hasRunningSubprocess").and_then(Value::as_bool)
                            == Some(true);
                    }
                    Some("output") => {
                        let data = event.get("data").and_then(Value::as_str).unwrap_or("");
                        let text = format!("{}{data}", state.carry);
                        state.carry = take_last_utf16(&text, BRACKETED_PASTE_ON.len() - 1);
                        state.reading = line_editor_reading(&text, state.reading);
                    }
                    Some("exited") | Some("closed") => {
                        state
                            .outcome_tx
                            .send_replace(Some(ShellReadinessOutcome::Exited));
                        return;
                    }
                    _ => {}
                }
                if state.reading {
                    state
                        .outcome_tx
                        .send_replace(Some(ShellReadinessOutcome::Ready));
                }
            })
        });
        let subscription = self.terminal_manager.subscribe(listener);
        let unsubscribe: Arc<dyn Fn() + Send + Sync> = Arc::new(subscription);
        let quiet_shared = Arc::clone(&shared);
        let quiet = async move {
            loop {
                let seen = lock(&quiet_shared).activity;
                tokio::time::sleep(SHELL_QUIET_FALLBACK_DURATION).await;
                if lock(&quiet_shared).activity != seen {
                    continue;
                }
                if !lock(&quiet_shared).busy {
                    return ShellReadinessOutcome::Quiet;
                }
                on_startup_prompt().await;
            }
        };
        let wait = async move {
            let mut outcome_rx = outcome_rx;
            let wait_for_outcome = async {
                loop {
                    if let Some(outcome) = *outcome_rx.borrow() {
                        return outcome;
                    }
                    if outcome_rx.changed().await.is_err() {
                        return ShellReadinessOutcome::Exited;
                    }
                }
            };
            tokio::select! {
                biased;
                outcome = wait_for_outcome => outcome,
                quiet = quiet => quiet,
            }
        }
        .boxed()
        .shared();
        WatchShellReadiness { wait, unsubscribe }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    struct MockTerminalManager {
        listeners: Arc<Mutex<Vec<Option<TerminalEventListener>>>>,
        writes: Mutex<Vec<Value>>,
    }

    impl MockTerminalManager {
        fn new() -> Self {
            Self {
                listeners: Arc::new(Mutex::new(Vec::new())),
                writes: Mutex::new(Vec::new()),
            }
        }

        fn listener_count(&self) -> usize {
            lock(&self.listeners).iter().flatten().count()
        }

        async fn emit(&self, event: Value) {
            let listeners: Vec<TerminalEventListener> =
                lock(&self.listeners).iter().flatten().cloned().collect();
            for listener in listeners {
                listener(&event).await;
            }
        }
    }

    impl TerminalManager for MockTerminalManager {
        fn subscribe(&self, listener: TerminalEventListener) -> Box<dyn Fn() + Send + Sync> {
            let index = {
                let mut listeners = lock(&self.listeners);
                listeners.push(Some(listener));
                listeners.len() - 1
            };
            let listeners = Arc::clone(&self.listeners);
            Box::new(move || {
                if let Some(slot) = lock(&listeners).get_mut(index) {
                    *slot = None;
                }
            })
        }

        fn open(&self, _input: Value) -> BoxFuture<'static, Result<Value, Value>> {
            Box::pin(async { Ok(json!({})) })
        }

        fn get_shell<'a>(
            &'a self,
            _thread_id: &'a str,
            _terminal_id: &'a str,
        ) -> BoxFuture<'a, Result<String, Value>> {
            Box::pin(async { Ok("/bin/zsh".to_owned()) })
        }

        fn write(&self, input: Value) -> BoxFuture<'static, Result<(), Value>> {
            lock(&self.writes).push(input);
            Box::pin(async { Ok(()) })
        }

        fn close(
            &self,
            _thread_id: String,
            _terminal_id: String,
        ) -> BoxFuture<'static, Result<(), Value>> {
            Box::pin(async { Ok(()) })
        }

        fn close_idle(&self, _thread_id: String, _terminal_id: String) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
    }

    struct EmptyProjects;
    impl ProjectService for EmptyProjects {
        fn get_by_id<'a>(
            &'a self,
            _project_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<Project>, Value>> {
            Box::pin(async { Ok(None) })
        }
        fn get_by_workspace_root<'a>(
            &'a self,
            _workspace_root: &'a str,
        ) -> BoxFuture<'a, Result<Option<Project>, Value>> {
            Box::pin(async { Ok(None) })
        }
    }

    struct EmptyThreads;
    impl ProjectionStore for EmptyThreads {
        fn get_thread_shell<'a>(
            &'a self,
            _thread_id: &'a str,
        ) -> BoxFuture<'a, Result<Option<Value>, Value>> {
            Box::pin(async { Ok(None) })
        }
    }

    struct EmptySettings;
    impl ServerSettings for EmptySettings {
        fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
            Box::pin(async { Ok(json!({})) })
        }
    }

    struct FixedRandom;
    impl SecureRandom for FixedRandom {
        fn uuid_v4(&self) -> String {
            "00000000-0000-4000-8000-000000000000".to_owned()
        }
    }

    fn runner(terminal_manager: Arc<dyn TerminalManager>) -> ProjectSetupScriptRunner {
        make(
            Arc::new(EmptyProjects),
            Arc::new(EmptyThreads),
            terminal_manager,
            Arc::new(EmptySettings),
            Arc::new(FixedRandom),
        )
    }

    fn event(kind: &str, data: Value) -> Value {
        let mut event = json!({
            "threadId": "thread-1",
            "terminalId": "setup-setup",
            "type": kind,
        });
        if let (Some(target), Some(source)) = (event.as_object_mut(), data.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
        event
    }

    async fn await_within<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .expect("test timed out")
    }

    #[test]
    fn constants_and_completion_helpers_match_the_typescript_file() {
        assert_eq!(COMPLETION_SENTINEL_PREFIX, "__T3_SETUP_DONE__");
        assert_eq!(OUTPUT_LINE_MAX_LENGTH, 400);
        assert_eq!(PARTIAL_LINE_MAX_LENGTH, 4_096);
        assert_eq!(completion_sentinel("abc"), "__T3_SETUP_DONE___abc:");
        assert_eq!(
            completion_sentinel_pattern("abc"),
            "__T3_SETUP_DONE___abc:(-?\\d+)"
        );
        assert_eq!(
            match_completion_sentinel("__T3_SETUP_DONE___abc:7", "__T3_SETUP_DONE___abc:"),
            Some(Some(7))
        );
        assert_eq!(
            match_completion_sentinel(
                "prefix __T3_SETUP_DONE___abc:-1 tail",
                "__T3_SETUP_DONE___abc:"
            ),
            Some(Some(-1))
        );
        assert_eq!(
            match_completion_sentinel("nothing", "__T3_SETUP_DONE___abc:"),
            None
        );
    }

    #[test]
    fn strips_whole_escape_sequences_and_control_characters() {
        assert_eq!(
            strip_terminal_control(
                "\x1b7\x1b[24;0fProgress: [ 40%]\x1b8\r\n\x1b%G\x1b#8\x1b[4:3mdone\x1bM\r\n"
            ),
            "Progress: [ 40%]\r\ndone\r\n"
        );
        assert_eq!(
            strip_terminal_control("a\x07b\x00c\x1b]0;title\x07d"),
            "abcd"
        );
        assert_eq!(strip_terminal_control("a\x1b]0;title\x1b\\b"), "ab");
    }

    #[test]
    fn line_editor_reading_tracks_bracketed_paste_state() {
        assert!(line_editor_reading("> \x1b[?2004h", false));
        assert!(!line_editor_reading("\x1b[?2004h\x1b[?2004l", true));
        assert!(line_editor_reading("\x1b[?2004l\x1b[?2004h", false));
        assert!(line_editor_reading("no signal", true));
        assert!(!line_editor_reading("no signal", false));
    }

    #[test]
    fn resolves_completion_shells() {
        assert_eq!(
            resolve_completion_shell("/bin/zsh"),
            Some(CompletionShell::Posix)
        );
        assert_eq!(
            resolve_completion_shell("/opt/homebrew/bin/nu"),
            Some(CompletionShell::Nushell)
        );
        assert_eq!(
            resolve_completion_shell(
                "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
            ),
            Some(CompletionShell::Powershell)
        );
        assert_eq!(
            resolve_completion_shell("pwsh.exe"),
            Some(CompletionShell::Powershell)
        );
        assert_eq!(
            resolve_completion_shell("fish"),
            Some(CompletionShell::Fish)
        );
        assert_eq!(resolve_completion_shell("cmd.exe"), None);
        assert_eq!(
            resolve_completion_shell("C:\\Windows\\System32\\cmd.exe"),
            None
        );
    }

    #[test]
    fn powershell_wrapper_is_written_without_bracketed_paste() {
        let sentinel = completion_sentinel("token");
        let written = wrap_command_for_completion("vp i", CompletionShell::Powershell, &sentinel);
        assert!(written.contains("$global:LASTEXITCODE"));
        assert!(!written.contains("\x1b[200~"));
        assert!(written.ends_with(&format!("Write-Host \"{sentinel}$__t3c\"")));
    }

    #[test]
    fn nushell_wrapper_escapes_the_command_like_the_typescript_test() {
        let command =
            "print \"quoted\"; print 'C:\\tools'; print \"$env.PATH\"\nexit 7 # comment\r\n\t";
        let escaped = "print \\\"quoted\\\"; print 'C:\\\\tools'; print \\\"$env.PATH\\\"\\u{a}exit 7 # comment\\u{d}\\u{a}\\u{9}";
        let sentinel = completion_sentinel("00000000000000000000000000000000");
        let written = wrap_command_for_completion(command, CompletionShell::Nushell, &sentinel);
        assert_eq!(
            written,
            [
                "$env.LAST_EXIT_CODE = 0",
                "let __t3f = try { mktemp --tmpdir-path $env.ORTRES_WORKTREE_PATH --suffix .nu .t3-setup-XXXXXXXX } catch {|e| print -e $e.msg; null }",
                &format!("if $__t3f == null {{ $env.LAST_EXIT_CODE = 1 }} else {{ try {{ [$\"rm --permanent ($__t3f | to nuon)\" \"{escaped}\"] | str join (char newline) | save --force --raw $__t3f; ^$nu.current-exe --login --commands $\"cd $env.ORTRES_WORKTREE_PATH; source ($__t3f | to nuon)\" }} catch {{|e| if $e != null and $e.exit_code? == null {{ print -e $e.msg }}; if $env.LAST_EXIT_CODE == 0 {{ $env.LAST_EXIT_CODE = 1 }} }} }}"),
                "let __t3c = $env.LAST_EXIT_CODE",
                "try { if $__t3f != null and ($__t3f | path exists) { rm --permanent $__t3f } } catch {|e| print -e $e.msg }",
                &format!("print $\"\\n{sentinel}($__t3c)\""),
            ]
            .join("; ")
        );
    }

    #[test]
    fn posix_wrapper_keeps_multiline_syntax_on_one_line() {
        let sentinel = completion_sentinel("token");
        let command = [
            "printf '%s\\n' \"it's ready\" 'literal \\n $(printf wrong) `printf wrong` café'",
            "cat <<'END'",
            "$literal \\path 雪",
            "END",
            "printf '%s\\n' done # trailing comment",
        ]
        .join("\r\n");
        let wrapped = wrap_posix_command(&command, &sentinel);
        assert!(!wrapped.contains('\r'));
        assert!(!wrapped.contains('\n'));
        assert!(wrapped.contains("café"));
        assert!(wrapped.contains("雪"));
        assert!(wrapped.ends_with(&format!("printf '\\n{sentinel}%s\\n' \"$?\"")));
    }

    #[test]
    fn posix_wrapper_chunks_long_scripts_below_the_tty_line_limit() {
        let sentinel = completion_sentinel("token");
        let command = vec!["printf '%s\\n' café 雪 'quoted' \\path"; 120].join("\n");
        assert!(command.len() > 4_096);
        let wrapped = wrap_posix_command(&command, &sentinel);
        let lines: Vec<&str> = wrapped.split("\r ").collect();
        assert!(lines.len() > 1);
        assert!(lines[0].starts_with("__t3_command='"));
        assert!(
            lines
                .last()
                .expect("last line")
                .ends_with("; unset __t3_command")
        );
        for line in &lines {
            assert!(line.len() < 1_024, "line too long: {}", line.len());
        }
    }

    #[test]
    fn output_line_truncation_keeps_emoji_whole() {
        let cleaned = format!("x{}", "🙂".repeat(250));
        let limit = if splits_surrogate_pair(&cleaned, OUTPUT_LINE_MAX_LENGTH) {
            OUTPUT_LINE_MAX_LENGTH - 1
        } else {
            OUTPUT_LINE_MAX_LENGTH
        };
        assert_eq!(
            truncate_utf16(&cleaned, limit),
            format!("x{}", "🙂".repeat(199))
        );

        let mut buffer = format!("{}x", "🙂".repeat(2_100));
        assert!(buffer.len() > PARTIAL_LINE_MAX_LENGTH);
        let start = utf16_len(&buffer) - PARTIAL_LINE_MAX_LENGTH;
        let start = if splits_surrogate_pair(&buffer, start) {
            start + 1
        } else {
            start
        };
        buffer = slice_utf16_from(&buffer, start);
        let lines = split_lines(&format!("{buffer}\r\n"));
        let line = lines.first().expect("line").clone();
        assert_eq!(line, format!("{}x", "🙂".repeat(2_047)));
        assert_eq!(
            truncate_utf16(&line, OUTPUT_LINE_MAX_LENGTH),
            "🙂".repeat(200)
        );
    }

    #[tokio::test]
    async fn observe_terminal_completion_reports_output_and_sentinel_exit() {
        let terminal = Arc::new(MockTerminalManager::new());
        let output_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&output_lines);
        let echoed: EchoedWrapperLines = Arc::new(Mutex::new(vec!["wrapper".to_owned()]));
        let observed = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>)
            .observe_terminal_completion(ObserveInput {
                thread_id: "thread-1".to_owned(),
                terminal_id: "setup-setup".to_owned(),
                sentinel: completion_sentinel("token"),
                sentinel_pattern: completion_sentinel_pattern("token"),
                echoed_wrapper_lines: Arc::clone(&echoed),
                on_output_line: Some(Arc::new(move |line| {
                    let collected = Arc::clone(&collected);
                    Box::pin(async move {
                        lock(&collected).push(line);
                    })
                })),
            });
        await_within(terminal.emit(event(
            "output",
            json!({ "data": "hello\r\nwrapper\r\n__T3_SETUP_DONE___token:7\r\n% " }),
        )))
        .await;
        let completion = await_within(observed.completion.clone()).await;
        assert_eq!(completion.exit_code, Some(7));
        assert_eq!(lock(&output_lines).clone(), vec!["hello".to_owned()]);
        assert_eq!(terminal.listener_count(), 0);
    }

    #[tokio::test]
    async fn observe_terminal_completion_flushes_partial_lines_and_abandons() {
        let terminal = Arc::new(MockTerminalManager::new());
        let output_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&output_lines);
        let observed = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>)
            .observe_terminal_completion(ObserveInput {
                thread_id: "thread-1".to_owned(),
                terminal_id: "setup-setup".to_owned(),
                sentinel: completion_sentinel("token"),
                sentinel_pattern: completion_sentinel_pattern("token"),
                echoed_wrapper_lines: Arc::new(Mutex::new(Vec::new())),
                on_output_line: Some(Arc::new(move |line| {
                    let collected = Arc::clone(&collected);
                    Box::pin(async move {
                        lock(&collected).push(line);
                    })
                })),
            });
        await_within(terminal.emit(event("output", json!({ "data": "Missing Node." })))).await;
        await_within(observed.flush_partial_line()).await;
        await_within(observed.abandon()).await;
        let completion = await_within(observed.completion.clone()).await;
        assert_eq!(completion.exit_code, None);
        assert_eq!(
            lock(&output_lines).clone(),
            vec!["Missing Node.".to_owned()]
        );
    }

    #[tokio::test]
    async fn observe_terminal_completion_settles_null_when_the_shell_exits() {
        let terminal = Arc::new(MockTerminalManager::new());
        let observed = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>)
            .observe_terminal_completion(ObserveInput {
                thread_id: "thread-1".to_owned(),
                terminal_id: "setup-setup".to_owned(),
                sentinel: completion_sentinel("token"),
                sentinel_pattern: completion_sentinel_pattern("token"),
                echoed_wrapper_lines: Arc::new(Mutex::new(Vec::new())),
                on_output_line: None,
            });
        await_within(terminal.emit(event("exited", json!({ "exitCode": null })))).await;
        let completion = await_within(observed.completion.clone()).await;
        assert_eq!(completion.exit_code, None);
    }

    #[tokio::test]
    async fn watch_shell_readiness_reports_ready_on_bracketed_paste_and_exited() {
        let terminal = Arc::new(MockTerminalManager::new());
        let prompts = Arc::new(AtomicUsize::new(0));
        let prompt_count = Arc::clone(&prompts);
        let readiness = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>)
            .watch_shell_readiness(
                "thread-1".to_owned(),
                "setup-setup".to_owned(),
                Arc::new(move || {
                    let prompt_count = Arc::clone(&prompt_count);
                    Box::pin(async move {
                        prompt_count.fetch_add(1, AtomicOrdering::SeqCst);
                    })
                }),
            );
        await_within(terminal.emit(event("output", json!({ "data": "> \x1b[?2004h" })))).await;
        assert_eq!(
            await_within(readiness.wait.clone()).await,
            ShellReadinessOutcome::Ready
        );
        assert_eq!(prompts.load(AtomicOrdering::SeqCst), 0);

        let terminal = Arc::new(MockTerminalManager::new());
        let readiness = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>)
            .watch_shell_readiness(
                "thread-1".to_owned(),
                "setup-setup".to_owned(),
                Arc::new(|| Box::pin(async {})),
            );
        await_within(terminal.emit(event(
            "exited",
            json!({ "exitCode": 1, "exitSignal": null }),
        )))
        .await;
        assert_eq!(
            await_within(readiness.wait.clone()).await,
            ShellReadinessOutcome::Exited
        );
    }

    #[tokio::test(start_paused = true)]
    async fn watch_shell_readiness_falls_back_when_the_shell_stays_quiet() {
        let terminal = Arc::new(MockTerminalManager::new());
        let prompts = Arc::new(AtomicUsize::new(0));
        let prompt_count = Arc::clone(&prompts);
        let readiness = Arc::new(
            runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>).watch_shell_readiness(
                "thread-1".to_owned(),
                "setup-setup".to_owned(),
                Arc::new(move || {
                    let prompt_count = Arc::clone(&prompt_count);
                    Box::pin(async move {
                        prompt_count.fetch_add(1, AtomicOrdering::SeqCst);
                    })
                }),
            ),
        );
        let wait = tokio::spawn({
            let readiness = Arc::clone(&readiness);
            async move { await_within(readiness.wait.clone()).await }
        });
        await_within(tokio::task::yield_now()).await;
        await_within(tokio::time::advance(SHELL_QUIET_FALLBACK_DURATION)).await;
        await_within(tokio::task::yield_now()).await;
        assert_eq!(
            await_within(wait).await.expect("wait"),
            ShellReadinessOutcome::Quiet
        );
        assert_eq!(prompts.load(AtomicOrdering::SeqCst), 0);
    }

    #[tokio::test]
    async fn watch_shell_readiness_ignores_history_until_live_output() {
        let terminal = Arc::new(MockTerminalManager::new());
        let readiness = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>)
            .watch_shell_readiness(
                "thread-1".to_owned(),
                "setup-setup".to_owned(),
                Arc::new(|| Box::pin(async {})),
            );
        await_within(terminal.emit(event("activity", json!({ "hasRunningSubprocess": true }))))
            .await;
        await_within(terminal.emit(event("restarted", json!({ "snapshot": {} })))).await;
        await_within(terminal.emit(event("output", json!({ "data": "\x1b[?2004h" })))).await;
        assert_eq!(
            await_within(readiness.wait.clone()).await,
            ShellReadinessOutcome::Ready
        );
    }

    #[test]
    fn make_builds_the_runner_with_the_given_services() {
        let terminal = Arc::new(MockTerminalManager::new());
        let _runner = runner(Arc::clone(&terminal) as Arc<dyn TerminalManager>);
        assert_eq!(terminal.listener_count(), 0);
    }

    #[test]
    fn message_helpers_keep_the_typescript_error_text() {
        let error = ProjectSetupScriptOperationError {
            thread_id: "thread-1".to_owned(),
            project_id: Some("project-1".to_owned()),
            project_cwd: None,
            worktree_path: "/repo/.t3/worktrees/feature".to_owned(),
            operation: "readThread".to_owned(),
            cause: json!("boom"),
        };
        assert_eq!(
            error.message(),
            "Project setup script operation 'readThread' failed for thread 'thread-1' in '/repo/.t3/worktrees/feature'."
        );
        let not_found = ProjectSetupScriptProjectNotFoundError {
            thread_id: "thread-1".to_owned(),
            project_id: None,
            project_cwd: None,
            worktree_path: "/repo/.t3/worktrees/feature".to_owned(),
        };
        assert_eq!(
            not_found.message(),
            "Project was not found for setup script execution for thread 'thread-1' in '/repo/.t3/worktrees/feature'."
        );
        assert_eq!(
            ProjectSetupScriptUnsupportedShellError {
                shell: "cmd.exe".to_owned()
            }
            .message(),
            "Project script completion is not supported in cmd.exe. Install PowerShell and retry."
        );
    }

    #[test]
    fn link_origin_fencing_matches_contracts() {
        assert!(link_origin_is_fenced(
            &json!({"sessionId": "s", "label": "Laptop"})
        ));
        assert!(link_origin_is_fenced(
            &json!({"sessionId": "s", "label": "Laptop", "access": "tools"})
        ));
        assert!(!link_origin_is_fenced(
            &json!({"sessionId": "s", "label": "Laptop", "access": "full-access"})
        ));
    }
}
