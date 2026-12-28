//! The process side of the Claude adapter: one async supervisor for a Claude Code CLI.
//!
//! Port of `spawnClaudeProcessGroup`, `makeClaudeDescendantPoll`, `killClaudeDescendant` and the
//! query runner's spawn path in `apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts`,
//! plus `signalProcessGroup` from `packages/provider-core/src/server/processGroup.ts`.
//!
//! On Unix the CLI runs in its own process group behind [`CLAUDE_GROUP_WATCH_SCRIPT`]. Node hands
//! the script its fd 3 (the watch pipe) and fd 4 (the ready gate) as extra stdio pipes. Rust's
//! standard library cannot map extra fds into a child without `pre_exec` (`unsafe`, forbidden in
//! this workspace), so the server makes two FIFOs in a private temporary directory and a short
//! preamble opens them as fds 3 and 4 before it `exec`s the unchanged watch script. The FIFO paths
//! are unlinked as soon as the child holds both, so only the server and the child ever have them.
//!
//! Signals go through the `/bin/sh` `kill` builtin (no `libc`): every target is the CLI's own
//! group (captured at spawn) or a descendant whose pid and start time were recorded while the CLI
//! ran, and pids `<= 1` are refused before anything runs.

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};

use crate::claude_descendants::{
    ClaudeDescendantTracker, ClaudeProcessRow, KillTarget, claude_descendant_kill_target,
    parse_claude_process_table, process_identity,
};

/// Matches the stderr tail the SDK keeps for a CLI it spawns itself (UTF-16 code units).
pub const CLAUDE_STDERR_TAIL_LENGTH: usize = 2_048;
/// The process group is killed on exit, so its stderr closes promptly.
pub const CLAUDE_STDERR_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
/// How often a working CLI's process tree is recorded when no agent scope will stop what it leaves.
pub const CLAUDE_DESCENDANT_POLL: Duration = Duration::from_secs(1);
/// `ps` gets this long before its read counts as failed (no rows).
pub const CLAUDE_PROCESS_TABLE_TIMEOUT: Duration = Duration::from_secs(5);

/// fd 4 gates the launch until the server has recorded the process it is about to become.
/// The shell enters the cwd itself: as a native cwd, a mount that hangs chdir freezes the server.
/// Byte for byte the TS `CLAUDE_GROUP_WATCH_SCRIPT` (its lines joined with `\n`).
pub const CLAUDE_GROUP_WATCH_SCRIPT: &str = concat!(
    "read -r _ <&4 || exit 1\n",
    "exec 4<&-\n",
    "{ trap '' TERM; read -r _ <&3; kill -TERM 0; sleep 5; kill -KILL 0; } </dev/null >/dev/null 2>&1 &\n",
    "cd -P -- \"$1\" || exit 125\n",
    "shift\n",
    "exec \"$@\" 3<&-",
);

/// Opens the watch FIFO as fd 3 and the gate FIFO as fd 4, then becomes the watch script (same
/// pid, same group). Arguments: `$1` watch FIFO, `$2` gate FIFO, then the watch script's argv.
#[cfg(unix)]
const CLAUDE_FD_PREAMBLE: &str =
    "exec 3<\"$1\" 4<\"$2\" || exit 1\nshift 2\nexec /bin/sh -c \"$@\"";

/// How long the server waits for the child to open the gate FIFO.
#[cfg(unix)]
const CLAUDE_GATE_OPEN_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum ClaudeProcessError {
    #[error("failed to prepare the Claude CLI launch pipes: {0}")]
    Pipes(#[source] io::Error),
    #[error("failed to spawn the Claude CLI: {0}")]
    Spawn(#[source] io::Error),
    #[error("the Claude CLI did not open its launch gate in time")]
    GateTimeout,
    #[error("failed to register the Claude CLI process: {0}")]
    Register(String),
    #[error("kill ESRCH: not a spawned process group ({0})")]
    NotAProcessGroup(i64),
    #[error("kill ESRCH: not a spawned process ({0})")]
    NotAProcess(i64),
    #[error("failed to signal {target}: {reason}")]
    Signal { target: i64, reason: String },
    #[error("process signals are not supported on this platform")]
    SignalsUnsupported,
    #[error("the Claude CLI's stdin is closed")]
    StdinClosed,
    #[error("Claude CLI I/O failed: {0}")]
    Io(#[source] io::Error),
    #[error("failed to wait for the Claude CLI: {0}")]
    Wait(String),
}

/// How to launch the CLI.
#[derive(Debug, Clone, Default)]
pub struct ClaudeSpawnOptions {
    pub command: String,
    pub args: Vec<String>,
    /// Relative paths resolve against the server's cwd, as a native cwd does. Default `.`.
    pub cwd: Option<PathBuf>,
    /// The full environment; nothing is inherited.
    pub env: Vec<(String, String)>,
    /// The CLI runs inside an agent scope that stops what it leaves (TS `unit !== undefined`).
    /// When set, its descendants are not tracked.
    pub agent_scope: bool,
}

/// Records the CLI so a restarted server can reap it if the watcher did not
/// (TS `ProviderProcesses.register`).
pub trait ProcessOwnership: Send + Sync {
    /// Called with the CLI pid before it is released to run; the guard is dropped on exit
    /// (TS `forget`). An error kills the CLI and fails the spawn.
    fn register(&self, pid: u32) -> Result<Box<dyn Send>, String>;
}

/// Signals the supervisor can send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessSignal {
    Kill,
    Term,
}

impl ProcessSignal {
    #[cfg_attr(not(unix), allow(dead_code))]
    fn name(self) -> &'static str {
        match self {
            Self::Kill => "KILL",
            Self::Term => "TERM",
        }
    }
}

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Signals the group led by `pid`. `kill(0)` signals the server's own group and `kill(-1)` every
/// process the user owns, so any pid `<= 1` is refused before anything is sent.
pub async fn signal_process_group(
    pid: i64,
    signal: ProcessSignal,
) -> Result<(), ClaudeProcessError> {
    if pid <= 1 || pid > MAX_SAFE_INTEGER {
        return Err(ClaudeProcessError::NotAProcessGroup(pid));
    }
    send_signal(-pid, signal).await
}

/// Signals the single process `pid`, with the same guard as [`signal_process_group`].
pub async fn signal_process(pid: i64, signal: ProcessSignal) -> Result<(), ClaudeProcessError> {
    if pid <= 1 || pid > MAX_SAFE_INTEGER {
        return Err(ClaudeProcessError::NotAProcess(pid));
    }
    send_signal(pid, signal).await
}

#[cfg(unix)]
async fn send_signal(target: i64, signal: ProcessSignal) -> Result<(), ClaudeProcessError> {
    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg("kill -s \"$1\" -- \"$2\"")
        .arg("t3-kill")
        .arg(signal.name())
        .arg(target.to_string())
        // Callers read "No such process" in the answer; a shell may translate it.
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|error| ClaudeProcessError::Signal {
            target,
            reason: error.to_string(),
        })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(ClaudeProcessError::Signal {
            target,
            reason: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

#[cfg(not(unix))]
async fn send_signal(_target: i64, _signal: ProcessSignal) -> Result<(), ClaudeProcessError> {
    Err(ClaudeProcessError::SignalsUnsupported)
}

/// A job leading its own group takes the processes it started since with it.
#[cfg_attr(not(unix), allow(dead_code))]
async fn kill_claude_descendant(row: &ClaudeProcessRow) {
    let _ = match claude_descendant_kill_target(row) {
        KillTarget::ProcessGroup(pid) => signal_process_group(pid, ProcessSignal::Kill).await,
        KillTarget::Process(pid) => signal_process(pid, ProcessSignal::Kill).await,
    };
}

fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Process table reads
// ---------------------------------------------------------------------------------------------

pub type ProcessTableFuture<'a> = Pin<Box<dyn Future<Output = Vec<ClaudeProcessRow>> + Send + 'a>>;

/// Reads the process table. No rows means the read failed.
pub trait ProcessTableReader: Send + Sync {
    fn read(&self) -> ProcessTableFuture<'_>;
}

/// `ps -A -o pid=,ppid=,pgid=,lstart=` with a 5 s timeout; a non-zero exit or an error is no rows.
#[derive(Debug, Clone, Copy, Default)]
pub struct PsProcessTable;

impl ProcessTableReader for PsProcessTable {
    fn read(&self) -> ProcessTableFuture<'_> {
        Box::pin(async {
            let mut command = Command::new("ps");
            command
                .args(["-A", "-o", "pid=,ppid=,pgid=,lstart="])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            match tokio::time::timeout(CLAUDE_PROCESS_TABLE_TIMEOUT, command.output()).await {
                Ok(Ok(output)) if output.status.success() => {
                    parse_claude_process_table(&String::from_utf8_lossy(&output.stdout))
                }
                _ => Vec::new(),
            }
        })
    }
}

struct TrackedCli {
    tracker: StdMutex<ClaudeDescendantTracker>,
    exited: AtomicBool,
}

impl TrackedCli {
    fn record(
        &self,
        rows: &[ClaudeProcessRow],
        cli_running: bool,
    ) -> std::collections::HashSet<String> {
        lock(&self.tracker).record(rows, cli_running)
    }
}

#[derive(Default)]
struct PollState {
    live: Vec<Arc<TrackedCli>>,
    polling: bool,
}

struct PollInner {
    reader: Arc<dyn ProcessTableReader>,
    // Polls, session closes and exits read one at a time, so each table is newer than all
    // recorded, and a pid and start time it no longer lists never run again.
    reading: AsyncMutex<()>,
    state: StdMutex<PollState>,
    interval: Duration,
}

/// Process table reads for every working CLI. A poll reads the table once for all of them, so the
/// `ps` cost does not grow with open sessions. Jobs start only while a CLI works, so an idle CLI
/// is left out of polls; its turn ends with one last read.
#[derive(Clone)]
pub struct ClaudeDescendantPoll {
    inner: Arc<PollInner>,
}

impl Default for ClaudeDescendantPoll {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeDescendantPoll {
    /// Reads `ps` every [`CLAUDE_DESCENDANT_POLL`].
    pub fn new() -> Self {
        Self::with_reader(Arc::new(PsProcessTable), CLAUDE_DESCENDANT_POLL)
    }

    pub fn with_reader(reader: Arc<dyn ProcessTableReader>, interval: Duration) -> Self {
        Self {
            inner: Arc::new(PollInner {
                reader,
                reading: AsyncMutex::new(()),
                state: StdMutex::new(PollState::default()),
                interval,
            }),
        }
    }

    /// Whether any CLI is working (and so joins polls).
    pub fn has_live(&self) -> bool {
        !lock(&self.inner.state).live.is_empty()
    }

    /// One shared read. A table read before a CLI started may list an older process under its
    /// pid, so a poll records only into the CLIs working when its read began.
    pub async fn poll(&self) {
        if !self.has_live() {
            return;
        }
        let _reading = self.inner.reading.lock().await;
        let working = lock(&self.inner.state).live.clone();
        let rows = self.inner.reader.read().await;
        let live = lock(&self.inner.state).live.clone();
        for tracker in working {
            if live.iter().any(|entry| Arc::ptr_eq(entry, &tracker)) {
                tracker.record(&rows, true);
            }
        }
    }

    /// One poll serves every CLI. The first working CLI starts it; it stops once none is left.
    fn start_polling(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        {
            let mut state = lock(&self.inner.state);
            if state.polling {
                return;
            }
            state.polling = true;
        }
        let poll = self.clone();
        handle.spawn(async move {
            loop {
                poll.poll().await;
                {
                    // Cleared in the same step that ends the poll, so the next working CLI starts
                    // a new one.
                    let mut state = lock(&poll.inner.state);
                    if state.live.is_empty() {
                        state.polling = false;
                        break;
                    }
                }
                tokio::time::sleep(poll.inner.interval).await;
            }
        });
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn track(&self, cli_pid: u32) -> DescendantTracker {
        DescendantTracker {
            poll: self.clone(),
            cli: Arc::new(TrackedCli {
                tracker: StdMutex::new(ClaudeDescendantTracker::new(i64::from(cli_pid))),
                exited: AtomicBool::new(false),
            }),
        }
    }
}

/// What one CLI started, by pid and start time.
struct DescendantTracker {
    poll: ClaudeDescendantPoll,
    cli: Arc<TrackedCli>,
}

impl DescendantTracker {
    fn remove_live(&self) {
        lock(&self.poll.inner.state)
            .live
            .retain(|entry| !Arc::ptr_eq(entry, &self.cli));
    }

    async fn refresh(&self) {
        let _reading = self.poll.inner.reading.lock().await;
        let rows = self.poll.inner.reader.read().await;
        self.cli.record(&rows, true);
    }

    /// Polls this CLI from now until its turn settles.
    fn work(&self) {
        if !self.cli.exited.load(Ordering::SeqCst) {
            let mut state = lock(&self.poll.inner.state);
            if !state.live.iter().any(|entry| Arc::ptr_eq(entry, &self.cli)) {
                state.live.push(self.cli.clone());
            }
        }
        self.poll.start_polling();
    }

    async fn settle(&self) {
        self.remove_live();
        if !self.cli.exited.load(Ordering::SeqCst) {
            self.refresh().await;
        }
    }

    /// Reads the table after the CLI exited: what it left that is still the same process.
    #[cfg_attr(not(unix), allow(dead_code))]
    async fn leftovers(&self) -> Vec<ClaudeProcessRow> {
        self.cli.exited.store(true, Ordering::SeqCst);
        self.remove_live();
        let _reading = self.poll.inner.reading.lock().await;
        let rows = self.poll.inner.reader.read().await;
        let tracker = &self.cli.tracker;
        let running = self.cli.record(&rows, false);
        let tracked = lock(tracker);
        tracked
            .tracked()
            .iter()
            .filter(|(_, row)| running.contains(&process_identity(row)))
            .map(|(_, row)| row.clone())
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// stderr
// ---------------------------------------------------------------------------------------------

struct StderrState {
    /// The tail in UTF-16 code units, like `(tail + text).slice(-2048)` in TS.
    tail: StdMutex<Vec<u16>>,
    answered: AtomicBool,
}

impl StderrState {
    fn append(&self, text: &str) {
        if self.answered.load(Ordering::SeqCst) || text.is_empty() {
            return;
        }
        let mut tail = lock(&self.tail);
        tail.extend(text.encode_utf16());
        if tail.len() > CLAUDE_STDERR_TAIL_LENGTH {
            let excess = tail.len() - CLAUDE_STDERR_TAIL_LENGTH;
            tail.drain(..excess);
        }
    }
}

/// Decodes UTF-8 across chunk boundaries like Node's `setEncoding("utf8")`.
#[derive(Default)]
pub(crate) struct Utf8Chunks {
    pending: Vec<u8>,
}

impl Utf8Chunks {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(text) => {
                    out.push_str(text);
                    self.pending.clear();
                    return out;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.pending[..valid]));
                    match error.error_len() {
                        Some(invalid) => {
                            out.push('\u{fffd}');
                            self.pending.drain(..valid + invalid);
                        }
                        None => {
                            // An incomplete sequence at the end waits for the next chunk.
                            self.pending.drain(..valid);
                            return out;
                        }
                    }
                }
            }
        }
    }

    pub(crate) fn finish(&mut self) -> String {
        let rest = String::from_utf8_lossy(&self.pending).into_owned();
        self.pending.clear();
        rest
    }
}

/// Always drained, so a chatty CLI never blocks on a full stderr pipe.
async fn drain_stderr(
    mut stderr: ChildStderr,
    state: Arc<StderrState>,
    closed: watch::Sender<bool>,
) {
    let mut decoder = Utf8Chunks::default();
    let mut buffer = vec![0u8; 8 * 1024];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => state.append(&decoder.push(&buffer[..read])),
        }
    }
    state.append(&decoder.finish());
    let _ = closed.send(true);
}

// ---------------------------------------------------------------------------------------------
// The supervised CLI
// ---------------------------------------------------------------------------------------------

type ExitSlot = Option<Result<ExitStatus, String>>;

/// A running Claude Code CLI: line-framed stdout, a stdin writer, a drained stderr tail, and an
/// exit that kills the group and what the CLI left behind.
pub struct ClaudeProcess {
    pid: Option<u32>,
    /// Lines for the task that owns the pipe.
    stdin: Option<mpsc::UnboundedSender<Vec<u8>>>,
    stdout: BufReader<ChildStdout>,
    /// What a cancelled `next_line` had read of its line.
    partial_line: Vec<u8>,
    stderr: Arc<StderrState>,
    stderr_closed: watch::Receiver<bool>,
    exit: watch::Receiver<ExitSlot>,
    kill: Arc<Notify>,
    /// The server end of the watcher's fd 3; dropping it makes the watcher stop the group.
    #[cfg_attr(not(unix), allow(dead_code))]
    watch_pipe: Arc<StdMutex<Option<std::fs::File>>>,
    tracker: Option<Arc<DescendantTracker>>,
}

impl ClaudeProcess {
    /// Spawns the CLI. On Unix it runs in its own process group behind the watch script; on
    /// Windows it is spawned directly with a hidden window, without a group or descendant poll.
    pub async fn spawn(
        opts: ClaudeSpawnOptions,
        ownership: Option<&dyn ProcessOwnership>,
        poll: &ClaudeDescendantPoll,
    ) -> Result<Self, ClaudeProcessError> {
        #[cfg(unix)]
        {
            spawn_unix(opts, ownership, poll).await
        }
        #[cfg(not(unix))]
        {
            let _ = poll;
            spawn_direct(opts, ownership).await
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Queues one line (a `\n` is appended) for the CLI, as Node's `stdin.write` does. It never
    /// waits for the CLI to read: a CLI blocked on a full stdout reads no stdin until the caller
    /// takes lines again.
    pub async fn write_line(&mut self, json_line: &str) -> Result<(), ClaudeProcessError> {
        let stdin = self.stdin.as_ref().ok_or(ClaudeProcessError::StdinClosed)?;
        let mut line = Vec::with_capacity(json_line.len() + 1);
        line.extend_from_slice(json_line.as_bytes());
        line.push(b'\n');
        stdin
            .send(line)
            .map_err(|_| ClaudeProcessError::StdinClosed)
    }

    /// Closes stdin after the queued lines: the end of input for the CLI.
    pub fn close_stdin(&mut self) {
        self.stdin = None;
    }

    /// Next stdout line without its `\n`; `None` at EOF. Cancel safe.
    pub async fn next_line(&mut self) -> Result<Option<String>, ClaudeProcessError> {
        self.stdout
            .read_until(b'\n', &mut self.partial_line)
            .await
            .map_err(ClaudeProcessError::Io)?;
        if self.partial_line.is_empty() {
            return Ok(None);
        }
        let mut line = std::mem::take(&mut self.partial_line);
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        Ok(Some(String::from_utf8_lossy(&line).into_owned()))
    }

    /// Stops appending stderr to the tail: only a CLI that fails before its first message
    /// explains itself on stderr (TS `answered`).
    pub fn mark_answered(&self) {
        self.stderr.answered.store(true, Ordering::SeqCst);
    }

    /// The last [`CLAUDE_STDERR_TAIL_LENGTH`] UTF-16 units of stderr, after stderr closed (or
    /// [`CLAUDE_STDERR_DRAIN_TIMEOUT`] passed). Node can report exit before it has read the
    /// stderr the CLI wrote, so a failure report waits for this. A surrogate pair cut by the
    /// window reads as U+FFFD.
    pub async fn stderr_tail(&self) -> String {
        let mut closed = self.stderr_closed.clone();
        let _ =
            tokio::time::timeout(CLAUDE_STDERR_DRAIN_TIMEOUT, closed.wait_for(|done| *done)).await;
        String::from_utf16_lossy(&lock(&self.stderr.tail))
    }

    /// Marks the CLI as working (it joins shared polls) until `settle` runs.
    pub fn work(&self) {
        if let Some(tracker) = &self.tracker {
            tracker.work();
        }
    }

    /// Leaves the shared polls with one last read.
    pub async fn settle(&self) {
        if let Some(tracker) = &self.tracker {
            tracker.settle().await;
        }
    }

    /// Records the CLI's tree now (a job started since the last poll), unless it exited.
    pub async fn refresh_descendants(&self) {
        if self.has_exited() {
            return;
        }
        if let Some(tracker) = &self.tracker {
            tracker.refresh().await;
        }
    }

    pub fn has_exited(&self) -> bool {
        self.exit.borrow().is_some()
    }

    /// Resolves when the process exited and cleanup ran.
    pub async fn wait(&mut self) -> Result<ExitStatus, ClaudeProcessError> {
        match self.exit.wait_for(|slot| slot.is_some()).await {
            Ok(slot) => match slot.as_ref() {
                Some(Ok(status)) => Ok(*status),
                Some(Err(error)) => Err(ClaudeProcessError::Wait(error.clone())),
                None => Err(ClaudeProcessError::Wait("no exit status".to_owned())),
            },
            Err(_) => Err(ClaudeProcessError::Wait(
                "the supervisor stopped".to_owned(),
            )),
        }
    }

    /// `SIGKILL`s the CLI's group (Unix) or its process tree (Windows), and the CLI itself.
    pub async fn kill(&self) {
        #[cfg(unix)]
        if !self.has_exited()
            && let Some(pid) = self.pid
        {
            let _ = signal_process_group(i64::from(pid), ProcessSignal::Kill).await;
        }
        self.kill.notify_one();
    }

    /// Ask nicely (close stdin), then `SIGKILL` the group after a grace period.
    pub async fn shutdown(self, grace: Duration) {
        // A job started since the last poll is recorded before the CLI is told to exit.
        self.refresh_descendants().await;
        self.end_input(grace).await;
    }

    /// [`Self::shutdown`] after its last descendant read.
    pub(crate) async fn end_input(mut self, grace: Duration) {
        self.close_stdin();
        if tokio::time::timeout(grace, self.wait()).await.is_err() {
            self.kill().await;
            let _ = self.wait().await;
        }
    }

    #[cfg(all(test, unix))]
    fn drop_watch_pipe(&self) {
        lock(&self.watch_pipe).take();
    }
}

impl Drop for ClaudeProcess {
    /// A supervisor dropped without `shutdown` still stops its CLI: the watcher sees EOF on fd 3
    /// and stops the group, and the CLI itself is killed.
    fn drop(&mut self) {
        if !self.has_exited() {
            lock(&self.watch_pipe).take();
            self.kill.notify_one();
        }
    }
}

struct Supervised {
    child: Child,
    pid: Option<u32>,
    guard: Option<Box<dyn Send>>,
    tracker: Option<Arc<DescendantTracker>>,
    watch_pipe: Arc<StdMutex<Option<std::fs::File>>>,
}

async fn write_stdin(mut stdin: ChildStdin, mut lines: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(line) = lines.recv().await {
        // The exit tells why the CLI stopped reading.
        if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
            return;
        }
    }
}

/// Starts the stderr drain and the exit task, and returns the caller's handle.
fn supervise(mut supervised: Supervised) -> Result<ClaudeProcess, ClaudeProcessError> {
    let stdin = supervised.child.stdin.take().map(|stdin| {
        let (sender, lines) = mpsc::unbounded_channel();
        tokio::spawn(write_stdin(stdin, lines));
        sender
    });
    let stdout = supervised.child.stdout.take();
    let stderr = supervised.child.stderr.take();
    let (Some(stdout), Some(stderr)) = (stdout, stderr) else {
        let _ = supervised.child.start_kill();
        return Err(ClaudeProcessError::Spawn(io::Error::other(
            "the Claude CLI's stdio pipes are missing",
        )));
    };

    let stderr_state = Arc::new(StderrState {
        tail: StdMutex::new(Vec::new()),
        answered: AtomicBool::new(false),
    });
    let (stderr_closed_tx, stderr_closed) = watch::channel(false);
    tokio::spawn(drain_stderr(stderr, stderr_state.clone(), stderr_closed_tx));

    // Tracking starts working at spawn, as `trackDescendants` does.
    if let Some(tracker) = &supervised.tracker {
        tracker.work();
    }

    let (exit_tx, exit) = watch::channel::<ExitSlot>(None);
    let kill = Arc::new(Notify::new());
    let handle = ClaudeProcess {
        pid: supervised.pid,
        stdin,
        stdout: BufReader::new(stdout),
        partial_line: Vec::new(),
        stderr: stderr_state,
        stderr_closed,
        exit,
        kill: kill.clone(),
        watch_pipe: supervised.watch_pipe.clone(),
        tracker: supervised.tracker.clone(),
    };

    tokio::spawn(async move {
        let status = loop {
            tokio::select! {
                status = supervised.child.wait() => break status,
                () = kill.notified() => {
                    // Windows has no process group; the CLI's jobs die with their tree, as
                    // `killTree` of SpawnWorker.ts ends it. The held child keeps its pid.
                    #[cfg(windows)]
                    crate::node_child_process::taskkill(supervised.pid).await;
                    let _ = supervised.child.start_kill();
                }
            }
        };
        #[cfg(unix)]
        if let Some(pid) = supervised.pid {
            let _ = signal_process_group(i64::from(pid), ProcessSignal::Kill).await;
        }
        lock(&supervised.watch_pipe).take();
        drop(supervised.guard.take());
        #[cfg(unix)]
        if let Some(tracker) = &supervised.tracker {
            for row in tracker.leftovers().await {
                kill_claude_descendant(&row).await;
            }
        }
        let _ = exit_tx.send(Some(status.map_err(|error| error.to_string())));
    });

    Ok(handle)
}

#[cfg(unix)]
struct FifoDir {
    path: PathBuf,
}

#[cfg(unix)]
impl FifoDir {
    async fn create() -> Result<Self, ClaudeProcessError> {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join(format!("t3-claude-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(ClaudeProcessError::Pipes)?;
        let dir = Self { path };
        let status = Command::new("mkfifo")
            .arg("-m")
            .arg("600")
            .arg(dir.watch())
            .arg(dir.gate())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(ClaudeProcessError::Pipes)?;
        if !status.success() {
            return Err(ClaudeProcessError::Pipes(io::Error::other(format!(
                "mkfifo exited with {status}"
            ))));
        }
        Ok(dir)
    }

    fn watch(&self) -> PathBuf {
        self.path.join("watch")
    }

    fn gate(&self) -> PathBuf {
        self.path.join("gate")
    }
}

#[cfg(unix)]
impl Drop for FifoDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The script's `$1`: absolute paths as is, otherwise `./{cwd}` (keeps `CDPATH` out); default `.`.
#[cfg(unix)]
fn script_cwd(cwd: Option<&std::path::Path>) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStrExt;
    let cwd = cwd.map_or_else(
        || std::ffi::OsString::from("."),
        |path| path.as_os_str().to_owned(),
    );
    if cwd.as_bytes().starts_with(b"/") {
        cwd
    } else {
        let mut relative = std::ffi::OsString::from("./");
        relative.push(cwd);
        relative
    }
}

#[cfg(unix)]
async fn kill_unreleased(child: &mut Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
}

#[cfg(unix)]
async fn spawn_unix(
    opts: ClaudeSpawnOptions,
    ownership: Option<&dyn ProcessOwnership>,
    poll: &ClaudeDescendantPoll,
) -> Result<ClaudeProcess, ClaudeProcessError> {
    let fifos = FifoDir::create().await?;
    // Held for the CLI's whole life: EOF on it makes the watcher stop the group. Opened
    // read-write so the open never waits for the child; the server's end is the only writer.
    let watch_pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fifos.watch())
        .map_err(ClaudeProcessError::Pipes)?;

    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(CLAUDE_FD_PREAMBLE)
        .arg("t3-claude-fds")
        .arg(fifos.watch())
        .arg(fifos.gate())
        .arg(CLAUDE_GROUP_WATCH_SCRIPT)
        .arg("t3-claude")
        .arg(script_cwd(opts.cwd.as_deref()))
        .arg(&opts.command)
        .args(&opts.args)
        .env_clear()
        .envs(opts.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().map_err(ClaudeProcessError::Spawn)?;
    let pid = child.id();

    // The child opens the watch FIFO, then blocks opening the gate until a writer exists.
    let started = tokio::time::Instant::now();
    let gate = loop {
        match tokio::net::unix::pipe::OpenOptions::new().open_sender(fifos.gate()) {
            Ok(gate) => break Some(gate),
            Err(_) => {
                if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                    break None;
                }
                if started.elapsed() > CLAUDE_GATE_OPEN_TIMEOUT {
                    kill_unreleased(&mut child).await;
                    return Err(ClaudeProcessError::GateTimeout);
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    };
    // The child holds both FIFOs now (or exited), so their names can go.
    drop(fifos);

    let mut guard = None;
    if let (Some(pid), Some(mut gate)) = (pid, gate) {
        if let Some(ownership) = ownership {
            match ownership.register(pid) {
                Ok(forget) => guard = Some(forget),
                Err(error) => {
                    drop(gate);
                    kill_unreleased(&mut child).await;
                    return Err(ClaudeProcessError::Register(error));
                }
            }
        }
        if gate.write_all(b"ready\n").await.is_err() {
            let _ = child.start_kill();
        }
    }

    let tracker = match pid {
        Some(pid) if !opts.agent_scope => Some(Arc::new(poll.track(pid))),
        _ => None,
    };
    supervise(Supervised {
        child,
        pid,
        guard,
        tracker,
        watch_pipe: Arc::new(StdMutex::new(Some(watch_pipe))),
    })
}

#[cfg(not(unix))]
async fn spawn_direct(
    opts: ClaudeSpawnOptions,
    ownership: Option<&dyn ProcessOwnership>,
) -> Result<ClaudeProcess, ClaudeProcessError> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut command = Command::new(&opts.command);
    command
        .args(&opts.args)
        .env_clear()
        .envs(opts.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    #[cfg(not(windows))]
    let _ = CREATE_NO_WINDOW;
    if let Some(cwd) = &opts.cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().map_err(ClaudeProcessError::Spawn)?;
    let pid = child.id();
    let mut guard = None;
    if let (Some(pid), Some(ownership)) = (pid, ownership) {
        match ownership.register(pid) {
            Ok(forget) => guard = Some(forget),
            Err(error) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(ClaudeProcessError::Register(error));
            }
        }
    }
    supervise(Supervised {
        child,
        pid,
        guard,
        tracker: None,
        watch_pipe: Arc::new(StdMutex::new(None)),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    /// The connection of the next process, which ends with it.
    #[cfg(windows)]
    async fn connected(listener: &tokio::net::TcpListener) -> tokio::net::TcpStream {
        let accepted = tokio::time::timeout(Duration::from_secs(30), listener.accept());
        accepted.await.unwrap().unwrap().0
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_stop_on_windows_ends_the_clis_jobs_and_nothing_else() {
        struct Register(AtomicBool);
        impl ProcessOwnership for Register {
            fn register(&self, _pid: u32) -> Result<Box<dyn Send>, String> {
                self.0.store(true, Ordering::SeqCst);
                Ok(Box::new(()))
            }
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let job = format!("require('net').connect({port},'127.0.0.1');setInterval(()=>{{}},1000)");
        let mut other = Command::new("node")
            .args(["-e", &job])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let _other_connection = connected(&listener).await;

        // It ignores the end of its input.
        let script = format!(
            "require('child_process').spawn(process.execPath,['-e',{}],{{stdio:'ignore'}});\
             setInterval(()=>{{}},1000)",
            serde_json::json!(job)
        );
        let ownership = Register(AtomicBool::new(false));
        let options = ClaudeSpawnOptions {
            command: "node".to_owned(),
            args: vec!["-e".to_owned(), script],
            env: std::env::vars().collect(),
            ..ClaudeSpawnOptions::default()
        };
        let poll = ClaudeDescendantPoll::new();
        let cli = ClaudeProcess::spawn(options, Some(&ownership), &poll)
            .await
            .unwrap();
        assert!(ownership.0.load(Ordering::SeqCst));
        let mut job = connected(&listener).await;
        cli.shutdown(Duration::from_millis(100)).await;
        let ended = tokio::time::timeout(Duration::from_secs(30), job.read_u8()).await;
        assert!(ended.unwrap().is_err());
        assert!(other.try_wait().unwrap().is_none());
    }

    #[tokio::test]
    async fn claude_process_signal_guard_refuses_pids_up_to_one() {
        for pid in [1, 0, -1, -42] {
            assert!(matches!(
                signal_process_group(pid, ProcessSignal::Kill).await,
                Err(ClaudeProcessError::NotAProcessGroup(p)) if p == pid
            ));
            assert!(matches!(
                signal_process(pid, ProcessSignal::Kill).await,
                Err(ClaudeProcessError::NotAProcess(p)) if p == pid
            ));
        }
    }

    #[test]
    fn claude_process_watch_script_matches_ts() {
        let lines = [
            "read -r _ <&4 || exit 1",
            "exec 4<&-",
            "{ trap '' TERM; read -r _ <&3; kill -TERM 0; sleep 5; kill -KILL 0; } </dev/null >/dev/null 2>&1 &",
            "cd -P -- \"$1\" || exit 125",
            "shift",
            "exec \"$@\" 3<&-",
        ];
        assert_eq!(CLAUDE_GROUP_WATCH_SCRIPT, lines.join("\n"));
    }

    #[test]
    fn claude_process_stderr_tail_keeps_utf16_units_and_stops_when_answered() {
        let state = StderrState {
            tail: StdMutex::new(Vec::new()),
            answered: AtomicBool::new(false),
        };
        state.append(&"x".repeat(3_000));
        state.append("😀END");
        let tail = String::from_utf16_lossy(&lock(&state.tail));
        assert_eq!(tail.encode_utf16().count(), CLAUDE_STDERR_TAIL_LENGTH);
        assert!(tail.ends_with("😀END"));
        state.answered.store(true, Ordering::SeqCst);
        state.append("ignored");
        assert!(String::from_utf16_lossy(&lock(&state.tail)).ends_with("END"));
    }

    #[test]
    fn claude_process_utf8_chunks_join_split_sequences() {
        let mut decoder = Utf8Chunks::default();
        let bytes = "aé😀".as_bytes();
        let mut out = String::new();
        for byte in bytes {
            out.push_str(&decoder.push(std::slice::from_ref(byte)));
        }
        out.push_str(&decoder.finish());
        assert_eq!(out, "aé😀");
        assert_eq!(decoder.push(&[0xff, b'a']), "\u{fffd}a");
    }

    fn process_row(pid: i64, ppid: i64, started_second: u8) -> ClaudeProcessRow {
        ClaudeProcessRow {
            pid,
            ppid,
            pgid: pid,
            started: format!("Sun Nov 15 10:00:0{started_second} 2026"),
        }
    }

    /// Each read reports that it began, then answers the next table the test sends.
    struct SentTables {
        began: tokio::sync::mpsc::UnboundedSender<()>,
        tables: AsyncMutex<tokio::sync::mpsc::UnboundedReceiver<Vec<ClaudeProcessRow>>>,
    }

    impl ProcessTableReader for SentTables {
        fn read(&self) -> ProcessTableFuture<'_> {
            Box::pin(async {
                let _ = self.began.send(());
                self.tables.lock().await.recv().await.unwrap_or_default()
            })
        }
    }

    struct ManualPoll {
        poll: ClaudeDescendantPoll,
        reads: tokio::sync::mpsc::UnboundedReceiver<()>,
        send: tokio::sync::mpsc::UnboundedSender<Vec<ClaudeProcessRow>>,
    }

    /// A poll whose own loop never starts, so only the test reads.
    fn manual_poll() -> ManualPoll {
        let (began, reads) = tokio::sync::mpsc::unbounded_channel();
        let (send, tables) = tokio::sync::mpsc::unbounded_channel();
        let tables = AsyncMutex::new(tables);
        let reader = Arc::new(SentTables { began, tables });
        let poll = ClaudeDescendantPoll::with_reader(reader, CLAUDE_DESCENDANT_POLL);
        lock(&poll.inner.state).polling = true;
        ManualPoll { poll, reads, send }
    }

    fn tracked_pids(tracker: &DescendantTracker) -> Vec<i64> {
        let tracker = lock(&tracker.cli.tracker);
        let mut pids: Vec<i64> = tracker.tracked().iter().map(|(_, row)| row.pid).collect();
        pids.sort_unstable();
        pids
    }

    fn two_clis() -> Vec<ClaudeProcessRow> {
        vec![
            process_row(1000, 10, 0),
            process_row(1100, 1000, 1),
            process_row(2000, 10, 0),
            process_row(2100, 2000, 1),
        ]
    }

    // ClaudeAgentSdkQueryRunner.test.ts:770
    #[tokio::test]
    async fn claude_process_keeps_only_the_descendants_still_running() {
        let ManualPoll {
            poll,
            reads: _reads,
            send,
        } = manual_poll();
        let tracker = poll.track(1000);
        let jobs = |round: i64| (0..4).map(move |job| 1100 + round * 4 + job);
        for round in 0..50 {
            let mut table = vec![process_row(1000, 10, 0), process_row(1001, 1000, 0)];
            // A job that outlives the shell that started it is re-parented.
            if round == 0 {
                table.push(process_row(1003, 1000, 0));
            }
            table.push(process_row(1002, if round == 0 { 1003 } else { 1 }, 0));
            table.extend(jobs(round).map(|pid| process_row(pid, 1001, 1)));
            send.send(table).unwrap();
            tracker.refresh().await;
            // A failed `ps` reads as no rows.
            send.send(Vec::new()).unwrap();
            tracker.refresh().await;
        }
        let expected: Vec<i64> = [1001, 1002].into_iter().chain(jobs(49)).collect();
        assert_eq!(tracked_pids(&tracker), expected);
    }

    // ClaudeAgentSdkQueryRunner.test.ts:800
    #[tokio::test]
    async fn claude_process_leftovers_never_name_a_process_that_took_a_jobs_pid() {
        let ManualPoll {
            poll,
            reads: _reads,
            send,
        } = manual_poll();
        let tracker = poll.track(1000);
        let cli = process_row(1000, 10, 0);
        let orphan = process_row(1300, 1, 1);
        // Unrelated processes take both finished jobs' pids, one in the second its job started.
        let unrelated = [process_row(1100, 1, 2), process_row(1200, 1, 1)];
        send.send(vec![
            cli.clone(),
            process_row(1001, 1000, 0),
            process_row(1100, 1001, 1),
            process_row(1200, 1001, 1),
            process_row(1300, 1001, 1),
        ])
        .unwrap();
        send.send(vec![cli.clone(), orphan.clone()]).unwrap();
        let mut reused = vec![cli];
        reused.extend(unrelated.clone());
        reused.push(orphan.clone());
        send.send(reused.clone()).unwrap();
        send.send(reused.split_off(1)).unwrap();
        for _ in 0..3 {
            tracker.refresh().await;
        }
        let left = tracker.leftovers().await;
        let left: Vec<i64> = left.iter().map(|row| row.pid).collect();
        assert_eq!(left, [1300]);
    }

    // ClaudeAgentSdkQueryRunner.test.ts:833
    #[tokio::test]
    async fn claude_process_leftovers_join_overlapping_reads() {
        let ManualPoll {
            poll,
            mut reads,
            send,
        } = manual_poll();
        let tracker = poll.track(1000);
        let cli = process_row(1000, 10, 0);
        send.send(vec![
            cli.clone(),
            process_row(1001, 1000, 0),
            process_row(1100, 1001, 1),
        ])
        .unwrap();
        tracker.refresh().await;
        reads.recv().await.unwrap();

        let answers = async {
            reads.recv().await.unwrap();
            send.send(vec![
                cli.clone(),
                process_row(1100, 1, 1),
                process_row(1200, 1100, 1),
            ])
            .unwrap();
            send.send(vec![
                cli.clone(),
                process_row(1200, 1, 1),
                process_row(1300, 1000, 2),
            ])
            .unwrap();
        };
        futures::join!(tracker.refresh(), tracker.refresh(), answers);
        send.send(vec![process_row(1200, 1, 1), process_row(1300, 1, 2)])
            .unwrap();
        let mut left: Vec<i64> = tracker
            .leftovers()
            .await
            .iter()
            .map(|row| row.pid)
            .collect();
        left.sort_unstable();
        assert_eq!(left, [1200, 1300]);
    }

    // ClaudeAgentSdkQueryRunner.test.ts:871
    #[tokio::test]
    async fn claude_process_table_is_read_once_per_poll_for_every_working_cli() {
        let ManualPoll { poll, reads, send } = manual_poll();
        for _ in 0..4 {
            send.send(two_clis()).unwrap();
        }
        let (first, second) = (poll.track(1000), poll.track(2000));
        first.work();
        second.work();
        poll.poll().await;
        assert_eq!(reads.len(), 1);
        assert_eq!(tracked_pids(&first), [1100]);
        assert_eq!(tracked_pids(&second), [2100]);
        first.leftovers().await;
        assert!(poll.has_live());
        // A settled turn reads the table once more, then idles out of polls.
        second.settle().await;
        assert_eq!(reads.len(), 3);
        assert!(!poll.has_live());
        poll.poll().await;
        assert_eq!(reads.len(), 3);
    }

    // ClaudeAgentSdkQueryRunner.test.ts:910
    #[tokio::test]
    async fn claude_process_poll_skips_a_cli_that_started_working_after_the_read_began() {
        let ManualPoll {
            poll,
            mut reads,
            send,
        } = manual_poll();
        let (first, late) = (poll.track(1000), poll.track(2000));
        first.work();
        let start_late = async {
            reads.recv().await.unwrap();
            // The earlier process at pid 2000 exited and the pid went to a newly tracked CLI.
            late.work();
            send.send(two_clis()).unwrap();
        };
        futures::join!(poll.poll(), start_late);
        assert_eq!(tracked_pids(&first), [1100]);
        assert_eq!(tracked_pids(&late), Vec::<i64>::new());
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use std::os::unix::process::ExitStatusExt;

        struct FakeCli {
            dir: tempfile::TempDir,
        }

        impl FakeCli {
            fn new(body: &str) -> Self {
                let dir = tempfile::tempdir().unwrap();
                std::fs::write(dir.path().join("cli.sh"), body).unwrap();
                Self { dir }
            }

            fn options(&self) -> ClaudeSpawnOptions {
                ClaudeSpawnOptions {
                    command: "/bin/sh".to_owned(),
                    args: vec![
                        self.dir
                            .path()
                            .join("cli.sh")
                            .to_string_lossy()
                            .into_owned(),
                    ],
                    cwd: Some(self.dir.path().to_path_buf()),
                    env: vec![("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())],
                    agent_scope: false,
                }
            }
        }

        fn alive(pid: i64) -> bool {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("kill -s 0 -- \"$1\" 2>/dev/null")
                .arg("t3-test")
                .arg(pid.to_string())
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        }

        async fn gone_within(pid: i64, limit: Duration) -> bool {
            let started = tokio::time::Instant::now();
            while started.elapsed() < limit {
                if !alive(pid) {
                    return true;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            !alive(pid)
        }

        /// Kills a process this test started (by its captured pid) if the test ends early.
        struct KillOnDrop(i64);

        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                if self.0 > 1 {
                    let _ = std::process::Command::new("/bin/sh")
                        .arg("-c")
                        .arg("kill -s KILL -- \"$1\" 2>/dev/null")
                        .arg("t3-test")
                        .arg(self.0.to_string())
                        .status();
                }
            }
        }

        fn fast_poll(reader: Arc<dyn ProcessTableReader>) -> ClaudeDescendantPoll {
            ClaudeDescendantPoll::with_reader(reader, Duration::from_millis(200))
        }

        #[tokio::test]
        async fn claude_process_echo_round_trips_lines() {
            let cli = FakeCli::new("while IFS= read -r line; do printf '%s\\n' \"$line\"; done\n");
            let poll = ClaudeDescendantPoll::new();
            let mut process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            assert!(process.pid().is_some());
            let lines = [
                r#"{"type":"user","n":1}"#,
                r#"{"type":"user","n":2,"text":"héllo"}"#,
                r#"{"type":"control_request","n":3}"#,
            ];
            for line in lines {
                process.write_line(line).await.unwrap();
                assert_eq!(process.next_line().await.unwrap().as_deref(), Some(line));
            }
            process.close_stdin();
            assert_eq!(process.next_line().await.unwrap(), None);
            assert!(matches!(
                process.write_line("{}").await,
                Err(ClaudeProcessError::StdinClosed)
            ));
            assert_eq!(process.wait().await.unwrap().code(), Some(0));
            process.settle().await;
            assert!(!poll.has_live());
        }

        #[tokio::test]
        async fn claude_process_stderr_tail_and_exit_code() {
            let cli =
                FakeCli::new("head -c 5000 /dev/zero | tr '\\000' x >&2\nprintf END >&2\nexit 3\n");
            let poll = ClaudeDescendantPoll::new();
            let mut process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            assert_eq!(process.wait().await.unwrap().code(), Some(3));
            let tail = process.stderr_tail().await;
            assert_eq!(tail.len(), CLAUDE_STDERR_TAIL_LENGTH);
            assert!(tail.ends_with("END"));
            assert_eq!(
                tail,
                format!("{}END", "x".repeat(CLAUDE_STDERR_TAIL_LENGTH - 3))
            );
        }

        #[tokio::test]
        async fn claude_process_relative_cwd_and_env_are_not_inherited() {
            let cli = FakeCli::new("pwd -P\nprintf '%s\\n' \"${HOME-unset}\"\n");
            let mut options = cli.options();
            let cwd = std::env::current_dir().unwrap();
            let target = cli.dir.path().canonicalize().unwrap();
            let relative = pathdiff(&target, &cwd);
            options.cwd = relative;
            let poll = ClaudeDescendantPoll::new();
            let mut process = ClaudeProcess::spawn(options, None, &poll).await.unwrap();
            let pwd = process.next_line().await.unwrap().unwrap();
            assert_eq!(PathBuf::from(pwd), target);
            assert_eq!(process.next_line().await.unwrap().as_deref(), Some("unset"));
            assert_eq!(process.wait().await.unwrap().code(), Some(0));
        }

        /// A relative path from `base` to `target` when `target` is under `base`, else absolute.
        fn pathdiff(target: &std::path::Path, base: &std::path::Path) -> Option<PathBuf> {
            let base = base.canonicalize().ok()?;
            Some(
                target
                    .strip_prefix(&base)
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|_| target.to_path_buf()),
            )
        }

        #[tokio::test]
        async fn claude_process_exit_kills_its_group() {
            let cli = FakeCli::new("sleep 1000 &\necho $!\nexit 0\n");
            let poll = ClaudeDescendantPoll::new();
            let mut process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            let sleep_pid: i64 = process.next_line().await.unwrap().unwrap().parse().unwrap();
            let _sleep_guard = KillOnDrop(sleep_pid);
            assert_eq!(process.wait().await.unwrap().code(), Some(0));
            assert!(gone_within(sleep_pid, Duration::from_secs(2)).await);
        }

        #[tokio::test]
        async fn claude_process_watcher_stops_the_group_when_the_server_goes_away() {
            let cli = FakeCli::new("sleep 1000 &\necho $!\nexec sleep 1000\n");
            let poll = ClaudeDescendantPoll::new();
            let mut process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            let pgid = i64::from(process.pid().unwrap());
            let sleep_pid: i64 = process.next_line().await.unwrap().unwrap().parse().unwrap();
            let _sleep_guard = KillOnDrop(sleep_pid);
            assert!(alive(sleep_pid));
            // Simulate a server crash: only the fd 3 pipe closes; nothing is signalled by us.
            process.drop_watch_pipe();
            let status = tokio::time::timeout(Duration::from_secs(7), process.wait())
                .await
                .expect("the watcher stopped the CLI")
                .unwrap();
            assert_eq!(status.signal(), Some(15));
            assert!(gone_within(-pgid, Duration::from_secs(7)).await);
            assert!(!alive(sleep_pid));
        }

        fn has_setsid() -> bool {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("command -v setsid >/dev/null")
                .status()
                .map(|status| status.success())
                .unwrap_or(false)
        }

        const ESCAPED_JOB_CLI: &str = "setsid sleep 1000 &\necho $!\nsleep 1\nexit 0\n";

        #[tokio::test]
        async fn claude_process_stops_escaped_jobs_and_nothing_else() {
            if !has_setsid() {
                eprintln!("setsid is missing; skipping");
                return;
            }
            let mut outsider = std::process::Command::new("sleep")
                .arg("1000")
                .spawn()
                .unwrap();
            let outsider_pid = i64::from(outsider.id());
            let _outsider_guard = KillOnDrop(outsider_pid);

            let cli = FakeCli::new(ESCAPED_JOB_CLI);
            let poll = fast_poll(Arc::new(PsProcessTable));
            let mut process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            let job_pid: i64 = process.next_line().await.unwrap().unwrap().parse().unwrap();
            let _job_guard = KillOnDrop(job_pid);
            assert_eq!(process.wait().await.unwrap().code(), Some(0));
            assert!(gone_within(job_pid, Duration::from_secs(2)).await);
            assert!(!poll.has_live());

            assert!(alive(outsider_pid));
            assert!(outsider.try_wait().unwrap().is_none());
            outsider.kill().unwrap();
            outsider.wait().unwrap();
        }

        struct FailingTable;

        impl ProcessTableReader for FailingTable {
            fn read(&self) -> ProcessTableFuture<'_> {
                Box::pin(async { Vec::new() })
            }
        }

        #[tokio::test]
        async fn claude_process_failed_ps_reads_kill_nothing() {
            if !has_setsid() {
                eprintln!("setsid is missing; skipping");
                return;
            }
            let cli = FakeCli::new(ESCAPED_JOB_CLI);
            let poll = fast_poll(Arc::new(FailingTable));
            let mut process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            let job_pid: i64 = process.next_line().await.unwrap().unwrap().parse().unwrap();
            let _job_guard = KillOnDrop(job_pid);
            assert_eq!(process.wait().await.unwrap().code(), Some(0));
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(alive(job_pid));
            // Started by this test's fake CLI; stop it by its captured pid.
            signal_process(job_pid, ProcessSignal::Kill).await.unwrap();
            assert!(gone_within(job_pid, Duration::from_secs(2)).await);
        }

        struct Recorder {
            registered: Arc<StdMutex<Vec<u32>>>,
            forgotten: Arc<AtomicBool>,
            fail: bool,
        }

        struct Forget(Arc<AtomicBool>);

        impl Drop for Forget {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        impl ProcessOwnership for Recorder {
            fn register(&self, pid: u32) -> Result<Box<dyn Send>, String> {
                lock(&self.registered).push(pid);
                if self.fail {
                    return Err("record store unavailable".to_owned());
                }
                Ok(Box::new(Forget(self.forgotten.clone())))
            }
        }

        #[tokio::test]
        async fn claude_process_registers_before_release_and_forgets_on_exit() {
            let cli = FakeCli::new("echo ran\n");
            let recorder = Recorder {
                registered: Arc::new(StdMutex::new(Vec::new())),
                forgotten: Arc::new(AtomicBool::new(false)),
                fail: false,
            };
            let poll = ClaudeDescendantPoll::new();
            let mut process = ClaudeProcess::spawn(cli.options(), Some(&recorder), &poll)
                .await
                .unwrap();
            assert_eq!(*lock(&recorder.registered), vec![process.pid().unwrap()]);
            assert_eq!(process.next_line().await.unwrap().as_deref(), Some("ran"));
            process.wait().await.unwrap();
            assert!(recorder.forgotten.load(Ordering::SeqCst));
        }

        #[tokio::test]
        async fn claude_process_failed_registration_kills_the_unreleased_cli() {
            let dir = tempfile::tempdir().unwrap();
            let marker = dir.path().join("ran");
            let cli = FakeCli::new(&format!("touch '{}'\n", marker.display()));
            let recorder = Recorder {
                registered: Arc::new(StdMutex::new(Vec::new())),
                forgotten: Arc::new(AtomicBool::new(false)),
                fail: true,
            };
            let poll = ClaudeDescendantPoll::new();
            let result = ClaudeProcess::spawn(cli.options(), Some(&recorder), &poll).await;
            assert!(matches!(result, Err(ClaudeProcessError::Register(_))));
            assert_eq!(lock(&recorder.registered).len(), 1);
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!marker.exists());
        }

        #[tokio::test]
        async fn claude_process_shutdown_kills_after_grace() {
            let cli = FakeCli::new("trap '' TERM\nexec 0<&-\nwhile :; do sleep 1; done\n");
            let poll = ClaudeDescendantPoll::new();
            let process = ClaudeProcess::spawn(cli.options(), None, &poll)
                .await
                .unwrap();
            let pgid = i64::from(process.pid().unwrap());
            tokio::time::timeout(
                Duration::from_secs(5),
                process.shutdown(Duration::from_millis(200)),
            )
            .await
            .unwrap();
            assert!(gone_within(-pgid, Duration::from_secs(2)).await);
        }
    }
}
