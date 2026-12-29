//! The `FileSystem` the runtime reads and writes definition files with.

use std::io;
use std::path::Path;

use futures::StreamExt;
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream};
use notify::{RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::nested_defect::file_system_text;

/// A save or a removal shows its error as Node words it.
fn worded(method: &str, syscall: &str, path: &Path, error: &io::Error) -> io::Error {
    let path = path.to_string_lossy();
    io::Error::new(
        error.kind(),
        file_system_text(method, syscall, &path, error),
    )
}

pub trait WorkflowFiles: Send + Sync {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<bool>>;
    /// Every name in the folder, in no order.
    fn read_directory<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<Vec<String>>>;
    fn read_file_string<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<String>>;
    fn write_file_string<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> BoxFuture<'a, io::Result<()>>;
    fn remove<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>>;
    fn make_directory<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>>;
    /// An item for every change in the folder, from this call on.
    fn watch(&self, path: &Path) -> Result<BoxStream<'static, ()>, String>;
}

pub struct DiskFiles;

impl WorkflowFiles for DiskFiles {
    fn exists<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<bool>> {
        tokio::fs::try_exists(path).boxed()
    }

    fn read_directory<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<Vec<String>>> {
        async move {
            let mut entries = tokio::fs::read_dir(path).await?;
            let mut names = Vec::new();
            while let Some(entry) = entries.next_entry().await? {
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
            Ok(names)
        }
        .boxed()
    }

    fn read_file_string<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<String>> {
        async move {
            let bytes = tokio::fs::read(path).await?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }
        .boxed()
    }

    fn write_file_string<'a>(
        &'a self,
        path: &'a Path,
        content: &'a str,
    ) -> BoxFuture<'a, io::Result<()>> {
        async move {
            let written = tokio::fs::write(path, content).await;
            written.map_err(|error| worded("writeFileString", "open", path, &error))
        }
        .boxed()
    }

    fn remove<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        async move {
            tokio::fs::remove_file(path).await.map_err(|error| {
                // Node looks at the file before it takes it away, so that call is what misses it.
                let syscall = match error.kind() {
                    io::ErrorKind::NotFound => "lstat",
                    _ => "unlink",
                };
                worded("remove", syscall, path, &error)
            })
        }
        .boxed()
    }

    fn make_directory<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, io::Result<()>> {
        tokio::fs::create_dir_all(path).boxed()
    }

    fn watch(&self, path: &Path) -> Result<BoxStream<'static, ()>, String> {
        let (changed, changes) = mpsc::unbounded_channel();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // Linux also tells of reads, and a reload reads every file.
                if event.is_ok_and(|event| !event.kind.is_access()) {
                    let _ = changed.send(());
                }
            })
            .map_err(|error| error.to_string())?;
        watcher
            .watch(path, RecursiveMode::NonRecursive)
            .map_err(|error| error.to_string())?;
        Ok(
            stream::unfold((changes, watcher), |(mut changes, watcher)| async move {
                changes.recv().await.map(|()| ((), (changes, watcher)))
            })
            .boxed(),
        )
    }
}
