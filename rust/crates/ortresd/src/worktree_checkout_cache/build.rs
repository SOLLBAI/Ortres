//! Writing a checkout into the cache.

use std::path::Path;
use std::time::{Duration, SystemTime};

use super::files;
use super::{
    CACHE_INDEX_CONFIG, CacheEntry, Repository, WorktreeCheckoutCache, entry_name, git_output,
    list_entries,
};
use crate::project::project_service::blocking;

const KEEP_PER_REPOSITORY: usize = 3;
/// Moving a cached checkout costs about 0.1 ms per changed file when a worktree is created, while
/// replacing it means writing and later deleting a whole checkout, which slows the next clone.
const REBUILD_AFTER_CHANGED_FILES: usize = 500;
const UNUSED_REPOSITORY: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Older leftovers came from a crash, not from work in progress. A full build of a huge
/// repository can take minutes, and its staging folder's own mtime does not change while files
/// land inside.
const ABANDONED_STAGING: Duration = Duration::from_secs(24 * 60 * 60);
const ABANDONED_TRASH: Duration = Duration::from_secs(10 * 60);

/// Removes crash leftovers of one repository's folder.
fn sweep_bucket(bucket: &Path) -> Result<(), String> {
    for name in files::names(bucket).map_err(|error| error.to_string())? {
        if entry_name(&name).is_none() {
            let age = if name.contains(".trash-") {
                ABANDONED_TRASH
            } else {
                ABANDONED_STAGING
            };
            files::remove_if_abandoned(&bucket.join(&name), age);
        }
    }
    Ok(())
}

/// Keeps the newest checkouts of `bucket`, and drops repositories nobody used for a month.
fn prune(cache_dir: &Path, bucket: &Path) -> Result<(), String> {
    for entry in list_entries(bucket).into_iter().skip(KEEP_PER_REPOSITORY) {
        files::discard(&entry.directory);
    }
    let now = SystemTime::now();
    for name in files::names(cache_dir).map_err(|error| error.to_string())? {
        let other = cache_dir.join(&name);
        if other == bucket {
            continue;
        }
        if name.contains(".trash-") {
            files::remove_if_abandoned(&other, ABANDONED_TRASH);
            continue;
        }
        let unused = files::modified(&other)
            .and_then(|used| now.duration_since(used).ok())
            .is_some_and(|age| age > UNUSED_REPOSITORY);
        if unused {
            files::discard(&other);
        }
    }
    Ok(())
}

impl WorktreeCheckoutCache {
    /// Caches the tree checked out in `worktree_path`, unless a cached checkout is already close
    /// to it. `generation` is from before the worktree was checked out, so a `clear` during the
    /// checkout also counts.
    pub(super) async fn build(
        &self,
        git: &str,
        worktree_path: &str,
        generation: u64,
    ) -> Result<(), String> {
        if !self.git_supported(git).await {
            return Ok(());
        }
        let Some(target) = self.describe(git, worktree_path, "HEAD").await else {
            return Ok(());
        };
        let Some(fingerprint) = self
            .fingerprint(git, worktree_path, &target.common_dir)
            .await
        else {
            return Ok(());
        };
        let entry_name = format!("{}-{fingerprint}", target.tree);
        std::fs::create_dir_all(&target.bucket).map_err(|error| error.to_string())?;
        let compatible: Vec<CacheEntry> = list_entries(&target.bucket)
            .into_iter()
            .filter(|entry| entry.fingerprint == fingerprint)
            .collect();
        if compatible.iter().any(|entry| entry.tree == target.tree) {
            return Ok(());
        }
        // Skip when a cached checkout is close enough to move forward cheaply.
        let mut base = None;
        for entry in &compatible {
            let changes = self
                .changed_paths(git, worktree_path, &entry.tree, &target.tree)
                .await;
            let Some(changes) = changes.filter(|changes| !changes.attributes) else {
                continue;
            };
            if changes.count < REBUILD_AFTER_CHANGED_FILES {
                return Ok(());
            }
            base.get_or_insert(entry);
        }
        if self
            .uses_filter(git, worktree_path, &target.bucket, &target.tree)
            .await
        {
            return Ok(());
        }

        let bucket = target.bucket.clone();
        blocking(move || sweep_bucket(&bucket)).await?;
        let staging = target
            .bucket
            .join(format!(".staging-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&staging).map_err(|error| error.to_string())?;
        let staged = self
            .stage(git, worktree_path, &target, base, &staging)
            .await
            .and_then(|()| {
                if self.current_generation() != generation {
                    return Err("the cache was cleared".to_owned());
                }
                std::fs::rename(&staging, target.bucket.join(&entry_name))
                    .map_err(|error| error.to_string())
            });
        if let Err(cause) = staged {
            blocking(move || files::discard(&staging)).await;
            return Err(cause);
        }

        files::touch(&target.bucket);
        let cache_dir = self.cache_dir.clone();
        blocking(move || prune(&cache_dir, &target.bucket)).await
    }

    /// Writes the checkout of `target` into `staging`, moving `base` there when that works.
    async fn stage(
        &self,
        git: &str,
        worktree_path: &str,
        target: &Repository,
        base: Option<&CacheEntry>,
        staging: &Path,
    ) -> Result<(), String> {
        let staging_files = staging.join("files");
        let staging_index = staging.join("index");
        let work_tree = format!("--work-tree={}", staging_files.to_string_lossy());
        let env = [(
            "GIT_INDEX_FILE",
            staging_index.to_string_lossy().into_owned(),
        )];
        let with_index = async |args: &[&str]| {
            let args = [&CACHE_INDEX_CONFIG[..], &[work_tree.as_str()], args].concat();
            git_output(git, "build", worktree_path, &args, &env).await
        };
        let restate = |source: &Path, verify: bool| {
            let (source, index) = (source.to_path_buf(), staging_index.clone());
            let root = staging_files.clone();
            blocking(move || files::restate(&source, &index, &root, verify))
        };

        let mut built = false;
        if let (Some(from), Some(clone)) = (base, &self.clone)
            && files::directories_unchanged(&from.directory)
        {
            let moved = async {
                let source = from.directory.join("files").to_string_lossy().into_owned();
                let destination = staging_files.to_string_lossy().into_owned();
                clone(source, destination).await.ok()?;
                if !files::directories_unchanged(&from.directory) {
                    return None;
                }
                let restated = restate(&from.directory.join("index"), true).await;
                restated.ok()??;
                with_index(&["read-tree", "-m", "-u", &from.tree, &target.tree]).await
            };
            built = moved.await.is_some();
            if !built {
                let (files_left, index_left) = (staging_files.clone(), staging_index.clone());
                blocking(move || {
                    let _ = std::fs::remove_dir_all(files_left);
                    let _ = std::fs::remove_file(index_left);
                })
                .await;
            }
        }
        if !built {
            std::fs::create_dir(&staging_files).map_err(|error| error.to_string())?;
            let read = with_index(&["read-tree", "--reset", "-u", &target.tree]).await;
            read.ok_or("git read-tree failed")?;
        }
        // Record the files' own stat data; Git leaves racily written entries for a later re-read.
        let recorded = restate(&staging_index, false).await?;
        let recorded =
            recorded.ok_or("the cache index has an unsupported format or colliding paths")?;
        let staging = staging.to_path_buf();
        blocking(move || files::record_directories(&staging, &recorded)).await
    }
}
