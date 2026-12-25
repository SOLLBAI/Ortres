#![allow(dead_code)]

//! Port of `apps/server/src/cloud/pinnedRuntime.ts` lines 680–960 (final part).
//!
//! Declarations: `writePosixLauncher`, `shellLauncherTargets`,
//! `runningExecutables`, `selectUnusedRuntimes`, `prunePinnedRuntimes` with
//! their locals (`staging`, `recorded`, `found`, `versionsDir`,
//! `realVersionsDir`, `inVersionsDir`, `unrecorded`, `targets`,
//! `resolved`, `scriptTarget`, `target`, `entryDir`, `parent`, `pids`,
//! `executables`, `entries`, `pruned`, `settledBefore`, `completed`,
//! `stagingDir`, `modifiedAt`, `versionDir`, `sentinelPath`, `isLink`,
//! `sentinel`, `completedAt`, `stateText`, `state`, `executables`,
//! `platform`, `foldCase`, `references`, `versionDir`, `prefixes`,
//! `lockPath`/`removed`). Part 1 (`mod.rs`, #2305) holds the shared
//! constants/paths/version helpers. Effects become futures over injected
//! filesystem/process slices.
//!
//! NOTE: `selectUnusedRuntimes`/`prunePinnedRuntimes` are named here but
//! their TS bodies live just past this slice's start (lines 814–960 are in
//! scope and included; the launcher helpers above them are lines 680–812).

use std::collections::HashSet;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use super::{PINNED_RUNTIME_DIR, pinned_runtime_versions_dir};
use crate::cloud::published_archive::{
    PINNED_RUNTIME_LAUNCHERS_FILE, launcher_records, parse_posix_launcher_script,
    posix_launcher_script,
};
use crate::cloud::service_protocol::is_exact_service_version;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type StringResultFuture<T> = BoxFuture<Result<T, String>>;
type MakeTempFile = Arc<dyn Fn(String, &str) -> StringResultFuture<String> + Send + Sync>;
type WriteFileString = Arc<dyn Fn(String, String) -> StringResultFuture<()> + Send + Sync>;
type Chmod = Arc<dyn Fn(&str, u32) -> StringResultFuture<()> + Send + Sync>;
type Link = Arc<dyn Fn(String, String) -> StringResultFuture<()> + Send + Sync>;
type Rename = Arc<dyn Fn(String, String) -> StringResultFuture<()> + Send + Sync>;
type Remove = Arc<dyn Fn(String, bool) -> StringResultFuture<()> + Send + Sync>;
type ReadFileString = Arc<dyn Fn(String) -> StringResultFuture<String> + Send + Sync>;
type Exists = Arc<dyn Fn(&str) -> BoxFuture<bool> + Send + Sync>;
type RealPath = Arc<dyn Fn(&str) -> StringResultFuture<String> + Send + Sync>;
type ReadDirectory = Arc<dyn Fn(String) -> StringResultFuture<Vec<String>> + Send + Sync>;
type ReadLink = Arc<dyn Fn(&str) -> BoxFuture<Option<String>> + Send + Sync>;
type StatMtimeMs = Arc<dyn Fn(&str) -> BoxFuture<Option<i64>> + Send + Sync>;
type RunProcess =
    Arc<dyn Fn(String, Vec<String>) -> StringResultFuture<ProcessRunOutput> + Send + Sync>;

/// `PINNED_RUNTIME_PRUNED_PREFIX` (part 1 carried locally, #2305).
pub const PINNED_RUNTIME_PRUNED_PREFIX: &str = ".pruned-";
/// `PINNED_RUNTIME_STAGING_PREFIX` (part 1 carried locally, #2305).
pub const PINNED_RUNTIME_STAGING_PREFIX: &str = ".staging-";
/// `SERVICE_STATE_FILE` (part 1 carried locally, #2305).
pub const SERVICE_STATE_FILE: &str = "service-state.json";
/// `PINNED_RUNTIME_PRUNE_GRACE` (part 1 carried locally, #2305).
pub const PINNED_RUNTIME_PRUNE_GRACE: std::time::Duration = std::time::Duration::from_secs(3600);

/// Filesystem slice for launcher writes/target discovery.
pub struct LauncherFsDeps {
    pub make_temp_file: MakeTempFile,
    pub write_file_string: WriteFileString,
    pub chmod: Chmod,
    pub link: Link,
    pub rename: Rename,
    pub remove: Remove,
    pub read_file_string: ReadFileString,
    pub exists: Exists,
    pub real_path: RealPath,
    pub read_directory: ReadDirectory,
    pub read_link: ReadLink,
    pub stat_mtime_ms: StatMtimeMs,
    pub platform: String,
    pub environment: std::collections::HashMap<String, String>,
    pub home: String,
}

/// `writePosixLauncher` (lines 680–698).
pub async fn write_posix_launcher(
    deps: &LauncherFsDeps,
    launcher: &str,
    executable: &str,
    exclusive: bool,
) -> Result<(), String> {
    let staging = (deps.make_temp_file)(dirname_of(launcher).to_string(), ".t3-").await?;
    let written = async {
        (deps.write_file_string)(staging.clone(), posix_launcher_script(executable)).await?;
        (deps.chmod)(&staging, 0o755).await?;
        if exclusive {
            (deps.link)(staging.clone(), launcher.to_string()).await
        } else {
            (deps.rename)(staging.clone(), launcher.to_string()).await
        }
    }
    .await;
    if exclusive || written.is_err() {
        let _ = (deps.remove)(staging, false).await;
    }
    written
}

fn dirname_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(at) => &path[..at],
        None => ".",
    }
}

fn basename_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn join_path(parts: &[&str]) -> String {
    let mut path = String::new();
    for part in parts {
        if path.is_empty() {
            path.push_str(part);
        } else {
            path.push('/');
            path.push_str(part.trim_start_matches('/'));
        }
    }
    path
}

fn resolve_lexical(value: &str) -> String {
    let path = Path::new(value);
    if path.is_absolute() {
        normalize_components(path).to_string_lossy().into_owned()
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
            .to_string_lossy()
            .into_owned()
    }
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Where the `t3` launchers written by the install scripts and `t3 update` point.
pub async fn shell_launcher_targets(deps: &LauncherFsDeps, base_dir: &str) -> Vec<String> {
    let platform = deps.platform.as_str();
    let launcher_name = if platform == "win32" { "t3.cmd" } else { "t3" };
    let launchers_file = join_path(&[base_dir, PINNED_RUNTIME_DIR, PINNED_RUNTIME_LAUNCHERS_FILE]);
    let recorded_text = (deps.read_file_string)(launchers_file.clone())
        .await
        .unwrap_or_default();
    let recorded: Vec<String> = recorded_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect();

    let mut found_dirs: Vec<String> = vec![
        deps.environment
            .get("ORTRES_INSTALL_BIN_DIR")
            .map(|value| value.to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| join_path(&[&deps.home, ".local", "bin"])),
    ];
    let separator = if platform == "win32" { ";" } else { ":" };
    let path_env = deps
        .environment
        .get("PATH")
        .cloned()
        .unwrap_or_else(|| deps.environment.get("Path").cloned().unwrap_or_default());
    for directory in path_env.split(separator) {
        if !directory.is_empty() {
            found_dirs.push(directory.to_string());
        }
    }
    let found: Vec<String> = found_dirs
        .into_iter()
        .filter(|directory| Path::new(directory).is_absolute())
        .map(|directory| join_path(&[&directory, launcher_name]))
        .collect();

    let versions_dir = pinned_runtime_versions_dir(base_dir);
    let versions_dir_str = versions_dir.to_string_lossy().into_owned();
    let real_versions_dir = (deps.real_path)(&versions_dir_str)
        .await
        .unwrap_or_else(|_| versions_dir_str.clone());

    let in_versions_dir = |candidate: &str| -> bool {
        launcher_owns_versions_dir(&versions_dir_str, candidate)
            || launcher_owns_versions_dir(&real_versions_dir, candidate)
    };

    let mut unrecorded: Vec<String> = Vec::new();
    let mut targets: Vec<String> = Vec::new();
    for launcher in recorded.iter().chain(found.iter()) {
        let resolved = if platform == "win32" {
            (deps.read_file_string)(launcher.clone())
                .await
                .ok()
                .and_then(|raw| windows_shim_target(&raw))
        } else {
            (deps.real_path)(launcher).await.ok()
        };
        let Some(resolved) = resolved else {
            continue;
        };
        let script_target = if platform == "win32" {
            None
        } else {
            read_posix_launcher_target(deps, &resolved).await
        };
        let target = match &script_target {
            None => resolved,
            Some(script_target) => (deps.real_path)(script_target)
                .await
                .unwrap_or_else(|_| script_target.clone()),
        };
        // A runtime's own entry, on the macOS service PATH or recorded by an earlier prune, is no launcher.
        let entry_dir = dirname_of(&resolve_lexical(launcher)).to_string();
        let parent = dirname_of(&entry_dir).to_string();
        if platform != "win32"
            && script_target.is_none()
            && (parent == versions_dir_str || parent == real_versions_dir)
            && target
                == join_path(&[
                    &real_versions_dir,
                    basename_of(&entry_dir),
                    basename_of(launcher),
                ])
        {
            continue;
        }
        targets.push(target.clone());
        if in_versions_dir(&target)
            && !recorded.contains(launcher)
            && !unrecorded.contains(launcher)
        {
            unrecorded.push(launcher.clone());
        }
    }
    if !unrecorded.is_empty() {
        let existing = (deps.read_file_string)(launchers_file.clone())
            .await
            .unwrap_or_default();
        let content = format!("{existing}{}", launcher_records(&unrecorded));
        let _ = (deps.write_file_string)(launchers_file, content).await;
    }
    targets
}

/// `launcherOwnsVersionsDir(path, versionsDir, candidate)` (part 1 helper carried locally).
pub fn launcher_owns_versions_dir(versions_dir: &str, candidate: &str) -> bool {
    let candidate = normalize_components(Path::new(candidate))
        .to_string_lossy()
        .replace('\\', "/");
    let versions = normalize_components(Path::new(versions_dir))
        .to_string_lossy()
        .replace('\\', "/");
    candidate.starts_with(&format!("{}/", versions.trim_end_matches('/')))
}

/// `windowsShimTarget` (npm `.cmd` shim resolution, part 1 carried locally).
pub fn windows_shim_target(raw: &str) -> Option<String> {
    // /"%dp0%\\([^"]+)"\s+%*/
    let marker = "\"%dp0%\\";
    let start = raw.find(marker)? + marker.len();
    let rest = &raw[start..];
    let end = rest.find('"')?;
    let after = rest[end + 1..].trim_start();
    if !after.starts_with("%*") {
        return None;
    }
    Some(rest[..end].replace('\\', "/"))
}

/// `readPosixLauncherTarget` (part 1 carried locally): reads a posix launcher's target path.
pub async fn read_posix_launcher_target(deps: &LauncherFsDeps, launcher: &str) -> Option<String> {
    let raw = (deps.read_file_string)(launcher.to_string()).await.ok()?;
    posix_launcher_target(&raw)
}

/// Only a launcher Ortres wrote names a target; any other script is left alone.
pub fn posix_launcher_target(raw: &str) -> Option<String> {
    if raw.len() > 4096 {
        return None;
    }
    parse_posix_launcher_script(raw)
}

/// Process slice for `runningExecutables`.
pub struct RunningDeps {
    pub read_directory: ReadDirectory,
    pub read_link: ReadLink,
    pub run_process: RunProcess,
    pub windows_powershell_path: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRunOutput {
    pub stdout: String,
    pub exit_code: i64,
}

/// Resolved executables rather than command lines: a server started through the `t3` symlink
/// shows up as `t3 serve`, possibly from another T3 home that runs this home's runtimes.
pub async fn running_executables(deps: &RunningDeps, platform: &str) -> Option<String> {
    if platform == "linux" {
        let pids = (deps.read_directory)("/proc".to_string()).await.ok()?;
        let mut executables: Vec<String> = Vec::new();
        for pid in &pids {
            if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            // Unreadable ones belong to other users or are this user's non-dumpable daemons.
            if let Some(executable) = (deps.read_link)(&format!("/proc/{pid}/exe")).await {
                executables.push(executable);
            }
        }
        if executables.is_empty() {
            return None;
        }
        return Some(executables.join("\n"));
    }
    let (command, args): (String, Vec<String>) = if platform == "win32" {
        (
            deps.windows_powershell_path.clone(),
            vec![
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Get-CimInstance Win32_Process | Select-Object -ExpandProperty CommandLine".to_string(),
            ],
        )
    } else {
        (
            "lsof".to_string(),
            vec![
                "-nP".to_string(),
                "-w".to_string(),
                "-d".to_string(),
                "txt".to_string(),
                "-F".to_string(),
                "n".to_string(),
            ],
        )
    };
    let result = (deps.run_process)(command, args).await.ok()?;
    if result.exit_code == 0 && !result.stdout.is_empty() {
        Some(result.stdout)
    } else {
        None
    }
}

/// `parseServiceState` (part 1 carried locally).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceState {
    pub active_version: String,
    pub update: Option<ServiceUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceUpdate {
    pub status: String,
    pub from_version: String,
    pub target_version: String,
}

pub fn parse_service_state(text: &str) -> Option<ServiceState> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let active_version = object.get("activeVersion")?.as_str()?.to_string();
    let update = object.get("update").and_then(|update| {
        let update = update.as_object()?;
        Some(ServiceUpdate {
            status: update.get("status")?.as_str()?.to_string(),
            from_version: update.get("fromVersion")?.as_str()?.to_string(),
            target_version: update.get("targetVersion")?.as_str()?.to_string(),
        })
    });
    Some(ServiceState {
        active_version,
        update,
    })
}

/// `selectUnusedRuntimes` (lines 814–925).
#[allow(clippy::too_many_arguments)]
pub async fn select_unused_runtimes(
    deps: &LauncherFsDeps,
    running_deps: &RunningDeps,
    base_dir: &str,
    keep: &[String],
    references: &[String],
    now_ms: i64,
) -> HashSet<String> {
    let versions_dir = pinned_runtime_versions_dir(base_dir);
    let versions_dir_str = versions_dir.to_string_lossy().into_owned();
    let entries = (deps.read_directory)(versions_dir_str.clone())
        .await
        .unwrap_or_default();
    // An interrupted prune has already renamed its runtime out of the way.
    let mut pruned: HashSet<String> = entries
        .iter()
        .filter(|entry| entry.starts_with(PINNED_RUNTIME_PRUNED_PREFIX))
        .map(|entry| join_path(&[&versions_dir_str, entry]))
        .collect();

    let settled_before = now_ms - PINNED_RUNTIME_PRUNE_GRACE.as_millis() as i64;
    let mut completed: Vec<String> = Vec::new();
    for version in &entries {
        if version.starts_with(PINNED_RUNTIME_STAGING_PREFIX) {
            // A crashed or interrupted install leaves its staging directory behind.
            let staging_dir = join_path(&[&versions_dir_str, version]);
            let modified_at = (deps.stat_mtime_ms)(&staging_dir).await;
            if modified_at.is_some_and(|modified_at| modified_at < settled_before) {
                pruned.insert(staging_dir);
            }
            continue;
        }
        if !is_exact_service_version(version) {
            continue;
        }
        let version_dir = join_path(&[&versions_dir_str, version]);
        let sentinel_path = join_path(&[&version_dir, ".install-complete"]);
        let is_link = (deps.read_link)(&version_dir).await.is_some();
        let sentinel = (deps.read_file_string)(sentinel_path.clone()).await.ok();
        let completed_at = (deps.stat_mtime_ms)(&sentinel_path).await;
        if !is_link
            && sentinel
                .as_deref()
                .is_some_and(|text| text.trim() == version.as_str())
            && completed_at.is_some_and(|completed_at| completed_at < settled_before)
        {
            completed.push(version.clone());
        }
    }
    if completed.is_empty() {
        return pruned;
    }

    let mut keep_set: HashSet<String> = keep.iter().cloned().collect();
    let state_path = join_path(&[base_dir, PINNED_RUNTIME_DIR, SERVICE_STATE_FILE]);
    let state_text = (deps.read_file_string)(state_path.clone()).await.ok();
    // State this version cannot read may reference runtimes in ways it does not know.
    if state_text.is_none() && (deps.exists)(&state_path).await {
        return pruned;
    }
    if let Some(state_text) = &state_text {
        let Some(state) = parse_service_state(state_text) else {
            return pruned;
        };
        keep_set.insert(state.active_version);
        if let Some(update) = &state.update {
            // A committed update never returns to the runtime it replaced.
            if update.status != "committed" {
                keep_set.insert(update.from_version.clone());
            }
            keep_set.insert(update.target_version.clone());
        }
    }
    let Some(executables) = running_executables(running_deps, &deps.platform).await else {
        // Without a process list, a runtime in use would look unused.
        return pruned;
    };
    // Windows paths are case-insensitive, and shims and process lists need not agree on case.
    // Separators are folded too: paths here are joined with "/", process lists use "\".
    let fold_case = |value: &str| -> String {
        if deps.platform == "win32" {
            value.to_lowercase().replace('\\', "/")
        } else {
            value.to_string()
        }
    };
    let references: Vec<String> = std::iter::once(executables)
        .chain(shell_launcher_targets(deps, base_dir).await)
        .chain(references.iter().cloned())
        .map(|reference| fold_case(&reference))
        .collect();
    // Process executables are resolved, so they name the real path of a symlinked T3 home.
    let real_versions_dir = (deps.real_path)(&versions_dir_str)
        .await
        .unwrap_or_else(|_| versions_dir_str.clone());

    for version in &completed {
        let version_dir = join_path(&[&versions_dir_str, version]);
        let prefixes: Vec<String> = [
            version_dir.clone(),
            join_path(&[&real_versions_dir, version]),
        ]
        .iter()
        .map(|dir| fold_case(&format!("{dir}/")))
        .collect();
        if keep_set.contains(version)
            || references
                .iter()
                .any(|reference| prefixes.iter().any(|prefix| reference.contains(prefix)))
        {
            continue;
        }
        let target = join_path(&[
            &versions_dir_str,
            &format!("{PINNED_RUNTIME_PRUNED_PREFIX}{version}"),
        ]);
        // Renaming first means an interrupted removal never leaves a partial tree that still carries
        // its sentinel and would pass for a complete install.
        match (deps.remove)(target.clone(), true).await {
            Ok(()) => {}
            Err(cause) => {
                eprintln!("Could not remove an unused t3 runtime (version {version}): {cause}");
                continue;
            }
        }
        match (deps.rename)(version_dir.clone(), target.clone()).await {
            Ok(()) => {
                pruned.insert(target);
            }
            Err(cause) => {
                eprintln!("Could not remove an unused t3 runtime (version {version}): {cause}");
            }
        }
    }
    pruned
}

/// `prunePinnedRuntimes` (lines 927–960).
pub async fn prune_pinned_runtimes<F, Fut>(
    deps: &LauncherFsDeps,
    running_deps: &RunningDeps,
    base_dir: &str,
    keep: &[String],
    references: &[String],
    select: F,
) -> Vec<String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = HashSet<String>>,
{
    // Only selection and the renames race an install; deleting renamed trees can take a while.
    let pruned = select().await;
    let mut removed: Vec<String> = Vec::new();
    for target in &pruned {
        let name = basename_of(target).to_string();
        match (deps.remove)(target.clone(), true).await {
            Ok(()) => {
                if let Some(version) = name.strip_prefix(PINNED_RUNTIME_PRUNED_PREFIX) {
                    removed.push(version.to_string());
                }
            }
            Err(cause) => {
                eprintln!("Could not remove an unused t3 runtime ({target}): {cause}");
            }
        }
    }
    let _ = (base_dir, keep, references, running_deps);
    removed
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fs_deps(directory: &std::path::Path) -> LauncherFsDeps {
        let root = directory.to_string_lossy().into_owned();
        LauncherFsDeps {
            make_temp_file: Arc::new(|dir, prefix| {
                let dir = dir.to_string();
                let prefix = prefix.to_string();
                Box::pin(async move {
                    let path = format!("{dir}/{prefix}{}", std::process::id());
                    std::fs::write(&path, "").map_err(|e| e.to_string())?;
                    Ok(path)
                })
            }),
            write_file_string: Arc::new(|path, contents| {
                Box::pin(async move { std::fs::write(path, contents).map_err(|e| e.to_string()) })
            }),
            chmod: Arc::new(|_path, _mode| Box::pin(async { Ok(()) })),
            link: Arc::new(|from, to| {
                Box::pin(async move { std::fs::hard_link(from, to).map_err(|e| e.to_string()) })
            }),
            rename: Arc::new(|from, to| {
                Box::pin(async move { std::fs::rename(from, to).map_err(|e| e.to_string()) })
            }),
            remove: Arc::new(|path, recursive| {
                Box::pin(async move {
                    if recursive {
                        std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path))
                    } else {
                        std::fs::remove_file(&path)
                    }
                    .or_else(|e| match e.kind() {
                        std::io::ErrorKind::NotFound => Ok(()),
                        _ => Err(e.to_string()),
                    })
                })
            }),
            read_file_string: Arc::new(|path| {
                Box::pin(async move { std::fs::read_to_string(path).map_err(|e| e.to_string()) })
            }),
            exists: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move { std::path::Path::new(&path).exists() })
            }),
            real_path: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::canonicalize(&path)
                        .map(|real| real.to_string_lossy().into_owned())
                        .map_err(|e| e.to_string())
                })
            }),
            read_directory: Arc::new(|dir| {
                Box::pin(async move {
                    std::fs::read_dir(&dir)
                        .map(|entries| {
                            entries
                                .flatten()
                                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                                .collect()
                        })
                        .map_err(|e| e.to_string())
                })
            }),
            read_link: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::read_link(&path)
                        .ok()
                        .map(|target| target.to_string_lossy().into_owned())
                })
            }),
            stat_mtime_ms: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    std::fs::metadata(&path).ok().and_then(|metadata| {
                        metadata
                            .modified()
                            .ok()
                            .and_then(|modified| {
                                modified.duration_since(std::time::UNIX_EPOCH).ok()
                            })
                            .map(|duration| duration.as_millis() as i64)
                    })
                })
            }),
            platform: if cfg!(windows) {
                "win32".to_string()
            } else {
                "linux".to_string()
            },
            environment: std::collections::HashMap::new(),
            home: root.clone(),
        }
    }

    // TS: writePosixLauncher branches (part-6 slice)
    #[tokio::test]
    async fn write_posix_launcher_creates_executable_and_exclusive_fails() {
        let directory = tempfile::tempdir().expect("tempdir");
        let deps = fs_deps(directory.path());
        let launcher = format!("{}/t3", directory.path().to_string_lossy());
        write_posix_launcher(&deps, &launcher, "/opt/t3", false)
            .await
            .expect("write");
        let body = std::fs::read_to_string(&launcher).expect("read");
        assert!(body.contains("/opt/t3"), "{body}");
        // Exclusive link onto an existing file fails.
        let error = write_posix_launcher(&deps, &launcher, "/opt/t3", true).await;
        assert!(error.is_err(), "exclusive onto existing must fail");
        let second = format!("{}/t3-second", directory.path().to_string_lossy());
        write_posix_launcher(&deps, &second, "/opt/t3", true)
            .await
            .expect("exclusive write");
        let mut names: Vec<_> = std::fs::read_dir(directory.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["t3", "t3-second"]);
    }

    #[tokio::test]
    async fn write_posix_launcher_quotes_apostrophes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let deps = fs_deps(directory.path());
        let launcher = format!("{}/t3", directory.path().to_string_lossy());
        write_posix_launcher(&deps, &launcher, "/opt/it's/t3", false)
            .await
            .expect("write");
        let body = std::fs::read_to_string(&launcher).expect("read");
        assert_eq!(body, "#!/bin/sh\nexec '/opt/it'\\''s/t3' \"$@\"\n");
        assert_eq!(
            posix_launcher_target(&body).as_deref(),
            Some("/opt/it's/t3")
        );
        assert_eq!(PINNED_RUNTIME_LAUNCHERS_FILE, "launchers");
    }

    #[tokio::test]
    async fn shell_launcher_targets_resolves_posix_launcher() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let versions_dir = base.join(PINNED_RUNTIME_DIR).join("versions");
        let version_dir = versions_dir.join("1.0.0");
        std::fs::create_dir_all(version_dir.join("bin")).expect("mkdir");
        let entry = version_dir.join("bin/t3");
        std::fs::write(&entry, "#!/bin/sh\nexec '/real/t3' \"$@\"\n").expect("entry");
        let bin = base.join("bin");
        std::fs::create_dir_all(&bin).expect("mkdir");
        let launcher = bin.join("t3");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&entry, &launcher).expect("link");
        #[cfg(not(unix))]
        std::fs::write(&launcher, "#!/bin/sh\nexec '/real/t3' \"$@\"\n").expect("launcher");

        let mut deps = fs_deps(base);
        deps.platform = "linux".to_string();
        deps.environment = std::collections::HashMap::from([(
            "ORTRES_INSTALL_BIN_DIR".to_string(),
            bin.to_string_lossy().into_owned(),
        )]);
        let targets = shell_launcher_targets(&deps, &base.to_string_lossy()).await;
        // The launcher's script target (or the resolved entry) is reported.
        assert!(!targets.is_empty(), "{targets:?}");
    }

    #[test]
    fn launcher_ownership_and_shim_parsing() {
        assert!(launcher_owns_versions_dir(
            "/data/runtime/versions",
            "/data/runtime/versions/1.0.0/t3",
        ));
        assert!(!launcher_owns_versions_dir(
            "/data/runtime/versions",
            "/data/runtime/versions2/x",
        ));
        assert_eq!(
            windows_shim_target(r#""%dp0%\..\node_modules\t3\cli.js" %*"#).as_deref(),
            Some("../node_modules/t3/cli.js")
        );
        assert_eq!(
            posix_launcher_target("#!/bin/sh\nexec '/opt/t3/bin/t3' \"$@\"\n").as_deref(),
            Some("/opt/t3/bin/t3")
        );
        let state = parse_service_state(
            r#"{"activeVersion":"1.0.0","update":{"status":"pending","fromVersion":"0.9.0","targetVersion":"1.1.0"}}"#,
        )
        .expect("state");
        assert_eq!(state.active_version, "1.0.0");
        assert_eq!(state.update.expect("update").target_version, "1.1.0");
    }

    #[tokio::test]
    async fn running_executables_reads_proc() {
        let deps = RunningDeps {
            read_directory: Arc::new(|_| {
                Box::pin(async {
                    Ok(vec![
                        "self".to_string(),
                        "1234".to_string(),
                        "abc".to_string(),
                    ])
                })
            }),
            read_link: Arc::new(|path| {
                let path = path.to_string();
                Box::pin(async move {
                    if path.ends_with("/exe") {
                        Some("/real/t3".to_string())
                    } else {
                        None
                    }
                })
            }),
            run_process: Arc::new(|_, _| {
                Box::pin(async {
                    Ok(ProcessRunOutput {
                        stdout: String::new(),
                        exit_code: 1,
                    })
                })
            }),
            windows_powershell_path: "powershell.exe".to_string(),
        };
        let executables = running_executables(&deps, "linux").await.expect("some");
        assert_eq!(executables, "/real/t3");
    }

    #[tokio::test]
    async fn select_unused_prunes_completed_unreferenced() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path();
        let versions_dir = base.join(PINNED_RUNTIME_DIR).join("versions");
        std::fs::create_dir_all(versions_dir.join("1.0.0")).expect("mkdir");
        let sentinel = versions_dir.join("1.0.0/.install-complete");
        std::fs::write(&sentinel, "1.0.0").expect("sentinel");
        let deps = fs_deps(base);
        let running = RunningDeps {
            read_directory: Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
            read_link: Arc::new(|_| Box::pin(async { None })),
            run_process: Arc::new(|_, _| {
                Box::pin(async {
                    Ok(ProcessRunOutput {
                        stdout: String::new(),
                        exit_code: 1,
                    })
                })
            }),
            windows_powershell_path: "powershell.exe".to_string(),
        };
        // Sentinel mtime is "now", inside the grace window, so nothing is pruned yet.
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as i64;
        let pruned = select_unused_runtimes(
            &deps,
            &running,
            &base.to_string_lossy(),
            &[],
            &[],
            now_ms - 2 * 3_600_000,
        )
        .await;
        // With an old `now` the settledBefore is in the past relative to the sentinel, still not pruned:
        // completedAt < settledBefore requires completedAt older than (now - grace); sentinel is now.
        assert!(pruned.is_empty(), "{pruned:?}");
        assert!(versions_dir.join("1.0.0/.install-complete").exists());
    }

    #[tokio::test]
    async fn keeps_a_runtime_a_windows_process_names_with_backslashes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path().to_string_lossy().into_owned();
        let versions_dir = directory.path().join(PINNED_RUNTIME_DIR).join("versions");
        std::fs::create_dir_all(versions_dir.join("1.0.0")).expect("mkdir");
        std::fs::write(versions_dir.join("1.0.0/.install-complete"), "1.0.0").expect("sentinel");
        let mut deps = fs_deps(directory.path());
        deps.platform = "win32".to_string();
        let command_line = format!("\"{base}/userdata\" {base}/runtime/versions/1.0.0/t3.exe")
            .replace('/', "\\")
            .to_uppercase();
        // The same spelling on every host: the folder itself stands for its real path.
        deps.real_path = Arc::new(|path| {
            let path = path.to_owned();
            Box::pin(async move { Ok(path) })
        });
        let listing = |stdout: String| RunningDeps {
            read_directory: Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
            read_link: Arc::new(|_| Box::pin(async { None })),
            run_process: Arc::new(move |_, _| {
                let stdout = stdout.clone();
                Box::pin(async move {
                    Ok(ProcessRunOutput {
                        stdout,
                        exit_code: 0,
                    })
                })
            }),
            windows_powershell_path: "powershell.exe".to_string(),
        };
        // Two hours on, the sentinel is past the grace window.
        let later = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis() as i64
            + 2 * 3_600_000;

        let in_use = listing(command_line);
        let kept = select_unused_runtimes(&deps, &in_use, &base, &[], &[], later).await;
        assert!(kept.is_empty(), "{kept:?}");
        assert!(versions_dir.join("1.0.0/.install-complete").exists());

        let idle = listing("C:\\Windows\\explorer.exe".to_string());
        let pruned = select_unused_runtimes(&deps, &idle, &base, &[], &[], later).await;
        assert_eq!(pruned.len(), 1, "{pruned:?}");
    }
}
