//! `apps/server/src/vcs/worktreeCheckoutCache.ts`, the setting `fastWorktreeCheckout`: clones a
//! private, Git-written checkout with APFS copy-on-write, then rewrites the index's stat data so
//! Git trusts the clones without re-reading them. An older cached checkout is moved to the
//! requested tree with `read-tree -m -u`.
//!
//! The folder layout and file formats are the ones the Node server wrote.

mod build;
mod changes;
mod create;
mod files;
mod index_stat;
#[cfg(all(test, target_os = "macos"))]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

pub use create::CacheCreate;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, watch};
use tokio::task::JoinHandle;

use crate::checkout_cloner::{self, CheckoutCloner};
use crate::git_execute::{GitRun, execute_git};
use crate::project::project_service::blocking;

/// Keeps cache indexes in the one format the stat rewriter reads.
const CACHE_INDEX_CONFIG: [&str; 16] = [
    "-c",
    "index.version=2",
    "-c",
    "index.skipHash=false",
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.untrackedCache=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.sparseCheckout=false",
    // Private builds must not run the repository's hooks.
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "checkout.workers=0",
];
/// 2.42 names its system attributes file, which the fingerprint needs; `git hook run` is from 2.36.
const MIN_GIT: (u32, u32) = (2, 42);
/// Settings that change what a checkout writes. Read in the new worktree, so conditional includes
/// apply.
const CHECKOUT_CONFIG: &str = "^(core\\.(autocrlf|eol|symlinks|safecrlf|checkroundtripencoding|precomposeunicode|ignorecase|filemode|attributesfile|sparsecheckout)|filter\\.|lfs\\.|extensions\\.)";

/// A run that hands its caller nothing but the output of a success, with no deadline.
fn run_of<'a>(
    operation: &'static str,
    cwd: &'a str,
    args: &[&str],
    env: &[(&str, String)],
) -> GitRun<'a> {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect();
    let mut run = GitRun::new(operation, cwd, args);
    run.env = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    run.allow_non_zero_exit = true;
    run.timeout = None;
    run
}

async fn succeeded(git: &str, run: &GitRun<'_>) -> Option<String> {
    let result = execute_git(git, run).await.ok()?;
    (result.exit_code == Some(0)).then_some(result.stdout)
}

async fn git_output(
    git: &str,
    operation: &'static str,
    cwd: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Option<String> {
    succeeded(git, &run_of(operation, cwd, args, env)).await
}

/// A checkout's repository and the commit asked about.
struct Repository {
    common_dir: PathBuf,
    commit: String,
    tree: String,
    index_hook: PathBuf,
    bucket: PathBuf,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    directory: PathBuf,
    tree: String,
    fingerprint: String,
    modified: SystemTime,
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `<tree>-<fingerprint>`: checkouts of one tree under different settings never replace each
/// other.
fn entry_name(name: &str) -> Option<(&str, &str)> {
    let (tree, fingerprint) = name.split_once('-')?;
    (is_hex(tree, 40) && is_hex(fingerprint, 16)).then_some((tree, fingerprint))
}

/// The cached checkouts of one repository, newest use first.
fn list_entries(bucket: &Path) -> Vec<CacheEntry> {
    let mut entries: Vec<CacheEntry> = files::names(bucket)
        .unwrap_or_default()
        .iter()
        .filter_map(|name| {
            let (tree, fingerprint) = entry_name(name)?;
            let directory = bucket.join(name);
            std::fs::metadata(&directory).ok()?;
            Some(CacheEntry {
                modified: files::modified(&directory).unwrap_or(SystemTime::UNIX_EPOCH),
                tree: tree.to_owned(),
                fingerprint: fingerprint.to_owned(),
                directory,
            })
        })
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.modified));
    entries
}

fn hex16(digest: Sha256) -> String {
    let mut text = hex::encode(digest.finalize());
    text.truncate(16);
    text
}

pub struct WorktreeCheckoutCache {
    cache_dir: PathBuf,
    home: String,
    /// `XDG_CONFIG_HOME`.
    config_home: Option<String>,
    clone: CheckoutCloner,
    builds: tokio::sync::Mutex<()>,
    pending_builds: watch::Sender<HashSet<String>>,
    /// Bumped by `clear`, so a build that started before it does not publish its result.
    generation: AtomicU64,
    git_supported: OnceCell<bool>,
    /// Empty when `GIT_ATTR_NOSYSTEM` turns the system attributes file off.
    system_attributes: OnceCell<Option<String>>,
}

impl WorktreeCheckoutCache {
    /// `None` where the platform cannot clone a folder.
    pub fn new(cache_dir: PathBuf, home: String) -> Option<Arc<Self>> {
        let clone = checkout_cloner::layer();
        clone.as_ref()?;
        Some(Arc::new(Self {
            cache_dir,
            home,
            config_home: std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|value| !value.is_empty()),
            clone,
            builds: tokio::sync::Mutex::default(),
            pending_builds: watch::Sender::new(HashSet::new()),
            generation: AtomicU64::new(0),
            git_supported: OnceCell::new(),
            system_attributes: OnceCell::new(),
        }))
    }

    async fn git_supported(&self, git: &str) -> bool {
        let supported = self.git_supported.get_or_init(async || {
            let stdout = git_output(git, "version", &self.home, &["version"], &[]).await;
            stdout.is_some_and(|stdout| {
                let version = stdout.split_once("git version ").and_then(|(_, rest)| {
                    let mut numbers = rest.split(|c: char| !c.is_ascii_digit());
                    let major = numbers.next()?.parse::<u32>().ok()?;
                    Some((major, numbers.next()?.parse::<u32>().ok()?))
                });
                version.is_some_and(|version| version >= MIN_GIT)
            })
        });
        *supported.await
    }

    async fn describe(&self, git: &str, cwd: &str, rev: &str) -> Option<Repository> {
        let commit = format!("{rev}^{{commit}}");
        let tree = format!("{rev}^{{tree}}");
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
            "--show-object-format",
            "--git-path",
            "hooks/post-index-change",
            &commit,
            &tree,
        ];
        let stdout = git_output(git, "describe", cwd, &args, &[]).await?;
        let mut lines = stdout.trim().split('\n');
        let (common_dir, object_format) = (lines.next()?, lines.next()?);
        let (index_hook, commit, tree) = (lines.next()?, lines.next()?, lines.next()?);
        if common_dir.is_empty() || object_format != "sha1" || !is_hex(tree, 40) {
            return None;
        }
        let real_common_dir = ortres_fs::read_file::node_realpath(common_dir)
            .unwrap_or_else(|_| common_dir.to_owned());
        let repository_key = hex16(Sha256::new_with_prefix(real_common_dir));
        Some(Repository {
            common_dir: PathBuf::from(common_dir),
            commit: commit.to_owned(),
            tree: tree.to_owned(),
            index_hook: Path::new(cwd).join(index_hook),
            bucket: self.cache_dir.join(repository_key),
        })
    }

    /// `None` for setups the cache cannot reproduce, such as sparse checkouts.
    async fn fingerprint(&self, git: &str, cwd: &str, common_dir: &Path) -> Option<String> {
        let args = ["config", "--null", "--get-regexp", CHECKOUT_CONFIG];
        let config = git_output(git, "fingerprint", cwd, &args, &[])
            .await
            .unwrap_or_default();
        let last = |wanted: &str| {
            config
                .split('\0')
                .filter(|pair| !pair.is_empty())
                .map(|pair| pair.split_once('\n').unwrap_or((pair, "")))
                .filter(|(key, _)| *key == wanted)
                .map(|(_, value)| value)
                .next_back()
        };
        if let Some(sparse) = last("core.sparsecheckout")
            && !["false", "no", "off", "0"].contains(&sparse.to_lowercase().as_str())
        {
            return None;
        }
        let attributes_file =
            last("core.attributesfile").map(|file| match file.strip_prefix('~') {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                    format!("{}{rest}", self.home)
                }
                _ => file.to_owned(),
            });
        // Git reads a relative path from each checkout, which differs between the cache and the
        // worktree.
        if let Some(file) = &attributes_file
            && !Path::new(file).is_absolute()
        {
            return None;
        }
        let system = self.system_attributes.get_or_init(async || {
            let args = ["var", "GIT_ATTR_SYSTEM"];
            let stdout = git_output(git, "systemAttributes", &self.home, &args, &[]).await?;
            Some(stdout.trim().to_owned()).filter(|path| !path.is_empty())
        });
        let global = attributes_file.map(PathBuf::from).unwrap_or_else(|| {
            let config_home = self.config_home.clone().map(PathBuf::from);
            config_home
                .unwrap_or_else(|| Path::new(&self.home).join(".config"))
                .join("git/attributes")
        });
        let attribute_paths = system
            .await
            .iter()
            .map(PathBuf::from)
            .chain([common_dir.join("info/attributes"), global]);
        let mut hash = Sha256::new_with_prefix(&config);
        for file in attribute_paths {
            let contents = std::fs::read(file).unwrap_or_default();
            let text = String::from_utf8_lossy(&contents);
            hash.update(b"\0");
            hash.update(text.strip_prefix('\u{feff}').unwrap_or(&text).as_bytes());
        }
        Some(hex16(hash))
    }

    /// Pass to `schedule` from before a checkout starts.
    pub fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Caches the worktree's checkout in the background, so the next worktree can clone it.
    pub fn schedule(self: &Arc<Self>, git: &str, worktree_path: &str, generation: u64) {
        let added = self
            .pending_builds
            .send_if_modified(|pending| pending.insert(worktree_path.to_owned()));
        if !added {
            return;
        }
        let (cache, git, worktree_path) =
            (Arc::clone(self), git.to_owned(), worktree_path.to_owned());
        tokio::spawn(async move {
            let built = {
                let _turn = cache.builds.lock().await;
                cache.build(&git, &worktree_path, generation).await
            };
            if let Err(cause) = built {
                tracing::warn!(worktree_path, cause, "worktree checkout cache build failed");
            }
            cache.pending_builds.send_modify(|pending| {
                pending.remove(&worktree_path);
            });
        });
    }

    /// Deletes every cached checkout in the background; builds already running are dropped.
    pub fn clear(self: &Arc<Self>) -> Option<JoinHandle<()>> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if !self.cache_dir.exists() {
            return None;
        }
        let cache = Arc::clone(self);
        Some(tokio::spawn(async move {
            let _turn = cache.builds.lock().await;
            let cache_dir = cache.cache_dir.clone();
            blocking(move || files::discard(&cache_dir)).await;
        }))
    }

    /// Until the scheduled builds are over.
    #[cfg(all(test, target_os = "macos"))]
    async fn idle(&self) {
        let mut pending = self.pending_builds.subscribe();
        let _ = pending.wait_for(HashSet::is_empty).await;
    }
}
