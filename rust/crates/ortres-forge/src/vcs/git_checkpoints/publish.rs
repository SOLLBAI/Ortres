//! Moves the objects of a finished capture into the repository: `publishLfsObjects` and the links of
//! loose objects and packs.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};

use serde_json::{Value, json};

use super::CAPTURE_OPERATION;
use super::file_work::off_thread;

/// How many directories, or Git LFS objects, one capture publishes at the same time.
const PUBLISH_CONCURRENCY: usize = 16;

/// Makes a hard link: the second path is another name of the first.
pub(super) type Link = Arc<dyn Fn(&Path, &Path) -> io::Result<()> + Send + Sync>;

/// A file operation that failed, with the name Node's `FileSystem` has for it.
#[derive(Debug)]
pub(super) struct FileError {
    method: &'static str,
    path: PathBuf,
    cause: io::Error,
}

impl FileError {
    pub fn of(method: &'static str, path: &Path) -> impl FnOnce(io::Error) -> Self {
        move |cause| Self {
            method,
            path: path.to_owned(),
            cause,
        }
    }

    /// `handleErrnoException`'s tag for the cause.
    fn tag(&self) -> &'static str {
        match self.cause.kind() {
            io::ErrorKind::NotFound => "NotFound",
            io::ErrorKind::PermissionDenied => "PermissionDenied",
            io::ErrorKind::AlreadyExists => "AlreadyExists",
            io::ErrorKind::IsADirectory | io::ErrorKind::NotADirectory => "BadResource",
            io::ErrorKind::ResourceBusy => "Busy",
            _ => "Unknown",
        }
    }

    /// `VcsCheckpointStorageError`.
    pub fn storage_error(&self, cwd: &str, stage: &str) -> Value {
        let (tag, method, path) = (self.tag(), self.method, self.path.display());
        json!({
            "_tag": "VcsCheckpointStorageError",
            "operation": CAPTURE_OPERATION,
            "cwd": cwd,
            "stage": stage,
            "cause": {
                "name": "PlatformError",
                "message": format!("{tag}: FileSystem.{method} ({path})"),
                "cause": { "name": "Error", "message": self.cause.to_string() },
            },
        })
    }
}

/// Whether the work should not go on: it failed somewhere, or nobody waits for it any more.
#[derive(Clone, Default)]
pub(super) struct Stop(Arc<AtomicBool>);

impl Stop {
    fn set(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// [`off_thread`] for work that can end early: a drop tells it to stop and then waits for it.
struct Stoppable<F> {
    stop: Stop,
    work: Pin<Box<F>>,
}

impl<F> Drop for Stoppable<F> {
    fn drop(&mut self) {
        self.stop.set();
    }
}

impl<F: Future> Future for Stoppable<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<F::Output> {
        self.work.as_mut().poll(context)
    }
}

async fn stoppable(
    root: &Path,
    work: impl FnOnce(&Stop) -> Result<(), FileError> + Send + 'static,
) -> Result<(), FileError> {
    let stop = Stop::default();
    let work = Box::pin(off_thread({
        let stop = stop.clone();
        move || work(&stop)
    }));
    (Stoppable { stop, work }.await).map_err(FileError::of("publish", root))?
}

/// `Effect.forEach` with a bound: the first failure stops the others and is the answer.
fn for_each<T: Sync>(
    items: &[T],
    stop: &Stop,
    work: impl Fn(&T) -> Result<(), FileError> + Sync,
) -> Result<(), FileError> {
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None);
    let run = || {
        while !stop.is_set() {
            let Some(item) = items.get(next.fetch_add(1, Ordering::Relaxed)) else {
                return;
            };
            if let Err(error) = work(item) {
                stop.set();
                let mut failure = failure.lock().unwrap_or_else(PoisonError::into_inner);
                failure.get_or_insert(error);
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..items.len().min(PUBLISH_CONCURRENCY) {
            // Without the thread the others do its share.
            let _ = std::thread::Builder::new().spawn_scoped(scope, run);
        }
        run();
    });
    let failure = failure.into_inner().unwrap_or_else(PoisonError::into_inner);
    failure.map_or(Ok(()), Err)
}

fn exists(path: &Path) -> Result<bool, FileError> {
    path.try_exists().map_err(FileError::of("access", path))
}

/// The entries of a folder and whether each is a folder itself. A name that is not UTF-8 belongs to
/// no object.
fn read_directory(path: &Path) -> Result<Vec<(String, bool)>, FileError> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path).map_err(FileError::of("readDirectory", path))? {
        let entry = entry.map_err(FileError::of("readDirectory", path))?;
        let is_directory = (entry.file_type())
            .map_err(FileError::of("readDirectory", path))?
            .is_dir();
        if let Ok(name) = entry.file_name().into_string() {
            entries.push((name, is_directory));
        }
    }
    Ok(entries)
}

fn is_hex(name: &str, length: usize) -> bool {
    name.len() == length
        && name
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `/^pack-(?:[0-9a-f]{40}|[0-9a-f]{64})\.pack$/`, without the extension.
fn pack_base(name: &str) -> Option<&str> {
    let base = name.strip_suffix(".pack")?;
    let hash = base.strip_prefix("pack-")?;
    (is_hex(hash, 40) || is_hex(hash, 64)).then_some(base)
}

/// Links every object of the private store into the repository's own. Git has exited by then.
pub(super) async fn publish_objects(
    private_objects: &Path,
    shared_objects: &Path,
    link: Link,
) -> Result<(), FileError> {
    let publication = Publication {
        private_objects: private_objects.to_owned(),
        shared_objects: shared_objects.to_owned(),
        link,
    };
    stoppable(private_objects, move |stop| publication.run(stop)).await
}

struct Publication {
    private_objects: PathBuf,
    shared_objects: PathBuf,
    link: Link,
}

impl Publication {
    fn run(&self, stop: &Stop) -> Result<(), FileError> {
        let directories: Vec<String> = (read_directory(&self.private_objects)?.into_iter())
            .map(|(name, _)| name)
            .filter(|name| name == "pack" || is_hex(name, 2))
            .collect();
        for_each(&directories, stop, |directory| {
            self.publish_directory(directory, stop)
        })
    }

    fn publish_directory(&self, directory: &str, stop: &Stop) -> Result<(), FileError> {
        let source = self.private_objects.join(directory);
        let destination = self.shared_objects.join(directory);
        if !exists(&destination)? {
            make_directory(&source, &destination)?;
        }
        let names: Vec<String> = (read_directory(&source)?.into_iter())
            .map(|(name, _)| name)
            .collect();
        let link = |name: &str| self.link_object(&source.join(name), &destination.join(name));
        if directory != "pack" {
            for name in (names.iter()).filter(|name| is_hex(name, 38) || is_hex(name, 62)) {
                if stop.is_set() {
                    return Ok(());
                }
                link(name)?;
            }
            return Ok(());
        }
        let files: HashSet<&str> = names.iter().map(String::as_str).collect();
        for base in names.iter().filter_map(|name| pack_base(name)) {
            if !files.contains(format!("{base}.idx").as_str()) {
                continue;
            }
            if stop.is_set() {
                return Ok(());
            }
            // Link metadata before the pack so an I/O error cannot strand a large unindexed pack,
            // and do not stop inside this short group. Never roll back shared links: a concurrent
            // writer may already depend on them. Ref publication still happens last.
            for extension in [".keep", ".promisor", ".rev", ".idx", ".pack"] {
                let file = format!("{base}{extension}");
                if files.contains(file.as_str()) {
                    link(&file)?;
                }
            }
        }
        Ok(())
    }

    fn link_object(&self, from: &Path, to: &Path) -> Result<(), FileError> {
        let Err(error) = (self.link)(from, to) else {
            return Ok(());
        };
        match error.kind() {
            io::ErrorKind::AlreadyExists => Ok(()),
            io::ErrorKind::NotFound
            | io::ErrorKind::IsADirectory
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::ResourceBusy => Err(FileError::of("link", from)(error)),
            // Git also falls back to rename without hard links; identical object names are
            // interchangeable. Windows refuses to rename over the read-only object of another
            // writer.
            _ => match exists(to)? {
                true => Ok(()),
                false => match std::fs::rename(from, to) {
                    Err(_) if exists(to)? => Ok(()),
                    renamed => renamed.map_err(FileError::of("rename", from)),
                },
            },
        }
    }
}

/// Makes a folder of the object store with the permissions of `source`, to which Git has already
/// applied `core.sharedRepository`. One that another writer made meanwhile is left as it is.
fn make_directory(source: &Path, destination: &Path) -> Result<(), FileError> {
    match std::fs::create_dir(destination) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        made => made.map_err(FileError::of("makeDirectory", destination))?,
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = (std::fs::metadata(source).map_err(FileError::of("stat", source))?)
            .permissions()
            .mode();
        // chmod bypasses umask.
        let permissions = std::fs::Permissions::from_mode(mode & 0o7777);
        std::fs::set_permissions(destination, permissions)
            .map_err(FileError::of("chmod", destination))?;
    }
    #[cfg(not(unix))]
    let _ = source;
    Ok(())
}

/// The objects a clean filter left in `source`, as `aa/bb/<oid>`. None when no file went through
/// the filter; any other failure must stop the publication.
pub(super) async fn list_lfs_objects(source: &Path) -> Result<Vec<String>, FileError> {
    let folder = source.to_owned();
    (off_thread(move || list_lfs(&folder)).await).map_err(FileError::of("readDirectory", source))?
}

fn list_lfs(source: &Path) -> Result<Vec<String>, FileError> {
    let fanouts = |path: &Path| -> Result<Vec<String>, FileError> {
        Ok((read_directory(path)?.into_iter())
            .filter(|(name, is_directory)| *is_directory && is_hex(name, 2))
            .map(|(name, _)| name)
            .collect())
    };
    let firsts = match fanouts(source) {
        Err(error) if error.cause.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        firsts => firsts?,
    };
    let mut objects = Vec::new();
    for first in firsts {
        for second in fanouts(&source.join(&first))? {
            let folder = format!("{first}/{second}");
            for (name, _) in read_directory(&source.join(&folder))? {
                if is_hex(&name, 64) {
                    objects.push(format!("{folder}/{name}"));
                }
            }
        }
    }
    Ok(objects)
}

/// Moves `objects` of `source` to `storage`, the `objects` folder of the repository's Git LFS.
/// `suffix` makes the names of unfinished copies this capture's own.
pub(super) async fn move_lfs_objects(
    objects: Vec<String>,
    source: &Path,
    storage: PathBuf,
    suffix: String,
) -> Result<(), FileError> {
    let from = source.to_owned();
    stoppable(source, move |stop| {
        for_each(&objects, stop, |object| {
            let to = storage.join(object);
            move_lfs_object(&from.join(object), &to, &suffix)
        })
    })
    .await
}

fn move_lfs_object(from: &Path, to: &Path, suffix: &str) -> Result<(), FileError> {
    if exists(to)? {
        return Ok(());
    }
    if let Some(folder) = to.parent() {
        std::fs::create_dir_all(folder).map_err(FileError::of("makeDirectory", folder))?;
    }
    // Identical oids are interchangeable, so losing a race to another writer is fine. lfs.storage
    // may be on another volume, where only a copy can move the object.
    let Err(error) = std::fs::rename(from, to) else {
        return Ok(());
    };
    if exists(to)? {
        return Ok(());
    }
    let mut partial = to.as_os_str().to_owned();
    partial.push(format!(".{suffix}"));
    let copied = std::fs::copy(from, &partial).and_then(|_| std::fs::rename(&partial, to));
    let _ = std::fs::remove_file(&partial);
    copied.map_err(|_| FileError::of("rename", from)(error))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "publish_tests.rs"]
mod tests;
