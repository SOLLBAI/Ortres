#![allow(dead_code)]
//! The launcher thread itself: what `workerSource` runs, on an OS thread with its own runtime.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::spawn_worker::{OnWorkerEvent, StartWorker, Worker, WorkerEvent};
use super::{FromWorker, SerializedError, ToWorker, WindowsSpawnLock, locked};

const READ_SIZE: usize = 64 * 1024;

pub fn start_thread_worker() -> StartWorker {
    Arc::new(|thread_id, spawn_lock, on| {
        let (requests, received) = mpsc::unbounded_channel();
        let stop = watch::Sender::new(false);
        let stopped = stop.subscribe();
        let events = Arc::clone(&on);
        let started = std::thread::Builder::new()
            .name("ortres-spawn-worker".to_owned())
            .spawn(move || run(thread_id, spawn_lock.as_deref(), &events, received, stopped));
        Arc::new(ThreadWorker {
            requests,
            stop,
            on,
            failed: started.err().map(|error| error.to_string()),
            referenced: AtomicBool::new(true),
        })
    })
}

struct ThreadWorker {
    requests: mpsc::UnboundedSender<ToWorker>,
    stop: watch::Sender<bool>,
    on: OnWorkerEvent,
    /// Why the thread never started.
    failed: Option<String>,
    referenced: AtomicBool,
}

impl Worker for ThreadWorker {
    fn post_message(&self, message: ToWorker) {
        match (&self.failed, &message) {
            (Some(error), ToWorker::Spawn { id, .. }) => {
                (self.on)(WorkerEvent::Message(FromWorker::Error {
                    id: *id,
                    error: SerializedError::new(error),
                }));
            }
            _ => {
                let _ = self.requests.send(message);
            }
        }
    }

    /// A Rust thread never keeps its process alive.
    fn set_referenced(&self, referenced: bool) {
        self.referenced.store(referenced, Ordering::SeqCst);
    }

    /// Does not join: the thread may be the caller, or inside CreateProcess for seconds.
    fn terminate(&self) {
        self.stop.send_replace(true);
    }
}

fn run(
    thread_id: i32,
    spawn_lock: Option<&WindowsSpawnLock>,
    on: &OnWorkerEvent,
    mut requests: mpsc::UnboundedReceiver<ToWorker>,
    mut stopped: watch::Receiver<bool>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    match runtime {
        Ok(runtime) => runtime.block_on(async {
            let (closed, mut closes) = mpsc::unbounded_channel();
            let mut children: HashMap<i64, RunningChild> = HashMap::new();
            loop {
                tokio::select! {
                    biased;
                    _ = stopped.wait_for(|stopped| *stopped) => break,
                    Some(id) = closes.recv() => {
                        children.remove(&id);
                        on(WorkerEvent::Message(FromWorker::Close { id }));
                    }
                    request = requests.recv() => {
                        let Some(request) = request else { break };
                        handle(request, thread_id, spawn_lock, on, &closed, &mut children);
                    }
                }
            }
        }),
        Err(error) => on(WorkerEvent::Error(error.to_string())),
    }
    on(WorkerEvent::Exit);
}

enum WriteRequest {
    Write(Vec<u8>),
    End,
}

/// What the thread keeps of a child until its `close`.
struct RunningChild {
    /// By descriptor: stdin, and every pipe from 3 up.
    writers: HashMap<i64, mpsc::UnboundedSender<WriteRequest>>,
    kills: mpsc::UnboundedSender<String>,
    paused: Vec<watch::Sender<bool>>,
    destroyed: Vec<watch::Sender<bool>>,
}

fn handle(
    request: ToWorker,
    thread_id: i32,
    spawn_lock: Option<&WindowsSpawnLock>,
    on: &OnWorkerEvent,
    closed: &mpsc::UnboundedSender<i64>,
    children: &mut HashMap<i64, RunningChild>,
) {
    let post = |message| on(WorkerEvent::Message(message));
    match request {
        ToWorker::Spawn {
            id,
            command,
            args,
            options,
        } => {
            let empty = Map::new();
            let options = options.as_object().unwrap_or(&empty);
            let launched = locked(spawn_lock, thread_id, || {
                launch(&command, &args, options, add_extra_pipes)
            });
            match launched {
                Ok(child) => {
                    children.insert(id, supervise(id, child, on, closed));
                }
                Err(error) => post(FromWorker::Error { id, error }),
            }
        }
        ToWorker::Write { id, fd, data } => {
            let written = match children.get(&id) {
                None => Err("write after exit"),
                Some(child) => child
                    .writers
                    .get(&fd)
                    .and_then(|writer| writer.send(WriteRequest::Write(data)).ok())
                    .ok_or("write after end"),
            };
            if let Err(message) = written {
                post(FromWorker::Written {
                    id,
                    fd,
                    error: Some(coded_error(message, "EPIPE")),
                });
            }
        }
        ToWorker::End { id, fd } => {
            let ending = children
                .get(&id)
                .and_then(|child| child.writers.get(&fd))
                .is_some_and(|writer| writer.send(WriteRequest::End).is_ok());
            if !ending {
                post(FromWorker::Finished { id, fd });
            }
        }
        ToWorker::Flow { id, fd, paused } => {
            if let Some(flow) = stream_of(children, id, fd, |child| &child.paused) {
                flow.send_replace(paused);
            }
        }
        ToWorker::Destroy { id, fd } => {
            if let Some(destroyed) = stream_of(children, id, fd, |child| &child.destroyed) {
                destroyed.send_replace(true);
            }
        }
        ToWorker::Kill { id, signal } => {
            if let Some(child) = children.get(&id) {
                let _ = child.kills.send(signal);
            }
        }
    }
}

fn stream_of(
    children: &HashMap<i64, RunningChild>,
    id: i64,
    fd: i64,
    streams: impl Fn(&RunningChild) -> &[watch::Sender<bool>],
) -> Option<&watch::Sender<bool>> {
    streams(children.get(&id)?).get(usize::try_from(fd).ok()?)
}

fn coded_error(message: &str, code: &str) -> SerializedError {
    let mut error = SerializedError::new(message);
    error.rest.insert("code".to_owned(), json!(code));
    error
}

fn stdio_error(error: &io::Error, syscall: &str) -> SerializedError {
    let code = match error.kind() {
        io::ErrorKind::BrokenPipe => "EPIPE",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        _ => "EIO",
    };
    coded_error(&format!("{syscall} {code}"), code)
}

/// The error Node's `spawn` emits, with the fields `serialize` keeps.
fn launch_error(command: &str, args: &[String], error: &io::Error) -> SerializedError {
    let code = match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "ENOENT",
        io::ErrorKind::PermissionDenied => "EACCES",
        io::ErrorKind::ArgumentListTooLong => "E2BIG",
        io::ErrorKind::OutOfMemory => "ENOMEM",
        io::ErrorKind::WouldBlock => "EAGAIN",
        _ => "UNKNOWN",
    };
    let syscall = format!("spawn {command}");
    let mut serialized = coded_error(&format!("{syscall} {code}"), code);
    if let Some(errno) = error.raw_os_error() {
        serialized.rest.insert("errno".to_owned(), json!(-errno));
    }
    serialized.rest.extend([
        ("syscall".to_owned(), json!(syscall)),
        ("path".to_owned(), json!(command)),
        ("spawnargs".to_owned(), json!(args)),
    ]);
    serialized
}

fn stdio_of(kind: &Value) -> Stdio {
    match kind.as_str() {
        Some("ignore") => Stdio::null(),
        Some("inherit") => Stdio::inherit(),
        _ => Stdio::piped(),
    }
}

/// A child's pipe at descriptor 3 or above, which carries both directions.
struct ExtraPipe {
    fd: usize,
    reader: Box<dyn AsyncRead + Send + Unpin>,
    writer: Box<dyn AsyncWrite + Send + Unpin>,
}

/// As libuv does, a socket pair for each: the child gets one end as its descriptor.
#[cfg(unix)]
pub(crate) fn pair_extra_fds(
    process: &mut Command,
    fds: &[usize],
) -> io::Result<Vec<(usize, std::os::unix::net::UnixStream)>> {
    use command_fds::{CommandFdExt as _, FdMapping};

    let mut mappings = Vec::new();
    let mut extra = Vec::new();
    for &fd in fds {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        mappings.push(FdMapping {
            parent_fd: theirs.into(),
            child_fd: i32::try_from(fd).map_err(io::Error::other)?,
        });
        extra.push((fd, ours));
    }
    if !mappings.is_empty() {
        process.fd_mappings(mappings).map_err(io::Error::other)?;
    }
    Ok(extra)
}

#[cfg(unix)]
fn add_extra_pipes(process: &mut Command, fds: &[usize]) -> io::Result<Vec<ExtraPipe>> {
    pair_extra_fds(process, fds)?
        .into_iter()
        .map(|(fd, stream)| {
            stream.set_nonblocking(true)?;
            let (reader, writer) = tokio::net::UnixStream::from_std(stream)?.into_split();
            Ok(ExtraPipe {
                fd,
                reader: Box::new(reader),
                writer: Box::new(writer),
            })
        })
        .collect()
}

/// Windows passes no descriptors above stderr to a child here; `launch` refuses them.
#[cfg(not(unix))]
fn add_extra_pipes(_: &mut Command, _: &[usize]) -> io::Result<Vec<ExtraPipe>> {
    Ok(Vec::new())
}

/// `child_process.spawn` for the options its callers here pass. `add_pipes` connects the
/// descriptors from 3 up that `options.stdio` pipes.
pub(crate) fn launch<Pipes>(
    command: &str,
    args: &[String],
    options: &Map<String, Value>,
    add_pipes: impl FnOnce(&mut Command, &[usize]) -> io::Result<Pipes>,
) -> Result<(Child, Pipes), SerializedError> {
    let is_set = |name: &str| options.get(name).and_then(Value::as_bool) == Some(true);
    let stdio = options.get("stdio").and_then(Value::as_array);
    let mut extra_fds = Vec::new();
    for (fd, kind) in stdio.into_iter().flatten().enumerate().skip(3) {
        match kind.as_str() {
            // Node leaves such a descriptor closed.
            Some("ignore") => {}
            Some("pipe" | "overlapped") if cfg!(unix) => extra_fds.push(fd),
            _ => {
                return Err(coded_error(
                    &format!("spawn {command} ENOTSUP: descriptor {fd} cannot be passed on"),
                    "ENOTSUP",
                ));
            }
        }
    }
    let mut process = command_line(
        command,
        args,
        options.get("shell"),
        is_set("windowsVerbatimArguments"),
    );
    let kind = |fd: usize| {
        stdio
            .and_then(|stdio| stdio.get(fd))
            .unwrap_or(&Value::Null)
    };
    process
        .stdin(stdio_of(kind(0)))
        .stdout(stdio_of(kind(1)))
        .stderr(stdio_of(kind(2)));
    if let Some(cwd) = options.get("cwd").and_then(Value::as_str) {
        process.current_dir(Path::new(cwd));
    }
    if let Some(env) = options.get("env").and_then(Value::as_object) {
        process.env_clear();
        process.envs(
            env.iter()
                .filter_map(|(name, value)| Some((name, value.as_str()?))),
        );
    }
    #[cfg(unix)]
    if is_set("detached") {
        process.process_group(0);
    }
    #[cfg(windows)]
    {
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut flags = 0;
        if is_set("detached") {
            flags |= DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
        } else if is_set("windowsHide") {
            flags |= CREATE_NO_WINDOW;
        }
        process.creation_flags(flags);
    }
    add_pipes(&mut process, &extra_fds)
        .and_then(|pipes| Ok((process.spawn()?, pipes)))
        .map_err(|error| launch_error(command, args, &error))
}

fn command_line(command: &str, args: &[String], shell: Option<&Value>, verbatim: bool) -> Command {
    let shell_path = match shell {
        Some(Value::String(path)) if !path.is_empty() => Some(path.clone()),
        Some(Value::Bool(true)) if cfg!(windows) => {
            Some(std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_owned()))
        }
        Some(Value::Bool(true)) => Some("/bin/sh".to_owned()),
        _ => None,
    };
    let Some(shell_path) = shell_path else {
        let mut process = Command::new(command);
        #[cfg(windows)]
        if verbatim {
            for arg in args {
                process.raw_arg(arg);
            }
            return process;
        }
        let _ = verbatim;
        process.args(args);
        return process;
    };
    let line = std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let mut process = Command::new(&shell_path);
    #[cfg(windows)]
    if shell_path.to_lowercase().ends_with("cmd.exe") {
        process
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{line}\""));
        return process;
    }
    process.args(["-c", &line]);
    process
}

fn supervise(
    id: i64,
    (mut child, extra): (Child, Vec<ExtraPipe>),
    on: &OnWorkerEvent,
    closed: &mpsc::UnboundedSender<i64>,
) -> RunningChild {
    let streams = extra.last().map_or(3, |pipe| pipe.fd + 1);
    let flags = || (0..streams).map(|_| watch::Sender::new(false)).collect();
    let paused: Vec<watch::Sender<bool>> = flags();
    let destroyed: Vec<watch::Sender<bool>> = flags();
    let (kills, killed) = mpsc::unbounded_channel();
    // Posted before the streams start, so no output comes ahead of it.
    on(WorkerEvent::Message(FromWorker::Spawn {
        id,
        pid: child.id().map(i64::from),
    }));
    let mut writers = HashMap::new();
    if let Some(stdin) = child.stdin.take() {
        let (writes, requests) = mpsc::unbounded_channel();
        let destroyed = destroyed[0].subscribe();
        let on = Arc::clone(on);
        tokio::spawn(write_input(id, 0, stdin, requests, destroyed, on));
        writers.insert(0, writes);
    }
    let mut readers = JoinSet::new();
    if let Some(stdout) = child.stdout.take() {
        let (paused, destroyed) = (paused[1].subscribe(), destroyed[1].subscribe());
        readers.spawn(read_output(
            id,
            1,
            stdout,
            paused,
            destroyed,
            Arc::clone(on),
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        let (paused, destroyed) = (paused[2].subscribe(), destroyed[2].subscribe());
        readers.spawn(read_output(
            id,
            2,
            stderr,
            paused,
            destroyed,
            Arc::clone(on),
        ));
    }
    for ExtraPipe { fd, reader, writer } in extra {
        let (writes, requests) = mpsc::unbounded_channel();
        let (paused, read_destroyed) = (paused[fd].subscribe(), destroyed[fd].subscribe());
        let write_destroyed = destroyed[fd].subscribe();
        let fd = i64::try_from(fd).unwrap_or(i64::MAX);
        let (read_on, write_on) = (Arc::clone(on), Arc::clone(on));
        tokio::spawn(write_input(
            id,
            fd,
            writer,
            requests,
            write_destroyed,
            write_on,
        ));
        writers.insert(fd, writes.clone());
        readers.spawn(async move {
            read_output(id, fd, reader, paused, read_destroyed, read_on).await;
            // A Node socket ends its own side once the other side has ended.
            let _ = writes.send(WriteRequest::End);
        });
    }
    let (on, closed, stdin_destroyed) = (Arc::clone(on), closed.clone(), destroyed[0].clone());
    tokio::spawn(async move {
        let (code, signal) = wait_or_kill(child, killed).await;
        // Node destroys stdin on exit.
        stdin_destroyed.send_replace(true);
        on(WorkerEvent::Message(FromWorker::Exit { id, code, signal }));
        // Output can still arrive after exit; close follows the last of it.
        while readers.join_next().await.is_some() {}
        let _ = closed.send(id);
    });
    RunningChild {
        writers,
        kills,
        paused,
        destroyed,
    }
}

async fn write_input(
    id: i64,
    fd: i64,
    mut input: impl AsyncWrite + Unpin,
    mut requests: mpsc::UnboundedReceiver<WriteRequest>,
    mut destroyed: watch::Receiver<bool>,
    on: OnWorkerEvent,
) {
    let post = |message| on(WorkerEvent::Message(message));
    let written = |error| FromWorker::Written { id, fd, error };
    let is_destroyed = async {
        let _ = destroyed.wait_for(|destroyed| *destroyed).await;
    };
    tokio::pin!(is_destroyed);
    loop {
        let request = tokio::select! {
            biased;
            () = &mut is_destroyed => break,
            request = requests.recv() => request,
        };
        let Some(WriteRequest::Write(data)) = request else {
            let _ = input.shutdown().await;
            drop(input);
            if request.is_some() {
                post(FromWorker::Finished { id, fd });
            }
            return;
        };
        let result = tokio::select! {
            biased;
            () = &mut is_destroyed => Err(io::Error::from(io::ErrorKind::BrokenPipe)),
            result = async {
                input.write_all(&data).await?;
                input.flush().await
            } => result,
        };
        if let Err(error) = result {
            let error = stdio_error(&error, "write");
            post(written(Some(error.clone())));
            post(FromWorker::StreamError { id, fd, error });
            break;
        }
        post(written(None));
    }
    drop(input);
    requests.close();
    while let Some(request) = requests.recv().await {
        post(match request {
            WriteRequest::Write(_) => written(Some(coded_error("write after end", "EPIPE"))),
            WriteRequest::End => FromWorker::Finished { id, fd },
        });
    }
}

async fn read_output(
    id: i64,
    fd: i64,
    mut output: impl AsyncRead + Unpin,
    mut paused: watch::Receiver<bool>,
    mut destroyed: watch::Receiver<bool>,
    on: OnWorkerEvent,
) {
    let read = async {
        let mut chunk = vec![0; READ_SIZE];
        loop {
            let _ = paused.wait_for(|paused| !*paused).await;
            let message = match output.read(&mut chunk).await {
                Ok(0) => FromWorker::Eof { id, fd },
                Ok(length) => {
                    let data = chunk[..length].to_vec();
                    on(WorkerEvent::Message(FromWorker::Data { id, fd, data }));
                    continue;
                }
                Err(error) => FromWorker::StreamError {
                    id,
                    fd,
                    error: stdio_error(&error, "read"),
                },
            };
            on(WorkerEvent::Message(message));
            return;
        }
    };
    tokio::select! {
        biased;
        _ = destroyed.wait_for(|destroyed| *destroyed) => {}
        () = read => {}
    }
}

/// Delivers each `child.kill(signal)` until the child has exited.
async fn wait_or_kill(
    mut child: Child,
    mut kills: mpsc::UnboundedReceiver<String>,
) -> (Option<i64>, Option<String>) {
    // Windows has no signals: libuv ends the process and reports the one it was asked for.
    let mut ended_by = None;
    loop {
        let signal = tokio::select! {
            biased;
            status = child.wait() => return exit_of(&status, ended_by),
            Some(signal) = kills.recv() => signal,
        };
        if signal == "SIGKILL" {
            let _ = child.start_kill();
        } else if cfg!(windows) {
            if !matches!(signal.as_str(), "SIGTERM" | "SIGINT" | "SIGQUIT") {
                continue;
            }
            let _ = child.start_kill();
        } else {
            // Not reaped while this waits, so the pid still names the child.
            signal_process(child.id(), &signal).await;
        }
        if cfg!(windows) {
            ended_by = Some(signal);
        }
    }
}

fn exit_of(
    status: &io::Result<ExitStatus>,
    ended_by: Option<String>,
) -> (Option<i64>, Option<String>) {
    let Ok(status) = status else {
        return (None, ended_by);
    };
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(status) {
        let name = crate::process::node_child_process_spawner::signal_name(signal);
        return (None, Some(name));
    }
    match ended_by {
        Some(signal) => (None, Some(signal)),
        None => (status.code().map(i64::from), None),
    }
}

/// Safe Rust has no kill(2).
fn kill_command(pid: u32, signal: &str) -> std::process::Command {
    let mut command = std::process::Command::new("/bin/sh");
    command
        .args(["-c", "kill -s \"$1\" -- \"$2\"", "t3-kill"])
        .arg(signal.trim_start_matches("SIG"))
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

async fn signal_process(pid: Option<u32>, signal: &str) {
    if let Some(pid) = pid.filter(|pid| *pid > 1) {
        let _ = Command::from(kill_command(pid, signal)).status().await;
    }
}

/// `process.kill(pid, "SIGKILL")`, ignoring failure.
pub fn kill_pid(pid: i64) {
    let Some(pid) = u32::try_from(pid).ok().filter(|pid| *pid > 1) else {
        return;
    };
    let mut command = if cfg!(windows) {
        let taskkill = ortres_shared::windows_system::windows_system32_path(
            &|name| std::env::var(name).ok(),
            "taskkill.exe",
        );
        let mut command = std::process::Command::new(taskkill);
        command
            .args(["/pid", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    } else {
        kill_command(pid, "SIGKILL")
    };
    let _ = command.status();
}
