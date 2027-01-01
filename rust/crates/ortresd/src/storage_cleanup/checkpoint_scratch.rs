//! Checkpoint scratch objects and indexes left behind by a crash or a locked file.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use super::inputs::StorageCleanupInputs;
use super::measure::modified_millis;
use super::records::common_dir;
use super::{CleanupError, DAY_MS, path_key};
use crate::project::project_service::blocking;

const PRIVATE_OBJECTS_PREFIX: &str = "tmp_objdir-t3-checkpoint-";
const SCRATCH_INDEX_PREFIX: &str = "t3-checkpoint-index-";
const STALE_SCRATCH_AGE_MS: i64 = DAY_MS;

fn is_old(metadata: &fs::Metadata, cutoff: i64) -> bool {
    modified_millis(metadata).is_some_and(|modified| modified < cutoff)
}

fn tree_is_old(path: &Path, cutoff: i64) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.is_symlink() || !is_old(&metadata, cutoff) {
        return false;
    }
    if metadata.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return false;
            };
            if !tree_is_old(&entry.path(), cutoff) {
                return false;
            }
        }
    }
    true
}

/// `t3-checkpoint-index-<createdAt>-<uuid>`.
fn index_created_at(name: &str) -> Option<i64> {
    let rest = name.strip_prefix(SCRATCH_INDEX_PREFIX)?;
    let (stamp, id) = rest.split_once('-')?;
    if id.len() != 36 || stamp.is_empty() || !stamp.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    stamp.parse().ok()
}

fn scratch_index_is_old(name: &str, metadata: &fs::Metadata, cutoff: i64) -> bool {
    is_old(metadata, cutoff) || index_created_at(name).is_some_and(|created| created < cutoff)
}

fn sweep_common_dir(common_dir: &str, now: i64) {
    let cutoff = now.saturating_sub(STALE_SCRATCH_AGE_MS);
    let objects = Path::new(common_dir).join("objects");
    if let Ok(entries) = fs::read_dir(&objects) {
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.starts_with(PRIVATE_OBJECTS_PREFIX) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.is_dir() || metadata.is_symlink() || !tree_is_old(&path, cutoff) {
                continue;
            }
            if let Err(error) = fs::remove_dir_all(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::debug!(
                    %error,
                    path = %path.display(),
                    "Could not remove checkpoint scratch objects"
                );
            }
        }
    }
    if let Ok(entries) = fs::read_dir(common_dir) {
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.starts_with(SCRATCH_INDEX_PREFIX) {
                continue;
            }
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_symlink()
                || !metadata.is_file()
                || !scratch_index_is_old(&name, &metadata, cutoff)
            {
                continue;
            }
            if let Err(error) = fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::debug!(
                    %error,
                    path = %path.display(),
                    "Could not remove a checkpoint scratch index"
                );
            }
        }
    }
}

/// Deletes checkpoint scratch folders and indexes older than a day in every known repository.
pub async fn clean_checkpoint_scratch(
    inputs: &dyn StorageCleanupInputs,
    now: i64,
) -> Result<(), CleanupError> {
    let projects = inputs.list_projects().await?;
    let mut seen = HashSet::new();
    for project in projects {
        let common = match common_dir(inputs, &project.workspace_root).await {
            Ok(Some(common)) => common,
            Ok(None) => continue,
            Err(error) => {
                tracing::debug!(%error, "checkpoint scratch repository inspection failed");
                continue;
            }
        };
        if !seen.insert(path_key(&common)) {
            continue;
        }
        let target = common.clone();
        blocking(move || sweep_common_dir(&target, now)).await;
    }
    Ok(())
}
