#![allow(dead_code)]
//! Port of apps/server/src/cloud/pinnedRuntime.ts lines 337–679.
//! `selectUnusedRuntimes`, `prunePinnedRuntimes`, and the prune tests are outside this task.
//! Declarations: publishedArchive, fileName, checksums, expected, isPinnedRuntimeInstallError,
//! isUnpublishedRelease, installPinnedRuntime, paths, alreadyPinned, platformKey, versionsDir,
//! archive, stagingDir, stagingPaths, published, ensurePinnedRuntimeInstalled,
//! PINNED_RUNTIME_STAGING_PREFIX, PINNED_RUNTIME_PRUNED_PREFIX, PINNED_RUNTIME_PRUNE_GRACE,
//! PINNED_RUNTIME_LAUNCHERS_FILE, launcherRecords, launcherOwnsVersionsDir, relative,
//! resolveLauncherPath, path, fs, invokedAs, cwd, environment, platform, recordPinnedRuntimeLauncher,
//! isVersionExecutable, windowsShimTarget, generatedWindowsShimTarget, posixLauncherScript,
//! readPosixLauncherTarget, findPosixLauncher.
//! NOT DONE: selectUnusedRuntimes, prunePinnedRuntimes, prune tests (TS lines 680+),
//! and the body-resume download retry tests (TS lines 244-388).

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use ortres_shared::cli_release::{
    CLI_RELEASE_CHECKSUMS_FILE, CliArchivePlatformKey, cli_archive_file_name,
    cli_archive_platform_key, cli_release_asset_url, parse_checksums,
};
use tempfile::Builder;

use crate::cloud::pinned_runtime::{
    PINNED_RUNTIME_DIR, PINNED_RUNTIME_INSTALL_LOCK, PinnedRuntimeError, PinnedRuntimeInstallError,
    PinnedRuntimeInstallInput, PinnedRuntimePaths, PinnedRuntimeProgress, download_archive,
    fetch_release_asset_with_timing, install_from_archive, pinned_runtime_paths,
    pinned_runtime_versions_dir,
};

pub const PINNED_RUNTIME_STAGING_PREFIX: &str = ".staging-";
pub const PINNED_RUNTIME_PRUNED_PREFIX: &str = ".pruned-";
pub const PINNED_RUNTIME_PRUNE_GRACE_MS: u64 = 60 * 60 * 1000;
pub const PINNED_RUNTIME_PRUNE_GRACE_SECS: u64 = 60 * 60;
pub const PINNED_RUNTIME_LAUNCHERS_FILE: &str = "launchers";

pub fn platform_key(input: &PinnedRuntimeInstallInput) -> Option<CliArchivePlatformKey> {
    cli_archive_platform_key(&input.platform, &input.arch)
}

/// The digests of a release, by file name. Every download is checked against these and nothing else
/// says what is genuine, so a signature over the file has to be checked here before it is parsed.
async fn release_checksums(
    input: &PinnedRuntimeInstallInput,
) -> Result<HashMap<String, String>, PinnedRuntimeInstallError> {
    let checksums_url = cli_release_asset_url(
        &input.version,
        CLI_RELEASE_CHECKSUMS_FILE,
        input.release_base_url.as_deref(),
    )
    .map_err(|_| PinnedRuntimeInstallError::new("downloading the t3 release checksums"))?;
    let checksums_bytes = fetch_release_asset_with_timing(
        &input.http_client,
        &checksums_url,
        "downloading the t3 release checksums",
        false,
        None,
        input.retry_delay_ms(),
        input.stall_timeout_ms(),
    )
    .await?;
    Ok(parse_checksums(&String::from_utf8_lossy(&checksums_bytes)))
}

pub async fn published_archive(
    input: &PinnedRuntimeInstallInput,
    platform_key: CliArchivePlatformKey,
) -> Result<(String, String), PinnedRuntimeInstallError> {
    let file_name = cli_archive_file_name(&input.version, platform_key);
    let checksums = release_checksums(input).await?;
    let expected = checksums.get(&file_name).cloned().ok_or_else(|| {
        PinnedRuntimeInstallError::new(&format!("finding {file_name} in the t3 release checksums"))
    })?;
    Ok((file_name, expected))
}

pub fn is_pinned_runtime_install_error(error: &PinnedRuntimeError) -> bool {
    matches!(error, PinnedRuntimeError::Install(_))
}

pub fn is_unpublished_release(error: &PinnedRuntimeError) -> bool {
    let PinnedRuntimeError::Install(error) = error else {
        return false;
    };
    error.step.starts_with("finding ")
        || (error.step.starts_with("downloading the t3 release") && error.http_status == Some(404))
}

fn read_sentinel(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

async fn install_pinned_runtime(
    input: PinnedRuntimeInstallInput,
) -> Result<PinnedRuntimePaths, PinnedRuntimeError> {
    let paths = pinned_runtime_paths(&input.base_dir, &input.version, &input.platform);
    let version_dir = Path::new(&paths.version_dir);
    let entry_path = Path::new(&paths.entry_path);
    let version_dir_exists = version_dir
        .try_exists()
        .map_err(|_| PinnedRuntimeInstallError::new("checking the pinned runtime"))?;
    let entry_exists = entry_path
        .try_exists()
        .map_err(|_| PinnedRuntimeInstallError::new("checking the pinned runtime"))?;
    let sentinel = read_sentinel(&paths.sentinel_path);
    let already_pinned = entry_exists
        && sentinel
            .as_deref()
            .is_some_and(|value| value.trim() == input.version);
    if already_pinned {
        if input.require_published_release == Some(true) {
            let key = platform_key(&input).ok_or_else(|| {
                PinnedRuntimeInstallError::new(&format!(
                    "selecting a t3 release archive for {}-{}",
                    input.platform, input.arch
                ))
            })?;
            published_archive(&input, key).await?;
        }
        input.emit_progress(PinnedRuntimeProgress::Cached);
        (input.validate)(paths.clone()).await?;
        return Ok(paths);
    }
    if version_dir_exists {
        let result = if version_dir.is_dir() {
            std::fs::remove_dir_all(version_dir)
        } else {
            std::fs::remove_file(version_dir)
        };
        if let Err(error) = result
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(
                PinnedRuntimeInstallError::new("removing an incomplete pinned runtime").into(),
            );
        }
    }

    let versions_dir = pinned_runtime_versions_dir(&input.base_dir);
    std::fs::create_dir_all(&versions_dir)
        .map_err(|_| PinnedRuntimeInstallError::new("preparing the pinned runtime directory"))?;
    let archive = download_archive(&input).await?;
    let staging = Builder::new()
        .prefix(PINNED_RUNTIME_STAGING_PREFIX)
        .tempdir_in(&versions_dir)
        .map_err(|_| PinnedRuntimeInstallError::new("preparing the pinned runtime directory"))?;
    let staging_dir = staging.path().to_string_lossy().into_owned();
    let entry_relative = relative_path(&paths.version_dir, &paths.entry_path);
    let staging_paths = PinnedRuntimePaths {
        version_dir: staging_dir.clone(),
        entry_path: join_path(&staging_dir, &entry_relative),
        sentinel_path: join_path(&staging_dir, ".install-complete"),
    };

    install_from_archive(&input, &staging_dir, archive).await?;
    input.emit_progress(PinnedRuntimeProgress::Validate);
    (input.validate)(staging_paths.clone()).await?;
    std::fs::write(&staging_paths.sentinel_path, format!("{}\n", input.version))
        .map_err(|_| PinnedRuntimeInstallError::new("recording the completed install"))?;
    let published = match std::fs::rename(&staging_dir, &paths.version_dir) {
        Ok(()) => true,
        Err(error) => {
            let published_entry_exists = entry_path.try_exists().map_err(|_| {
                PinnedRuntimeInstallError::new("checking a concurrently published pinned runtime")
            })?;
            let published_sentinel = read_sentinel(&paths.sentinel_path);
            if published_entry_exists
                && published_sentinel
                    .as_deref()
                    .is_some_and(|value| value.trim() == input.version)
            {
                false
            } else {
                let _ = error;
                return Err(PinnedRuntimeInstallError::new("publishing the pinned runtime").into());
            }
        }
    };
    if !published {
        (input.validate)(paths.clone()).await?;
    }
    drop(staging);
    Ok(paths)
}

pub async fn ensure_pinned_runtime_installed(
    input: PinnedRuntimeInstallInput,
) -> Result<PinnedRuntimePaths, PinnedRuntimeError> {
    let _permit = PINNED_RUNTIME_INSTALL_LOCK
        .acquire()
        .await
        .map_err(|_| PinnedRuntimeInstallError::new("checking the pinned runtime"))?;
    install_pinned_runtime(input).await
}

pub fn launcher_records(launchers: &[String]) -> String {
    let mut records = String::from("\n");
    for launcher in launchers {
        records.push_str(launcher);
        records.push('\n');
    }
    records
}

fn is_windows_path_text(value: &str) -> bool {
    value.starts_with('\\')
        || value.contains('\\')
        || (value.len() >= 2
            && value.as_bytes()[0].is_ascii_alphabetic()
            && value.as_bytes()[1] == b':')
}

fn is_absolute_path(value: &str) -> bool {
    if value.starts_with('/') {
        return true;
    }
    if value.starts_with("\\\\") {
        return true;
    }
    if value.starts_with('\\') {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn normalize_path(input: &str) -> String {
    let windows = is_windows_path_text(input);
    let mut segments: Vec<&str> = Vec::new();
    if !windows {
        let root = input.starts_with('/');
        for part in input.split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                if segments.last().is_some_and(|last| *last != "..") {
                    segments.pop();
                } else if !root {
                    segments.push(part);
                }
            } else {
                segments.push(part);
            }
        }
        if root {
            format!("/{}", segments.join("/"))
        } else if segments.is_empty() {
            ".".to_string()
        } else {
            segments.join("/")
        }
    } else {
        let bytes = input.as_bytes();
        let is_unc = input.starts_with("\\\\");
        let drive = (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
            .then(|| &input[..2]);
        let has_drive_root = drive.is_some()
            && bytes
                .get(2)
                .is_some_and(|byte| *byte == b'\\' || *byte == b'/');
        let root = is_unc || has_drive_root || input.starts_with('\\') || input.starts_with('/');
        let mut prefix = String::new();
        let rest: String = if is_unc {
            let without_prefix = input.trim_start_matches('\\');
            let mut parts = without_prefix.split(['\\', '/']);
            let server = parts.next().unwrap_or("");
            let share = parts.next().unwrap_or("");
            prefix = format!("\\\\{server}\\{share}");
            parts.collect::<Vec<_>>().join("\\")
        } else if let Some(drive) = drive {
            prefix = drive.to_string();
            if has_drive_root {
                input[3..].to_string()
            } else {
                input[2..].to_string()
            }
        } else if root {
            input.trim_start_matches(['\\', '/']).to_string()
        } else {
            input.to_string()
        };
        for part in rest.split(['\\', '/']) {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                if segments.last().is_some_and(|last| *last != "..") {
                    segments.pop();
                } else if !root {
                    segments.push(part);
                }
            } else {
                segments.push(part);
            }
        }
        let joined = segments.join("\\");
        if is_unc {
            if joined.is_empty() {
                prefix
            } else {
                format!("{prefix}\\{joined}")
            }
        } else if drive.is_some() {
            if has_drive_root {
                format!("{prefix}\\{joined}")
            } else {
                format!("{prefix}{joined}")
            }
        } else if root {
            format!("\\{joined}")
        } else if joined.is_empty() {
            ".".to_string()
        } else {
            joined
        }
    }
}

fn resolve_path(cwd: &str, path: &str) -> String {
    if is_absolute_path(path) {
        return normalize_path(path);
    }
    let windows = is_windows_path_text(cwd) || is_windows_path_text(path);
    let separator = if windows { '\\' } else { '/' };
    let base = normalize_path(cwd);
    if base.ends_with(separator) {
        normalize_path(&format!("{base}{path}"))
    } else {
        normalize_path(&format!("{base}{separator}{path}"))
    }
}

fn join_path(base: &str, child: &str) -> String {
    resolve_path(base, child)
}

fn split_root_and_segments(path: &str) -> (String, Vec<String>, bool) {
    let windows = is_windows_path_text(path);
    if !windows {
        let root = path.starts_with('/');
        let rest = if root { &path[1..] } else { path };
        let segments = rest
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(str::to_string)
            .collect();
        return (
            if root { "/".to_string() } else { String::new() },
            segments,
            root,
        );
    }
    if let Some(rest) = path.strip_prefix("\\\\") {
        let mut parts = rest.split('\\');
        let server = parts.next().unwrap_or("");
        let share = parts.next().unwrap_or("");
        let root = format!("\\\\{server}\\{share}");
        let segments = parts
            .filter(|segment| !segment.is_empty())
            .map(str::to_string)
            .collect();
        return (root.to_ascii_lowercase(), segments, true);
    }
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = path[..2].to_ascii_uppercase();
        let has_root = bytes.get(2).is_some_and(|byte| *byte == b'\\');
        let rest = if has_root {
            &path[3..]
        } else if bytes.len() > 2 {
            &path[2..]
        } else {
            ""
        };
        let segments = rest
            .split('\\')
            .filter(|segment| !segment.is_empty())
            .map(str::to_string)
            .collect();
        return (drive, segments, has_root);
    }
    if let Some(rest) = path.strip_prefix('\\') {
        let segments = rest
            .split('\\')
            .filter(|segment| !segment.is_empty())
            .map(str::to_string)
            .collect();
        return ("\\".to_string(), segments, true);
    }
    let segments = path
        .split('\\')
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    (String::new(), segments, false)
}

fn relative_path(from: &str, to: &str) -> String {
    let from_normalized = normalize_path(from);
    let to_normalized = normalize_path(to);
    let (from_root, from_segments, _) = split_root_and_segments(&from_normalized);
    let (to_root, to_segments, _) = split_root_and_segments(&to_normalized);
    let windows = is_windows_path_text(&from_normalized) || is_windows_path_text(&to_normalized);
    if from_root != to_root {
        return to_normalized;
    }
    let mut common = 0usize;
    while common < from_segments.len() && common < to_segments.len() {
        let equal = if windows {
            from_segments[common].eq_ignore_ascii_case(&to_segments[common])
        } else {
            from_segments[common] == to_segments[common]
        };
        if !equal {
            break;
        }
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_segments.len() {
        parts.push("..".to_string());
    }
    for segment in &to_segments[common..] {
        parts.push(segment.clone());
    }
    let separator = if windows { '\\' } else { '/' };
    if parts.is_empty() {
        String::new()
    } else {
        parts.join(&separator.to_string())
    }
}

fn resolved_for_compare(path: &str) -> String {
    if is_absolute_path(path) {
        normalize_path(path)
    } else {
        let cwd = std::env::current_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ".".to_string());
        resolve_path(&cwd, path)
    }
}

pub fn launcher_owns_versions_dir(versions_dir: &str, candidate: &str) -> bool {
    let versions_dir = resolved_for_compare(versions_dir);
    let candidate = resolved_for_compare(candidate);
    let relative = relative_path(&versions_dir, &candidate);
    !relative.is_empty() && !relative.starts_with("..") && !is_absolute_path(&relative)
}

fn environment_value<'a>(
    environment: &'a [(String, Option<String>)],
    name: &str,
    case_insensitive: bool,
) -> Option<&'a str> {
    environment
        .iter()
        .find(|(key, _)| {
            if case_insensitive {
                key.eq_ignore_ascii_case(name)
            } else {
                key == name
            }
        })
        .and_then(|(_, value)| value.as_deref())
}

fn is_executable_file(path: &str, platform_is_windows: bool) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    if platform_is_windows {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

pub fn resolve_launcher_path(
    invoked_as: &str,
    cwd: &str,
    environment: &[(String, Option<String>)],
    platform: &str,
) -> Option<String> {
    if invoked_as.contains('/') || invoked_as.contains('\\') {
        return Some(resolve_path(cwd, invoked_as));
    }
    let platform_is_windows = platform == "win32";
    let delimiter = if platform_is_windows { ';' } else { ':' };
    let search_path = environment_value(environment, "PATH", platform_is_windows).unwrap_or("");
    for directory in search_path.split(delimiter) {
        if directory.is_empty() && (platform_is_windows || search_path.is_empty()) {
            continue;
        }
        let base = resolve_path(cwd, if directory.is_empty() { "." } else { directory });
        let candidate = join_path(&base, invoked_as);
        if is_executable_file(&candidate, platform_is_windows) {
            return Some(candidate);
        }
    }
    None
}

pub fn record_pinned_runtime_launcher(base_dir: &str, launcher: &str) -> std::io::Result<()> {
    let launchers_file = Path::new(base_dir)
        .join(PINNED_RUNTIME_DIR)
        .join(PINNED_RUNTIME_LAUNCHERS_FILE);
    let cwd = std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_string());
    let launcher = resolve_path(&cwd, launcher);
    let recorded = std::fs::read_to_string(&launchers_file).unwrap_or_default();
    if recorded.split('\n').any(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        line == launcher
    }) {
        return Ok(());
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&launchers_file)?;
    file.write_all(launcher_records(&[launcher]).as_bytes())
}

pub fn is_version_executable(versions_dir: &str, candidate: &str) -> bool {
    let versions_dir = resolved_for_compare(versions_dir);
    let candidate = resolved_for_compare(candidate);
    let relative = relative_path(&versions_dir, &candidate);
    if is_absolute_path(&relative) {
        return false;
    }
    let windows = is_windows_path_text(&versions_dir);
    let separator = if windows { '\\' } else { '/' };
    let parts: Vec<&str> = relative.split(separator).collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[0].starts_with("..") {
        return false;
    }
    let executable = parts[1].to_ascii_lowercase();
    executable == "t3" || executable == "t3.exe"
}

pub fn windows_shim_target(contents: &str) -> Option<String> {
    for line in contents.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(rest) = line.strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        if end > 0 {
            return Some(rest[..end].to_string());
        }
    }
    None
}

pub fn generated_windows_shim_target(contents: &str) -> Option<String> {
    let after_first_line = contents
        .strip_prefix("@echo off\r\n")
        .or_else(|| contents.strip_prefix("@echo off\n"))?;
    let rest = after_first_line.strip_prefix('"')?;
    let end = rest.find('"')?;
    if end == 0 {
        return None;
    }
    let target = &rest[..end];
    let after_target = &rest[end + 1..];
    let remainder = after_target.strip_prefix(" %*")?;
    if !remainder.chars().all(char::is_whitespace) {
        return None;
    }
    Some(target.to_string())
}

pub fn posix_launcher_script(executable: &str) -> String {
    format!(
        "#!/bin/sh\nexec '{}' \"$@\"\n",
        executable.replace('\'', "'\\''")
    )
}

pub fn read_posix_launcher_target(launcher: &str) -> Option<String> {
    let metadata = std::fs::metadata(launcher).ok()?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return None;
    }
    parse_posix_launcher_script(&std::fs::read_to_string(launcher).ok()?)
}

/// The executable a `posix_launcher_script` runs; `None` for any other file.
pub fn parse_posix_launcher_script(contents: &str) -> Option<String> {
    let prefix = "#!/bin/sh\nexec '";
    let suffix = "' \"$@\"\n";
    let inner = contents.strip_prefix(prefix)?.strip_suffix(suffix)?;
    let mut result = String::new();
    let mut index = 0usize;
    while index < inner.len() {
        if inner[index..].starts_with("'\\''") {
            result.push('\'');
            index += 4;
            continue;
        }
        let character = inner[index..].chars().next()?;
        if character == '\'' {
            return None;
        }
        result.push(character);
        index += character.len_utf8();
    }
    Some(result)
}

fn real_path(path: &str) -> Option<String> {
    let canonical = std::fs::canonicalize(path).ok()?;
    let value = canonical.to_string_lossy().into_owned();
    #[cfg(windows)]
    {
        if let Some(stripped) = value.strip_prefix("\\\\?\\") {
            if stripped.as_bytes().get(1) == Some(&b':') {
                return Some(stripped.to_string());
            }
            if let Some(unc) = stripped.strip_prefix("UNC\\") {
                return Some(format!("\\\\{unc}"));
            }
        }
    }
    Some(value)
}

fn parent_dir(path: &str) -> String {
    let normalized = normalize_path(path);
    let windows = is_windows_path_text(&normalized);
    let separator = if windows { '\\' } else { '/' };
    if let Some(position) = normalized.rfind(separator) {
        if position == 0 {
            return separator.to_string();
        }
        if windows && position == 2 && normalized.as_bytes()[1] == b':' {
            return format!("{}\\", &normalized[..2]);
        }
        return normalized[..position].to_string();
    }
    ".".to_string()
}

pub fn find_posix_launcher(
    launched_as: &str,
    versions_dir: &str,
    cwd: &str,
    environment: &[(String, Option<String>)],
    home_directory: &str,
) -> Option<String> {
    if let Ok(link_target) = std::fs::read_link(launched_as) {
        let link_target = link_target.to_string_lossy();
        let directory = parent_dir(launched_as);
        let resolved = resolve_path(&directory, &link_target);
        return is_version_executable(versions_dir, &resolved).then(|| launched_as.to_string());
    }
    let executable = real_path(launched_as)?;
    let real_versions_dir = real_path(versions_dir)?;
    if !is_version_executable(&real_versions_dir, &executable) {
        return None;
    }
    let launchers_file = join_path(&parent_dir(versions_dir), PINNED_RUNTIME_LAUNCHERS_FILE);
    let recorded = std::fs::read_to_string(&launchers_file).unwrap_or_default();
    let search_path = environment_value(environment, "PATH", false).unwrap_or("");
    let mut candidates: Vec<String> = Vec::new();
    if !search_path.is_empty() {
        for directory in search_path.split(':') {
            let base = resolve_path(cwd, if directory.is_empty() { "." } else { directory });
            candidates.push(join_path(&base, "t3"));
        }
    }
    let install_bin_dir = environment_value(environment, "ORTRES_INSTALL_BIN_DIR", false)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| join_path(&join_path(home_directory, ".local"), "bin"));
    candidates.push(join_path(&install_bin_dir, "t3"));
    for record in recorded.split('\n') {
        let record = record.strip_suffix('\r').unwrap_or(record);
        candidates.push(record.to_string());
    }
    for candidate in candidates {
        if !is_absolute_path(&candidate) {
            continue;
        }
        let Some(script) = real_path(&candidate) else {
            continue;
        };
        if !is_executable_file(&script, false) {
            continue;
        }
        let Some(target) = read_posix_launcher_target(&script) else {
            continue;
        };
        if real_path(&target).as_deref() == Some(executable.as_str()) {
            return Some(script);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::collections::HashMap;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};
    use std::time::Duration;

    use futures::stream::{BoxStream, Stream};
    use sha2::{Digest, Sha256};
    use tempfile::tempdir;

    use super::*;
    use crate::cloud::pinned_runtime::{
        PINNED_RUNTIME_ARCHIVE_FILE, PinnedRuntimeHttpClient, PinnedRuntimeHttpError,
        PinnedRuntimeHttpResponse, PinnedRuntimeProgressCallback, PinnedRuntimeRunner,
        PinnedRuntimeValidateFn, pinned_runtime_command,
    };
    use crate::process_runner::{ProcessRunError, ProcessRunInput, ProcessRunOutput};

    const VERSION: &str = "1.2.3";
    const ARCHIVE_BYTES: &[u8] = b"not really a tarball";

    fn archive_name() -> String {
        format!("t3-{VERSION}-linux-x64.tar.gz")
    }

    fn valid_checksums() -> String {
        let digest = hex::encode(Sha256::digest(ARCHIVE_BYTES));
        format!("{digest}  {}\n", archive_name())
    }

    fn url_path(url: &str) -> &str {
        let without_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
        let path = without_scheme
            .find('/')
            .map_or("", |index| &without_scheme[index..]);
        path.split(['?', '#']).next().unwrap_or("")
    }

    fn bytes_response(status: u16, body: Vec<u8>) -> PinnedRuntimeHttpResponse {
        PinnedRuntimeHttpResponse::from_bytes(status, HashMap::new(), body)
    }

    fn release_http_client(
        checksums: String,
        requests: Arc<Mutex<Vec<String>>>,
    ) -> PinnedRuntimeHttpClient {
        let archive_name = archive_name();
        PinnedRuntimeHttpClient::new(move |url, _range| {
            requests.lock().unwrap().push(url.clone());
            let response: Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError> =
                if url_path(&url).ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")) {
                    Ok(bytes_response(200, checksums.clone().into_bytes()))
                } else if url_path(&url).ends_with(&format!("/{archive_name}")) {
                    Ok(bytes_response(200, ARCHIVE_BYTES.to_vec()))
                } else {
                    Ok(bytes_response(404, Vec::new()))
                };
            Box::pin(async move { response })
        })
    }

    fn ok_validate() -> PinnedRuntimeValidateFn {
        Arc::new(|_| Box::pin(async { Ok::<(), PinnedRuntimeError>(()) }))
    }

    fn extracting_runner(commands: Arc<Mutex<Vec<String>>>) -> PinnedRuntimeRunner {
        PinnedRuntimeRunner::new(move |input: ProcessRunInput| {
            commands.lock().unwrap().push(input.command.clone());
            assert_eq!(input.command, "tar");
            let staging_dir = input
                .args
                .windows(2)
                .find(|pair| pair[0] == "-C")
                .map(|pair| pair[1].clone())
                .expect("-C staging directory");
            std::fs::write(Path::new(&staging_dir).join("t3"), b"#!/bin/sh\n")
                .expect("write extracted entry");
            let output = ProcessRunOutput {
                stdout: String::new(),
                stderr: String::new(),
                code: Some(0),
                timed_out: false,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: false,
                stderr_invalid_utf8: false,
            };
            Box::pin(async move { Ok::<ProcessRunOutput, ProcessRunError>(output) })
        })
    }

    fn install_input(
        base_dir: &str,
        checksums: String,
        requests: Arc<Mutex<Vec<String>>>,
        commands: Arc<Mutex<Vec<String>>>,
        validate: PinnedRuntimeValidateFn,
    ) -> PinnedRuntimeInstallInput {
        PinnedRuntimeInstallInput {
            base_dir: base_dir.to_string(),
            version: VERSION.to_string(),
            platform: "linux".to_string(),
            arch: "x64".to_string(),
            release_base_url: Some("https://releases.example/download".to_string()),
            require_published_release: None,
            http_client: release_http_client(checksums, requests),
            runner: extracting_runner(commands),
            validate,
            on_progress: None,
            retry_delay_ms: Some(1),
            stall_timeout_ms: Some(1_000),
        }
    }

    fn into_install_error(error: PinnedRuntimeError) -> PinnedRuntimeInstallError {
        match error {
            PinnedRuntimeError::Install(error) => error,
            other => panic!("expected install error, got {other}"),
        }
    }

    fn write_executable(path: &Path, contents: &[u8]) {
        std::fs::write(path, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(path, permissions).unwrap();
        }
    }

    struct ChunkThenPending {
        chunk: Option<Vec<u8>>,
        dropped: Arc<AtomicBool>,
    }

    impl Stream for ChunkThenPending {
        type Item = Result<Vec<u8>, PinnedRuntimeHttpError>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if let Some(chunk) = self.chunk.take() {
                return Poll::Ready(Some(Ok(chunk)));
            }
            Poll::Pending
        }
    }

    impl Drop for ChunkThenPending {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn is_version_executable_accepts_only_version_t3() {
        assert!(is_version_executable(
            "C:\\t3\\versions",
            "C:\\t3\\versions\\1.0.0\\t3.exe"
        ));
        assert!(!is_version_executable("C:\\t3\\versions", "D:\\t3.exe"));
        assert!(!is_version_executable(
            "C:\\t3\\versions",
            "C:\\t3\\versions\\1.0.0\\node.exe"
        ));
    }

    #[test]
    fn launcher_helpers_handle_paths_and_windows_shims() {
        assert_eq!(
            launcher_records(&["/opt/t3".to_string(), "/usr/bin/t3".to_string()]),
            "\n/opt/t3\n/usr/bin/t3\n"
        );
        assert!(launcher_owns_versions_dir(
            "/root/runtime/versions",
            "/root/runtime/versions/1.0.0/t3"
        ));
        assert!(!launcher_owns_versions_dir(
            "/root/runtime/versions",
            "/root/runtime/bin/t3"
        ));
        assert_eq!(
            windows_shim_target("junk\n\"C:\\t3.exe\" %*\n"),
            Some("C:\\t3.exe".to_string())
        );
        assert_eq!(
            generated_windows_shim_target("@echo off\r\n\"C:\\t3.exe\" %*  \r\n"),
            Some("C:\\t3.exe".to_string())
        );
        assert_eq!(
            generated_windows_shim_target("@echo off\r\n\"C:\\t3.exe\" %* extra"),
            None
        );
        assert_eq!(
            posix_launcher_script("/tmp/it's t3"),
            "#!/bin/sh\nexec '/tmp/it'\\''s t3' \"$@\"\n"
        );
    }

    #[tokio::test]
    async fn installs_verified_release_archive_as_runtime_executable() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let final_paths = pinned_runtime_paths(&base_dir, VERSION, "linux");
        let validate_final_paths = final_paths.clone();
        let validate: PinnedRuntimeValidateFn = Arc::new(move |paths| {
            let final_paths = validate_final_paths.clone();
            Box::pin(async move {
                assert!(Path::new(&paths.entry_path).exists());
                assert!(!Path::new(&final_paths.version_dir).exists());
                Ok(())
            })
        });

        let paths = install_pinned_runtime(install_input(
            &base_dir,
            valid_checksums(),
            Arc::clone(&requests),
            Arc::clone(&commands),
            validate,
        ))
        .await
        .unwrap();

        assert_eq!(paths.version_dir, final_paths.version_dir);
        assert_eq!(paths.entry_path, final_paths.entry_path);
        assert_eq!(paths.sentinel_path, final_paths.sentinel_path);
        assert!(Path::new(&paths.entry_path).exists());
        assert_eq!(
            std::fs::read_to_string(&paths.sentinel_path).unwrap(),
            format!("{VERSION}\n")
        );
        assert!(
            !Path::new(&paths.version_dir)
                .join(PINNED_RUNTIME_ARCHIVE_FILE)
                .exists()
        );
        let (command, args) = pinned_runtime_command(&paths);
        assert_eq!(command, paths.entry_path);
        assert!(args.is_empty());
        assert_eq!(*commands.lock().unwrap(), vec!["tar".to_string()]);
        assert_eq!(
            *requests.lock().unwrap(),
            vec![
                format!(
                    "https://releases.example/download/v{VERSION}/{CLI_RELEASE_CHECKSUMS_FILE}"
                ),
                format!(
                    "https://releases.example/download/v{VERSION}/{}",
                    archive_name()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn cleans_up_interrupted_download_without_verification_or_extraction() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let validated = Arc::new(AtomicBool::new(false));
        let stream_dropped = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());
        let checksums = valid_checksums();
        let archive_name = archive_name();
        let http_client = {
            let requests = Arc::clone(&requests);
            let stream_dropped = Arc::clone(&stream_dropped);
            PinnedRuntimeHttpClient::new(move |url, _range| {
                requests.lock().unwrap().push(url.clone());
                let response: Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError> =
                    if url_path(&url).ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")) {
                        Ok(bytes_response(200, checksums.clone().into_bytes()))
                    } else if url_path(&url).ends_with(&format!("/{archive_name}")) {
                        let stream = ChunkThenPending {
                            chunk: Some(b"abcd".to_vec()),
                            dropped: Arc::clone(&stream_dropped),
                        };
                        Ok(PinnedRuntimeHttpResponse::from_stream(
                            200,
                            HashMap::new(),
                            Box::pin(stream)
                                as BoxStream<'static, Result<Vec<u8>, PinnedRuntimeHttpError>>,
                        ))
                    } else {
                        Ok(bytes_response(404, Vec::new()))
                    };
                Box::pin(async move { response })
            })
        };
        let progress = Arc::new(Mutex::new(Vec::new()));
        let on_progress: PinnedRuntimeProgressCallback = {
            let progress = Arc::clone(&progress);
            let notify = Arc::clone(&notify);
            Arc::new(move |event| {
                let first_chunk =
                    matches!(event, PinnedRuntimeProgress::Download { received: 4, .. });
                progress.lock().unwrap().push(event);
                if first_chunk {
                    notify.notify_one();
                }
            })
        };
        let validate_validated = Arc::clone(&validated);
        let validate: PinnedRuntimeValidateFn = Arc::new(move |_| {
            validate_validated.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        });
        let mut input = install_input(
            &base_dir,
            valid_checksums(),
            Arc::clone(&requests),
            Arc::clone(&commands),
            validate,
        );
        input.http_client = http_client;
        input.on_progress = Some(on_progress);
        input.stall_timeout_ms = Some(60_000);
        let handle = tokio::spawn(install_pinned_runtime(input));

        notify.notified().await;
        let versions_dir = pinned_runtime_versions_dir(&base_dir);
        let entry_count = || {
            std::fs::read_dir(&versions_dir)
                .map(|entries| entries.count())
                .unwrap_or(0)
        };
        assert_eq!(entry_count(), 0);

        handle.abort();
        let joined = handle.await;
        assert!(joined.is_err());
        assert!(joined.unwrap_err().is_cancelled());
        assert!(stream_dropped.load(Ordering::SeqCst));
        assert!(!validated.load(Ordering::SeqCst));
        assert!(commands.lock().unwrap().is_empty());
        assert_eq!(entry_count(), 0);
        let recorded = progress.lock().unwrap().clone();
        assert!(
            recorded
                .iter()
                .all(|event| matches!(event, PinnedRuntimeProgress::Download { .. }))
        );
        assert!(matches!(
            recorded.last(),
            Some(PinnedRuntimeProgress::Download {
                received: 4,
                total: None,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn reports_release_listing_unserved_archive_as_unpublished() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        for (status, expected) in [(404u16, true), (403, false)] {
            let requests = Arc::new(Mutex::new(Vec::new()));
            let commands = Arc::new(Mutex::new(Vec::new()));
            let validated = Arc::new(AtomicBool::new(false));
            let http_client = {
                let requests = Arc::clone(&requests);
                PinnedRuntimeHttpClient::new(move |url, _range| {
                    requests.lock().unwrap().push(url.clone());
                    let response: Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError> =
                        if url_path(&url).ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")) {
                            Ok(bytes_response(200, valid_checksums().into_bytes()))
                        } else {
                            Ok(bytes_response(status, Vec::new()))
                        };
                    Box::pin(async move { response })
                })
            };
            let validate_validated = Arc::clone(&validated);
            let validate: PinnedRuntimeValidateFn = Arc::new(move |_| {
                validate_validated.store(true, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            });
            let mut input = install_input(
                &base_dir,
                valid_checksums(),
                Arc::clone(&requests),
                Arc::clone(&commands),
                validate,
            );
            input.http_client = http_client;
            input.release_base_url = Some("https://updates.example.com/404/t3code".to_string());

            let error = install_pinned_runtime(input).await.unwrap_err();
            assert_eq!(is_unpublished_release(&error), expected);
            assert!(is_pinned_runtime_install_error(&error));
            assert!(!validated.load(Ordering::SeqCst));
        }
    }

    #[tokio::test]
    async fn reconnects_and_resumes_a_download_that_trickles_below_the_speed_floor() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let recorded = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let checksums = valid_checksums();
        let archive_name = archive_name();
        let http_client = PinnedRuntimeHttpClient::new({
            let recorded = Arc::clone(&recorded);
            move |url, range| {
                recorded.lock().unwrap().push((url.clone(), range.clone()));
                let response =
                    if url_path(&url).ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")) {
                        Ok(bytes_response(200, checksums.clone().into_bytes()))
                    } else if range.is_none() {
                        let trickle = futures::stream::unfold(
                            (ARCHIVE_BYTES.to_vec(), 0usize),
                            |(body, index)| async move {
                                if index >= body.len() {
                                    return None;
                                }
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                Some((
                                    Ok::<_, PinnedRuntimeHttpError>(vec![body[index]]),
                                    (body, index + 1),
                                ))
                            },
                        );
                        Ok(PinnedRuntimeHttpResponse::from_stream(
                            200,
                            HashMap::new(),
                            futures::StreamExt::boxed(trickle),
                        ))
                    } else {
                        let start: usize = range
                            .as_deref()
                            .unwrap_or_default()
                            .trim_start_matches("bytes=")
                            .trim_end_matches('-')
                            .parse()
                            .unwrap();
                        let mut headers = HashMap::new();
                        headers.insert(
                            "Content-Range".to_string(),
                            format!(
                                "bytes {start}-{}/{total}",
                                ARCHIVE_BYTES.len() - 1,
                                total = ARCHIVE_BYTES.len()
                            ),
                        );
                        Ok(PinnedRuntimeHttpResponse::from_bytes(
                            206,
                            headers,
                            ARCHIVE_BYTES[start..].to_vec(),
                        ))
                    };
                Box::pin(async move { response })
            }
        });
        let progress = Arc::new(Mutex::new(Vec::new()));
        let on_progress: PinnedRuntimeProgressCallback = {
            let progress = Arc::clone(&progress);
            Arc::new(move |event| progress.lock().unwrap().push(event))
        };
        let mut input = install_input(
            &base_dir,
            valid_checksums(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            ok_validate(),
        );
        input.http_client = http_client;
        input.on_progress = Some(on_progress);
        input.retry_delay_ms = Some(1);
        input.stall_timeout_ms = Some(500);
        install_pinned_runtime(input).await.unwrap();

        let archive_requests: Vec<_> = recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| url_path(url).ends_with(&format!("/{archive_name}")))
            .cloned()
            .collect();
        assert_eq!(archive_requests.len(), 2, "{archive_requests:?}");
        assert!(archive_requests[0].1.is_none());
        let resumed = archive_requests[1].1.as_deref().unwrap();
        assert!(resumed.starts_with("bytes="), "{resumed}");
        assert!(progress.lock().unwrap().iter().any(|event| matches!(
            event,
            PinnedRuntimeProgress::Download {
                bytes_per_second: Some(_),
                ..
            }
        )));
    }

    #[tokio::test]
    async fn leaves_a_normal_download_alone() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let recorded = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let checksums = valid_checksums();
        let archive_name = archive_name();
        let http_client = PinnedRuntimeHttpClient::new({
            let recorded = Arc::clone(&recorded);
            move |url, range| {
                recorded.lock().unwrap().push((url.clone(), range.clone()));
                let response =
                    if url_path(&url).ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")) {
                        Ok(bytes_response(200, checksums.clone().into_bytes()))
                    } else {
                        Ok(bytes_response(200, ARCHIVE_BYTES.to_vec()))
                    };
                Box::pin(async move { response })
            }
        });
        let mut input = install_input(
            &base_dir,
            valid_checksums(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            ok_validate(),
        );
        input.http_client = http_client;
        input.stall_timeout_ms = Some(500);
        install_pinned_runtime(input).await.unwrap();
        let archive_requests = recorded
            .lock()
            .unwrap()
            .iter()
            .filter(|(url, _)| url_path(url).ends_with(&format!("/{archive_name}")))
            .count();
        assert_eq!(archive_requests, 1);
    }

    #[tokio::test]
    async fn retries_download_answered_with_gateway_timeout() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let http_client = {
            let requests = Arc::clone(&requests);
            PinnedRuntimeHttpClient::new(move |url, _range| {
                let first_request = {
                    let mut recorded = requests.lock().unwrap();
                    recorded.push(url.clone());
                    recorded.len() == 1
                };
                let response: Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError> =
                    if first_request {
                        Ok(bytes_response(504, Vec::new()))
                    } else if url_path(&url).ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")) {
                        Ok(bytes_response(200, valid_checksums().into_bytes()))
                    } else {
                        Ok(bytes_response(200, ARCHIVE_BYTES.to_vec()))
                    };
                Box::pin(async move { response })
            })
        };
        let mut input = install_input(
            &base_dir,
            valid_checksums(),
            Arc::clone(&requests),
            commands,
            ok_validate(),
        );
        input.http_client = http_client;

        let paths = ensure_pinned_runtime_installed(input).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&paths.sentinel_path).unwrap(),
            format!("{VERSION}\n")
        );
        let recorded = requests.lock().unwrap();
        assert_eq!(
            recorded
                .iter()
                .filter(|url| url.ends_with(&format!("/{CLI_RELEASE_CHECKSUMS_FILE}")))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn fails_at_once_when_release_host_cannot_be_reached() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let requests = Arc::new(AtomicUsize::new(0));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let validated = Arc::new(AtomicBool::new(false));
        let http_client = {
            let requests = Arc::clone(&requests);
            PinnedRuntimeHttpClient::new(move |_url, _range| {
                requests.fetch_add(1, Ordering::SeqCst);
                let response: Result<PinnedRuntimeHttpResponse, PinnedRuntimeHttpError> =
                    Err(PinnedRuntimeHttpError::Transport {
                        message: "unreachable".to_string(),
                    });
                Box::pin(async move { response })
            })
        };
        let validate_validated = Arc::clone(&validated);
        let validate: PinnedRuntimeValidateFn = Arc::new(move |_| {
            validate_validated.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        });
        let mut input = install_input(
            &base_dir,
            valid_checksums(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::clone(&commands),
            validate,
        );
        input.http_client = http_client;

        let error = install_pinned_runtime(input).await.unwrap_err();
        assert!(is_pinned_runtime_install_error(&error));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert!(commands.lock().unwrap().is_empty());
        assert!(!validated.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn refuses_archive_whose_checksum_does_not_match_release() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let validated = Arc::new(AtomicBool::new(false));
        let validate_validated = Arc::clone(&validated);
        let validate: PinnedRuntimeValidateFn = Arc::new(move |_| {
            validate_validated.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        });

        let error = install_pinned_runtime(install_input(
            &base_dir,
            format!("{}  {}\n", "0".repeat(64), archive_name()),
            requests,
            Arc::clone(&commands),
            validate,
        ))
        .await
        .unwrap_err();

        assert!(is_pinned_runtime_install_error(&error));
        assert_eq!(
            into_install_error(error).step,
            "verifying the t3 release archive checksum"
        );
        assert!(commands.lock().unwrap().is_empty());
        assert!(!validated.load(Ordering::SeqCst));
        assert_eq!(
            std::fs::read_dir(pinned_runtime_versions_dir(&base_dir))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn validates_staging_tree_before_atomic_publish() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let final_paths = pinned_runtime_paths(&base_dir, VERSION, "linux");
        let validated_dir = Arc::new(Mutex::new(String::new()));
        let validate: PinnedRuntimeValidateFn = {
            let validated_dir = Arc::clone(&validated_dir);
            let final_paths = final_paths.clone();
            Arc::new(move |staging| {
                let validated_dir = Arc::clone(&validated_dir);
                let final_paths = final_paths.clone();
                Box::pin(async move {
                    *validated_dir.lock().unwrap() = staging.version_dir.clone();
                    assert!(!Path::new(&final_paths.version_dir).exists());
                    assert!(Path::new(&staging.entry_path).exists());
                    Ok(())
                })
            })
        };

        let installed = ensure_pinned_runtime_installed(install_input(
            &base_dir,
            valid_checksums(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            validate,
        ))
        .await
        .unwrap();

        assert_ne!(*validated_dir.lock().unwrap(), final_paths.version_dir);
        assert_eq!(installed.version_dir, final_paths.version_dir);
        assert_eq!(installed.entry_path, final_paths.entry_path);
        assert_eq!(installed.sentinel_path, final_paths.sentinel_path);
        assert!(Path::new(&final_paths.entry_path).exists());
        assert_eq!(
            std::fs::read_to_string(&final_paths.sentinel_path).unwrap(),
            format!("{VERSION}\n")
        );
    }

    #[tokio::test]
    async fn removes_staging_and_leaves_no_final_runtime_when_validation_fails() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let final_paths = pinned_runtime_paths(&base_dir, VERSION, "linux");
        let validate: PinnedRuntimeValidateFn = Arc::new(|_| {
            Box::pin(async {
                Err(PinnedRuntimeError::Install(PinnedRuntimeInstallError::new(
                    "validating the staged runtime",
                )))
            })
        });

        let error = ensure_pinned_runtime_installed(install_input(
            &base_dir,
            valid_checksums(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            validate,
        ))
        .await
        .unwrap_err();

        assert_eq!(
            into_install_error(error).step,
            "validating the staged runtime"
        );
        assert!(!Path::new(&final_paths.version_dir).exists());
        let versions_dir = pinned_runtime_versions_dir(&base_dir);
        let staging_entries = std::fs::read_dir(&versions_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(PINNED_RUNTIME_STAGING_PREFIX)
            })
            .count();
        assert_eq!(staging_entries, 0);
    }

    #[tokio::test]
    async fn replaces_incomplete_pinned_runtime() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let final_paths = pinned_runtime_paths(&base_dir, VERSION, "linux");
        std::fs::create_dir_all(&final_paths.version_dir).unwrap();
        std::fs::write(
            Path::new(&final_paths.version_dir).join("partial"),
            b"incomplete\n",
        )
        .unwrap();

        ensure_pinned_runtime_installed(install_input(
            &base_dir,
            valid_checksums(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            ok_validate(),
        ))
        .await
        .unwrap();

        assert!(!Path::new(&final_paths.version_dir).join("partial").exists());
        assert!(Path::new(&final_paths.entry_path).exists());
    }

    #[tokio::test]
    async fn reuses_cached_runtime_under_mirror_only_while_listed() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let cached = pinned_runtime_paths(&base_dir, VERSION, "linux");
        std::fs::create_dir_all(Path::new(&cached.entry_path).parent().unwrap()).unwrap();
        std::fs::write(&cached.entry_path, b"#!/bin/sh\n").unwrap();
        std::fs::write(&cached.sentinel_path, format!("{VERSION}\n")).unwrap();
        let release_base_url = "https://updates.example.com/t3code/?token=abc";

        let mut withdrawn_input = install_input(
            &base_dir,
            String::new(),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            ok_validate(),
        );
        withdrawn_input.release_base_url = Some(release_base_url.to_string());
        withdrawn_input.require_published_release = Some(true);
        let withdrawn = install_pinned_runtime(withdrawn_input).await.unwrap_err();
        assert!(into_install_error(withdrawn).message.contains(&format!(
            "finding {} in the t3 release checksums",
            archive_name()
        )));

        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut listed_input = install_input(
            &base_dir,
            valid_checksums(),
            Arc::clone(&requests),
            Arc::new(Mutex::new(Vec::new())),
            ok_validate(),
        );
        listed_input.release_base_url = Some(release_base_url.to_string());
        listed_input.require_published_release = Some(true);
        let installed = ensure_pinned_runtime_installed(listed_input).await.unwrap();

        assert_eq!(installed.entry_path, cached.entry_path);
        assert_eq!(
            *requests.lock().unwrap(),
            vec![format!(
                "https://updates.example.com/t3code/v{VERSION}/{CLI_RELEASE_CHECKSUMS_FILE}?token=abc"
            )]
        );
    }

    #[tokio::test]
    async fn preserves_completed_runtime_when_validation_fails() {
        let dir = tempdir().unwrap();
        let base_dir = dir.path().to_string_lossy().into_owned();
        let final_paths = pinned_runtime_paths(&base_dir, VERSION, "linux");
        std::fs::create_dir_all(Path::new(&final_paths.entry_path).parent().unwrap()).unwrap();
        std::fs::write(&final_paths.entry_path, b"broken\n").unwrap();
        std::fs::write(&final_paths.sentinel_path, format!("{VERSION}\n")).unwrap();
        let validations = Arc::new(AtomicUsize::new(0));
        let validate: PinnedRuntimeValidateFn = {
            let validations = Arc::clone(&validations);
            Arc::new(move |paths| {
                let validations = Arc::clone(&validations);
                Box::pin(async move {
                    validations.fetch_add(1, Ordering::SeqCst);
                    let source = std::fs::read_to_string(&paths.entry_path).unwrap();
                    if source == "broken\n" {
                        return Err(PinnedRuntimeError::Install(PinnedRuntimeInstallError::new(
                            "validating the runtime",
                        )));
                    }
                    Ok(())
                })
            })
        };
        let requests = Arc::new(Mutex::new(Vec::new()));

        let error = ensure_pinned_runtime_installed(install_input(
            &base_dir,
            valid_checksums(),
            Arc::clone(&requests),
            Arc::new(Mutex::new(Vec::new())),
            validate,
        ))
        .await
        .unwrap_err();

        assert_eq!(into_install_error(error).step, "validating the runtime");
        assert_eq!(validations.load(Ordering::SeqCst), 1);
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(&final_paths.entry_path).unwrap(),
            "broken\n"
        );
    }

    #[test]
    fn resolves_empty_path_entry_against_cwd() {
        if cfg!(not(unix)) {
            return;
        }
        let dir = tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let launcher = Path::new(&root).join("t3");
        write_executable(&launcher, b"");
        let launcher_text = launcher.to_string_lossy().into_owned();
        let missing = Path::new(&root)
            .join("missing")
            .to_string_lossy()
            .into_owned();
        let lookup = |platform: &str, search_path: &str| {
            resolve_launcher_path(
                "t3",
                &root,
                &[("PATH".to_string(), Some(search_path.to_string()))],
                platform,
            )
        };

        assert_eq!(
            lookup("linux", &format!(":{missing}")),
            Some(launcher_text.clone())
        );
        assert_eq!(
            lookup("linux", &format!("{missing}:")),
            Some(launcher_text.clone())
        );
        assert_eq!(
            lookup("linux", &format!("{missing}::{missing}")),
            Some(launcher_text.clone())
        );
        assert_eq!(lookup("linux", ""), None);
        assert_eq!(lookup("win32", &format!(";{missing}")), None);
    }

    #[test]
    fn finds_launcher_script_through_empty_path_entry() {
        if cfg!(not(unix)) {
            return;
        }
        let dir = tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        let versions_dir = Path::new(&root)
            .join(".t3")
            .join("runtime")
            .join("versions");
        let executable = versions_dir.join("1.0.0").join("t3");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        write_executable(&executable, b"");
        let bin = Path::new(&root).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let launcher_path = bin.join("t3");
        let executable_text = executable.to_string_lossy().into_owned();
        write_executable(
            &launcher_path,
            posix_launcher_script(&executable_text).as_bytes(),
        );
        let expected = std::fs::canonicalize(&launcher_path)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let missing = Path::new(&root)
            .join("missing")
            .to_string_lossy()
            .into_owned();
        let lookup = |search_path: &str| {
            find_posix_launcher(
                &executable_text,
                &versions_dir.to_string_lossy(),
                &bin.to_string_lossy(),
                &[
                    ("PATH".to_string(), Some(search_path.to_string())),
                    ("ORTRES_INSTALL_BIN_DIR".to_string(), Some(missing.clone())),
                ],
                &root,
            )
        };

        assert_eq!(lookup(&format!(":{missing}")), Some(expected.clone()));
        assert_eq!(lookup(&format!("{missing}:")), Some(expected.clone()));
        assert_eq!(lookup(""), None);
    }
}
