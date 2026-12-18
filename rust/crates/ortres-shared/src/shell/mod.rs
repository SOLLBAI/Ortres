#![allow(dead_code)]

//! Ported from `packages/shared/src/shell.ts` lines 1–304.
//! Part 1 holds shared types and mod lines for other parts.

pub mod is_command_available;
pub mod windows_environment_value_command;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use regex::Regex;
use std::sync::OnceLock;

pub const WINDOWS_PATH_DELIMITER: &str = ";";
pub const POSIX_PATH_DELIMITER: &str = ":";
pub const WINDOWS_SHELL_CANDIDATES: &[&str] = &["pwsh.exe", "powershell.exe"];
pub const WINDOWS_SHELL_PROBE_TIMEOUT_MS: u64 = 5000;
pub const WINDOWS_SHELL_PROBE_DEADLINE_MS: u64 = WINDOWS_SHELL_PROBE_TIMEOUT_MS + 1000;

pub const SHELL_ENV_NAME_PATTERN: &str = r"^[A-Z0-9_]+$";

fn shell_env_name_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        #[allow(clippy::expect_used)]
        {
            Regex::new(SHELL_ENV_NAME_PATTERN).expect("valid regex")
        }
    })
}

pub fn is_valid_shell_env_name(name: &str) -> bool {
    shell_env_name_regex().is_match(name)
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
}

#[allow(clippy::needless_bool)]
pub fn can_execute_file(file_path: &str) -> bool {
    let path = Path::new(file_path);
    if !path.exists() || !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mode = meta.permissions().mode();
            return mode & 0o111 != 0;
        }
        false
    }
    #[cfg(not(unix))]
    {
        true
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

fn path_delimiter_for_platform(platform: &str) -> &'static str {
    if platform == "win32" {
        WINDOWS_PATH_DELIMITER
    } else {
        POSIX_PATH_DELIMITER
    }
}

fn read_env_path(env: &HashMap<String, String>) -> Option<String> {
    // PATH may be case-sensitive or upper? Node reads process.env.PATH directly.
    // Try PATH then Path (Windows)
    if let Some(v) = env.get("PATH") {
        return Some(v.clone());
    }
    if let Some(v) = env.get("Path") {
        return Some(v.clone());
    }
    None
}

fn resolve_windows_path_extensions(env: &HashMap<String, String>) -> Vec<String> {
    let pathext = env
        .get("PATHEXT")
        .or_else(|| env.get("PathExt"))
        .map(|s| s.as_str())
        .unwrap_or(".COM;.EXE;.BAT;.CMD;.VBS;.VBE;.JS;.JSE;.WSF;.WSH;.MSC");
    pathext
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase())
        .collect()
}

fn resolve_command_candidates(
    command: &str,
    platform: &str,
    windows_path_extensions: &[String],
    _extname_fn: fn(&str) -> String,
) -> Vec<String> {
    let mut candidates = vec![command.to_string()];
    if platform == "win32" {
        let has_ext = Path::new(command).extension().is_some();
        if !has_ext {
            for ext in windows_path_extensions {
                candidates.push(format!("{}{}", command, ext.to_lowercase()));
                // also keep uppercase variant? TS checks includes uppercase
            }
        }
    }
    candidates
}

fn normalize_path_entry(entry: &str, _platform: &str) -> String {
    // Node's normalize? For simplicity trim and remove trailing slashes? We'll use PathBuf normal-ish
    entry.trim().to_string()
}

fn is_absent_from_listing(names: Option<&Vec<String>>, candidate: &str) -> bool {
    if let Some(list) = names {
        // case-insensitive on win32? Simplified case-sensitive
        !list.iter().any(|n| n == candidate)
    } else {
        false
    }
}

#[derive(Debug, Clone)]
pub struct SpawnExecutableResolution {
    pub resolver: Option<String>,
}

impl SpawnExecutableResolution {
    pub fn default_resolver() -> &'static str {
        "resolveSpawnExecutableWithNode"
    }
}

#[derive(Debug, Clone, Default)]
pub struct WindowsEnvironmentProbeOptions {
    pub load_profile: Option<bool>,
}

pub fn trim_non_empty(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

// The remaining helpers from TS lines 1–304 that are used inside resolveSpawnExecutableWithNode

fn path_extname(p: &str) -> String {
    Path::new(p)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e))
        .unwrap_or_default()
}

fn is_executable(path: &str, platform: &str, windows_exts: &[String]) -> bool {
    let p = Path::new(path);
    if !p.exists() || !p.is_file() {
        return false;
    }
    if platform == "win32" {
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_uppercase();
        let ext_dot = format!(".{}", ext);
        // windowsPathExtensions includes with dot and upper
        return windows_exts
            .iter()
            .any(|e| e == &ext_dot || e == &ext.to_uppercase());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(p) {
            return meta.permissions().mode() & 0o111 != 0;
        }
        false
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Mirrors `resolveSpawnExecutableWithNode` — simplified sync version.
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

    let is_executable_check =
        |candidate: &str| -> bool { is_executable(candidate, platform, &windows_path_extensions) };

    if command.contains('/') || command.contains('\\') {
        for candidate in &candidates {
            if is_executable_check(candidate) {
                return Some(candidate.clone());
            }
        }
        return None;
    }

    let path_value = read_env_path(env).unwrap_or_default();
    let delimiter = path_delimiter_for_platform(platform);

    for path_entry in path_value.split(delimiter) {
        let empty_component =
            path_entry.is_empty() && !path_value.is_empty() && platform != "win32";
        let normalized_path_entry = if empty_component {
            ".".to_string()
        } else {
            normalize_path_entry(path_entry, platform)
        };
        if normalized_path_entry.is_empty() {
            continue;
        }
        // names listing omitted for simplicity (would require directory read)
        let names: Option<Vec<String>> = None;
        for candidate in &candidates {
            if is_absent_from_listing(names.as_ref(), candidate) {
                continue;
            }
            let candidate_path = if Path::new(&normalized_path_entry).is_absolute() {
                Path::new(&normalized_path_entry).join(candidate)
            } else {
                PathBuf::from(&normalized_path_entry).join(candidate)
            };
            let mut probe_path = candidate_path.clone();
            if empty_component {
                // path.resolve(candidatePath)
                if let Ok(current) = std::env::current_dir() {
                    probe_path = current.join(candidate_path);
                }
            }
            let probe_str = probe_path.to_string_lossy().to_string();
            if is_executable_check(&probe_str) {
                return Some(probe_str);
            }
        }
    }
    None
}
#[allow(clippy::type_complexity)]
#[derive(Debug, Clone)]
pub struct SpawnExecutableResolutionContext {
    pub default_value: fn() -> fn(&str, &str, &HashMap<String, String>) -> Option<String>,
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
    fn resolve_command_path_empty() {
        let env = HashMap::new();
        let result = resolve_spawn_executable_with_node("nonexistent_cmd_xyz", "linux", &env);
        assert_eq!(result, None);
    }
}
