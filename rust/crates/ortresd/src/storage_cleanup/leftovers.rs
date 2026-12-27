//! Git deletes a checkout before its metadata under `<repository>/.git/worktrees`. When the metadata
//! then cannot be deleted, no checkout is left for a sweep to find and Git may no longer list the
//! worktree, so the leftover is written down and retried until it is gone.

use std::fs;
use std::io;

use ortres_shared::atomic_write::write_file_string_atomically;
use serde::{Deserialize, Serialize};

use super::git_checks::{exists, real_path, worktree_admin_dir};
use super::inputs::StorageCleanupInputs;
use super::{CleanupError, Outcome, ReportEntry};
use crate::project::project_service::blocking;
use crate::workspace::workspace_lease::outlive;
use crate::workspace_paths::path_resolve;
use crate::worktrees_directory::{basename, dirname, join};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Leftover {
    pub admin_dir: String,
    pub entry: ReportEntry,
}

pub fn leftovers_path(state_dir: &str) -> String {
    join(state_dir, "storage-cleanup-leftovers.json")
}

/// Only a missing file is empty: an unreadable one may hold records a write would replace.
pub async fn read_leftovers(path: &str) -> Result<Vec<Leftover>, CleanupError> {
    let file = path.to_owned();
    let text = match blocking(move || fs::read_to_string(file)).await {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => "[]".to_owned(),
        Err(error) => return Err(CleanupError::file("readFileString", path, &error)),
    };
    serde_json::from_str(&text).map_err(|error| CleanupError::Failed(error.to_string()))
}

async fn write_leftovers(path: &str, leftovers: &[Leftover]) -> Result<(), CleanupError> {
    let file = path.to_owned();
    if leftovers.is_empty() {
        return match blocking(move || fs::remove_file(file)).await {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(CleanupError::file("remove", path, &error))
            }
            _ => Ok(()),
        };
    }
    let contents = serde_json::to_string_pretty(leftovers)
        .map_err(|error| CleanupError::Failed(error.to_string()))?;
    (blocking(move || write_file_string_atomically(file, &format!("{contents}\n"))).await)
        .map_err(|error| CleanupError::file("writeFileString", path, &error))
}

/// `noteLeftover`. `path` is the leftovers file.
pub async fn note_leftover(path: &str, admin_dir: &str, entry: &ReportEntry) {
    let noted = async {
        let Some(checkout) = entry.path.as_deref() else {
            return Ok(());
        };
        if basename(&dirname(admin_dir)) != "worktrees" {
            return Ok(());
        }
        // A removal Git refused keeps its checkout, and the next sweep looks at it again.
        if exists(checkout).await.unwrap_or(true) || !exists(admin_dir).await.unwrap_or(true) {
            return Ok(());
        }
        let mut leftovers = read_leftovers(path).await?;
        leftovers.retain(|leftover| leftover.admin_dir != admin_dir);
        leftovers.push(Leftover {
            admin_dir: admin_dir.to_owned(),
            entry: entry.clone(),
        });
        write_leftovers(path, &leftovers).await
    };
    let noted: Result<(), CleanupError> = noted.await;
    if let Err(error) = noted {
        tracing::warn!(%error, "storage cleanup could not record leftover git metadata");
    }
}

/// `fs.remove(..., { recursive: true })`: a link goes, never what it points to. Runs to its end, and
/// the leases around the caller stay held until then.
pub async fn remove_recursively(target: &str) -> Result<(), CleanupError> {
    let path = target.to_owned();
    let removed = outlive(blocking(move || {
        if fs::symlink_metadata(&path)?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        }
    }));
    match removed.await {
        Ok(result) => result.map_err(|error| CleanupError::file("remove", target, &error)),
        Err(error) => Err(CleanupError::Failed(error.to_string())),
    }
}

/// `removeLeftover`: whether the metadata was deleted.
async fn remove_leftover(
    inputs: &dyn StorageCleanupInputs,
    admin_dir: &str,
) -> Result<bool, CleanupError> {
    // Pruning by hand frees the name, and a worktree recreated since may have taken it.
    let gitdir = join(admin_dir, "gitdir");
    if let Ok(gitdir) = blocking(move || fs::read_to_string(gitdir)).await {
        let git_file = path_resolve(&[admin_dir, gitdir.trim()]);
        if exists(&git_file).await? {
            let current = worktree_admin_dir(inputs, &dirname(&git_file)).await?;
            if real_path(&current).await? == real_path(admin_dir).await? {
                return Ok(false);
            }
        }
    }
    remove_recursively(admin_dir).await?;
    Ok(true)
}

/// `retryLeftovers`.
pub async fn retry_leftovers(
    inputs: &dyn StorageCleanupInputs,
    path: &str,
    entries: &mut Vec<ReportEntry>,
) -> Result<(), CleanupError> {
    let leftovers = read_leftovers(path).await?;
    let mut remaining = Vec::new();
    for leftover in &leftovers {
        let Leftover { admin_dir, entry } = leftover;
        if !exists(admin_dir).await.unwrap_or(true) {
            continue;
        }
        match Box::pin(remove_leftover(inputs, admin_dir)).await {
            Ok(true) => entries.push(entry.with(
                Outcome::Removed,
                "Deleted git metadata an earlier cleanup left behind",
            )),
            Ok(false) => {}
            Err(error) => {
                remaining.push(leftover.clone());
                let reason = format!(
                    "Git metadata at {admin_dir} could not be deleted: {}",
                    error.reason()
                );
                entries.push(entry.with(Outcome::Failed, reason));
                tracing::warn!(
                    thread_id = entry.thread_id.as_deref(),
                    %error,
                    "storage cleanup failed for leftover git metadata"
                );
            }
        }
    }
    if remaining.len() != leftovers.len()
        && let Err(error) = write_leftovers(path, &remaining).await
    {
        tracing::warn!(%error, "storage cleanup could not update leftover git metadata");
    }
    Ok(())
}
