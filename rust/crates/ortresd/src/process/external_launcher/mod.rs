#![allow(dead_code)]

//! Port of `apps/server/src/process/externalLauncher.ts` lines 1–319 (part 1 of 4).
//!
//! Shared launch types, patterns, env compaction, editor-args resolution, and
//! Windows launch helpers: `EditorLaunch`, `ProcessLaunch`,
//! `TargetPathAndPosition`, `WINDOWS_SHIM_UNSAFE_ARG_PATTERN`,
//! `TARGET_WITH_POSITION_PATTERN`, `POWERSHELL_ARGUMENTS_PREFIX`,
//! `WINDOWS_POWERSHELL_DETACHED`, `DETACHED_IGNORE_STDIO_OPTIONS`,
//! `compactEnv`, `BrowserLaunchEnvConfig`, `CommandLookupEnvConfig`,
//! `readBrowserLaunchEnv`, `readCommandLookupEnv`, `parseTargetPathAndPosition`,
//! `resolveCommandEditorArgs`, `encodeUtf16LeBase64`,
//! `escapePowerShellStringLiteral`, `resolveWindowsRoot`, `resolvePowerShellPath`,
//! `resolveWslPowerShellPath`, `WSL_POWERSHELL_COMMAND`,
//! `shouldUseWindowsHostFromWsl`, `resolveWindowsBrowserLaunch`,
//! `hasGraphicalLinuxSession`, plus `fileManagerCommandForPlatform` and
//! `LINUX_DIRECTORY_HANDLER_PROBE_TIMEOUT`. Depends on the `HostProcess`
//! (#1944), `shell` (#2120–#2191), `editor` (#2278),
//! `staleWhileRevalidate` (#1781), `windowsVerbatimSpawn` (#1828), and
//! `pathExpansion` (#1021) ports; the remaining declarations
//! (lines 320–1040) belong to parts 2–4.
//!
//! The `@ortres/contracts` editor types are not generated into `ortres-types`
//! yet, so the fields this part returns are modelled locally.

pub mod build_file_manager_reveal_power_shell_source;
pub mod is_usable_file_manager_command;

use std::collections::HashMap;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

/// `EditorLaunch` (lines 46–53).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorLaunch {
    pub editor: String,
    pub target: String,
    pub command: String,
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached: Option<bool>,
    #[serde(
        rename = "waitForExit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub wait_for_exit: Option<bool>,
}

/// `ProcessLaunch` (lines 55–60).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessLaunch {
    pub command: String,
    pub args: Vec<String>,
    pub options: ProcessLaunchOptions,
    #[serde(
        rename = "waitForExit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub wait_for_exit: Option<bool>,
}

/// `ChildProcess.CommandOptions` fields this part sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProcessLaunchOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
}

/// `TargetPathAndPosition` (lines 62–66).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetPathAndPosition {
    pub path: String,
    pub line: String,
    pub column: Option<String>,
}

// cmd shims reparse %* after escaping is gone; newlines and quotes can expose shell operators.
pub const WINDOWS_SHIM_UNSAFE_ARG_PATTERN: &str = r#"[\x00-\x1f\x7f"]"#;
pub const TARGET_WITH_POSITION_PATTERN: &str = r"^(.*?):(\d+)(?::(\d+))?$";

pub fn is_windows_shim_unsafe_arg(value: &str) -> bool {
    // Regex-free equivalent of WINDOWS_SHIM_UNSAFE_ARG_PATTERN.
    value.chars().any(|character| {
        let code = character as u32;
        code <= 0x1f || code == 0x7f || character == '"'
    })
}

pub const POWERSHELL_ARGUMENTS_PREFIX: [&str; 5] = [
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-EncodedCommand",
];

// Detached Windows PowerShell exits 0 without executing; only WSL interop keeps detached launches.
pub const WINDOWS_POWERSHELL_DETACHED: bool = false;

/// `DETACHED_IGNORE_STDIO_OPTIONS` (lines 82–87).
pub fn detached_ignore_stdio_options() -> ProcessLaunchOptions {
    ProcessLaunchOptions {
        detached: Some(true),
        shell: None,
        stdin: Some("ignore".to_string()),
        stdout: Some("ignore".to_string()),
        stderr: Some("ignore".to_string()),
    }
}

/// `compactEnv`: drops `None` entries.
pub fn compact_env(input: &HashMap<String, Option<String>>) -> HashMap<String, String> {
    input
        .iter()
        .filter_map(|(key, value)| {
            value
                .as_ref()
                .map(|resolved| (key.clone(), resolved.clone()))
        })
        .collect()
}

/// `BrowserLaunchEnvConfig` keys (lines 99–109).
pub const BROWSER_LAUNCH_ENV_KEYS: [&str; 9] = [
    "SYSTEMROOT",
    "windir",
    "WSL_DISTRO_NAME",
    "WSL_INTEROP",
    "SSH_CONNECTION",
    "SSH_TTY",
    "container",
    "DISPLAY",
    "WAYLAND_DISPLAY",
];

/// `CommandLookupEnvConfig` keys (lines 111–122).
pub const COMMAND_LOOKUP_ENV_KEYS: [&str; 10] = [
    "PATH",
    "Path",
    "path",
    "PATHEXT",
    "HOME",
    "LOCALAPPDATA",
    "ProgramFiles",
    "ProgramW6432",
    "XDG_DATA_HOME",
    "ProgramFiles(x86)",
];

pub fn read_browser_launch_env(env: &HashMap<String, String>) -> HashMap<String, String> {
    let mut input: HashMap<String, Option<String>> = HashMap::new();
    for key in BROWSER_LAUNCH_ENV_KEYS {
        input.insert(key.to_string(), env.get(key).cloned());
    }
    compact_env(&input)
}

pub fn read_command_lookup_env(env: &HashMap<String, String>) -> HashMap<String, String> {
    let mut input: HashMap<String, Option<String>> = HashMap::new();
    for key in COMMAND_LOOKUP_ENV_KEYS {
        input.insert(key.to_string(), env.get(key).cloned());
    }
    compact_env(&input)
}

/// `parseTargetPathAndPosition` (lines 127–138).
pub fn parse_target_path_and_position(target: &str) -> Option<TargetPathAndPosition> {
    // TARGET_WITH_POSITION_PATTERN = /^(.*?):(\d+)(?::(\d+))?$/
    let (path, rest) = target.rsplit_once(':')?;
    if path.is_empty() || !rest.bytes().all(|byte| byte.is_ascii_digit()) || rest.is_empty() {
        return None;
    }
    if let Some((path2, column)) = path.rsplit_once(':')
        && !path2.is_empty()
        && !column.is_empty()
        && column.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Some(TargetPathAndPosition {
            path: path2.to_string(),
            line: column.to_string(),
            column: Some(rest.to_string()),
        });
    }
    Some(TargetPathAndPosition {
        path: path.to_string(),
        line: rest.to_string(),
        column: None,
    })
}

/// `EditorId` launch styles from `@ortres/shared/editor` (#2278).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorLaunchStyle {
    DirectPath,
    Goto,
    LineColumn,
}

/// `EditorDefinition` fields this part reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorDefinition {
    pub id: &'static str,
    pub launch_style: EditorLaunchStyle,
}

/// `LaunchEditorInput.position`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEditorPosition {
    pub line: Option<i64>,
    pub column: Option<i64>,
}

/// `resolveCommandEditorArgs` (lines 140–193).
pub fn resolve_command_editor_args(
    editor: &EditorDefinition,
    target: &str,
    is_directory: bool,
    project_root: Option<&str>,
    position: Option<&LaunchEditorPosition>,
) -> Vec<String> {
    let parsed_target: Option<TargetPathAndPosition> = match position {
        None => parse_target_path_and_position(target),
        Some(position) => position.line.map(|line| TargetPathAndPosition {
            path: target.to_string(),
            line: line.to_string(),
            column: position.column.map(|column| column.to_string()),
        }),
    };
    let positioned_target = match &parsed_target {
        None => target.to_string(),
        Some(parsed) => {
            let mut parts = vec![parsed.path.clone(), parsed.line.clone()];
            if let Some(column) = &parsed.column {
                parts.push(column.clone());
            }
            parts.join(":")
        }
    };
    match editor.launch_style {
        EditorLaunchStyle::DirectPath => vec![positioned_target],
        EditorLaunchStyle::Goto => {
            // An existing folder wins over a position: `build:2026` is a legal folder name.
            // Without a window flag, VS Code's window settings may replace the user's last active window.
            if is_directory {
                return vec!["--new-window".to_string(), target.to_string()];
            }
            // VS Code splits every numeric colon segment, including ones inside the filename.
            if position.is_some() && target.split(':').any(js_number_is_nan) {
                return vec![target.to_string()];
            }
            if parsed_target.is_some() {
                vec!["--goto".to_string(), positioned_target]
            } else {
                vec![target.to_string()]
            }
        }
        EditorLaunchStyle::LineColumn => match &parsed_target {
            None => vec![target.to_string()],
            Some(parsed) => {
                let mut args: Vec<String> = Vec::new();
                // Only positioned targets get the root: a folder target would open as a second project.
                if let Some(root) = project_root {
                    args.push(root.to_string());
                }
                args.push("--line".to_string());
                args.push(parsed.line.clone());
                if let Some(column) = &parsed.column {
                    // JetBrains IDEs count `--column` from 0; targets count columns from 1.
                    let value: i64 = column.parse().unwrap_or(0);
                    args.push("--column".to_string());
                    args.push((value - 1).max(0).to_string());
                }
                args.push(parsed.path.clone());
                args
            }
        },
    }
}

fn js_number_is_nan(segment: &str) -> bool {
    // `Number(segment)` is NaN unless the segment is a JS number literal.
    if segment.is_empty() {
        return false;
    }
    let trimmed = segment.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
                | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        )
    });
    if trimmed.is_empty() {
        return false;
    }
    let lowered = trimmed.to_lowercase();
    if lowered == "infinity" || lowered == "+infinity" || lowered == "-infinity" {
        return false;
    }
    trimmed.parse::<f64>().is_ok()
}

/// `encodeUtf16LeBase64` (lines 195–203).
pub fn encode_utf16_le_base64(input: &str) -> String {
    let mut bytes: Vec<u8> = Vec::with_capacity(input.len() * 2);
    for unit in input.encode_utf16() {
        bytes.push((unit & 0xff) as u8);
        bytes.push(((unit >> 8) & 0xff) as u8);
    }
    base64_encode(&bytes)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(first >> 2) as usize] as char);
        out.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(third & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// `escapePowerShellStringLiteral` (lines 205–208).
pub fn escape_power_shell_string_literal(input: &str) -> String {
    // PowerShell also recognises typographic apostrophes as single-quote delimiters.
    let mut escaped = String::new();
    for character in input.chars() {
        escaped.push(character);
        if matches!(
            character,
            '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}'
        ) {
            escaped.push(character);
        }
    }
    format!("'{escaped}'")
}

/// `resolveWindowsRoot` (lines 210–212).
pub fn resolve_windows_root(env: &HashMap<String, String>) -> String {
    if let Some(value) = env.get("SYSTEMROOT") {
        return value.clone();
    }
    if let Some(value) = env.get("windir") {
        return value.clone();
    }
    "C:\\Windows".to_string()
}

/// `resolvePowerShellPath` (lines 214–216).
pub fn resolve_power_shell_path(env: &HashMap<String, String>) -> String {
    format!(
        "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
        resolve_windows_root(env)
    )
}

/// `resolveWslPowerShellPath` (lines 218–220).
pub fn resolve_wsl_power_shell_path() -> &'static str {
    "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"
}

// WSL automount roots vary; resolve PowerShell via PATH to match launchEditor's availability check.
pub const WSL_POWERSHELL_COMMAND: &str = "powershell.exe";

/// `shouldUseWindowsHostFromWsl` (lines 225–236).
pub fn should_use_windows_host_from_wsl(platform: &str, env: &HashMap<String, String>) -> bool {
    platform == "linux"
        && (env.contains_key("WSL_DISTRO_NAME") || env.contains_key("WSL_INTEROP"))
        && !env.contains_key("SSH_CONNECTION")
        && !env.contains_key("SSH_TTY")
        && !env.contains_key("container")
}

/// `resolveWindowsBrowserLaunch` (lines 238–257).
pub fn resolve_windows_browser_launch(
    target: &str,
    command: &str,
    detached: bool,
) -> ProcessLaunch {
    let encoded_command = encode_utf16_le_base64(&format!(
        "$ProgressPreference = 'SilentlyContinue'; Start {}",
        escape_power_shell_string_literal(target)
    ));
    let mut args: Vec<String> = POWERSHELL_ARGUMENTS_PREFIX
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();
    args.push(encoded_command);
    ProcessLaunch {
        command: command.to_string(),
        args,
        options: ProcessLaunchOptions {
            detached: Some(detached),
            shell: Some(false),
            stdin: Some("ignore".to_string()),
            stdout: Some("ignore".to_string()),
            stderr: Some("ignore".to_string()),
        },
        wait_for_exit: None,
    }
}

/// `hasGraphicalLinuxSession` (lines 259–263).
pub fn has_graphical_linux_session(env: &HashMap<String, String>) -> bool {
    [env.get("DISPLAY"), env.get("WAYLAND_DISPLAY")]
        .iter()
        .any(|value| value.is_some_and(|value| !value.trim().is_empty()))
}

/// `fileManagerCommandForPlatform` (lines 265–280).
pub fn file_manager_command_for_platform(
    platform: &str,
    env: &HashMap<String, String>,
) -> Option<String> {
    match platform {
        "darwin" => Some("open".to_string()),
        "win32" => Some("explorer".to_string()),
        _ => {
            if should_use_windows_host_from_wsl(platform, env) {
                let distro = env
                    .get("WSL_DISTRO_NAME")
                    .map(|value| value.trim().to_string());
                return match distro {
                    Some(value) if !value.is_empty() => Some("explorer.exe".to_string()),
                    _ => None,
                };
            }
            if has_graphical_linux_session(env) {
                Some("xdg-open".to_string())
            } else {
                None
            }
        }
    }
}

// xdg-open needs an inode/directory handler or detached launches silently fail.
pub const LINUX_DIRECTORY_HANDLER_PROBE_TIMEOUT: &str = "2 seconds";

/// `isCommandAvailable`-injected directory-handler probe (lines 286–318).
pub async fn has_usable_linux_directory_handler<F, Fut>(
    env: &HashMap<String, String>,
    is_command_available: F,
    query_default: impl Fn() -> Fut,
) -> bool
where
    F: FnOnce(
        &str,
        &HashMap<String, String>,
    ) -> Pin<Box<dyn std::future::Future<Output = bool> + Send>>,
    Fut: std::future::Future<Output = Option<(String, i64)>>,
{
    if !is_command_available("xdg-mime", env).await {
        return false;
    }
    match tokio::time::timeout(std::time::Duration::from_secs(2), query_default()).await {
        Ok(Some((stdout, code))) => code == 0 && !stdout.trim().is_empty(),
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn editor(launch_style: EditorLaunchStyle) -> EditorDefinition {
        EditorDefinition {
            id: "editor",
            launch_style,
        }
    }

    // TS resolveCommandEditorArgs branches (part-1 slice)
    #[test]
    fn editor_args_follow_launch_styles() {
        // direct-path: positioned target verbatim.
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::DirectPath),
            "src/lib.rs:10:3",
            false,
            None,
            None,
        );
        assert_eq!(args, ["src/lib.rs:10:3"]);

        // goto: folders win, --goto only for positioned files.
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::Goto),
            "build:2026",
            true,
            None,
            None,
        );
        assert_eq!(args, ["--new-window", "build:2026"]);
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::Goto),
            "src/lib.rs",
            false,
            None,
            None,
        );
        assert_eq!(args, ["src/lib.rs"]);
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::Goto),
            "src/lib.rs:10",
            false,
            None,
            None,
        );
        assert_eq!(args, ["--goto", "src/lib.rs:10"]);

        // line-column: root only for positioned targets, --column is 0-based.
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::LineColumn),
            "src/lib.rs:10:3",
            false,
            Some("/ws"),
            None,
        );
        assert_eq!(args, ["/ws", "--line", "10", "--column", "2", "src/lib.rs"]);
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::LineColumn),
            "src/lib.rs",
            false,
            Some("/ws"),
            None,
        );
        assert_eq!(args, ["src/lib.rs"]);
        let args = resolve_command_editor_args(
            &editor(EditorLaunchStyle::LineColumn),
            "src/lib.rs",
            false,
            None,
            Some(&LaunchEditorPosition {
                line: Some(7),
                column: Some(1),
            }),
        );
        assert_eq!(args, ["--line", "7", "--column", "0", "src/lib.rs"]);
    }

    #[test]
    fn parses_target_positions() {
        let parsed = parse_target_path_and_position("src/lib.rs:10:3").expect("parsed");
        assert_eq!(parsed.path, "src/lib.rs");
        assert_eq!(parsed.line, "10");
        assert_eq!(parsed.column.as_deref(), Some("3"));
        let line_only = parse_target_path_and_position("src/lib.rs:10").expect("parsed");
        assert_eq!(line_only.column, None);
        assert_eq!(parse_target_path_and_position("src/lib.rs"), None);
        assert_eq!(parse_target_path_and_position(":10"), None);
        assert_eq!(parse_target_path_and_position("src/lib.rs:abc"), None);
        assert_eq!(TARGET_WITH_POSITION_PATTERN, r"^(.*?):(\d+)(?::(\d+))?$");
    }

    #[test]
    fn env_compaction_and_powershell_helpers() {
        let mut with_none: HashMap<String, Option<String>> = HashMap::new();
        with_none.insert("PATH".to_string(), Some("/usr/bin".to_string()));
        with_none.insert("Path".to_string(), None);
        let compacted = compact_env(&with_none);
        assert_eq!(compacted.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert!(!compacted.contains_key("Path"));

        let source: HashMap<String, String> =
            HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
        assert_eq!(read_command_lookup_env(&source).len(), 1);
        assert!(read_command_lookup_env(&HashMap::new()).is_empty());
        assert!(read_browser_launch_env(&HashMap::new()).is_empty());
        assert_eq!(BROWSER_LAUNCH_ENV_KEYS.len(), 9);
        assert_eq!(COMMAND_LOOKUP_ENV_KEYS.len(), 10);

        assert_eq!(encode_utf16_le_base64("ab"), "YQBiAA==");
        assert_eq!(escape_power_shell_string_literal("it's"), "'it''s'");
        assert_eq!(
            escape_power_shell_string_literal("a\u{2019}b"),
            "'a\u{2019}\u{2019}b'"
        );
        assert_eq!(resolve_windows_root(&HashMap::new()), "C:\\Windows");
        let env: HashMap<String, String> =
            HashMap::from([("SYSTEMROOT".to_string(), "D:\\Win".to_string())]);
        assert_eq!(
            resolve_power_shell_path(&env),
            r"D:\Win\System32\WindowsPowerShell\v1.0\powershell.exe"
        );
        assert_eq!(
            resolve_wsl_power_shell_path(),
            "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"
        );
        assert_eq!(WSL_POWERSHELL_COMMAND, "powershell.exe");
        const { assert!(!WINDOWS_POWERSHELL_DETACHED) };
        assert_eq!(
            POWERSHELL_ARGUMENTS_PREFIX,
            [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand"
            ]
        );
        assert!(is_windows_shim_unsafe_arg("a\"b"));
        assert!(is_windows_shim_unsafe_arg("a\nb"));
        assert!(!is_windows_shim_unsafe_arg("plain"));
    }

    #[test]
    fn wsl_and_graphical_session_detection() {
        let wsl: HashMap<String, String> =
            HashMap::from([("WSL_DISTRO_NAME".to_string(), "Ubuntu".to_string())]);
        assert!(should_use_windows_host_from_wsl("linux", &wsl));
        let ssh: HashMap<String, String> = HashMap::from([
            ("WSL_DISTRO_NAME".to_string(), "Ubuntu".to_string()),
            ("SSH_CONNECTION".to_string(), "x".to_string()),
        ]);
        assert!(!should_use_windows_host_from_wsl("linux", &ssh));
        assert!(!should_use_windows_host_from_wsl("darwin", &wsl));

        let empty: HashMap<String, String> = HashMap::new();
        assert_eq!(
            file_manager_command_for_platform("darwin", &empty).as_deref(),
            Some("open")
        );
        assert_eq!(
            file_manager_command_for_platform("win32", &empty).as_deref(),
            Some("explorer")
        );
        assert_eq!(
            file_manager_command_for_platform("linux", &wsl).as_deref(),
            Some("explorer.exe")
        );
        let blank_distro: HashMap<String, String> =
            HashMap::from([("WSL_DISTRO_NAME".to_string(), "  ".to_string())]);
        assert_eq!(
            file_manager_command_for_platform("linux", &blank_distro),
            None
        );
        let display: HashMap<String, String> =
            HashMap::from([("DISPLAY".to_string(), ":0".to_string())]);
        assert!(has_graphical_linux_session(&display));
        assert_eq!(
            file_manager_command_for_platform("linux", &display).as_deref(),
            Some("xdg-open")
        );
        assert_eq!(file_manager_command_for_platform("linux", &empty), None);
        assert_eq!(LINUX_DIRECTORY_HANDLER_PROBE_TIMEOUT, "2 seconds");
        let detached = detached_ignore_stdio_options();
        assert_eq!(detached.detached, Some(true));
        assert_eq!(detached.stdin.as_deref(), Some("ignore"));
    }

    #[test]
    fn windows_browser_launch_encodes_the_command() {
        let launch =
            resolve_windows_browser_launch("https://example.com/a'b", "powershell.exe", false);
        assert_eq!(launch.command, "powershell.exe");
        assert_eq!(launch.args.len(), 6);
        assert_eq!(
            launch.args[5],
            encode_utf16_le_base64(
                "$ProgressPreference = 'SilentlyContinue'; Start 'https://example.com/a''b'"
            )
        );
        assert_eq!(launch.options.detached, Some(false));
        assert_eq!(launch.options.shell, Some(false));
    }
}
