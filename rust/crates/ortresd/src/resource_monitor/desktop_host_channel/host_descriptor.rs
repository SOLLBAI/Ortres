#![allow(dead_code)]
//! Opens the descriptors the desktop app hands this process: `new NodeNet.Socket({ fd })` for the
//! host channel and `NodeFS.write(fd)` for its control channel in
//! `apps/server/src/resourceMonitor/DesktopHostChannel.ts`.
//!
//! Taking ownership of a raw descriptor needs `unsafe`, so each is duplicated through the kernel.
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

/// A Windows child finds descriptors from 3 up in a table only the C runtime reads, and turning
/// one into a handle (`_get_osfhandle`) is an `unsafe` call.
#[cfg(not(unix))]
mod platform {
    use std::io;

    use tokio::io::{AsyncRead, AsyncWrite};

    fn unsupported<T>(fd: i64) -> io::Result<T> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("descriptor {fd} cannot be opened on this platform"),
        ))
    }

    pub fn readable(fd: i64) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        unsupported(fd)
    }

    pub fn writable(fd: i64) -> io::Result<Box<dyn AsyncWrite + Send + Unpin>> {
        unsupported(fd)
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

    #[cfg(not(unix))]
    #[test]
    fn reports_descriptors_as_unsupported() {
        let kinds = [
            open_desktop_host(4).err().unwrap().kind(),
            open_desktop_host_control(5).err().unwrap().kind(),
        ];
        assert_eq!(kinds, [io::ErrorKind::Unsupported; 2]);
    }
}
