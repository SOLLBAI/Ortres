#![allow(dead_code)]

//! The part of `checkpoints` in `apps/server/src/vcs/GitVcsDriver.ts` that writes: it captures a
//! folder into a hidden ref, restores the folder from it and deletes it. Reading checkpoints
//! (`diffCheckpoints`, `listAuthoredPaths`) is in `turn_diff` and `turn_diff_authored`.
//!
//! Not connected to the app: a rollback takes it as its `CheckpointStore`.

mod capture;
mod checkpoint_untracked_blobs;
mod clean_head;
mod file_work;
mod publish;
mod repository;
mod restore;
mod run;
mod stage;
#[cfg(test)]
mod test_repository;
mod turn_start;

use std::sync::Arc;

use checkpoint_untracked_blobs::UntrackedBlobs;
pub use clean_head::CaptureHeadInput;
use clean_head::UnflaggedIndexes;
pub use file_work::off_thread;
use ortres_shared::host_process;
use publish::Link;
use tokio::sync::Semaphore;

use crate::vcs_process::VCS_PROCESS_CONCURRENCY;

/// `VcsProcess.CHECKPOINT_CAPTURE_OPERATION`.
const CAPTURE_OPERATION: &str = "GitVcsDriver.checkpoints.captureCheckpoint";
const WORKSPACE_FILES_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// `checkpoints` of one Git driver.
pub struct GitCheckpoints {
    git: String,
    /// `process.platform`.
    platform: &'static str,
    processes: Semaphore,
    /// How a finished object gets its name in the repository (`FileSystem.link`).
    link: Link,
    untracked_blobs: UntrackedBlobs,
    unflagged_indexes: UnflaggedIndexes,
    /// Milliseconds since 1970 (`Clock.currentTimeMillis`).
    now_ms: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl GitCheckpoints {
    /// `git` is the executable (`VcsState::git()`).
    pub fn new(git: &str) -> Self {
        Self {
            git: git.to_owned(),
            platform: host_process::platform(),
            processes: Semaphore::new(VCS_PROCESS_CONCURRENCY),
            link: Arc::new(|from, to| std::fs::hard_link(from, to)),
            untracked_blobs: UntrackedBlobs::default(),
            unflagged_indexes: UnflaggedIndexes::default(),
            now_ms: Box::new(now_ms),
        }
    }
}

fn now_ms() -> i64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |since| {
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    })
}

/// `CaptureCheckpointInput`.
#[derive(Debug, Clone, Default)]
pub struct CaptureInput {
    pub cwd: String,
    pub checkpoint_ref: String,
    /// The checkpoint this one follows, so a turn that switched branches starts where it landed.
    pub previous_checkpoint_ref: Option<String>,
    /// Folders below `cwd` (relative, `/`-separated) that have their own checkpoints.
    pub exclude_paths: Vec<String>,
}

/// `RestoreCheckpointInput`.
#[derive(Debug, Clone, Default)]
pub struct RestoreInput {
    pub cwd: String,
    pub checkpoint_ref: String,
    pub fallback_to_head: bool,
    /// Folders below `cwd` the restore leaves as they are, as in a capture.
    pub exclude_paths: Vec<String>,
}

/// One capture while it runs. `env` is `commitEnv`: the scratch index at `index` and the private
/// object store. Every command that reads or writes that index takes it.
struct Capture<'a> {
    checkpoints: &'a GitCheckpoints,
    input: &'a CaptureInput,
    repository: &'a repository::CaptureRepository,
    exclusion_pathspecs: Vec<String>,
    index: String,
    env: Vec<(String, String)>,
}
