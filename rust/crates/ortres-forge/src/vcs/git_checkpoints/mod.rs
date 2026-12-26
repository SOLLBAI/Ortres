#![allow(dead_code)]

//! The part of `checkpoints` in `apps/server/src/vcs/GitVcsDriver.ts` that writes: it captures a
//! folder into a hidden ref, restores the folder from it and deletes it. Reading checkpoints
//! (`diffCheckpoints`, `listAuthoredPaths`) is in `turn_diff` and `turn_diff_authored`.
//!
//! Not connected to the app: a rollback takes it as its `CheckpointStore`.

mod capture;
mod clean_head;
mod publish;
mod repository;
mod restore;
mod run;
mod stage;
#[cfg(test)]
mod test_repository;
mod turn_start;

use std::sync::Mutex;

use ortres_shared::host_process;
use tokio::sync::Semaphore;

use crate::checkpoint_untracked_blobs::{self, UntrackedBlobs};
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
    untracked_blobs: Mutex<UntrackedBlobs>,
}

impl GitCheckpoints {
    /// `git` is the executable (`VcsState::git()`).
    pub fn new(git: &str) -> Self {
        Self {
            git: git.to_owned(),
            platform: host_process::platform(),
            processes: Semaphore::new(VCS_PROCESS_CONCURRENCY),
            untracked_blobs: Mutex::new(checkpoint_untracked_blobs::make(git)),
        }
    }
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
