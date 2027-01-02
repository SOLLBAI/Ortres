#![allow(dead_code)]

//! `apps/server/src/checkpointing/CheckpointStore.ts`, for the checkpoint service. The Git runs of
//! `diffCheckpoints` and `listAuthoredPaths` are in `turn_diff` and `turn_diff_authored`.

use std::collections::HashSet;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_forge::git::ended_on_drop;
use ortres_forge::git_checkpoints::{CaptureHeadInput, CaptureInput, GitCheckpoints, RestoreInput};
use serde_json::{Value, json};

use crate::checkpoint_service::{CheckpointFolder, CheckpointRange, CheckpointStore};
use crate::turn_diff::resolve_turn_start;
use crate::turn_diff_authored::{Run, list_authored_paths, numstat};
use crate::vcs_driver_registry::{VcsDriverRegistry, VcsDriverResolveInput};

/// `CheckpointStore.make`.
pub struct VcsCheckpointStore {
    registry: Arc<VcsDriverRegistry>,
    executable: String,
    /// `checkpoints` of the Git driver, the only driver there is.
    git: GitCheckpoints,
}

impl VcsCheckpointStore {
    /// `git` is the executable (`VcsState::git()`).
    pub fn new(registry: Arc<VcsDriverRegistry>, git: &str) -> Self {
        Self {
            registry,
            executable: git.to_owned(),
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

    /// `resolveTurnStart`.
    async fn turn_start(&self, range: &CheckpointRange) -> Result<String, Value> {
        self.resolve_checkpoints(&range.cwd).await?;
        resolve_turn_start(&self.executable, &range.cwd, &range.from, &range.to)
            .await
            .ok_or_else(|| read_error("resolveTurnStart", range))
    }
}

/// These runs do not say how they failed, and what reads this only logs it.
fn read_error(method: &str, range: &CheckpointRange) -> Value {
    json!({
        "_tag": "VcsProcessExitError",
        "operation": format!("GitVcsDriver.checkpoints.{method}"),
        "command": "git",
        "cwd": range.cwd,
        "detail": format!("Git could not compare {} with {}.", range.from, range.to),
    })
}

impl CheckpointStore for VcsCheckpointStore {
    fn is_git_repository<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Result<bool, Value>> {
        async move {
            let input = VcsDriverResolveInput {
                cwd: cwd.to_owned(),
                requested_kind: Some("git".to_owned()),
            };
            if (self.registry.detect(&input).await)
                .map_err(|error| error.encode())?
                .is_some()
            {
                return Ok(true);
            }
            // Detection reads a repository that Git cannot read as none.
            let git = self.registry.get("git").map_err(|error| error.encode())?;
            let detected = git.detect_repository(cwd).await;
            detected
                .map(|repository| repository.is_some())
                .map_err(|error| error.encode())
        }
        .boxed()
    }

    fn resolve_clean_head<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        async move {
            let checkpoints = self.resolve_checkpoints(cwd).await?;
            checkpoints.resolve_clean_head(cwd).await
        }
        .boxed()
    }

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

    fn working_tree_matches_checkpoint<'a>(
        &'a self,
        cwd: &'a str,
        checkpoint_ref: &'a str,
        exclude_paths: &'a [String],
    ) -> BoxFuture<'a, Result<bool, Value>> {
        async move {
            let checkpoints = self.resolve_checkpoints(cwd).await?;
            if !checkpoints.has_checkpoint_ref(cwd, checkpoint_ref).await? {
                return Ok(true);
            }
            if let Some(head) = checkpoints.resolve_clean_head(cwd).await? {
                return checkpoints.same_tree(cwd, checkpoint_ref, &head).await;
            }
            let probe = format!("{checkpoint_ref}-probe");
            let input = CaptureInput {
                cwd: cwd.to_owned(),
                checkpoint_ref: probe.clone(),
                previous_checkpoint_ref: None,
                exclude_paths: exclude_paths.to_vec(),
            };
            let matched = match checkpoints.capture_checkpoint(&input).await {
                Ok(()) => checkpoints.same_tree(cwd, checkpoint_ref, &probe).await,
                Err(_) => Ok(false),
            };
            let _ = checkpoints
                .delete_checkpoint_refs(cwd, std::slice::from_ref(&probe))
                .await;
            matched
        }
        .boxed()
    }

    fn capture_checkpoint<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
        previous_ref: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), Value>> {
        async move {
            let input = CaptureInput {
                cwd: folder.cwd.clone(),
                checkpoint_ref: folder.checkpoint_ref.clone(),
                previous_checkpoint_ref: previous_ref.map(str::to_owned),
                exclude_paths: folder.exclude_paths.clone(),
            };
            let checkpoints = self.resolve_checkpoints(&folder.cwd).await?;
            checkpoints.capture_checkpoint(&input).await
        }
        .boxed()
    }

    fn capture_checkpoint_with_skipped<'a>(
        &'a self,
        folder: &'a CheckpointFolder,
        previous_ref: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<String>, Value>> {
        async move {
            let input = CaptureInput {
                cwd: folder.cwd.clone(),
                checkpoint_ref: folder.checkpoint_ref.clone(),
                previous_checkpoint_ref: previous_ref.map(str::to_owned),
                exclude_paths: folder.exclude_paths.clone(),
            };
            let checkpoints = self.resolve_checkpoints(&folder.cwd).await?;
            checkpoints
                .capture_checkpoint_with_report(&input)
                .await
                .map(|outcome| outcome.skipped_paths)
        }
        .boxed()
    }

    fn capture_head_checkpoint<'a>(
        &'a self,
        input: &'a CaptureHeadInput,
    ) -> BoxFuture<'a, Result<(), Value>> {
        async move {
            let checkpoints = self.resolve_checkpoints(&input.cwd).await?;
            checkpoints.capture_head_checkpoint(input).await
        }
        .boxed()
    }

    fn numstat<'a>(
        &'a self,
        range: &'a CheckpointRange,
        exclude_paths: &'a [String],
    ) -> BoxFuture<'a, Result<String, Value>> {
        ended_on_drop(async move {
            let start = self.turn_start(range).await?;
            let git = &self.executable;
            match numstat(git, &range.cwd, &start, &range.to, false, exclude_paths).await {
                Run::Ok { stdout, .. } => Ok(stdout),
                Run::Failed | Run::Unknown => Err(read_error("diffCheckpoints", range)),
            }
        })
        .boxed()
    }

    fn list_authored_paths<'a>(
        &'a self,
        range: &'a CheckpointRange,
    ) -> BoxFuture<'a, Result<Option<HashSet<String>>, Value>> {
        ended_on_drop(async move {
            let start = self.turn_start(range).await?;
            list_authored_paths(&self.executable, &range.cwd, &start, &range.to)
                .await
                .ok_or_else(|| read_error("listAuthoredPaths", range))
        })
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
