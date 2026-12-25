//! fff walks a folder, reads every file for a content index, and only then watches it,
//! without looking again, so a change made meanwhile is never listed. Once the watch is on,
//! this lists the indexed folders once more and gives the picker what differs. That costs a
//! listing per folder, and on Unix a stat per file of a content index: no second walk, git
//! status or content index build.

use super::{Entry, IgnoreFileDecider, Index, Kind, SCAN_POLL, check_ignore, join_entry_path};
use crate::ignore_patterns::IgnoreDecision;
use fff_search::SharedFilePicker;
use fff_search::SharedFrecency;
use fff_search::constants::MAX_OVERFLOW_FILES;
use fff_search::file_picker::FilePicker;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Files handed over under one write lock, so that searches get in between.
const APPLY_BATCH: usize = 256;
const WALK_WAIT: Duration = Duration::from_secs(1);
/// How long after the walk a watcher may take to start before it is taken to have failed, which
/// fff does not report.
const WATCH_START_LIMIT: Duration = Duration::from_secs(10 * 60);

/// fff-search 0.11.0's `IGNORED_DIRS`, which its walk skips outside a repository.
const SKIPPED_FOLDERS: &[&str] = &[
    "node_modules",
    "__pycache__",
    "venv",
    ".venv",
    "target/debug",
    "target/release",
    "target/rust-analyzer",
    "target/criterion",
    "go/pkg/mod",
    ".cargo/registry",
    ".rustup/toolchains",
    ".gradle/caches",
    ".m2/repository",
    ".npm/_cacache",
    ".pub-cache",
    #[cfg(not(target_os = "windows"))]
    ".local/state",
    #[cfg(target_os = "macos")]
    "Library/Application Support",
    #[cfg(target_os = "macos")]
    "Library/Caches",
    #[cfg(target_os = "macos")]
    "Library/Containers",
    #[cfg(target_os = "macos")]
    "Library/Group Containers",
    #[cfg(target_os = "macos")]
    "Library/pnpm",
    #[cfg(target_os = "macos")]
    "Library/Metadata",
    #[cfg(target_os = "macos")]
    "Library/Developer/CoreSimulator",
    #[cfg(target_os = "macos")]
    "Library/Android",
    #[cfg(target_os = "macos")]
    "Library/Logs",
    #[cfg(target_os = "macos")]
    "Library/Daemon Containers",
    #[cfg(target_os = "macos")]
    "Library/Trial",
    #[cfg(target_os = "macos")]
    "Library/Preferences",
    #[cfg(target_os = "macos")]
    "Library/Messages",
    #[cfg(target_os = "macos")]
    "Library/IdentityServices",
    #[cfg(target_os = "windows")]
    "bin/Debug",
    #[cfg(target_os = "windows")]
    "bin/Release",
    #[cfg(target_os = "windows")]
    "Program Files",
    #[cfg(target_os = "windows")]
    "Program Files (x86)",
    #[cfg(target_os = "windows")]
    "AppData/Local",
    #[cfg(target_os = "windows")]
    "AppData/Roaming",
];

pub(super) async fn catch_up(
    index: Weak<Index>,
    walked_since: SystemTime,
    done: tokio::sync::watch::Sender<bool>,
) {
    if !watching(&index).await {
        return;
    }
    let Some(index) = index.upgrade() else {
        return;
    };
    // A file written again within the second of the walk can keep its size and time.
    let since = walked_since
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    if compare(&index, since).await == Some(true) && walk_once(&index.picker).await {
        // fff drops what its watcher reports during a walk, so compare what the walk left.
        compare(&index, since).await;
    }
    index.watch.link_scan_stale.store(true, Ordering::SeqCst);
    index.watch.ignored_changed.notify_one();
    done.send_replace(true);
}

/// Waits for fff's watch, however long the walk before it takes. False when the index is
/// released first. A picker made without a watch has nothing to wait for.
async fn watching(index: &Weak<Index>) -> bool {
    let Some(picker) = index.upgrade().map(|index| index.picker.clone()) else {
        return false;
    };
    let state = tokio::task::spawn_blocking(move || {
        let guard = picker.read().ok()?;
        let picker = guard.as_ref()?;
        Some((picker.has_watcher(), picker.watcher_signal()))
    })
    .await;
    let Ok(Some((watches, ready))) = state else {
        return false;
    };
    let mut pause = SCAN_POLL;
    let mut after_walk = Duration::ZERO;
    // Past the limit, what changed so far is still listed.
    while watches && !ready.load(Ordering::Acquire) && after_walk < WATCH_START_LIMIT {
        let Some(picker) = index.upgrade().map(|index| index.picker.clone()) else {
            return false;
        };
        tokio::time::sleep(pause).await;
        let walked =
            tokio::task::spawn_blocking(move || picker.wait_for_indexing_complete(Duration::ZERO));
        if walked.await.unwrap_or(false) {
            after_walk += pause;
        }
        pause = (pause * 2).min(WALK_WAIT);
    }
    match index.upgrade() {
        Some(index) => {
            if watches {
                index.ensure_watching().await;
            }
            true
        }
        None => false,
    }
}

/// What the picker lists, by path relative to its folder.
struct Indexed {
    base: PathBuf,
    repository: bool,
    watched: bool,
    /// Whether a change inside a file matters, which it does to a content index.
    contents: bool,
    /// Size and modification time in seconds, as fff recorded them.
    files: HashMap<String, (u64, u64)>,
    folders: HashSet<String>,
}

fn indexed(picker: &SharedFilePicker) -> Option<Indexed> {
    let guard = picker.read().ok()?;
    let picker: &FilePicker = guard.as_ref()?;
    let files = picker
        .get_files()
        .iter()
        .filter(|file| !file.is_deleted())
        .map(|file| (file.relative_path(picker), (file.size, file.modified)))
        .collect();
    let mut folders: HashSet<String> = picker
        .get_dirs()
        .iter()
        .filter(|folder| !folder.is_deleted())
        .map(|folder| {
            folder
                .relative_path(picker)
                .trim_end_matches('/')
                .to_string()
        })
        .collect();
    folders.insert(String::new());
    Some(Indexed {
        base: picker.base_path().to_path_buf(),
        repository: picker.has_git_repo(),
        watched: picker.has_watcher(),
        contents: picker.has_content_indexing(),
        files,
        folders,
    })
}

fn absolute(base: &Path, relative: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(relative.split('/').filter(|part| !part.is_empty()));
    path
}

#[derive(Default)]
struct Listing {
    changed: Vec<String>,
    /// Entries the picker does not list, with what `.ignore` says of each.
    unlisted: Vec<(Entry, Option<IgnoreDecision>)>,
    gone: Vec<String>,
}

/// One comparison of the picker with the disk.
struct Comparison {
    indexed: Indexed,
    decider: IgnoreFileDecider,
    /// Folders below the root that are repositories of their own.
    repositories: HashSet<String>,
}

impl Comparison {
    /// Lists `folders`, taking every file it meets off `indexed.files`.
    fn list(&mut self, folders: &[String], since: u64) -> Listing {
        let mut listing = Listing::default();
        let mut replaced: Vec<String> = Vec::new();
        for folder in folders {
            // Parents come first, so a folder behind one that is gone is skipped with it.
            if replaced.iter().any(|parent| is_inside(folder, parent)) {
                continue;
            }
            let path = absolute(&self.indexed.base, folder);
            // A link or junction in a folder's place is not read through: the walk would not.
            if !folder.is_empty() && path.symlink_metadata().is_ok_and(|found| !found.is_dir()) {
                listing.gone.push(folder.clone());
                replaced.push(folder.clone());
                continue;
            }
            let entries = match std::fs::read_dir(path) {
                Ok(entries) => entries,
                Err(error) => {
                    use std::io::ErrorKind::{NotADirectory, NotFound};
                    if matches!(error.kind(), NotFound | NotADirectory) {
                        listing.gone.push(folder.clone());
                    }
                    continue;
                }
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    if !folder.is_empty() {
                        self.repositories.insert(folder.clone());
                    }
                    continue;
                }
                // The walk follows no link and lists none.
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if !(kind.is_file() || kind.is_dir()) {
                    continue;
                }
                let path = join_entry_path(folder, &name);
                if kind.is_file() {
                    if let Some(recorded) = self.indexed.files.remove(&path) {
                        if self.indexed.contents && differs(&entry, recorded, since) {
                            listing.changed.push(path);
                        }
                        continue;
                    }
                } else if self.indexed.folders.contains(&path) {
                    continue;
                }
                if !self.indexed.repository
                    && (is_hidden(&entry, &name) || (kind.is_dir() && is_skipped(&path)))
                {
                    continue;
                }
                let decision = self.decider.decide(&path, kind.is_dir());
                if decision != Some(IgnoreDecision::Ignored) {
                    let kind = if kind.is_dir() {
                        Kind::Directory
                    } else {
                        Kind::File
                    };
                    listing.unlisted.push((Entry { path, kind }, decision));
                }
            }
        }
        listing
    }

    /// The repository whose rules cover `path`, if it is in one.
    fn repository_of(&self, path: &str) -> Option<String> {
        path.rmatch_indices('/')
            .map(|(end, _)| &path[..end])
            .find(|folder| self.repositories.contains(*folder))
            .map(str::to_string)
            .or_else(|| self.indexed.repository.then(String::new))
    }

    /// The unlisted entries the walk would have listed.
    async fn unignored(
        &self,
        index: &Index,
        unlisted: Vec<(Entry, Option<IgnoreDecision>)>,
    ) -> Vec<Entry> {
        let mut kept = Vec::new();
        let mut undecided: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
        for (entry, decision) in unlisted {
            match self.repository_of(&entry.path) {
                Some(repository) if decision.is_none() => {
                    undecided.entry(repository).or_default().push(entry);
                }
                _ => kept.push(entry),
            }
        }
        for (repository, entries) in undecided {
            // When git cannot answer, none is added: a new file left out is a small fault, a
            // listed secret a serious one.
            let Some(ignored) = check_ignore(&index.git, &index.cwd, &repository, &entries).await
            else {
                continue;
            };
            let ignored: HashSet<String> = ignored.into_iter().collect();
            kept.extend(
                entries
                    .into_iter()
                    .filter(|entry| !ignored.contains(&entry.path)),
            );
        }
        kept
    }
}

fn is_inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn differs(entry: &std::fs::DirEntry, recorded: (u64, u64), since: u64) -> bool {
    let Ok(metadata) = entry.metadata() else {
        return true;
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_secs());
    (metadata.len(), modified) != recorded || modified >= since
}

/// What the walk skips as hidden.
fn is_hidden(entry: &std::fs::DirEntry, name: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        if entry
            .metadata()
            .is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
        {
            return true;
        }
    }
    #[cfg(not(windows))]
    let _ = entry;
    name.starts_with('.')
}

fn is_skipped(folder: &str) -> bool {
    SKIPPED_FOLDERS.iter().any(|skipped| {
        folder
            .strip_suffix(skipped)
            .is_some_and(|parent| parent.is_empty() || parent.ends_with('/'))
    })
}

/// Gives the picker what differs from disk. `Some(true)` when only a walk can finish the
/// job: more new files than fff takes between walks, or on Linux new folders, which its
/// watcher covers only after one.
async fn compare(index: &Index, since: u64) -> Option<bool> {
    let picker = index.picker.clone();
    let cwd = index.cwd.clone();
    let mut comparison = tokio::task::spawn_blocking(move || {
        Some(Comparison {
            indexed: indexed(&picker)?,
            decider: IgnoreFileDecider::new(&cwd),
            repositories: HashSet::new(),
        })
    })
    .await
    .ok()??;
    let mut folders: Vec<String> = comparison.indexed.folders.iter().cloned().collect();
    // Parents first, so that a nested repository is known before what it holds.
    folders.sort_unstable();
    let mut present = Vec::new();
    let mut gone = Vec::new();
    let mut new_files = 0;
    let mut new_folders = false;
    while !folders.is_empty() && new_files <= MAX_OVERFLOW_FILES {
        let listed;
        (comparison, listed) = tokio::task::spawn_blocking(move || {
            let listed = comparison.list(&folders, since);
            (comparison, listed)
        })
        .await
        .ok()?;
        present.extend(listed.changed);
        gone.extend(listed.gone);
        folders = Vec::new();
        for entry in comparison.unignored(index, listed.unlisted).await {
            if entry.kind == Kind::Directory {
                new_folders = true;
                folders.push(entry.path);
            } else {
                new_files += 1;
                present.push(entry.path);
            }
        }
    }
    // What no listing met: gone, or in a folder that could not be read. Disk decides.
    let unmet: Vec<String> = comparison.indexed.files.keys().cloned().collect();
    let base = comparison.indexed.base.clone();
    let picker = index.picker.clone();
    let full = tokio::task::spawn_blocking(move || apply(&picker, &base, &present, unmet, gone))
        .await
        .ok()??;
    let unwatched_folders = cfg!(target_os = "linux") && comparison.indexed.watched && new_folders;
    Some(full || new_files > MAX_OVERFLOW_FILES || unwatched_folders)
}

/// `Some(true)` when the picker has no room for a new file.
fn apply(
    picker: &SharedFilePicker,
    base: &Path,
    present: &[String],
    unmet: Vec<String>,
    mut gone: Vec<String>,
) -> Option<bool> {
    // Sorted, a folder comes before the folders in it, which go with it.
    gone.sort_unstable();
    let mut removed: Option<String> = None;
    for folder in gone {
        let inside = removed
            .as_ref()
            .is_some_and(|removed| is_inside(&folder, removed));
        let path = absolute(base, &folder);
        if !inside && !path.symlink_metadata().is_ok_and(|found| found.is_dir()) {
            picker
                .write()
                .ok()?
                .as_mut()?
                .remove_all_files_in_dir(&path);
            removed = Some(folder);
        }
    }
    for batch in unmet.chunks(APPLY_BATCH) {
        let mut guard = picker.write().ok()?;
        let picker = guard.as_mut()?;
        for file in batch {
            let path = absolute(base, file);
            if !path.symlink_metadata().is_ok_and(|found| found.is_file()) {
                picker.remove_file_by_path(&path);
            }
        }
    }
    let mut full = false;
    for batch in present.chunks(APPLY_BATCH) {
        let mut guard = picker.write().ok()?;
        let picker = guard.as_mut()?;
        for file in batch {
            let path = absolute(base, file);
            // fff adds a path without looking whether it is there. A removal the watcher reports
            // needs this lock, so it comes after what is added here.
            if !path.symlink_metadata().is_ok_and(|found| found.is_file()) {
                picker.remove_file_by_path(&path);
                continue;
            }
            // fff's watcher stops here too: past its reserve, fff cannot take another file.
            if picker.get_overflow_files().len() >= MAX_OVERFLOW_FILES
                && picker.get_file_by_path(&path).is_none()
            {
                full = true;
                continue;
            }
            full |= picker.handle_create_or_modify(&path).is_none();
        }
    }
    Some(full)
}

/// Waits until fff has walked, and read the files for a content index.
async fn settled(picker: &SharedFilePicker) -> bool {
    loop {
        let picker = picker.clone();
        let waited =
            tokio::task::spawn_blocking(move || picker.wait_for_indexing_complete(WALK_WAIT));
        match waited.await {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => return false,
        }
    }
}

async fn walk_once(picker: &SharedFilePicker) -> bool {
    // A walk asked for during another one only queues, and the wait would miss it.
    if !settled(picker).await {
        return false;
    }
    let walking = picker.clone();
    let asked = tokio::task::spawn_blocking(move || {
        walking
            .trigger_full_rescan_async(&SharedFrecency::default())
            .is_ok()
    })
    .await;
    asked.unwrap_or(false) && settled(picker).await
}

#[cfg(test)]
#[path = "catch_up_tests.rs"]
mod tests;
