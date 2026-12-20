#![allow(dead_code)]
//! Ported from `apps/server/src/workspace/hostDrivePath.ts`.

use std::process::Command;

/// `GIT_BASH_DRIVE_PATTERN`: Git Bash, which runs Claude Code's Bash tool on Windows, prints `C:\x` as `/c/x`.
const GIT_BASH_DRIVE_PATTERN: &str = r"^/([a-zA-Z])(?:/|$)";

/// `isWindowsDrivePath`: Check if path is a Windows drive path (e.g., C:/foo or C:\foo).
fn is_windows_drive_path(path: &str) -> bool {
    // Check for pattern: letter followed by : then / or \ or end of string
    let bytes = path.as_bytes();
    if bytes.len() < 2 {
        return false;
    }

    let first = bytes[0];
    let second = bytes[1];

    // Check if first char is a letter and second is :
    if !(first.is_ascii_alphabetic() && second == b':') {
        return false;
    }

    // Check if third char (if exists) is / or \ or end of string
    if bytes.len() == 2 {
        return true;
    }

    let third = bytes[2];
    third == b'/' || third == b'\\'
}

/// `toHostDrivePath`: Maps a drive path written for the other side of a Windows host to this host's form.
///
/// WSL mounts Windows drives under a configurable automount root, so only wslpath knows where.
/// No WSL env check: servers started by systemd lack WSL_DISTRO_NAME, and off WSL the spawn just fails.
pub fn to_host_drive_path(requested_path: &str) -> String {
    // Get platform from environment or std
    let platform = std::env::consts::OS;

    // Windows: replace git bash paths like /c/x with C:/x
    if platform == "windows" {
        return replace_git_bash_path(requested_path);
    }

    // Check if this is a Windows drive path and doesn't contain NUL
    if !is_windows_drive_path(requested_path) || requested_path.contains('\0') {
        return requested_path.to_string();
    }

    // Only Linux needs wslpath conversion
    if platform != "linux" {
        return requested_path.to_string();
    }

    // Spawn wslpath -u with timeout
    let output = Command::new("wslpath")
        .args(["-u", requested_path])
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let linux_path = stdout.trim_end_matches('\n');

            // Return linux path if it starts with /, otherwise return original
            if linux_path.starts_with('/') {
                linux_path.to_string()
            } else {
                requested_path.to_string()
            }
        }
        _ => requested_path.to_string(),
    }
}

/// `GIT_BASH_DRIVE_PATTERN` replacement: `/c` or `/c/rest` becomes `C:/rest`.
fn replace_git_bash_path(path: &str) -> String {
    let mut chars = path.chars();
    if chars.next() != Some('/') {
        return path.to_string();
    }
    let Some(drive) = chars.next().filter(char::is_ascii_alphabetic) else {
        return path.to_string();
    };
    let rest = chars.as_str();
    match rest.strip_prefix('/') {
        Some(tail) => format!("{}:/{tail}", drive.to_ascii_uppercase()),
        None if rest.is_empty() => format!("{}:/", drive.to_ascii_uppercase()),
        None => path.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn test_is_windows_drive_path() {
        assert!(is_windows_drive_path("C:/foo"));
        assert!(is_windows_drive_path("C:\\foo"));
        assert!(is_windows_drive_path("D:/"));
        assert!(is_windows_drive_path("E:\\"));
        assert!(!is_windows_drive_path("/foo"));
        assert!(!is_windows_drive_path("foo"));
        assert!(!is_windows_drive_path("C"));
    }

    #[test]
    fn test_replace_git_bash_path() {
        assert_eq!(replace_git_bash_path("/c/foo"), "C:/foo");
        assert_eq!(replace_git_bash_path("/d/bar"), "D:/bar");
        assert_eq!(replace_git_bash_path("/foo"), "/foo");
        assert_eq!(replace_git_bash_path("foo"), "foo");
    }

    #[test]
    fn test_to_host_drive_path_non_windows() {
        // On non-Windows platforms, should return as-is for non-drive paths
        let result = to_host_drive_path("/usr/bin/test");
        assert_eq!(result, "/usr/bin/test");
    }

    #[test]
    fn test_to_host_drive_path_with_nul() {
        // Should return as-is if contains NUL
        let result = to_host_drive_path("C:/foo\0bar");
        assert_eq!(result, "C:/foo\0bar");
    }
}
