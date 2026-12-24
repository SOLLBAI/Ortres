#![allow(dead_code)]
//! Opens the descriptors the desktop app hands this process: `new NodeNet.Socket({ fd })` for the
//! host channel and `NodeFS.write(fd)` for its control channel in
//! `apps/server/src/resourceMonitor/DesktopHostChannel.ts`.
//!
//! Taking ownership of a raw descriptor needs `unsafe`, so each is duplicated through the kernel,
//! on Windows by `ortres_winfd`.
//! The inherited descriptor stays open until this process exits: dropping the stream does not show
//! the desktop app an end of file.

use std::io;

use tokio::io::{AsyncRead, AsyncWrite};

use super::record_desktop_host_sample_health::DesktopHostDescriptor;

/// `MakeOptions::desktop_host`. Must be called inside a tokio runtime.
pub fn open_desktop_host(
    fd: i64,
) -> io::Result<DesktopHostDescriptor<Box<dyn AsyncRead + Send + Unpin>>> {
    Ok(DesktopHostDescriptor {
        fd,
        stream: platform::readable(fd)?,
    })
}

/// `MakeOptions::desktop_host_control`. Must be called inside a tokio runtime.
pub fn open_desktop_host_control(
    fd: i64,
) -> io::Result<DesktopHostDescriptor<Box<dyn AsyncWrite + Send + Unpin>>> {
    Ok(DesktopHostDescriptor {
        fd,
        stream: platform::writable(fd)?,
    })
}

#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::io;
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::FileTypeExt as _;
    use std::os::unix::net::UnixStream;

    use tokio::io::{AsyncRead, AsyncWrite};
    use tokio::net::unix::pipe;

    enum Channel {
        /// What Node and Electron give a child for a `pipe` descriptor.
        Socket(tokio::net::UnixStream),
        Pipe(OwnedFd),
    }

    /// Duplicates the descriptor on macOS and the BSDs. Linux opens the file behind it instead,
    /// which works for a pipe but not for a socket.
    fn reopen(fd: i64, write: bool) -> io::Result<OwnedFd> {
        File::options()
            .read(!write)
            .write(write)
            .open(format!("/dev/fd/{fd}"))
            .map(OwnedFd::from)
    }

    #[cfg(not(target_os = "linux"))]
    fn duplicate(fd: i64, write: bool) -> io::Result<OwnedFd> {
        reopen(fd, write)
    }

    #[cfg(target_os = "linux")]
    fn duplicate(fd: i64, write: bool) -> io::Result<OwnedFd> {
        use rustix::process::{PidfdFlags, PidfdGetfdFlags, getpid, pidfd_getfd, pidfd_open};

        let target = i32::try_from(fd).map_err(io::Error::other)?;
        pidfd_open(getpid(), PidfdFlags::empty())
            .and_then(|this| pidfd_getfd(this, target, PidfdGetfdFlags::empty()))
            // Kernels before 5.6 and some sandboxes refuse the call.
            .or_else(|error| reopen(fd, write).map_err(|_| error.into()))
    }

    fn open(fd: i64, write: bool) -> io::Result<Channel> {
        let file = File::from(duplicate(fd, write)?);
        let kind = file.metadata()?.file_type();
        if kind.is_socket() {
            let socket = UnixStream::from(OwnedFd::from(file));
            socket.set_nonblocking(true)?;
            return tokio::net::UnixStream::from_std(socket).map(Channel::Socket);
        }
        if kind.is_fifo() {
            return Ok(Channel::Pipe(file.into()));
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("descriptor {fd} is neither a socket nor a pipe"),
        ))
    }

    pub fn readable(fd: i64) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        Ok(match open(fd, false)? {
            Channel::Socket(socket) => Box::new(socket),
            Channel::Pipe(owned) => Box::new(pipe::Receiver::from_owned_fd(owned)?),
        })
    }

    pub fn writable(fd: i64) -> io::Result<Box<dyn AsyncWrite + Send + Unpin>> {
        Ok(match open(fd, true)? {
            Channel::Socket(socket) => Box::new(socket),
            Channel::Pipe(owned) => Box::new(pipe::Sender::from_owned_fd(owned)?),
        })
    }
}

/// Threads, as neither async type of tokio fits. `NamedPipeClient` needs an overlapped handle, and
/// Node gives a child one only for `"overlapped"`, not for the `"pipe"` the desktop app uses.
/// `ChildStdout` reads on tokio's blocking pool, where a read that waits for the desktop app would
/// keep the runtime from shutting down. These threads end with the pipe or the process.
#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::io::{self, Read as _, Write as _};
    use std::pin::Pin;
    use std::task::{Context, Poll, ready};

    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use tokio::sync::{mpsc, oneshot};

    const READ_SIZE: usize = 64 * 1024;

    fn open(fd: i64) -> io::Result<File> {
        let fd = usize::try_from(fd)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        ortres_winfd::take_inherited_pipe(fd).map(File::from)
    }

    fn thread(run: impl FnOnce() + Send + 'static) -> io::Result<()> {
        std::thread::Builder::new()
            .name("ortres-desktop-host".to_owned())
            .spawn(run)
            .map(drop)
    }

    struct Reader {
        chunks: mpsc::Receiver<io::Result<Vec<u8>>>,
        chunk: Vec<u8>,
        taken: usize,
    }

    impl AsyncRead for Reader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.taken == self.chunk.len() {
                let Some(chunk) = ready!(self.chunks.poll_recv(context)) else {
                    return Poll::Ready(Ok(()));
                };
                self.chunk = chunk?;
                self.taken = 0;
            }
            let rest = &self.chunk[self.taken..];
            let count = rest.len().min(buffer.remaining());
            buffer.put_slice(&rest[..count]);
            self.taken += count;
            Poll::Ready(Ok(()))
        }
    }

    pub fn readable(fd: i64) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        let mut pipe = open(fd)?;
        let (send, chunks) = mpsc::channel(1);
        thread(move || {
            let mut buffer = vec![0; READ_SIZE];
            loop {
                let chunk = match pipe.read(&mut buffer) {
                    Ok(0) => return,
                    Ok(count) => Ok(buffer[..count].to_vec()),
                    Err(error) => Err(error),
                };
                let failed = chunk.is_err();
                if send.blocking_send(chunk).is_err() || failed {
                    return;
                }
            }
        })?;
        Ok(Box::new(Reader {
            chunks,
            chunk: Vec::new(),
            taken: 0,
        }))
    }

    type Write = (Vec<u8>, oneshot::Sender<io::Result<()>>);

    /// Accepts one write at a time; its failure shows at the next write or flush.
    struct Writer {
        writes: std::sync::mpsc::Sender<Write>,
        pending: Option<oneshot::Receiver<io::Result<()>>>,
    }

    impl AsyncWrite for Writer {
        fn poll_write(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            ready!(self.as_mut().poll_flush(context))?;
            if bytes.is_empty() {
                return Poll::Ready(Ok(0));
            }
            let (done, pending) = oneshot::channel();
            self.writes
                .send((bytes.to_vec(), done))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            self.pending = Some(pending);
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            let Some(pending) = &mut self.pending else {
                return Poll::Ready(Ok(()));
            };
            let written = ready!(Pin::new(pending).poll(context));
            self.pending = None;
            Poll::Ready(written.unwrap_or_else(|_| Err(io::ErrorKind::BrokenPipe.into())))
        }

        fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.poll_flush(context)
        }
    }

    pub fn writable(fd: i64) -> io::Result<Box<dyn AsyncWrite + Send + Unpin>> {
        let mut pipe = open(fd)?;
        let (writes, requests) = std::sync::mpsc::channel::<Write>();
        thread(move || {
            for (bytes, done) in requests {
                let _ = done.send(pipe.write_all(&bytes));
            }
        })?;
        Ok(Box::new(Writer {
            writes,
            pending: None,
        }))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[cfg(unix)]
    mod unix {
        use std::io::{Read as _, Write as _};
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        use super::*;

        fn number(descriptor: &impl AsRawFd) -> i64 {
            i64::from(descriptor.as_raw_fd())
        }

        #[tokio::test]
        async fn reads_an_inherited_socket_or_pipe_to_its_end() {
            let (mut parent, ours) = UnixStream::pair().unwrap();
            let mut host = open_desktop_host(number(&ours)).unwrap();
            parent.write_all(b"sample\n").unwrap();
            drop(parent);
            let mut read = String::new();
            host.stream.read_to_string(&mut read).await.unwrap();
            assert_eq!((host.fd, read.as_str()), (number(&ours), "sample\n"));

            let (ours, mut parent) = std::io::pipe().unwrap();
            let mut host = open_desktop_host(number(&ours)).unwrap();
            parent.write_all(b"sample\n").unwrap();
            drop(parent);
            read.clear();
            host.stream.read_to_string(&mut read).await.unwrap();
            assert_eq!(read, "sample\n");
        }

        #[tokio::test]
        async fn writes_an_inherited_socket_or_pipe() {
            let mut received = [0; 6];
            let (mut parent, ours) = UnixStream::pair().unwrap();
            let mut control = open_desktop_host_control(number(&ours)).unwrap();
            control.stream.write_all(b"ready\n").await.unwrap();
            parent.read_exact(&mut received).unwrap();
            assert_eq!(&received, b"ready\n");

            let (mut parent, ours) = std::io::pipe().unwrap();
            let mut control = open_desktop_host_control(number(&ours)).unwrap();
            control.stream.write_all(b"again\n").await.unwrap();
            parent.read_exact(&mut received).unwrap();
            assert_eq!(&received, b"again\n");
        }

        #[tokio::test]
        async fn refuses_a_file_and_a_closed_descriptor() {
            let file = tempfile::tempfile().unwrap();
            let refused = open_desktop_host(number(&file)).err().unwrap();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
            assert!(open_desktop_host(i64::from(i32::MAX)).is_err());
        }
    }

    #[cfg(windows)]
    mod windows {
        use std::process::{Command, Stdio};

        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        use super::*;

        const FIXTURE_ENV: &str = "ORTRES_HOST_DESCRIPTOR_FIXTURE";
        const LARGE: usize = 1024 * 1024;

        /// Runs only in the child of the test below: sends descriptor 3 back through 4, then stops
        /// its runtime while a read of 5 still waits for the parent.
        #[test]
        fn inherited_fixture() {
            if std::env::var_os(FIXTURE_ENV).is_none() {
                return;
            }
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let mut host = open_desktop_host(3).unwrap();
                let mut control = open_desktop_host_control(4).unwrap();
                assert_eq!((host.fd, control.fd), (3, 4));
                let mut received = vec![0; LARGE];
                host.stream.read_exact(&mut received).await.unwrap();
                assert_eq!(host.stream.read(&mut [0]).await.unwrap(), 0);
                control.stream.write_all(&received).await.unwrap();
                control.stream.flush().await.unwrap();
                let mut waiting = open_desktop_host(5).unwrap();
                let read = futures::FutureExt::now_or_never(waiting.stream.read_u8());
                assert!(read.is_none());
            });
            drop(runtime);
            std::process::exit(17);
        }

        #[test]
        fn reads_and_writes_the_pipes_a_node_parent_passes() {
            let script = "const { spawn } = require('node:child_process');
                const [exe, test, size, kind] = process.argv.slice(1);
                const stdio = ['ignore', 'inherit', 'inherit', kind, kind, kind];
                const child = spawn(exe, ['--exact', test, '--nocapture'], { stdio });
                const sent = Buffer.alloc(Number(size), 'sample ');
                const received = [];
                child.stdio[4].on('data', (chunk) => received.push(chunk));
                child.stdio[3].end(sent);
                child.on('close', (code) => {
                  process.exitCode = code === 17 && Buffer.concat(received).equals(sent) ? 0 : 1;
                });";
            let module = module_path!().split_once("::").unwrap().1;
            for kind in ["pipe", "overlapped"] {
                let output = Command::new("node")
                    .args(["-e", script, "--"])
                    .arg(std::env::current_exe().unwrap())
                    .args([
                        &format!("{module}::inherited_fixture"),
                        &LARGE.to_string(),
                        kind,
                    ])
                    .env(FIXTURE_ENV, "1")
                    .stdin(Stdio::null())
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{kind}: {output:?}");
            }
        }

        #[test]
        fn refuses_a_descriptor_the_parent_did_not_pass() {
            let kinds = [
                open_desktop_host(200).err().unwrap().kind(),
                open_desktop_host_control(201).err().unwrap().kind(),
                open_desktop_host(-1).err().unwrap().kind(),
            ];
            let missing = io::ErrorKind::NotFound;
            assert_eq!(kinds, [missing, missing, io::ErrorKind::InvalidInput]);
        }
    }
}
