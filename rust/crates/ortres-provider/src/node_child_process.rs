#![allow(dead_code)]
//! What `@effect/platform-node`'s `NodeChildProcessSpawner` does for `ChildProcess.make`, over
//! tokio. Each child leads its own process group; closing or dropping its scope ends the child
//! and the processes it left in that group.

use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Notify, watch};

const PROCESS_GROUP_GRACE: Duration = Duration::from_secs(1);
const PROCESS_GROUP_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// The `ChildProcess.make` options the providers use.
#[derive(Debug, Clone, Default)]
pub struct ChildCommand {
    pub command: String,
    pub args: Vec<String>,
    /// Runs `command args…` as shell source, as Node's `shell: true` does.
    pub shell: bool,
    pub cwd: Option<String>,
    /// `None` inherits this process's environment.
    pub env: Option<Vec<(String, String)>>,
    /// Adds `env` to this process's environment instead of replacing it.
    pub extend_env: bool,
    /// How long closing the scope waits after SIGTERM before SIGKILL; `None` waits for the exit.
    pub force_kill_after: Option<Duration>,
}

/// The exit code, or how the process ended without one.
pub type Exit = Result<i32, String>;

pub struct SpawnedChild {
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    pub scope: ChildScope,
}

/// The process's scope. Dropping it closes it in the background.
pub struct ChildScope {
    process: Arc<Process>,
    force_kill_after: Option<Duration>,
    /// Node pipes stdin and leaves it open, so a child that reads it waits instead of ending.
    stdin: Mutex<Option<ChildStdin>>,
    closed: AtomicBool,
}

struct Process {
    pid: Option<u32>,
    exited: watch::Receiver<Option<Exit>>,
    /// Kills the child itself, for when its group cannot be signalled.
    kill_child: Arc<Notify>,
}

fn base_command(input: &ChildCommand) -> Command {
    if !input.shell {
        let mut process = Command::new(&input.command);
        process.args(&input.args);
        return process;
    }
    let line = std::iter::once(input.command.as_str())
        .chain(input.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    #[cfg(windows)]
    {
        let mut process =
            Command::new(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()));
        process
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{line}\""));
        process
    }
    #[cfg(not(windows))]
    {
        let mut process = Command::new("/bin/sh");
        process.args(["-c", &line]);
        process
    }
}

/// libuv passes these to a child whose environment leaves them out.
#[cfg(windows)]
const REQUIRED_WINDOWS_VARIABLES: [&str; 11] = [
    "HOMEDRIVE",
    "HOMEPATH",
    "LOGONSERVER",
    "PATH",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// Must run inside a tokio runtime.
pub fn spawn_child(input: &ChildCommand) -> io::Result<SpawnedChild> {
    spawn_child_in_group(input, true)
}

/// [`spawn_child`] with Node's `detached` as `leads_group`. A child that leads no group, or has
/// yet to start one, is signalled by itself.
pub fn spawn_child_in_group(input: &ChildCommand, leads_group: bool) -> io::Result<SpawnedChild> {
    let mut process = base_command(input);
    process
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(cwd) = &input.cwd {
        process.current_dir(cwd);
    }
    if let Some(env) = &input.env {
        if !input.extend_env {
            process.env_clear();
            #[cfg(windows)]
            for name in REQUIRED_WINDOWS_VARIABLES {
                if let Some(value) = std::env::var_os(name) {
                    process.env(name, value);
                }
            }
        }
        process.envs(env.iter().map(|(name, value)| (name, value)));
    }
    #[cfg(unix)]
    if leads_group {
        process.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = leads_group;
    #[cfg(windows)]
    process.creation_flags(CREATE_NO_WINDOW);
    let mut child = process.spawn()?;
    let (exit, exited) = watch::channel(None);
    let kill_child = Arc::new(Notify::new());
    let spawned = SpawnedChild {
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        scope: ChildScope {
            process: Arc::new(Process {
                pid: child.id(),
                exited,
                kill_child: Arc::clone(&kill_child),
            }),
            force_kill_after: input.force_kill_after,
            stdin: Mutex::new(child.stdin.take()),
            closed: AtomicBool::new(false),
        },
    };
    tokio::spawn(supervise(child, exit, kill_child));
    Ok(spawned)
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

async fn supervise(mut child: Child, exit: watch::Sender<Option<Exit>>, kill_child: Arc<Notify>) {
    let pid = child.id();
    let status = loop {
        tokio::select! {
            status = child.wait() => break exit_of(status),
            () = kill_child.notified() => {
                let _ = child.start_kill();
            }
        }
    };
    let failed = matches!(status, Ok(code) if code != 0);
    exit.send_replace(Some(status));
    if failed {
        signal_group(pid, "TERM").await;
    }
}

fn exit_of(status: io::Result<ExitStatus>) -> Exit {
    let status = status.map_err(|error| error.to_string())?;
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Err(format!(
            "Process interrupted due to receipt of signal: '{}'",
            signal_name(signal)
        ));
    }
    status.code().ok_or_else(|| status.to_string())
}

#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        other => return other.to_string(),
    }
    .to_owned()
}

impl Process {
    fn is_running(&self) -> bool {
        self.exited.borrow().is_none()
    }

    async fn exit(&self) -> Exit {
        let mut exited = self.exited.clone();
        let exit = match exited.wait_for(Option::is_some).await {
            Ok(exit) => exit.clone(),
            Err(_) => None,
        };
        exit.unwrap_or_else(|| Err("The process supervisor stopped".to_owned()))
    }

    /// `signal` to the group, then SIGKILL once the deadline passes; returns after the exit.
    async fn kill(&self, signal: &str, force_kill_after: Option<Duration>) {
        if !self.is_running() {
            return;
        }
        if cfg!(windows) {
            if !taskkill(self.pid).await {
                self.kill_child.notify_one();
            }
            let _ = self.exit().await;
            return;
        }
        // `ChildProcess.kill` falls back to the process when there is no group to signal.
        if !signal_group(self.pid, signal).await && !signal_one(self.pid, signal).await {
            self.kill_child.notify_one();
        }
        let exited = async {
            let _ = self.exit().await;
            await_group_exit(self.pid).await;
        };
        let Some(deadline) = force_kill_after else {
            exited.await;
            return;
        };
        if tokio::time::timeout(deadline, exited).await.is_err() {
            signal_group(self.pid, "KILL").await;
            self.kill_child.notify_one();
            let _ = self.exit().await;
        }
    }

    async fn close(&self, force_kill_after: Option<Duration>) {
        if self.is_running() {
            self.kill("TERM", force_kill_after).await;
            return;
        }
        // Windows has no group to find an exited child's leftovers through.
        if cfg!(windows) || !signal_group(self.pid, "TERM").await {
            return;
        }
        let grace = force_kill_after.unwrap_or(PROCESS_GROUP_GRACE);
        if tokio::time::timeout(grace, await_group_exit(self.pid))
            .await
            .is_err()
        {
            signal_group(self.pid, "KILL").await;
            let _ = tokio::time::timeout(PROCESS_GROUP_GRACE, await_group_exit(self.pid)).await;
        }
    }
}

impl ChildScope {
    pub fn pid(&self) -> Option<u32> {
        self.process.pid
    }

    pub fn is_running(&self) -> bool {
        self.process.is_running()
    }

    pub fn exit_code(&self) -> impl Future<Output = Exit> + Send + 'static {
        let process = Arc::clone(&self.process);
        async move { process.exit().await }
    }

    pub fn take_stdin(&self) -> Option<ChildStdin> {
        self.stdin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub async fn kill(&self, force_kill_after: Option<Duration>) {
        self.process.kill("TERM", force_kill_after).await;
    }

    /// SIGKILL to the group.
    pub async fn force_kill(&self) {
        self.process.kill("KILL", None).await;
    }

    pub async fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            self.process.close(self.force_kill_after).await;
        }
    }
}

impl Drop for ChildScope {
    fn drop(&mut self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        // Without a runtime the supervisor is gone too, and `kill_on_drop` has ended the child.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let process = Arc::clone(&self.process);
            let force_kill_after = self.force_kill_after;
            runtime.spawn(async move { process.close(force_kill_after).await });
        }
    }
}

async fn await_group_exit(pid: Option<u32>) {
    while signal_group(pid, "0").await {
        tokio::time::sleep(PROCESS_GROUP_POLL_INTERVAL).await;
    }
}

/// `taskkill /pid <pid> /T /F`.
pub(crate) async fn taskkill(pid: Option<u32>) -> bool {
    let Some(pid) = pid else { return false };
    let taskkill = ortres_shared::windows_system::windows_system32_path(
        &|name| std::env::var(name).ok(),
        "taskkill.exe",
    );
    let mut command = Command::new(taskkill);
    command
        .args(["/pid", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command.status().await.is_ok_and(|status| status.success())
}

/// `process.kill(-pid, signal)`; whether the group took it. Safe Rust has no kill(2) without
/// another crate. Refuses the pids that would name this process's own group or every process of
/// the user.
async fn signal_group(pid: Option<u32>, signal: &str) -> bool {
    let Some(pid) = pid.filter(|pid| *pid > 1) else {
        return false;
    };
    if cfg!(windows) {
        return false;
    }
    Command::new("/bin/sh")
        .args(["-c", "kill -s \"$1\" -- \"-$2\"", "t3-kill", signal])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

/// `process.kill(pid, signal)`, with the guard of [`signal_group`].
async fn signal_one(pid: Option<u32>, signal: &str) -> bool {
    let Some(pid) = pid.filter(|pid| *pid > 1) else {
        return false;
    };
    if cfg!(windows) {
        return false;
    }
    Command::new("/bin/sh")
        .args(["-c", "kill -s \"$1\" -- \"$2\"", "t3-kill", signal])
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

/// Node's message for a process that did not start.
pub fn spawn_error_message(command: &str, error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("spawn {command} ENOENT"),
        io::ErrorKind::PermissionDenied => format!("spawn {command} EACCES"),
        _ => error.to_string(),
    }
}

/// A pipe's chunks until it ends or fails.
pub fn chunks<R>(reader: Option<R>) -> BoxStream<'static, Vec<u8>>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    stream::unfold(reader, |reader| async move {
        let mut reader = reader?;
        let mut chunk = vec![0; 64 * 1024];
        let length = reader.read(&mut chunk).await.ok()?;
        chunk.truncate(length);
        (length > 0).then_some((chunk, Some(reader)))
    })
    .boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn shell(line: &str) -> ChildCommand {
        ChildCommand {
            command: line.to_owned(),
            shell: true,
            force_kill_after: Some(Duration::from_secs(5)),
            ..ChildCommand::default()
        }
    }

    fn sleeper() -> ChildCommand {
        let mut command = shell("");
        command.shell = false;
        // Neither command ends by itself while the test runs.
        (command.command, command.args) = if cfg!(windows) {
            (
                "ping".to_owned(),
                vec!["-n".to_owned(), "600".to_owned(), "127.0.0.1".to_owned()],
            )
        } else {
            ("sleep".to_owned(), vec!["600".to_owned()])
        };
        command
    }

    #[tokio::test]
    async fn runs_a_shell_line_with_its_arguments_and_only_the_given_environment() {
        let mut command = shell("echo");
        command.args = vec![
            if cfg!(windows) {
                "%ORTRES_SPAWN%"
            } else {
                "$ORTRES_SPAWN"
            }
            .to_owned(),
            "arg&".to_owned(),
            "exit 3".to_owned(),
        ];
        if cfg!(unix) {
            command.args[1] = "arg;".to_owned();
        }
        command.env = Some(vec![("ORTRES_SPAWN".to_owned(), "set".to_owned())]);
        let child = spawn_child(&command).unwrap();
        let output = chunks(child.stdout).collect::<Vec<_>>().await.concat();
        assert_eq!(String::from_utf8(output).unwrap().trim(), "set arg");
        assert_eq!(child.scope.exit_code().await, Ok(3));
    }

    #[tokio::test]
    async fn kills_a_running_child_and_reports_how_it_ended() {
        let child = spawn_child(&sleeper()).unwrap();
        child.scope.kill(Some(Duration::from_secs(5))).await;
        assert!(!child.scope.is_running());
        let exit = child.scope.exit_code().await;
        if cfg!(windows) {
            assert_ne!(exit, Ok(0));
        } else {
            assert!(exit.unwrap_err().contains("'SIGTERM'"));
        }
    }

    #[tokio::test]
    async fn ends_the_child_when_its_scope_is_dropped() {
        let child = spawn_child(&sleeper()).unwrap();
        let exit = child.scope.exit_code();
        drop(child);
        assert_ne!(exit.await, Ok(0));
    }
}
