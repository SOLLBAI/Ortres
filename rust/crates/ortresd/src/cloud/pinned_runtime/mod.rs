#![allow(dead_code)]
//! Port of apps/server/src/cloud/pinnedRuntime.ts lines 1–336
//! Declarations: PINNED_RUNTIME_DIR, PINNED_RUNTIME_INSTALL_TIMEOUT, PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT, PINNED_RUNTIME_ARCHIVE_FILE, pinnedRuntimeInstallLock, PinnedRuntimePaths, pinnedRuntimeCommand, pinnedRuntimeVersionsDir, pinnedRuntimePaths, versionDir, PinnedRuntimeInstallError, PinnedRuntimePreflightBlockedError, PinnedRuntimeProgress, PinnedRuntimeInstallInput, DOWNLOAD_RETRY, isTransientDownloadFailure, status, CONTENT_RANGE, concatChunks, bytes, offset, fetchReleaseAsset, chunks, received, contentRange, length, total, attemptStart, downloadArchive, platformKey
//! This file is split into parts that run in parallel. Part 1 (mod.rs) holds shared types and mod lines.

use std::path::{Path, PathBuf};

pub const PINNED_RUNTIME_DIR: &str = "runtime";
pub const PINNED_RUNTIME_INSTALL_TIMEOUT_SECS: u64 = 10 * 60;
pub const PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT_SECS: u64 = 60;
pub const PINNED_RUNTIME_ARCHIVE_FILE: &str = "t3-runtime-archive";

pub mod write_posix_launcher;

#[derive(Debug, Clone)]
pub struct PinnedRuntimePaths {
    pub version_dir: String,
    pub entry_path: String,
    pub sentinel_path: String,
}

pub fn pinned_runtime_command(paths: &PinnedRuntimePaths) -> (String, Vec<String>) {
    (paths.entry_path.clone(), vec![])
}

pub fn pinned_runtime_versions_dir(base_dir: &str) -> PathBuf {
    Path::new(base_dir)
        .join(PINNED_RUNTIME_DIR)
        .join("versions")
}

pub fn pinned_runtime_paths(base_dir: &str, version: &str, platform: &str) -> PinnedRuntimePaths {
    let version_dir = pinned_runtime_versions_dir(base_dir).join(version);
    let entry_name = if platform == "win32" { "t3.exe" } else { "t3" };
    PinnedRuntimePaths {
        version_dir: version_dir.to_string_lossy().to_string(),
        entry_path: version_dir.join(entry_name).to_string_lossy().to_string(),
        sentinel_path: version_dir
            .join(".install-complete")
            .to_string_lossy()
            .to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct PinnedRuntimeInstallError {
    pub step: String,
    pub exit_code: Option<i32>,
    pub stdout_length: Option<usize>,
    pub stderr_length: Option<usize>,
    pub http_status: Option<u16>,
    pub download_host: Option<String>,
    pub message: String,
}

impl PinnedRuntimeInstallError {
    pub fn new(step: &str) -> Self {
        Self {
            step: step.to_string(),
            exit_code: None,
            stdout_length: None,
            stderr_length: None,
            http_status: None,
            download_host: None,
            message: format!("Pinned runtime install failed while {step}."),
        }
    }

    pub fn with_exit_code(step: &str, exit_code: i32) -> Self {
        Self {
            step: step.to_string(),
            exit_code: Some(exit_code),
            stdout_length: None,
            stderr_length: None,
            http_status: None,
            download_host: None,
            message: format!("Pinned runtime install failed while {step} (exit code {exit_code})."),
        }
    }
}

impl std::fmt::Display for PinnedRuntimeInstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for PinnedRuntimeInstallError {}

#[derive(Debug, Clone)]
pub struct PinnedRuntimePreflightBlockedError {
    pub version: String,
    pub reason: String,
}

impl std::fmt::Display for PinnedRuntimePreflightBlockedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for PinnedRuntimePreflightBlockedError {}

#[derive(Debug, Clone)]
pub enum PinnedRuntimeProgress {
    Download { received: u64, total: Option<u64> },
    Verify,
    Extract,
    Validate,
    Cached,
}

#[derive(Debug, Clone)]
pub struct PinnedRuntimeInstallInput {
    pub base_dir: String,
    pub version: String,
    pub platform: String,
    pub arch: String,
    pub release_base_url: Option<String>,
    pub require_published_release: Option<bool>,
}

pub const DOWNLOAD_RETRY_TIMES: usize = 3;
pub const DOWNLOAD_RETRY_SCHEDULE: &str = "2 seconds";

pub fn is_transient_download_failure(
    status: Option<u16>,
    is_timeout: bool,
    is_decode_error: bool,
) -> bool {
    if is_timeout {
        return true;
    }
    if is_decode_error {
        return true;
    }
    if let Some(s) = status {
        s >= 500 || s == 429 || s == 408
    } else {
        false
    }
}

pub const CONTENT_RANGE_REGEX: &str = r"^bytes (\d+)-\d+/(\d+|\*)$";

pub fn concat_chunks(chunks: &[Vec<u8>], length: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(length);
    for chunk in chunks {
        bytes.extend_from_slice(chunk);
    }
    bytes
}

#[derive(Debug, Clone)]
pub struct FetchReleaseAssetState {
    pub chunks: Vec<Vec<u8>>,
    pub received: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_runtime_versions_dir_appends_runtime_versions() {
        let dir = pinned_runtime_versions_dir("/base");
        assert!(dir.to_string_lossy().contains("runtime"));
        assert!(dir.to_string_lossy().contains("versions"));
    }

    #[test]
    fn pinned_runtime_paths_uses_exe_on_win32() {
        let paths_win = pinned_runtime_paths("/base", "1.0.0", "win32");
        assert!(paths_win.entry_path.ends_with("t3.exe"));
        assert!(paths_win.sentinel_path.ends_with(".install-complete"));

        let paths_unix = pinned_runtime_paths("/base", "1.0.0", "linux");
        // Portable assertion: on Windows host, PathBuf uses backslash, so "/t3" fails.
        // Check file name equals "t3" while win32 case already checked t3.exe, still tests both target names.
        let file_name = std::path::Path::new(&paths_unix.entry_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        assert_eq!(file_name, "t3");
        assert!(!paths_unix.entry_path.ends_with("t3.exe"));
    }

    #[test]
    fn pinned_runtime_command_returns_entry_path() {
        let paths = PinnedRuntimePaths {
            version_dir: "/base/runtime/versions/1.0.0".to_string(),
            entry_path: "/base/runtime/versions/1.0.0/t3".to_string(),
            sentinel_path: "/base/runtime/versions/1.0.0/.install-complete".to_string(),
        };
        let (cmd, args) = pinned_runtime_command(&paths);
        assert_eq!(cmd, paths.entry_path);
        assert!(args.is_empty());
    }

    #[test]
    fn pinned_runtime_install_error_message_with_and_without_exit_code() {
        let err = PinnedRuntimeInstallError::new("downloading");
        assert_eq!(
            err.message,
            "Pinned runtime install failed while downloading."
        );
        let err2 = PinnedRuntimeInstallError::with_exit_code("extracting", 1);
        assert_eq!(
            err2.message,
            "Pinned runtime install failed while extracting (exit code 1)."
        );
        assert_eq!(err2.exit_code, Some(1));
    }

    #[test]
    fn is_transient_download_failure_cases() {
        assert!(is_transient_download_failure(None, true, false));
        assert!(is_transient_download_failure(None, false, true));
        assert!(is_transient_download_failure(Some(500), false, false));
        assert!(is_transient_download_failure(Some(429), false, false));
        assert!(is_transient_download_failure(Some(408), false, false));
        assert!(!is_transient_download_failure(Some(404), false, false));
        assert!(!is_transient_download_failure(Some(200), false, false));
        assert!(!is_transient_download_failure(None, false, false));
    }

    #[test]
    fn concat_chunks_combines() {
        let chunks = vec![vec![1, 2], vec![3, 4]];
        let result = concat_chunks(&chunks, 4);
        assert_eq!(result, vec![1, 2, 3, 4]);
    }

    #[test]
    fn constants_match_ts() {
        assert_eq!(PINNED_RUNTIME_DIR, "runtime");
        assert_eq!(PINNED_RUNTIME_ARCHIVE_FILE, "t3-runtime-archive");
        assert_eq!(PINNED_RUNTIME_INSTALL_TIMEOUT_SECS, 600);
        assert_eq!(PINNED_RUNTIME_DOWNLOAD_STALL_TIMEOUT_SECS, 60);
        assert_eq!(DOWNLOAD_RETRY_TIMES, 3);
        assert_eq!(CONTENT_RANGE_REGEX, r"^bytes (\d+)-\d+/(\d+|\*)$");
    }
}
