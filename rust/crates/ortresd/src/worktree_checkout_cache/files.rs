//! The cache's file system work. Call these off the runtime's thread when the folder is large.

use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::changes::{fold_case, parent_directories};
use super::index_stat::{IndexEntryStat, Kind, parse_index, restat_index};

#[cfg(unix)]
fn stat_entry(path: &Path) -> io::Result<IndexEntryStat> {
    Ok(super::index_stat::index_entry_stat(&fs::symlink_metadata(
        path,
    )?))
}

#[cfg(not(unix))]
fn stat_entry(_path: &Path) -> io::Result<IndexEntryStat> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
fn mtime_nanoseconds(path: &Path) -> io::Result<i128> {
    use std::os::unix::fs::MetadataExt;

    let stat = fs::symlink_metadata(path)?;
    Ok(i128::from(stat.mtime()) * 1_000_000_000 + i128::from(stat.mtime_nsec()))
}

#[cfg(not(unix))]
fn mtime_nanoseconds(_path: &Path) -> io::Result<i128> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether a clone from `left` to `right` stays within one volume.
#[cfg(unix)]
pub(super) fn same_volume(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    matches!((fs::metadata(left), fs::metadata(right)), (Ok(left), Ok(right)) if left.dev() == right.dev())
}

#[cfg(not(unix))]
pub(super) fn same_volume(_left: &Path, _right: &Path) -> bool {
    false
}

pub(super) fn names(directory: &Path) -> io::Result<Vec<String>> {
    fs::read_dir(directory)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect()
}

/// How many entries the header of a Git index names.
pub(super) fn index_entry_count(index: &Path) -> Option<usize> {
    let mut header = [0; 12];
    File::open(index).ok()?.read_exact(&mut header).ok()?;
    let [.., a, b, c, d] = header;
    usize::try_from(u32::from_be_bytes([a, b, c, d])).ok()
}

pub(super) fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

fn set_times(path: &Path, time: SystemTime) -> io::Result<()> {
    let times = FileTimes::new().set_accessed(time).set_modified(time);
    File::open(path)?.set_times(times)
}

pub(super) fn touch(path: &Path) {
    let _ = set_times(path, SystemTime::now());
}

fn remove_any(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Renamed first so nothing clones a half-deleted checkout; deleting a large one takes seconds.
pub(super) fn discard(target: &Path) {
    let mut trashed = target.as_os_str().to_owned();
    trashed.push(format!(".trash-{}", uuid::Uuid::new_v4()));
    if fs::rename(target, &trashed).is_ok() {
        let _ = remove_any(Path::new(&trashed));
    }
}

pub(super) fn remove_if_abandoned(target: &Path, max_age: Duration) {
    if fs::metadata(target).is_err() {
        return;
    }
    let modified = modified(target).unwrap_or(SystemTime::UNIX_EPOCH);
    let age = SystemTime::now().duration_since(modified);
    if age.is_ok_and(|age| age > max_age) {
        let _ = remove_any(target);
    }
}

/// What [`restate`] read.
pub(super) struct Restated {
    pub paths: Vec<String>,
    pub stats: Vec<Option<IndexEntryStat>>,
}

/// Writes `target` from the index at `source` with stat data from the files under `root`. `None`
/// when the index or the files cannot be trusted.
pub(super) fn restate(
    source: &Path,
    target: &Path,
    root: &Path,
    verify: bool,
) -> Result<Option<Restated>, String> {
    let bytes = fs::read(source)
        .map_err(|error| format!("could not read {}: {error}", source.display()))?;
    let Some(parsed) = parse_index(bytes) else {
        return Ok(None);
    };
    let stats = parsed
        .entries
        .iter()
        .map(|entry| match stat_entry(&root.join(&entry.path)) {
            Ok(stat) => Ok(Some(stat)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("could not stat {}: {error}", root.display())),
        })
        .collect::<Result<Vec<_>, String>>()?;
    let Some(restated) = restat_index(&parsed, &stats, verify) else {
        return Ok(None);
    };
    let mut temporary = target.as_os_str().to_owned();
    temporary.push(format!(".t3-{}", uuid::Uuid::new_v4()));
    fs::write(&temporary, restated)
        .and_then(|()| fs::rename(&temporary, target))
        .map_err(|error| format!("could not write {}: {error}", target.display()))?;
    let paths = parsed.entries.into_iter().map(|entry| entry.path).collect();
    Ok(Some(Restated { paths, stats }))
}

fn folder_time(root: &Path, directory: &str) -> String {
    let path = if directory.is_empty() {
        root.to_path_buf()
    } else {
        root.join(directory)
    };
    mtime_nanoseconds(&path).map_or_else(|_| "missing".to_owned(), |time| time.to_string())
}

/// Adding or removing a file changes its folder's mtime, so this catches files the index lacks.
pub(super) fn record_directories(
    entry_directory: &Path,
    recorded: &Restated,
) -> Result<(), String> {
    let mut directories = parent_directories(recorded.paths.iter().map(String::as_str));
    for (path, stat) in recorded.paths.iter().zip(&recorded.stats) {
        if stat.is_some_and(|stat| stat.kind == Kind::Directory) {
            directories.insert(path.clone());
        }
    }
    // Folders whose names differ only in case share one spelling on disk, which depends on history.
    let folded: HashSet<String> = directories.iter().map(|name| fold_case(name)).collect();
    if folded.len() != directories.len() {
        return Err("folder names differ only in case".to_owned());
    }
    // Backdated, so any later change moves the time even on a filesystem with a coarse clock.
    let root = entry_directory.join("files");
    let backdated = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for directory in &directories {
        set_times(&root.join(directory), backdated)
            .map_err(|error| format!("could not backdate cached folders: {error}"))?;
    }
    let times: String = directories
        .iter()
        .map(|directory| format!("{}\0{directory}\0", folder_time(&root, directory)))
        .collect();
    fs::write(entry_directory.join("directories"), times)
        .map_err(|error| format!("could not record cached folders: {error}"))
}

pub(super) fn directories_unchanged(entry_directory: &Path) -> bool {
    let Ok(recorded) = fs::read(entry_directory.join("directories")) else {
        return false;
    };
    let recorded = String::from_utf8_lossy(&recorded);
    let mut fields: Vec<&str> = recorded.split('\0').collect();
    fields.pop();
    let root = entry_directory.join("files");
    fields.len() >= 2
        && fields
            .chunks(2)
            .all(|pair| matches!(pair, [time, directory] if folder_time(&root, directory) == *time))
}
