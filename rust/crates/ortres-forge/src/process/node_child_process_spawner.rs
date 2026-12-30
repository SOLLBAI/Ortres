#![allow(dead_code)]
//! The production `ChildProcessSpawner`: what `@effect/platform-node`'s `NodeChildProcessSpawner`
//! does for `ChildProcess.make`, over tokio.
//!
//! Dropping the handle stands in for closing the scope: it ends the child and the processes it
//! left in its group.

use std::collections::HashMap;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{oneshot, watch};

use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

const PROCESS_GROUP_GRACE: Duration = Duration::from_secs(1);
const PROCESS_GROUP_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// `ChildProcess.make`'s `stdin`, `stdout` and `stderr` options the server uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StdioOption {
    #[default]
    Pipe,
    Ignore,
}

impl StdioOption {
    fn stdio(self) -> Stdio {
        match self {
            Self::Pipe => Stdio::piped(),
            Self::Ignore => Stdio::null(),
        }
    }
}

/// The default pipes all three streams.
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeChildProcessSpawner {
    pub stdin: StdioOption,
    pub stderr: StdioOption,
}

/// `toPlatformError`.
pub fn to_platform_error(method: &str, error: &io::Error, command: &str, args: &[String]) -> Value {
    let tag = match error.kind() {
        io::ErrorKind::NotFound => "NotFound",
        io::ErrorKind::PermissionDenied => "PermissionDenied",
        io::ErrorKind::AlreadyExists => "AlreadyExists",
        io::ErrorKind::TimedOut => "TimedOut",
        _ => "Unknown",
    };
    let invocation = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    json!({
        "_tag": "PlatformError",
        "reason": {
            "_tag": tag,
            "module": "ChildProcess",
            "method": method,
            "pathOrDescriptor": invocation,
            "description": error.to_string(),
        },
        "message": format!("{tag}: ChildProcess.{method} ({invocation}): {error}"),
    })
}

/// `handleErrnoException`'s tag for a failed `access`.
fn access_tag(error: &io::Error) -> &'static str {
    // libuv answers `ENOENT` for these: no such drive, name, path or folder.
    #[cfg(windows)]
    if matches!(error.raw_os_error(), Some(15 | 123 | 161 | 267)) {
        return "NotFound";
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        return "BadResource";
    }
    match error.kind() {
        io::ErrorKind::NotFound => "NotFound",
        io::ErrorKind::PermissionDenied => "PermissionDenied",
        io::ErrorKind::NotADirectory => "BadResource",
        io::ErrorKind::ResourceBusy => "Busy",
        _ => "Unknown",
    }
}

/// `resolveWorkingDirectory`'s `fs.access(cwd)`, before anything is started: otherwise a deleted
/// folder reads as a missing program.
pub async fn check_working_directory(cwd: Option<&str>) -> Result<(), Value> {
    let Some(cwd) = cwd else {
        return Ok(());
    };
    let path = cwd.to_owned();
    // A folder on a share that is gone can take long to answer.
    let found = tokio::task::spawn_blocking(move || std::fs::metadata(path).map(drop))
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)));
    found.map_err(|error| {
        let tag = access_tag(&error);
        json!({
            "_tag": "PlatformError",
            "reason": {
                "_tag": tag,
                "module": "FileSystem",
                "method": "access",
                "pathOrDescriptor": cwd,
                "syscall": "access",
                "cause": { "name": "Error", "message": error.to_string() },
            },
            "message": format!("{tag}: FileSystem.access ({cwd})"),
        })
    })
}

fn base_command(command: &str, args: &[String], shell: bool) -> Command {
    if !shell {
        let mut process = Command::new(command);
        process.args(args);
        return process;
    }
    let line = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    #[cfg(windows)]
    {
        // Node's `shell: true` on Windows.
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

impl ChildProcessSpawner for NodeChildProcessSpawner {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let options = *self;
        Box::pin(async move {
            check_working_directory(cwd.as_deref()).await?;
            let mut process = base_command(&command, &args, shell);
            process
                .stdin(options.stdin.stdio())
                .stdout(Stdio::piped())
                .stderr(options.stderr.stdio())
                .kill_on_drop(true);
            if let Some(cwd) = &cwd {
                process.current_dir(cwd);
            }
            if let Some(env) = &env {
                if !extend_env {
                    process.env_clear();
                }
                process.envs(env);
            }
            #[cfg(unix)]
            process.process_group(0);
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                process.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = process
                .spawn()
                .map_err(|error| to_platform_error("spawn", &error, &command, &args))?;
            let (exit, exited) = watch::channel(None);
            let (release, released) = oneshot::channel();
            let handle = NodeChildProcessHandle {
                pid: child.id(),
                command: Arc::from(command),
                args: Arc::from(args),
                stdin: Arc::new(tokio::sync::Mutex::new(child.stdin.take())),
                stdout: Mutex::new(child.stdout.take()),
                stderr: Mutex::new(child.stderr.take()),
                exited,
                _release: release,
            };
            tokio::spawn(supervise(
                child,
                exit,
                released,
                Duration::from_millis(force_kill_after_ms),
            ));
            Ok(Arc::new(handle) as Arc<dyn ChildProcessHandle>)
        })
    }
}

/// The exit code, or how the process ended without one.
type Exit = Result<i32, String>;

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
pub fn signal_name(signal: i32) -> String {
    let name = match signal {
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
    };
    name.to_owned()
}

/// Owns the child until it has exited and its handle is gone.
async fn supervise(
    mut child: Child,
    exit: watch::Sender<Option<Exit>>,
    mut released: oneshot::Receiver<()>,
    force_kill_after: Duration,
) {
    let pid = child.id();
    let status = tokio::select! {
        status = child.wait() => Some(status),
        _ = &mut released => None,
    };
    let Some(status) = status else {
        terminate(&mut child, pid, force_kill_after).await;
        exit.send_replace(Some(exit_of(child.wait().await)));
        return;
    };
    let status = exit_of(status);
    let failed = matches!(status, Ok(code) if code != 0);
    exit.send_replace(Some(status));
    if failed {
        signal_group(pid, Signal::Term).await;
    }
    let _ = released.await;
    end_left_behind(pid, force_kill_after).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Term,
    Kill,
}

/// `terminateProcessGroup` for a child that still runs.
async fn terminate(child: &mut Child, pid: Option<u32>, force_kill_after: Duration) {
    if cfg!(windows) {
        if !taskkill(pid).await {
            let _ = child.start_kill();
        }
        return;
    }
    if !signal_group(pid, Signal::Term).await {
        let _ = child.start_kill();
    }
    let leader_and_group = async {
        let _ = child.wait().await;
        await_group_exit(pid).await;
    };
    if tokio::time::timeout(force_kill_after, leader_and_group)
        .await
        .is_err()
    {
        signal_group(pid, Signal::Kill).await;
        let _ = child.start_kill();
    }
}

/// `terminateProcessGroup` for the processes an exited child left in its group. Windows has no
/// group to find them through.
pub async fn end_left_behind(pid: Option<u32>, force_kill_after: Duration) {
    if cfg!(windows) || !signal_group(pid, Signal::Term).await {
        return;
    }
    if tokio::time::timeout(force_kill_after, await_group_exit(pid))
        .await
        .is_err()
    {
        signal_group(pid, Signal::Kill).await;
        let _ = tokio::time::timeout(PROCESS_GROUP_GRACE, await_group_exit(pid)).await;
    }
}

pub async fn await_group_exit(pid: Option<u32>) {
    while group_is_alive(pid).await {
        tokio::time::sleep(PROCESS_GROUP_POLL_INTERVAL).await;
    }
}

/// `taskkill /pid <pid> /T /F`.
async fn taskkill(pid: Option<u32>) -> bool {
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
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.status().await.is_ok_and(|status| status.success())
}

/// `process.kill(-pid, signal)`; whether the group took it. Refuses the pids that would name this
/// process's own group or every process of the user.
#[cfg(target_os = "linux")]
pub async fn signal_group(pid: Option<u32>, signal: Signal) -> bool {
    let signal = match signal {
        Signal::Term => rustix::process::Signal::TERM,
        Signal::Kill => rustix::process::Signal::KILL,
    };
    group_pid(pid).is_some_and(|pid| rustix::process::kill_process_group(pid, signal).is_ok())
}

#[cfg(target_os = "linux")]
async fn group_is_alive(pid: Option<u32>) -> bool {
    group_pid(pid).is_some_and(|pid| rustix::process::test_kill_process_group(pid).is_ok())
}

#[cfg(target_os = "linux")]
fn group_pid(pid: Option<u32>) -> Option<rustix::process::Pid> {
    let pid = i32::try_from(pid?).ok().filter(|pid| *pid > 1)?;
    rustix::process::Pid::from_raw(pid)
}

#[cfg(not(target_os = "linux"))]
pub async fn signal_group(pid: Option<u32>, signal: Signal) -> bool {
    let signal = match signal {
        Signal::Term => "TERM",
        Signal::Kill => "KILL",
    };
    kill_group(pid, signal).await
}

#[cfg(not(target_os = "linux"))]
async fn group_is_alive(pid: Option<u32>) -> bool {
    kill_group(pid, "0").await
}

/// Safe Rust has no kill(2) outside Linux's `rustix` dependency.
#[cfg(not(target_os = "linux"))]
async fn kill_group(pid: Option<u32>, signal: &str) -> bool {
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

struct NodeChildProcessHandle {
    pid: Option<u32>,
    command: Arc<str>,
    args: Arc<[String]>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    stdout: Mutex<Option<ChildStdout>>,
    stderr: Mutex<Option<ChildStderr>>,
    exited: watch::Receiver<Option<Exit>>,
    /// Dropped with the handle, which wakes `supervise`.
    _release: oneshot::Sender<()>,
}

impl NodeChildProcessHandle {
    fn read<R: AsyncRead + Unpin + Send + 'static>(
        &self,
        source: &Mutex<Option<R>>,
        method: &'static str,
    ) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        let reader = source.lock().unwrap_or_else(PoisonError::into_inner).take();
        let (command, args) = (Arc::clone(&self.command), Arc::clone(&self.args));
        stream::unfold(reader, move |reader| {
            let (command, args) = (Arc::clone(&command), Arc::clone(&args));
            async move {
                let mut reader = reader?;
                let mut chunk = vec![0; 64 * 1024];
                match reader.read(&mut chunk).await {
                    Ok(0) => None,
                    Ok(length) => {
                        chunk.truncate(length);
                        Some((Ok(chunk), Some(reader)))
                    }
                    Err(error) => {
                        let error = to_platform_error(method, &error, &command, &args);
                        Some((Err(error), None))
                    }
                }
            }
        })
        .boxed()
    }
}

impl ChildProcessHandle for NodeChildProcessHandle {
    fn stdout(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        self.read(&self.stdout, "fromReadable(stdout)")
    }

    fn stderr(&self) -> BoxStream<'static, Result<Vec<u8>, Value>> {
        self.read(&self.stderr, "fromReadable(stderr)")
    }

    /// Writes `input` and ends stdin.
    fn write_stdin(&self, input: Vec<u8>) -> BoxFuture<'static, Result<(), Value>> {
        let stdin = Arc::clone(&self.stdin);
        let (command, args) = (Arc::clone(&self.command), Arc::clone(&self.args));
        Box::pin(async move {
            let Some(mut stdin) = stdin.lock().await.take() else {
                return Ok(());
            };
            let written = async {
                stdin.write_all(&input).await?;
                stdin.shutdown().await
            };
            written
                .await
                .map_err(|error| to_platform_error("fromWritable(stdin)", &error, &command, &args))
        })
    }

    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn is_running(&self) -> bool {
        self.exited.borrow().is_none()
    }

    fn exit_code(&self) -> BoxFuture<'static, Result<i32, Value>> {
        let mut exited = self.exited.clone();
        let (command, args) = (Arc::clone(&self.command), Arc::clone(&self.args));
        Box::pin(async move {
            let exit = match exited.wait_for(Option::is_some).await {
                Ok(exit) => exit.clone(),
                Err(_) => None,
            };
            exit.unwrap_or_else(|| Err("The process supervisor stopped".to_owned()))
                .map_err(|reason| {
                    to_platform_error("exitCode", &io::Error::other(reason), &command, &args)
                })
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    async fn spawn(command: &str, args: &[&str], shell: bool) -> Arc<dyn ChildProcessHandle> {
        NodeChildProcessSpawner::default()
            .spawn(
                command.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
                None,
                Some(HashMap::from([(
                    "ORTRES_SPAWN".to_owned(),
                    "from env".to_owned(),
                )])),
                true,
                shell,
                1_000,
            )
            .await
            .unwrap()
    }

    async fn text(stream: BoxStream<'static, Result<Vec<u8>, Value>>) -> String {
        let chunks: Vec<_> = stream.collect().await;
        let bytes: Vec<u8> = chunks.into_iter().flat_map(Result::unwrap).collect();
        String::from_utf8(bytes).unwrap().trim().to_owned()
    }

    #[tokio::test]
    async fn runs_a_shell_line_and_reports_both_streams_and_the_exit_code() {
        let line = if cfg!(windows) {
            "echo %ORTRES_SPAWN%& echo oops 1>&2& exit 3"
        } else {
            "echo $ORTRES_SPAWN; echo oops >&2; exit 3"
        };
        let child = spawn(line, &[], true).await;
        let (stdout, stderr, code) = tokio::join!(
            text(child.stdout()),
            text(child.stderr()),
            child.exit_code()
        );
        assert_eq!(
            (stdout.as_str(), stderr.as_str(), code),
            ("from env", "oops", Ok(3))
        );
    }

    #[tokio::test]
    async fn ends_stdin_after_writing_it() {
        let child = if cfg!(windows) {
            spawn("findstr", &["x"], false).await
        } else {
            spawn("cat", &[], false).await
        };
        child.write_stdin(b"xyz\n".to_vec()).await.unwrap();
        assert_eq!(text(child.stdout()).await, "xyz");
        assert_eq!(child.exit_code().await, Ok(0));
    }

    #[tokio::test]
    async fn reports_a_missing_command_as_not_found() {
        let spawned = NodeChildProcessSpawner::default().spawn(
            "ortres-no-such-command".to_owned(),
            Vec::new(),
            None,
            None,
            false,
            false,
            1_000,
        );
        let error = spawned.await.err().unwrap();
        assert_eq!(error["reason"]["_tag"], "NotFound");
        assert_eq!(error["reason"]["method"], "spawn");
    }

    async fn refused_in(cwd: &std::path::Path) -> Value {
        // The program is missing too, so the error tells which of the two was looked at first.
        let spawned = NodeChildProcessSpawner::default().spawn(
            "ortres-no-such-command".to_owned(),
            Vec::new(),
            Some(cwd.to_str().unwrap().to_owned()),
            None,
            false,
            false,
            1_000,
        );
        spawned.await.err().unwrap()
    }

    #[tokio::test]
    async fn names_a_deleted_folder_before_it_looks_for_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let there = refused_in(dir.path()).await;
        assert_eq!(there["reason"]["module"], "ChildProcess");

        let gone = dir.path().to_owned();
        dir.close().unwrap();
        let error = refused_in(&gone).await;
        let gone = gone.to_str().unwrap();
        let reason = &error["reason"];
        assert_eq!(error["_tag"], "PlatformError");
        assert_eq!(reason["_tag"], "NotFound");
        assert_eq!(reason["module"], "FileSystem");
        assert_eq!(reason["method"], "access");
        assert_eq!(reason["pathOrDescriptor"], gone);
        assert_eq!(reason["syscall"], "access");
        assert_eq!(
            error["message"],
            format!("NotFound: FileSystem.access ({gone})")
        );
    }

    /// `access` asks only whether something is there, as in Node.
    #[tokio::test]
    async fn leaves_a_file_as_the_folder_to_the_start_itself() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let error = refused_in(file.path()).await;
        assert_eq!(error["reason"]["module"], "ChildProcess");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn names_a_folder_that_cannot_be_resolved_a_bad_resource() {
        let dir = tempfile::tempdir().unwrap();
        let (file, itself) = (dir.path().join("file"), dir.path().join("loop"));
        std::fs::write(&file, "").unwrap();
        std::os::unix::fs::symlink(&itself, &itself).unwrap();
        for cwd in [file.join("below"), itself] {
            let error = refused_in(&cwd).await;
            assert_eq!(error["reason"]["_tag"], "BadResource");
            assert_eq!(error["reason"]["module"], "FileSystem");
        }
    }

    #[tokio::test]
    async fn ends_a_running_child_when_its_handle_is_dropped() {
        // Neither command ends by itself while the test runs.
        let child = if cfg!(windows) {
            spawn("ping", &["-n", "600", "127.0.0.1"], false).await
        } else {
            spawn("sleep", &["600"], false).await
        };
        let exit_code = child.exit_code();
        drop(child);
        assert_ne!(exit_code.await, Ok(0));
    }
}
