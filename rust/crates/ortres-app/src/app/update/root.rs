use std::cmp::Ordering;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::semver::{compare_semver_versions, parse_semver};

use super::state::State;
use super::{During, UpdateError};

/// The launchers of installed copies start the program of this name, so the app has to be
/// packaged under it, or those copies cannot move on to it.
const PROGRAM: &str = if cfg!(windows) {
    "ortres-desktop.exe"
} else {
    "ortres-desktop"
};
/// The launcher as a version carries it. The installer gives the copy beside `versions` the name
/// that shortcuts show.
const PACKAGED_LAUNCHER: &str = "ortres-launcher.exe";
const LAUNCHER: &str = "Ortres Native.exe";
/// What runs from a version's folder while that version is in use.
const PROGRAMS: [&str; 7] = [
    PROGRAM,
    // It keeps the server, and may end a little after the app.
    PACKAGED_LAUNCHER,
    "ortresd/ortresd.exe",
    "server/t3.exe",
    "agent-host/m3-agent-host.exe",
    "acp-mcp-bridge/t3-acp-mcp-bridge.exe",
    "resource-monitor/t3-resource-monitor.exe",
];
/// The installer writes it first, and touches no folder that holds files but not this one.
const MARKER: &str = "ortres-native.marker";
const VERSIONS: &str = "versions";
const STATE: &str = "state.json";

/// The folder of an installed copy.
#[derive(Clone, Debug)]
pub struct Root(PathBuf);

/// A whole version that is safe as a folder name; `parse_semver` also takes `1.2`.
pub fn is_version(value: &str) -> bool {
    let numbers = value.split('-').next().unwrap_or_default();
    parse_semver(value).is_some()
        && numbers.split('.').count() == 3
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        && value.starts_with(|first: char| first.is_ascii_digit())
        && value.ends_with(|last: char| last.is_ascii_alphanumeric())
}

impl Root {
    pub fn open(folder: &Path) -> Result<Self, UpdateError> {
        if folder.join(MARKER).is_file() {
            Ok(Self(folder.to_owned()))
        } else {
            Err(UpdateError::NotInstalled)
        }
    }

    /// The copy that `program` was started from, and its version; `None` for a build that is not
    /// installed.
    pub fn of_program(program: &Path) -> Option<(Self, String)> {
        let folder = program.parent()?;
        let version = folder.file_name()?.to_str().filter(|it| is_version(it))?;
        let versions = folder.parent()?;
        if versions.file_name()? != VERSIONS {
            return None;
        }
        Some((Self::open(versions.parent()?).ok()?, version.to_owned()))
    }

    pub fn folder(&self) -> &Path {
        &self.0
    }

    pub fn version_folder(&self, version: &str) -> PathBuf {
        self.0.join(VERSIONS).join(version)
    }

    pub fn program(&self, version: &str) -> PathBuf {
        self.version_folder(version).join(PROGRAM)
    }

    pub fn launcher(&self) -> PathBuf {
        self.0.join(LAUNCHER)
    }

    pub fn downloads(&self) -> PathBuf {
        self.0.join("downloads")
    }

    /// The file a new version makes once it has drawn its window.
    pub fn started_file(&self, version: &str) -> PathBuf {
        self.0.join(format!("started-{version}"))
    }

    pub fn read_state(&self) -> Result<State, UpdateError> {
        let text = std::fs::read_to_string(self.0.join(STATE)).during("read the state file")?;
        let state: State = serde_json::from_str(&text).map_err(|_| UpdateError::State)?;
        if state.versions().all(is_version) {
            Ok(state)
        } else {
            Err(UpdateError::State)
        }
    }

    /// The state, or the newest version there is when the file is lost or damaged.
    pub fn recover_state(&self) -> Result<State, UpdateError> {
        self.read_state().or_else(|error| {
            self.installed()?
                .into_iter()
                .filter(|version| is_version(version) && self.program(version).is_file())
                .max_by(|left, right| compare_semver_versions(left, right))
                .map(|version| State::new(&version))
                .ok_or(error)
        })
    }

    /// One rename: after a crash the file is the old one or the new one.
    pub fn write_state(&self, state: &State) -> Result<(), UpdateError> {
        let text = serde_json::to_string(state).map_err(|_| UpdateError::State)?;
        write_file_string_atomically(self.0.join(STATE), &text).during("save the state file")
    }

    /// Held by whoever changes the state, and by the launcher until a new version has started.
    pub fn lock(&self) -> Result<File, UpdateError> {
        let file = self.lock_file("state.lock")?;
        file.lock().during("lock the installed copy")?;
        Ok(file)
    }

    /// `None` while another window looks for updates.
    pub fn try_lock_updater(&self) -> Result<Option<File>, UpdateError> {
        let file = self.lock_file("updater.lock")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error).during("lock the updater"),
        }
    }

    fn lock_file(&self, name: &str) -> Result<File, UpdateError> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.0.join(name))
            .during("open a lock file")
    }

    fn installed(&self) -> Result<Vec<String>, UpdateError> {
        let entries = std::fs::read_dir(self.0.join(VERSIONS)).during("list the versions")?;
        Ok(entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .collect())
    }

    /// Removes the versions nothing uses and what broken-off updates left. Only for the holder of
    /// the updater's lock.
    pub fn prune(&self, state: &State) -> Result<(), UpdateError> {
        for name in self.installed()? {
            let folder = self.version_folder(&name);
            if !state.uses(&name) && !in_use(&folder) {
                // What is left is tried again at the next check.
                let _ = std::fs::remove_dir_all(&folder);
            }
        }
        Ok(())
    }

    /// Replaces the launcher with the one of `version`, unless it is the same or runs.
    pub fn refresh_launcher(&self, version: &str) -> Result<(), UpdateError> {
        let packaged = self.version_folder(version).join(PACKAGED_LAUNCHER);
        let launcher = self.launcher();
        let read = |path: &Path| std::fs::read(path).during("read the launcher");
        let new = read(&packaged)?;
        if read(&launcher).is_ok_and(|old| old == new) {
            return Ok(());
        }
        let staged = self.0.join(format!("{LAUNCHER}.new"));
        std::fs::write(&staged, new).during("write the launcher")?;
        std::fs::rename(&staged, &launcher).during("replace the launcher")
    }
}

/// Windows lets a folder be renamed or partly deleted while a program runs from it, but never opens
/// a running program for writing.
fn in_use(folder: &Path) -> bool {
    PROGRAMS.iter().any(|program| {
        OpenOptions::new()
            .write(true)
            .open(folder.join(program))
            .is_err_and(|error| error.kind() != ErrorKind::NotFound)
    })
}

pub fn is_newer(version: &str, than: &str) -> bool {
    compare_semver_versions(version, than) == Ordering::Greater
}
