#![allow(dead_code)]

//! Port of `apps/server/src/provider/Drivers/ClaudeExecutable.ts`.

use std::collections::HashMap;

use ortres_fs::read_file::node_realpath;
use ortres_paths::normalize_win32_path;
use ortres_shared::shell::SpawnExecutableResolver;

const WINDOWS_SHIM_EXTENSIONS: [&str; 3] = [".cmd", ".bat", ".ps1"];
const PACKAGE_ENTRY_CANDIDATES: [&[&str]; 3] = [
    &[
        "node_modules",
        "@anthropic-ai",
        "claude-code",
        "bin",
        "claude.exe",
    ],
    &["node_modules", "@anthropic-ai", "claude-code", "cli.js"],
    &[
        "..",
        "Packages",
        "Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe",
        "claude.exe",
    ],
];

pub type ExecutableFileCheck = Box<dyn Fn(&str) -> bool + Send + Sync>;
pub type ClaudeExecutableFileCheck = ExecutableFileCheck;

fn is_separator(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

fn win32_extname(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut start_dot = None;
    let mut start_part = 0;
    let mut end = None;
    let mut matched_slash = true;
    let mut pre_dot_state = 0;

    for index in (0..bytes.len()).rev() {
        let byte = bytes[index];
        if is_separator(byte) {
            if !matched_slash {
                start_part = index + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            matched_slash = false;
            end = Some(index + 1);
        }
        if byte == b'.' {
            if start_dot.is_none() {
                start_dot = Some(index);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }

    let (Some(start_dot), Some(end)) = (start_dot, end) else {
        return "";
    };
    if pre_dot_state == 0
        || (pre_dot_state == 1 && start_dot == end - 1 && start_dot == start_part + 1)
    {
        return "";
    }
    &path[start_dot..end]
}

fn win32_dirname(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return ".".to_owned();
    }

    let root_len = if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && is_separator(bytes[2])
    {
        3
    } else if is_separator(bytes[0]) {
        1
    } else {
        0
    };

    let mut end = bytes.len();
    while end > root_len && is_separator(bytes[end - 1]) {
        end -= 1;
    }
    if end == root_len {
        return path[..root_len].to_owned();
    }

    let Some(separator_index) = (root_len..end)
        .rev()
        .find(|index| is_separator(bytes[*index]))
    else {
        return if root_len > 0 {
            path[..root_len].to_owned()
        } else {
            ".".to_owned()
        };
    };

    let mut parent_end = separator_index;
    while parent_end > root_len && is_separator(bytes[parent_end - 1]) {
        parent_end -= 1;
    }
    path[..parent_end].to_owned()
}

fn win32_join(base: &str, parts: &[&str]) -> String {
    let mut joined = base.to_owned();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() && !joined.ends_with(['/', '\\']) {
            joined.push('\\');
        }
        joined.push_str(part);
    }
    normalize_win32_path(&joined)
}

pub fn is_windows_claude_launcher_shim_path(file_path: &str) -> bool {
    WINDOWS_SHIM_EXTENSIONS.contains(&win32_extname(file_path).to_ascii_lowercase().as_str())
}

pub fn is_existing_file(file_path: &str) -> bool {
    std::fs::metadata(file_path)
        .map(|metadata| metadata.is_file())
        .unwrap_or(false)
}

pub fn resolve_claude_sdk_executable_path(
    binary_path: &str,
    environment: &HashMap<String, String>,
    platform: &str,
    resolve_executable: &SpawnExecutableResolver,
    is_file: &ClaudeExecutableFileCheck,
) -> String {
    if platform != "win32" {
        return binary_path.to_owned();
    }

    let resolved = resolve_executable(binary_path, platform, environment)
        .unwrap_or_else(|| binary_path.to_owned());
    if !is_windows_claude_launcher_shim_path(&resolved) {
        return resolved;
    }

    let shim_directory = win32_dirname(&resolved);
    for entry_segments in PACKAGE_ENTRY_CANDIDATES {
        let candidate = win32_join(&shim_directory, entry_segments);
        if is_file(&candidate) {
            return candidate;
        }
    }

    eprintln!(
        "Claude launcher shim resolved but no known package entry was found next to it; the Claude Agent SDK cannot spawn launcher scripts directly. binaryPath={binary_path} resolvedShimPath={resolved}"
    );
    binary_path.to_owned()
}

pub fn claude_program_reader<'a>(
    binary_path: &'a str,
    environment: &HashMap<String, String>,
    platform: &'a str,
    resolve_executable: &'a SpawnExecutableResolver,
) -> impl Fn() -> Option<String> + Send + Sync + 'a {
    let environment = environment.clone();
    move || {
        let resolved = resolve_executable(binary_path, platform, &environment)?;
        node_realpath(&resolved).ok()
    }
}

pub fn claude_program_was_replaced(started_from: Option<&str>, now: Option<&str>) -> bool {
    matches!((started_from, now), (Some(started_from), Some(now)) if started_from != now)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::Arc;
    #[cfg(not(unix))]
    use std::sync::Mutex;

    use super::*;
    use pretty_assertions::assert_eq;

    const NPM_DIR: &str = r"C:\Users\dev\AppData\Roaming\npm";
    const NPM_SHIM: &str = r"C:\Users\dev\AppData\Roaming\npm\claude.cmd";
    const NPM_PACKAGE_EXE: &str =
        r"C:\Users\dev\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe";
    const NPM_PACKAGE_CLI: &str =
        r"C:\Users\dev\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js";
    const WINGET_DIR: &str = r"C:\Users\dev\AppData\Local\Microsoft\WinGet";
    const WINGET_SHIM: &str = r"C:\Users\dev\AppData\Local\Microsoft\WinGet\Links\claude.cmd";
    const WINGET_EXE: &str = r"C:\Users\dev\AppData\Local\Microsoft\WinGet\Packages\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\claude.exe";

    fn windows_resolution(
        binary_path: &str,
        resolved_command: Option<&str>,
        existing_files: &[&str],
    ) -> String {
        let environment = HashMap::new();
        let resolved_command = resolved_command.map(str::to_owned);
        let resolve_executable: Arc<SpawnExecutableResolver> = Arc::new(
            move |_command: &str, _platform: &str, _environment: &HashMap<String, String>| {
                resolved_command.clone()
            },
        );
        let existing_files: Vec<String> = existing_files
            .iter()
            .map(|file_path| (*file_path).to_owned())
            .collect();
        let is_file: ClaudeExecutableFileCheck = Box::new(move |file_path: &str| {
            existing_files.iter().any(|existing| existing == file_path)
        });
        resolve_claude_sdk_executable_path(
            binary_path,
            &environment,
            "win32",
            resolve_executable.as_ref(),
            &is_file,
        )
    }

    #[test]
    fn follows_an_npm_launcher_shim_to_the_packaged_native_binary() {
        assert_eq!(
            windows_resolution(
                "claude",
                Some(NPM_SHIM),
                &[NPM_PACKAGE_EXE, NPM_PACKAGE_CLI],
            ),
            NPM_PACKAGE_EXE
        );
    }

    #[test]
    fn follows_the_winget_launcher_to_the_packages_native_binary() {
        assert_eq!(
            windows_resolution("claude", Some(WINGET_SHIM), &[WINGET_EXE]),
            WINGET_EXE
        );
    }

    #[test]
    fn follows_bat_and_ps1_launcher_shims_the_same_way() {
        for shim in [
            format!(r"{NPM_DIR}\claude.bat"),
            format!(r"{NPM_DIR}\claude.ps1"),
        ] {
            assert_eq!(
                windows_resolution("claude", Some(&shim), &[NPM_PACKAGE_EXE]),
                NPM_PACKAGE_EXE
            );
        }
    }

    #[test]
    fn normalizes_mixed_case_shim_extensions_before_matching() {
        assert_eq!(
            windows_resolution(
                "claude",
                Some(r"C:\Users\dev\AppData\Roaming\npm\claude.CMD"),
                &[NPM_PACKAGE_EXE],
            ),
            NPM_PACKAGE_EXE
        );
    }

    #[test]
    fn falls_back_to_cli_js_when_the_package_ships_no_native_binary() {
        assert_eq!(
            windows_resolution("claude", Some(NPM_SHIM), &[NPM_PACKAGE_CLI]),
            NPM_PACKAGE_CLI
        );
    }

    #[test]
    fn returns_the_configured_path_when_a_shim_has_no_known_package_entry() {
        assert_eq!(windows_resolution("claude", Some(NPM_SHIM), &[]), "claude");
    }

    #[test]
    fn follows_a_bare_command_name_through_path() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let root = tempfile::tempdir().unwrap();
            let bin = root.path().join("bin");
            let link = bin.join("claude");
            let versions = root.path().join("versions");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::create_dir_all(&versions).unwrap();
            let version = |name: &str| {
                let file = versions.join(name);
                std::fs::write(&file, "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
                file
            };
            symlink(version("1.0.0"), &link).unwrap();
            let environment =
                HashMap::from([("PATH".to_owned(), bin.to_string_lossy().into_owned())]);
            let read_program = claude_program_reader(
                "claude",
                &environment,
                ortres_shared::host_process::platform(),
                &ortres_shared::shell::resolve_spawn_executable_with_node,
            );

            let started_from = read_program().unwrap();
            assert!(!claude_program_was_replaced(
                Some(&started_from),
                read_program().as_deref()
            ));

            std::fs::remove_file(&link).unwrap();
            symlink(version("1.0.1"), &link).unwrap();
            assert!(claude_program_was_replaced(
                Some(&started_from),
                read_program().as_deref()
            ));
        }

        #[cfg(not(unix))]
        {
            let root = tempfile::tempdir().unwrap();
            let versions = root.path().join("versions");
            std::fs::create_dir_all(&versions).unwrap();
            let first = versions.join("1.0.0");
            let second = versions.join("1.0.1");
            std::fs::write(&first, "#!/bin/sh\n").unwrap();
            let current = Arc::new(Mutex::new(first.to_string_lossy().into_owned()));
            let current_for_resolver = Arc::clone(&current);
            let environment = HashMap::new();
            let resolve_executable: Arc<SpawnExecutableResolver> = Arc::new(
                move |_command: &str, _platform: &str, _environment: &HashMap<String, String>| {
                    Some(current_for_resolver.lock().unwrap().clone())
                },
            );

            let read_program =
                claude_program_reader("claude", &environment, "win32", resolve_executable.as_ref());
            let started_from = read_program().unwrap();
            assert!(!claude_program_was_replaced(
                Some(&started_from),
                read_program().as_deref()
            ));

            std::fs::write(&second, "#!/bin/sh\n").unwrap();
            *current.lock().unwrap() = second.to_string_lossy().into_owned();
            assert!(claude_program_was_replaced(
                Some(&started_from),
                read_program().as_deref()
            ));
        }
    }
}
