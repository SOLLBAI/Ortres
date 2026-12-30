//! One full copy of a Node home before the first start without Node changes anything.

use std::fs::Metadata;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ortres_db::backup::back_up_any_version;
use serde::{Deserialize, Serialize};

use crate::provider::antigravity_installation::free_space::read_disk;

pub(crate) const MARKER_FILE: &str = "server-owner-kind.json";
pub(crate) const BACKUP_FOLDER: &str = "without-node-backups";
const UNFINISHED_PREFIX: &str = ".unfinished-";
const MANIFEST_FILE: &str = "copy.json";
const DATABASE: &str = "statev2.sqlite";

/// The state a full copy carries, relative to `userdata`.
const COPIED: [&str; 8] = [
    DATABASE,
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
    // `None` where the disk cannot tell, as on some network drives.
    if let Some((_, available)) = read_disk(directory)
        && available < needed
    {
        bail!(
            "not enough free space in {} to make a copy: {needed} bytes are needed, only {available} are free",
            directory.display()
        );
    }
    Ok(())
}

/// Whether the first start of this home still has to copy the Node data.
pub(crate) fn copy_expected(state_dir: &Path) -> bool {
    COPIED.iter().any(|name| path_exists(&state_dir.join(name)))
        && needs_copy(state_dir).unwrap_or(true)
}

/// Copies the state unless the last owner was this server: a Node server takes the marker away
/// (OrtresdOrchestration.ts). Returns the completed copy, or `None` when none is needed.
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
    if is_ours(state_dir) {
        return Ok(None);
    }

    let parent = state_dir.join(BACKUP_FOLDER);
    // First, since what a start that was cut off left takes space too.
    remove_unfinished(&parent)?;

    let database = state_dir.join(DATABASE);
    let mut files = Vec::new();
    for name in existing.iter().filter(|name| **name != DATABASE) {
        collect(
            &state_dir.join(name),
            Path::new(name),
            &mut Vec::new(),
            &mut files,
        )?;
    }
    let mut needed = 4096_u64;
    for path in [database.clone(), state_dir.join("statev2.sqlite-wal")] {
        needed = needed.saturating_add(std::fs::metadata(path).map_or(0, |it| it.len()));
    }
    for file in files.iter().filter(|file| file.metadata.is_file()) {
        needed = needed.saturating_add(file.metadata.len());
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

    std::fs::create_dir_all(&parent)
        .with_context(|| format!("could not make the folder {}", parent.display()))?;

    let final_name = unique_name(&parent, now_ms);
    let final_dir = parent.join(&final_name);
    let unfinished = parent.join(format!("{UNFINISHED_PREFIX}{now_ms}"));
    let copied = (|| -> anyhow::Result<()> {
        std::fs::create_dir(&unfinished)?;
        std::fs::set_permissions(&unfinished, std::fs::metadata(state_dir)?.permissions())?;
        if existing.contains(&DATABASE) {
            back_up_any_version(&database, &unfinished, DATABASE).map_err(|error| {
                anyhow::anyhow!("could not back up {}: {error}", database.display())
            })?;
        }
        copy_all(&files, &unfinished)?;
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

/// Whether the last server that had the home was one without Node.
fn is_ours(state_dir: &Path) -> bool {
    std::fs::read(state_dir.join(MARKER_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<OwnerMarker>(&bytes).ok())
        .is_some_and(|marker| marker.owner == "rust")
}

/// A file or folder of the home. Of a link, what it leads to.
struct Found {
    source: PathBuf,
    /// In the copy.
    name: PathBuf,
    metadata: Metadata,
}

/// Lists `source` and what is in it, each folder before its content. `above` are the real paths of
/// the folders around it, so that a link to one of them does not go on forever.
fn collect(
    source: &Path,
    name: &Path,
    above: &mut Vec<PathBuf>,
    found: &mut Vec<Found>,
) -> anyhow::Result<()> {
    let metadata = match std::fs::metadata(source) {
        Ok(metadata) => metadata,
        // A link that leads nowhere has nothing to copy.
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", source.display()));
        }
    };
    // Reading a pipe or a socket could wait forever.
    if !metadata.is_dir() && !metadata.is_file() {
        return Ok(());
    }
    let is_folder = metadata.is_dir();
    let real = is_folder
        .then(|| std::fs::canonicalize(source))
        .transpose()?;
    if real.as_ref().is_some_and(|real| above.contains(real)) {
        return Ok(());
    }
    found.push(Found {
        source: source.to_owned(),
        name: name.to_owned(),
        metadata,
    });
    let Some(real) = real else {
        return Ok(());
    };
    above.push(real);
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        collect(&entry.path(), &name.join(entry.file_name()), above, found)?;
    }
    above.pop();
    Ok(())
}

fn copy_all(files: &[Found], to: &Path) -> anyhow::Result<()> {
    for file in files {
        let target = to.join(&file.name);
        if file.metadata.is_dir() {
            std::fs::create_dir(&target)?;
        } else {
            // With the permissions.
            std::fs::copy(&file.source, &target)
                .with_context(|| format!("could not copy {}", file.source.display()))?;
        }
    }
    // Last and from the inside out: a folder may not let anyone write to it.
    for folder in files.iter().rev().filter(|file| file.metadata.is_dir()) {
        std::fs::set_permissions(to.join(&folder.name), folder.metadata.permissions())?;
    }
    Ok(())
}

fn remove_unfinished(parent: &Path) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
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
