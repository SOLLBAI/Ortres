//! Folders a worktree removal moves aside, including leftovers from removals that stopped.

use std::io;
use std::path::Path;

use crate::worktrees_directory::{basename, dirname};

const TRASH_MARK: &str = ".trash-";
const MAX_SWEEP_DEPTH: usize = 4;

fn is_hex_suffix(suffix: &str) -> bool {
    suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `name` is the trash folder made for a worktree named `base_name`.
pub(crate) fn is_trash_of(base_name: &str, name: &str) -> bool {
    !base_name.is_empty()
        && name
            .strip_prefix(base_name)
            .and_then(|rest| rest.strip_prefix(TRASH_MARK))
            .is_some_and(is_hex_suffix)
}

fn is_trash_name(name: &str) -> bool {
    name.rsplit_once(TRASH_MARK)
        .is_some_and(|(base, suffix)| !base.is_empty() && is_hex_suffix(suffix))
}

fn is_link(path: &Path, metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || std::fs::read_link(path).is_ok()
}

fn make_writable(path: &Path, metadata: &std::fs::Metadata) -> io::Result<()> {
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        if !metadata.is_dir() {
            return Ok(());
        }
        use std::os::unix::fs::PermissionsExt as _;
        let mode = permissions.mode();
        let writable = mode | 0o700;
        if writable != mode {
            permissions.set_mode(writable);
            std::fs::set_permissions(path, permissions)?;
        }
    }
    #[cfg(not(unix))]
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn make_tree_writable(path: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if is_link(path, &metadata) {
        return Ok(());
    }
    make_writable(path, &metadata)?;
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            make_tree_writable(&entry?.path())?;
        }
    }
    Ok(())
}

fn remove_link(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
}

/// Deletes `path`, making read-only folders and files writable first. Links go, the target stays.
pub(crate) fn remove_tree(path: &Path) -> io::Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if is_link(path, &metadata) {
        return remove_link(path);
    }
    if !metadata.is_dir() {
        let _ = make_writable(path, &metadata);
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        };
    }
    let _ = make_tree_writable(path);
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Finishes removing the trash siblings an earlier, stopped removal of `worktree_path` left.
pub(crate) fn clean_trash_siblings(worktree_path: &str) {
    let parent = dirname(worktree_path);
    let base = basename(worktree_path);
    let Ok(entries) = std::fs::read_dir(&parent) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_trash_of(base, &name) {
            continue;
        }
        let path = entry.path();
        if let Err(cause) = remove_tree(&path) {
            tracing::warn!(
                path = %path.display(),
                %cause,
                "Could not remove a worktree's leftover trash"
            );
        }
    }
}

fn sweep_directory(parent: &Path, depth: usize) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        if is_trash_name(&name) {
            if let Err(cause) = remove_tree(&path) {
                tracing::warn!(
                    path = %path.display(),
                    %cause,
                    "Could not finish an interrupted worktree removal"
                );
            }
            continue;
        }
        if depth >= MAX_SWEEP_DEPTH {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir()
            && !is_link(&path, &metadata)
            && std::fs::symlink_metadata(path.join(".git")).is_err()
        {
            sweep_directory(&path, depth + 1);
        }
    }
}

/// Finishes removing trash folders under the managed worktree roots on a cleanup sweep.
pub(crate) fn sweep_trash(roots: &[String]) {
    for root in roots {
        sweep_directory(Path::new(root), 0);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::worktrees_directory::join;

    #[test]
    fn recognizes_only_trash_names_of_the_worktree() {
        assert!(is_trash_of("feature", "feature.trash-0000ab"));
        assert!(is_trash_of("feature", "feature.trash-ffffff"));
        assert!(!is_trash_of("feature", "feature.trash-0000a"));
        assert!(!is_trash_of("feature", "feature.trash-0000abc"));
        assert!(!is_trash_of("feature", "other.trash-0000ab"));
        assert!(!is_trash_of("", ".trash-0000ab"));
        assert!(is_trash_name("release.trash-123abc"));
        assert!(!is_trash_name("release.trash-123abz"));
    }

    #[test]
    fn finishes_trash_left_by_a_stopped_removal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_string_lossy().into_owned();
        let worktree = join(&root, "feature");
        let trash = join(&root, "feature.trash-0000ab");
        let other = join(&root, "other.trash-0000ab");
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(join(&trash, "file.txt"), "x\n").unwrap();
        clean_trash_siblings(&worktree);
        assert!(!Path::new(&trash).exists());
        assert!(Path::new(&other).exists());
    }
}
