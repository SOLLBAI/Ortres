//! A server process, held by its handle from start to end.

use std::ffi::OsString;
use std::io::{PipeReader, PipeWriter};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use ortres_shared::windows_system::windows_system32_path;

use crate::update::quiet;

/// The Electron app's: a server gets this long to end, and as long again once it is killed.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);

/// The descriptor the bootstrap envelope is on. The standard library can only hand over the first
/// three; the Windows app uses the same one as Electron does.
pub const ENVELOPE_DESCRIPTOR: &str = if cfg!(windows) { "3" } else { "0" };

pub struct Launch<'a> {
    pub program: &'a Path,
    pub arguments: &'a [OsString],
    pub environment: &'a [(OsString, OsString)],
    pub folder: &'a Path,
    pub stdin: Option<PipeReader>,
    /// Not together with `stdin`.
    pub envelope: Option<PipeReader>,
    pub stdout: PipeWriter,
    pub stderr: PipeWriter,
}

pub struct Child(
    #[cfg(windows)] ortres_winfd::Process,
    #[cfg(not(windows))] std::process::Child,
);

impl Launch<'_> {
    #[cfg(windows)]
    pub fn spawn(self) -> std::io::Result<Child> {
        use std::os::windows::io::AsHandle as _;

        let mut line = OsString::new();
        ortres_winfd::push_argument(&mut line, self.program.as_os_str(), false);
        for argument in self.arguments {
            ortres_winfd::push_argument(&mut line, argument, false);
        }
        let nothing = std::fs::File::open("NUL")?;
        let stdin = self
            .stdin
            .as_ref()
            .map_or_else(|| nothing.as_handle(), |pipe| pipe.as_handle());
        let mut descriptors = vec![
            Some(stdin),
            Some(self.stdout.as_handle()),
            Some(self.stderr.as_handle()),
        ];
        if let Some(envelope) = &self.envelope {
            descriptors.push(Some(envelope.as_handle()));
        }
        ortres_winfd::Launch {
            application: self.program,
            command_line: &line,
            cwd: Some(self.folder),
            environment: Some(self.environment),
            detached: false,
            hide_window: true,
            descriptors: &descriptors,
        }
        .spawn()
        .map(Child)
    }

    #[cfg(not(windows))]
    pub fn spawn(self) -> std::io::Result<Child> {
        std::process::Command::new(self.program)
            .args(self.arguments)
            .env_clear()
            .envs(self.environment.iter().cloned())
            .current_dir(self.folder)
            .stdin(
                self.stdin
                    .or(self.envelope)
                    .map_or_else(Stdio::null, Stdio::from),
            )
            .stdout(self.stdout)
            .stderr(self.stderr)
            .spawn()
            .map(Child)
    }
}

impl Child {
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.0.try_wait()
    }

    pub fn has_ended(&mut self) -> bool {
        !matches!(self.try_wait(), Ok(None))
    }

    /// Whether it ended within `time`.
    pub fn wait_for(&mut self, time: Duration) -> bool {
        let deadline = Instant::now() + time;
        while !self.has_ended() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(POLL);
        }
        true
    }

    /// Asks the server to end, on Windows with the agents it runs: nothing there can be asked, and
    /// the agents would stay. The id is still this child's, since its handle is held.
    pub fn end_tree(&mut self) {
        if self.has_ended() {
            return;
        }
        let id = self.0.id().to_string();
        #[cfg(windows)]
        let mut end = {
            let env = |name: &str| std::env::var(name).ok();
            let mut end = quiet(windows_system32_path(&env, "taskkill.exe"));
            end.args(["/PID", &id, "/T", "/F"]);
            end
        };
        #[cfg(not(windows))]
        let mut end = {
            let mut end = quiet("kill");
            end.args(["-TERM", &id]);
            end
        };
        if let Err(error) = end.stdout(Stdio::null()).status() {
            eprintln!("Could not ask the server to end: {error}");
        }
    }

    /// Ends this one process if it has not ended within the grace.
    pub fn finish(&mut self) {
        if !self.wait_for(STOP_GRACE) {
            if let Err(error) = self.0.kill() {
                eprintln!("Could not stop a server: {error}");
            }
            self.wait_for(STOP_GRACE);
        }
    }
}
