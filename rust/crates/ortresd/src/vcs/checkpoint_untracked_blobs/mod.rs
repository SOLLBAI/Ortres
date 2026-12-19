#![allow(dead_code)]
//! `checkpointUntrackedBlobs.ts`: lets a checkpoint capture skip rehashing untracked
//! files that have not changed since the last capture of the same workspace.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::FileTimes;
use std::time::{Duration, UNIX_EPOCH};

use indexmap::IndexMap;

use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};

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
pub const STAT_BATCH: usize = 512;
pub const LIST_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `VcsProcess.CHECKPOINT_CAPTURE_OPERATION`.
#[allow(non_upper_case_globals)]
pub const operation: &str = "GitVcsDriver.checkpoints.captureCheckpoint";

const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;

/// `ReuseInput`: the inline input object of `reuse`.
pub struct ReuseInput<'a> {
    pub cwd: &'a str,
    pub top_level: &'a str,
    pub head: &'a str,
    pub env: &'a [(String, String)],
    pub index_config: &'a [String],
}

/// `RememberInput`: the inline input object of `remember`.
pub struct RememberInput<'a> {
    pub cwd: &'a str,
    pub top_level: &'a str,
    pub head: &'a str,
    pub tree: &'a str,
    pub env: &'a [(String, String)],
    pub started_at: i64,
    pub staging_ms: f64,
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
fn lstat_of(metadata: &std::fs::Metadata) -> Lstat {
    use std::os::unix::fs::MetadataExt;
    let size = metadata.size();
    let mtime_ns = i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec());
    let ctime_ns = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
    Lstat {
        stat: format!(
            "{}:{}:{}:{}:{}:{}",
            metadata.dev(),
            metadata.ino(),
            metadata.mode(),
            size,
            mtime_ns,
            ctime_ns
        ),
        size,
        changed_ns: if mtime_ns > ctime_ns {
            mtime_ns
        } else {
            ctime_ns
        },
        regular: metadata.is_file(),
    }
}

#[cfg(windows)]
fn lstat_of(metadata: &std::fs::Metadata) -> Lstat {
    use std::os::windows::fs::MetadataExt;
    /// 100-nanosecond ticks from 1601-01-01 to 1970-01-01.
    const WINDOWS_TO_UNIX_100NS: i128 = 116_444_736_000_000_000;
    let size = metadata.file_size();
    let mtime_ns = (i128::from(metadata.last_write_time()) - WINDOWS_TO_UNIX_100NS) * 100;
    let ctime_ns = (i128::from(metadata.creation_time()) - WINDOWS_TO_UNIX_100NS) * 100;
    Lstat {
        stat: format!(
            "0:0:{}:{}:{}:{}",
            metadata.file_attributes(),
            size,
            mtime_ns,
            ctime_ns
        ),
        size,
        changed_ns: if mtime_ns > ctime_ns {
            mtime_ns
        } else {
            ctime_ns
        },
        regular: metadata.is_file(),
    }
}

#[cfg(not(any(unix, windows)))]
fn lstat_of(metadata: &std::fs::Metadata) -> Lstat {
    let size = metadata.len();
    let nanos = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| i128::from(duration.as_nanos() as i64));
    Lstat {
        stat: format!("0:0:0:{}:{}:{}", size, nanos, nanos),
        size,
        changed_ns: nanos,
        regular: metadata.is_file(),
    }
}

async fn lstat_all(root: &str, paths: &[String]) -> Vec<Option<Lstat>> {
    let mut stats = Vec::with_capacity(paths.len());
    for batch in paths.chunks(STAT_BATCH) {
        for entry_path in batch {
            let full = format!("{root}/{entry_path}");
            let stat = std::fs::symlink_metadata(&full)
                .ok()
                .map(|metadata| lstat_of(&metadata));
            stats.push(stat);
        }
    }
    stats
}

fn default_run<'a>(cwd: &'a str, args: Vec<String>) -> GitRun<'a> {
    GitRun::new(operation, cwd, args)
}

fn error_output<'a>(cwd: &'a str, args: Vec<String>, max_output: usize) -> GitRun<'a> {
    let mut run = default_run(cwd, args);
    run.max_output = max_output;
    run
}

async fn run_git(git: &str, run: &GitRun<'_>) -> Option<GitResult> {
    match execute_git(git, run).await {
        Ok(result) => Some(result),
        Err(GitFailure::HandBack) | Err(GitFailure::Error(_)) => None,
    }
}

/// The `{ reuse, remember }` service that `make` returns.
pub struct UntrackedBlobs {
    git: String,
    snapshots: IndexMap<String, Snapshot>,
}

pub fn make(git: &str) -> UntrackedBlobs {
    UntrackedBlobs {
        git: git.to_string(),
        snapshots: IndexMap::new(),
    }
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

impl UntrackedBlobs {
    /// `reuse`: adds the still-valid blobs to the scratch index, flagged so `git add` does not
    /// read their files. `None` mirrors the `Effect.orElseSucceed(() => NOTHING)` catch.
    async fn reuse_inner(&mut self, input: ReuseInput<'_>) -> Option<Nothing> {
        let snapshot = self.snapshots.shift_remove(input.cwd);
        let Some(snapshot) = snapshot else {
            return Some(NOTHING);
        };
        if snapshot.top_level != input.top_level {
            return Some(NOTHING);
        }
        let mut blobs = snapshot.blobs.clone();
        if snapshot.head != input.head {
            // A path HEAD now tracks, or one below a path it changed, is no longer untracked.
            let moved = run_git(
                &self.git,
                &error_output(
                    input.cwd,
                    vec![
                        "diff-tree".to_string(),
                        "-r".to_string(),
                        "-z".to_string(),
                        "--name-only".to_string(),
                        "--no-renames".to_string(),
                        snapshot.head.clone(),
                        input.head.to_string(),
                    ],
                    LIST_MAX_OUTPUT_BYTES,
                ),
            )
            .await?;
            let changed: HashSet<&str> = moved.stdout.split('\0').collect();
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
            &blobs
                .iter()
                .map(|blob| blob.path.clone())
                .collect::<Vec<_>>(),
        )
        .await;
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
            &directory_list
                .iter()
                .map(|directory| format!("{directory}/.git"))
                .collect::<Vec<_>>(),
        )
        .await;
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
        let unchecked = GitResult {
            exit_code: Some(1),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        let stdin = blobs
            .iter()
            .map(|blob| format!("{}\0", blob.path))
            .collect::<String>();
        let config = self.read_config_inner(input.cwd).await?;
        let attributes = self
            .read_attributes_inner(input.top_level, input.env, &paths)
            .await?;
        let ignored = if blobs.is_empty() {
            unchecked.clone()
        } else {
            let mut run = default_run(
                input.top_level,
                input
                    .index_config
                    .iter()
                    .cloned()
                    .chain(
                        ["check-ignore", "-z", "--stdin"]
                            .iter()
                            .map(|arg| (*arg).to_string()),
                    )
                    .collect(),
            );
            run.stdin = Some(stdin.clone());
            run.env = input.env.to_vec();
            run.allow_non_zero_exit = true;
            run.max_output = stdin.len();
            run_git(&self.git, &run).await?
        };
        let objects = if blobs.is_empty() {
            unchecked
        } else {
            let mut unique = Vec::new();
            let mut seen = HashSet::new();
            for blob in &blobs {
                if seen.insert(blob.oid.as_str()) {
                    unique.push(blob.oid.as_str());
                }
            }
            let objects_stdin = format!("{}\n", unique.join("\n"));
            let mut run = error_output(
                input.cwd,
                vec![
                    "cat-file".to_string(),
                    "--batch-check=%(objectname) %(objecttype)".to_string(),
                ],
                blobs.len().saturating_mul(128),
            );
            run.stdin = Some(objects_stdin);
            run_git(&self.git, &run).await?
        };
        let before = ConversionState {
            config,
            attributes: paths
                .iter()
                .cloned()
                .zip(attributes.iter().cloned())
                .collect(),
        };
        if before.config != snapshot.config || ignored.exit_code.is_some_and(|code| code > 1) {
            return Some(nothing_with(before));
        }
        let ignored_paths: HashSet<&str> = ignored.stdout.split('\0').collect();
        let present: HashSet<&str> = objects.stdout.split('\n').collect();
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
        let mut run = default_run(
            input.cwd,
            input
                .index_config
                .iter()
                .cloned()
                .chain(
                    [
                        "-c",
                        "core.ignorestat=true",
                        "update-index",
                        "-z",
                        "--index-info",
                    ]
                    .iter()
                    .map(|arg| (*arg).to_string()),
                )
                .collect(),
        );
        run.stdin = Some(update_stdin);
        run.env = input.env.to_vec();
        run_git(&self.git, &run).await?;
        // Tracked entries are racy against the index's old timestamp, not this rewrite's.
        let index_ms = mtime
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |duration| duration.as_millis() as f64);
        let index_time = (index_ms / 1000.0).floor() as u64;
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(index_file) else {
            return None;
        };
        let time = UNIX_EPOCH + Duration::from_secs(index_time);
        if file
            .set_times(FileTimes::new().set_accessed(time).set_modified(time))
            .is_err()
        {
            return None;
        }
        Some(Nothing {
            reused: blobs,
            before: Some(before),
        })
    }

    /// `reuse`.
    pub async fn reuse(&mut self, input: ReuseInput<'_>) -> Nothing {
        self.reuse_inner(input).await.unwrap_or(NOTHING)
    }

    async fn read_attributes_inner(
        &self,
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
        let mut run = error_output(
            top_level,
            ["check-attr", "-z", "--stdin"]
                .iter()
                .map(|arg| (*arg).to_string())
                .chain(
                    CONVERSION_ATTRIBUTES
                        .iter()
                        .map(|attribute| (*attribute).to_string()),
                )
                .collect(),
            max_output,
        );
        run.stdin = Some(stdin);
        let mut attributes_env: Vec<(String, String)> = env.to_vec();
        let index_file = env_get(env, "GIT_INDEX_FILE").unwrap_or("undefined");
        let none_index = format!("{index_file}.none");
        if let Some(entry) = attributes_env
            .iter_mut()
            .find(|(name, _)| name == "GIT_INDEX_FILE")
        {
            entry.1 = none_index;
        } else {
            attributes_env.push(("GIT_INDEX_FILE".to_string(), none_index));
        }
        run.env = attributes_env;
        let result = run_git(&self.git, &run).await?;
        // Records are "<path> NUL <attribute> NUL <value> NUL", one per attribute, in input order.
        let fields: Vec<&str> = result.stdout.split('\0').collect();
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
    async fn read_config_inner(&self, cwd: &str) -> Option<String> {
        let mut run = default_run(
            cwd,
            vec![
                "config".to_string(),
                "--null".to_string(),
                "--get-regexp".to_string(),
                "^(core\\.(autocrlf|eol|filemode)|filter\\.(unspecified|unset)\\..*)$".to_string(),
            ],
        );
        run.allow_non_zero_exit = true;
        run.append_truncation_marker = true;
        run.max_output = DEFAULT_MAX_OUTPUT_BYTES;
        let result = run_git(&self.git, &run).await?;
        let code = match result.exit_code {
            Some(code) => code.to_string(),
            None => "null".to_string(),
        };
        Some(format!("{code}\0{}", result.stdout))
    }

    /// `changingAttributeDirectories`: finds directories whose .gitattributes may have changed
    /// while Git hashed. Returns the predicate that answers whether an entry's attributes may
    /// have changed.
    async fn changing_attribute_directories_inner(
        &self,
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
            &list
                .iter()
                .map(|directory| format!("{directory}.gitattributes"))
                .collect::<Vec<_>>(),
        )
        .await;
        let parents = lstat_all(top_level, &list).await;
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

    async fn remember_inner(&mut self, input: RememberInput<'_>) -> Option<()> {
        if input.reused.is_empty() && input.staging_ms < MIN_STAGING_MS as f64 {
            return Some(());
        }
        let listed = run_git(
            &self.git,
            &error_output(
                input.cwd,
                vec![
                    "diff-tree".to_string(),
                    "-r".to_string(),
                    "-z".to_string(),
                    "--raw".to_string(),
                    "--no-abbrev".to_string(),
                    "--no-renames".to_string(),
                    "--diff-filter=AD".to_string(),
                    input.head.to_string(),
                    input.tree.to_string(),
                ],
                LIST_MAX_OUTPUT_BYTES,
            ),
        )
        .await?;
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
        let fields: Vec<&str> = listed.stdout.split('\0').collect();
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
            &added
                .iter()
                .map(|entry| entry.path.clone())
                .collect::<Vec<_>>(),
        )
        .await;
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
        let config = self.read_config_inner(input.cwd).await?;
        let attributes = self
            .read_attributes_inner(input.top_level, input.env, &candidate_paths)
            .await?;
        let changing = self
            .changing_attribute_directories_inner(input.top_level, &candidate_paths, settled_ns)
            .await?;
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
        self.snapshots.insert(
            input.cwd.to_string(),
            Snapshot {
                top_level: input.top_level.to_string(),
                head: input.head.to_string(),
                config,
                blobs,
                pending,
            },
        );
        if self.snapshots.len() > MAX_WORKSPACES
            && let Some(oldest) = self.snapshots.keys().next().cloned()
        {
            self.snapshots.shift_remove(&oldest);
        }
        Some(())
    }

    /// `remember`: records the untracked files the published checkpoint `tree` holds, for the
    /// next capture. Failures are ignored like `Effect.ignore`.
    pub async fn remember(&mut self, input: RememberInput<'_>) {
        let _ = self.remember_inner(input).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use std::process::Command;

    fn expect<T>(value: Option<T>) -> T {
        match value {
            Some(value) => value,
            None => panic!("expected Some"),
        }
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn constants_match_the_typescript_values() {
        assert_eq!(operation, "GitVcsDriver.checkpoints.captureCheckpoint");
        assert_eq!(
            CONVERSION_ATTRIBUTES,
            &[
                "text",
                "eol",
                "crlf",
                "ident",
                "working-tree-encoding",
                "filter",
            ]
        );
        assert_eq!(MAX_BLOBS, 20_000);
        assert_eq!(MIN_TOTAL_BYTES, 16u64 * 1024 * 1024);
        assert_eq!(MIN_STAGING_MS, 100);
        assert_eq!(SETTLED_MS, 3_000);
        assert_eq!(MAX_WORKSPACES, 64);
        assert_eq!(STAT_BATCH, 512);
        assert_eq!(LIST_MAX_OUTPUT_BYTES, 16 * 1024 * 1024);
        assert_eq!(NOTHING.reused, Vec::new());
        assert_eq!(NOTHING.before, None);
    }

    #[test]
    fn lstat_all_keeps_missing_entries_as_none_and_formats_stats() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, b"abc").expect("write");
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).expect("mkdir");
        let stats = block_on(lstat_all(
            &root,
            &[
                "a.txt".to_string(),
                "missing".to_string(),
                "sub".to_string(),
            ],
        ));
        assert_eq!(stats.len(), 3);
        let file_stat = stats[0].as_ref().expect("file stat");
        assert_eq!(file_stat.size, 3);
        assert!(file_stat.regular);
        assert_eq!(file_stat.stat.split(':').count(), 6);
        assert!(stats[1].is_none());
        let dir_stat = stats[2].as_ref().expect("dir stat");
        assert!(!dir_stat.regular);
    }

    #[test]
    fn lstat_all_splits_paths_into_stat_batches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let count = STAT_BATCH + 1;
        let paths: Vec<String> = (0..count).map(|_| "missing".to_string()).collect();
        let stats = block_on(lstat_all(&root, &paths));
        assert_eq!(stats.len(), count);
        assert!(stats.iter().all(Option::is_none));
    }

    fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q"]);
        git_in(dir.path(), &["config", "user.email", "a@b.c"]);
        git_in(dir.path(), &["config", "user.name", "Test"]);
        dir
    }

    fn full_env(cwd: &std::path::Path, index: &std::path::Path) -> Vec<(String, String)> {
        vec![
            (
                "GIT_INDEX_FILE".to_string(),
                index.to_string_lossy().into_owned(),
            ),
            ("GIT_AUTHOR_NAME".to_string(), "Test".to_string()),
            ("GIT_AUTHOR_EMAIL".to_string(), "a@b.c".to_string()),
            ("GIT_COMMITTER_NAME".to_string(), "Test".to_string()),
            ("GIT_COMMITTER_EMAIL".to_string(), "a@b.c".to_string()),
            ("LC_ALL".to_string(), "C".to_string()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            ("HOME".to_string(), cwd.to_string_lossy().into_owned()),
        ]
    }

    #[test]
    fn reuse_without_snapshot_is_nothing_and_removes_none() {
        let mut service = make("git");
        let result = block_on(service.reuse(ReuseInput {
            cwd: "no-such-cwd",
            top_level: "no-such-top",
            head: "0000000",
            env: &[],
            index_config: &[],
        }));
        assert_eq!(result, NOTHING);
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn remember_with_fast_staging_and_nothing_reused_keeps_no_snapshot() {
        let mut service = make("git");
        block_on(service.remember(RememberInput {
            cwd: "cwd",
            top_level: "top",
            head: "head",
            tree: "tree",
            env: &[],
            started_at: 0,
            staging_ms: f64::from(MIN_STAGING_MS as i32 - 1),
            reused: &[],
            before: None,
        }));
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn read_attributes_returns_empty_for_no_paths() {
        let service = make("git");
        let attributes = block_on(service.read_attributes_inner("top", &[], &[]));
        assert_eq!(expect(attributes), Vec::<Option<String>>::new());
    }

    #[test]
    fn read_config_returns_exit_code_and_stdout() {
        let dir = repo();
        let service = make("git");
        let config = expect(block_on(
            service.read_config_inner(&dir.path().to_string_lossy()),
        ));
        assert!(config.starts_with("0\0"));
        git_in(dir.path(), &["config", "core.autocrlf", "false"]);
        let config = expect(block_on(
            service.read_config_inner(&dir.path().to_string_lossy()),
        ));
        assert!(config.contains("core.autocrlf"));
    }

    #[test]
    fn reuse_removes_snapshot_on_top_level_mismatch() {
        let mut service = make("git");
        let blob = UntrackedBlob {
            path: "a.txt".to_string(),
            mode: "100644".to_string(),
            oid: "abc".to_string(),
            size: 3,
            stat: "s".to_string(),
            attributes: "a".to_string(),
        };
        service.snapshots.insert(
            "cwd".to_string(),
            Snapshot {
                top_level: "top".to_string(),
                head: "h".to_string(),
                config: "0\0".to_string(),
                blobs: vec![blob],
                pending: Vec::new(),
            },
        );
        let result = block_on(service.reuse(ReuseInput {
            cwd: "cwd",
            top_level: "other",
            head: "h",
            env: &[],
            index_config: &[],
        }));
        assert_eq!(result, NOTHING);
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn reuse_with_empty_paths_is_nothing() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        let index = dir.path().join("none-index");
        let env = full_env(dir.path(), &index);
        let mut service = make("git");
        service.snapshots.insert(
            root.clone(),
            Snapshot {
                top_level: root.clone(),
                head: "h".to_string(),
                config: "0\0".to_string(),
                blobs: Vec::new(),
                pending: Vec::new(),
            },
        );
        let result = block_on(service.reuse(ReuseInput {
            cwd: &root,
            top_level: &root,
            head: "h",
            env: &env,
            index_config: &[],
        }));
        assert_eq!(result, NOTHING);
    }

    #[test]
    fn read_attributes_decodes_records_in_input_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q"]);
        let root = dir.path().to_string_lossy().into_owned();
        std::fs::write(dir.path().join(".gitattributes"), "a.txt text\n").expect("attrs");
        std::fs::write(dir.path().join("a.txt"), "a\n").expect("a");
        let service = make("git");
        let env = vec![("GIT_INDEX_FILE".to_string(), "none".to_string())];
        let attributes = expect(block_on(service.read_attributes_inner(
            &root,
            &env,
            &["a.txt".to_string()],
        )));
        let value = attributes[0].as_ref().expect("attributes");
        assert!(value.ends_with("\0unspecified"));
        assert_eq!(value.split('\0').count(), CONVERSION_ATTRIBUTES.len());
    }

    #[test]
    fn changing_attribute_directories_marks_missing_parents_as_changing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let service = make("git");
        let paths = vec!["dir/file.txt".to_string()];
        let settled_ns = i128::from(i64::MAX) * 1_000_000;
        let changing = expect(block_on(
            service.changing_attribute_directories_inner(&root, &paths, settled_ns),
        ));
        assert!(!changing(""));
        assert!(changing("dir/file.txt"));
        assert!(!changing("other/file.txt"));
    }

    #[test]
    fn make_returns_a_service_with_two_methods() {
        let mut service = make("git");
        assert!(service.snapshots.is_empty());
        let reuse = block_on(service.reuse(ReuseInput {
            cwd: "cwd",
            top_level: "top",
            head: "head",
            env: &[],
            index_config: &[],
        }));
        assert_eq!(reuse, NOTHING);
    }

    fn head_oid(dir: &std::path::Path) -> String {
        git_in(dir, &["rev-parse", "HEAD"]).trim().to_string()
    }

    fn now_ms() -> i64 {
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock")
                .as_millis(),
        )
        .expect("ms")
    }

    fn write_sparse(path: &std::path::Path, size: u64) {
        let file = std::fs::File::create(path).expect("create");
        file.set_len(size).expect("set_len");
    }

    fn single_file_oid(dir: &std::path::Path, path: &str) -> (String, String) {
        let listing = git_in(dir, &["ls-files", "-s", "--", path]);
        let line = listing.trim();
        let mut fields = line.split_whitespace();
        let mode = fields.next().expect("mode").to_string();
        let oid = fields.next().expect("oid").to_string();
        (mode, oid)
    }

    #[test]
    fn remember_then_reuse_reuses_unchanged_untracked_blob() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = head_oid(dir.path());
        write_sparse(&dir.path().join("big.bin"), MIN_TOTAL_BYTES + 1);
        git_in(dir.path(), &["add", "-A", "--", "."]);
        let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
        let env = vec![("GIT_INDEX_FILE".to_string(), "none-index".to_string())];
        let mut service = make("git");
        let config = expect(block_on(service.read_config_inner(&root)));
        let attributes = expect(block_on(service.read_attributes_inner(
            &root,
            &env,
            &["big.bin".to_string()],
        )));
        let before = ConversionState {
            config,
            attributes: HashMap::from([("big.bin".to_string(), attributes[0].clone())]),
        };
        block_on(service.remember(RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &env,
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: f64::from(MIN_STAGING_MS as i32 + 1),
            reused: &[],
            before: Some(&before),
        }));
        let snapshot = service.snapshots.get(&root).expect("snapshot");
        assert_eq!(snapshot.blobs.len(), 1);
        assert_eq!(snapshot.blobs[0].path, "big.bin");
        assert_eq!(snapshot.blobs[0].mode, "100644");
        assert!(snapshot.blobs[0].attributes.ends_with("\0unspecified"));
        assert!(snapshot.pending.is_empty());

        let index_file = dir.path().join("scratch-index");
        let status = Command::new("git")
            .args(["read-tree", "HEAD"])
            .current_dir(dir.path())
            .env("GIT_INDEX_FILE", &index_file)
            .status()
            .expect("read-tree");
        assert!(status.success());
        let reuse_env = vec![(
            "GIT_INDEX_FILE".to_string(),
            index_file.to_string_lossy().into_owned(),
        )];
        let result = block_on(service.reuse(ReuseInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            env: &reuse_env,
            index_config: &[],
        }));
        assert_eq!(result.reused.len(), 1);
        assert_eq!(result.reused[0].path, "big.bin");
        assert!(result.before.is_some());
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn remember_ignores_deleted_gitattributes() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        std::fs::write(dir.path().join(".gitattributes"), "*.txt text\n").expect("attrs");
        git_in(dir.path(), &["add", "-A", "--", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "base"]);
        let head = head_oid(dir.path());
        git_in(dir.path(), &["rm", "-q", ".gitattributes"]);
        let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
        let mut service = make("git");
        block_on(service.remember(RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms(),
            staging_ms: f64::from(MIN_STAGING_MS as i32 + 1),
            reused: &[],
            before: None,
        }));
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn remember_ignores_files_below_total_size_threshold() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = head_oid(dir.path());
        std::fs::write(dir.path().join("small.txt"), "small\n").expect("small");
        git_in(dir.path(), &["add", "-A", "--", "."]);
        let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
        let mut service = make("git");
        block_on(service.remember(RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: f64::from(MIN_STAGING_MS as i32 + 1),
            reused: &[],
            before: None,
        }));
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn remember_stops_when_config_names_a_filter_driver() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = head_oid(dir.path());
        std::fs::write(dir.path().join("small.txt"), "small\n").expect("small");
        git_in(dir.path(), &["add", "-A", "--", "."]);
        let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
        let (mode, oid) = single_file_oid(dir.path(), "small.txt");
        git_in(dir.path(), &["config", "filter.unspecified.clean", "cat"]);
        let reused = vec![UntrackedBlob {
            path: "small.txt".to_string(),
            mode,
            oid,
            size: MIN_TOTAL_BYTES,
            stat: String::new(),
            attributes: String::new(),
        }];
        let mut service = make("git");
        block_on(service.remember(RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: f64::from(MIN_STAGING_MS as i32 + 1),
            reused: &reused,
            before: None,
        }));
        assert!(service.snapshots.is_empty());
    }

    #[test]
    fn remember_keeps_reused_blob_whose_oid_and_mode_did_not_change() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = head_oid(dir.path());
        std::fs::write(dir.path().join("small.txt"), "small\n").expect("small");
        git_in(dir.path(), &["add", "-A", "--", "."]);
        let tree = git_in(dir.path(), &["write-tree"]).trim().to_string();
        let (mode, oid) = single_file_oid(dir.path(), "small.txt");
        let blob = UntrackedBlob {
            path: "small.txt".to_string(),
            mode,
            oid,
            size: MIN_TOTAL_BYTES,
            stat: "kept-stat".to_string(),
            attributes: "kept-attributes".to_string(),
        };
        let mut service = make("git");
        let config = expect(block_on(service.read_config_inner(&root)));
        let before = ConversionState {
            config,
            attributes: HashMap::new(),
        };
        let reused = vec![blob.clone()];
        block_on(service.remember(RememberInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            tree: &tree,
            env: &[],
            started_at: now_ms() + SETTLED_MS + 1_000,
            staging_ms: f64::from(MIN_STAGING_MS as i32 + 1),
            reused: &reused,
            before: Some(&before),
        }));
        let snapshot = service.snapshots.get(&root).expect("snapshot");
        assert_eq!(snapshot.blobs, vec![blob]);
        assert!(snapshot.pending.is_empty());
    }

    #[test]
    fn reuse_returns_before_when_config_changed() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = head_oid(dir.path());
        std::fs::write(dir.path().join("u.txt"), "hello").expect("u");
        let oid = git_in(dir.path(), &["hash-object", "-w", "u.txt"])
            .trim()
            .to_string();
        let stats = block_on(lstat_all(&root, &["u.txt".to_string()]));
        let stat = stats[0].as_ref().expect("stat").stat.clone();
        let blob = UntrackedBlob {
            path: "u.txt".to_string(),
            mode: "100644".to_string(),
            oid,
            size: 5,
            stat,
            attributes: "old-attributes".to_string(),
        };
        let mut service = make("git");
        service.snapshots.insert(
            root.clone(),
            Snapshot {
                top_level: root.clone(),
                head: head.clone(),
                config: "999\0old-config".to_string(),
                blobs: vec![blob],
                pending: Vec::new(),
            },
        );
        let env = vec![("GIT_INDEX_FILE".to_string(), "none-index".to_string())];
        let result = block_on(service.reuse(ReuseInput {
            cwd: &root,
            top_level: &root,
            head: &head,
            env: &env,
            index_config: &[],
        }));
        assert!(result.reused.is_empty());
        let before = result.before.expect("before");
        assert_ne!(before.config, "999\0old-config");
        assert_eq!(before.attributes.len(), 1);
    }

    #[test]
    fn reuse_drops_blobs_below_a_path_head_now_tracks() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        git_in(dir.path(), &["commit", "-q", "--allow-empty", "-m", "one"]);
        let old_head = head_oid(dir.path());
        std::fs::write(dir.path().join("later.txt"), "later\n").expect("later");
        git_in(dir.path(), &["add", "-A", "--", "."]);
        git_in(dir.path(), &["commit", "-q", "-m", "two"]);
        let new_head = head_oid(dir.path());
        let mut service = make("git");
        service.snapshots.insert(
            root.clone(),
            Snapshot {
                top_level: root.clone(),
                head: old_head,
                config: "0\0".to_string(),
                blobs: vec![UntrackedBlob {
                    path: "later.txt".to_string(),
                    mode: "100644".to_string(),
                    oid: "abc".to_string(),
                    size: 6,
                    stat: "s".to_string(),
                    attributes: "a".to_string(),
                }],
                pending: Vec::new(),
            },
        );
        let result = block_on(service.reuse(ReuseInput {
            cwd: &root,
            top_level: &root,
            head: &new_head,
            env: &[],
            index_config: &[],
        }));
        assert_eq!(result, NOTHING);
    }

    #[test]
    fn reuse_drops_blobs_inside_a_nested_repository() {
        let dir = repo();
        let root = dir.path().to_string_lossy().into_owned();
        std::fs::create_dir_all(dir.path().join("sub").join(".git")).expect("nested");
        std::fs::write(dir.path().join("sub").join("file.txt"), "nested\n").expect("file");
        let stats = block_on(lstat_all(&root, &["sub/file.txt".to_string()]));
        let stat = stats[0].as_ref().expect("stat").stat.clone();
        let mut service = make("git");
        service.snapshots.insert(
            root.clone(),
            Snapshot {
                top_level: root.clone(),
                head: "h".to_string(),
                config: "0\0".to_string(),
                blobs: vec![UntrackedBlob {
                    path: "sub/file.txt".to_string(),
                    mode: "100644".to_string(),
                    oid: "abc".to_string(),
                    size: 7,
                    stat,
                    attributes: "a".to_string(),
                }],
                pending: Vec::new(),
            },
        );
        let result = block_on(service.reuse(ReuseInput {
            cwd: &root,
            top_level: &root,
            head: "h",
            env: &[],
            index_config: &[],
        }));
        assert_eq!(result, NOTHING);
    }
}
