//! The heartbeat a server without Node sends while its first start copies and checks the data.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_shared::atomic_write::write_file_string_atomically;
use ortres_shared::startup_progress::{
    STARTUP_CHECKING_MESSAGE, STARTUP_COPYING_MESSAGE, STARTUP_PHASE_CHECKING,
    STARTUP_PHASE_COPYING, STARTUP_PHASE_STARTING, STARTUP_PROGRESS_FILE,
    STARTUP_PROGRESS_INTERVAL, STARTUP_STARTING_MESSAGE, StartupProgress, startup_progress_line,
};

enum Command {
    Phase(&'static str, &'static str),
    Stop,
}

/// Keeps telling both callers that the first start is still working; stops and clears the record
/// when dropped.
pub(crate) struct StartupProgressReporter {
    commands: Option<Sender<Command>>,
    thread: Option<JoinHandle<()>>,
}

impl StartupProgressReporter {
    pub(crate) fn start(state_dir: &Path, first_start: bool) -> Self {
        let path = state_dir.join(STARTUP_PROGRESS_FILE);
        let (commands, receiver) = channel();
        let (phase, message, immediate) = if first_start {
            (STARTUP_PHASE_COPYING, STARTUP_COPYING_MESSAGE, true)
        } else {
            (STARTUP_PHASE_STARTING, STARTUP_STARTING_MESSAGE, false)
        };
        let thread = std::thread::Builder::new()
            .name("startup progress".to_owned())
            .spawn(move || report(receiver, path, phase, message, immediate))
            .ok();
        Self {
            commands: Some(commands),
            thread,
        }
    }

    pub(crate) fn set_phase(&self, phase: &'static str, message: &'static str) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(Command::Phase(phase, message));
        }
    }

    pub(crate) fn checking(&self) {
        self.set_phase(STARTUP_PHASE_CHECKING, STARTUP_CHECKING_MESSAGE);
    }
}

impl Drop for StartupProgressReporter {
    fn drop(&mut self) {
        if let Some(commands) = self.commands.take() {
            let _ = commands.send(Command::Stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn report(
    receiver: Receiver<Command>,
    path: PathBuf,
    mut phase: &'static str,
    mut message: &'static str,
    mut immediate: bool,
) {
    let pid = std::process::id();
    let mut sequence = 0_u64;
    let mut publish = |phase: &str, message: &str| {
        sequence += 1;
        let progress = StartupProgress {
            pid,
            phase: phase.to_owned(),
            message: message.to_owned(),
            sequence,
            updated_at: now_ms(),
        };
        let line = startup_progress_line(&progress);
        println!("{line}");
        let _ = std::io::stdout().flush();
        let _ = write_file_string_atomically(&path, &format!("{line}\n"));
    };
    loop {
        if immediate {
            immediate = false;
            publish(phase, message);
        }
        match receiver.recv_timeout(STARTUP_PROGRESS_INTERVAL) {
            Ok(Command::Phase(next_phase, next_message)) => {
                phase = next_phase;
                message = next_message;
                publish(phase, message);
            }
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => publish(phase, message),
        }
    }
    let _ = std::fs::remove_file(&path);
}
