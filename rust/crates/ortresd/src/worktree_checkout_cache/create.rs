//! Making a worktree from a cached checkout.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::changes::{Changes, fold_case, parent_directories};
use super::files::{self, Restated};
use super::index_stat::Kind;
use super::{CacheEntry, Repository, WorktreeCheckoutCache, git_output, list_entries, run_of};
use crate::git_command_error::{plain_error, utf16_len};
use crate::git_execute::{GitFailure, execute_git};
use crate::project::project_service::blocking;

const NULL_OID: &str = "0000000000000000000000000000000000000000";
/// Under this many changed files either way takes about as long.
const ALWAYS_MOVE_CHANGED_FILES: usize = 1000;

/// What one worktree is made from.
pub struct CacheCreate<'a> {
    pub git: &'a str,
    pub cwd: &'a str,
    /// Absolute.
    pub worktree_path: &'a str,
    pub ref_name: &'a str,
    pub checkout_workers: &'a str,
    pub lock_reason: Option<&'a str>,
    /// No caller cleans up after a dropped creation, so a drop here does.
    pub clean_if_dropped: bool,
}

/// Removes a registered worktree whose creation was dropped before its files were all there.
struct RemoveIfDropped {
    git: String,
    cwd: String,
    worktree_path: String,
    locked: bool,
    armed: bool,
}

impl Drop for RemoveIfDropped {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (git, cwd, path) = (
            self.git.clone(),
            self.cwd.clone(),
            self.worktree_path.clone(),
        );
        let locked = self.locked;
        std::thread::spawn(move || {
            let run = |args: &[&str]| {
                std::process::Command::new(&git)
                    .args(args)
                    .current_dir(&cwd)
                    .output()
            };
            if locked {
                let _ = run(&["worktree", "unlock", "--", &path]);
            }
            let _ = run(&["worktree", "remove", "--force", "--", &path]);
        });
    }
}

/// `read-tree -m -u` takes about twice as long to replace a file as a checkout takes to write one,
/// so from a third of the cached files on, `git worktree add` is faster than clone and move.
fn faster_to_check_out(changed: usize, entry: &CacheEntry) -> bool {
    changed > ALWAYS_MOVE_CHANGED_FILES
        && files::index_entry_count(&entry.directory.join("index"))
            .is_some_and(|cached| changed > cached / 3)
}

/// The names in `worktree_path` come with the cached tree, and `added` would land on one of them,
/// or keep the cached spelling of a folder.
fn lands_on_kept(restated: &Restated, changes: &Changes) -> bool {
    let deleted: HashSet<&str> = changes.deleted.iter().map(String::as_str).collect();
    let kept = || {
        (restated.paths.iter().zip(&restated.stats))
            .filter(|(path, _)| !deleted.contains(path.as_str()))
    };
    // On a case-insensitive volume an added path can land on a file the cached tree kept.
    let mut names: HashSet<String> = kept().map(|(path, _)| fold_case(path)).collect();
    // A new folder whose name differs only in case would keep the cached spelling.
    let mut folders = parent_directories(kept().map(|(path, _)| path.as_str()));
    folders.extend(
        kept()
            .filter(|(_, stat)| stat.is_some_and(|stat| stat.kind == Kind::Directory))
            .map(|(path, _)| path.clone()),
    );
    let mut spellings: HashMap<String, String> = folders
        .into_iter()
        .map(|folder| (fold_case(&folder), folder))
        .collect();
    for file in &changes.added {
        if !names.insert(fold_case(file)) {
            return true;
        }
        for folder in parent_directories([file.as_str()]) {
            let existing = spellings.entry(fold_case(&folder));
            if *existing.or_insert_with(|| folder.clone()) != folder {
                return true;
            }
        }
    }
    false
}

fn git_dir_of(worktree_path: &Path) -> Result<PathBuf, String> {
    let contents = std::fs::read_to_string(worktree_path.join(".git"))
        .map_err(|error| format!("could not read the worktree's .git file: {error}"))?;
    let git_dir = contents
        .lines()
        .find_map(|line| line.strip_prefix("gitdir: "))
        .ok_or_else(|| format!("{} is not a linked worktree", worktree_path.display()))?;
    Ok(worktree_path.join(git_dir.trim()))
}

/// A cached file changed after Git wrote it; never hand it out again.
async fn reject(entry: &CacheEntry) {
    let directory = entry.directory.clone();
    tracing::warn!(directory = %directory.display(), "worktree checkout cache entry changed; discarding it");
    blocking(move || files::discard(&directory)).await;
}

async fn unchanged(entry: &CacheEntry) -> bool {
    let directory = entry.directory.clone();
    blocking(move || files::directories_unchanged(&directory)).await
}

impl WorktreeCheckoutCache {
    /// Creates the worktree from the cache. `false` means nothing was created and the caller
    /// should run `git worktree add`; any partial worktree has been removed again. The error is a
    /// `GitCommandError`.
    pub async fn create(&self, input: CacheCreate<'_>) -> Result<bool, Value> {
        let CacheCreate {
            git,
            cwd,
            worktree_path,
            ref_name,
            lock_reason,
            ..
        } = input;
        if !self.git_supported(git).await {
            return Ok(false);
        }
        let Some(requested) = self.describe(git, cwd, ref_name).await else {
            return Ok(false);
        };
        let entries = list_entries(&requested.bucket);
        if entries.is_empty() {
            return Ok(false);
        }
        // A clone only works within one volume.
        let Some(parent) = Path::new(worktree_path).parent() else {
            return Ok(false);
        };
        let _ = std::fs::create_dir_all(parent);
        if !files::same_volume(&requested.bucket, parent) {
            return Ok(false);
        }

        let mut add = vec!["worktree", "add", "--no-checkout"];
        if let Some(reason) = lock_reason {
            add.extend(["--lock", "--reason", reason]);
        }
        add.extend(["--", worktree_path, ref_name]);
        if git_output(git, "register", cwd, &add, &[]).await.is_none() {
            return Ok(false);
        }
        let mut dropped = RemoveIfDropped {
            git: git.to_owned(),
            cwd: cwd.to_owned(),
            worktree_path: worktree_path.to_owned(),
            locked: lock_reason.is_some(),
            armed: input.clean_if_dropped,
        };
        let populated = self.populate(&input, &requested, &entries).await;
        let target = populated.unwrap_or_else(|cause| {
            tracing::warn!(
                cause,
                "worktree checkout cache failed; using git worktree add"
            );
            None
        });
        let Some(target) = target else {
            if lock_reason.is_some() {
                let unlock = ["worktree", "unlock", "--", worktree_path];
                git_output(git, "unlockRollback", cwd, &unlock, &[]).await;
            }
            let remove = ["worktree", "remove", "--force", "--", worktree_path];
            if git_output(git, "rollback", cwd, &remove, &[])
                .await
                .is_none()
            {
                tracing::warn!(
                    worktree_path,
                    "could not remove a partially created worktree"
                );
            }
            dropped.armed = false;
            return Ok(false);
        };
        dropped.armed = false;
        run_post_checkout(git, cwd, worktree_path, &target.commit).await?;
        Ok(true)
    }

    /// `None` when Git has to check out instead.
    async fn populate(
        &self,
        input: &CacheCreate<'_>,
        requested: &Repository,
        entries: &[CacheEntry],
    ) -> Result<Option<Repository>, String> {
        let (git, worktree_path) = (input.git, input.worktree_path);
        // What Git checked out, which can differ from `requested` when a tag shares the branch
        // name.
        let Some(target) = self.describe(git, worktree_path, "HEAD").await else {
            return Ok(None);
        };
        if target.index_hook.exists() {
            return Ok(None);
        }
        let Some(fingerprint) = self
            .fingerprint(git, worktree_path, &target.common_dir)
            .await
        else {
            return Ok(None);
        };
        let compatible: Vec<&CacheEntry> = entries
            .iter()
            .filter(|entry| entry.fingerprint == fingerprint)
            .collect();
        let mut base = compatible
            .iter()
            .find(|entry| entry.tree == target.tree)
            .copied();
        let mut changes = None;
        if base.is_none() {
            for entry in compatible {
                let found = self
                    .changed_paths(git, worktree_path, &entry.tree, &target.tree)
                    .await;
                if let Some(found) = found.filter(|changes| {
                    !changes.attributes && !faster_to_check_out(changes.count, entry)
                }) {
                    (base, changes) = (Some(entry), Some(found));
                    break;
                }
            }
        }
        let Some(base) = base else {
            return Ok(None);
        };
        if !unchanged(base).await {
            reject(base).await;
            return Ok(None);
        }
        files::touch(&base.directory);
        files::touch(&requested.bucket);

        let cached = base.directory.join("files");
        let Some(clone) = &self.clone else {
            return Ok(None);
        };
        // The worktree folder already holds Git's `.git` file, so its entries are cloned one by
        // one.
        for name in files::names(&cached).map_err(|error| error.to_string())? {
            let source = cached.join(&name).to_string_lossy().into_owned();
            let destination = Path::new(worktree_path).join(&name);
            let cloned = clone(source, destination.to_string_lossy().into_owned()).await;
            cloned.map_err(|error| error.message())?;
        }
        // Checked again: a file added during the clone would otherwise come along unnoticed.
        if !unchanged(base).await {
            reject(base).await;
            return Ok(None);
        }
        // A tracked hooks folder only exists once the files do; Git would have run this hook.
        if target.index_hook.exists() {
            return Ok(None);
        }
        let source = base.directory.join("index");
        let index = git_dir_of(Path::new(worktree_path))?.join("index");
        let root = PathBuf::from(worktree_path);
        let restated = blocking(move || files::restate(&source, &index, &root, true)).await?;
        let Some(restated) = restated else {
            reject(base).await;
            return Ok(None);
        };
        let Some(changes) = changes.filter(|_| base.tree != target.tree) else {
            return Ok(Some(target));
        };
        if lands_on_kept(&restated, &changes) {
            return Ok(None);
        }
        // A smudge filter run here would see the cached index, not the one Git builds from
        // scratch.
        if self
            .writes_with_filter(git, worktree_path, &changes.written)
            .await
        {
            return Ok(None);
        }
        // Hooks off: a hook the move adds runs with Git's checkout environment there, so its
        // presence afterwards means the caller falls back to that checkout.
        let workers = format!("checkout.workers={}", input.checkout_workers);
        let update = [
            "-c",
            &workers,
            "-c",
            "core.hooksPath=/dev/null",
            "read-tree",
            "-m",
            "-u",
            &base.tree,
            &target.tree,
        ];
        let moved = git_output(git, "update", worktree_path, &update, &[]).await;
        if moved.is_none() || target.index_hook.exists() {
            return Ok(None);
        }
        Ok(Some(target))
    }
}

/// `git worktree add --no-checkout` skips this hook; a normal add runs it.
async fn run_post_checkout(
    git: &str,
    cwd: &str,
    worktree_path: &str,
    commit: &str,
) -> Result<(), Value> {
    let args = [
        "hook",
        "run",
        "--ignore-missing",
        "post-checkout",
        "--",
        NULL_OID,
        commit,
        "1",
    ];
    let env = [("LANGUAGE", "C".to_owned())];
    let mut run = run_of("postCheckout", worktree_path, &args, &env);
    run.operation = "GitVcsDriver.createWorktree.postCheckout";
    let failed = |detail: &str| {
        plain_error(
            "GitVcsDriver.createWorktree",
            "git worktree add",
            cwd,
            detail,
        )
    };
    let hook = execute_git(git, &run).await.map_err(|error| match error {
        GitFailure::Error(error) => error,
        GitFailure::HandBack => failed("Failed to spawn Git process."),
    })?;
    if hook.exit_code == Some(0) {
        return Ok(());
    }
    let mut error = failed("git worktree add failed: the post-checkout hook failed");
    if let Some(exit_code) = hook.exit_code {
        error["exitCode"] = exit_code.into();
    }
    error["stderrLength"] = utf16_len(&hook.stderr).into();
    Err(error)
}
