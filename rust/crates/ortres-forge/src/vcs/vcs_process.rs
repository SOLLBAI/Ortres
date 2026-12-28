//! What every runner of Git shares from `apps/server/src/vcs/VcsProcess.ts`: the environment a Git
//! process gets, and how a failed one is told as a `VcsError`.

use std::ffi::OsString;
use std::sync::LazyLock;
use std::time::Duration;

use ortres_shared::host_process::repaired_environment;
use regex::Regex;
use serde_json::{Value, json};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(30_000);
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;
pub const VCS_PROCESS_CONCURRENCY: usize = 8;

/// Shown to users when a Git command fails because another process holds the index lock.
pub const GIT_INDEX_LOCKED_DETAIL: &str =
    "Git's index is locked. Wait for other Git operations to finish, then try again.";

/// Removed so git finds the repository from its working directory.
pub const REPOSITORY_SELECTORS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

/// A failing `gc --auto` reruns after every fetch and strands a full-size `tmp_pack_*` each time,
/// so frequent background Git calls could fill the disk.
pub const SERVER_GIT_CONFIG: &[(&str, &str)] = &[
    ("safe.bareRepository", "explicit"),
    ("maintenance.auto", "false"),
    ("gc.auto", "0"),
];

static LOCK_EXISTS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)unable to create [^\n]*\.lock['"]?: file exists"#).ok());
static FILE_VANISHED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:unable to stat|lstat\(|error: open\()[^\n]+: no such file or directory")
        .ok()
});
static INDEX_LOCKED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:\A|[\r\n])fatal: unable to create ['"][^\r\n]*[/\\]index\.lock['"]: file exists\.?(?:[\r\n]|\z)"#,
    )
    .ok()
});

pub(crate) fn is_match(pattern: &LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|regex| regex.is_match(text))
}

/// The environment this process hands to a child, with what Node repaired in it.
pub fn host_environment() -> Vec<(OsString, OsString)> {
    repaired_environment().merged(std::env::vars_os().collect())
}

/// `gitConfigEnv`: the variables that add one config entry after the inherited ones.
pub fn git_config_env(
    env: &[(OsString, OsString)],
    key: &str,
    value: &str,
    platform: &str,
) -> Vec<(OsString, OsString)> {
    let count_keys: Vec<&OsString> = env
        .iter()
        .map(|(name, _)| name)
        .filter(|name| {
            if platform == "win32" {
                name.to_string_lossy().to_uppercase() == "GIT_CONFIG_COUNT"
            } else {
                name.as_os_str() == "GIT_CONFIG_COUNT"
            }
        })
        .collect();
    let count_key = count_keys
        .last()
        .map_or_else(|| OsString::from("GIT_CONFIG_COUNT"), |key| (*key).clone());
    let inherited = env
        .iter()
        .find(|(name, _)| *name == count_key)
        .map(|(_, value)| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty());
    let count = match inherited {
        None => 0,
        Some(inherited) => {
            // Git's strtoul count syntax; leave an invalid count so Git reports it.
            let digits = inherited.trim_start_matches([' ', '\t', '\r', '\n', '\u{b}', '\u{c}']);
            let valid = match digits.strip_prefix('-') {
                Some(zeros) => !zeros.is_empty() && zeros.bytes().all(|byte| byte == b'0'),
                None => {
                    let digits = digits.strip_prefix('+').unwrap_or(digits);
                    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
                }
            };
            if !valid {
                return Vec::new();
            }
            digits.parse::<i64>().unwrap_or(i64::MAX - 1)
        }
    };
    let next = OsString::from((count + 1).to_string());
    let mut added: Vec<(OsString, OsString)> = count_keys
        .into_iter()
        .map(|name| (name.clone(), next.clone()))
        .collect();
    added.push((count_key, next));
    added.push((format!("GIT_CONFIG_KEY_{count}").into(), key.into()));
    added.push((format!("GIT_CONFIG_VALUE_{count}").into(), value.into()));
    added
}

/// The `message` of a `VcsProcess…Error`, which only its class knows. `None` for another tag.
pub fn error_message(tag: &str, error: &Value) -> Option<String> {
    let field = |name: &str| error[name].as_str().unwrap_or_default();
    let place = format!(
        "{}: {} ({})",
        field("operation"),
        field("command"),
        field("cwd")
    );
    Some(match tag {
        "VcsProcessSpawnError" => format!("VCS process failed to spawn in {place}"),
        "VcsProcessExitError" => format!(
            "VCS process failed in {place} exited with {} - {}",
            error["exitCode"],
            field("detail")
        ),
        "VcsProcessTimeoutError" => format!(
            "VCS process timed out in {place} after {}ms",
            error["timeoutMs"]
        ),
        "VcsProcessStdinWriteError" => format!(
            "VCS process failed to write {} bytes to stdin in {place}",
            error["stdinBytes"]
        ),
        "VcsProcessOutputReadError" => {
            format!("VCS process failed to read {} in {place}", field("stream"))
        }
        "VcsProcessOutputLimitError" => format!(
            "VCS process {} produced {} bytes in {place}, exceeding the {} byte limit",
            field("stream"),
            error["observedBytes"],
            error["maxBytes"]
        ),
        "VcsProcessMissingExitCodeError" => {
            format!("VCS process completed without an exit code in {place}")
        }
        _ => return None,
    })
}

/// Sets `added` in `env`, over what has the same name.
pub fn set_all(env: &mut Vec<(OsString, OsString)>, added: Vec<(OsString, OsString)>) {
    for (name, value) in added {
        env.retain(|(other, _)| *other != name);
        env.push((name, value));
    }
}

/// `unsetInheritedRepositoryEnv`.
fn without_repository_selectors(
    env: &[(OsString, OsString)],
    platform: &str,
) -> Vec<(OsString, OsString)> {
    env.iter()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            let name = if platform == "win32" {
                name.to_uppercase()
            } else {
                name.into_owned()
            };
            !REPOSITORY_SELECTORS.contains(&name.as_str())
        })
        .cloned()
        .collect()
}

/// The server's environment without inherited repository selectors, plus
/// `explicitBareRepositoryEnv`.
pub fn git_env(env: &[(OsString, OsString)], platform: &str) -> Vec<(OsString, OsString)> {
    let mut result = without_repository_selectors(env, platform);
    set_all(
        &mut result,
        git_config_env(env, "safe.bareRepository", "explicit", platform),
    );
    result
}

/// The environment of a Git process: `unsetInheritedRepositoryEnv`, the command's own variables,
/// then `serverGitConfigEnv`, which goes on after the config entries of both.
pub fn server_git_env(
    inherited: &[(OsString, OsString)],
    command_env: &[(&str, &str)],
    platform: &str,
) -> Vec<(OsString, OsString)> {
    let mut env = without_repository_selectors(inherited, platform);
    // Failures are read by English patterns; without LANG, macOS Git follows the system language.
    let mut added: Vec<(OsString, OsString)> = vec![("LANGUAGE".into(), "C".into())];
    added.extend(
        (command_env.iter()).map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    set_all(&mut env, added);
    for (key, value) in SERVER_GIT_CONFIG {
        let added = git_config_env(&env, key, value, platform);
        set_all(&mut env, added);
    }
    env
}

/// Trace output and deprecation warnings can precede Git's own message, so check every line.
pub fn has_stderr_line(stderr: &str, prefixes: &[&str]) -> bool {
    stderr
        .split('\n')
        .any(|line| prefixes.iter().any(|prefix| line.starts_with(prefix)))
}

/// `classifyNonZeroExit`. `command_kind` is what `classifyFailure` answered.
pub fn classify_non_zero_exit(stderr: &str, command_kind: Option<String>) -> String {
    let normalized = stderr.to_lowercase();
    let has = |texts: &[&str]| texts.iter().any(|text| normalized.contains(text));
    let kind = command_kind.as_deref();
    if kind == Some("authentication")
        || has(&[
            "authentication failed",
            "not logged in",
            "no oauth token",
            "unauthorized",
        ])
    {
        return "authentication".to_string();
    }
    if kind == Some("rate-limited")
        || has(&[
            "api rate limit",
            "rate limit exceeded",
            "secondary rate limit",
            "too many requests",
            "http 429",
        ])
    {
        return "rate-limited".to_string();
    }
    command_kind.unwrap_or_else(|| "command-failed".to_string())
}

/// `isTransientGitExit`.
pub fn is_transient_git_exit(stderr: &str) -> bool {
    is_match(&LOCK_EXISTS, stderr) || is_match(&FILE_VANISHED, stderr)
}

/// Whether another process holds the lock of an index.
pub fn is_index_locked(stderr: &str) -> bool {
    is_match(&INDEX_LOCKED, stderr)
}

/// `Schema.Defect` of an `Error`.
pub fn defect(message: &dyn std::fmt::Display) -> Value {
    json!({ "name": "Error", "message": message.to_string() })
}

/// A `VcsProcessErrorContext` as the error `tag`.
pub fn error_context(
    tag: &str,
    operation: &str,
    command: &str,
    cwd: &str,
    argument_count: usize,
) -> Value {
    json!({
        "_tag": tag,
        "operation": operation,
        "command": command,
        "cwd": cwd,
        "argumentCount": argument_count,
    })
}

/// The `VcsProcessExitError` of a command that ended with `code`. `context` is its
/// [`error_context`]. Paths and process output stay out of the error.
pub fn exit_error(
    context: Value,
    code: i32,
    stderr: &str,
    stderr_truncated: bool,
    command_kind: Option<String>,
    not_found_detail: Option<&str>,
) -> Value {
    let kind = classify_non_zero_exit(stderr, command_kind);
    let git = context["command"] == "git";
    let detail = match kind.as_str() {
        _ if git && is_index_locked(stderr) => GIT_INDEX_LOCKED_DETAIL,
        "authentication" => "Authentication failed.",
        "rate-limited" => "API rate limit exceeded.",
        "not-found" => not_found_detail.unwrap_or("VCS resource not found."),
        _ => "Process exited with a non-zero status.",
    };
    let mut error = context;
    error["exitCode"] = json!(code);
    error["detail"] = json!(detail);
    error["failureKind"] = json!(kind);
    if git && kind == "command-failed" && is_transient_git_exit(stderr) {
        error["retryable"] = json!(true);
    }
    error["stderrLength"] = json!(stderr.encode_utf16().count());
    error["stderrTruncated"] = json!(stderr_truncated);
    error
}
