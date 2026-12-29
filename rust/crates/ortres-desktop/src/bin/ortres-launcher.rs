//! What the shortcuts of an installed copy open: `Ortres Native.exe` beside the `versions` folder.
//! It starts the version that is next, goes back when a new one does not start, and ends. The copy
//! in a version's folder also keeps that version's server for the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use ortres_desktop::instance::HANDED_OVER;
use ortres_desktop::local_server::{self, KEEP_ARGUMENT};
use ortres_desktop::update::{self, Root, Started, UpdateError};

/// For the first window of a new version, on a slow disk with a virus scanner at work.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);
/// Nothing shows what a program without a console prints.
const ERROR_FILE: &str = "launcher-error.txt";

fn start(
    program: &Path,
    started: Option<&Path>,
    arguments: &[OsString],
    timeout: Duration,
) -> std::io::Result<Started> {
    let mut command = Command::new(program);
    command.args(arguments);
    let Some(started) = started else {
        return command
            .env_remove(update::STARTED_FILE_ENV)
            .spawn()
            .map(|_| Started::Yes);
    };
    let mut child = command.env(update::STARTED_FILE_ENV, started).spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        let ended = child.try_wait()?;
        if started.is_file() {
            return Ok(Started::Yes);
        }
        if let Some(status) = ended {
            return Ok(if status.code() == Some(HANDED_OVER.into()) {
                Started::HandedOver
            } else {
                Started::No
            });
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Ok(Started::No);
        }
        std::thread::sleep(POLL);
    }
}

fn run(root: &Root, arguments: &[OsString]) -> Result<(), UpdateError> {
    if let [command, version] = arguments
        && command == "--install"
    {
        let version = version.to_str().ok_or(UpdateError::State)?;
        return update::install(root, version);
    }
    update::launch(root, |program, started| {
        start(program, started, arguments, START_TIMEOUT)
    })
}

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if matches!(&arguments[..], [only] if only == KEEP_ARGUMENT) {
        return local_server::keep();
    }
    let root = std::env::current_exe()
        .map_err(|error| UpdateError::Io("find the launcher", error))
        .and_then(|program| Root::open(program.parent().ok_or(UpdateError::NotInstalled)?));
    let result = root.and_then(|root| {
        let errors = root.folder().join(ERROR_FILE);
        let result = run(&root, &arguments);
        // Both only help to find a fault; neither may hide it.
        let _ = match &result {
            Ok(()) => std::fs::remove_file(errors),
            Err(error) => std::fs::write(&errors, format!("{error}\n")).map(|()| {
                // As from a shortcut.
                if arguments.is_empty() {
                    update::show_text(&errors);
                }
            }),
        };
        result
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
