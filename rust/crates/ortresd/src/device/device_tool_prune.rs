//! `pruneLocalDeviceTools` of `apps/server/src/device/deviceToolMaintenance.ts`. SSH hosts still run
//! its script, `DEVICE_TOOL_MAINTENANCE_SCRIPT`; both hold the same lock.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::cloud::service_selection_lock::process_alive;
use crate::device::device_toolchain::{AGENT_DEVICE_VERSION, DEVICE_HUB_VERSION};

const LOCKED: &str = "Device tool maintenance is locked. Retry when the other operation finishes.";
const LOCK_WAIT: Duration = Duration::from_secs(30);
const LOCK_RETRY: Duration = Duration::from_millis(50);

/// Removes a folder when it goes, for a wait that is given up.
struct Candidate(PathBuf);

impl Drop for Candidate {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The lock over the installed device tools, until it is dropped.
struct Maintenance {
    lock: PathBuf,
    owner: PathBuf,
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.owner);
        let _ = remove_empty_lock(&self.lock);
    }
}

fn is_taken(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty | ErrorKind::PermissionDenied
    )
}

fn unless_missing(done: io::Result<()>) -> io::Result<()> {
    match done {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

fn remove_empty_lock(lock: &Path) -> io::Result<()> {
    match std::fs::remove_dir(lock) {
        Err(error) if is_taken(&error) => Ok(()),
        done => unless_missing(done),
    }
}

/// Removes the owner of `lock` if its process has ended.
fn remove_dead_owner(lock: &Path) -> io::Result<()> {
    let owners = match std::fs::read_dir(lock) {
        Ok(owners) => owners.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let [owner] = owners.as_slice() else {
        return Ok(());
    };
    let pid = std::fs::read(owner.path())
        .ok()
        .and_then(|text| serde_json::from_slice::<Value>(&text).ok())
        .and_then(|holder| holder.get("pid")?.as_u64())
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|pid| *pid > 0);
    if pid.is_some_and(|pid| matches!(process_alive(pid), Ok(false))) {
        // The file name belongs to that owner alone, so this never removes the next one's.
        return unless_missing(std::fs::remove_file(owner.path()));
    }
    Ok(())
}

async fn hold(root: &Path) -> io::Result<Maintenance> {
    std::fs::create_dir_all(root)?;
    let nonce = Uuid::new_v4();
    let pid = std::process::id();
    let lock = root.join(".maintenance-lock");
    let owner = format!("{pid}.{nonce}.json");
    let candidate = Candidate(root.join(format!(".maintenance-lock.{nonce}")));
    std::fs::create_dir(&candidate.0)?;
    std::fs::write(candidate.0.join(&owner), json!({ "pid": pid }).to_string())?;
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        // A folder that already holds its owner: a rename never replaces another one that does.
        match std::fs::rename(&candidate.0, &lock) {
            Ok(()) => {
                let owner = lock.join(owner);
                return Ok(Maintenance { lock, owner });
            }
            Err(error) if is_taken(&error) => {}
            Err(error) => return Err(error),
        }
        let contended = lock.clone();
        // On Windows it asks a program whether the owner is alive.
        let checked = tokio::task::spawn_blocking(move || {
            remove_dead_owner(&contended)?;
            remove_empty_lock(&contended)
        });
        checked.await.map_err(io::Error::other)??;
        if Instant::now() >= deadline {
            return Err(io::Error::new(ErrorKind::WouldBlock, LOCKED));
        }
        tokio::time::sleep(LOCK_RETRY).await;
    }
}

struct Install {
    version: String,
    directory: PathBuf,
    modified: SystemTime,
}

/// The three numbers of `1.2.3` or `1.2.3-rest`, and the rest.
fn version_parts(version: &str) -> Option<([u64; 3], &str)> {
    let (numbers, rest) = match version.split_once('-') {
        Some((_, "")) => return None,
        Some((numbers, rest)) => (numbers, rest),
        None => (version, ""),
    };
    let is_rest = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-');
    let mut parts = numbers.split('.').map(|part| {
        let is_number = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        is_number.then(|| part.parse().unwrap_or(u64::MAX))
    });
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    (parts.next().is_none() && rest.bytes().all(is_rest)).then_some((numbers, rest))
}

fn completed(parent: &Path, version: String) -> Option<Install> {
    version_parts(&version)?;
    let directory = parent.join(&version);
    if !std::fs::symlink_metadata(&directory).ok()?.is_dir() {
        return None;
    }
    let marker = directory.join(".install-complete");
    let is_complete = std::fs::read_to_string(&marker).ok()?.trim() == version;
    let modified = std::fs::metadata(&marker).ok()?.modified().ok()?;
    is_complete.then_some(Install {
        version,
        directory,
        modified,
    })
}

fn newer(left: &Install, right: &Install) -> Ordering {
    let modified = left.modified.cmp(&right.modified);
    modified.then_with(|| version_parts(&left.version).cmp(&version_parts(&right.version)))
}

/// A path as it is compared: Windows takes both separators and any case.
fn comparable(path: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        path.replace('/', "\\").to_lowercase().into()
    } else {
        path.into()
    }
}

/// The installs under `parent` that may go: neither `required`, nor the last other one that
/// completed, nor one that a running program was started from. `commands` holds the command lines
/// of all programs.
fn outdated(parent: &Path, required: &str, commands: &str) -> Vec<PathBuf> {
    let names = std::fs::read_dir(parent).into_iter().flatten().flatten();
    let installs: Vec<Install> = names
        .filter_map(|entry| completed(parent, entry.file_name().into_string().ok()?))
        .collect();
    let (needed, others): (Vec<Install>, Vec<Install>) = installs
        .into_iter()
        .partition(|install| install.version == required);
    if needed.is_empty() {
        return Vec::new();
    }
    let commands = comparable(commands);
    let previous = others.iter().max_by(|left, right| newer(left, right));
    let previous = previous.map(|install| install.version.clone());
    others
        .into_iter()
        .filter(|install| Some(&install.version) != previous.as_ref())
        .map(|install| install.directory)
        .filter(|directory| {
            let inside = format!("{}{}", directory.display(), std::path::MAIN_SEPARATOR);
            !commands.contains(&*comparable(&inside))
        })
        .collect()
}

/// `tool` is "hub" or "agent"; `commands` reads the command lines of all programs, or `None` where
/// they cannot be read, and then nothing is removed.
pub async fn prune_local_device_tools(
    base_dir: &str,
    tool: &str,
    commands: impl Future<Output = Option<String>>,
) -> io::Result<()> {
    let root = Path::new(base_dir).join("tools");
    let (name, required) = if tool == "hub" {
        ("expo-device-hub", DEVICE_HUB_VERSION)
    } else {
        ("agent-device", AGENT_DEVICE_VERSION)
    };
    let _maintenance = hold(&root).await?;
    let Some(commands) = commands.await.filter(|commands| !commands.is_empty()) else {
        return Ok(());
    };
    for directory in outdated(&root.join(name), required, &commands) {
        unless_missing(std::fs::remove_dir_all(directory))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "device_tool_prune_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
