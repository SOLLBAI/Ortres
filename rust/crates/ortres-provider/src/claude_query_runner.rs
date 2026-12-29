//! The query runner's open path in `ClaudeAdapterV2` (`apps/server/src/orchestration-v2/Adapters/
//! ClaudeAdapterV2.ts`, `ClaudeAgentSdkQueryRunner.open`), on top of the options
//! [`crate::claude_query_options::make_claude_query_options`] builds:
//!
//! 1. the two launch-argument file readers the adapter runs before it builds those options,
//!    `readClaudeAppendSystemPromptFile` and `readClaudeLaunchArgSettings`, with their errors;
//! 2. the resume boundary (`claudeHistoryEndsOnFailedRequest`, `claudeResumeSessionAt`) and the
//!    environment the CLI gets (`CLAUDE_CODE_RESUME_INTERRUPTED_TURN`, the thread id);
//! 3. the open itself: `mcpServers` split off (credentials go over stdin, never argv), the
//!    launch built by [`build_claude_launch`], the CLI spawned through the P66 supervisor
//!    ([`ClaudeProcess`]), `initialize` written with the launch's `initialize_fields`, then
//!    `setMcpServers` with its two deadlines.
//!
//! Not here: the `getSessionMessages` worker (the caller passes the history it read), the agent
//! scope wrap itself (the caller passes its result), port discovery and the protocol log. They are
//! in `claude_query_runner_layer`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::claude_launch::{
    ClaudeLaunch, ClaudeLaunchError, ClaudeQueryOptions, build_claude_launch,
};
use crate::claude_process::{
    ClaudeDescendantPoll, ClaudeProcess, ClaudeProcessError, ClaudeSpawnOptions, ProcessOwnership,
};
use crate::claude_query_options::{js_object, launch_arg_parse_options};
use crate::claude_session::{ClaudeCallbacks, ClaudeSession, ClaudeSessionError, ClaudeTransport};
use ortres_shared::cli_args::parse_cli_args_str;
use ortres_shared::js_text::{is_js_space, js_trim};

/// `CLAUDE_BOOT_TIMEOUT`: the SDK leaves `query()` boot unbounded, and it takes about a minute on
/// a host with CPUs 12x oversubscribed, so it gets its own, longer deadline.
pub const CLAUDE_BOOT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// `CLAUDE_MCP_REGISTRATION_TIMEOUT`.
pub const CLAUDE_MCP_REGISTRATION_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a failed open waits for the CLI it killed to exit.
pub const CLAUDE_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the SDK leaves a CLI whose input ended: 2 seconds, and on Windows 5 more.
pub const CLAUDE_EXIT_GRACE: Duration = Duration::from_secs(if cfg!(windows) { 7 } else { 2 });
/// `CLAUDE_SCRIPT_EXTENSIONS`: entries the SDK runs through `node`, never wrapped in a scope.
pub const CLAUDE_SCRIPT_EXTENSIONS: [&str; 5] = [".js", ".mjs", ".tsx", ".ts", ".jsx"];
/// `PortScanner.AGENT_THREAD_ENV`: jobs the agent starts inherit the thread, so port discovery
/// can attribute their servers.
pub const AGENT_THREAD_ENV: &str = "ORTRES_THREAD_ID";

// ---------------------------------------------------------------------------------------------
// Launch-argument files
// ---------------------------------------------------------------------------------------------

/// The errors of `readClaudeAppendSystemPromptFile` and `readClaudeLaunchArgSettings`, with the
/// TS messages byte for byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeLaunchArgFileError {
    /// TS `ClaudeAppendSystemPromptFileError`; `path` is the resolved path.
    AppendSystemPromptFile { path: String },
    /// TS `ClaudeAppendSystemPromptMissingValueError`: `--append-system-prompt` or
    /// `--append-system-prompt-file`.
    AppendSystemPromptMissingValue { flag: &'static str },
    /// TS `ClaudeSettingsLaunchArgError`; `path` is the resolved path of a file value.
    SettingsLaunchArg { path: Option<String> },
}

impl std::fmt::Display for ClaudeLaunchArgFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AppendSystemPromptFile { path } => write!(
                f,
                "Claude could not read the --append-system-prompt-file launch argument at {path}. Fix the path in the Claude launch arguments, then send the message again."
            ),
            Self::AppendSystemPromptMissingValue { flag } => write!(
                f,
                "The {flag} launch argument has no {}. Add it after the flag in the Claude launch arguments, then send the message again.",
                if *flag == "--append-system-prompt" {
                    "text"
                } else {
                    "file path"
                }
            ),
            Self::SettingsLaunchArg { path } => write!(
                f,
                "Claude could not read the --settings launch argument{} as a JSON object. Fix it in the Claude launch arguments, then send the message again.",
                path.as_deref()
                    .map(|path| format!(" at {path}"))
                    .unwrap_or_default()
            ),
        }
    }
}

impl std::error::Error for ClaudeLaunchArgFileError {}

/// One flag of `parseCliArgs(launchArgs, claudeLaunchArgParseOptions).flags`: absent (`None`),
/// a flag with no value (`Some(None)`, TS `null`), or its last value.
fn launch_arg_flag(launch_args: &str, name: &str) -> Option<Option<String>> {
    parse_cli_args_str(launch_args, &launch_arg_parse_options())
        .flags
        .into_iter()
        .find(|(flag, _)| flag == name)
        .map(|(_, value)| value)
}

/// Effect's `FileSystem.readFileString`: the file's bytes through a default `TextDecoder` (a
/// UTF-8 BOM is dropped, invalid bytes become U+FFFD).
fn read_file_string(path: &str) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

/// `path.resolve(cwd ?? ".", expandHomePath(value, home))` on this platform.
fn resolve_launch_arg_path(cwd: Option<&str>, value: &str, home: &str) -> String {
    let expanded = ortres_paths::expand_home_path(value, home);
    if cfg!(windows) {
        win32_resolve(cwd.unwrap_or("."), &expanded)
    } else {
        posix_resolve(cwd.unwrap_or("."), &expanded)
    }
}

fn process_cwd() -> String {
    std::env::current_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_owned())
}

/// Node's `path.posix.resolve(base, path)`: joined right to left until absolute, then
/// normalized without a trailing slash.
fn posix_resolve(base: &str, path: &str) -> String {
    let mut parts = vec![path, base];
    let cwd;
    if !path.starts_with('/') && !base.starts_with('/') {
        cwd = process_cwd();
        parts.push(&cwd);
    }
    let mut segments: Vec<&str> = Vec::new();
    for part in parts.iter().rev() {
        if part.starts_with('/') {
            segments.clear();
        }
        for segment in part.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                _ => segments.push(segment),
            }
        }
    }
    format!("/{}", segments.join("/"))
}

/// Node's `path.win32.resolve(base, path)` for the forms a launch argument takes: an absolute
/// path, a rooted one (the base's drive), or a relative one; a drive-relative `C:x` is left to
/// the OS (`GetFullPathNameW`), as Node reads the drive's own cwd.
fn win32_resolve(base: &str, path: &str) -> String {
    let base = if ortres_paths::is_windows_absolute_path(base) {
        base.to_owned()
    } else {
        format!("{}\\{base}", process_cwd())
    };
    let bytes = path.as_bytes();
    let joined = if ortres_paths::is_windows_absolute_path(path)
        && !(bytes.len() == 2 && bytes[1] == b':')
    {
        path.to_owned()
    } else if bytes
        .first()
        .is_some_and(|byte| *byte == b'/' || *byte == b'\\')
    {
        let drive = if ortres_paths::is_windows_drive_path(&base) {
            &base[..2]
        } else {
            ""
        };
        format!("{drive}{path}")
    } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return std::path::absolute(path)
            .map(|absolute| absolute.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_owned());
    } else {
        format!("{base}\\{path}")
    };
    let mut normalized = ortres_paths::normalize_win32_path(&joined);
    // `resolve` keeps a trailing separator only on a root (a drive root or a UNC share root).
    let bytes = normalized.as_bytes();
    let root = (bytes.len() == 3 && bytes[1] == b':')
        || normalized == "\\"
        || (normalized.starts_with("\\\\")
            && normalized[2..].trim_end_matches('\\').split('\\').count() <= 2);
    if normalized.ends_with('\\') && !root {
        normalized.pop();
    }
    normalized
}

/// `readClaudeAppendSystemPromptFile`: the `--append-system-prompt-file` text, after checking
/// both append flags the way the CLI would (`makeClaudeQueryOptions` folds them out of
/// `extraArgs`, so a value the CLI would reject must be rejected here). `launch_args` is `None`
/// when the instance has no Claude settings. The file (a leading `~` expanded) is relative to
/// the thread's `cwd`, or to the server's own when there is none.
pub fn read_claude_append_system_prompt_file(
    launch_args: Option<&str>,
    cwd: Option<&str>,
    home: &str,
) -> Result<Option<String>, ClaudeLaunchArgFileError> {
    let Some(launch_args) = launch_args else {
        return Ok(None);
    };
    // A flag with no following value is TS `null`; an explicit `""` is a value the CLI accepts.
    if launch_arg_flag(launch_args, "append-system-prompt") == Some(None) {
        return Err(ClaudeLaunchArgFileError::AppendSystemPromptMissingValue {
            flag: "--append-system-prompt",
        });
    }
    let file = match launch_arg_flag(launch_args, "append-system-prompt-file") {
        None => return Ok(None),
        // `--append-system-prompt-file=` is "" and names no file either.
        Some(None) => None,
        Some(Some(file)) if file.is_empty() => None,
        Some(Some(file)) => Some(file),
    };
    let Some(file) = file else {
        return Err(ClaudeLaunchArgFileError::AppendSystemPromptMissingValue {
            flag: "--append-system-prompt-file",
        });
    };
    let path = resolve_launch_arg_path(cwd, &file, home);
    read_file_string(&path)
        .map(Some)
        .map_err(|_| ClaudeLaunchArgFileError::AppendSystemPromptFile { path })
}

/// `readClaudeLaunchArgSettings`: the `--settings` launch argument as a JSON object. A value
/// starting with `{` (after trimming) is inline JSON; anything else is a file path (a leading
/// `~` expanded, otherwise relative to the thread's `cwd`). Both are read with `fromLenientJson`
/// (comments and trailing commas allowed). An inline value that does not parse names no path,
/// so a malformed secret never becomes part of the message.
///
/// The object keeps the file's key order; `make_claude_query_options` hands back an object
/// whose order JavaScript would change.
pub fn read_claude_launch_arg_settings(
    launch_args: Option<&str>,
    cwd: Option<&str>,
    home: &str,
) -> Result<Option<Map<String, Value>>, ClaudeLaunchArgFileError> {
    let Some(launch_args) = launch_args else {
        return Ok(None);
    };
    let Some(value) = launch_arg_flag(launch_args, "settings") else {
        return Ok(None);
    };
    let trimmed = value.as_deref().map(js_trim).unwrap_or_default();
    if trimmed.is_empty() {
        return Err(ClaudeLaunchArgFileError::SettingsLaunchArg { path: None });
    }
    if trimmed.starts_with('{') {
        return parse_lenient_json_object(trimmed)
            .map(Some)
            .ok_or(ClaudeLaunchArgFileError::SettingsLaunchArg { path: None });
    }
    let path = resolve_launch_arg_path(cwd, trimmed, home);
    read_file_string(&path)
        .ok()
        .and_then(|text| parse_lenient_json_object(&text))
        .map(Some)
        .ok_or(ClaudeLaunchArgFileError::SettingsLaunchArg { path: Some(path) })
}

/// The string literal `"(?:[^"\\]|\\.)*"` at `start` (a `"`), as its end; `.` stops at a line
/// terminator.
fn string_literal_end(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    loop {
        match chars.get(index)? {
            '"' => return Some(index + 1),
            '\\' => {
                let next = chars.get(index + 1)?;
                if matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
                    return None;
                }
                index += 2;
            }
            _ => index += 1,
        }
    }
}

/// `fromLenientJson(Schema.Record(Schema.String, Schema.Unknown))` (packages/shared/src/
/// schemaJson.ts): comments become a space, a trailing comma before `}` or `]` is dropped (both
/// outside string literals, as its two regular expressions match), then `JSON.parse`; only an
/// object decodes.
pub fn parse_lenient_json_object(input: &str) -> Option<Map<String, Value>> {
    // `("(?:[^"\\]|\\.)*")|\/\/[^\r\n]*|\/\*[\s\S]*?\*\/`
    let chars: Vec<char> = input.chars().collect();
    let mut stripped: Vec<char> = Vec::with_capacity(chars.len());
    let mut index = 0;
    while index < chars.len() {
        let rest = &chars[index..];
        if rest[0] == '"'
            && let Some(end) = string_literal_end(&chars, index)
        {
            stripped.extend_from_slice(&chars[index..end]);
            index = end;
            continue;
        }
        if rest.starts_with(&['/', '/']) {
            index += rest
                .iter()
                .position(|c| *c == '\r' || *c == '\n')
                .unwrap_or(rest.len());
            stripped.push(' ');
            continue;
        }
        if rest.starts_with(&['/', '*'])
            && let Some(close) = rest[2..].windows(2).position(|pair| pair == ['*', '/'])
        {
            index += close + 4;
            stripped.push(' ');
            continue;
        }
        stripped.push(rest[0]);
        index += 1;
    }
    // `("(?:[^"\\]|\\.)*")|,(\s*[}\]])`
    let mut out = String::with_capacity(stripped.len());
    let mut index = 0;
    while index < stripped.len() {
        if stripped[index] == '"'
            && let Some(end) = string_literal_end(&stripped, index)
        {
            out.extend(&stripped[index..end]);
            index = end;
            continue;
        }
        if stripped[index] == ',' {
            let after = stripped[index + 1..]
                .iter()
                .position(|c| !is_js_space(*c))
                .map(|offset| index + 1 + offset);
            if after.is_some_and(|at| matches!(stripped[at], '}' | ']')) {
                index += 1;
                continue;
            }
        }
        out.push(stripped[index]);
        index += 1;
    }
    match serde_json::from_str::<Value>(&out).ok()? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Resume
// ---------------------------------------------------------------------------------------------

/// What a resumed open takes from the session's saved history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeResumeHistory {
    /// `claudeHistoryEndsOnFailedRequest`: the CLI would re-run that request by itself, so the
    /// interrupted-turn resume env is left out.
    pub ends_on_failed_request: bool,
    /// `claudeResumeSessionAt(history) ?? resumeSessionAt`.
    pub resume_session_at: Option<String>,
}

/// The history up to `resume_session_at` (all of it without one; none when no message has that
/// uuid, as `findIndex(...) + 1` is 0), then its failed-request end and trailing aborts.
/// `messages` are `getSessionMessages`' answer as `decodeClaudeHistoryMessages` decoded it
/// (`{ type, uuid, message: { content, model? } }`).
pub fn claude_resume_history(
    messages: &[Value],
    resume_session_at: Option<&str>,
) -> ClaudeResumeHistory {
    let boundary = match resume_session_at {
        None => messages.len(),
        Some(at) => messages
            .iter()
            .position(|message| message.get("uuid").and_then(Value::as_str) == Some(at))
            .map_or(0, |index| index + 1),
    };
    let history = &messages[..boundary];
    ClaudeResumeHistory {
        ends_on_failed_request: claude_history_ends_on_failed_request(history),
        resume_session_at: claude_resume_session_at(history)
            .or_else(|| resume_session_at.map(str::to_owned)),
    }
}

/// `claudeHistoryEndsOnFailedRequest`: the placeholder reply the CLI records for a failed
/// request ends the history.
pub fn claude_history_ends_on_failed_request(messages: &[Value]) -> bool {
    messages.last().is_some_and(|last| {
        last.get("type").and_then(Value::as_str) == Some("assistant")
            && last.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
    })
}

const INTERRUPTED: &str = "[Request interrupted by user]";
const INTERRUPTED_FOR_TOOL_USE: &str = "[Request interrupted by user for tool use]";
const TOOL_USE_REJECTED: &str = "The user doesn't want to proceed with this tool use.";

/// `claudeMessagesBeforeTrailingAborts`: the length of the history without its trailing user
/// abort rows (and, after a tool-use abort, the rejected tool results before it).
pub fn claude_messages_before_trailing_aborts(messages: &[Value]) -> usize {
    let text =
        |block: &Value, expected: &str| block.get("text").and_then(Value::as_str) == Some(expected);
    let mut end = messages.len();
    let mut tool_interrupted = false;
    while end > 0 {
        let message = &messages[end - 1];
        let content = message.pointer("/message/content");
        let wrapped;
        let blocks = match content {
            Some(Value::String(text)) => {
                wrapped = vec![serde_json::json!({ "type": "text", "text": text })];
                &wrapped
            }
            Some(Value::Array(blocks)) => blocks,
            _ => break,
        };
        if message.get("type").and_then(Value::as_str) != Some("user") || blocks.is_empty() {
            break;
        }
        let stop = blocks.iter().all(|block| {
            block.get("type").and_then(Value::as_str) == Some("text")
                && (text(block, INTERRUPTED) || text(block, INTERRUPTED_FOR_TOOL_USE))
        });
        if stop {
            tool_interrupted |= blocks
                .iter()
                .any(|block| text(block, INTERRUPTED_FOR_TOOL_USE));
            end -= 1;
            continue;
        }
        if tool_interrupted
            && blocks.iter().all(|block| {
                block.get("type").and_then(Value::as_str) == Some("tool_result")
                    && block.get("is_error") == Some(&Value::Bool(true))
                    && block
                        .get("content")
                        .and_then(Value::as_str)
                        .is_some_and(|content| content.starts_with(TOOL_USE_REJECTED))
            })
        {
            end -= 1;
            continue;
        }
        break;
    }
    end
}

/// `claudeResumeSessionAt`: the uuid of the last message before trailing aborts, when there are
/// any.
pub fn claude_resume_session_at(messages: &[Value]) -> Option<String> {
    let end = claude_messages_before_trailing_aborts(messages);
    if end == messages.len() || end == 0 {
        return None;
    }
    messages[end - 1]
        .get("uuid")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// `{ ...base, CLAUDE_CODE_RESUME_INTERRUPTED_TURN, CLAUDE_CODE_RESUME_REASON, [AGENT_THREAD_ENV] }`:
/// the CLI's environment. A key already in `base` keeps its place and takes the new value.
pub fn claude_query_env(
    base: &[(String, String)],
    resume_interrupted_turn: bool,
    thread_id: &str,
) -> Vec<(String, String)> {
    let mut env = base.to_vec();
    let mut set = |key: &str, value: &str| match env.iter_mut().find(|(name, _)| name == key) {
        Some(entry) => entry.1 = value.to_owned(),
        None => env.push((key.to_owned(), value.to_owned())),
    };
    if resume_interrupted_turn {
        set("CLAUDE_CODE_RESUME_INTERRUPTED_TURN", "1");
        set("CLAUDE_CODE_RESUME_REASON", "user_resume");
    }
    set(AGENT_THREAD_ENV, thread_id);
    env
}

// ---------------------------------------------------------------------------------------------
// Open
// ---------------------------------------------------------------------------------------------

/// What `agentScope.wrap` returned for a native binary.
#[derive(Debug, Clone, Default)]
pub struct ClaudeScopeWrap {
    pub command: String,
    pub args: Vec<String>,
    /// The CLI runs in an agent scope that stops what it leaves (TS `launch.unit`).
    pub unit: bool,
}

/// Whether `agentScope.wrap` applies: a binary path is set and is not a script entry.
pub fn claude_needs_scope_wrap(path_to_executable: Option<&str>) -> bool {
    path_to_executable.is_some_and(|path| {
        !CLAUDE_SCRIPT_EXTENSIONS
            .iter()
            .any(|extension| path.ends_with(extension))
    })
}

/// One `ClaudeAgentSdkQueryRunner.open`.
#[derive(Debug, Clone, Default)]
pub struct ClaudeQueryOpenInput {
    /// `make_claude_query_options`' result (it may hold `mcpServers`).
    pub options: Map<String, Value>,
    /// The server's environment, used when the options carry no `env`.
    pub host_env: Vec<(String, String)>,
    pub thread_id: String,
    /// TS `input.resume`.
    pub resume: bool,
    /// The session's saved history, read when `resume` is set and the options resume a session.
    pub resume_history: Option<Vec<Value>>,
    /// The agent scope wrap, when [`claude_needs_scope_wrap`] said it applies.
    pub scope_wrap: Option<ClaudeScopeWrap>,
}

/// What [`claude_query_launch`] builds.
#[derive(Debug, Clone)]
pub struct ClaudeQueryLaunch {
    pub launch: ClaudeLaunch,
    /// The `mcpServers` that go over stdin after `initialize`, never argv or the environment.
    pub mcp_servers: Option<Map<String, Value>>,
    /// The CLI runs in an agent scope (TS `unit !== undefined`).
    pub agent_scope: bool,
    pub callbacks: ClaudeCallbacks,
}

/// The CLI's launch for `input`.
pub fn claude_query_launch(
    input: &ClaudeQueryOpenInput,
) -> Result<ClaudeQueryLaunch, ClaudeQueryOpenError> {
    let mut options = input.options.clone();
    let mcp_servers = match options.shift_remove("mcpServers") {
        None => None,
        Some(Value::Object(servers)) => Some(servers),
        Some(_) => return Err(ClaudeQueryOpenError::Options("mcpServers".to_owned())),
    };
    let mut resume_interrupted_turn = input.resume;
    if input.resume
        && options.contains_key("resume")
        && let Some(history) = &input.resume_history
    {
        let at = options.get("resumeSessionAt").and_then(Value::as_str);
        let resumed = claude_resume_history(history, at);
        resume_interrupted_turn = !resumed.ends_on_failed_request;
        if let Some(at) = resumed.resume_session_at {
            options.insert("resumeSessionAt".to_owned(), Value::String(at));
        }
    }
    let base: Vec<(String, String)> = match options.get("env") {
        None | Some(Value::Null) => input.host_env.clone(),
        Some(Value::Object(env)) => env
            .iter()
            .map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
            .collect::<Option<_>>()
            .ok_or_else(|| ClaudeQueryOpenError::Options("env".to_owned()))?,
        Some(_) => return Err(ClaudeQueryOpenError::Options("env".to_owned())),
    };
    let env = claude_query_env(&base, resume_interrupted_turn, &input.thread_id);
    options.insert(
        "env".to_owned(),
        Value::Object(
            env.into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect(),
        ),
    );
    let path = options
        .get("pathToClaudeCodeExecutable")
        .and_then(Value::as_str);
    let program = path.unwrap_or_default().to_owned();
    let mut unit = false;
    if claude_needs_scope_wrap(path)
        && let Some(wrap) = &input.scope_wrap
    {
        unit = wrap.unit;
        if !wrap.args.is_empty() {
            let mut args: Vec<Value> = wrap.args.iter().cloned().map(Value::String).collect();
            if let Some(Value::Array(existing)) = options.get("executableArgs") {
                args.extend(existing.iter().cloned());
            }
            options.insert(
                "pathToClaudeCodeExecutable".to_owned(),
                Value::String(wrap.command.clone()),
            );
            options.insert("executableArgs".to_owned(), Value::Array(args));
        }
    }
    let parsed: ClaudeQueryOptions = serde_json::from_value(Value::Object(options))
        .map_err(|error| ClaudeQueryOpenError::Options(error.to_string()))?;
    let launch = build_claude_launch(&parsed)?.with_its_node(&program)?;
    let callbacks = ClaudeCallbacks {
        elicitation: parsed.on_elicitation,
        user_dialog: parsed.on_user_dialog,
        hooks: !launch.hook_callbacks.is_empty(),
    };
    Ok(ClaudeQueryLaunch {
        launch,
        mcp_servers,
        agent_scope: unit,
        callbacks,
    })
}

/// TS `ClaudeMcpRegistrationTimeoutError["phase"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeStartupPhase {
    Initialize,
    SetMcpServers,
}

#[derive(Debug, thiserror::Error)]
pub enum ClaudeQueryOpenError {
    /// The options do not have the shape `query()` reads.
    #[error("invalid Claude query options: {0}")]
    Options(String),
    #[error(transparent)]
    Launch(#[from] ClaudeLaunchError),
    #[error(transparent)]
    Spawn(ClaudeProcessError),
    /// TS `ClaudeMcpRegistrationTimeoutError`.
    #[error("{}", startup_timeout_message(*.0))]
    McpRegistrationTimeout(ClaudeStartupPhase),
    /// A deadline passed and the CLI it stopped did not exit in time, so another CLI must not
    /// resume its session.
    #[error("Claude Code did not exit after it was stopped")]
    ExitUnconfirmed(ClaudeStartupPhase),
    #[error(transparent)]
    Session(ClaudeSessionError),
}

/// TS `onStartupPhase`: the step the CLI is on before the turn can start; `None` ends it.
pub type OnStartupPhase = Arc<dyn Fn(Option<&str>) + Send + Sync>;

struct StartupPhase<'a>(Option<&'a OnStartupPhase>);

impl<'a> StartupPhase<'a> {
    fn start(on_startup_phase: Option<&'a OnStartupPhase>, phase: &str) -> Self {
        if let Some(on_startup_phase) = on_startup_phase {
            on_startup_phase(Some(phase));
        }
        Self(on_startup_phase)
    }
}

impl Drop for StartupPhase<'_> {
    fn drop(&mut self) {
        if let Some(on_startup_phase) = self.0 {
            on_startup_phase(None);
        }
    }
}

fn startup_timeout_message(phase: ClaudeStartupPhase) -> &'static str {
    match phase {
        ClaudeStartupPhase::Initialize => {
            "Claude timed out while starting up. Retry the turn; if it keeps failing, check Claude and the server logs."
        }
        ClaudeStartupPhase::SetMcpServers => {
            "Claude timed out while registering its MCP tools. Retry the turn; if it keeps failing, check Claude and the server logs."
        }
    }
}

/// The deadlines of an open (the TS constants by default).
#[derive(Debug, Clone, Copy)]
pub struct ClaudeQueryTimeouts {
    pub boot: Duration,
    pub mcp_registration: Duration,
    pub close: Duration,
}

impl Default for ClaudeQueryTimeouts {
    fn default() -> Self {
        Self {
            boot: CLAUDE_BOOT_TIMEOUT,
            mcp_registration: CLAUDE_MCP_REGISTRATION_TIMEOUT,
            close: CLAUDE_CLOSE_TIMEOUT,
        }
    }
}

/// An opened query.
pub struct ClaudeQueryOpened<T: ClaudeTransport> {
    pub session: ClaudeSession<T>,
    /// MCP servers the CLI could not register (TS `orchestration-v2.claude-mcp-servers-unavailable`).
    /// Errors and `mcp_status` can echo headers; only server names are kept.
    pub unavailable_mcp_servers: Vec<String>,
    /// The CLI ended while it started: the error its message stream raises after the frames the
    /// session still holds.
    pub failure: Option<ClaudeSessionError>,
}

pub type CloseFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A transport a failed open can stop: `SIGKILL`, then wait for the exit.
pub trait ClaudeQueryTransport: ClaudeTransport + Sized {
    fn kill_and_wait(self) -> CloseFuture;
    /// The SDK's `Query.close`: ends the CLI's input. Returns before the CLI has exited; one that
    /// ignores the end of its input is stopped later.
    fn close(self) -> CloseFuture;
}

impl ClaudeQueryTransport for ClaudeProcess {
    fn kill_and_wait(mut self) -> CloseFuture {
        Box::pin(async move {
            self.kill().await;
            let _ = self.wait().await;
        })
    }

    fn close(self) -> CloseFuture {
        Box::pin(async move {
            // A job started since the last poll is recorded before the CLI is told to exit.
            self.refresh_descendants().await;
            tokio::spawn(self.end_input(CLAUDE_EXIT_GRACE));
        })
    }
}

/// `open` over any transport: spawn the launch, write `initialize`, and register `mcpServers`.
///
/// - Without `mcpServers`, `initialize` is written and not awaited (its answer reaches
///   [`ClaudeSession::next`] as a control response), as the SDK boots on its own.
/// - With them: `initialize` is awaited for `timeouts.boot`, and an answer that is an error is
///   ignored (TS `initializationResult().catch(() => undefined)`); then `mcp_set_servers` is
///   awaited for `timeouts.mcp_registration`. Its `errors` keys are the unavailable servers; a
///   refused request marks every server unavailable. Either deadline fails the open, after the
///   CLI is killed and has exited; `ExitUnconfirmed` when that takes longer than `timeouts.close`.
/// - `on_startup_phase` hears `mcp` once the CLI booted, and `None` when the registration ends.
/// - A CLI that ends meanwhile still opens. Its session yields what it wrote, then `failure`.
pub async fn open_claude_query_with<T, S, F>(
    input: &ClaudeQueryOpenInput,
    timeouts: ClaudeQueryTimeouts,
    on_startup_phase: Option<&OnStartupPhase>,
    spawn: S,
) -> Result<ClaudeQueryOpened<T>, ClaudeQueryOpenError>
where
    T: ClaudeQueryTransport,
    S: FnOnce(ClaudeSpawnOptions) -> F,
    F: Future<Output = Result<T, ClaudeProcessError>>,
{
    let ClaudeQueryLaunch {
        launch,
        mcp_servers,
        agent_scope: unit,
        callbacks,
    } = claude_query_launch(input)?;
    let transport = spawn(ClaudeSpawnOptions {
        command: launch.command.clone(),
        args: launch.args.clone(),
        cwd: launch.cwd.as_ref().map(Into::into),
        env: launch.env.clone(),
        agent_scope: unit,
    })
    .await
    .map_err(ClaudeQueryOpenError::Spawn)?;
    let mut session = ClaudeSession::new(transport);
    session.install_callbacks(callbacks);
    let Some(servers) = mcp_servers else {
        match session.begin_initialize(launch.initialize_fields).await {
            // Only an exited CLI refuses the write, and its message stream tells why it exited.
            Ok(_) | Err(ClaudeSessionError::Process(_)) => {}
            Err(error) => return Err(ClaudeQueryOpenError::Session(error)),
        }
        return Ok(ClaudeQueryOpened {
            session,
            unavailable_mcp_servers: Vec::new(),
            failure: None,
        });
    };
    let names = js_object(servers.clone().into_iter().collect())
        .map(|servers| servers.keys().cloned().collect())
        .unwrap_or_default();
    let registered = register_mcp_servers(
        &mut session,
        launch.initialize_fields,
        servers,
        timeouts,
        on_startup_phase,
    )
    .await;
    match registered {
        Ok(unavailable_mcp_servers) => Ok(ClaudeQueryOpened {
            session,
            unavailable_mcp_servers,
            failure: None,
        }),
        Err(ClaudeQueryOpenError::Session(error)) => {
            let ended = session.has_ended();
            Ok(ClaudeQueryOpened {
                session,
                unavailable_mcp_servers: names,
                // After a refused write the session has yet to read why the CLI exited, and a
                // clean exit is not a failure.
                failure: Some(error).filter(|error| {
                    ended && !matches!(error, ClaudeSessionError::NoControlResponse(_))
                }),
            })
        }
        Err(error) => {
            let stopped =
                tokio::time::timeout(timeouts.close, session.into_transport().kill_and_wait())
                    .await;
            Err(match error {
                ClaudeQueryOpenError::McpRegistrationTimeout(phase) if stopped.is_err() => {
                    ClaudeQueryOpenError::ExitUnconfirmed(phase)
                }
                error => error,
            })
        }
    }
}

async fn register_mcp_servers<T: ClaudeTransport>(
    session: &mut ClaudeSession<T>,
    initialize_fields: Map<String, Value>,
    servers: Map<String, Value>,
    timeouts: ClaudeQueryTimeouts,
    on_startup_phase: Option<&OnStartupPhase>,
) -> Result<Vec<String>, ClaudeQueryOpenError> {
    match tokio::time::timeout(timeouts.boot, session.initialize(initialize_fields)).await {
        Err(_) => {
            return Err(ClaudeQueryOpenError::McpRegistrationTimeout(
                ClaudeStartupPhase::Initialize,
            ));
        }
        Ok(Ok(_)) | Ok(Err(ClaudeSessionError::ControlRequest(_))) => {}
        Ok(Err(error)) => return Err(ClaudeQueryOpenError::Session(error)),
    }
    let _phase = StartupPhase::start(on_startup_phase, "mcp");
    // `Object.entries(servers)` then `{ ...servers }`: JavaScript object order.
    let servers = js_object(servers.into_iter().collect())
        .ok_or_else(|| ClaudeQueryOpenError::Options("mcpServers".to_owned()))?;
    let names: Vec<String> = servers.keys().cloned().collect();
    let mut request = Map::new();
    request.insert(
        "subtype".to_owned(),
        Value::String("mcp_set_servers".to_owned()),
    );
    request.insert("servers".to_owned(), Value::Object(servers));
    match tokio::time::timeout(
        timeouts.mcp_registration,
        session.request(request, "mcp_set_servers"),
    )
    .await
    {
        Err(_) => Err(ClaudeQueryOpenError::McpRegistrationTimeout(
            ClaudeStartupPhase::SetMcpServers,
        )),
        Ok(Ok(response)) => match response.get("errors") {
            Some(Value::Object(errors)) => Ok(errors.keys().cloned().collect()),
            _ => Err(ClaudeQueryOpenError::Options(
                "mcp_set_servers answered without errors".to_owned(),
            )),
        },
        Ok(Err(ClaudeSessionError::ControlRequest(_))) => Ok(names),
        Ok(Err(error)) => Err(ClaudeQueryOpenError::Session(error)),
    }
}

/// [`open_claude_query_with`] through the P66 supervisor.
pub async fn open_claude_query(
    input: &ClaudeQueryOpenInput,
    on_startup_phase: Option<&OnStartupPhase>,
    ownership: Option<&dyn ProcessOwnership>,
    poll: &ClaudeDescendantPoll,
) -> Result<ClaudeQueryOpened<ClaudeProcess>, ClaudeQueryOpenError> {
    open_claude_query_with(
        input,
        ClaudeQueryTimeouts::default(),
        on_startup_phase,
        |options| ClaudeProcess::spawn(options, ownership, poll),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
#[path = "claude_query_runner_tests.rs"]
mod tests;
