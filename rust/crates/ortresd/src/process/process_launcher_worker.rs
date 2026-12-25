#![allow(dead_code)]
//! Port of `apps/server/src/process/processLauncherWorker.ts`, and the transport to it.
//!
//! Node's IPC channel becomes a Unix socket: the helper's stdin, because safe Rust can only take
//! over a descriptor it can name. Each message is one line of JSON. A `stdio` event carries its
//! pipe as `SCM_RIGHTS`; one descriptor per message, so they pair up in order.

use serde::Deserialize;
use serde_json::{Map, Value};

/// `LauncherSpawnRequest`, with `options` as the spawn worker's `launch` reads them.
#[derive(Debug, Deserialize, PartialEq)]
struct SpawnRequest {
    id: u64,
    command: String,
    args: Vec<String>,
    options: Map<String, Value>,
}

impl SpawnRequest {
    fn parse(line: &[u8]) -> serde_json::Result<Self> {
        let mut request: Self = serde_json::from_slice(line)?;
        if let Some(mode) = request.options.get_mut("stdio")
            && !mode.is_array()
        {
            *mode = Value::Array(vec![mode.clone(); 3]);
        }
        Ok(request)
    }
}

/// Splits the channel's bytes into lines; JSON never holds a raw line feed.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            self.0.extend_from_slice(part);
            if self.0.last() == Some(&b'\n') {
                self.0.pop();
                lines.push(std::mem::take(&mut self.0));
            }
        }
        lines
    }
}

const NOT_STARTED_BY_SERVER: &str = "The process launcher is started by the Ortres server.";

/// The hidden `__process-launcher` subcommand; returns the exit code.
#[cfg(target_os = "linux")]
pub fn run_process_launcher() -> i32 {
    linux::run_helper()
}

#[cfg(not(target_os = "linux"))]
pub fn run_process_launcher() -> i32 {
    eprintln!("{NOT_STARTED_BY_SERVER}");
    1
}

#[cfg(target_os = "linux")]
pub mod linux {
    use std::collections::{HashMap, VecDeque};
    use std::io::{self, IoSlice, IoSliceMut};
    use std::mem::MaybeUninit;
    use std::net::Shutdown;
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::{ExitStatus, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use rustix::net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
    };
    use rustix::process::{Pid, Signal, kill_process, kill_process_group};
    use tokio::io::Interest;
    use tokio::net::UnixStream;
    use tokio::net::unix::pipe;
    use tokio::process::Command;
    use tokio::runtime::Handle;
    use tokio::signal::unix::{SignalKind, signal};
    use tokio::sync::{mpsc, watch};
    use tokio::task::JoinSet;

    use super::{Lines, NOT_STARTED_BY_SERVER, SpawnRequest};
    use crate::process::node_child_process_spawner::signal_name;
    use crate::process::process_launcher::{
        LaunchCommand, LauncherError, LauncherEvent, LauncherHost, LauncherSpawnRequest,
        OnWorkerMessage, Socket, SocketIo, Worker, WorkerMessage,
    };
    use crate::spawn_worker::SerializedError;
    use crate::spawn_worker::thread_worker::{launch, pair_extra_fds};

    const READ_SIZE: usize = 64 * 1024;

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One end of the socket between the server and the helper.
    struct Channel {
        stream: UnixStream,
        /// The same socket, to shut it down without owning `stream`.
        closer: std::os::unix::net::UnixStream,
    }

    impl Channel {
        /// Needs a runtime.
        fn new(stream: std::os::unix::net::UnixStream) -> io::Result<Self> {
            stream.set_nonblocking(true)?;
            Ok(Self {
                closer: stream.try_clone()?,
                stream: UnixStream::from_std(stream)?,
            })
        }

        /// Both sides read the end from here on, whoever else holds the socket.
        fn close(&self) {
            let _ = self.closer.shutdown(Shutdown::Both);
        }

        async fn send(&self, bytes: &[u8], fd: Option<&OwnedFd>) -> io::Result<()> {
            let mut sent = 0;
            while sent < bytes.len() {
                let result = self
                    .stream
                    .async_io(Interest::WRITABLE, || {
                        // The descriptor travels with the message's first byte.
                        let fds: Vec<BorrowedFd<'_>> = fd
                            .filter(|_| sent == 0)
                            .into_iter()
                            .map(AsFd::as_fd)
                            .collect();
                        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
                        let mut control = SendAncillaryBuffer::new(&mut space);
                        if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(&fds)) {
                            return Err(io::Error::other("no room for a descriptor"));
                        }
                        let bytes = [IoSlice::new(&bytes[sent..])];
                        let count =
                            sendmsg(&self.stream, &bytes, &mut control, SendFlags::NOSIGNAL)?;
                        Ok(count)
                    })
                    .await;
                match result {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(count) => sent += count,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        }

        /// The lines the next bytes complete; `None` at the end. `fds` gets each descriptor that
        /// came along, and `None` for one the kernel could not install. Cancel safe.
        async fn receive(
            &self,
            lines: &mut Lines,
            fds: &mut VecDeque<Option<OwnedFd>>,
        ) -> io::Result<Option<Vec<Vec<u8>>>> {
            let mut bytes = vec![0u8; READ_SIZE];
            loop {
                let result = self
                    .stream
                    .async_io(Interest::READABLE, || {
                        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
                        let mut control = RecvAncillaryBuffer::new(&mut space);
                        let message = recvmsg(
                            &self.stream,
                            &mut [IoSliceMut::new(&mut bytes)],
                            &mut control,
                            RecvFlags::CMSG_CLOEXEC,
                        )?;
                        let mut received: Vec<Option<OwnedFd>> = Vec::new();
                        for ancillary in control.drain() {
                            if let RecvAncillaryMessage::ScmRights(rights) = ancillary {
                                received.extend(rights.map(Some));
                            }
                        }
                        if received.is_empty() && message.flags.contains(ReturnFlags::CTRUNC) {
                            received.push(None);
                        }
                        Ok((message.bytes, received))
                    })
                    .await;
                match result {
                    Ok((0, _)) => return Ok(None),
                    Ok((count, received)) => {
                        fds.extend(received);
                        return Ok(Some(lines.push(&bytes[..count])));
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        }
    }

    fn line_of(message: &impl serde::Serialize) -> io::Result<Vec<u8>> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        Ok(line)
    }

    fn signal_of(name: &str) -> Option<Signal> {
        Some(match name {
            "SIGHUP" => Signal::HUP,
            "SIGINT" => Signal::INT,
            "SIGQUIT" => Signal::QUIT,
            "SIGABRT" => Signal::ABORT,
            "SIGKILL" => Signal::KILL,
            "SIGUSR1" => Signal::USR1,
            "SIGUSR2" => Signal::USR2,
            "SIGTERM" => Signal::TERM,
            "SIGCONT" => Signal::CONT,
            "SIGSTOP" => Signal::STOP,
            _ => return None,
        })
    }

    /// `process.kill(pid, signal)`. Refuses the pids that would name this process's own group or
    /// every process of the user.
    fn kill(pid: i64, signal: &str) -> bool {
        let target = i32::try_from(pid.unsigned_abs())
            .ok()
            .filter(|pid| *pid > 1)
            .and_then(Pid::from_raw);
        let (Some(target), Some(signal)) = (target, signal_of(signal)) else {
            return false;
        };
        if pid < 0 {
            kill_process_group(target, signal).is_ok()
        } else {
            kill_process(target, signal).is_ok()
        }
    }

    enum PipeIo {
        Input(pipe::Sender),
        Output(pipe::Receiver),
        /// Descriptors from 3 up carry both directions.
        Both(UnixStream),
    }

    struct OpenPipe {
        io: Mutex<Option<Arc<PipeIo>>>,
        destroyed: watch::Sender<bool>,
        runtime: Handle,
    }

    /// A child's pipe that the helper handed over.
    struct HandedPipe(Arc<OpenPipe>);

    impl HandedPipe {
        /// Needs a runtime.
        fn new(fd: usize, pipe: OwnedFd) -> io::Result<Self> {
            let io = match fd {
                0 => PipeIo::Input(pipe::Sender::from_owned_fd(pipe)?),
                1 | 2 => PipeIo::Output(pipe::Receiver::from_owned_fd(pipe)?),
                _ => {
                    let stream = std::os::unix::net::UnixStream::from(pipe);
                    stream.set_nonblocking(true)?;
                    PipeIo::Both(UnixStream::from_std(stream)?)
                }
            };
            Ok(Self(Arc::new(OpenPipe {
                io: Mutex::new(Some(Arc::new(io))),
                destroyed: watch::Sender::new(false),
                runtime: Handle::current(),
            })))
        }
    }

    impl OpenPipe {
        /// Runs `operation`, unless the pipe is or gets destroyed.
        async fn run<Operation>(
            &self,
            operation: impl FnOnce(Arc<PipeIo>) -> Operation,
        ) -> Option<io::Result<usize>>
        where
            Operation: Future<Output = io::Result<usize>>,
        {
            let mut destroyed = self.destroyed.subscribe();
            let io = lock(&self.io).clone()?;
            let is_destroyed = async {
                let _ = destroyed.wait_for(|destroyed| *destroyed).await;
            };
            tokio::select! {
                biased;
                () = is_destroyed => None,
                result = operation(io) => Some(result),
            }
        }

        async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = self.run(|io| async move {
                loop {
                    let result = match &*io {
                        PipeIo::Input(_) => return Ok(0),
                        PipeIo::Output(pipe) => {
                            pipe.readable().await?;
                            pipe.try_read(buffer)
                        }
                        PipeIo::Both(stream) => {
                            stream.readable().await?;
                            stream.try_read(buffer)
                        }
                    };
                    if !is_retry(&result) {
                        return result;
                    }
                }
            });
            read.await.unwrap_or(Ok(0))
        }

        async fn write(&self, bytes: &[u8]) -> io::Result<usize> {
            let write = self.run(|io| async move {
                loop {
                    let result = match &*io {
                        PipeIo::Output(_) => return Err(io::ErrorKind::BrokenPipe.into()),
                        PipeIo::Input(pipe) => {
                            pipe.writable().await?;
                            pipe.try_write(bytes)
                        }
                        PipeIo::Both(stream) => {
                            stream.writable().await?;
                            stream.try_write(bytes)
                        }
                    };
                    if !is_retry(&result) {
                        return result;
                    }
                }
            });
            write
                .await
                .unwrap_or_else(|| Err(io::ErrorKind::BrokenPipe.into()))
        }
    }

    fn is_retry(result: &io::Result<usize>) -> bool {
        result.as_ref().is_err_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            )
        })
    }

    impl Socket for HandedPipe {
        fn read<'a>(&'a self, buffer: &'a mut [u8]) -> SocketIo<'a> {
            Box::pin(self.0.read(buffer))
        }

        fn write<'a>(&'a self, bytes: &'a [u8]) -> SocketIo<'a> {
            Box::pin(self.0.write(bytes))
        }

        fn destroy(&self) {
            self.0.destroyed.send_replace(true);
            lock(&self.0.io).take();
        }

        fn resume(&self) {
            let pipe = Arc::clone(&self.0);
            self.0.runtime.spawn(async move {
                let mut buffer = vec![0u8; READ_SIZE];
                while pipe.read(&mut buffer).await.is_ok_and(|count| count > 0) {}
            });
        }
    }

    /// The server's side: starts the helper and talks to it.
    pub struct LinuxLauncherHost;

    struct HelperProcess {
        pid: Option<i64>,
        channel: Arc<Channel>,
        requests: mpsc::UnboundedSender<LauncherSpawnRequest>,
        kills: mpsc::UnboundedSender<String>,
        connected: Arc<AtomicBool>,
    }

    impl Worker for HelperProcess {
        fn pid(&self) -> Option<i64> {
            self.pid
        }

        fn send(&self, request: LauncherSpawnRequest) -> Result<(), String> {
            self.requests
                .send(request)
                .map_err(|error| error.to_string())
        }

        fn connected(&self) -> bool {
            self.connected.load(Ordering::SeqCst)
        }

        fn disconnect(&self) {
            self.connected.store(false, Ordering::SeqCst);
            self.channel.close();
        }

        fn kill(&self, signal: &str) {
            let _ = self.kills.send(signal.to_owned());
        }

        /// A socket never keeps a Rust process alive.
        fn set_channel_referenced(&self, _: bool) {}
    }

    impl LauncherHost for LinuxLauncherHost {
        fn start(&self, command: LaunchCommand, on: OnWorkerMessage) -> Option<Arc<dyn Worker>> {
            let runtime = Handle::try_current().ok()?;
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().ok()?;
            let channel = Arc::new(Channel::new(ours).ok()?);
            let mut child = Command::new(&command.executable_path)
                .args(&command.args)
                .current_dir(&command.cwd)
                .env_clear()
                .envs(&command.env)
                .stdin(Stdio::from(OwnedFd::from(theirs)))
                .stdout(Stdio::null())
                .spawn()
                .ok()?;
            let pid = child.id();
            let connected = Arc::new(AtomicBool::new(true));
            let (requests, mut sending) = mpsc::unbounded_channel::<LauncherSpawnRequest>();
            let (kills, mut killed) = mpsc::unbounded_channel::<String>();

            let writer = Arc::clone(&channel);
            runtime.spawn(async move {
                while let Some(request) = sending.recv().await {
                    let sent = match line_of(&request) {
                        Ok(line) => writer.send(&line, None).await,
                        Err(error) => Err(error),
                    };
                    if sent.is_err() {
                        // The reader then sees the end and reports it.
                        writer.close();
                        return;
                    }
                }
            });

            let (reader, events) = (Arc::clone(&channel), on);
            let still_connected = Arc::clone(&connected);
            runtime.spawn(async move {
                let mut lines = Lines::default();
                let mut fds = VecDeque::new();
                'open: while let Ok(Some(received)) = reader.receive(&mut lines, &mut fds).await {
                    for line in received {
                        let Ok(event) = serde_json::from_slice::<LauncherEvent>(&line) else {
                            break 'open;
                        };
                        let pipe = match &event {
                            LauncherEvent::Stdio { fd, .. } => fds
                                .pop_front()
                                .flatten()
                                .and_then(|pipe| HandedPipe::new(*fd, pipe).ok())
                                .map(|pipe| Arc::new(pipe) as Arc<dyn Socket>),
                            _ => None,
                        };
                        events(WorkerMessage::Message(event, pipe));
                    }
                }
                still_connected.store(false, Ordering::SeqCst);
                reader.close();
                events(WorkerMessage::Closed);
            });

            let exited = Arc::clone(&channel);
            runtime.spawn(async move {
                loop {
                    tokio::select! {
                        _ = child.wait() => break,
                        Some(signal) = killed.recv() => {
                            if let Some(pid) = child.id() {
                                kill(i64::from(pid), &signal);
                            }
                        }
                    }
                }
                // The reader reports the end once it has read what the helper sent before dying:
                // reporting it from here could pass a `pid` still in the socket, and leave that
                // command running.
                exited.close();
            });

            Some(Arc::new(HelperProcess {
                pid: pid.map(i64::from),
                channel,
                requests,
                kills,
                connected,
            }))
        }

        fn kill(&self, pid: i64, signal: &str) -> bool {
            kill(pid, signal)
        }

        fn env(&self) -> HashMap<String, String> {
            std::env::vars_os()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect()
        }

        fn cwd(&self) -> String {
            std::env::current_dir()
                .map_or_else(|_| "/".to_owned(), |cwd| cwd.to_string_lossy().into_owned())
        }
    }

    /// `runProcessLauncher`.
    pub fn run_helper() -> i32 {
        let socket = io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map(std::os::unix::net::UnixStream::from);
        // Only a Unix socket has such an address.
        let Some(socket) = socket.ok().filter(|socket| socket.peer_addr().is_ok()) else {
            eprintln!("{NOT_STARTED_BY_SERVER}");
            return 1;
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        match runtime {
            Ok(runtime) => {
                runtime.block_on(serve(socket));
                0
            }
            Err(error) => {
                eprintln!("{error}");
                1
            }
        }
    }

    type Outgoing = mpsc::UnboundedSender<(LauncherEvent, Option<OwnedFd>)>;
    type Exits = JoinSet<(u64, io::Result<ExitStatus>)>;

    async fn serve(socket: std::os::unix::net::UnixStream) {
        // Group signals target the server; this process exits when the server's channel closes.
        // A child gets the default action back at exec, unlike with an ignored signal.
        let _handled = [
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::hangup(),
        ]
        .map(signal);
        let Ok(channel) = Channel::new(socket) else {
            return;
        };
        let channel = Arc::new(channel);
        let (events, mut sending) = mpsc::unbounded_channel::<(LauncherEvent, Option<OwnedFd>)>();
        let writer = Arc::clone(&channel);
        tokio::spawn(async move {
            while let Some((event, fd)) = sending.recv().await {
                let sent = match line_of(&event) {
                    Ok(line) => writer.send(&line, fd.as_ref()).await,
                    Err(error) => Err(error),
                };
                if sent.is_err() {
                    // Later descriptors would pair up with the wrong events.
                    writer.close();
                    return;
                }
            }
        });

        let mut children: HashMap<u64, i64> = HashMap::new();
        let mut exits = Exits::new();
        let mut lines = Lines::default();
        let mut fds = VecDeque::new();
        let _ = events.send((LauncherEvent::Ready, None));
        'open: loop {
            tokio::select! {
                received = channel.receive(&mut lines, &mut fds) => {
                    let Ok(Some(received)) = received else { break };
                    for line in received {
                        let Ok(request) = SpawnRequest::parse(&line) else { break 'open };
                        spawn(request, &events, &mut children, &mut exits);
                    }
                }
                Some(exited) = exits.join_next() => {
                    let Ok((id, status)) = exited else { continue };
                    children.remove(&id);
                    let _ = events.send((exit_event(id, status), None));
                }
            }
        }
        while let Some(exited) = exits.try_join_next() {
            if let Ok((id, _)) = exited {
                children.remove(&id);
            }
        }
        for pid in children.into_values() {
            if !kill(-pid, "SIGKILL") {
                kill(pid, "SIGKILL");
            }
        }
    }

    fn exit_event(id: u64, status: io::Result<ExitStatus>) -> LauncherEvent {
        let status = status.ok();
        LauncherEvent::Exit {
            id,
            code: status.and_then(|status| status.code()).map(i64::from),
            signal: status.and_then(|status| status.signal()).map(signal_name),
        }
    }

    // Leaves out spawnargs; the server's spawner redacts its own copy.
    fn to_launcher_error(error: &SerializedError) -> LauncherError {
        let text = |key: &str| error.field(key)?.as_str().map(str::to_owned);
        LauncherError {
            message: error.message.clone(),
            code: text("code"),
            errno: error.field("errno").and_then(serde_json::Value::as_i64),
            syscall: text("syscall"),
            path: text("path"),
        }
    }

    fn spawn(
        request: SpawnRequest,
        events: &Outgoing,
        children: &mut HashMap<u64, i64>,
        exits: &mut Exits,
    ) {
        let SpawnRequest {
            id,
            command,
            args,
            options,
        } = request;
        let send = |event, fd| {
            let _ = events.send((event, fd));
        };
        let (mut child, extra) = match launch(&command, &args, &options, pair_extra_fds) {
            Ok(launched) => launched,
            Err(error) => {
                let error = to_launcher_error(&error);
                send(LauncherEvent::Error { id, error }, None);
                return;
            }
        };
        // First, so the server can kill the child if this process dies while handing over its pipes.
        if let Some(pid) = child.id().map(i64::from) {
            children.insert(id, pid);
            send(LauncherEvent::Pid { id, pid }, None);
        }
        let stdio = [
            child.stdin.take().map(|pipe| pipe.into_owned_fd()),
            child.stdout.take().map(|pipe| pipe.into_owned_fd()),
            child.stderr.take().map(|pipe| pipe.into_owned_fd()),
        ];
        let stdio = stdio.into_iter().enumerate();
        let extra = extra
            .into_iter()
            .map(|(fd, stream)| (fd, Some(Ok(OwnedFd::from(stream)))));
        for (fd, pipe) in stdio.chain(extra) {
            // The server fails the spawn when a pipe is missing.
            if let Some(Ok(pipe)) = pipe {
                send(LauncherEvent::Stdio { id, fd }, Some(pipe));
            }
        }
        send(LauncherEvent::Spawn { id }, None);
        exits.spawn(async move { (id, child.wait().await) });
    }

    #[cfg(test)]
    #[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
    mod tests {
        use std::sync::OnceLock;
        use std::time::Duration;

        use super::*;
        use crate::non_blocking_spawner::{CommandOptions, NonBlockingSpawner, StandardCommand};
        use crate::process::node_child_process_spawner::end_left_behind;
        use crate::process::process_launcher::{
            HostedChild, ProcessLauncher, SPAWN_REPLY_TIMEOUT, Spawned, Stdio as Modes, make,
        };

        const HELPER_ENV: &str = "ORTRES_TEST_PROCESS_LAUNCHER";
        const HELPER_TEST: &str = "process::process_launcher_worker::linux::tests::helper_process";

        /// Not a test: the helper, when `TestHost` starts this binary again.
        #[test]
        fn helper_process() {
            if std::env::var_os(HELPER_ENV).is_some() {
                std::process::exit(run_helper());
            }
        }

        /// Sees each message with the helper's pid, and answers what the launcher gets now.
        type Intercept = Arc<dyn Fn(i64, WorkerMessage) -> Vec<WorkerMessage> + Send + Sync>;

        /// The real host, running the helper from this test binary.
        struct TestHost {
            /// `None` when the helper cannot start.
            intercept: Option<Intercept>,
        }

        impl LauncherHost for TestHost {
            fn start(
                &self,
                mut command: LaunchCommand,
                on: OnWorkerMessage,
            ) -> Option<Arc<dyn Worker>> {
                let intercept = self.intercept.clone()?;
                command.env.insert(HELPER_ENV.to_owned(), "1".to_owned());
                // Set before the first message: the test's one thread runs this before the reader.
                let pid = Arc::new(OnceLock::new());
                let helper = Arc::clone(&pid);
                let worker = LinuxLauncherHost.start(
                    command,
                    Arc::new(move |message| {
                        let pid = helper.get().copied().unwrap_or_default();
                        for message in intercept(pid, message) {
                            on(message);
                        }
                    }),
                )?;
                pid.set(worker.pid()?).ok()?;
                Some(worker)
            }
            fn kill(&self, pid: i64, signal: &str) -> bool {
                kill(pid, signal)
            }
            fn env(&self) -> HashMap<String, String> {
                LinuxLauncherHost.env()
            }
            fn cwd(&self) -> String {
                LinuxLauncherHost.cwd()
            }
        }

        fn launcher_with(intercept: Option<Intercept>, reply_timeout: Duration) -> ProcessLauncher {
            // Inactive, so commands reach the launcher as given.
            let hosted = NonBlockingSpawner::make(
                Arc::new(|_| Box::pin(async { Ok(String::new()) })),
                "win32",
                false,
                Arc::new(|_, _| Box::pin(async { Ok(()) })),
            );
            let executable = std::env::current_exe().unwrap();
            make(
                "linux",
                Arc::new(TestHost { intercept }),
                executable.to_str().unwrap().to_owned(),
                ["--exact", HELPER_TEST, "--nocapture"]
                    .map(str::to_owned)
                    .to_vec(),
                hosted,
                reply_timeout,
            )
        }

        fn launcher() -> ProcessLauncher {
            launcher_with(
                Some(Arc::new(|_, message| vec![message])),
                SPAWN_REPLY_TIMEOUT,
            )
        }

        /// No test may hang: nothing here takes anywhere near this long.
        async fn within<T>(test: impl Future<Output = T>) -> T {
            tokio::time::timeout(Duration::from_secs(60), test)
                .await
                .expect("the test timed out")
        }

        fn pipes() -> Modes {
            Modes::All(Some("pipe".to_owned()))
        }

        /// The fallback answers with the parent pid that a child of this process sees.
        async fn spawn(
            launcher: &ProcessLauncher,
            stdio: Modes,
            command: &str,
            args: &[&str],
        ) -> Spawned<i64> {
            let args = args.iter().map(|arg| (*arg).to_owned()).collect();
            let command = StandardCommand::new(command, args, CommandOptions::default());
            let forked = async |command: StandardCommand| {
                let output = Command::new(&command.command)
                    .args(&command.args)
                    .stdin(Stdio::null())
                    .output()
                    .await
                    .unwrap();
                let output = String::from_utf8(output.stdout).unwrap();
                Ok(output.trim().parse::<i64>().unwrap())
            };
            launcher
                .spawn(&command, stdio, Some(true), forked)
                .await
                .unwrap()
        }

        async fn run(launcher: &ProcessLauncher, command: &str, args: &[&str]) -> Arc<HostedChild> {
            match spawn(launcher, pipes(), command, args).await {
                Spawned::Hosted(child) => child,
                Spawned::Fallback(_) => panic!("the helper did not start"),
            }
        }

        async fn read_all(pipe: &dyn Socket) -> String {
            let (mut bytes, mut buffer) = (Vec::new(), vec![0u8; 1024]);
            loop {
                let count = pipe.read(&mut buffer).await.unwrap();
                if count == 0 {
                    return String::from_utf8(bytes).unwrap();
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
        }

        /// One line of output, which its command writes at once.
        async fn read_line(pipe: &dyn Socket) -> String {
            let mut buffer = vec![0u8; 1024];
            let count = pipe.read(&mut buffer).await.unwrap();
            String::from_utf8(buffer[..count].to_vec())
                .unwrap()
                .trim()
                .to_owned()
        }

        async fn output_of(launcher: &ProcessLauncher, command: &str, args: &[&str]) -> String {
            let child = run(launcher, command, args).await;
            child.spawned().await.unwrap();
            let output = read_all(&*child.stdio(1).unwrap()).await;
            assert_eq!(child.exited().await, Ok((Some(0), None)));
            output.trim().to_owned()
        }

        const PARENT_PID: [&str; 2] = ["-c", "echo $PPID"];

        async fn parent_pid(launcher: &ProcessLauncher) -> i64 {
            let pid: i64 = output_of(launcher, "sh", &PARENT_PID)
                .await
                .parse()
                .unwrap();
            // Signalling a fallback's parent would hit the test runner.
            assert_ne!(pid, i64::from(std::process::id()));
            pid
        }

        #[tokio::test]
        async fn launches_commands_from_a_helper_process_instead_of_forking_the_server() {
            within(async {
                let launcher = launcher();
                let helper = parent_pid(&launcher).await;
                assert_eq!(launcher.current_pid(), Some(helper));
            })
            .await;
        }

        #[tokio::test]
        async fn forks_the_server_for_a_command_that_inherits_its_stdio() {
            within(async {
                let launcher = launcher();
                // The helper is there and ready, so only the stdio can send this one elsewhere.
                parent_pid(&launcher).await;
                let stdio = Modes::Each(["inherit", "pipe", "pipe"].map(|m| Some(m.into())).into());
                match spawn(&launcher, stdio, "sh", &PARENT_PID).await {
                    Spawned::Fallback(parent) => {
                        assert_eq!(parent, i64::from(std::process::id()));
                    }
                    Spawned::Hosted(_) => panic!("the helper has no such stdin"),
                }
            })
            .await;
        }

        #[tokio::test]
        async fn runs_commands_natively_when_the_helper_cannot_start() {
            within(async {
                let launcher = launcher_with(None, SPAWN_REPLY_TIMEOUT);
                match spawn(&launcher, pipes(), "sh", &PARENT_PID).await {
                    Spawned::Fallback(parent) => {
                        assert_eq!(parent, i64::from(std::process::id()));
                    }
                    Spawned::Hosted(_) => panic!("there is no helper"),
                }
                assert_eq!(launcher.current_pid(), None);
            })
            .await;
        }

        #[tokio::test]
        async fn reports_a_missing_command() {
            within(async {
                let launcher = launcher();
                let child = run(&launcher, "t3code-missing-command", &[]).await;
                let error = child.spawned().await.unwrap_err();
                assert_eq!(error.code.as_deref(), Some("ENOENT"));
                assert_eq!(error.message, "spawn t3code-missing-command ENOENT");
            })
            .await;
        }

        // Through the native spawner's own way to end a group, which an interrupted run uses.
        #[tokio::test]
        async fn kills_descendants_that_ignore_sigterm() {
            within(async {
                let launcher = launcher();
                // The descendant prints its pid only once it ignores SIGTERM.
                let script = r#"sh -c 'trap "" TERM; echo $$; exec sleep 1000' & wait"#;
                let child = run(&launcher, "sh", &["-c", script]).await;
                child.spawned().await.unwrap();
                let descendant = read_line(&*child.stdio(1).unwrap()).await;
                let status = std::fs::read_to_string(format!("/proc/{descendant}/status")).unwrap();
                let ignored = status
                    .lines()
                    .find_map(|line| line.strip_prefix("SigIgn:"))
                    .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
                    .unwrap();
                assert_ne!(ignored & (1 << 14), 0, "the descendant ignores SIGTERM");

                let leader = child.pid().and_then(|pid| u32::try_from(pid).ok());
                end_left_behind(leader, Duration::from_millis(100)).await;
                assert_eq!(child.exited().await, Ok((None, Some("SIGTERM".to_owned()))));
                // A killed process stays a zombie until reaped, and a PID namespace's init may
                // never reap it.
                loop {
                    let stat = std::fs::read_to_string(format!("/proc/{descendant}/stat"));
                    let state = stat.ok().and_then(|stat| {
                        let (_, fields) = stat.rsplit_once(") ")?;
                        fields.chars().next()
                    });
                    if matches!(state, None | Some('Z' | 'X')) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
        }

        #[tokio::test]
        async fn runs_in_the_servers_directory_and_fails_stdin_a_command_never_reads() {
            within(async {
                let launcher = launcher();
                assert_eq!(
                    output_of(&launcher, "pwd", &[]).await,
                    LinuxLauncherHost.cwd()
                );
                let child = run(&launcher, "true", &[]).await;
                child.spawned().await.unwrap();
                let stdin = child.stdio(0).unwrap();
                let bytes = vec![b'x'; 1024 * 1024];
                while stdin.write(&bytes).await.is_ok() {}
                assert_eq!(child.exited().await, Ok((Some(0), None)));
            })
            .await;
        }

        #[tokio::test]
        async fn rejects_a_nul_byte_in_an_environment_value_without_echoing_the_value() {
            within(async {
                let launcher = launcher();
                let options = CommandOptions {
                    env: Some(HashMap::from([(
                        "T3_TOKEN".to_owned(),
                        Some("secret\0value".to_owned()),
                    )])),
                    ..CommandOptions::default()
                };
                let command = StandardCommand::new("true", Vec::new(), options);
                let spawned = launcher
                    .spawn(&command, pipes(), Some(true), |_| async { Ok(()) })
                    .await;
                let Err(error) = spawned else {
                    panic!("expected a refusal");
                };
                assert_eq!(error.reason_tag(), "BadArgument");
                let error = format!("{error:?}");
                assert!(error.contains("T3_TOKEN"));
                assert!(!error.contains("secret"));
            })
            .await;
        }

        #[tokio::test]
        async fn delivers_output_written_after_the_helper_process_dies() {
            within(async {
                let launcher = launcher();
                let script = r#"d=$(mktemp -d); mkfifo "$d/f"; (cat "$d/f"; rm -r "$d") & echo "$PPID $d/f""#;
                let child = run(&launcher, "sh", &["-c", script]).await;
                child.spawned().await.unwrap();
                let stdout = child.stdio(1).unwrap();
                assert_eq!(child.exited().await, Ok((Some(0), None)));
                let line = read_line(&*stdout).await;
                let (helper, fifo) = line.split_once(' ').unwrap();
                let helper: i64 = helper.parse().unwrap();
                assert_eq!(launcher.current_pid(), Some(helper));
                assert!(kill(helper, "SIGKILL"));
                // A shell of its own: opening the fifo blocks until `cat` has it open.
                let written = Command::new("sh")
                    .args(["-c", r#"echo complete > "$0""#, fifo])
                    .kill_on_drop(true)
                    .status()
                    .await
                    .unwrap();
                assert!(written.success());
                assert_eq!(read_all(&*stdout).await, "complete\n");
            })
            .await;
        }

        // Node's helper waits for each pipe to be acknowledged, so stopping it at the first one
        // holds back the rest. This one does not wait, so the rest is withheld here.
        #[tokio::test]
        async fn kills_a_command_whose_helper_dies_while_handing_over_its_pipes() {
            within(async {
                let directory = tempfile::tempdir().unwrap();
                let fifo = directory.path().join("alive");
                let made = Command::new("mkfifo").arg(&fifo).status().await.unwrap();
                assert!(made.success());
                // Reaches its end once the command, its only writer, is gone.
                let alive = pipe::OpenOptions::new().open_receiver(&fifo).unwrap();
                let read_alive = async || {
                    let mut buffer = [0u8; 64];
                    loop {
                        alive.readable().await.unwrap();
                        let result = alive.try_read(&mut buffer);
                        if !is_retry(&result) {
                            return buffer[..result.unwrap()].to_vec();
                        }
                    }
                };

                let paused = Arc::new(AtomicBool::new(false));
                let handing_over = Arc::new(tokio::sync::Notify::new());
                let reached = Arc::clone(&handing_over);
                let intercept: Intercept = Arc::new(move |helper, message| {
                    let is_pipe = matches!(
                        &message,
                        WorkerMessage::Message(LauncherEvent::Stdio { .. }, _)
                    );
                    if is_pipe && !paused.swap(true, Ordering::SeqCst) {
                        assert!(kill(helper, "SIGSTOP"));
                        reached.notify_one();
                        return vec![message];
                    }
                    let is_closed = matches!(&message, WorkerMessage::Closed);
                    if is_closed || !paused.load(Ordering::SeqCst) {
                        vec![message]
                    } else {
                        Vec::new()
                    }
                });
                let launcher = launcher_with(Some(intercept), SPAWN_REPLY_TIMEOUT);
                let script = r#"exec 3>"$0"; echo ready >&3; exec sleep 1000"#;
                let child = run(&launcher, "sh", &["-c", script, fifo.to_str().unwrap()]).await;
                assert_eq!(read_alive().await, b"ready\n");
                // The command can write that before the server has read a word about it.
                handing_over.notified().await;
                assert!(kill(launcher.current_pid().unwrap(), "SIGKILL"));

                assert_eq!(
                    child.spawned().await.unwrap_err().message,
                    "The process launcher exited."
                );
                assert!(read_alive().await.is_empty());
            })
            .await;
        }

        #[tokio::test]
        async fn fails_a_command_whose_output_pipe_never_arrives() {
            within(async {
                let intercept: Intercept = Arc::new(|_, message| {
                    vec![match message {
                        WorkerMessage::Message(event @ LauncherEvent::Stdio { fd: 1, .. }, _) => {
                            WorkerMessage::Message(event, None)
                        }
                        message => message,
                    }]
                });
                let launcher = launcher_with(Some(intercept), SPAWN_REPLY_TIMEOUT);
                let child = run(&launcher, "echo", &["output"]).await;
                assert_eq!(
                    child.spawned().await.unwrap_err().message,
                    "The process launcher did not hand over the command's pipes."
                );
            })
            .await;
        }

        // The server can read all of a short command's messages at once, before the caller runs.
        #[tokio::test]
        async fn keeps_the_output_of_a_command_that_exits_before_its_caller_runs() {
            within(async {
                let held = Mutex::new(Vec::new());
                let intercept: Intercept = Arc::new(move |_, message| {
                    let mut held = lock(&held);
                    let is_running = matches!(
                        &message,
                        WorkerMessage::Message(
                            LauncherEvent::Pid { .. }
                                | LauncherEvent::Stdio { .. }
                                | LauncherEvent::Spawn { .. },
                            _
                        )
                    );
                    held.push(message);
                    if is_running {
                        Vec::new()
                    } else {
                        std::mem::take(&mut *held)
                    }
                });
                // The launcher hears nothing until the exit, however long that takes.
                let launcher = launcher_with(Some(intercept), Duration::from_secs(3600));
                let first = run(&launcher, "echo", &["first"]).await;
                assert_eq!(first.exited().await, Ok((Some(0), None)));
                // Lets everything the first exit started run.
                assert_eq!(output_of(&launcher, "echo", &["second"]).await, "second");
                assert_eq!(read_all(&*first.stdio(1).unwrap()).await, "first\n");
            })
            .await;
        }

        #[tokio::test]
        async fn replaces_a_helper_that_stops_answering() {
            within(async {
                let intercept: Intercept = Arc::new(|_, message| vec![message]);
                let launcher = launcher_with(Some(intercept), Duration::from_secs(2));
                let helper = parent_pid(&launcher).await;
                assert_eq!(launcher.current_pid(), Some(helper));
                assert!(kill(helper, "SIGSTOP"));
                let child = run(&launcher, "true", &[]).await;
                assert!(child.spawned().await.is_err());
                let replacement = parent_pid(&launcher).await;
                assert_ne!(replacement, helper);
                assert_eq!(launcher.current_pid(), Some(replacement));
            })
            .await;
        }

        // Under load the server reads the helper's replies late; that is not a hung helper.
        #[tokio::test]
        async fn keeps_a_helper_whose_replies_wait_behind_a_busy_server() {
            within(async {
                let blocked = Arc::new(AtomicBool::new(false));
                let was_blocked = Arc::clone(&blocked);
                let intercept: Intercept = Arc::new(move |_, message| {
                    let is_pid = matches!(
                        &message,
                        WorkerMessage::Message(LauncherEvent::Pid { .. }, _)
                    );
                    if is_pid && !blocked.swap(true, Ordering::SeqCst) {
                        // Holds the test's one thread past the reply deadline, as load does.
                        std::thread::sleep(Duration::from_secs(3));
                    }
                    vec![message]
                });
                let launcher = launcher_with(Some(intercept), Duration::from_secs(2));
                let first = parent_pid(&launcher).await;
                let second = parent_pid(&launcher).await;
                assert!(was_blocked.load(Ordering::SeqCst));
                assert_eq!(second, first);
            })
            .await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lines_survive_any_split() {
        let mut lines = Lines::default();
        assert!(lines.push(b"{\"a\"").is_empty());
        assert_eq!(
            lines.push(b":1}\n{}\n{"),
            [b"{\"a\":1}".to_vec(), b"{}".to_vec()]
        );
        assert_eq!(lines.push(b"}\n"), [b"{}".to_vec()]);
        assert!(lines.push(b"").is_empty());
    }

    #[test]
    fn a_request_names_the_mode_of_each_descriptor() {
        let parse = |stdio: Value| {
            let request = json!({
                "type": "spawn", "id": 1, "command": "git", "args": ["status"],
                "options": { "cwd": "/srv", "stdio": stdio },
            });
            SpawnRequest::parse(request.to_string().as_bytes()).unwrap()
        };
        let request = parse(json!("pipe"));
        assert_eq!((request.id, request.command.as_str()), (1, "git"));
        assert_eq!(request.args, ["status"]);
        assert_eq!(request.options["stdio"], json!(["pipe", "pipe", "pipe"]));
        assert_eq!(
            parse(json!(null)).options["stdio"],
            json!([null, null, null])
        );
        assert_eq!(parse(json!(["ignore"])).options["stdio"], json!(["ignore"]));
        assert!(SpawnRequest::parse(b"{}").is_err());
    }
}
