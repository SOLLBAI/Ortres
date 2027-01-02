//! Expired browser artifacts and rotated logs.

use std::collections::HashSet;
use std::fs;

use futures::future::BoxFuture;
use serde_json::Value;

use super::git_checks::{exists, real_path};
use super::inputs::StorageCleanupInputs;
use super::measure::OnReadDirectory;
use super::measure::modified_millis;
use super::{CleanupError, DAY_MS, inside, path_key};
use crate::project::project_service::blocking;
use crate::provider::event_ndjson_logger::{provider_log_prefix, provider_thread_log_path};
use crate::worktrees_directory::{basename, dirname, join};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Removed {
    pub files: u64,
    pub bytes: u64,
}

/// Per-thread provider event logs that retention may remove even without a rotated suffix: logs of
/// deleted threads, and logs no thread owns. A live thread's log stays.
#[derive(Debug, Clone, Default)]
pub struct ProviderLogFiles {
    provider_path: String,
    provider_dir: String,
    prefix: String,
    live: HashSet<String>,
    deleted: HashSet<String>,
}

impl ProviderLogFiles {
    pub fn new(provider_event_log_path: &str, threads: &[(String, bool)]) -> Self {
        let provider_path = path_key(provider_event_log_path);
        let provider_dir = path_key(&dirname(provider_event_log_path));
        let prefix = provider_log_prefix(provider_event_log_path);
        let live: HashSet<String> = threads
            .iter()
            .filter(|(_, deleted)| !deleted)
            .map(|(thread_id, _)| {
                path_key(&provider_thread_log_path(
                    provider_event_log_path,
                    thread_id,
                ))
            })
            .collect();
        let deleted: HashSet<String> = threads
            .iter()
            .filter(|(_, deleted)| *deleted)
            .map(|(thread_id, _)| {
                path_key(&provider_thread_log_path(
                    provider_event_log_path,
                    thread_id,
                ))
            })
            .filter(|path| !live.contains(path))
            .collect();
        Self {
            provider_path,
            provider_dir,
            prefix,
            live,
            deleted,
        }
    }

    fn is_deletable_base(&self, target: &str, name: &str) -> bool {
        let key = path_key(target);
        if self.deleted.contains(&key) {
            return true;
        }
        if self.live.contains(&key) || key == self.provider_path {
            return false;
        }
        path_key(&dirname(target)) == self.provider_dir
            && name.starts_with(&self.prefix)
            && name.ends_with(".log")
    }
}

struct Visit<'a> {
    inputs: &'a dyn StorageCleanupInputs,
    root: String,
    days: i64,
    now: i64,
    rotated_logs: bool,
    provider_logs: Option<&'a ProviderLogFiles>,
    on_read_directory: Option<OnReadDirectory>,
}

/// `/\.(?:log|ndjson)\.\d+$/`.
fn is_rotated_log(name: &str) -> bool {
    let Some((stem, number)) = name.rsplit_once('.') else {
        return false;
    };
    !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit())
        && (stem.ends_with(".log") || stem.ends_with(".ndjson"))
}

impl Visit<'_> {
    fn directory<'a>(
        &'a self,
        directory: String,
        removed: &'a mut Removed,
    ) -> BoxFuture<'a, Result<(), CleanupError>> {
        Box::pin(async move {
            let (path, hook) = (directory.clone(), self.on_read_directory.clone());
            let names = blocking(move || {
                if let Some(hook) = hook {
                    hook(&path);
                }
                fs::read_dir(path)?
                    .map(|entry| Ok(entry?.file_name()))
                    .collect::<std::io::Result<Vec<_>>>()
                    .map(|mut names| {
                        names.sort();
                        names
                    })
            });
            let names = (names.await)
                .map_err(|error| CleanupError::file("readDirectory", &directory, &error))?;
            for name in names {
                // A name that is not text stays.
                let Ok(name) = name.into_string() else {
                    continue;
                };
                let target = join(&directory, &name);
                if !inside(&self.root, &target) {
                    continue;
                }
                let path = target.clone();
                let metadata = (blocking(move || fs::symlink_metadata(path)).await)
                    .map_err(|error| CleanupError::file("lstat", &target, &error))?;
                if metadata.is_symlink() || real_path(&target).await? != target {
                    continue;
                }
                if metadata.is_dir() && self.rotated_logs {
                    self.directory(target, removed).await?;
                } else if metadata.is_file()
                    && (!self.rotated_logs
                        || is_rotated_log(&name)
                        || self
                            .provider_logs
                            .is_some_and(|logs| logs.is_deletable_base(&target, &name)))
                    && modified_millis(&metadata)
                        .is_some_and(|modified| modified < self.now - self.days * DAY_MS)
                {
                    let settings = self.inputs.get_settings().await?;
                    let key = if self.rotated_logs {
                        "logsAfterDays"
                    } else {
                        "browserArtifactsAfterDays"
                    };
                    let current = settings.get("storageCleanup").and_then(|c| c.get(key));
                    if current.and_then(Value::as_i64) != Some(self.days) {
                        return Ok(());
                    }
                    let path = target.clone();
                    (blocking(move || fs::remove_file(path)).await)
                        .map_err(|error| CleanupError::file("remove", &target, &error))?;
                    removed.files += 1;
                    removed.bytes += metadata.len();
                }
            }
            Ok(())
        })
    }
}

/// `cleanFiles`. `removed` holds what went even when it fails part of the way.
#[allow(clippy::too_many_arguments)]
pub async fn clean_files(
    inputs: &dyn StorageCleanupInputs,
    root: &str,
    days: Option<i64>,
    now: i64,
    rotated_logs: bool,
    provider_logs: Option<&ProviderLogFiles>,
    removed: &mut Removed,
    on_read_directory: Option<OnReadDirectory>,
) -> Result<(), CleanupError> {
    let Some(days) = days else {
        return Ok(());
    };
    if !exists(root).await? {
        return Ok(());
    }
    // A symlinked parent (a linked T3 home) is fine; a symlinked folder is not.
    let real_root = real_path(root).await?;
    let real_parent = real_path(&dirname(root)).await?;
    if real_root != join(&real_parent, basename(root)) {
        return Ok(());
    }
    let visit = Visit {
        inputs,
        root: real_root.clone(),
        days,
        now,
        rotated_logs,
        provider_logs,
        on_read_directory,
    };
    visit.directory(real_root, removed).await
}
