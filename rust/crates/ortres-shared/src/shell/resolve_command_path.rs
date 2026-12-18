#![allow(dead_code)]

//! Ported from `packages/shared/src/shell.ts` lines 927-1236.

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;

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
}
