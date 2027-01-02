//! Runs git the way `VcsProcess` in apps/server/src/vcs/VcsProcess.ts does, so its
//! output matches Node's: the same executable (Node resolves it, see sidecar.ts),
//! inherited repository selectors removed, `LANGUAGE=C`, and the server's git config.

use std::io;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

use crate::vcs_process::{REPOSITORY_SELECTORS, SERVER_GIT_CONFIG};

/// How long a run that is stopped has to end by itself. On SIGTERM git deletes the worktree it was
/// making and gives its registration and locks up; killed before that, the registration stays
/// locked, and the worktree cannot be made again.
const END_GRACE: Duration = Duration::from_secs(10);
/// How long a drop waits for a killed run to be gone.
const KILL_GRACE: Duration = Duration::from_secs(5);
const END_POLL_INTERVAL: Duration = Duration::from_millis(5);

tokio::task_local! {
    static ENDED_ON_DROP: ();
}

/// Runs `work` so that no [`collect`] in it leaves a process behind: a run that is over ends with
/// every process it started, and dropping `work` ends the run it is in before the drop returns.
/// Nothing writes to the folder after that. A run that `work` starts in a task of its own is left
/// alone.
///
/// The drop blocks its thread for up to 15 seconds. ortresd's runtime has one thread, so a future
/// that uses this has to be dropped inside `spawn_blocking` there.
///
/// Without it a dropped run is killed and not waited for, and what a run started goes on.
pub async fn ended_on_drop<T>(work: impl Future<Output = T>) -> T {
    ENDED_ON_DROP.scope((), work).await
}

/// A started run. `leader` is set while the run, or something it started, may have to be ended.
pub struct Running {
    child: Child,
    leader: Option<u32>,
}

impl Running {
    /// A `child` that leads a process group of its own on Unix. On Windows it can be ended only
    /// while it runs, by dropping this, which blocks.
    pub fn leading(child: Child) -> Self {
        let leader = child.id();
        Self { child, leader }
    }

    pub async fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    /// Lets a run that is cut off end by itself: on SIGPIPE git gives its locks up, and killed it
    /// leaves `index.lock`, which stops every later checkout. One that writes nothing more sees no
    /// closed stream, so it is told. The drop kills one that goes on.
    async fn close_streams(&mut self) {
        drop(self.child.stdout.take());
        drop(self.child.stderr.take());
        #[cfg(unix)]
        if let Some(Group(run)) = self.child.id().and_then(Group::led_by) {
            let _ = rustix::process::kill_process(run, rustix::process::Signal::TERM);
        }
        let _ = tokio::time::timeout(END_GRACE, self.child.wait()).await;
    }

    /// Ends the run and what it started, also what a finished run left, as Node does when its
    /// scope closes. The thread is free meanwhile; a drop takes over.
    #[cfg(unix)]
    pub async fn end(&mut self) {
        use rustix::process::Signal;

        if let Some(group) = self.leader.and_then(Group::led_by) {
            for (signal, limit) in [(Signal::TERM, END_GRACE), (Signal::KILL, KILL_GRACE)] {
                group.signal(signal);
                let ended = async {
                    while !group.is_gone(&mut self.child) {
                        tokio::time::sleep(END_POLL_INTERVAL).await;
                    }
                };
                if tokio::time::timeout(limit, ended).await.is_ok() {
                    break;
                }
            }
        }
        self.leader = None;
    }

    /// Windows cannot find what a finished run left, and Node leaves it there too. A run that is
    /// not finished is for the drop, which blocks.
    #[cfg(not(unix))]
    pub async fn end(&mut self) {
        if !matches!(self.child.try_wait(), Ok(None)) {
            self.leader = None;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(leader) = self.leader.take() else {
            return;
        };
        if !end(&mut self.child, leader, END_GRACE) {
            tracing::warn!(pid = leader, "A stopped Git process is still running");
        }
    }
}

/// The process a run started, whichever library started it.
trait Leader {
    /// Also reaps one that has ended.
    fn is_running(&mut self) -> bool;
    #[cfg(not(unix))]
    fn kill(&mut self);
}

impl Leader for Child {
    fn is_running(&mut self) -> bool {
        matches!(self.try_wait(), Ok(None))
    }

    #[cfg(not(unix))]
    fn kill(&mut self) {
        let _ = self.start_kill();
    }
}

impl Leader for std::process::Child {
    fn is_running(&mut self) -> bool {
        matches!(self.try_wait(), Ok(None))
    }

    #[cfg(not(unix))]
    fn kill(&mut self) {
        let _ = std::process::Child::kill(self);
    }
}

/// Polls `ended` for at most `limit`, and answers whether it came true.
fn ends_within(limit: Duration, mut ended: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    loop {
        if ended() {
            return true;
        }
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(END_POLL_INTERVAL);
    }
}

/// The process group of a run. Its id names no other group while a member is left, and the first
/// signal follows the run's end at once.
#[cfg(unix)]
struct Group(rustix::process::Pid);

#[cfg(unix)]
impl Group {
    fn led_by(leader: u32) -> Option<Self> {
        let leader = i32::try_from(leader).ok().filter(|pid| *pid > 1)?;
        rustix::process::Pid::from_raw(leader).map(Self)
    }

    fn signal(&self, signal: rustix::process::Signal) {
        let _ = rustix::process::kill_process_group(self.0, signal);
    }

    /// macOS answers EPERM for a group of which only zombies are left.
    fn is_gone(&self, leader: &mut impl Leader) -> bool {
        !leader.is_running() && rustix::process::test_kill_process_group(self.0).is_err()
    }
}

/// Ends the process group that `leader` leads, and waits until it is gone. It has `grace` to end by
/// itself.
#[cfg(unix)]
fn end(child: &mut impl Leader, leader: u32, grace: Duration) -> bool {
    use rustix::process::Signal;

    let Some(group) = Group::led_by(leader) else {
        return false;
    };
    group.signal(Signal::TERM);
    if ends_within(grace, || group.is_gone(child)) {
        return true;
    }
    group.signal(Signal::KILL);
    ends_within(KILL_GRACE, || group.is_gone(child))
}

/// Ends the process tree of `leader`, and waits until the leader is gone.
#[cfg(not(unix))]
fn end(child: &mut impl Leader, leader: u32, grace: Duration) -> bool {
    let taskkill = ortres_shared::windows_system::windows_system32_path(
        &|name| std::env::var(name).ok(),
        "taskkill.exe",
    );
    let mut command = std::process::Command::new(taskkill);
    command.args(["/pid", &leader.to_string(), "/T", "/F"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let is_told = finishes_within(command, KILL_GRACE).unwrap_or_else(|mut taskkill| {
        let _ = taskkill.kill();
        false
    });
    if !is_told {
        child.kill();
    }
    ends_within(grace, || !child.is_running())
}

/// Runs `command` for at most `limit`, and answers whether it succeeded. One that takes longer is
/// told to end, so that Git gives its locks up, and is gone with every process it started when this
/// returns. That takes up to 15 seconds more.
pub(crate) fn succeeds_within(command: std::process::Command, limit: Duration) -> bool {
    finishes_within(command, limit).unwrap_or_else(|mut child| {
        let leader = child.id();
        if !end(&mut child, leader, END_GRACE) {
            tracing::warn!(pid = leader, "A stopped Git process is still running");
        }
        false
    })
}

/// Whether `command` succeeded. The error is the process that goes on after `limit`.
fn finishes_within(
    mut command: std::process::Command,
    limit: Duration,
) -> Result<bool, std::process::Child> {
    let command = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    let Ok(mut child) = command.spawn() else {
        return Ok(false);
    };
    let mut succeeded = false;
    let ended = ends_within(limit, || match child.try_wait() {
        Ok(None) => false,
        ended => {
            succeeded = matches!(ended, Ok(Some(status)) if status.success());
            true
        }
    });
    if ended { Ok(succeeded) } else { Err(child) }
}

pub enum GitRun {
    Output(String),
    /// Node answers its empty result: git failed, timed out or was killed.
    Failed,
    /// Node answers: git could not start, or its output is not text Rust can match.
    Defer,
}

/// Runs `git <args>` in `cwd`, stopping it after `timeout` or `max_output` bytes.
pub async fn run(
    git: &str,
    args: &[&str],
    cwd: &str,
    timeout: Duration,
    max_output: usize,
) -> GitRun {
    // Node appends to an inherited GIT_CONFIG_COUNT, or adds nothing when it is invalid.
    if std::env::vars_os().any(|(key, _)| {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    }) {
        return GitRun::Defer;
    }
    let mut command = Command::new(git);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .env("LANGUAGE", "C")
        .env("GIT_CONFIG_COUNT", SERVER_GIT_CONFIG.len().to_string());
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    for (index, (key, value)) in SERVER_GIT_CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else {
        return GitRun::Defer;
    };
    let Some(stdout) = child.stdout.take() else {
        return GitRun::Defer;
    };
    let finished = tokio::time::timeout(timeout, async move {
        let mut output = Vec::new();
        let limit = u64::try_from(max_output)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if stdout.take(limit).read_to_end(&mut output).await.is_err() {
            return GitRun::Defer;
        }
        // Node keeps the first bytes of a longer output, cut mid-entry.
        if output.len() > max_output {
            return GitRun::Defer;
        }
        match child.wait().await {
            Ok(status) if status.success() => match String::from_utf8(output) {
                Ok(text) => GitRun::Output(text),
                Err(_) => GitRun::Defer,
            },
            Ok(_) => GitRun::Failed,
            Err(_) => GitRun::Defer,
        }
    })
    .await;
    finished.unwrap_or(GitRun::Failed)
}

/// What a finished git run printed, for callers that read failures too.
pub struct GitOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Like `run`, but keeps the exit status and stderr. `None` means Node answers:
/// git could not start, timed out or printed too much. Output is decoded like
/// Node does, with replacement characters for bytes that are not UTF-8.
pub async fn capture(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    timeout: Duration,
    max_output: usize,
) -> Option<GitOutput> {
    capture_input(git, args, cwd, env, None, timeout, max_output).await
}

/// `capture` with `stdin` written to git first.
pub async fn capture_input(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_output: usize,
) -> Option<GitOutput> {
    let mut child = spawn(git, args, cwd, env, stdin.is_some())?;
    let input = child.stdin.take();
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let limit = u64::try_from(max_output)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let finished = tokio::time::timeout(timeout, async move {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdout = stdout.take(limit);
        let mut stderr = stderr.take(limit);
        let write = async {
            if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
                use tokio::io::AsyncWriteExt;
                // git may exit before reading its input; Node ignores that too.
                let _ = pipe.write_all(&bytes).await;
            }
        };
        let (_, read_out, read_err) = tokio::join!(
            write,
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
        );
        if read_out.is_err()
            || read_err.is_err()
            || out.len() > max_output
            || err.len() > max_output
        {
            return None;
        }
        let status = child.wait().await.ok()?;
        Some(GitOutput {
            success: status.success(),
            code: status.code(),
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        })
    })
    .await;
    finished.ok().flatten()
}

/// What a run with `appendTruncationMarker` kept: the first `max_output` bytes of stdout.
pub struct TruncatedOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub truncated: bool,
}

/// Like `capture`, but as Node's `appendTruncationMarker` reads: it keeps the
/// first `max_output` bytes of stdout and drains the rest, so git still exits
/// normally. Stdout is raw bytes for the caller to decode.
pub async fn capture_truncating(
    git: &str,
    args: &[&str],
    cwd: &str,
    timeout: Duration,
    max_output: usize,
) -> Option<TruncatedOutput> {
    let mut child = spawn(git, args, cwd, &[], false)?;
    let mut stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let finished = tokio::time::timeout(timeout, async move {
        let mut kept = Vec::new();
        let mut truncated = false;
        let mut buffer = vec![0u8; 64 * 1024];
        let read_out = async {
            loop {
                let read = stdout.read(&mut buffer).await?;
                if read == 0 {
                    return Ok::<(), std::io::Error>(());
                }
                let room = max_output.saturating_sub(kept.len());
                let chunk = buffer.get(..read).unwrap_or_default();
                if chunk.len() > room {
                    truncated = true;
                }
                kept.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
            }
        };
        let mut sink = tokio::io::sink();
        let mut stderr = stderr;
        let (read_out, read_err) = tokio::join!(read_out, tokio::io::copy(&mut stderr, &mut sink));
        if read_out.is_err() || read_err.is_err() {
            return None;
        }
        let status = child.wait().await.ok()?;
        Some(TruncatedOutput {
            success: status.success(),
            stdout: kept,
            truncated,
        })
    })
    .await;
    finished.ok().flatten()
}

/// A run as `VcsProcess.run` reports it with `allowNonZeroExit` and the default
/// `truncate` output mode: the exit code and the first `max_output` bytes of stdout.
pub struct Exited {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
}

/// Runs git with `stdin` written to it. `None` is the run Node reports as an error:
/// git could not start or outlived `timeout`.
pub async fn exited(
    git: &str,
    args: &[&str],
    cwd: &str,
    stdin: Option<Vec<u8>>,
    timeout: Duration,
    max_output: usize,
) -> Option<Exited> {
    let mut child = spawn(git, args, cwd, &[], stdin.is_some())?;
    let input = child.stdin.take();
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let finished = tokio::time::timeout(timeout, async move {
        let write = async {
            if let (Some(mut pipe), Some(bytes)) = (input, stdin) {
                use tokio::io::AsyncWriteExt;
                // git may exit before reading its input; Node ignores that too.
                let _ = pipe.write_all(&bytes).await;
            }
        };
        let mut kept = Vec::new();
        let mut truncated = false;
        let read_out = async {
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = stdout.read(&mut buffer).await?;
                if read == 0 {
                    return Ok::<(), std::io::Error>(());
                }
                let room = max_output.saturating_sub(kept.len());
                let chunk = buffer.get(..read).unwrap_or_default();
                if chunk.len() > room {
                    truncated = true;
                }
                kept.extend_from_slice(chunk.get(..room.min(chunk.len())).unwrap_or_default());
            }
        };
        let mut sink = tokio::io::sink();
        let (_, read_out, read_err) =
            tokio::join!(write, read_out, tokio::io::copy(&mut stderr, &mut sink));
        if read_out.is_err() || read_err.is_err() {
            return None;
        }
        let status = child.wait().await.ok()?;
        Some(Exited {
            code: status.code(),
            stdout: kept,
            stdout_truncated: truncated,
        })
    })
    .await;
    finished.ok().flatten()
}

/// `git <args>` with its output piped, in English and without the inherited repository selectors.
/// The folder and the rest of the environment are for the caller to set.
pub(crate) fn command(git: &str, args: &[&str], piped_stdin: bool) -> Command {
    let mut command = Command::new(git);
    command
        .args(args)
        .stdin(if piped_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("LANGUAGE", "C");
    for name in REPOSITORY_SELECTORS {
        command.env_remove(name);
    }
    // A group of its own makes what git started reachable: hooks, filters, other gits.
    #[cfg(unix)]
    if is_ended_on_drop() {
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// `None`: Node has to run this one, which reads an inherited `GIT_CONFIG_COUNT`.
fn configured(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    piped_stdin: bool,
) -> Option<Command> {
    if std::env::vars_os().any(|(key, _)| {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("GIT_CONFIG_COUNT"))
    }) {
        return None;
    }
    let mut command = command(git, args, piped_stdin);
    command
        .current_dir(cwd)
        .env("GIT_CONFIG_COUNT", SERVER_GIT_CONFIG.len().to_string());
    // The selectors are removed before the command's own env, which may set them, as Node spreads
    // it.
    for (key, value) in env {
        command.env(key, value);
    }
    for (index, (key, value)) in SERVER_GIT_CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    Some(command)
}

fn spawn(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    piped_stdin: bool,
) -> Option<Child> {
    configured(git, args, cwd, env, piped_stdin)?.spawn().ok()
}

fn is_ended_on_drop() -> bool {
    ENDED_ON_DROP.try_with(|()| ()).is_ok()
}

/// A finished run, as `collectOutput` keeps it: at most `max_output` bytes of each stream.
pub struct Collected {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    /// Git closed its stdin before it had all of it.
    pub(crate) stdin_error: Option<io::Error>,
}

pub enum Collect {
    Done(Collected),
    /// git could not start.
    SpawnFailed,
    /// The deadline passed; the child was killed.
    TimedOut,
    /// `keep_first` was false and one stream went over `max_output`; the child was killed.
    /// `observed` = bytes read from that stream so far.
    OutputExceeded {
        observed: usize,
    },
    /// Reading a pipe failed.
    ReadFailed,
}

/// Why a run has no output, with what a `VcsError` says about it.
pub(crate) enum RunFailure {
    Spawn(io::Error),
    TimedOut,
    OutputLimit {
        stream: &'static str,
        observed: usize,
    },
    Read {
        stream: &'static str,
        error: io::Error,
    },
}

pub(crate) type OnChunk<'a> = &'a mut (dyn FnMut(&[u8]) + Send);

/// What the caller of a run is told while it goes on.
#[derive(Default)]
pub(crate) struct Watch<'a> {
    /// Git has started, and from here on it may have changed something.
    pub on_spawn: Option<&'a (dyn Fn() + Send + Sync)>,
    /// Every chunk of stdout, also what is over `max_output` when the first bytes are kept.
    pub on_stdout_chunk: Option<OnChunk<'a>>,
    /// As [`Self::on_stdout_chunk`].
    pub on_stderr_chunk: Option<OnChunk<'a>>,
}

/// What a stream held, and whether it was cut.
type Kept = (Vec<u8>, bool);

/// An error is the answer of the whole run, which is then of no more use.
async fn read_stream<R: tokio::io::AsyncRead + Unpin>(
    stream: &'static str,
    mut pipe: R,
    max_output: usize,
    keep_first: bool,
    mut on_chunk: Option<OnChunk<'_>>,
) -> Result<Kept, RunFailure> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let read = match pipe.read(&mut buffer).await {
            Ok(0) => return Ok((kept, truncated)),
            Ok(read) => read,
            Err(error) => return Err(RunFailure::Read { stream, error }),
        };
        let chunk = buffer.get(..read).unwrap_or(&[]);
        if let Some(on_chunk) = &mut on_chunk {
            on_chunk(chunk);
        }
        let next = kept.len().saturating_add(chunk.len());
        if next > max_output {
            if !keep_first {
                return Err(RunFailure::OutputLimit {
                    stream,
                    observed: next,
                });
            }
            truncated = true;
        }
        let room = max_output.saturating_sub(kept.len()).min(chunk.len());
        kept.extend_from_slice(chunk.get(..room).unwrap_or(&[]));
    }
}

/// Runs `git <args>` in `cwd` with `env` (see `configured`), writing `stdin` first when given.
/// `timeout` `None` = no deadline. `keep_first` = Node's `appendTruncationMarker`.
#[allow(clippy::too_many_arguments)]
pub async fn collect(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    stdin: Option<Vec<u8>>,
    timeout: Option<Duration>,
    max_output: usize,
    keep_first: bool,
) -> Collect {
    let watch = Watch::default();
    collect_watched(
        git, args, cwd, env, stdin, timeout, max_output, keep_first, watch,
    )
    .await
}

/// [`collect`] with `watch`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn collect_watched(
    git: &str,
    args: &[&str],
    cwd: &str,
    env: &[(&str, &str)],
    stdin: Option<Vec<u8>>,
    timeout: Option<Duration>,
    max_output: usize,
    keep_first: bool,
    watch: Watch<'_>,
) -> Collect {
    let Some(command) = configured(git, args, cwd, env, stdin.is_some()) else {
        return Collect::SpawnFailed;
    };
    let stdin = stdin.as_deref();
    match collect_command(command, stdin, timeout, max_output, keep_first, watch).await {
        Ok(collected) => Collect::Done(collected),
        Err(RunFailure::Spawn(_)) => Collect::SpawnFailed,
        Err(RunFailure::TimedOut) => Collect::TimedOut,
        Err(RunFailure::OutputLimit { observed, .. }) => Collect::OutputExceeded { observed },
        Err(RunFailure::Read { .. }) => Collect::ReadFailed,
    }
}

/// [`collect`] for a [`command`] that the caller made, and with `watch`. `stdin` needs a command
/// with a piped one.
pub(crate) async fn collect_command(
    mut command: Command,
    stdin: Option<&[u8]>,
    timeout: Option<Duration>,
    max_output: usize,
    keep_first: bool,
    watch: Watch<'_>,
) -> Result<Collected, RunFailure> {
    let child = command.spawn().map_err(RunFailure::Spawn)?;
    if let Some(on_spawn) = watch.on_spawn {
        on_spawn();
    }
    let leader = child.id().filter(|_| is_ended_on_drop());
    let mut running = Running { child, leader };
    let collected = {
        let on_chunks = (watch.on_stdout_chunk, watch.on_stderr_chunk);
        let work = collect_output(&mut running.child, stdin, max_output, keep_first, on_chunks);
        match timeout {
            // A zero deadline expires before the work is polled (Node kills on
            // timeoutMs: 0 immediately); racing it lets fast commands win.
            Some(duration) if duration.is_zero() => Err(RunFailure::TimedOut),
            Some(duration) => {
                (tokio::time::timeout(duration, work).await).unwrap_or(Err(RunFailure::TimedOut))
            }
            None => work.await,
        }
    };
    let cut_off = matches!(
        collected,
        Err(RunFailure::TimedOut | RunFailure::OutputLimit { .. } | RunFailure::Read { .. })
    );
    if cut_off && running.leader.is_none() {
        running.close_streams().await;
    }
    running.end().await;
    collected
}

/// The streams stay open for the caller, which asks a run in the scope to end first: SIGPIPE would
/// kill one that still has something to say before it cleaned up. So the first stream that fails is
/// the answer: waiting for the other could take for ever, as the run waits for someone to read the
/// full one.
async fn collect_output(
    child: &mut Child,
    stdin: Option<&[u8]>,
    max_output: usize,
    keep_first: bool,
    (on_stdout_chunk, on_stderr_chunk): (Option<OnChunk<'_>>, Option<OnChunk<'_>>),
) -> Result<Collected, RunFailure> {
    let input = child.stdin.take();
    let (Some(stdout), Some(stderr)) = (child.stdout.as_mut(), child.stderr.as_mut()) else {
        return Err(RunFailure::Spawn(io::Error::other(
            "the output is not piped",
        )));
    };
    let write = async {
        let (Some(mut pipe), Some(bytes)) = (input, stdin) else {
            return Ok(None);
        };
        use tokio::io::AsyncWriteExt;
        // git may exit before reading its input, and what it says about that is the better answer.
        Ok(pipe.write_all(bytes).await.err())
    };
    let (stdin_error, (stdout, stdout_truncated), (stderr, stderr_truncated)) = tokio::try_join!(
        write,
        read_stream("stdout", stdout, max_output, keep_first, on_stdout_chunk),
        read_stream("stderr", stderr, max_output, keep_first, on_stderr_chunk),
    )?;
    let status = child.wait().await.map_err(|error| RunFailure::Read {
        stream: "exitCode",
        error,
    })?;
    Ok(Collected {
        code: status.code(),
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        stdin_error,
    })
}

#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod capture_tests {
    use super::capture_input;
    use std::time::Duration;

    #[tokio::test]
    async fn captures_non_utf8_output_with_replacement_characters() {
        let output = capture_input(
            "/bin/sh",
            &["-c", r"printf 'ok\377end'"],
            "/",
            &[("LC_ALL", "C")],
            None,
            Duration::from_secs(5),
            1024,
        )
        .await
        .expect("git printed");
        assert!(output.success);
        assert_eq!(output.stdout, "ok\u{FFFD}end");
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "git_ended_on_drop_tests.rs"]
mod ended_on_drop_tests;
