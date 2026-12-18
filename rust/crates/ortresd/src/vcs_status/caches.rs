//! The caches Node keeps on its status paths, so a warm read here spawns no more
//! git than Node's: `detectionCache` (VcsDriverRegistry.ts) and, in
//! GitVcsDriverCore.ts, `repositoryPathsCache`, `primaryRemoteExistsCache`,
//! `defaultBranchCache`, `baseBranchCache` and the branch-totals failure
//! backoffs. Same keys and TTLs.
//!
//! Node also drops the primary-remote and default-branch entries after the ref
//! writes it runs itself (`invalidateStatusStaticCaches`); those do not reach here,
//! so such a change can take until the TTL, as one made in a terminal does in Node.
//! The writes ortresd runs itself drop them here (`forget_refs`).

use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

/// `DETECTION_CACHE_TTL`.
const DETECTION_TTL: Duration = Duration::from_secs(5 * 60);
/// `REPOSITORY_PATHS_CACHE_TTL`.
const REPOSITORY_PATHS_TTL: Duration = Duration::from_secs(10 * 60);
/// `STATUS_ORIGIN_EXISTS_CACHE_TTL`, `STATUS_DEFAULT_BRANCH_CACHE_TTL`, `BASE_BRANCH_CACHE_TTL`.
const STATIC_TTL: Duration = Duration::from_secs(5 * 60);
/// The capacity of each of those caches and of the failure maps.
const CAPACITY: usize = 2_048;
/// `UNTRACKED_TOTALS_RETRY_MIN_MS` and `UNTRACKED_TOTALS_RETRY_MAX_MS`.
const RETRY_MIN: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, PartialEq)]
pub struct Base {
    pub base_ref: String,
    pub comparison_ref: String,
}

struct Detected {
    expires: Instant,
    root: String,
    metadata: PathBuf,
    git_entries: Vec<bool>,
}

struct BaseEntry {
    expires: Instant,
    stamp: String,
    base: Option<Base>,
}

struct Packed {
    token: String,
    hash: String,
    names: HashSet<String>,
}

struct Backoff {
    key: String,
    count: u32,
    retry_at: Instant,
}

#[derive(Default)]
struct State {
    detection: HashMap<String, Detected>,
    common_dirs: HashMap<String, (Instant, String)>,
    primary_remote: HashMap<String, Instant>,
    default_branch: HashMap<String, (Instant, Option<String>)>,
    /// Keyed by cwd, branch and `allowRemoteOfCurrent`.
    base_branch: HashMap<(String, String, bool), BaseEntry>,
    packed_names: HashMap<String, Packed>,
    diff_failures: HashMap<String, Backoff>,
    untracked_failures: HashMap<String, Backoff>,
}

#[derive(Default)]
pub struct Caches {
    state: Mutex<State>,
}

/// Makes room the way a bounded cache does: expired entries first, then any.
fn insert<K: Eq + Hash + Clone, V>(
    map: &mut HashMap<K, V>,
    key: K,
    value: V,
    expired: impl Fn(&V) -> bool,
) {
    if !map.contains_key(&key) && map.len() >= CAPACITY {
        map.retain(|_, value| !expired(value));
        if map.len() >= CAPACITY
            && let Some(any) = map.keys().next().cloned()
        {
            map.remove(&any);
        }
    }
    map.insert(key, value);
}

fn retry_delay(count: u32) -> Duration {
    RETRY_MIN
        .saturating_mul(
            1u32.checked_shl(count.saturating_sub(1))
                .unwrap_or(u32::MAX),
        )
        .min(RETRY_MAX)
}

/// `foldersBelowRoot`: `cwd` and each folder above it up to the repository root.
fn folders_below_root(cwd: &Path, root: &Path) -> Vec<PathBuf> {
    match cwd.strip_prefix(root) {
        Ok(relative) => cwd
            .ancestors()
            .take(relative.components().count().max(1))
            .map(Path::to_path_buf)
            .collect(),
        Err(_) => vec![cwd.to_path_buf()],
    }
}

/// `readDiskState`: what a cached detection must still find on disk.
fn disk_state(cwd: &str, root: &str, metadata: &Path) -> (Vec<bool>, bool) {
    let cwd_path = Path::new(cwd);
    let entries = folders_below_root(cwd_path, Path::new(root))
        .iter()
        .map(|folder| folder.join(".git").exists())
        .collect();
    (entries, cwd_path.exists() && metadata.exists())
}

impl Caches {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A detection still on disk, as `VcsDriverRegistry.detect` keeps one.
    pub fn is_detected(&self, cwd: &str) -> bool {
        let cached = {
            let mut state = self.state();
            match state.detection.get(cwd) {
                Some(d) if d.expires > Instant::now() => {
                    Some((d.root.clone(), d.metadata.clone(), d.git_entries.clone()))
                }
                _ => {
                    state.detection.remove(cwd);
                    None
                }
            }
        };
        let Some((root, metadata, git_entries)) = cached else {
            return false;
        };
        let (entries, on_disk) = disk_state(cwd, &root, &metadata);
        let current = on_disk && entries == git_entries;
        if !current {
            self.state().detection.remove(cwd);
        }
        current
    }

    /// Only work trees are kept, as Node keeps no `null` detection.
    pub fn remember_detection(&self, cwd: &str, root: &str, common_dir_output: &str) {
        let root = super::local::native(root);
        let metadata = Path::new(cwd).join(super::local::native_relative(common_dir_output));
        let (git_entries, _) = disk_state(cwd, &root, &metadata);
        let detected = Detected {
            expires: Instant::now() + DETECTION_TTL,
            root,
            metadata,
            git_entries,
        };
        insert(
            &mut self.state().detection,
            cwd.to_string(),
            detected,
            |d| d.expires <= Instant::now(),
        );
    }

    /// The git common directory `resolveRepositoryPaths` keeps for `cwd`.
    pub fn common_dir(&self, cwd: &str) -> Option<String> {
        self.state()
            .common_dirs
            .get(cwd)
            .filter(|(expires, _)| *expires > Instant::now())
            .map(|(_, common_dir)| common_dir.clone())
    }

    pub fn remember_common_dir(&self, cwd: &str, common_dir: &str) {
        let entry = (
            Instant::now() + REPOSITORY_PATHS_TTL,
            common_dir.to_string(),
        );
        insert(
            &mut self.state().common_dirs,
            cwd.to_string(),
            entry,
            |(e, _)| *e <= Instant::now(),
        );
    }

    /// After a ref write in `cwd`: `invalidateRefs`, which drops `repositoryPaths`
    /// for `cwd` and, keyed by its common directory, the default branch and primary
    /// remote (`invalidateStatusStaticCaches`).
    pub fn forget_refs(&self, cwd: &str) {
        let mut state = self.state();
        let key = state
            .common_dirs
            .remove(cwd)
            .map_or_else(|| cwd.to_string(), |(_, common_dir)| common_dir);
        state.primary_remote.remove(&key);
        state.default_branch.remove(&key);
    }

    pub fn has_primary_remote(&self, common_dir: &str) -> bool {
        self.state()
            .primary_remote
            .get(common_dir)
            .is_some_and(|expires| *expires > Instant::now())
    }

    /// Kept only when one exists, so a remote added outside Ortres shows next read.
    pub fn remember_primary_remote(&self, common_dir: &str) {
        let expires = Instant::now() + STATIC_TTL;
        insert(
            &mut self.state().primary_remote,
            common_dir.to_string(),
            expires,
            |e| *e <= Instant::now(),
        );
    }

    pub fn default_branch(&self, common_dir: &str) -> Option<Option<String>> {
        self.state()
            .default_branch
            .get(common_dir)
            .filter(|(expires, _)| *expires > Instant::now())
            .map(|(_, branch)| branch.clone())
    }

    pub fn remember_default_branch(&self, common_dir: &str, branch: Option<String>) {
        let entry = (Instant::now() + STATIC_TTL, branch);
        insert(
            &mut self.state().default_branch,
            common_dir.to_string(),
            entry,
            |(e, _)| *e <= Instant::now(),
        );
    }

    /// The base found for `ref_name` while the inputs read `stamp`.
    pub fn base_branch(
        &self,
        cwd: &str,
        ref_name: &str,
        allow_remote_of_current: bool,
        stamp: &str,
    ) -> Option<Option<Base>> {
        let key = (
            cwd.to_string(),
            ref_name.to_string(),
            allow_remote_of_current,
        );
        let mut state = self.state();
        let entry = state.base_branch.get(&key)?;
        if entry.expires > Instant::now() && entry.stamp == stamp {
            return Some(entry.base.clone());
        }
        state.base_branch.remove(&key);
        None
    }

    /// Also kept for the other `allowRemoteOfCurrent` when the lookup never
    /// reached the branch itself, as Node's `Cache.set` does.
    pub fn remember_base_branch(
        &self,
        key: (&str, &str, bool),
        shared: bool,
        stamp: String,
        base: Option<Base>,
    ) {
        let (cwd, ref_name, allow_remote_of_current) = key;
        let flags: &[bool] = if shared {
            &[allow_remote_of_current, !allow_remote_of_current]
        } else {
            &[allow_remote_of_current]
        };
        let mut state = self.state();
        for flag in flags {
            let entry = BaseEntry {
                expires: Instant::now() + STATIC_TTL,
                stamp: stamp.clone(),
                base: base.clone(),
            };
            let key = (cwd.to_string(), ref_name.to_string(), *flag);
            insert(&mut state.base_branch, key, entry, |e| {
                e.expires <= Instant::now()
            });
        }
    }

    /// `readBaseBranchInputsStamp` after its `git config --list -z`: the ref names
    /// and remote HEADs a base lookup reads, hashed with that config.
    pub fn base_inputs_stamp(&self, config: &str, common_dir: &str) -> String {
        let common = Path::new(common_dir);
        let packed_path = common.join("packed-refs");
        let packed_token = stat_token(&packed_path);
        let reftable_token = stat_token(&common.join("reftable").join("tables.list"));
        let (packed_hash, packed_names) = {
            let mut state = self.state();
            match state.packed_names.get(common_dir) {
                Some(packed) if packed.token == packed_token => {
                    (packed.hash.clone(), packed.names.clone())
                }
                _ => {
                    drop(state);
                    let contents = if packed_token == "-" {
                        String::new()
                    } else {
                        std::fs::read_to_string(&packed_path).unwrap_or_default()
                    };
                    let names: Vec<String> = contents
                        .split('\n')
                        .map(|line| line.split_once(' ').map_or(line, |(_, name)| name))
                        .filter(|name| {
                            name.starts_with("refs/heads/") || name.starts_with("refs/remotes/")
                        })
                        .map(str::to_string)
                        .collect();
                    let hash = hex_sha256(&names.join("\0"));
                    let names: HashSet<String> = names.into_iter().collect();
                    state = self.state();
                    insert(
                        &mut state.packed_names,
                        common_dir.to_string(),
                        Packed {
                            token: packed_token,
                            hash: hash.clone(),
                            names: names.clone(),
                        },
                        |_| false,
                    );
                    (hash, names)
                }
            }
        };
        let remotes = common.join("refs").join("remotes");
        let mut directories = vec![common.join("refs").join("heads"), remotes.clone()];
        let mut loose = Vec::new();
        let mut remote_heads = Vec::new();
        let mut at = 0;
        while let Some(directory) = directories.get(at).cloned() {
            at += 1;
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    directories.push(path);
                    continue;
                }
                let Ok(relative) = path.strip_prefix(common) else {
                    continue;
                };
                let name = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                if !packed_names.contains(&name) {
                    loose.push(name);
                }
                if entry.file_name() == "HEAD"
                    && directory != remotes
                    && directory.starts_with(&remotes)
                {
                    let target = std::fs::read_to_string(&path).unwrap_or_else(|_| "-".into());
                    remote_heads.push(format!("{}={target}", path.display()));
                }
            }
        }
        let mut parts = vec![config.to_string(), packed_hash, reftable_token];
        parts.extend(loose);
        parts.extend(remote_heads);
        hex_sha256(&parts.join("\0"))
    }

    /// Whether the totals diff for `key` (HEAD and merge base) is still backing off.
    pub fn diff_backing_off(&self, cwd: &str, key: Option<&str>) -> bool {
        backing_off(&self.state().diff_failures, cwd, key)
    }

    pub fn diff_failed(&self, cwd: &str, key: &str) {
        failed(&mut self.state().diff_failures, cwd, key);
    }

    pub fn diff_succeeded(&self, cwd: &str) {
        self.state().diff_failures.remove(cwd);
    }

    /// Whether counting the untracked files under `roots` is still backing off.
    pub fn untracked_backing_off(&self, cwd: &str, roots: &str) -> bool {
        backing_off(&self.state().untracked_failures, cwd, Some(roots))
    }

    pub fn untracked_failed(&self, cwd: &str, roots: &str) {
        failed(&mut self.state().untracked_failures, cwd, roots);
    }

    pub fn untracked_succeeded(&self, cwd: &str) {
        self.state().untracked_failures.remove(cwd);
    }
}

fn backing_off(failures: &HashMap<String, Backoff>, cwd: &str, key: Option<&str>) -> bool {
    failures
        .get(cwd)
        .is_some_and(|f| Some(f.key.as_str()) == key && Instant::now() < f.retry_at)
}

fn failed(failures: &mut HashMap<String, Backoff>, cwd: &str, key: &str) {
    let count = match failures.get(cwd) {
        Some(previous) if previous.key == key => previous.count.saturating_add(1),
        _ => 1,
    };
    failures.remove(cwd);
    let backoff = Backoff {
        key: key.to_string(),
        count,
        retry_at: Instant::now() + retry_delay(count),
    };
    insert(failures, cwd.to_string(), backoff, |_| false);
}

/// `statToken`: identity, size and modification time, or `-` when missing.
fn stat_token(path: &Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return "-".into();
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    format!("{}:{}:{modified}", identity(&meta), meta.len())
}

#[cfg(unix)]
fn identity(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::ino(meta)
}

#[cfg(not(unix))]
fn identity(meta: &std::fs::Metadata) -> u64 {
    // No stable file index on Windows; creation time tells a replaced file apart.
    meta.created()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos() as u64)
}

fn hex_sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backs_off_failed_totals_by_doubling_delays() {
        assert_eq!(retry_delay(1), Duration::from_secs(60));
        assert_eq!(retry_delay(2), Duration::from_secs(120));
        assert_eq!(retry_delay(6), Duration::from_secs(30 * 60));
        assert_eq!(retry_delay(40), Duration::from_secs(30 * 60));
        let caches = Caches::default();
        caches.diff_failed("/w", "head\0base");
        assert!(caches.diff_backing_off("/w", Some("head\0base")));
        // A moved HEAD or merge base diffs again.
        assert!(!caches.diff_backing_off("/w", Some("moved\0base")));
        assert!(!caches.diff_backing_off("/w", None));
        caches.diff_succeeded("/w");
        assert!(!caches.diff_backing_off("/w", Some("head\0base")));
        caches.untracked_failed("/w", "a\0b");
        assert!(caches.untracked_backing_off("/w", "a\0b"));
        assert!(!caches.untracked_backing_off("/w", "a"));
    }

    #[test]
    fn keeps_only_a_primary_remote_that_exists_and_bases_under_one_stamp() {
        let caches = Caches::default();
        assert!(!caches.has_primary_remote("/c"));
        caches.remember_primary_remote("/c");
        assert!(caches.has_primary_remote("/c"));
        assert_eq!(caches.default_branch("/c"), None);
        caches.remember_default_branch("/c", None);
        assert_eq!(caches.default_branch("/c"), Some(None));
        let base = Base {
            base_ref: "origin/main".into(),
            comparison_ref: "refs/remotes/origin/main".into(),
        };
        let feature = ("/w", "feature", true);
        caches.remember_base_branch(feature, false, "one".into(), Some(base.clone()));
        assert_eq!(caches.base_branch("/w", "feature", false, "one"), None);
        assert_eq!(
            caches.base_branch("/w", "feature", true, "one"),
            Some(Some(base.clone()))
        );
        // Changed inputs drop the entry.
        assert_eq!(caches.base_branch("/w", "feature", true, "two"), None);
        assert_eq!(caches.base_branch("/w", "feature", true, "one"), None);
        // A base that never depended on the branch's own remote serves both lookups.
        caches.remember_base_branch(
            ("/w", "next", false),
            true,
            "one".into(),
            Some(base.clone()),
        );
        assert_eq!(
            caches.base_branch("/w", "next", true, "one"),
            Some(Some(base))
        );
        assert_eq!(caches.common_dir("/w"), None);
        caches.remember_common_dir("/w", "/w/.git");
        assert_eq!(caches.common_dir("/w").as_deref(), Some("/w/.git"));
    }

    #[test]
    fn a_detection_lasts_while_its_repository_stays_on_disk() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let root = dir.path().join("repo");
        let nested = root.join("src");
        std::fs::create_dir_all(root.join(".git")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&nested).map_err(|e| e.to_string())?;
        let cwd = nested.to_string_lossy().into_owned();
        let caches = Caches::default();
        assert!(!caches.is_detected(&cwd));
        let common = root.join(".git").to_string_lossy().into_owned();
        caches.remember_detection(&cwd, &root.to_string_lossy(), &common);
        assert!(caches.is_detected(&cwd));
        // A repository nested below the old root changes what detection would find.
        std::fs::create_dir(nested.join(".git")).map_err(|e| e.to_string())?;
        assert!(!caches.is_detected(&cwd));
        Ok(())
    }
}
