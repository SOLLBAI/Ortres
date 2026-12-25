//! Engines an ortresd that was killed left running. Each start writes down the process, and Stop in
//! a later ortresd ends it when the same process still runs.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value, json};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};

use super::{STOP_GRACE, locked};

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Linux counts start times, in seconds, from a boot time that can read a second apart.
#[cfg(target_os = "linux")]
fn is_same_start(now: u64, saved: u64) -> bool {
    now.abs_diff(saved) <= 1
}

#[cfg(not(target_os = "linux"))]
fn is_same_start(now: u64, saved: u64) -> bool {
    now == saved
}

/// Held while the file is read, changed and written.
static FILE: Mutex<()> = Mutex::new(());

fn read(path: &Path) -> Map<String, Value> {
    let saved = std::fs::read(path).ok();
    let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
    saved.unwrap_or_default()
}

fn look_up(pid: u32) -> System {
    let mut system = System::new();
    let pids = [Pid::from_u32(pid)];
    let nothing = ProcessRefreshKind::nothing();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, nothing);
    system
}

/// `None` when nothing runs as `pid`. A zombie has ended; in a container nobody may collect it.
fn started_at(pid: u32) -> Option<u64> {
    let system = look_up(pid);
    let process = system.process(Pid::from_u32(pid))?;
    (process.status() != ProcessStatus::Zombie).then(|| process.start_time())
}

pub(super) fn remember(path: &Path, kind: &str, pid: u32) {
    let Some(started_at) = started_at(pid) else {
        return;
    };
    let _file = locked(&FILE);
    let mut saved = read(path);
    saved.insert(
        kind.to_owned(),
        json!({ "pid": pid, "startedAt": started_at }),
    );
    if let Some(directory) = path.parent() {
        let _ = std::fs::create_dir_all(directory);
    }
    let _ = std::fs::write(path, Value::Object(saved).to_string());
}

/// Once the engine ended, so that no later process with its pid is taken for it.
pub(super) fn forget(path: &Path, kind: &str, pid: u32) {
    let _file = locked(&FILE);
    let mut saved = read(path);
    if saved.get(kind).is_some_and(|entry| entry["pid"] == pid) {
        saved.shift_remove(kind);
        let _ = std::fs::write(path, Value::Object(saved).to_string());
    }
}

/// The pid written down for `kind`, while the process that had it still runs.
fn still_runs(path: &Path, kind: &str) -> Option<u32> {
    let saved = read(path);
    let saved = saved.get(kind)?;
    let pid = u32::try_from(saved.get("pid")?.as_u64()?).ok()?;
    let saved = saved.get("startedAt")?.as_u64()?;
    (pid > 1 && is_same_start(started_at(pid)?, saved)).then_some(pid)
}

#[cfg(windows)]
async fn end(pid: u32, _force: bool) {
    let taskkill = ortres_shared::windows_system::windows_system32_path(
        &|name| std::env::var(name).ok(),
        "taskkill.exe",
    );
    let mut command = tokio::process::Command::new(taskkill);
    command.args(["/pid", &pid.to_string(), "/T", "/F"]);
    // CREATE_NO_WINDOW
    command.creation_flags(0x0800_0000);
    let _ = command.output().await;
}

#[cfg(not(windows))]
async fn end(pid: u32, force: bool) {
    let signal = if force {
        sysinfo::Signal::Kill
    } else {
        sysinfo::Signal::Term
    };
    if let Some(process) = look_up(pid).process(Pid::from_u32(pid)) {
        let _ = process.kill_with(signal);
    }
}

/// Whether `kind`'s engine was such a one and has ended now.
pub(super) async fn stop_left_behind(path: &Path, kind: &str) -> bool {
    let Some(pid) = still_runs(path, kind) else {
        return false;
    };
    for force in [false, true] {
        end(pid, force).await;
        let ended = async {
            while still_runs(path, kind) == Some(pid) {
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        };
        if tokio::time::timeout(STOP_GRACE, ended).await.is_ok() {
            forget(path, kind, pid);
            return true;
        }
    }
    false
}
