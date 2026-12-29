//! One full copy of a Node home before the first start without Node changes anything.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use ortres_db::backup::back_up;
use ortres_store::migrations::LATEST_MIGRATION_ID;
use serde::{Deserialize, Serialize};

use crate::provider::antigravity_installation::free_space::read_disk;

pub(crate) const MARKER_FILE: &str = "server-owner-kind.json";
pub(crate) const BACKUP_FOLDER: &str = "without-node-backups";
const UNFINISHED_PREFIX: &str = ".unfinished-";
const MANIFEST_FILE: &str = "copy.json";

/// The state a full copy carries, relative to `userdata`.
const COPIED: [&str; 8] = [
    "statev2.sqlite",
    "settings.json",
    "keybindings.json",
    "secrets",
    "environment-id",
    "mtls",
    "themes",
    "agent-profiles",
];
const NOT_COPIED: [&str; 3] = ["attachments", "caches", "logs"];

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerMarker {
    owner: String,
    version: String,
    recorded_at: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: String,
    copied_at: i64,
    copied: Vec<String>,
    not_copied: Vec<String>,
}

pub(crate) fn ensure_free_space(directory: &Path, needed: u64) -> anyhow::Result<()> {
    let Some((_, available)) = read_disk(directory) else {
        bail!("could not check the free space for {}", directory.display());
    };
    if available < needed {
        bail!(
            "not enough free space in {} to make a copy: {needed} bytes are needed, only {available} are free",
            directory.display()
        );
    }
    Ok(())
}

/// Copy the state when the last owner was Node (or Node wrote after Rust). Returns the completed
/// copy folder, or `None` when a copy is not needed.
pub(crate) fn copy_before_start(
    state_dir: &Path,
    version: &str,
    now_ms: i64,
) -> anyhow::Result<Option<PathBuf>> {
    copy_with_free(state_dir, version, now_ms, None)
}

fn copy_with_free(
    state_dir: &Path,
    version: &str,
    now_ms: i64,
    free_override: Option<u64>,
) -> anyhow::Result<Option<PathBuf>> {
    let existing: Vec<&'static str> = COPIED
        .iter()
        .copied()
        .filter(|name| path_exists(&state_dir.join(name)))
        .collect();
    if existing.is_empty() {
        write_marker(state_dir, version, now_ms)?;
        return Ok(None);
    }
    if !needs_copy(state_dir)? {
        return Ok(None);
    }

    let mut needed = 4096_u64;
    for name in &existing {
        needed = needed.saturating_add(path_size(&state_dir.join(name))?);
    }
    match free_override {
        Some(available) => {
            if available < needed {
                bail!(
                    "not enough free space to copy the Ortres home: {needed} bytes are needed, only {available} are free"
                );
            }
        }
        None => ensure_free_space(state_dir, needed)?,
    }

    let parent = state_dir.join(BACKUP_FOLDER);
    std::fs::create_dir_all(&parent)
        .with_context(|| format!("could not make the folder {}", parent.display()))?;
    remove_unfinished(&parent)?;

    let final_name = unique_name(&parent, now_ms);
    let final_dir = parent.join(&final_name);
    let unfinished = parent.join(format!("{UNFINISHED_PREFIX}{now_ms}"));
    let copied = (|| -> anyhow::Result<()> {
        std::fs::create_dir(&unfinished)?;
        copy_permissions(state_dir, &unfinished)?;
        for name in &existing {
            let source = state_dir.join(name);
            let target = unfinished.join(name);
            if *name == "statev2.sqlite" {
                back_up(&source, LATEST_MIGRATION_ID, &unfinished, name).map_err(|error| {
                    anyhow::anyhow!("could not back up {}: {error}", source.display())
                })?;
            } else {
                copy_path(&source, &target)?;
            }
        }
        let manifest = Manifest {
            version: version.to_owned(),
            copied_at: now_ms,
            copied: existing.iter().map(|name| (*name).to_owned()).collect(),
            not_copied: NOT_COPIED.iter().map(|name| (*name).to_owned()).collect(),
        };
        std::fs::write(
            unfinished.join(MANIFEST_FILE),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        std::fs::rename(&unfinished, &final_dir)?;
        Ok(())
    })();
    if let Err(error) = copied {
        let _ = std::fs::remove_dir_all(&unfinished);
        return Err(error);
    }
    write_marker(state_dir, version, now_ms)?;
    Ok(Some(final_dir))
}

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn mtime_ms(path: &Path) -> Option<i64> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    let millis = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
    i64::try_from(millis).ok()
}

fn latest_mtime(path: &Path) -> Option<i64> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let mut latest = mtime_ms(path)?;
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path).ok()?.flatten() {
            if let Some(child) = latest_mtime(&entry.path()) {
                latest = latest.max(child);
            }
        }
    }
    Some(latest)
}

fn needs_copy(state_dir: &Path) -> anyhow::Result<bool> {
    let marker_path = state_dir.join(MARKER_FILE);
    let marker = std::fs::read(&marker_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<OwnerMarker>(&bytes).ok());
    let Some(marker) = marker.filter(|marker| marker.owner == "rust") else {
        return Ok(true);
    };
    for name in COPIED {
        let path = state_dir.join(name);
        if latest_mtime(&path).is_some_and(|mtime| mtime > marker.recorded_at) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn path_size(path: &Path) -> anyhow::Result<u64> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    let mut total = 0_u64;
    for entry in std::fs::read_dir(path)? {
        total = total.saturating_add(path_size(&entry?.path())?);
    }
    Ok(total)
}

fn copy_permissions(from: &Path, to: &Path) -> anyhow::Result<()> {
    let permissions = std::fs::symlink_metadata(from)?.permissions();
    std::fs::set_permissions(to, permissions)?;
    Ok(())
}

fn copy_path(source: &Path, target: &Path) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(source)?;
    if metadata.is_dir() {
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_path(&entry.path(), &target.join(entry.file_name()))?;
        }
        copy_permissions(source, target)?;
    } else {
        std::fs::copy(source, target)?;
        copy_permissions(source, target)?;
    }
    Ok(())
}

fn remove_unfinished(parent: &Path) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(parent)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(UNFINISHED_PREFIX)
        {
            let path = entry.path();
            let result = if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match result {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn unique_name(parent: &Path, now_ms: i64) -> String {
    let base = format!("first-start-{now_ms}");
    if !parent.join(&base).exists() {
        return base;
    }
    let mut suffix = 1_u32;
    loop {
        let name = format!("{base}-{suffix}");
        if !parent.join(&name).exists() {
            return name;
        }
        suffix += 1;
    }
}

fn write_marker(state_dir: &Path, version: &str, now_ms: i64) -> anyhow::Result<()> {
    let marker = OwnerMarker {
        owner: "rust".to_owned(),
        version: version.to_owned(),
        recorded_at: now_ms,
    };
    let temporary = state_dir.join(format!("{MARKER_FILE}.tmp-{}", std::process::id()));
    std::fs::write(&temporary, serde_json::to_vec_pretty(&marker)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&temporary, state_dir.join(MARKER_FILE))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "first_start_tests.rs"]
mod tests;
