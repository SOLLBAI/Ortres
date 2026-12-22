#![allow(dead_code)]

//! Ported from `packages/shared/src/shell.ts` lines 927-1236.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use regex::Regex;

use super::command_resolution_cache_max_entries::{
    cache_command_resolution, cache_get, find_on_path, lock, path_extname, path_search_cwd,
    resolve_command_candidates, resolve_path_environment_variable, resolve_windows_path_extensions,
    spawn_resolver_cache_id,
};
use super::{
    COMMAND_RESOLUTION_CACHE, COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR, CommandAvailabilityOptions,
    CommandResolutionCache, ResolvedSpawnCommand, SpawnExecutableResolution,
    SpawnExecutableResolver, escape_windows_shell_arg, monotonic_time_nanos, process_environment,
};
use crate::host_process;
use crate::js_text::js_trim;

const GIT_FOR_WINDOWS_BUILDS: [&str; 4] = ["ucrt64", "clangarm64", "mingw64", "mingw32"];

fn win32_basename(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(index) => trimmed[index + 1..].to_owned(),
        None => trimmed.to_owned(),
    }
}

fn win32_dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return ".".to_owned();
    }
    match trimmed.rfind(['\\', '/']) {
        Some(index) => {
            let parent = &trimmed[..index];
            if parent.is_empty() {
                "\\".to_owned()
            } else if parent.len() == 2 && parent.as_bytes()[1] == b':' {
                format!("{parent}\\")
            } else {
                parent.to_owned()
            }
        }
        None => ".".to_owned(),
    }
}

fn win32_join(parts: &[&str]) -> String {
    let mut joined = String::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            let joined_ends = joined.ends_with('\\') || joined.ends_with('/');
            let part_starts = part.starts_with('\\') || part.starts_with('/');
            if joined_ends && part_starts {
                joined.push_str(part.trim_start_matches(['\\', '/']));
                continue;
            }
            if !joined_ends && !part_starts {
                joined.push('\\');
            }
        }
        joined.push_str(part);
    }
    joined.replace('/', "\\")
}

fn win32_extname(path: &str) -> String {
    let base = win32_basename(path);
    match base.rfind('.') {
        Some(index) if index > 0 => base[index..].to_owned(),
        _ => String::new(),
    }
}

fn is_file_sync(file_path: &str) -> bool {
    std::fs::metadata(file_path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

pub fn prefer_git_for_windows_binary(
    executable: &str,
    env: &HashMap<String, String>,
    is_file: Option<&dyn Fn(&str) -> bool>,
) -> String {
    if env.get("MSYSTEM").is_some_and(|value| !value.is_empty()) {
        return executable.to_owned();
    }
    if win32_basename(executable).to_lowercase() != "git.exe" {
        return executable.to_owned();
    }
    let launcher_directory = win32_dirname(executable);
    let launcher_folder = win32_basename(&launcher_directory).to_lowercase();
    if launcher_folder != "cmd" && launcher_folder != "bin" {
        return executable.to_owned();
    }
    let install_root = win32_dirname(&launcher_directory);
    let default_is_file: &dyn Fn(&str) -> bool = &is_file_sync;
    let is_file = is_file.unwrap_or(default_is_file);
    for build in GIT_FOR_WINDOWS_BUILDS {
        let candidate = win32_join(&[install_root.as_str(), build, "bin", "git.exe"]);
        if is_file(&candidate) {
            return candidate;
        }
    }
    executable.to_owned()
}

pub fn git_for_windows_bash(
    git_executable: &str,
    is_file: Option<&dyn Fn(&str) -> bool>,
) -> Option<String> {
    if win32_basename(git_executable).to_lowercase() != "git.exe" {
        return None;
    }
    let launcher_root = win32_dirname(&win32_dirname(git_executable));
    let parent_root = win32_dirname(&launcher_root);
    let default_is_file: &dyn Fn(&str) -> bool = &is_file_sync;
    let is_file = is_file.unwrap_or(default_is_file);
    for root in [launcher_root, parent_root] {
        let candidate = win32_join(&[root.as_str(), "bin", "bash.exe"]);
        if is_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

const NPM_EXECUTABLE_SHIM_PREFIX: [&str; 8] = [
    "@ECHO off",
    "GOTO start",
    ":find_dp0",
    "SET dp0=%~dp0",
    "EXIT /b",
    ":start",
    "SETLOCAL",
    "CALL :find_dp0",
];
const NPM_EXECUTABLE_SHIM_RUN: &str = r#"/^"%dp0%\\([^"%]+\.exe)" +%\*$/"#;

fn read_file_sync_or_undefined(file_path: &str) -> Option<String> {
    std::fs::read_to_string(file_path).ok()
}

#[allow(clippy::type_complexity)]
pub fn npm_shim_executable(
    shim_path: &str,
    read_file: Option<&dyn Fn(&str) -> Option<String>>,
    is_file: Option<&dyn Fn(&str) -> bool>,
) -> Option<String> {
    if win32_extname(shim_path).to_lowercase() != ".cmd" {
        return None;
    }
    let default_read_file: &dyn Fn(&str) -> Option<String> = &read_file_sync_or_undefined;
    let read_file = read_file.unwrap_or(default_read_file);
    let default_is_file: &dyn Fn(&str) -> bool = &is_file_sync;
    let is_file = is_file.unwrap_or(default_is_file);

    let content = read_file(shim_path)?;
    let bytes = content.as_bytes();
    let mut raw_lines: Vec<&str> = Vec::new();
    let mut line_start = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            let line_end = if index > line_start && bytes[index - 1] == b'\r' {
                index - 1
            } else {
                index
            };
            raw_lines.push(&content[line_start..line_end]);
            line_start = index + 1;
        }
    }
    raw_lines.push(&content[line_start..]);
    let lines: Vec<&str> = raw_lines
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() != NPM_EXECUTABLE_SHIM_PREFIX.len() + 1 {
        return None;
    }
    if NPM_EXECUTABLE_SHIM_PREFIX
        .iter()
        .enumerate()
        .any(|(index, expected)| lines[index] != *expected)
    {
        return None;
    }
    let pattern = NPM_EXECUTABLE_SHIM_RUN
        .strip_prefix('/')
        .and_then(|pattern| pattern.strip_suffix('/'))
        .unwrap_or(NPM_EXECUTABLE_SHIM_RUN);
    let target = Regex::new(pattern)
        .ok()?
        .captures(lines.last()?)?
        .get(1)?
        .as_str()
        .to_owned();
    let shim_directory = win32_dirname(shim_path);
    let executable = win32_join(&[shim_directory.as_str(), target.as_str()]);
    if is_file(&executable) {
        Some(executable)
    } else {
        None
    }
}

pub type XcodeGitLocator = dyn Fn(&HashMap<String, String>) -> Option<String> + Send + Sync;

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with('\\')
        || (path.len() >= 3
            && path.as_bytes()[0].is_ascii_alphabetic()
            && path.as_bytes()[1] == b':'
            && (path.as_bytes()[2] == b'\\' || path.as_bytes()[2] == b'/'))
}

fn locate_xcode_git_with_xcrun(env: &HashMap<String, String>) -> Option<String> {
    let mut child = Command::new("/usr/bin/xcrun")
        .args(["--find", "git"])
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(5_000);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let located = js_trim(&stdout).to_owned();
    if is_absolute_path(&located) {
        Some(located)
    } else {
        None
    }
}

pub struct XcodeGitLocation;

impl XcodeGitLocation {
    pub fn default_value() -> fn(&HashMap<String, String>) -> Option<String> {
        locate_xcode_git_with_xcrun
    }
}

const MACOS_GIT_SHIM: &str = "/usr/bin/git";

#[derive(Debug, Clone, Default)]
pub struct SpawnCommandOptions {
    pub env: Option<HashMap<String, String>>,
    pub extend_env: Option<bool>,
    pub bypass_npm_shim: Option<bool>,
}

const CONSOLE_FREE_GIT_READS: [&str; 13] = [
    "rev-parse --git-path index",
    "rev-parse --git-common-dir",
    "rev-parse --show-toplevel",
    "rev-parse --git-common-dir --show-toplevel",
    "rev-parse --path-format=absolute --git-path index --git-common-dir --show-toplevel",
    "rev-parse --symbolic-full-name HEAD",
    "rev-parse --abbrev-ref --symbolic-full-name @{upstream}",
    "symbolic-ref --quiet HEAD",
    "symbolic-ref *",
    "remote",
    "remote get-url *",
    "remote get-url -- *",
    "config --get *",
];

pub fn runs_git_without_console(platform: &str, executable: &str, args: &[String]) -> bool {
    if platform != "win32" {
        return false;
    }
    let bin = win32_dirname(executable);
    let build = win32_basename(&win32_dirname(&bin)).to_lowercase();
    if win32_basename(executable).to_lowercase() != "git.exe"
        || win32_basename(&bin).to_lowercase() != "bin"
    {
        return false;
    }
    if !GIT_FOR_WINDOWS_BUILDS.contains(&build.as_str()) {
        return false;
    }
    let rest: &[String] = if args.first().is_some_and(|arg| arg.as_str() == "--git-dir")
        && args.get(1).is_some_and(|arg| !arg.starts_with('-'))
    {
        &args[2..]
    } else {
        args
    };
    CONSOLE_FREE_GIT_READS.iter().any(|form| {
        let parts: Vec<&str> = form.split(' ').collect();
        parts.len() == rest.len()
            && parts.iter().zip(rest).all(|(part, actual)| {
                *part == actual.as_str() || (*part == "*" && !actual.starts_with('-'))
            })
    })
}

/// `resolveCommandPaths`: matches for a bare command in PATH order, up to the first one `until`
/// accepts; not cached.
pub fn resolve_command_paths(
    command: &str,
    options: Option<&CommandAvailabilityOptions>,
    until: impl Fn(&str) -> bool,
) -> Vec<String> {
    let platform = host_process::platform();
    let env = options
        .and_then(|options| options.env.clone())
        .unwrap_or_else(process_environment);
    resolve_command_paths_for_platform(command, platform, &env, until)
}

/// `resolveCommandPaths` for an explicit platform and environment.
pub fn resolve_command_paths_for_platform(
    command: &str,
    platform: &str,
    env: &HashMap<String, String>,
    until: impl Fn(&str) -> bool,
) -> Vec<String> {
    let windows_path_extensions = if platform == "win32" {
        resolve_windows_path_extensions(env)
    } else {
        Vec::new()
    };
    let path_value = resolve_path_environment_variable(env);
    let cwd = path_search_cwd(&path_value, platform).flatten();
    find_on_path(
        &path_value,
        &resolve_command_candidates(command, platform, &windows_path_extensions, path_extname),
        platform,
        &windows_path_extensions,
        until,
        cwd.as_deref(),
    )
}

/// What `resolveSpawnCommand` reads from its context.
pub struct SpawnCommandHost<'a> {
    /// `HostProcess.Platform`.
    pub platform: &'a str,
    /// `HostProcess.Environment`.
    pub environment: &'a HashMap<String, String>,
    /// `SpawnExecutableResolution`.
    pub resolve_executable: &'a SpawnExecutableResolver,
    /// `XcodeGitLocation`.
    pub locate_xcode_git: &'a XcodeGitLocator,
    /// `CommandResolutionCache`.
    pub cache: &'a Mutex<CommandResolutionCache>,
    pub now_nanos: i128,
}

impl<'a> SpawnCommandHost<'a> {
    /// Finds git with `xcrun` and reads this process's clock.
    pub fn new(
        platform: &'a str,
        environment: &'a HashMap<String, String>,
        resolve_executable: &'a SpawnExecutableResolver,
        cache: &'a Mutex<CommandResolutionCache>,
    ) -> Self {
        Self {
            platform,
            environment,
            resolve_executable,
            locate_xcode_git: &locate_xcode_git_with_xcrun,
            cache,
            now_nanos: monotonic_time_nanos(),
        }
    }
}

/// An object's address stands in for its identity.
fn resolver_cache_id<T: ?Sized>(resolver: &T) -> String {
    spawn_resolver_cache_id(std::ptr::from_ref(resolver).cast::<()>().addr()).to_string()
}

fn cached_resolution(host: &SpawnCommandHost<'_>, cache_key: &str) -> Option<Option<String>> {
    cache_get(&lock(host.cache), cache_key)
        .filter(|entry| entry.expires_at_nanos > host.now_nanos)
        .map(|entry| entry.resolved_path.clone())
}

/// `resolveMacosGit`: skip the xcrun shim's per-spawn lookup only when git resolves to
/// /usr/bin/git. User-selected git on PATH still wins, children keep PATH, and lookup failures
/// use `git`.
fn resolve_macos_git(host: &SpawnCommandHost<'_>, env: &HashMap<String, String>) -> String {
    let resolve_executable = |command: &str| (host.resolve_executable)(command, "darwin", env);
    let path_value = resolve_path_environment_variable(env);
    let cwd = path_search_cwd(&path_value, "darwin");
    let mut key_parts = vec![
        "xcode-git".to_owned(),
        resolver_cache_id(host.resolve_executable),
        resolver_cache_id(host.locate_xcode_git),
        path_value.clone(),
        env.get("DEVELOPER_DIR").cloned().unwrap_or_default(),
    ];
    if let Some(cwd) = &cwd {
        key_parts.push(cwd.clone().unwrap_or_default());
    }
    let cache_key = key_parts.join(COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR);
    let unreadable_cwd = cwd == Some(None);
    let cached = if unreadable_cwd {
        None
    } else {
        cached_resolution(host, &cache_key)
    };
    match cached {
        Some(None) => return "git".to_owned(),
        // An Xcode update or removal deletes the binary; look again instead of failing the spawn.
        Some(Some(cached_path)) if resolve_executable(&cached_path).is_some() => {
            return cached_path;
        }
        _ => {}
    }
    let path_git = resolve_executable("git");
    let located = (path_git.as_deref() == Some(MACOS_GIT_SHIM))
        .then(|| (host.locate_xcode_git)(env))
        .flatten()
        .filter(|located| resolve_executable(located).is_some());
    let real_git = located.or_else(|| {
        // A match anchored to the cwd came through an empty PATH entry, which a child would search
        // again from its own cwd; launch the file that was checked instead of bare `git`.
        let anchored = ortres_paths::normalize_posix_path(&format!("{}/git", cwd.clone()??));
        path_git.filter(|path_git| *path_git == anchored)
    });
    // The cwd can move meanwhile; cache only what the key's cwd found.
    if !unreadable_cwd && path_search_cwd(&path_value, "darwin") == cwd {
        cache_command_resolution(
            &mut lock(host.cache),
            &cache_key,
            real_git.clone(),
            host.now_nanos,
        );
    }
    real_git.unwrap_or_else(|| "git".to_owned())
}

/// `resolveSpawnCommand` for this process.
pub fn resolve_spawn_command(
    command: &str,
    args: &[String],
    options: &SpawnCommandOptions,
) -> ResolvedSpawnCommand {
    let host = SpawnCommandHost {
        platform: host_process::platform(),
        environment: &process_environment(),
        resolve_executable: SpawnExecutableResolution::default_value(),
        locate_xcode_git: &locate_xcode_git_with_xcrun,
        cache: &COMMAND_RESOLUTION_CACHE,
        now_nanos: monotonic_time_nanos(),
    };
    resolve_spawn_command_on(&host, command, args, options)
}

/// `resolveSpawnCommand` for an explicit host.
pub fn resolve_spawn_command_on(
    host: &SpawnCommandHost<'_>,
    command: &str,
    args: &[String],
    options: &SpawnCommandOptions,
) -> ResolvedSpawnCommand {
    let direct = |command: String| ResolvedSpawnCommand {
        command,
        args: args.to_vec(),
        shell: false,
    };
    let is_macos_git = host.platform == "darwin" && command == "git";
    if host.platform != "win32" && !is_macos_git {
        return direct(command.to_owned());
    }
    let env = match &options.env {
        None => host.environment.clone(),
        Some(env) if options.extend_env == Some(true) => {
            let mut extended = host.environment.clone();
            extended.extend(env.clone());
            extended
        }
        Some(env) => env.clone(),
    };
    if is_macos_git {
        return direct(resolve_macos_git(host, &env));
    }
    // Cache successful PATH lookups. Explicit paths and misses stay uncached so
    // newly installed executables are discoverable immediately.
    let explicit_path = command.contains('/') || command.contains('\\');
    let has_msystem = env.get("MSYSTEM").is_some_and(|value| !value.is_empty());
    let cache_key = [
        "spawn",
        &resolver_cache_id(host.resolve_executable),
        host.platform,
        &resolve_path_environment_variable(&env),
        &resolve_windows_path_extensions(&env).join(";"),
        if has_msystem { "msystem" } else { "" },
        command,
    ]
    .join(COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR);
    let cached = if explicit_path {
        None
    } else {
        cached_resolution(host, &cache_key)
    };
    let resolved_executable = match cached {
        Some(resolved) => resolved,
        None => {
            let found = (host.resolve_executable)(command, host.platform, &env)
                .map(|found| prefer_git_for_windows_binary(&found, &env, None));
            if !explicit_path && found.is_some() {
                cache_command_resolution(
                    &mut lock(host.cache),
                    &cache_key,
                    found.clone(),
                    host.now_nanos,
                );
            }
            found
        }
    };
    let resolved_command = resolved_executable.unwrap_or_else(|| command.to_owned());
    let extension = win32_extname(&resolved_command).to_lowercase();
    if extension != ".cmd" && extension != ".bat" {
        return direct(resolved_command);
    }
    if options.bypass_npm_shim == Some(true)
        && let Some(executable) = npm_shim_executable(&resolved_command, None, None)
    {
        return direct(executable);
    }
    // Build the escaped command line without separate args to avoid Node DEP0190 with shell:true.
    ResolvedSpawnCommand {
        command: std::iter::once(&resolved_command)
            .chain(args)
            .map(|part| escape_windows_shell_arg(part))
            .collect::<Vec<_>>()
            .join(" "),
        args: Vec::new(),
        shell: true,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    fn files<'a>(paths: &'a [&'a str]) -> impl Fn(&str) -> bool + 'a {
        move |file_path: &str| paths.contains(&file_path)
    }

    fn env() -> HashMap<String, String> {
        HashMap::new()
    }

    const GIT: &str = r"C:\Program Files\Git\ucrt64\bin\git.exe";

    #[test]
    fn runs_git_without_console_rev_parse_git_path_index() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&["rev-parse", "--git-path", "index"])
        ));
    }

    #[test]
    fn runs_git_without_console_rev_parse_git_common_dir_show_toplevel() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&["rev-parse", "--git-common-dir", "--show-toplevel"])
        ));
    }

    #[test]
    fn runs_git_without_console_rev_parse_path_format_absolute() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "index",
                "--git-common-dir",
                "--show-toplevel",
            ])
        ));
    }

    #[test]
    fn runs_git_without_console_git_dir_symbolic_ref() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&[
                "--git-dir",
                r"C:\repo\.git",
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
            ])
        ));
    }

    #[test]
    fn runs_git_without_console_remote_get_url_dash() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&["remote", "get-url", "--", "origin"])
        ));
    }

    #[test]
    fn runs_git_without_console_config_get_branch() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&["config", "--get", "branch.main.pushRemote"])
        ));
    }

    #[test]
    fn runs_git_without_console_symbolic_ref_quiet_head() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&["symbolic-ref", "--quiet", "HEAD"])
        ));
    }

    #[test]
    fn runs_git_without_console_rev_parse_abbrev_ref_upstream() {
        assert!(runs_git_without_console(
            "win32",
            GIT,
            &args(&[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ])
        ));
    }

    #[test]
    fn runs_git_without_console_rev_parse_head_is_false() {
        assert!(!runs_git_without_console(
            "win32",
            GIT,
            &args(&["rev-parse", "HEAD"])
        ));
    }

    #[test]
    fn runs_git_without_console_symbolic_ref_extra_ref_is_false() {
        assert!(!runs_git_without_console(
            "win32",
            GIT,
            &args(&["symbolic-ref", "HEAD", "refs/heads/x"])
        ));
    }

    #[test]
    fn runs_git_without_console_symbolic_ref_dash_qd_is_false() {
        assert!(!runs_git_without_console(
            "win32",
            GIT,
            &args(&["symbolic-ref", "-qd", "refs/remotes/origin/HEAD"])
        ));
    }

    #[test]
    fn runs_git_without_console_config_get_edit_is_false() {
        assert!(!runs_git_without_console(
            "win32",
            GIT,
            &args(&["config", "--get", "--edit"])
        ));
    }

    #[test]
    fn runs_git_without_console_global_config_option_is_false() {
        assert!(!runs_git_without_console(
            "win32",
            GIT,
            &args(&["-c", "core.pager=x", "config", "--get", "user.name"])
        ));
    }

    #[test]
    fn keeps_console_for_cmd_git() {
        assert!(!runs_git_without_console(
            "win32",
            r"C:\Program Files\Git\cmd\git.exe",
            &args(&["rev-parse", "--show-toplevel"])
        ));
    }

    #[test]
    fn keeps_console_for_scoop_shim_git() {
        assert!(!runs_git_without_console(
            "win32",
            r"C:\Users\x\scoop\shims\git.exe",
            &args(&["rev-parse", "--show-toplevel"])
        ));
    }

    #[test]
    fn keeps_console_for_linux_git() {
        assert!(!runs_git_without_console(
            "linux",
            GIT,
            &args(&["rev-parse", "--show-toplevel"])
        ));
    }

    #[test]
    fn runs_the_git_exe_git_for_windows_launcher_would_start() {
        let is_file = files(&[
            r"C:\Program Files\Git\ucrt64\bin\git.exe",
            r"C:\Program Files\Git\mingw64\bin\git.exe",
        ]);
        assert_eq!(
            prefer_git_for_windows_binary(
                r"C:\Program Files\Git\cmd\git.EXE",
                &env(),
                Some(&is_file)
            ),
            r"C:\Program Files\Git\ucrt64\bin\git.exe"
        );
        let is_file = files(&[r"D:\PortableGit\mingw64\bin\git.exe"]);
        assert_eq!(
            prefer_git_for_windows_binary(r"D:\PortableGit\bin\git.exe", &env(), Some(&is_file)),
            r"D:\PortableGit\mingw64\bin\git.exe"
        );
        let is_file = files(&[r"C:\Program Files\Git\clangarm64\bin\git.exe"]);
        assert_eq!(
            prefer_git_for_windows_binary(
                r"C:\Program Files\Git\cmd\git.exe",
                &env(),
                Some(&is_file)
            ),
            r"C:\Program Files\Git\clangarm64\bin\git.exe"
        );
    }

    #[test]
    fn keeps_the_launcher_when_msystem_is_set() {
        let host_env = HashMap::from([("MSYSTEM".to_owned(), "MINGW64".to_owned())]);
        let is_file = files(&[r"C:\Program Files\Git\mingw64\bin\git.exe"]);
        assert_eq!(
            prefer_git_for_windows_binary(
                r"C:\Program Files\Git\cmd\git.exe",
                &host_env,
                Some(&is_file)
            ),
            r"C:\Program Files\Git\cmd\git.exe"
        );
    }

    #[test]
    fn leaves_other_gits_and_other_launchers_alone() {
        let everything = |_: &str| true;
        assert_eq!(
            prefer_git_for_windows_binary(
                r"C:\Users\me\scoop\shims\git.exe",
                &env(),
                Some(&everything)
            ),
            r"C:\Users\me\scoop\shims\git.exe"
        );
        assert_eq!(
            prefer_git_for_windows_binary(
                r"C:\Program Files\Git\cmd\gitk.exe",
                &env(),
                Some(&everything)
            ),
            r"C:\Program Files\Git\cmd\gitk.exe"
        );
    }

    #[test]
    fn finds_git_bash_from_cmd_git() {
        let bash = r"C:\Program Files\Git\bin\bash.exe";
        let is_bash = |file_path: &str| file_path == bash;
        assert_eq!(
            git_for_windows_bash(r"C:\Program Files\Git\cmd\git.exe", Some(&is_bash)),
            Some(bash.to_owned())
        );
    }

    #[test]
    fn finds_git_bash_from_bin_git() {
        let bash = r"C:\Program Files\Git\bin\bash.exe";
        let is_bash = |file_path: &str| file_path == bash;
        assert_eq!(
            git_for_windows_bash(r"C:\Program Files\Git\bin\git.exe", Some(&is_bash)),
            Some(bash.to_owned())
        );
    }

    #[test]
    fn finds_git_bash_from_mingw_git() {
        let bash = r"C:\Program Files\Git\bin\bash.exe";
        let is_bash = |file_path: &str| file_path == bash;
        assert_eq!(
            git_for_windows_bash(r"C:\Program Files\Git\mingw64\bin\git.exe", Some(&is_bash)),
            Some(bash.to_owned())
        );
    }

    #[test]
    fn finds_nothing_without_a_git_for_windows_bash() {
        let bash = r"C:\Program Files\Git\bin\bash.exe";
        let is_bash = |file_path: &str| file_path == bash;
        assert_eq!(
            git_for_windows_bash(r"C:\Users\me\scoop\shims\git.exe", Some(&is_bash)),
            None
        );
        let everything = |_: &str| true;
        assert_eq!(
            git_for_windows_bash(r"C:\Program Files\Git\cmd\gitk.exe", Some(&everything)),
            None
        );
    }

    const NPM_OPENCODE_SHIM: &str = concat!(
        "@ECHO off\r\n",
        "GOTO start\r\n",
        ":find_dp0\r\n",
        "SET dp0=%~dp0\r\n",
        "EXIT /b\r\n",
        ":start\r\n",
        "SETLOCAL\r\n",
        "CALL :find_dp0\r\n",
        "\"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\"   %*\r\n",
    );

    const SHIM_PATH: &str = r"C:\Users\me\AppData\Roaming\npm\opencode.cmd";
    const SHIM_EXECUTABLE: &str =
        r"C:\Users\me\AppData\Roaming\npm\node_modules\opencode-ai\bin\opencode.exe";

    #[test]
    fn npm_shim_finds_the_executable_the_shim_runs() {
        let read = |_: &str| Some(NPM_OPENCODE_SHIM.to_owned());
        let exists = |file_path: &str| file_path == SHIM_EXECUTABLE;
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&read), Some(&exists)),
            Some(SHIM_EXECUTABLE.to_owned())
        );
        let uppercase_shim = SHIM_PATH.replace(".cmd", ".CMD");
        assert_eq!(
            npm_shim_executable(&uppercase_shim, Some(&read), Some(&exists)),
            Some(SHIM_EXECUTABLE.to_owned())
        );
    }

    #[test]
    fn npm_shim_keeps_a_shim_that_does_more_than_run_the_executable() {
        let exists = |file_path: &str| file_path == SHIM_EXECUTABLE;
        let with_setting =
            NPM_OPENCODE_SHIM.replace("SETLOCAL", "SETLOCAL\r\nSET OPENCODE_CONFIG=C:\\x");
        let read = |_: &str| Some(with_setting.clone());
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&read), Some(&exists)),
            None
        );
        let node_script = NPM_OPENCODE_SHIM.replace(
            "\"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\"   %*",
            "\"%_prog%\"  \"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.js\" %*",
        );
        let read = |_: &str| Some(node_script.clone());
        let always_exists = |_: &str| true;
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&read), Some(&always_exists)),
            None
        );
    }

    #[test]
    fn npm_shim_keeps_a_shim_cmd_would_read_differently() {
        let always_exists = |_: &str| true;
        for suffix in ["\u{00a0}", "\t", " "] {
            let altered =
                NPM_OPENCODE_SHIM.replace("SET dp0=%~dp0", &format!("SET dp0=%~dp0{suffix}"));
            let read = |_: &str| Some(altered.clone());
            assert_eq!(
                npm_shim_executable(SHIM_PATH, Some(&read), Some(&always_exists)),
                None
            );
        }
        let non_breaking_separator =
            NPM_OPENCODE_SHIM.replace("opencode.exe\"   %*", "opencode.exe\"\u{00a0}%*");
        let read = |_: &str| Some(non_breaking_separator.clone());
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&read), Some(&always_exists)),
            None
        );
        let indented = NPM_OPENCODE_SHIM.replace("SETLOCAL", "  SETLOCAL");
        let read = |_: &str| Some(indented.clone());
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&read), Some(&always_exists)),
            None
        );
    }

    #[test]
    fn npm_shim_keeps_the_shim_when_its_executable_is_missing_or_it_is_not_a_cmd() {
        let read = |_: &str| Some(NPM_OPENCODE_SHIM.to_owned());
        let missing = |_: &str| false;
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&read), Some(&missing)),
            None
        );
        let unreadable = |_: &str| -> Option<String> { None };
        let always_exists = |_: &str| true;
        assert_eq!(
            npm_shim_executable(SHIM_PATH, Some(&unreadable), Some(&always_exists)),
            None
        );
        let bat_path = SHIM_PATH.replace(".cmd", ".bat");
        assert_eq!(
            npm_shim_executable(&bat_path, Some(&read), Some(&always_exists)),
            None
        );
    }

    fn map(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn with_env(entries: &[(&str, &str)]) -> SpawnCommandOptions {
        SpawnCommandOptions {
            env: Some(map(entries)),
            ..Default::default()
        }
    }

    const NO_XCODE: &XcodeGitLocator = &|_| None;
    const PATHEXT: (&str, &str) = ("PATHEXT", ".COM;.EXE;.BAT;.CMD");

    fn on(
        platform: &str,
        environment: &HashMap<String, String>,
        resolve_executable: &SpawnExecutableResolver,
        command: &str,
        args: &[String],
        options: &SpawnCommandOptions,
    ) -> ResolvedSpawnCommand {
        let host = SpawnCommandHost {
            platform,
            environment,
            resolve_executable,
            locate_xcode_git: NO_XCODE,
            cache: &Mutex::default(),
            now_nanos: 0,
        };
        resolve_spawn_command_on(&host, command, args, options)
    }

    #[test]
    fn preserves_path_and_pathext_order_and_discovers_executables_after_a_miss() {
        let directory = std::env::temp_dir().join(format!("t3-spawn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let (first, later) = (directory.join("first"), directory.join("later"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&later).unwrap();
        let text = |path: &std::path::Path| path.to_string_lossy().into_owned();
        let path = format!("{};{}", text(&first), text(&later));
        let options = with_env(&[("PATH", &path), ("PATHEXT", ".EXE;.CMD")]);
        let environment = env();
        let cache = Mutex::default();
        let host = SpawnCommandHost {
            platform: "win32",
            environment: &environment,
            resolve_executable: SpawnExecutableResolution::default_value(),
            locate_xcode_git: NO_XCODE,
            cache: &cache,
            now_nanos: 0,
        };
        let lookup = || resolve_spawn_command_on(&host, "tool", &args(&["status"]), &options);
        assert_eq!(lookup().command, "tool");
        std::fs::write(first.join("tool.CMD"), "").unwrap();
        std::fs::write(first.join("tool.EXE"), "").unwrap();
        std::fs::write(later.join("tool.EXE"), "").unwrap();
        let expected = ResolvedSpawnCommand {
            command: text(&first.join("tool.EXE")),
            args: args(&["status"]),
            shell: false,
        };
        assert_eq!(lookup(), expected);
        std::fs::remove_file(first.join("tool.EXE")).unwrap();
        assert_eq!(lookup().command, expected.command);
        assert_eq!(
            (SpawnExecutableResolution::default_value())(
                "tool",
                "win32",
                &map(&[("PATH", &path), ("PATHEXT", ".EXE;.CMD")])
            ),
            Some(text(&first.join("tool.CMD")))
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn runs_windows_executables_directly_without_a_shell() {
        let resolved = on(
            "win32",
            &env(),
            SpawnExecutableResolution::default_value(),
            "node.exe",
            &args(&["script.js", "hello & goodbye"]),
            &with_env(&[("PATH", ""), PATHEXT]),
        );
        assert_eq!(
            resolved,
            ResolvedSpawnCommand {
                command: "node.exe".to_owned(),
                args: args(&["script.js", "hello & goodbye"]),
                shell: false,
            }
        );
    }

    #[cfg(windows)]
    #[test]
    fn runs_the_executable_behind_an_npm_shim_directly_when_asked() {
        let prefix = std::env::temp_dir().join(format!("t3-npm-shim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&prefix);
        let shim = prefix.join("opencode.cmd");
        let executable = prefix.join(r"node_modules\opencode-ai\bin\opencode.exe");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(&executable, "").unwrap();
        std::fs::write(&shim, NPM_OPENCODE_SHIM).unwrap();
        let shim = shim.to_string_lossy().into_owned();
        let resolve = |bypass_npm_shim: bool| {
            on(
                "win32",
                &env(),
                &{
                    let shim = shim.clone();
                    move |_: &str, _: &str, _: &HashMap<String, String>| Some(shim.clone())
                },
                "opencode",
                &args(&["serve", "--port=4096"]),
                &SpawnCommandOptions {
                    bypass_npm_shim: Some(bypass_npm_shim),
                    ..with_env(&[("PATH", ""), PATHEXT])
                },
            )
        };
        assert_eq!(
            resolve(true),
            ResolvedSpawnCommand {
                command: executable.to_string_lossy().into_owned(),
                args: args(&["serve", "--port=4096"]),
                shell: false,
            }
        );
        assert!(resolve(false).shell);
        let _ = std::fs::remove_dir_all(&prefix);
    }

    #[test]
    fn builds_one_escaped_cmd_exe_line_for_windows_command_shims() {
        let resolved = on(
            "win32",
            &env(),
            &|_, _, _| Some(r"C:\Program Files\npm & tools\vp.cmd".to_owned()),
            "vp",
            &args(&[
                "run",
                "value & calc",
                "%PATH%",
                "quote\"value",
                "C:\\dir with space\\",
                "slash\\\"quote",
                "x|y<z>^",
            ]),
            &with_env(&[("PATH", ""), PATHEXT]),
        );
        assert_eq!(
            resolved,
            ResolvedSpawnCommand {
                command: [
                    r#"^"C:\Program^ Files\npm^ ^&^ tools\vp.cmd^""#,
                    r#"^"run^""#,
                    r#"^"value^ ^&^ calc^""#,
                    r#"^"^%PATH^%^""#,
                    r#"^"quote\^"value^""#,
                    r#"^"C:\dir^ with^ space\\^""#,
                    r#"^"slash\\\^"quote^""#,
                    r#"^"x^|y^<z^>^^^""#,
                ]
                .join(" "),
                args: Vec::new(),
                shell: true,
            }
        );
    }

    #[test]
    fn resolves_against_the_effective_environment_when_extending_host_env() {
        let seen = std::sync::Arc::new(Mutex::new(None));
        let recorded = seen.clone();
        on(
            "win32",
            &map(&[("PATH", r"C:\Users\tester\AppData\Roaming\npm"), PATHEXT]),
            &move |_: &str, _: &str, env: &HashMap<String, String>| {
                *recorded.lock().unwrap() = Some(env.clone());
                Some(r"C:\Users\tester\AppData\Roaming\npm\codex.cmd".to_owned())
            },
            "codex",
            &args(&["app-server"]),
            &SpawnCommandOptions {
                extend_env: Some(true),
                ..with_env(&[("CODEX_HOME", r"C:\Users\tester\.codex")])
            },
        );
        assert_eq!(
            seen.lock().unwrap().clone().unwrap(),
            map(&[
                ("PATH", r"C:\Users\tester\AppData\Roaming\npm"),
                PATHEXT,
                ("CODEX_HOME", r"C:\Users\tester\.codex"),
            ])
        );
    }

    #[test]
    fn does_not_fall_back_to_a_shell_for_unresolved_windows_commands() {
        let resolved = on(
            "win32",
            &env(),
            SpawnExecutableResolution::default_value(),
            "missing & calc",
            &args(&["unsafe & value"]),
            &with_env(&[("PATH", ""), PATHEXT]),
        );
        assert_eq!(
            resolved,
            ResolvedSpawnCommand {
                command: "missing & calc".to_owned(),
                args: args(&["unsafe & value"]),
                shell: false,
            }
        );
    }

    const XCODE_GIT: &str = "/Applications/Xcode.app/Contents/Developer/usr/bin/git";

    /// Files that exist, the git first on PATH, and what `xcrun --find git` prints.
    struct MacosGit {
        files: Mutex<Vec<String>>,
        git_on_path: String,
        xcrun_git: Mutex<Option<String>>,
        xcrun_calls: std::sync::atomic::AtomicUsize,
        cache: Mutex<CommandResolutionCache>,
    }

    impl MacosGit {
        fn new(git_on_path: &str, xcrun_git: Option<&str>) -> std::sync::Arc<Self> {
            let files = [Some(git_on_path), xcrun_git].into_iter().flatten();
            std::sync::Arc::new(Self {
                files: Mutex::new(files.map(str::to_owned).collect()),
                git_on_path: git_on_path.to_owned(),
                xcrun_git: Mutex::new(xcrun_git.map(str::to_owned)),
                xcrun_calls: 0.into(),
                cache: Mutex::default(),
            })
        }

        /// `count` lookups that share one resolver, as one `setup` does.
        fn resolve(
            self: &std::sync::Arc<Self>,
            platform: &str,
            between: impl Fn(usize),
            count: usize,
        ) -> Vec<String> {
            let state = self.clone();
            let resolve_executable = move |command: &str, _: &str, _: &HashMap<String, String>| {
                if command == "git" {
                    return Some(state.git_on_path.clone());
                }
                let exists = state
                    .files
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|file| file == command);
                exists.then(|| command.to_owned())
            };
            let state = self.clone();
            let locate_xcode_git = move |_: &HashMap<String, String>| {
                state
                    .xcrun_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                state.xcrun_git.lock().unwrap().clone()
            };
            (0..count)
                .map(|index| {
                    between(index);
                    let host = SpawnCommandHost {
                        platform,
                        environment: &env(),
                        resolve_executable: &resolve_executable,
                        locate_xcode_git: &locate_xcode_git,
                        cache: &self.cache,
                        now_nanos: 0,
                    };
                    let options = with_env(&[("PATH", "/fake/bin")]);
                    resolve_spawn_command_on(&host, "git", &args(&["status"]), &options).command
                })
                .collect()
        }

        fn calls(&self) -> usize {
            self.xcrun_calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[test]
    fn runs_the_git_behind_the_xcrun_shim_and_looks_it_up_once() {
        let git = MacosGit::new("/usr/bin/git", Some(XCODE_GIT));
        assert_eq!(git.resolve("darwin", |_| {}, 2), [XCODE_GIT, XCODE_GIT]);
        assert_eq!(git.calls(), 1);
    }

    #[test]
    fn keeps_git_when_path_has_another_git_or_the_host_is_not_macos() {
        let homebrew = MacosGit::new("/opt/homebrew/bin/git", Some(XCODE_GIT));
        assert_eq!(homebrew.resolve("darwin", |_| {}, 1), ["git"]);
        assert_eq!(homebrew.calls(), 0);
        let linux = MacosGit::new("/usr/bin/git", Some(XCODE_GIT));
        assert_eq!(linux.resolve("linux", |_| {}, 1), ["git"]);
    }

    #[test]
    fn keeps_git_when_xcrun_fails_or_names_a_missing_file() {
        let failed = MacosGit::new("/usr/bin/git", None);
        assert_eq!(failed.resolve("darwin", |_| {}, 1), ["git"]);
        let missing = MacosGit::new("/usr/bin/git", Some(XCODE_GIT));
        missing
            .files
            .lock()
            .unwrap()
            .retain(|file| file != XCODE_GIT);
        assert_eq!(missing.resolve("darwin", |_| {}, 1), ["git"]);
    }

    #[test]
    fn looks_again_when_the_resolved_git_disappears() {
        let beta_git = "/Applications/Xcode-beta.app/Contents/Developer/usr/bin/git";
        let git = MacosGit::new("/usr/bin/git", Some(XCODE_GIT));
        let replace = |index: usize| {
            if index == 1 {
                *git.files.lock().unwrap() = vec![beta_git.to_owned()];
                *git.xcrun_git.lock().unwrap() = Some(beta_git.to_owned());
            }
        };
        assert_eq!(git.resolve("darwin", replace, 2), [XCODE_GIT, beta_git]);
        assert_eq!(git.calls(), 2);
    }

    #[test]
    fn lists_every_path_match_up_to_the_accepted_one() {
        let directory = std::env::temp_dir().join(format!("t3-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let mut tools = Vec::new();
        for folder in ["a", "b", "c"] {
            let tool = directory.join(folder).join("tool.EXE");
            std::fs::create_dir_all(tool.parent().unwrap()).unwrap();
            std::fs::write(&tool, "").unwrap();
            tools.push(tool.to_string_lossy().into_owned());
        }
        let path = ["a", "b", "c"]
            .map(|folder| directory.join(folder).to_string_lossy().into_owned())
            .join(";");
        let env = map(&[("PATH", &path), ("PATHEXT", ".EXE")]);
        let find = |until: &dyn Fn(&str) -> bool| {
            resolve_command_paths_for_platform("tool", "win32", &env, until)
        };
        assert_eq!(find(&|_| false), tools);
        assert_eq!(find(&|found| found == tools[1]), tools[..2]);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
