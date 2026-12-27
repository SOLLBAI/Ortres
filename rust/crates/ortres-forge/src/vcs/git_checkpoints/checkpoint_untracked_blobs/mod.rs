//! `checkpointUntrackedBlobs.ts`: lets a checkpoint capture skip rehashing untracked
//! files that have not changed since the last capture of the same workspace.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::FileTimes;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, UNIX_EPOCH};

use indexmap::IndexMap;

use super::file_work::off_thread;
use super::repository::INDEX_CONFIG;
use super::run::Run;
use super::{CAPTURE_OPERATION, GitCheckpoints};

/// An untracked file's blob from the last capture, with everything that decided its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrackedBlob {
    pub path: String,
    pub mode: String,
    pub oid: String,
    pub size: u64,
    pub stat: String,
    pub attributes: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub top_level: String,
    pub head: String,
    pub config: String,
    pub blobs: Vec<UntrackedBlob>,
    /// Files hashed without a reading of their conversion state from before staging.
    pub pending: Vec<String>,
}

/// The conversion state read before staging; a blob is remembered only if it reads the same after.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversionState {
    pub config: String,
    pub attributes: HashMap<String, Option<String>>,
}

/// The return value of `reuse` (and `NOTHING` in TypeScript).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Nothing {
    pub reused: Vec<UntrackedBlob>,
    pub before: Option<ConversionState>,
}

pub const NOTHING: Nothing = Nothing {
    reused: Vec::new(),
    before: None,
};

/// Every attribute convert_to_git reads; a blob is reused only while all of them are unchanged.
pub const CONVERSION_ATTRIBUTES: &[&str] = &[
    "text",
    "eol",
    "crlf",
    "ident",
    "working-tree-encoding",
    "filter",
];
pub const MAX_BLOBS: usize = 20_000;
/// Below this, hashing the files costs less than the Git processes that check them.
pub const MIN_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
/// A capture that staged faster than this and reused nothing has nothing worth another Git process.
pub const MIN_STAGING_MS: i64 = 100;
/// A file must have been left alone for this long before the capture, so an edit that lands
/// while Git hashes it cannot hide inside one timestamp tick (two seconds on FAT).
pub const SETTLED_MS: i64 = 3_000;
pub const MAX_WORKSPACES: usize = 64;
pub const LIST_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `ReuseInput`: the inline input object of `reuse`.
pub struct ReuseInput<'a> {
    pub cwd: &'a str,
    pub top_level: &'a str,
    pub head: &'a str,
    pub env: &'a [(String, String)],
}

/// `RememberInput`: the inline input object of `remember`.
pub struct RememberInput<'a> {
    pub cwd: &'a str,
    pub top_level: &'a str,
    pub head: &'a str,
    pub tree: &'a str,
    pub env: &'a [(String, String)],
    pub started_at: i64,
    pub staging_ms: i64,
    pub reused: &'a [UntrackedBlob],
    pub before: Option<&'a ConversionState>,
}

struct Lstat {
    stat: String,
    size: u64,
    changed_ns: i128,
    regular: bool,
}

fn env_get<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn last_slash_before(path: &str, from: isize) -> isize {
    if from < 0 {
        return -1;
    }
    let bytes = path.as_bytes();
    let mut index = (from as usize).min(bytes.len().saturating_sub(1));
    loop {
        if bytes.get(index) == Some(&b'/') {
            return index as isize;
        }
        if index == 0 {
            return -1;
        }
        index -= 1;
    }
}

#[cfg(unix)]
fn lstat(path: &str) -> Option<Lstat> {
    use std::os::unix::fs::MetadataExt as _;

    let metadata = std::fs::symlink_metadata(path).ok()?;
    let size = metadata.size();
    let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
    let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
    let (dev, ino, mode) = (metadata.dev(), metadata.ino(), metadata.mode());
    Some(Lstat {
        stat: format!("{dev}:{ino}:{mode}:{size}:{mtime_ns}:{ctime_ns}"),
        size,
        changed_ns: mtime_ns.max(ctime_ns),
        regular: metadata.is_file(),
    })
}

/// A program can put back the time of the last write, and the creation time stays the same when a
/// file is rewritten. Only the change time tells, which the standard library does not read.
#[cfg(windows)]
fn lstat(path: &str) -> Option<Lstat> {
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    /// Opens folders too.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    /// 100-nanosecond ticks from 1601-01-01 to 1970-01-01.
    const WINDOWS_TO_UNIX_100NS: i128 = 116_444_736_000_000_000;

    let file = (std::fs::OpenOptions::new())
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    let change = ortres_winfd::file_change(&file).ok()?;
    let size = metadata.file_size();
    let mtime_ns = (i128::from(metadata.last_write_time()) - WINDOWS_TO_UNIX_100NS) * 100;
    let ctime_ns = (i128::from(change.change_time) - WINDOWS_TO_UNIX_100NS) * 100;
    let (dev, ino, mode) = (change.volume, change.index, metadata.file_attributes());
    Some(Lstat {
        stat: format!("{dev}:{ino}:{mode}:{size}:{mtime_ns}:{ctime_ns}"),
        size,
        changed_ns: mtime_ns.max(ctime_ns),
        regular: metadata.is_file(),
    })
}

async fn lstat_all(root: &str, paths: Vec<String>) -> Option<Vec<Option<Lstat>>> {
    let root = root.to_owned();
    let lstat_each = move || {
        (paths.iter())
            .map(|path| lstat(&format!("{root}/{path}")))
            .collect()
    };
    off_thread(lstat_each).await.ok()
}

/// Sets both times of the index file, in seconds.
pub(super) fn set_index_time(index: &str, seconds: u64) -> std::io::Result<()> {
    let time = UNIX_EPOCH + Duration::from_secs(seconds);
    let times = FileTimes::new().set_accessed(time).set_modified(time);
    let index = std::fs::OpenOptions::new().write(true).open(index)?;
    index.set_times(times)
}

/// A run that may not print more than `max_output`.
fn error_output<'a>(cwd: &'a str, args: &[&str], max_output: usize) -> Run<'a> {
    let mut run = Run::new(CAPTURE_OPERATION, cwd, args);
    run.max_output = max_output;
    run.truncate = false;
    run
}

/// The `{ reuse, remember }` service that `make` returns.
#[derive(Default)]
pub struct UntrackedBlobs {
    snapshots: Mutex<IndexMap<String, Snapshot>>,
}

/// The `reused`/`before` result of `reuse`, for an error that `remember` ignores.
fn nothing_with(before: ConversionState) -> Nothing {
    Nothing {
        reused: Vec::new(),
        before: Some(before),
    }
}

#[derive(Clone)]
struct CandidateBlob {
    path: String,
    mode: String,
    oid: String,
    size: u64,
    stat: Option<String>,
    attributes: Option<String>,
    /// `None`: a reused blob; `Some(settled)`: a blob hashed by this capture.
    settled: Option<bool>,
}

/// Worktree files only: an index copy of a deleted .gitattributes applies or not by staging order.
async fn read_attributes(
    checkpoints: &GitCheckpoints,
    top_level: &str,
    env: &[(String, String)],
    paths: &[String],
) -> Option<Vec<Option<String>>> {
    if paths.is_empty() {
        return Some(Vec::new());
    }
    let stdin = format!("{}\0", paths.join("\0"));
    let max_output = CONVERSION_ATTRIBUTES
        .len()
        .saturating_mul(stdin.len().saturating_add(paths.len().saturating_mul(256)));
    let mut env = env.to_vec();
    match env.iter_mut().find(|(name, _)| name == "GIT_INDEX_FILE") {
        Some((_, index)) => index.push_str(".none"),
        None => env.push(("GIT_INDEX_FILE".to_owned(), "undefined.none".to_owned())),
    }
    let args = [&["check-attr", "-z", "--stdin"], CONVERSION_ATTRIBUTES].concat();
    let mut run = error_output(top_level, &args, max_output);
    run.stdin = Some(stdin.into_bytes());
    run.env = &env;
    let result = checkpoints.execute(run).await.ok()?.text();
    // Records are "<path> NUL <attribute> NUL <value> NUL", one per attribute, in input order.
    let fields: Vec<&str> = result.split('\0').collect();
    let mut attributes = Vec::with_capacity(paths.len());
    for (index, entry_path) in paths.iter().enumerate() {
        let mut values: Vec<&str> = Vec::with_capacity(CONVERSION_ATTRIBUTES.len());
        let mut complete = true;
        for attribute in 0..CONVERSION_ATTRIBUTES.len() {
            let field = (index * CONVERSION_ATTRIBUTES.len() + attribute) * 3;
            if fields.get(field).copied() != Some(entry_path.as_str())
                || fields.get(field + 2).is_none()
            {
                complete = false;
                break;
            }
            if let Some(value) = fields.get(field + 2) {
                values.push(value);
            }
        }
        if complete {
            attributes.push(Some(values.join("\0")));
        } else {
            attributes.push(None);
        }
    }
    Some(attributes)
}

/// `readConfig`: config that changes the blob or mode `git add` records for an unchanged file.
async fn read_config(checkpoints: &GitCheckpoints, cwd: &str) -> Option<String> {
    let pattern = "^(core\\.(autocrlf|eol|filemode)|filter\\.(unspecified|unset)\\..*)$";
    let args = ["config", "--null", "--get-regexp", pattern];
    let mut run = Run::new(CAPTURE_OPERATION, cwd, &args);
    run.allow_non_zero_exit = true;
    let result = checkpoints.execute(run).await.ok()?;
    Some(format!("{}\0{}", result.exit_code, result.text()))
}

/// `changingAttributeDirectories`: finds directories whose .gitattributes may have changed
/// while Git hashed. Returns the predicate that answers whether an entry's attributes may
/// have changed.
async fn changing_attribute_directories(
    top_level: &str,
    paths: &[String],
    settled_ns: i128,
) -> Option<impl Fn(&str) -> bool + use<>> {
    let mut directories: HashSet<String> = HashSet::new();
    if !paths.is_empty() {
        directories.insert(String::new());
    }
    for entry_path in paths {
        let mut end = last_slash_before(entry_path, entry_path.len() as isize - 1);
        while end > 0 {
            let directory = &entry_path[..end as usize + 1];
            if directories.contains(directory) {
                break;
            }
            directories.insert(directory.to_string());
            end = last_slash_before(entry_path, end - 1);
        }
    }
    let list: Vec<String> = directories.into_iter().collect();
    let files = lstat_all(
        top_level,
        (list.iter())
            .map(|directory| format!("{directory}.gitattributes"))
            .collect(),
    )
    .await?;
    let parents = lstat_all(top_level, list.clone()).await?;
    let mut changing: HashSet<String> = HashSet::new();
    for (index, directory) in list.iter().enumerate() {
        let changed_ns = files
            .get(index)
            .and_then(|stat| stat.as_ref())
            .or_else(|| parents.get(index).and_then(|stat| stat.as_ref()))
            .map(|stat| stat.changed_ns);
        if changed_ns.is_none_or(|changed_ns| changed_ns >= settled_ns) {
            changing.insert(directory.clone());
        }
    }
    Some(move |entry_path: &str| {
        if changing.contains("") {
            return true;
        }
        let mut end = last_slash_before(entry_path, entry_path.len() as isize - 1);
        while end > 0 {
            if changing.contains(&entry_path[..end as usize + 1]) {
                return true;
            }
            end = last_slash_before(entry_path, end - 1);
        }
        false
    })
}

impl UntrackedBlobs {
    /// Held only to take a snapshot out or to put one in, so captures do not wait for each other.
    fn snapshots(&self) -> MutexGuard<'_, IndexMap<String, Snapshot>> {
        (self.snapshots.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` mirrors the `Effect.orElseSucceed(() => NOTHING)` catch.
    async fn reuse_inner(
        &self,
        checkpoints: &GitCheckpoints,
        input: ReuseInput<'_>,
    ) -> Option<Nothing> {
        // A capture that fails after this point hashes everything once more, then remembers again.
        let snapshot = self.snapshots().shift_remove(input.cwd);
        let Some(snapshot) = snapshot else {
            return Some(NOTHING);
        };
        if snapshot.top_level != input.top_level {
            return Some(NOTHING);
        }
        let mut blobs = snapshot.blobs.clone();
        if snapshot.head != input.head {
            // A path HEAD now tracks, or one below a path it changed, is no longer untracked.
            let args = ["diff-tree", "-r", "-z", "--name-only", "--no-renames"];
            let args = [&args[..], &[&snapshot.head, input.head]].concat();
            let run = error_output(input.cwd, &args, LIST_MAX_OUTPUT_BYTES);
            let moved = checkpoints.execute(run).await.ok()?.text();
            let changed: HashSet<&str> = moved.split('\0').collect();
            blobs.retain(|blob| {
                let mut end = blob.path.len() as isize;
                while end > 0 {
                    if changed.contains(&blob.path[..end as usize]) {
                        return false;
                    }
                    end = last_slash_before(&blob.path, end - 1);
                }
                true
            });
        }
        let stats = lstat_all(
            input.top_level,
            blobs.iter().map(|blob| blob.path.clone()).collect(),
        )
        .await?;
        let mut kept = Vec::with_capacity(blobs.len());
        for (index, blob) in blobs.into_iter().enumerate() {
            if stats
                .get(index)
                .and_then(|stat| stat.as_ref())
                .is_some_and(|stat| stat.stat == blob.stat)
            {
                kept.push(blob);
            }
        }
        let mut blobs = kept;
        // Git stages a directory that became a repository as one gitlink, not as its files.
        let mut directories: HashSet<String> = HashSet::new();
        for blob in &blobs {
            let mut end = last_slash_before(&blob.path, blob.path.len() as isize - 1);
            while end > 0 {
                let directory = &blob.path[..end as usize];
                if directories.contains(directory) {
                    break;
                }
                directories.insert(directory.to_string());
                end = last_slash_before(&blob.path, end - 1);
            }
        }
        let directory_list: Vec<String> = directories.into_iter().collect();
        let repositories = lstat_all(
            input.top_level,
            (directory_list.iter())
                .map(|directory| format!("{directory}/.git"))
                .collect(),
        )
        .await?;
        let nested: Vec<String> = directory_list
            .into_iter()
            .enumerate()
            .filter(|(index, _)| {
                repositories
                    .get(*index)
                    .is_some_and(|repository| repository.is_some())
            })
            .map(|(_, directory)| directory)
            .collect();
        if !nested.is_empty() {
            blobs.retain(|blob| {
                !nested
                    .iter()
                    .any(|directory| blob.path.starts_with(&format!("{directory}/")))
            });
        }
        let mut paths: Vec<String> = blobs.iter().map(|blob| blob.path.clone()).collect();
        paths.extend(snapshot.pending.iter().cloned());
        if paths.is_empty() {
            return Some(NOTHING);
        }
        let stdin = (blobs.iter())
            .map(|blob| format!("{}\0", blob.path))
            .collect::<String>();
        // Without --no-index this reports only untracked paths, which these are in this index.
        let ignored = async {
            if blobs.is_empty() {
                return Some((1, String::new()));
            }
            let args = [&INDEX_CONFIG[..], &["check-ignore", "-z", "--stdin"]].concat();
            let mut run = error_output(input.top_level, &args, stdin.len());
            run.stdin = Some(stdin.clone().into_bytes());
            run.env = input.env;
            run.allow_non_zero_exit = true;
            let ignored = checkpoints.execute(run).await.ok()?;
            Some((ignored.exit_code, ignored.text()))
        };
        // Blobs of deleted checkpoints can be pruned while this process still remembers them.
        let objects = async {
            if blobs.is_empty() {
                return Some(String::new());
            }
            let mut seen = HashSet::new();
            let unique: Vec<&str> = (blobs.iter())
                .map(|blob| blob.oid.as_str())
                .filter(|oid| seen.insert(*oid))
                .collect();
            let args = ["cat-file", "--batch-check=%(objectname) %(objecttype)"];
            let mut run = error_output(input.cwd, &args, blobs.len().saturating_mul(128));
            run.stdin = Some(format!("{}\n", unique.join("\n")).into_bytes());
            Some(checkpoints.execute(run).await.ok()?.text())
        };
        // Not `try_join!`: it would drop the runs that go on, and that blocks the thread.
        let (config, attributes, ignored, objects) = tokio::join!(
            read_config(checkpoints, input.cwd),
            read_attributes(checkpoints, input.top_level, input.env, &paths),
            ignored,
            objects,
        );
        let (config, attributes) = (config?, attributes?);
        let ((ignored_code, ignored), objects) = (ignored?, objects?);
        let before = ConversionState {
            config,
            attributes: paths
                .iter()
                .cloned()
                .zip(attributes.iter().cloned())
                .collect(),
        };
        if before.config != snapshot.config || ignored_code > 1 {
            return Some(nothing_with(before));
        }
        let ignored_paths: HashSet<&str> = ignored.split('\0').collect();
        let present: HashSet<&str> = objects.split('\n').collect();
        let mut filtered = Vec::new();
        for (index, blob) in blobs.into_iter().enumerate() {
            let attributes_match = attributes
                .get(index)
                .and_then(|value| value.as_deref())
                .is_some_and(|value| value == blob.attributes);
            let object_line = format!("{} blob", blob.oid);
            if attributes_match
                && !ignored_paths.contains(blob.path.as_str())
                && present.contains(object_line.as_str())
            {
                filtered.push(blob);
            }
        }
        let blobs = filtered;
        if blobs.is_empty() {
            return Some(nothing_with(before));
        }
        let index_file = env_get(input.env, "GIT_INDEX_FILE")?;
        let Ok(metadata) = std::fs::metadata(index_file) else {
            return None;
        };
        let Ok(mtime) = metadata.modified() else {
            return Some(nothing_with(before));
        };
        let update_stdin = blobs
            .iter()
            .map(|blob| format!("{} {}\t{}\0", blob.mode, blob.oid, blob.path))
            .collect::<String>();
        // core.ignorestat marks the new entries assume-unchanged, so git add trusts them as they are.
        let args = ["-c", "core.ignorestat=true", "update-index", "-z"];
        let args = [&INDEX_CONFIG[..], &args, &["--index-info"]].concat();
        let mut run = Run::new(CAPTURE_OPERATION, input.cwd, &args);
        run.stdin = Some(update_stdin.into_bytes());
        run.env = input.env;
        checkpoints.execute(run).await.ok()?;
        // Tracked entries are racy against the index's old timestamp, not this rewrite's.
        let index_time = mtime
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        set_index_time(index_file, index_time).ok()?;
        Some(Nothing {
            reused: blobs,
            before: Some(before),
        })
    }

    /// `reuse`: adds the still-valid blobs to the scratch index, flagged so `git add` does not
    /// read their files. The index must hold exactly HEAD's paths. Returns the blobs it added, and
    /// the conversion state of every file this capture may remember, read before any is hashed.
    pub async fn reuse(&self, checkpoints: &GitCheckpoints, input: ReuseInput<'_>) -> Nothing {
        (self.reuse_inner(checkpoints, input).await).unwrap_or(NOTHING)
    }

    async fn remember_inner(
        &self,
        checkpoints: &GitCheckpoints,
        input: RememberInput<'_>,
    ) -> Option<()> {
        if input.reused.is_empty() && input.staging_ms < MIN_STAGING_MS {
            return Some(());
        }
        let args = [
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            "--diff-filter=AD",
            input.head,
            input.tree,
        ];
        let run = error_output(input.cwd, &args, LIST_MAX_OUTPUT_BYTES);
        let listed = checkpoints.execute(run).await.ok()?.text();
        let reused: HashMap<&str, &UntrackedBlob> = input
            .reused
            .iter()
            .map(|blob| (blob.path.as_str(), blob))
            .collect();
        let mut kept: Vec<UntrackedBlob> = Vec::new();
        struct Added {
            path: String,
            mode: String,
            oid: String,
        }
        let mut added: Vec<Added> = Vec::new();
        // Records are ":<old mode> <new mode> <old oid> <new oid> <status> NUL <path> NUL".
        let fields: Vec<&str> = listed.split('\0').collect();
        let mut field = 0;
        while field + 1 < fields.len() {
            let parts: Vec<&str> = fields[field].split(' ').collect();
            let mode = parts.get(1).copied().unwrap_or("");
            let oid = parts.get(3).copied().unwrap_or("");
            let status = parts.get(4).copied();
            let entry_path = fields[field + 1];
            field += 2;
            if status == Some("D") {
                // Git may still apply a deleted .gitattributes from the index, depending on staging order.
                if entry_path == ".gitattributes" || entry_path.ends_with("/.gitattributes") {
                    return Some(());
                }
                continue;
            }
            // U+FFFD marks a name that is not UTF-8 and so cannot be addressed from here.
            if (mode != "100644" && mode != "100755") || entry_path.contains('\u{FFFD}') {
                continue;
            }
            let previous = reused.get(entry_path).copied();
            if let Some(previous) = previous
                && previous.oid == oid
                && previous.mode == mode
            {
                kept.push(previous.clone());
                continue;
            }
            added.push(Added {
                path: entry_path.to_string(),
                mode: mode.to_string(),
                oid: oid.to_string(),
            });
        }
        let stats = lstat_all(
            input.top_level,
            added.iter().map(|entry| entry.path.clone()).collect(),
        )
        .await?;
        let settled_ns = i128::from(input.started_at - SETTLED_MS) * 1_000_000;
        let mut candidates: Vec<CandidateBlob> = kept
            .iter()
            .map(|blob| CandidateBlob {
                path: blob.path.clone(),
                mode: blob.mode.clone(),
                oid: blob.oid.clone(),
                size: blob.size,
                stat: Some(blob.stat.clone()),
                attributes: Some(blob.attributes.clone()),
                settled: None,
            })
            .collect();
        for (index, entry) in added.into_iter().enumerate() {
            if let Some(stat) = stats.get(index).and_then(|stat| stat.as_ref())
                && stat.regular
            {
                candidates.push(CandidateBlob {
                    path: entry.path,
                    mode: entry.mode,
                    oid: entry.oid,
                    size: stat.size,
                    stat: Some(stat.stat.clone()),
                    attributes: None,
                    settled: Some(stat.changed_ns < settled_ns),
                });
            }
        }
        candidates.sort_by(|left, right| {
            if left.size < right.size {
                Ordering::Greater
            } else if left.size > right.size {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        });
        candidates.truncate(MAX_BLOBS);
        let total: u128 = candidates.iter().map(|blob| u128::from(blob.size)).sum();
        if total < u128::from(MIN_TOTAL_BYTES) {
            return Some(());
        }
        // Git hashed these under rules nobody recorded. Reading the rules now would pair the blob
        // with whatever they have since become, so only a reading from before staging counts.
        let before = input.before;
        let candidate_blobs: Vec<&CandidateBlob> = candidates
            .iter()
            .filter(|blob| {
                blob.settled == Some(true)
                    && before.is_some_and(|before| {
                        matches!(before.attributes.get(&blob.path), Some(Some(_)))
                    })
            })
            .collect();
        let candidate_paths: Vec<String> = candidate_blobs
            .iter()
            .map(|blob| blob.path.clone())
            .collect();
        let (config, attributes, changing) = tokio::join!(
            read_config(checkpoints, input.cwd),
            read_attributes(checkpoints, input.top_level, input.env, &candidate_paths),
            changing_attribute_directories(input.top_level, &candidate_paths, settled_ns),
        );
        let (config, attributes, changing) = (config?, attributes?, changing?);
        // check-attr prints a filter driver named "unspecified" or "unset" like no filter at all.
        if config.contains("\0filter.") {
            return Some(());
        }
        let same_config = before.is_some_and(|before| config == before.config);
        let mut admitted: Vec<UntrackedBlob> = Vec::new();
        for (index, blob) in candidate_blobs.iter().enumerate() {
            let value = attributes.get(index).cloned().flatten();
            let same_before = before.is_some_and(|before| {
                value.as_deref() == before.attributes.get(&blob.path).and_then(|v| v.as_deref())
            });
            let matches_attribute = same_config
                && same_before
                && value.as_deref().is_some_and(|value| {
                    (value.ends_with("\0unspecified") || value.ends_with("\0unset"))
                        && !changing(&blob.path)
                });
            if matches_attribute && let (Some(value), Some(stat)) = (value, blob.stat.clone()) {
                admitted.push(UntrackedBlob {
                    path: blob.path.clone(),
                    mode: blob.mode.clone(),
                    oid: blob.oid.clone(),
                    size: blob.size,
                    stat,
                    attributes: value,
                });
            }
        }
        // Reused blobs were checked against the earlier config; a different one now vouches for none.
        let mut blobs: Vec<UntrackedBlob> = Vec::new();
        if same_config {
            for blob in &candidates {
                if blob.settled.is_none()
                    && let (Some(stat), Some(attributes)) =
                        (blob.stat.clone(), blob.attributes.clone())
                {
                    blobs.push(UntrackedBlob {
                        path: blob.path.clone(),
                        mode: blob.mode.clone(),
                        oid: blob.oid.clone(),
                        size: blob.size,
                        stat,
                        attributes,
                    });
                }
            }
            blobs.extend(admitted);
        }
        let remembered: HashSet<&str> = blobs.iter().map(|blob| blob.path.as_str()).collect();
        let pending: Vec<String> = candidates
            .iter()
            .filter(|blob| !remembered.contains(blob.path.as_str()))
            .map(|blob| blob.path.clone())
            .collect();
        let mut snapshots = self.snapshots();
        snapshots.insert(
            input.cwd.to_string(),
            Snapshot {
                top_level: input.top_level.to_string(),
                head: input.head.to_string(),
                config,
                blobs,
                pending,
            },
        );
        if snapshots.len() > MAX_WORKSPACES {
            snapshots.shift_remove_index(0);
        }
        Some(())
    }

    /// `remember`: records the untracked files the published checkpoint `tree` holds, for the
    /// next capture. Failures are ignored like `Effect.ignore`.
    pub async fn remember(&self, checkpoints: &GitCheckpoints, input: RememberInput<'_>) {
        let _ = self.remember_inner(checkpoints, input).await;
    }
}

#[cfg(test)]
mod tests;
