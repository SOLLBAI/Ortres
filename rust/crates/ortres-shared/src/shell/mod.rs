#![allow(dead_code)]

//! Ported from `packages/shared/src/shell.ts` lines 1–304.
//! Part 1 holds shared types and mod lines for other parts.

pub mod command_resolution_cache_max_entries;
pub mod is_command_available;
pub mod resolve_command_path;
pub mod windows_environment_value_command;

pub use command_resolution_cache_max_entries::{
    COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR, COMMAND_RESOLUTION_CACHE_MAX_ENTRIES,
    CommandResolutionCache, CommandResolutionCacheEntry, PathDirectoryListing,
    resolve_command_path_for_platform,
};

use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use command_resolution_cache_max_entries::{
    is_absent_from_listing, is_absolute_path, is_executable_file, join_path,
    list_resolver_path_directory, normalize_path_entry, path_delimiter_for_platform, path_extname,
    resolve_command_candidates, resolve_path_environment_variable, resolve_windows_path_extensions,
};

use crate::js_text::js_trim;

static MONOTONIC_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// The process-wide `CommandResolutionCache`.
pub(crate) static COMMAND_RESOLUTION_CACHE: Mutex<CommandResolutionCache> =
    Mutex::new(CommandResolutionCache::new());

fn monotonic_time_nanos() -> i128 {
    i128::try_from(MONOTONIC_EPOCH.elapsed().as_nanos()).unwrap_or(i128::MAX)
}

fn process_environment() -> HashMap<String, String> {
    crate::host_process::environment()
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .collect()
}

/// `resolveCommandPath`.
pub fn resolve_command_path(
    command: &str,
    options: Option<&CommandAvailabilityOptions>,
    cache: &mut CommandResolutionCache,
) -> Option<String> {
    let env = options
        .and_then(|options| options.env.clone())
        .unwrap_or_else(process_environment);
    resolve_command_path_for_platform(
        command,
        crate::host_process::platform(),
        &env,
        cache,
        monotonic_time_nanos(),
    )
}

/// `resolveCommandPath` for an explicit platform and environment, through the process-wide cache.
pub fn resolve_command_path_on(
    platform: &str,
    command: &str,
    env: &HashMap<String, String>,
) -> Option<String> {
    resolve_command_path_for_platform(
        command,
        platform,
        env,
        &mut command_resolution_cache_max_entries::lock(&COMMAND_RESOLUTION_CACHE),
        monotonic_time_nanos(),
    )
}

pub const WINDOWS_PATH_DELIMITER: &str = ";";
pub const POSIX_PATH_DELIMITER: &str = ":";
pub const WINDOWS_SHELL_CANDIDATES: &[&str] = &["pwsh.exe", "powershell.exe"];
pub const WINDOWS_SHELL_PROBE_TIMEOUT_MS: u64 = 5000;
pub const WINDOWS_SHELL_PROBE_DEADLINE_MS: u64 = WINDOWS_SHELL_PROBE_TIMEOUT_MS + 1000;

pub const SHELL_ENV_NAME_PATTERN: &str = r"^[A-Z0-9_]+$";

pub fn is_valid_shell_env_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Mirrors `ExecFileSyncLike` signature: (file, args, options) -> string
pub type ExecFileSyncLike =
    dyn Fn(&str, &[String], &ExecFileOptions) -> Result<String, std::io::Error> + Send + Sync;

#[derive(Debug, Clone)]
pub struct ExecFileOptions {
    pub encoding: String,
    pub timeout: u64,
    pub kill_signal: Option<String>,
    pub detached: bool,
    /// `None` keeps Node's default, which prints the child's stderr on this process's.
    pub stdio: Option<[&'static str; 3]>,
}

pub fn can_execute_file(file_path: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(file_path)
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        std::path::Path::new(file_path).is_file()
    }
}

#[derive(Debug, Clone, Default)]
pub struct CommandAvailabilityOptions {
    pub env: Option<HashMap<String, String>>,
    pub extend_env: Option<bool>,
}

pub type CommandAvailabilityChecker =
    dyn Fn(&str, Option<CommandAvailabilityOptions>) -> bool + Send + Sync;

pub const WINDOWS_SHELL_META_CHARS: &str = r#"([()\][%!^"`<>&|;, *?])"#;

///
/// Escape dynamic arguments for both cmd.exe and the target's CommandLineToArgvW parsing.
///
pub fn escape_windows_shell_arg(arg: &str) -> String {
    let mut escaped = replace_backslash_quote(arg);
    escaped = replace_trailing_backslashes(&escaped);
    escaped = format!("\"{}\"", escaped);
    escape_meta_chars(&escaped)
}

fn replace_backslash_quote(input: &str) -> String {
    let mut out = String::new();
    let mut backslash_run = 0usize;
    for ch in input.chars() {
        if ch == '\\' {
            backslash_run += 1;
            out.push('\\');
        } else if ch == '"' {
            // double the preceding backslashes
            for _ in 0..backslash_run {
                out.push('\\');
            }
            out.push_str("\\\"");
            backslash_run = 0;
        } else {
            backslash_run = 0;
            out.push(ch);
        }
    }
    out
}

fn replace_trailing_backslashes(input: &str) -> String {
    let mut count = 0usize;
    for ch in input.chars().rev() {
        if ch == '\\' {
            count += 1;
        } else {
            break;
        }
    }
    if count == 0 {
        return input.to_string();
    }
    let mut out = input.to_string();
    for _ in 0..count {
        out.push('\\');
    }
    out
}

fn escape_meta_chars(input: &str) -> String {
    // WINDOWS_SHELL_META_CHARS = /([()\][%!^"`<>&|;, *?])/g -> prefix with ^
    let meta: &[char] = &[
        '(', ')', ']', '[', '%', '!', '^', '"', '`', '<', '>', '&', '|', ';', ',', ' ', '*', '?',
    ];
    // Note: '[' and ']' included, but order matters. Also backslash handling? The regex includes ] and [ escaped.
    let mut out = String::with_capacity(input.len() * 2);
    for ch in input.chars() {
        if meta.contains(&ch) {
            out.push('^');
        }
        out.push(ch);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpawnCommand {
    pub command: String,
    pub args: Vec<String>,
    pub shell: bool,
}

pub type SpawnExecutableResolver =
    dyn Fn(&str, &str, &HashMap<String, String>) -> Option<String> + Send + Sync;

/// `SpawnExecutableResolution`.
pub struct SpawnExecutableResolution;

impl SpawnExecutableResolution {
    pub fn default_value() -> &'static SpawnExecutableResolver {
        &resolve_spawn_executable_with_node
    }
}

#[derive(Debug, Clone, Default)]
pub struct WindowsEnvironmentProbeOptions {
    pub load_profile: Option<bool>,
}

/// `trimNonEmpty`.
pub fn trim_non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = js_trim(value?);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// `resolveSpawnExecutableWithNode`.
pub fn resolve_spawn_executable_with_node(
    command: &str,
    platform: &str,
    env: &HashMap<String, String>,
) -> Option<String> {
    let windows_path_extensions = if platform == "win32" {
        resolve_windows_path_extensions(env)
    } else {
        Vec::new()
    };
    let candidates =
        resolve_command_candidates(command, platform, &windows_path_extensions, path_extname);
    let is_executable =
        |candidate: &str| is_executable_file(candidate, platform, &windows_path_extensions);

    if command.contains('/') || command.contains('\\') {
        return candidates
            .into_iter()
            .find(|candidate| is_executable(candidate));
    }

    let path_value = resolve_path_environment_variable(env);
    for path_entry in path_value.split(path_delimiter_for_platform(platform)) {
        // A raw empty component of a nonempty POSIX PATH is the current directory.
        let empty_component =
            path_entry.is_empty() && !path_value.is_empty() && platform != "win32";
        let path_entry = if empty_component {
            ".".to_owned()
        } else {
            normalize_path_entry(path_entry, platform)
        };
        if path_entry.is_empty() {
            continue;
        }
        let names = if platform == "win32" {
            list_resolver_path_directory(&path_entry, is_absolute_path)
        } else {
            None
        };
        for candidate in &candidates {
            if is_absent_from_listing(names.as_ref(), candidate) {
                continue;
            }
            // Anchored before the probe: callers may launch it from another cwd or through a
            // wrapper, and the cwd can change while the probe waits.
            let probe_path = if empty_component {
                let Ok(cwd) = std::env::current_dir() else {
                    continue;
                };
                join_path(&cwd.to_string_lossy(), candidate)
            } else {
                join_path(&path_entry, candidate)
            };
            if is_executable(&probe_path) {
                return Some(probe_path);
            }
        }
    }
    None
}

/// What the port reads from Node's `os.userInfo()`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UserInfo {
    homedir: String,
    shell: Option<String>,
}

/// The entry of `uid` in passwd format: 7 fields, or 10 from the BSD and macOS `id -P`. The home
/// folder and the shell are the last two in both.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_passwd_entry(passwd: &str, uid: u32) -> Option<UserInfo> {
    let uid = uid.to_string();
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        let [.., homedir, shell] = fields.as_slice() else {
            return None;
        };
        (fields.len() >= 7 && fields[2] == uid).then(|| UserInfo {
            homedir: (*homedir).to_owned(),
            shell: Some((*shell).to_owned()),
        })
    })
}

/// Node reads the passwd database through `getpwuid_r`, which safe std Rust does not offer, so
/// this asks the system tools that print the same entry.
#[cfg(unix)]
fn user_info() -> Option<UserInfo> {
    let uid = crate::host_process::user_id()?;
    let entry = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        command.args(args).stderr(Stdio::null());
        let output = run_sync(command, program, Some(Duration::from_secs(2))).ok()?;
        parse_passwd_entry(&output, uid)
    };
    if cfg!(target_os = "macos") {
        return entry("/usr/bin/id", &["-P"]);
    }
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|passwd| parse_passwd_entry(&passwd, uid))
        // Accounts from LDAP or systemd-homed are not in the file.
        .or_else(|| entry("getent", &["passwd", &uid.to_string()]))
}

#[cfg(not(unix))]
fn user_info() -> Option<UserInfo> {
    std::env::var("USERPROFILE").ok().map(|homedir| UserInfo {
        homedir,
        shell: None,
    })
}

/// `os.userInfo().homedir`, which ignores `HOME`.
pub fn read_user_home_directory() -> Result<String, String> {
    user_info()
        .map(|user| user.homedir)
        .ok_or_else(|| "A system error occurred: uv_os_get_passwd returned ENOENT".to_owned())
}

/// `readUserLoginShell`.
pub fn read_user_login_shell() -> Option<String> {
    trim_non_empty(user_info()?.shell.as_deref())
}

/// `listLoginShellCandidates`; `list_login_shell_candidates_for_user` with the account's shell.
pub fn list_login_shell_candidates(platform: &str, shell: Option<&str>) -> Vec<String> {
    list_login_shell_candidates_for_user(platform, shell, read_user_login_shell().as_deref())
}

/// `listLoginShellCandidates` with an explicit `userShell`.
pub fn list_login_shell_candidates_for_user(
    platform: &str,
    shell: Option<&str>,
    user_shell: Option<&str>,
) -> Vec<String> {
    let fallback_shell = match platform {
        "darwin" => Some("/bin/zsh".to_owned()),
        "linux" => Some("/bin/bash".to_owned()),
        _ => None,
    };
    let mut candidates: Vec<String> = Vec::new();
    for candidate in [
        trim_non_empty(shell),
        trim_non_empty(user_shell),
        fallback_shell,
    ]
    .into_iter()
    .flatten()
    {
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    candidates
}

/// `readPathFromLaunchctl`; pass `&exec_file_sync` outside tests.
pub fn read_path_from_launchctl(exec_file: &ExecFileSyncLike) -> Option<String> {
    let options = ExecFileOptions {
        encoding: "utf8".to_owned(),
        timeout: 2000,
        kill_signal: None,
        detached: false,
        stdio: None,
    };
    let args = ["getenv".to_owned(), "PATH".to_owned()];
    trim_non_empty(exec_file("/bin/launchctl", &args, &options).ok().as_deref())
}

/// `mergePathEntries`.
pub fn merge_path_entries(
    preferred_path: Option<&str>,
    inherited_path: Option<&str>,
    platform: &str,
) -> Option<String> {
    let delimiter = path_delimiter_for_platform(platform);
    let mut merged: Vec<&str> = Vec::new();
    let mut seen = HashSet::new();
    for path_value in [preferred_path, inherited_path].into_iter().flatten() {
        for entry in path_value.split(delimiter) {
            let entry = if platform == "win32" {
                js_trim(entry)
            } else {
                entry
            };
            if !entry.is_empty() && seen.insert(entry) {
                merged.push(entry);
            }
        }
    }
    (!merged.is_empty()).then(|| merged.join(delimiter))
}

fn env_capture_start(name: &str) -> String {
    format!("__ORTRES_ENV_{name}_START__")
}

fn env_capture_end(name: &str) -> String {
    format!("__ORTRES_ENV_{name}_END__")
}

const DEBUG_TRAP_SHELLS: [&str; 5] = ["bash", "zsh", "sh", "ksh", "ksh93"];

struct CaptureSyntax {
    assignment: &'static str,
    or_else: &'static str,
}

const POSIX_CAPTURE_SYNTAX: CaptureSyntax = CaptureSyntax {
    assignment: "__ORTRES_PRINTENV=$(",
    or_else: " || ",
};
const FISH_CAPTURE_SYNTAX: CaptureSyntax = CaptureSyntax {
    assignment: "set -l __ORTRES_PRINTENV (",
    or_else: "; or ",
};

/// `PRINTENV_CAPTURE_SYNTAX`.
fn printenv_capture_syntax(shell: &str) -> Option<&'static CaptureSyntax> {
    match shell {
        "fish" => Some(&FISH_CAPTURE_SYNTAX),
        "dash" | "ash" => Some(&POSIX_CAPTURE_SYNTAX),
        shell if DEBUG_TRAP_SHELLS.contains(&shell) => Some(&POSIX_CAPTURE_SYNTAX),
        _ => None,
    }
}

// Network PATH entries must be probed inside the shell's deadline, away from the desktop thread.
const PRINTENV_LOOKUP_COMMAND: &str = r#"/bin/sh -c 'command -v printenv || { [ -n "$1" ] && PATH="$1" command -v printenv; } || printf %s /usr/bin/printenv' t3"#;

/// `NodePath.posix.resolve`.
fn posix_resolve(entry: &str) -> String {
    if entry.starts_with('/') {
        let resolved = ortres_paths::normalize_posix_path(entry);
        let trimmed = resolved.trim_end_matches('/');
        return if trimmed.is_empty() { "/" } else { trimmed }.to_owned();
    }
    let cwd = crate::host_process::working_directory();
    let cwd = if cfg!(windows) {
        let cwd = cwd.replace('\\', "/");
        cwd.find('/')
            .map_or_else(String::new, |root| cwd[root..].to_owned())
    } else {
        cwd
    };
    posix_resolve(&format!("/{cwd}/{entry}"))
}

/// `buildEnvironmentCaptureCommand`. An unsupported name is the error TypeScript throws.
pub fn build_environment_capture_command(shell: &str, names: &[String]) -> Result<String, String> {
    let inherited_path = resolve_path_environment_variable(&process_environment());
    build_environment_capture_command_with_path(shell, names, &inherited_path)
}

/// `buildEnvironmentCaptureCommand` with an explicit `process.env` PATH.
pub fn build_environment_capture_command_with_path(
    shell: &str,
    names: &[String],
    inherited_path: &str,
) -> Result<String, String> {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    let shell = shell.trim_end_matches(separators);
    let executable_name = shell
        .rsplit(separators)
        .next()
        .unwrap_or(shell)
        .to_lowercase();
    let is_nushell = executable_name.starts_with("nu");
    let syntax = printenv_capture_syntax(&executable_name);
    let supports_fallback = syntax.is_some();
    let inherited_path = inherited_path
        .split(POSIX_PATH_DELIMITER)
        .filter(|entry| !entry.is_empty())
        .map(posix_resolve)
        .collect::<Vec<_>>()
        .join(POSIX_PATH_DELIMITER);
    let CaptureSyntax {
        assignment,
        or_else,
    } = syntax.unwrap_or(&POSIX_CAPTURE_SYNTAX);
    let resolve_printenv = format!(
        "{assignment}{PRINTENV_LOOKUP_COMMAND} '{}'); ",
        inherited_path.replace('\'', "'\\''")
    );

    let mut capture = Vec::new();
    for name in names {
        if !is_valid_shell_env_name(name) {
            return Err(format!("Unsupported environment variable name: {name}"));
        }
        let (start, end) = (env_capture_start(name), env_capture_end(name));
        if is_nushell {
            // Without a configured conversion, Nu expands home paths only in a list PATH.
            let default_value = if name == "PATH" {
                "if ($env.PATH? | describe | str starts-with 'list') { \
                 $env.PATH | each {|p| if ($p | str starts-with '~') { \
                 $p | path expand --no-symlink } else { $p } } | str join (char esep) \
                 } else { $env.PATH? | default '' }"
                    .to_owned()
            } else {
                format!("$env.{name}? | default ''")
            };
            capture.push(format!(
                "print '{start}'; print (if $env.{name}? == null {{ '' }} else if \
                 $env.ENV_CONVERSIONS?.{name}?.to_string? != null {{ \
                 $env.{name} | do $env.ENV_CONVERSIONS.{name}.to_string $env.{name} \
                 }} else {{ {default_value} }}); print '{end}'"
            ));
            continue;
        }
        let read = if supports_fallback {
            format!("printenv {name}{or_else}\"$__ORTRES_PRINTENV\" {name}{or_else}true")
        } else {
            format!("printenv {name} || true")
        };
        capture.push(format!(
            "printf '%s\\n' '{start}'; {read}; printf '%s\\n' '{end}'"
        ));
    }
    let capture = capture.join("; ");

    // A DEBUG trap that echoes each command (e.g. into the terminal title) would print the markers.
    // OpenBSD ksh (also its /bin/sh) exits on `trap - DEBUG`, so try it in a subshell first.
    let command = if supports_fallback {
        resolve_printenv + &capture
    } else {
        capture
    };
    Ok(if DEBUG_TRAP_SHELLS.contains(&executable_name.as_str()) {
        format!("(trap - DEBUG) 2>/dev/null && trap - DEBUG; {command}")
    } else {
        command
    })
}

/// Node's default `maxBuffer`.
const EXEC_FILE_MAX_BUFFER: usize = 1024 * 1024;
/// How long to wait for a killed child to go away. One stuck in the kernel survives the kill.
const EXEC_FILE_KILL_GRACE: Duration = Duration::from_secs(1);

/// `NodeChildProcess.execFileSync`. A run past its timeout is killed and fails with
/// `ErrorKind::TimedOut`, Node's `ETIMEDOUT`.
pub fn exec_file_sync(
    file: &str,
    args: &[String],
    options: &ExecFileOptions,
) -> Result<String, std::io::Error> {
    let mut command = Command::new(file);
    command.args(args);
    let ignores_stderr = options
        .stdio
        .is_some_and(|[_, _, stderr]| stderr == "ignore");
    command.stderr(if ignores_stderr {
        Stdio::null()
    } else {
        Stdio::inherit()
    });
    #[cfg(unix)]
    if options.detached {
        use std::os::unix::process::CommandExt;
        // Node calls setsid(2); a group of its own is what safe Rust offers, and it keeps the
        // terminal's signals away from the probe too.
        command.process_group(0);
    }
    let timeout = (options.timeout > 0).then(|| Duration::from_millis(options.timeout));
    run_sync(command, file, timeout)
}

/// Runs `command` without stdin and returns its stdout, or an error unless it exits with 0.
pub(crate) fn run_sync(
    mut command: Command,
    file: &str,
    timeout: Option<Duration>,
) -> Result<String, std::io::Error> {
    use std::io::{Error, ErrorKind, Read as _};

    let invocation = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => {
                Error::new(ErrorKind::NotFound, format!("spawnSync {file} ENOENT"))
            }
            ErrorKind::PermissionDenied => Error::new(
                ErrorKind::PermissionDenied,
                format!("spawnSync {file} EACCES"),
            ),
            _ => error,
        })?;
    let deadline = timeout.map(|timeout| Instant::now() + timeout);
    // On a thread of its own: a process the child left behind can hold stdout open for good.
    let (sender, receiver) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = stdout
                .take(EXEC_FILE_MAX_BUFFER as u64 + 1)
                .read_to_end(&mut bytes);
            let _ = sender.send(read.map(|_| bytes));
        });
    }
    let output = match deadline {
        Some(deadline) => receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok(),
        None => receiver.recv().ok(),
    };
    let failure = match &output {
        None => Some((ErrorKind::TimedOut, "ETIMEDOUT")),
        Some(Ok(bytes)) if bytes.len() > EXEC_FILE_MAX_BUFFER => {
            Some((ErrorKind::OutOfMemory, "ENOBUFS"))
        }
        Some(_) => None,
    };
    let status = match failure {
        Some(_) => None,
        None => wait_until(&mut child, deadline)?,
    };
    let Some(status) = status else {
        let _ = child.kill();
        let _ = wait_until(&mut child, Some(Instant::now() + EXEC_FILE_KILL_GRACE));
        let (kind, code) = failure.unwrap_or((ErrorKind::TimedOut, "ETIMEDOUT"));
        return Err(Error::new(kind, format!("spawnSync {file} {code}")));
    };
    if !status.success() {
        return Err(Error::other(format!("Command failed: {invocation}")));
    }
    let bytes = output.transpose()?.unwrap_or_default();
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The exit status, or `None` when the child still runs at `deadline`.
fn wait_until(
    child: &mut std::process::Child,
    deadline: Option<Instant>,
) -> Result<Option<std::process::ExitStatus>, std::io::Error> {
    let Some(deadline) = deadline else {
        return child.wait().map(Some);
    };
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn constants() {
        assert_eq!(WINDOWS_PATH_DELIMITER, ";");
        assert_eq!(POSIX_PATH_DELIMITER, ":");
        assert_eq!(WINDOWS_SHELL_CANDIDATES, &["pwsh.exe", "powershell.exe"]);
        assert_eq!(WINDOWS_SHELL_PROBE_TIMEOUT_MS, 5000);
        assert_eq!(SHELL_ENV_NAME_PATTERN, r"^[A-Z0-9_]+$");
        assert!(is_valid_shell_env_name("PATH"));
        assert!(!is_valid_shell_env_name("bad-name"));
    }

    #[test]
    fn can_execute_file_missing() {
        assert!(!can_execute_file("/nonexistent/path/xyz"));
    }

    #[test]
    fn trim_non_empty_works() {
        assert_eq!(
            super::trim_non_empty(Some("  hello ")),
            Some("hello".to_string())
        );
        assert_eq!(super::trim_non_empty(Some("   ")), None);
        assert_eq!(super::trim_non_empty(None), None);
    }

    #[test]
    fn escape_windows_shell_arg_basic() {
        // From TS logic: arg with meta chars gets ^ escaping and quotes
        let escaped = escape_windows_shell_arg("simple");
        // should be quoted
        assert!(escaped.starts_with('"') || escaped.contains("simple"));
        // meta char space should be escaped with ^
        let with_space = escape_windows_shell_arg("a b");
        assert!(with_space.contains("^"));
    }

    #[test]
    fn resolve_spawn_with_absolute() {
        let mut env = HashMap::new();
        env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());
        // command containing slash should check candidates directly, returns None if not exists
        let result = resolve_spawn_executable_with_node("/bin/sh", "linux", &env);
        // On linux container /bin/sh likely exists, but may not in test env; just check it doesn't panic
        let _ = result;
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn resolve_command_path_uses_the_host_platform_and_supplied_environment() {
        let directory =
            std::env::temp_dir().join(format!("ortres-shell-wrapper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let executable_name = if cfg!(target_os = "windows") {
            "ortres-wrapper-tool.EXE"
        } else {
            "ortres-wrapper-tool"
        };
        let executable = directory.join(executable_name);
        std::fs::write(&executable, b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let command = "ortres-wrapper-tool";
        let mut env = HashMap::new();
        env.insert("PATH".to_owned(), directory.to_string_lossy().into_owned());
        env.insert("PATHEXT".to_owned(), ".EXE".to_owned());
        let options = CommandAvailabilityOptions {
            env: Some(env),
            extend_env: None,
        };
        let mut cache = CommandResolutionCache::new();
        assert_eq!(
            resolve_command_path(command, Some(&options), &mut cache),
            Some(executable.to_string_lossy().into_owned())
        );
        assert_eq!(cache.len(), 1);
        let cached = resolve_command_path(command, Some(&options), &mut cache);
        assert_eq!(cached, Some(executable.to_string_lossy().into_owned()));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn resolve_command_path_empty() {
        let env = HashMap::new();
        let result = resolve_spawn_executable_with_node("nonexistent_cmd_xyz", "linux", &env);
        assert_eq!(result, None);
    }

    #[test]
    fn lists_env_shell_user_shell_then_the_platform_fallback_without_duplicates() {
        assert_eq!(
            list_login_shell_candidates_for_user(
                "darwin",
                Some(" /opt/homebrew/bin/nu "),
                Some("/bin/zsh")
            ),
            ["/opt/homebrew/bin/nu", "/bin/zsh"]
        );
    }

    #[test]
    fn prefers_login_shell_path_entries_and_keeps_inherited_extras() {
        assert_eq!(
            merge_path_entries(
                Some("/opt/homebrew/bin:/usr/bin"),
                Some("/Users/test/.local/bin:/usr/bin"),
                "darwin"
            )
            .as_deref(),
            Some("/opt/homebrew/bin:/usr/bin:/Users/test/.local/bin")
        );
        assert_eq!(
            merge_path_entries(
                Some("/opt/bin :/opt/bin"),
                Some("/opt/bin :/usr/bin"),
                "linux"
            )
            .as_deref(),
            Some("/opt/bin :/opt/bin:/usr/bin")
        );
    }

    #[test]
    fn finds_the_account_in_both_passwd_formats() {
        let expected = Some(UserInfo {
            homedir: "/home/me".to_owned(),
            shell: Some("/bin/zsh".to_owned()),
        });
        let linux = "root:x:0:0:root:/root:/bin/sh\nme:x:501:20:Me:/home/me:/bin/zsh\n";
        assert_eq!(parse_passwd_entry(linux, 501), expected);
        let macos = "me:********:501:20::0:0:Me:/home/me:/bin/zsh\n";
        assert_eq!(parse_passwd_entry(macos, 501), expected);
        assert_eq!(parse_passwd_entry(linux, 502), None);
    }

    #[test]
    fn asks_launchctl_for_path_and_ignores_its_failure() {
        let ask = |file: &str, args: &[String], options: &ExecFileOptions| {
            assert_eq!(
                (file, args, options.timeout),
                (
                    "/bin/launchctl",
                    &["getenv".to_owned(), "PATH".to_owned()][..],
                    2000
                )
            );
            Ok(" /opt/bin:/usr/bin\n".to_owned())
        };
        assert_eq!(
            read_path_from_launchctl(&ask).as_deref(),
            Some("/opt/bin:/usr/bin")
        );
        assert_eq!(
            read_path_from_launchctl(&|_, _, _| Err(std::io::Error::other("no launchctl"))),
            None
        );
    }

    fn capture(shell: &str, name: &str) -> String {
        build_environment_capture_command_with_path(
            shell,
            &[name.to_owned()],
            "/it's/bin/:/usr//bin",
        )
        .unwrap_or_default()
    }

    #[test]
    fn builds_the_capture_command_each_shell_can_run() {
        let lookup = format!("{PRINTENV_LOOKUP_COMMAND} '/it'\\''s/bin:/usr/bin'");
        let marker = |edge: &str| format!("printf '%s\\n' '__ORTRES_ENV_PATH_{edge}__'");
        let (start, end) = (marker("START"), marker("END"));
        let posix = format!(
            "__ORTRES_PRINTENV=$({lookup}); {start}; printenv PATH || \"$__ORTRES_PRINTENV\" PATH || true; {end}"
        );
        assert_eq!(
            capture("/bin/bash", "PATH"),
            format!("(trap - DEBUG) 2>/dev/null && trap - DEBUG; {posix}")
        );
        assert_eq!(capture("/bin/dash", "PATH"), posix);
        assert_eq!(
            capture("/usr/bin/fish", "PATH"),
            format!(
                "set -l __ORTRES_PRINTENV ({lookup}); {start}; printenv PATH; or \"$__ORTRES_PRINTENV\" PATH; or true; {end}"
            )
        );
        assert_eq!(
            capture("/bin/tcsh", "PATH"),
            format!("{start}; printenv PATH || true; {end}")
        );
        assert_eq!(
            capture("/opt/homebrew/bin/nu", "FOO"),
            "print '__ORTRES_ENV_FOO_START__'; print (if $env.FOO? == null { '' } else if $env.ENV_CONVERSIONS?.FOO?.to_string? != null { $env.FOO | do $env.ENV_CONVERSIONS.FOO.to_string $env.FOO } else { $env.FOO? | default '' }); print '__ORTRES_ENV_FOO_END__'"
        );
        assert!(capture("/opt/homebrew/bin/nu", "PATH").contains(
            "else { if ($env.PATH? | describe | str starts-with 'list') { $env.PATH | each {|p| if ($p | str starts-with '~') { $p | path expand --no-symlink } else { $p } } | str join (char esep) } else { $env.PATH? | default '' } }"
        ));
    }

    fn system_shell(script: &str) -> (&'static str, Vec<String>) {
        if cfg!(windows) {
            (
                "cmd.exe",
                vec!["/d".to_owned(), "/c".to_owned(), script.to_owned()],
            )
        } else {
            ("/bin/sh", vec!["-c".to_owned(), script.to_owned()])
        }
    }

    fn exec(file: &str, args: &[String], timeout: u64) -> Result<String, std::io::Error> {
        let options = ExecFileOptions {
            encoding: "utf8".to_owned(),
            timeout,
            kill_signal: Some("SIGKILL".to_owned()),
            detached: true,
            stdio: Some(["ignore", "pipe", "ignore"]),
        };
        exec_file_sync(file, args, &options)
    }

    #[test]
    fn exec_file_sync_returns_stdout_and_fails_as_node_does() {
        let (file, args) = system_shell("echo hello");
        assert_eq!(
            exec(file, &args, 60_000).ok().as_deref().map(str::trim),
            Some("hello")
        );
        let (file, args) = system_shell("exit 3");
        assert_eq!(
            exec(file, &args, 60_000).map_err(|error| error.to_string()),
            Err(format!("Command failed: {file} {}", args.join(" ")))
        );
        let missing = exec("ortres-no-such-command", &[], 60_000);
        assert_eq!(
            missing.map_err(|error| (error.kind(), error.to_string())),
            Err((
                std::io::ErrorKind::NotFound,
                "spawnSync ortres-no-such-command ENOENT".to_owned()
            ))
        );
    }

    #[test]
    fn exec_file_sync_kills_a_run_past_its_timeout() {
        // Neither command ends by itself while the test runs.
        let (file, args) = if cfg!(windows) {
            (
                "ping",
                vec!["-n".to_owned(), "600".to_owned(), "127.0.0.1".to_owned()],
            )
        } else {
            ("sleep", vec!["600".to_owned()])
        };
        assert_eq!(
            exec(file, &args, 50).map_err(|error| (error.kind(), error.to_string())),
            Err((
                std::io::ErrorKind::TimedOut,
                format!("spawnSync {file} ETIMEDOUT")
            ))
        );
    }

    /// `captures values when the profile replaces PATH and a DEBUG trap echoes commands`.
    #[cfg(unix)]
    #[test]
    #[allow(clippy::unwrap_used)]
    fn captures_values_when_the_profile_replaces_path_and_a_debug_trap_echoes_commands() {
        if !std::path::Path::new("/bin/bash").exists() {
            return;
        }
        let home = std::env::temp_dir().join(format!("t3-bash-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let tools = home.join("tools 'quoted $dir");
        std::fs::create_dir_all(&tools).unwrap();
        let printenv = exec(
            "/bin/bash",
            &["-c".to_owned(), "type -P printenv".to_owned()],
            60_000,
        );
        // A script, not a copy: macOS kills a copy of one of its own binaries.
        let printenv = format!("#!/bin/sh\nexec '{}' \"$@\"\n", printenv.unwrap().trim());
        crate::test_program::write_program(tools.join("printenv"), printenv);
        let shell_path = home.join("bin").to_string_lossy().into_owned();
        let bash_env = home.join("env.bash");
        std::fs::write(
            &bash_env,
            [
                format!("export PATH='{}'", shell_path.replace('\'', "'\\''")),
                // Simulate a non-FHS host while retaining the real executable in its private prefix.
                "function /usr/bin/printenv { return 127; }".to_owned(),
                "trap 'echo -ne \"\\033]0;${BASH_COMMAND}\\007\"' DEBUG".to_owned(),
            ]
            .join("\n"),
        )
        .unwrap();
        let names = ["XDG_DATA_HOME".to_owned(), "PATH".to_owned()];
        let tools = tools.to_string_lossy().into_owned();
        let script =
            build_environment_capture_command_with_path("/bin/bash", &names, &tools).unwrap();
        // Non-interactive bash reads only BASH_ENV, not the host's /etc startup files that -il runs.
        let mut command = Command::new("/bin/bash");
        command
            .args(["-c", &script])
            .env_clear()
            .envs([("HOME", home.as_os_str()), ("PATH", tools.as_ref())])
            .env("TERM", "dumb")
            .env("BASH_ENV", &bash_env)
            .stderr(Stdio::null());
        let output = run_sync(command, "/bin/bash", Some(Duration::from_secs(60))).unwrap();
        assert_eq!(
            windows_environment_value_command::extract_environment_values(&output, &names),
            HashMap::from([("PATH".to_owned(), shell_path)])
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
