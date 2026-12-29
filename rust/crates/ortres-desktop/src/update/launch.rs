use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::OnceLock;

use super::root::{Root, is_version};
use super::state::State;
use super::{During as _, UpdateError, package};

/// Names the file a new version has to make for the launcher to keep it.
pub const STARTED_FILE_ENV: &str = "ORTRES_NATIVE_STARTED_FILE";

/// What the launcher saw of a start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Started {
    Yes,
    No,
    /// An app that runs already took over, so this version was not tried.
    HandedOver,
}

fn remove(path: &Path) -> Result<(), UpdateError> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error).during("remove a file"),
        _ => Ok(()),
    }
}

/// Starts the version that is next. `start` gets its program and, for a new version, the file to
/// wait for. It must have ended a program that did not make that file.
pub fn launch(
    root: &Root,
    mut start: impl FnMut(&Path, Option<&Path>) -> std::io::Result<Started>,
) -> Result<(), UpdateError> {
    let lock = root.lock()?;
    let mut state = root.recover_state()?;
    if state.trial.is_some() && root.started_file(&state.current).is_file() {
        // It started, and the launcher ended before it could say so.
        state.confirm();
    }
    if !root.program(&state.current).is_file() {
        state.roll_back();
    }
    if state.begin_start() {
        let started = root.started_file(&state.current);
        remove(&started)?;
        root.write_state(&state)?;
        let outcome = start(&root.program(&state.current), Some(&started));
        match outcome.unwrap_or(Started::No) {
            Started::No => state.roll_back(),
            seen => {
                if seen == Started::Yes {
                    state.confirm();
                } else {
                    state.forget_start();
                }
                root.write_state(&state)?;
                return remove(&started);
            }
        }
    }
    root.write_state(&state)?;
    drop(lock);
    match start(&root.program(&state.current), None).during("start the app")? {
        Started::No => Err(UpdateError::NotStarted),
        Started::Yes | Started::HandedOver => Ok(()),
    }
}

/// Makes `version`, whose folder an installer has just filled, the next one to start.
pub fn install(root: &Root, version: &str) -> Result<(), UpdateError> {
    if !is_version(version) {
        return Err(UpdateError::Package("its version is not valid".to_owned()));
    }
    package::verify(&root.version_folder(version), version)?;
    let _lock = root.lock()?;
    let state = match root.read_state() {
        Ok(mut state) => {
            state.install(version);
            state
        }
        Err(_) => State::new(version),
    };
    remove(&root.started_file(version))?;
    root.write_state(&state)
}

/// Tells the launcher, if it waits, that this version works. `false` when that failed: the
/// launcher will go back to the last version, so this one may change nothing.
pub fn confirm_start() -> bool {
    static CONFIRMED: OnceLock<bool> = OnceLock::new();
    *CONFIRMED.get_or_init(|| {
        let Some(path) = std::env::var_os(STARTED_FILE_ENV) else {
            return true;
        };
        File::create(&path)
            .inspect_err(|error| {
                eprintln!("Could not confirm that the new version started: {error}");
            })
            .is_ok()
    })
}
