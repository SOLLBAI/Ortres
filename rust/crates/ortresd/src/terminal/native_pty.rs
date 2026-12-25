//! The operating system's pseudo terminals, through `portable-pty`
//! (`terminal/NodePtyAdapter.ts`).
//!
//! Each terminal has threads of its own, because reading, writing and waiting block: one waits for
//! the process, one reads, one writes and one delivers. None of them keeps the server from exiting.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::terminal_pty::{
    PtyAdapter, PtyEvent, PtyProcess, PtySignal, PtySink, PtySpawn, Utf8Stream,
};

const READ_CHUNK: usize = 8 * 1024;
/// How many chunks may wait to be delivered before reading stops.
const WAITING_CHUNKS: usize = 64;
const TICK: Duration = Duration::from_millis(10);
/// ConPTY never ends its output by itself: after the process, it is closed once nothing has
/// arrived for this long, as node-pty does.
const QUIET_AFTER_EXIT: Duration = Duration::from_millis(100);
/// Programs still attached to the console may go on writing.
const LONGEST_AFTER_EXIT: Duration = Duration::from_secs(2);
/// Elsewhere the output ends once nothing has the terminal open. A job left in the background may
/// keep it open, so it is closed this long after the process, as node-pty does.
const END_OF_OUTPUT_GRACE: Duration = if cfg!(windows) {
    Duration::from_secs(1)
} else {
    Duration::from_millis(200)
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn words(error: impl std::fmt::Display) -> String {
    format!("{error:#}")
}

enum Message {
    Data(Vec<u8>),
    End,
    Exited {
        exit_code: Option<i64>,
        signal: Option<i64>,
    },
}

/// The consoles being closed. Closing one ends the programs attached to it.
struct Closing {
    open: Mutex<usize>,
    none: Condvar,
}

static CLOSING: Closing = Closing {
    open: Mutex::new(0),
    none: Condvar::new(),
};

impl Closing {
    fn start(&self) -> OneClose<'_> {
        *locked(&self.open) += 1;
        OneClose(self)
    }

    fn wait(&self, limit: Duration) -> bool {
        let open = locked(&self.open);
        let waited = self.none.wait_timeout_while(open, limit, |open| *open > 0);
        *waited.unwrap_or_else(PoisonError::into_inner).0 == 0
    }
}

struct OneClose<'a>(&'a Closing);

impl Drop for OneClose<'_> {
    fn drop(&mut self) {
        *locked(&self.0.open) -= 1;
        self.0.none.notify_all();
    }
}

/// What the process's own threads share with it.
struct Shared {
    exited: AtomicBool,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    /// Dropped to end the reading of a terminal that a job may still have open.
    ended: Mutex<Option<Box<dyn Send>>>,
}

impl Shared {
    fn close(&self) {
        let Some(master) = locked(&self.master).take() else {
            return;
        };
        // Closing a pseudo console can wait until its last output is read, and for the programs
        // attached to it to end.
        let closing = std::thread::Builder::new().name("pty-close".to_owned());
        let one = CLOSING.start();
        let closed = closing.spawn(move || {
            drop(master);
            drop(one);
        });
        if let Err(error) = closed {
            tracing::warn!(%error, "failed to close a terminal");
        }
    }
}

struct NativeProcess {
    pid: u32,
    shared: Arc<Shared>,
    input: Sender<Vec<u8>>,
    output: Mutex<Option<Receiver<Message>>>,
    #[cfg_attr(unix, allow(dead_code))]
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl Drop for NativeProcess {
    fn drop(&mut self) {
        self.shared.close();
    }
}

impl PtyProcess for NativeProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn write(&self, data: &[u8]) -> io::Result<()> {
        // Nothing to type ends the writing thread.
        if data.is_empty() {
            return Ok(());
        }
        let sent = self.input.send(data.to_vec());
        // What is typed after the process ended goes nowhere.
        if sent.is_err() && !self.shared.exited.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        if self.shared.exited.load(Ordering::SeqCst) {
            return Ok(());
        }
        let size = PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let master = locked(&self.shared.master);
        let resized = master.as_ref().map(|master| master.resize(size));
        resized
            .unwrap_or(Ok(()))
            .map_err(|error| io::Error::other(words(error)))
    }

    #[cfg(windows)]
    fn kill(&self, _signal: PtySignal) -> io::Result<()> {
        // Windows has no signals. Closing the pseudo console ends what is attached to it, as
        // node-pty does; a window that a program opened from the shell stays.
        if self.shared.exited.load(Ordering::SeqCst) {
            return Ok(());
        }
        // portable-pty reports success as failure here; the exit is what tells.
        let _ = locked(&self.killer).kill();
        self.shared.close();
        Ok(())
    }

    #[cfg(unix)]
    fn kill(&self, signal: PtySignal) -> io::Result<()> {
        use rustix::process::{Pid, Signal, kill_process};

        if self.shared.exited.load(Ordering::SeqCst) {
            return Ok(());
        }
        let signal = match signal {
            PtySignal::Hangup => Signal::HUP,
            PtySignal::Terminate => Signal::TERM,
            PtySignal::Kill => Signal::KILL,
        };
        let pid = i32::try_from(self.pid).ok().and_then(Pid::from_raw);
        let pid = pid.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(kill_process(pid, signal)?)
    }

    fn close(&self) {
        let _ = self.input.send(Vec::new());
        drop(locked(&self.shared.ended).take());
        self.shared.close();
    }

    fn listen(&self, mut sink: PtySink) {
        let Some(output) = locked(&self.output).take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let delivering = std::thread::Builder::new().name("pty-output".to_owned());
        if let Err(error) = delivering.spawn(move || deliver(&output, &mut sink, &shared)) {
            tracing::warn!(%error, "failed to deliver the output of a terminal");
        }
    }
}

/// Hands the output to `sink` in order, then the exit.
fn deliver(output: &Receiver<Message>, sink: &mut PtySink, shared: &Shared) {
    let mut decoder = Utf8Stream::default();
    let mut ended = false;
    let mut exit = None;
    let mut exited_at = Instant::now();
    let mut heard_at = Instant::now();
    let mut closed_at = None;
    loop {
        let message = if exit.is_some() {
            output.recv_timeout(TICK)
        } else {
            output.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match message {
            Ok(Message::Data(bytes)) => {
                heard_at = Instant::now();
                let text = decoder.decode(&bytes);
                if !text.is_empty() {
                    sink(PtyEvent::Data(text));
                }
            }
            Ok(Message::End) => ended = true,
            Ok(Message::Exited { exit_code, signal }) => {
                exit = Some(PtyEvent::Exit { exit_code, signal });
                exited_at = Instant::now();
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if exit.is_none() {
            continue;
        }
        if cfg!(windows)
            && closed_at.is_none()
            && (heard_at.max(exited_at).elapsed() >= QUIET_AFTER_EXIT
                || exited_at.elapsed() >= LONGEST_AFTER_EXIT)
        {
            shared.close();
            closed_at = Some(Instant::now());
        }
        let waiting_since = if cfg!(windows) {
            closed_at
        } else {
            Some(exited_at)
        };
        let waited = waiting_since.is_some_and(|since| since.elapsed() >= END_OF_OUTPUT_GRACE);
        if waited || (ended && waiting_since.is_some()) {
            break;
        }
    }
    shared.close();
    if let Some(exit) = exit {
        sink(exit);
    }
}

/// The output, and what the waiting thread drops once the process ended.
type Output = (Box<dyn Read + Send>, Box<dyn Send>);

#[cfg(unix)]
fn output_of(master: &dyn MasterPty) -> Result<Output, String> {
    use filedescriptor::{FileDescriptor, Pipe};

    let terminal = master
        .as_raw_fd()
        .ok_or("The terminal has no descriptor.")?;
    let terminal = FileDescriptor::dup(&terminal).map_err(words)?;
    let pipe = Pipe::new().map_err(words)?;
    let reader = UntilExit {
        terminal,
        exited: pipe.read,
        deadline: None,
    };
    Ok((Box::new(reader), Box::new(pipe.write)))
}

#[cfg(not(unix))]
fn output_of(master: &dyn MasterPty) -> Result<Output, String> {
    let reader = master.try_clone_reader().map_err(words)?;
    Ok((reader, Box::new(())))
}

/// What is typed into the terminal, through a descriptor of our own: dropping `portable-pty`'s
/// writer types a newline and the end of input, which a program asking to go on takes as yes.
#[cfg(unix)]
fn input_of(master: &dyn MasterPty) -> Result<Box<dyn Write + Send>, String> {
    let terminal = master
        .as_raw_fd()
        .ok_or("The terminal has no descriptor.")?;
    let terminal = filedescriptor::FileDescriptor::dup(&terminal).map_err(words)?;
    Ok(Box::new(terminal))
}

#[cfg(not(unix))]
fn input_of(master: &dyn MasterPty) -> Result<Box<dyn Write + Send>, String> {
    master.take_writer().map_err(words)
}

/// The terminal's output, which ends a grace after the process. Closing the terminal then hangs
/// up the jobs that still have it open.
#[cfg(unix)]
struct UntilExit {
    terminal: filedescriptor::FileDescriptor,
    /// Reads as ended once the process did.
    exited: filedescriptor::FileDescriptor,
    deadline: Option<Instant>,
}

#[cfg(unix)]
impl Read for UntilExit {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        use filedescriptor::{AsRawFileDescriptor, Error, FileDescriptor, POLLIN, poll, pollfd};

        let watch = |descriptor: &FileDescriptor| pollfd {
            fd: descriptor.as_raw_file_descriptor(),
            events: POLLIN,
            revents: 0,
        };
        loop {
            let now = Instant::now();
            let left = self
                .deadline
                .map(|deadline| deadline.saturating_duration_since(now));
            if left.is_some_and(|left| left.is_zero()) {
                return Ok(0);
            }
            let mut watched = [watch(&self.terminal), watch(&self.exited)];
            // After the process, its ended pipe would wake every poll.
            let count = if self.deadline.is_some() { 1 } else { 2 };
            poll(watched.get_mut(..count).unwrap_or_default(), left).map_err(
                |error| match error {
                    Error::Poll(cause) => cause,
                    other => io::Error::other(other),
                },
            )?;
            let [output, ended] = watched;
            if count == 2 && ended.revents != 0 {
                self.deadline = Some(Instant::now() + END_OF_OUTPUT_GRACE);
            } else if output.revents != 0 {
                return self.terminal.read(buffer);
            }
        }
    }
}

/// ConPTY first asks where the cursor is and shows nothing until it is told. No viewer may be
/// attached, so it is answered here, and the question is not passed on.
fn answer_cursor_query(chunk: &mut Vec<u8>, input: &Sender<Vec<u8>>) -> bool {
    const QUERY: &[u8] = b"\x1b[6n";
    let Some(at) = chunk
        .windows(QUERY.len())
        .position(|window| window == QUERY)
    else {
        return false;
    };
    chunk.drain(at..at + QUERY.len());
    // A writer that is gone means the terminal is.
    let _ = input.send(b"\x1b[1;1R".to_vec());
    true
}

fn read_output(
    mut reader: Box<dyn Read + Send>,
    output: &SyncSender<Message>,
    mut query: Option<Sender<Vec<u8>>>,
) {
    let mut buffer = vec![0; READ_CHUNK];
    let mut seen = 0;
    let mut wanted = true;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let mut chunk = buffer.get(..read).unwrap_or_default().to_vec();
        if let Some(input) = &query {
            seen += read;
            if answer_cursor_query(&mut chunk, input) || seen >= READ_CHUNK {
                query = None;
            }
        }
        // Reading goes on when nobody listens any more: closing a pseudo console waits for it.
        if wanted && !chunk.is_empty() {
            wanted = output.send(Message::Data(chunk)).is_ok();
        }
    }
    let _ = output.send(Message::End);
}

/// The exit as node-pty reports it: elsewhere than on Windows an exit code of 0 beside the signal
/// that ended the process, or a signal of 0 beside its exit code.
#[cfg(unix)]
fn wait(child: Box<dyn portable_pty::Child + Send + Sync>) -> (Option<i64>, Option<i64>) {
    use std::os::unix::process::ExitStatusExt;

    let child: Box<dyn portable_pty::Child> = child;
    let status = match child.downcast::<std::process::Child>() {
        Ok(mut child) => child.wait(),
        Err(_) => Err(io::Error::other(
            "the terminal process cannot be waited for",
        )),
    };
    match status {
        Ok(status) => (
            Some(i64::from(status.code().unwrap_or(0))),
            Some(i64::from(status.signal().unwrap_or(0))),
        ),
        Err(error) => {
            tracing::warn!(%error, "failed to wait for a terminal process");
            (None, None)
        }
    }
}

#[cfg(windows)]
fn wait(mut child: Box<dyn portable_pty::Child + Send + Sync>) -> (Option<i64>, Option<i64>) {
    match child.wait() {
        Ok(status) => (Some(i64::from(status.exit_code())), None),
        Err(error) => {
            tracing::warn!(%error, "failed to wait for a terminal process");
            (None, None)
        }
    }
}

/// The program's full path. Windows would take a bare name from the server's working directory,
/// so it is looked up in the child's `PATH` here.
#[cfg(windows)]
fn program(spawn: &PtySpawn) -> Result<std::ffi::OsString, String> {
    use std::path::{Path, PathBuf};

    let value = |name: &str| {
        let found = (spawn.env.iter()).find(|(key, _)| key.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.as_str())
    };
    let extensions = value("PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD");
    let find = |base: PathBuf| {
        let named = base.extension().is_some().then(|| base.clone());
        let extended = extensions
            .split(';')
            .filter(|extension| !extension.is_empty());
        let extended = extended.map(|extension| {
            let mut name = base.clone().into_os_string();
            name.push(extension);
            PathBuf::from(name)
        });
        named
            .into_iter()
            .chain(extended)
            .find(|path| path.is_file())
    };
    let shell = Path::new(&spawn.shell);
    let found = if spawn.shell.contains(['\\', '/']) {
        find(Path::new(&spawn.cwd).join(shell))
    } else {
        (value("PATH").unwrap_or_default().split(';'))
            .map(|entry| Path::new(entry.trim_matches('"')))
            // A relative entry would name a folder of the project.
            .filter(|entry| entry.is_absolute())
            .find_map(|entry| find(entry.join(shell)))
    };
    let found = found.ok_or_else(|| format!("File not found: {}", spawn.shell))?;
    Ok(found.into_os_string())
}

#[cfg(not(windows))]
fn program(spawn: &PtySpawn) -> Result<std::ffi::OsString, String> {
    Ok(spawn.shell.clone().into())
}

/// ConPTY is loaded from `conpty.dll` if one is found. Only the server's own folder and the system's
/// are searched, so that a file in a project cannot stand in for it.
fn protect_library_search() -> Result<(), String> {
    #[cfg(windows)]
    {
        static DONE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        DONE.get_or_init(|| ortres_winfd::restrict_dll_search().map_err(words))
            .clone()?;
    }
    Ok(())
}

fn command(spawn: &PtySpawn) -> Result<CommandBuilder, String> {
    let mut command = CommandBuilder::new(program(spawn)?);
    command.args(&spawn.args);
    command.cwd(&spawn.cwd);
    command.env_clear();
    for (name, value) in &spawn.env {
        command.env(name, value);
    }
    if cfg!(windows) {
        // ConPTY sets no TERM, and programs without one assume few colors.
        if !(spawn.env.iter()).any(|(name, _)| name.eq_ignore_ascii_case("TERM")) {
            command.env("TERM", "xterm-256color");
        }
    } else {
        command.env("TERM", "xterm-256color");
        command.env("PWD", &spawn.cwd);
    }
    Ok(command)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NativePty;

impl PtyAdapter for NativePty {
    fn name(&self) -> &'static str {
        "portable-pty"
    }

    fn wait_closed(&self, limit: Duration) -> bool {
        CLOSING.wait(limit)
    }

    fn spawn(&self, spawn: &PtySpawn) -> Result<Arc<dyn PtyProcess>, String> {
        protect_library_search()?;
        let command = command(spawn)?;
        let size = PtySize {
            rows: spawn.rows,
            cols: spawn.cols,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pair = native_pty_system().openpty(size).map_err(words)?;
        let (reader, ended) = output_of(pair.master.as_ref())?;
        let mut writer = input_of(pair.master.as_ref())?;
        let (input, typed) = channel::<Vec<u8>>();
        let (messages, output) = sync_channel(WAITING_CHUNKS);
        let (started, child) = channel::<Box<dyn portable_pty::Child + Send + Sync>>();

        // The threads come first: a process that started must have them.
        let shared = Arc::new(Shared {
            exited: AtomicBool::new(false),
            master: Mutex::new(None),
            ended: Mutex::new(Some(ended)),
        });
        let thread = |name: &str| std::thread::Builder::new().name(name.to_owned());
        thread("pty-input")
            .spawn(move || {
                for data in typed {
                    if data.is_empty() {
                        break;
                    }
                    if writer
                        .write_all(&data)
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(words)?;
        let (waiting, waited) = (Arc::clone(&shared), messages.clone());
        let typing = input.clone();
        thread("pty-wait")
            .spawn(move || {
                let Ok(child) = child.recv() else {
                    return;
                };
                let (exit_code, signal) = wait(child);
                waiting.exited.store(true, Ordering::SeqCst);
                drop(locked(&waiting.ended).take());
                // The writing thread has the terminal open too.
                let _ = typing.send(Vec::new());
                let _ = waited.send(Message::Exited { exit_code, signal });
            })
            .map_err(words)?;
        let query = cfg!(windows).then(|| input.clone());
        thread("pty-read")
            .spawn(move || read_output(reader, &messages, query))
            .map_err(words)?;

        let child = pair.slave.spawn_command(command).map_err(words)?;
        // The process has its own handles; while ours are open the output never ends.
        drop(pair.slave);
        let killer = child.clone_killer();
        let pid = child.process_id();
        *locked(&shared.master) = Some(pair.master);
        started.send(child).map_err(words)?;
        let process = NativeProcess {
            pid: pid.ok_or("The terminal process has no id.")?,
            shared,
            input,
            output: Mutex::new(Some(output)),
            killer: Mutex::new(killer),
        };
        Ok(Arc::new(process))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
#[path = "native_pty_tests.rs"]
mod tests;
