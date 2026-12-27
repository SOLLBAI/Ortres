#![allow(dead_code)]

//! The members of `apps/server/src/checkpointing/CheckpointStore.ts` that a rollback calls.
//! `diffCheckpoints` and `listAuthoredPaths` are in `turn_diff`; the others have no caller yet.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_forge::git_checkpoints::{CaptureInput, GitCheckpoints, RestoreInput};
use serde_json::Value;

use crate::checkpoint_service::{CheckpointFolder, CheckpointStore};
use crate::vcs_driver_registry::{VcsDriverRegistry, VcsDriverResolveInput};

/// `CheckpointStore.make`.
pub struct VcsCheckpointStore {
    registry: Arc<VcsDriverRegistry>,
    /// `checkpoints` of the Git driver, the only driver there is.
    git: GitCheckpoints,
}

impl VcsCheckpointStore {
    /// `git` is the executable (`VcsState::git()`).
    pub fn new(registry: Arc<VcsDriverRegistry>, git: &str) -> Self {
        Self {
            registry,
            git: GitCheckpoints::new(git),
        }
    }

    async fn resolve_checkpoints(&self, cwd: &str) -> Result<&GitCheckpoints, Value> {
        let input = VcsDriverResolveInput {
            cwd: cwd.to_owned(),
            requested_kind: None,
        };
        let resolved = self.registry.resolve(&input).await;
        resolved.map(|_| &self.git).map_err(|error| error.encode())
    }
}

impl CheckpointStore for VcsCheckpointStore {
    fn has_checkpoint_ref<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_ref: &'a str,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        async move {
            let checkpoints = self.resolve_checkpoints(cwd).await?;
            checkpoints.has_checkpoint_ref(cwd, checkpoint_ref).await
        }
        .boxed()
    }

    fn capture_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
    ) -> BoxFuture<'a, Result<(), Value>> {
        async move {
            let input = CaptureInput {
                cwd: folder.cwd.clone(),
                checkpoint_ref: folder.checkpoint_ref.clone(),
                previous_checkpoint_ref: None,
                exclude_paths: folder.exclude_paths.clone(),
            };
            let checkpoints = self.resolve_checkpoints(&folder.cwd).await?;
            checkpoints.capture_checkpoint(&input).await
        }
        .boxed()
    }

    fn restore_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
    ) -> BoxFuture<'a, Result<bool, Value>> {
        async move {
            let input = RestoreInput {
                cwd: folder.cwd.clone(),
                checkpoint_ref: folder.checkpoint_ref.clone(),
                fallback_to_head: false,
                exclude_paths: folder.exclude_paths.clone(),
            };
            let checkpoints = self.resolve_checkpoints(&folder.cwd).await?;
            checkpoints.restore_checkpoint(&input).await
        }
        .boxed()
    }

    fn delete_checkpoint_refs<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_refs: &'a [String],
    ) -> BoxFuture<'a, Result<(), Value>> {
        async move {
            let checkpoints = self.resolve_checkpoints(cwd).await?;
            checkpoints
                .delete_checkpoint_refs(cwd, checkpoint_refs)
                .await
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "checkpoint_store_tests.rs"]
mod tests;
