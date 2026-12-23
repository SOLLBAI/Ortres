#![allow(dead_code)]

//! Port of `apps/server/src/vcs/CheckoutCloner.ts`.

use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutCloneError {
    pub source: String,
    pub destination: String,
    pub errno: Option<i32>,
    pub cause: Option<String>,
}

impl CheckoutCloneError {
    pub fn message(&self) -> String {
        let errno = self
            .errno
            .map(|errno| format!(" (errno {errno})"))
            .unwrap_or_default();
        format!(
            "Could not clone {} to {}{errno}.",
            self.source, self.destination
        )
    }
}

impl fmt::Display for CheckoutCloneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for CheckoutCloneError {}

type CloneCheckout =
    dyn Fn(String, String) -> BoxFuture<'static, Result<(), CheckoutCloneError>> + Send + Sync;

/// Copies a file or a whole folder copy-on-write in one call, sharing data blocks until either
/// copy changes. The destination must not exist. `None` where the platform has no such call.
pub type CheckoutCloner = Option<Arc<CloneCheckout>>;

/// `clonefile(source, destination, CLONE_NOFOLLOW)`. Without `unsafe` only `fclonefileat` can be
/// called, so the source is opened first: with `O_SYMLINK`, to clone a symlink itself rather than
/// its target, and with `O_NONBLOCK`, so that a FIFO fails instead of waiting for a writer.
#[cfg(target_os = "macos")]
fn clonefile(source: &str, destination: &str) -> rustix::io::Result<()> {
    use rustix::fs::{CWD, CloneFlags, Mode, OFlags, fclonefileat, open};

    // `O_SYMLINK` in macOS's <sys/fcntl.h>; rustix has no name for it.
    let symlink = OFlags::from_bits_retain(0x0020_0000);
    let source = open(
        source,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK | symlink,
        Mode::empty(),
    )?;
    fclonefileat(&source, CWD, destination, CloneFlags::NOFOLLOW)
}

/// macOS `clonefile(2)`, which clones a folder hierarchy in the kernel; elsewhere nothing.
#[cfg(target_os = "macos")]
pub fn layer() -> CheckoutCloner {
    Some(Arc::new(|source, destination| {
        Box::pin(async move {
            let paths = (source.clone(), destination.clone());
            // A large folder takes hundreds of milliseconds; keep it off the async threads.
            let result = tokio::task::spawn_blocking(move || clonefile(&paths.0, &paths.1)).await;
            let (errno, cause) = match result {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(errno)) => (Some(errno.raw_os_error()), None),
                Err(error) => (None, Some(error.to_string())),
            };
            Err(CheckoutCloneError {
                source,
                destination,
                errno,
                cause,
            })
        })
    }))
}

/// macOS `clonefile(2)`, which clones a folder hierarchy in the kernel; elsewhere nothing.
#[cfg(not(target_os = "macos"))]
pub fn layer() -> CheckoutCloner {
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_error_message_names_the_errno_when_there_is_one() {
        let mut error = CheckoutCloneError {
            source: "/src".to_owned(),
            destination: "/dst".to_owned(),
            errno: None,
            cause: Some("no thread".to_owned()),
        };
        assert_eq!(error.message(), "Could not clone /src to /dst.");
        error.errno = Some(17);
        assert_eq!(error.message(), "Could not clone /src to /dst (errno 17).");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn has_no_cloner_outside_macos() {
        assert!(layer().is_none());
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use std::path::Path;

        use super::*;

        async fn clone(source: &Path, destination: &Path) -> Result<(), CheckoutCloneError> {
            let text = |path: &Path| path.to_str().unwrap().to_owned();
            layer().unwrap()(text(source), text(destination)).await
        }

        #[tokio::test]
        async fn clones_a_folder_with_its_contents() {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("source");
            let destination = root.path().join("destination");
            std::fs::create_dir_all(source.join("nested")).unwrap();
            std::fs::write(source.join("nested/file.txt"), "before").unwrap();
            clone(&source, &destination).await.unwrap();
            std::fs::write(source.join("nested/file.txt"), "after").unwrap();
            assert_eq!(
                std::fs::read_to_string(destination.join("nested/file.txt")).unwrap(),
                "before"
            );
        }

        #[tokio::test]
        async fn clones_a_symlink_itself() {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("link");
            let destination = root.path().join("copy");
            std::os::unix::fs::symlink("missing-target", &source).unwrap();
            clone(&source, &destination).await.unwrap();
            assert_eq!(
                std::fs::read_link(&destination).unwrap(),
                Path::new("missing-target")
            );
        }

        #[tokio::test]
        async fn refuses_an_existing_destination() {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("source");
            let destination = root.path().join("destination");
            std::fs::write(&source, "new").unwrap();
            std::fs::write(&destination, "old").unwrap();
            let error = clone(&source, &destination).await.unwrap_err();
            // EEXIST
            assert_eq!(error.errno, Some(17));
            assert_eq!(std::fs::read_to_string(&destination).unwrap(), "old");
        }
    }
}
