#![allow(dead_code)]

//! Port of `apps/server/src/cloud/serviceSelectionLock.ts`.

use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static BOOT_EPOCH_SECONDS: OnceLock<Option<i64>> = OnceLock::new();

fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    }
}

fn current_time_ms() -> f64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs_f64() * 1000.0,
        Err(error) => -(error.duration().as_secs_f64() * 1000.0),
    }
}

#[cfg(unix)]
fn os_uptime_seconds() -> Option<f64> {
    if let Ok(text) = fs::read_to_string("/proc/uptime")
        && let Some(value) = text
            .split_whitespace()
            .next()
            .and_then(|part| part.parse::<f64>().ok())
    {
        return Some(value);
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;
        let output = Command::new("sysctl")
            .args(["-n", "kern.boottime"])
            .output()
            .ok()?;
        let text = String::from_utf8(output.stdout).ok()?;
        let marker = "sec = ";
        let start = text.find(marker)? + marker.len();
        let digits: String = text[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        let boot = digits.parse::<f64>().ok()?;
        return Some((current_time_ms() / 1000.0 - boot).max(0.0));
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(windows)]
fn os_uptime_seconds() -> Option<f64> {
    use std::process::Command;
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[int64](([DateTime]::UtcNow-(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime()).TotalMilliseconds)",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    text.trim().parse::<f64>().ok().map(|ms| ms / 1000.0)
}

#[cfg(not(any(unix, windows)))]
fn os_uptime_seconds() -> Option<f64> {
    None
}

/// Coarse boot time: a lease from an earlier boot is dead even when its PID is live again.
/// Returns None when uptime cannot be read – caller must keep lock safe and not treat other
/// locks as from previous boot.
pub fn boot_epoch_seconds() -> Option<i64> {
    *BOOT_EPOCH_SECONDS.get_or_init(|| {
        let now_ms = current_time_ms();
        let uptime = os_uptime_seconds()?;
        Some(js_round(now_ms / 1000.0 - uptime) as i64)
    })
}

fn boot_epoch_marker(boot_epoch: Option<i64>) -> String {
    match boot_epoch {
        Some(epoch) => epoch.to_string(),
        None => "unknown".to_string(),
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value: OsString = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn parent_directory(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(unix)]
fn create_private_directory_all(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(path)
}

#[cfg(not(unix))]
fn create_private_directory_all(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn create_private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder.create(path)
}

#[cfg(not(unix))]
fn create_private_directory(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

#[cfg(unix)]
fn write_private_empty_file(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map(|_| ())
}

#[cfg(not(unix))]
fn write_private_empty_file(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map(|_| ())
}

fn is_removable_empty_lock_error(error: &io::Error, windows: bool) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists
    ) || (windows
        && (matches!(error.kind(), ErrorKind::PermissionDenied)
            || matches!(error.raw_os_error(), Some(32) | Some(33))))
}

fn remove_empty_lock(lock: &Path, windows: bool) -> io::Result<()> {
    match fs::remove_dir(lock) {
        Ok(()) => Ok(()),
        Err(error) if is_removable_empty_lock_error(&error, windows) => Ok(()),
        Err(error) => Err(error),
    }
}

fn is_rename_contended(error: &io::Error, windows: bool) -> bool {
    matches!(
        error.kind(),
        ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty
    ) || (windows && matches!(error.kind(), ErrorKind::PermissionDenied))
}

fn parse_js_number(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Some(0.0);
    }
    trimmed.parse::<f64>().ok()
}

fn js_safe_integer(value: f64) -> Option<i64> {
    if value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 {
        Some(value as i64)
    } else {
        None
    }
}

#[cfg(windows)]
fn process_alive(pid: u32) -> io::Result<bool> {
    use std::process::Command;
    if pid == std::process::id() {
        return Ok(true);
    }
    let filter = format!("PID eq {pid}");
    let output = Command::new("tasklist.exe")
        .args(["/FI", filter.as_str(), "/NH", "/FO", "CSV"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::from_raw_os_error(
            output.status.code().unwrap_or(1),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.contains(&format!("\"{pid}\"")))
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessProbe {
    Alive,
    Dead,
    NoPermission,
    Unknown,
}

#[cfg(any(target_os = "linux", test))]
fn process_alive_from_probe(probe: ProcessProbe) -> bool {
    probe != ProcessProbe::Dead
}

#[cfg(any(target_os = "linux", test))]
fn proc_has_process_info(proc_root: &Path) -> bool {
    // Real /proc has at least /proc/self or /proc/1 or numeric entries.
    if fs::metadata(proc_root.join("self")).is_ok() {
        return true;
    }
    if fs::metadata(proc_root.join("1")).is_ok() {
        return true;
    }
    if let Ok(entries) = fs::read_dir(proc_root) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn process_alive_in_proc_with(
    proc_root: &Path,
    pid: u32,
    kill_probe: impl Fn(u32) -> ProcessProbe,
) -> io::Result<bool> {
    if fs::metadata(proc_root).is_err() {
        return Ok(true);
    }
    if !proc_has_process_info(proc_root) {
        // /proc exists but is empty/not mounted – treat as unavailable, keep lock safe.
        return Ok(true);
    }
    match fs::metadata(proc_root.join(pid.to_string())) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            // hidepid=2 hides other users' live PIDs from /proc; only kill(pid, 0)
            // can distinguish ESRCH (dead) from EPERM (live but not visible).
            Ok(process_alive_from_probe(kill_probe(pid)))
        }
        Err(_) => Ok(true),
    }
}

#[cfg(target_os = "linux")]
fn process_probe_by_kill(pid: u32) -> ProcessProbe {
    let Ok(raw) = i32::try_from(pid) else {
        return ProcessProbe::Dead;
    };
    let Some(pid) = rustix::process::Pid::from_raw(raw) else {
        return ProcessProbe::Dead;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => ProcessProbe::Alive,
        Err(error) if error == rustix::io::Errno::SRCH => ProcessProbe::Dead,
        Err(error) if error == rustix::io::Errno::PERM => ProcessProbe::NoPermission,
        Err(_) => ProcessProbe::Unknown,
    }
}

#[cfg(target_os = "linux")]
fn process_alive(pid: u32) -> io::Result<bool> {
    process_alive_in_proc_with(Path::new("/proc"), pid, process_probe_by_kill)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_alive(pid: u32) -> io::Result<bool> {
    use std::process::{Command, Stdio};
    if pid == std::process::id() {
        return Ok(true);
    }
    let status = Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    Ok(status.success())
}

#[cfg(not(any(unix, windows)))]
fn process_alive(_pid: u32) -> io::Result<bool> {
    Ok(false)
}

struct CandidateCleanup(PathBuf);

impl Drop for CandidateCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type RetryWaiter<'a> = &'a (dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync);
type BootEpochSource<'a> = &'a (dyn Fn() -> Option<i64> + Send + Sync);
type ProcessAliveCheck<'a> = &'a (dyn Fn(u32) -> io::Result<bool> + Send + Sync);

/// Serialize durable selection and unit writes, never manager stop/start commands.
#[allow(clippy::type_complexity)]
pub async fn acquire_service_selection_lock(
    selection_path: &Path,
    wait_for_retry: Option<RetryWaiter<'_>>,
) -> io::Result<Box<dyn FnOnce() -> io::Result<()> + Send>> {
    acquire_service_selection_lock_with(
        selection_path,
        wait_for_retry,
        &boot_epoch_seconds,
        &process_alive,
    )
    .await
}

#[allow(clippy::type_complexity)]
async fn acquire_service_selection_lock_with(
    selection_path: &Path,
    wait_for_retry: Option<RetryWaiter<'_>>,
    boot_epoch: BootEpochSource<'_>,
    process_is_alive: ProcessAliveCheck<'_>,
) -> io::Result<Box<dyn FnOnce() -> io::Result<()> + Send>> {
    let directory = parent_directory(selection_path);
    create_private_directory_all(directory)?;
    let lock = append_suffix(selection_path, ".selection-lock");
    let owner = format!(
        "{}.{}.{}",
        std::process::id(),
        boot_epoch_marker(boot_epoch()),
        uuid::Uuid::new_v4()
    );
    let candidate = append_suffix(&lock, &format!(".{owner}"));
    let deadline = std::time::Instant::now() + Duration::from_millis(30_000);
    let windows = cfg!(windows);

    create_private_directory(&candidate)?;
    let _cleanup = CandidateCleanup(candidate.clone());
    write_private_empty_file(&candidate.join(&owner))?;
    loop {
        match fs::rename(&candidate, &lock) {
            Ok(()) => {
                let release_lock = lock.clone();
                let release_owner = owner.clone();
                return Ok(Box::new(move || -> io::Result<()> {
                    fs::remove_file(release_lock.join(&release_owner))?;
                    remove_empty_lock(&release_lock, windows)
                }));
            }
            Err(error) if is_rename_contended(&error, windows) => {}
            Err(error) => return Err(error),
        }

        let mut owners: Vec<String> = Vec::new();
        match fs::read_dir(&lock) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    owners.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if owners.len() == 1 {
            let previous = &owners[0];
            let mut parts = previous.split('.');
            let pid_text = parts.next().unwrap_or("");
            let pid = match parse_js_number(pid_text).and_then(js_safe_integer) {
                Some(pid) if pid > 0 => pid,
                _ => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!(
                            "Invalid service selection lock owner at {}.",
                            lock.display()
                        ),
                    ));
                }
            };
            let owner_boot = parts
                .next()
                .and_then(parse_js_number)
                .and_then(js_safe_integer);
            // When boot time unknown (current or owner), keep lock safe – do not treat as from earlier boot.
            let from_earlier_boot = match (owner_boot, boot_epoch()) {
                (Some(owner_boot), Some(current_boot)) => {
                    (i128::from(owner_boot) - i128::from(current_boot)).abs() > 60
                }
                _ => false,
            };
            let mut dead = from_earlier_boot;
            if !dead {
                dead = match u32::try_from(pid) {
                    Ok(pid) => !process_is_alive(pid)?,
                    Err(_) => true,
                };
            }
            if dead {
                match fs::remove_file(lock.join(previous)) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
        remove_empty_lock(&lock, windows)?;
        if std::time::Instant::now() >= deadline {
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                format!(
                    "Service selection is locked at {}. Retry when the other operation finishes.",
                    lock.display()
                ),
            ));
        }
        match wait_for_retry {
            Some(wait) => wait().await,
            None => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[tokio::test]
    async fn reclaims_a_lease_from_an_earlier_boot_even_when_its_pid_is_live_again() {
        let root = tempfile::tempdir().expect("temp dir");
        let selection_path = root.path().join("service-state.json");
        let lock = append_suffix(&selection_path, ".selection-lock");
        let stale = format!(
            "{}.1.00000000-0000-4000-8000-000000000000",
            std::process::id()
        );
        fs::create_dir_all(&lock).expect("lock dir");
        fs::write(lock.join(&stale), "").expect("stale owner");

        let release = acquire_service_selection_lock(&selection_path, None)
            .await
            .expect("lock");
        let owners: Vec<String> = fs::read_dir(&lock)
            .expect("read lock")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(owners.len(), 1);
        assert_ne!(owners[0], stale);
        assert!(owners[0].starts_with(&format!("{}.", std::process::id())));
        release().expect("release");
        assert!(!lock.exists());
    }

    #[tokio::test]
    async fn waits_on_a_contended_live_lease_until_the_first_holder_releases_it() {
        let root = tempfile::tempdir().expect("temp dir");
        let selection_path = root.path().join("service-state.json");
        let lock = append_suffix(&selection_path, ".selection-lock");

        let release_first = acquire_service_selection_lock(&selection_path, None)
            .await
            .expect("first lock");
        let retry_started = Arc::new(tokio::sync::Notify::new());
        let retry_gate = Arc::new(tokio::sync::Notify::new());
        let second_acquired = Arc::new(AtomicBool::new(false));
        let started = Arc::clone(&retry_started);
        let gate = Arc::clone(&retry_gate);
        let acquired = Arc::clone(&second_acquired);
        let second_selection_path = selection_path.clone();
        let second = tokio::spawn(async move {
            let wait_for_retry = move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
                let started = Arc::clone(&started);
                let gate = Arc::clone(&gate);
                Box::pin(async move {
                    started.notify_one();
                    gate.notified().await;
                })
            };
            let release =
                acquire_service_selection_lock(&second_selection_path, Some(&wait_for_retry))
                    .await
                    .expect("second lock");
            acquired.store(true, Ordering::SeqCst);
            release
        });
        retry_started.notified().await;
        assert!(!second_acquired.load(Ordering::SeqCst));
        release_first().expect("release first");
        retry_gate.notify_one();
        let release_second = second.await.expect("join second");
        assert!(second_acquired.load(Ordering::SeqCst));
        release_second().expect("release second");
        assert!(!lock.exists());
    }

    #[test]
    fn proc_process_alive_treats_unavailable_proc_as_alive_and_missing_pid_as_dead() {
        let root = tempfile::tempdir().expect("temp dir");
        let missing_proc = root.path().join("proc-not-mounted");
        assert_eq!(
            process_alive_in_proc_with(&missing_proc, 42, |_| ProcessProbe::Dead)
                .expect("missing proc"),
            true
        );
        let proc_root = root.path().join("proc");
        fs::create_dir(&proc_root).expect("proc dir");
        // Empty dir (not mounted) should be treated as unavailable -> alive, not dead
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 42, |_| ProcessProbe::Dead)
                .expect("empty proc should be alive"),
            true
        );
        // With a numeric entry present, proc is considered mounted, missing pid -> kill probe decides
        fs::create_dir(proc_root.join("1")).expect("pid 1 dir");
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 42, |_| ProcessProbe::Dead)
                .expect("missing pid with proc info"),
            false
        );
        fs::create_dir(proc_root.join("42")).expect("pid dir");
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 42, |_| ProcessProbe::Dead).expect("live pid"),
            true
        );
    }

    #[test]
    fn proc_process_alive_treats_hidden_pid_as_alive_when_kill_probe_has_no_permission() {
        // Regression for 4th finding: with hidepid=2, a live PID belonging to another user
        // is NotFound under /proc; kill(pid, 0) reports EPERM, which must be treated as alive.
        let root = tempfile::tempdir().expect("temp dir");
        let proc_root = root.path().join("proc");
        fs::create_dir(&proc_root).expect("proc dir");
        fs::create_dir(proc_root.join("1")).expect("pid 1 dir");
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 4242, |_| ProcessProbe::NoPermission)
                .expect("hidden pid"),
            true
        );
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 4242, |_| ProcessProbe::Alive)
                .expect("alive pid"),
            true
        );
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 4242, |_| ProcessProbe::Unknown)
                .expect("unknown probe"),
            true
        );
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 4242, |_| ProcessProbe::Dead).expect("dead pid"),
            false
        );
        assert!(process_alive_from_probe(ProcessProbe::NoPermission));
        assert!(process_alive_from_probe(ProcessProbe::Alive));
        assert!(process_alive_from_probe(ProcessProbe::Unknown));
        assert!(!process_alive_from_probe(ProcessProbe::Dead));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_kill_probe_reports_current_process_alive_and_invalid_pid_dead() {
        assert_eq!(
            process_probe_by_kill(std::process::id()),
            ProcessProbe::Alive
        );
        assert_eq!(process_probe_by_kill(u32::MAX), ProcessProbe::Dead);
    }

    #[test]
    fn proc_empty_dir_treated_as_unavailable_and_keeps_lock_safe() {
        // Regression for 3rd finding: /proc exists but not mounted (empty dir).
        // metadata succeeds, but /proc/<pid> NotFound should not be considered dead.
        let root = tempfile::tempdir().expect("temp dir");
        let proc_root = root.path().join("proc");
        fs::create_dir(&proc_root).expect("empty proc dir");
        // Empty proc root should be treated as unavailable -> alive
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 12345, |_| ProcessProbe::Dead)
                .expect("empty proc"),
            true
        );
        // Even if pid 99999 does not exist, empty proc should keep lock safe
        assert_eq!(
            process_alive_in_proc_with(&proc_root, 99999, |_| ProcessProbe::Dead)
                .expect("empty proc 99999"),
            true
        );
    }

    #[tokio::test]
    async fn keeps_live_lock_for_hidden_pid_when_kill_probe_has_no_permission() {
        let root = tempfile::tempdir().expect("temp dir");
        let selection_path = root.path().join("service-state.json");
        let lock = append_suffix(&selection_path, ".selection-lock");
        let old_owner = format!("99999.1.{}", uuid::Uuid::new_v4());
        fs::create_dir_all(&lock).expect("lock dir");
        fs::write(lock.join(&old_owner), "").expect("old owner");
        let proc_root = root.path().join("proc");
        fs::create_dir(&proc_root).expect("proc dir");
        fs::create_dir(proc_root.join("1")).expect("pid 1 dir");

        let wait_called = Arc::new(AtomicBool::new(false));
        let old_owner_was_kept = Arc::new(AtomicBool::new(false));
        let called = Arc::clone(&wait_called);
        let kept = Arc::clone(&old_owner_was_kept);
        let wait_lock = lock.clone();
        let wait_owner = old_owner.clone();
        let wait = move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let called = Arc::clone(&called);
            let kept = Arc::clone(&kept);
            let lock = wait_lock.clone();
            let owner = wait_owner.clone();
            Box::pin(async move {
                let first = !called.swap(true, Ordering::SeqCst);
                if first {
                    let present = lock.join(&owner).exists();
                    kept.store(present, Ordering::SeqCst);
                    if present {
                        fs::remove_file(lock.join(&owner)).expect("remove old owner");
                    }
                    remove_empty_lock(&lock, cfg!(windows)).expect("remove old lock");
                }
            })
        };
        let boot_epoch = || -> Option<i64> { Some(1) };
        let process_is_alive =
            |pid: u32| process_alive_in_proc_with(&proc_root, pid, |_| ProcessProbe::NoPermission);
        let release = acquire_service_selection_lock_with(
            &selection_path,
            Some(&wait),
            &boot_epoch,
            &process_is_alive,
        )
        .await
        .expect("lock");
        assert!(
            wait_called.load(Ordering::SeqCst),
            "lock should have waited"
        );
        assert!(
            old_owner_was_kept.load(Ordering::SeqCst),
            "hidden PID with EPERM must keep the lock"
        );
        release().expect("release");
        assert!(!lock.exists());
    }

    #[tokio::test]
    async fn keeps_live_lock_when_current_boot_is_unknown_and_proc_is_unavailable() {
        let root = tempfile::tempdir().expect("temp dir");
        let selection_path = root.path().join("service-state.json");
        let lock = append_suffix(&selection_path, ".selection-lock");
        let old_owner = format!("99999.1.{}", uuid::Uuid::new_v4());
        fs::create_dir_all(&lock).expect("lock dir");
        fs::write(lock.join(&old_owner), "").expect("old owner");

        let wait_called = Arc::new(AtomicBool::new(false));
        let old_owner_was_kept = Arc::new(AtomicBool::new(false));
        let called = Arc::clone(&wait_called);
        let kept = Arc::clone(&old_owner_was_kept);
        let wait_lock = lock.clone();
        let wait_owner = old_owner.clone();
        let wait = move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let called = Arc::clone(&called);
            let kept = Arc::clone(&kept);
            let lock = wait_lock.clone();
            let owner = wait_owner.clone();
            Box::pin(async move {
                let first = !called.swap(true, Ordering::SeqCst);
                if first {
                    let present = lock.join(&owner).exists();
                    kept.store(present, Ordering::SeqCst);
                    if present {
                        fs::remove_file(lock.join(&owner)).expect("remove old owner");
                    }
                    remove_empty_lock(&lock, cfg!(windows)).expect("remove old lock");
                }
            })
        };
        let missing_proc = root.path().join("proc-not-mounted");
        let boot_epoch = || -> Option<i64> { None };
        let process_is_alive =
            |pid: u32| process_alive_in_proc_with(&missing_proc, pid, |_| ProcessProbe::Dead);
        let release = acquire_service_selection_lock_with(
            &selection_path,
            Some(&wait),
            &boot_epoch,
            &process_is_alive,
        )
        .await
        .expect("lock");
        assert!(
            wait_called.load(Ordering::SeqCst),
            "lock should have waited"
        );
        assert!(
            old_owner_was_kept.load(Ordering::SeqCst),
            "unknown boot and unreadable /proc must keep the lock"
        );
        let owners: Vec<String> = fs::read_dir(&lock)
            .expect("read lock")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(owners.len(), 1);
        assert_ne!(owners[0], old_owner);
        release().expect("release");
        assert!(!lock.exists());
    }
}
