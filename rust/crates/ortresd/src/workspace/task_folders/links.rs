//! The links and folders of `TaskFolders.ts` on disk.
//!
//! `exists` and `stat` follow links, `read_link` does not: a dangling link is found by the second
//! only.

use std::io;
use std::path::MAIN_SEPARATOR;

use ortres_protocol::message::error_defect;
use serde_json::Value;

use super::make_directory;
use crate::known_workspaces::is_within_root;
use crate::nested_defect::{file_system_defect, symlink_defect};
use crate::remove_empty_directory::remove_empty_directory;
use crate::workspace::workspace_folders::FolderFileSystem;
use crate::workspace_paths::path_resolve;
use crate::worktrees_directory::{dirname, join};

fn read_directory(fs: &dyn FolderFileSystem, path: &str) -> Result<Vec<String>, Value> {
    (fs.read_directory(path)).map_err(|cause| file_system_defect("readDirectory", path, &cause))
}

fn is_directory(fs: &dyn FolderFileSystem, path: &str) -> Result<bool, Value> {
    (fs.is_directory(path)).map_err(|cause| file_system_defect("stat", path, &cause))
}

fn remove_link(path: &str) -> Result<(), Value> {
    unlink(path).map_err(|cause| file_system_defect("remove", path, &cause))
}

/// Whether something is at `target` that a new checkout cannot take over.
pub(super) fn occupied(fs: &dyn FolderFileSystem, target: &str) -> bool {
    if !fs.exists(target) {
        return false;
    }
    if !fs.is_directory(target).unwrap_or(false) {
        return true;
    }
    !(fs.read_directory(target)).is_ok_and(|names| names.is_empty())
}

/// `linkFolder`. Stands in for a folder that is not a repository: every entry links to the
/// original, so nothing is copied, except the folders that lead to a tracked repository, which are
/// real so a worktree can sit in them.
pub(super) fn link_folder(
    fs: &dyn FolderFileSystem,
    source: &str,
    target: &str,
    tracked_repositories: &[String],
    skip: Option<&str>,
) -> Result<(), Value> {
    make_directory(target)?;
    for name in read_directory(fs, source)? {
        let entry = join(source, &name);
        let link = join(target, &name);
        if name == ".git"
            || skip == Some(name.as_str())
            || tracked_repositories.contains(&entry)
            || fs.exists(&link)
        {
            continue;
        }
        if (tracked_repositories.iter()).any(|repository| is_within_root(repository, &entry)) {
            link_folder(fs, &entry, &link, tracked_repositories, None)?;
        } else {
            symlink(&entry, &link).map_err(|cause| symlink_defect(&entry, &link, &cause))?;
        }
    }
    Ok(())
}

/// `openLinkedPath`. Makes room for a worktree at `relative` inside a linked folder: a link on the
/// way becomes a real folder linking its other entries. Anything there that this service did not
/// link stays.
pub(super) fn open_linked_path(
    fs: &dyn FolderFileSystem,
    source: &str,
    target: &str,
    relative: &str,
) -> Result<bool, Value> {
    let segments: Vec<&str> = relative.split(MAIN_SEPARATOR).collect();
    let mut source = source.to_owned();
    let mut target = target.to_owned();
    for (index, segment) in segments.iter().enumerate() {
        source = join(&source, segment);
        target = join(&target, segment);
        let last = index == segments.len() - 1;
        if let Ok(link) = std::fs::read_link(&target) {
            if path_resolve(&[&dirname(&target), &link.to_string_lossy()]) != source {
                return Ok(false);
            }
            remove_link(&target)?;
            if !last {
                link_folder(fs, &source, &target, &[], segments.get(index + 1).copied())?;
            }
        } else if !last {
            make_directory(&target)?;
        }
    }
    Ok(true)
}

/// `removeLinks`. Unlinks links and removes the folders that leaves empty; files and checkouts
/// stay.
pub(super) fn remove_links(fs: &dyn FolderFileSystem, target: &str) -> Result<bool, Value> {
    if std::fs::read_link(target).is_ok() {
        remove_link(target)?;
        return Ok(true);
    }
    if !fs.exists(target) {
        return Ok(true);
    }
    if !is_directory(fs, target)? || fs.exists(&join(target, ".git")) {
        return Ok(false);
    }
    let mut empty = true;
    for name in read_directory(fs, target)? {
        if !remove_links(fs, &join(target, &name))? {
            empty = false;
        }
    }
    let failed = |error| error_defect("RemoveEmptyDirectoryError", &format!("{error}"));
    Ok(empty && remove_empty_directory(target).map_err(failed)?)
}

/// `holdsOnlyLinks`: whether [`remove_links`] would leave nothing, as only links and folders of
/// links are inside.
pub(super) fn holds_only_links(fs: &dyn FolderFileSystem, target: &str) -> Result<bool, Value> {
    if std::fs::read_link(target).is_ok() || !fs.exists(target) {
        return Ok(true);
    }
    if !is_directory(fs, target)? || fs.exists(&join(target, ".git")) {
        return Ok(false);
    }
    for name in read_directory(fs, target)? {
        if !holds_only_links(fs, &join(target, &name))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Removes a link, never what it points at.
#[cfg(unix)]
pub(super) fn unlink(path: &str) -> io::Result<()> {
    std::fs::remove_file(path)
}

/// Removes a link, never what it points at. Windows removes a link to a folder as a folder.
#[cfg(windows)]
pub(super) fn unlink(path: &str) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt;

    if std::fs::symlink_metadata(path)?
        .file_type()
        .is_symlink_dir()
    {
        std::fs::remove_dir(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// `fileSystem.symlink`.
#[cfg(unix)]
pub(super) fn symlink(target: &str, link: &str) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// `fileSystem.symlink`. Node tells Windows what kind of link to make by what it points at.
#[cfg(windows)]
pub(super) fn symlink(target: &str, link: &str) -> io::Result<()> {
    if std::fs::metadata(target).is_ok_and(|entry| entry.is_dir()) {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::project::project_service::test_fixture::temp_directory;
    use crate::workspace::workspace_folders::HostFolderFileSystem;

    const FS: &HostFolderFileSystem = &HostFolderFileSystem;

    fn write(path: &str) {
        std::fs::create_dir_all(dirname(path)).unwrap();
        std::fs::write(path, "kept").unwrap();
    }

    fn is_link(path: &str) -> bool {
        std::fs::read_link(path).is_ok()
    }

    /// A folder with a file, a plain folder, and a repository two levels down.
    fn source(tmp: &str) -> (String, String) {
        let source = join(tmp, "source");
        write(&join(&source, "notes.txt"));
        write(&join(&join(&source, "docs"), "guide.md"));
        write(&join(&join(&source, "libs"), "shared.txt"));
        let repository = join(&join(&source, "libs"), "api");
        write(&join(&repository, "main.rs"));
        (source, repository)
    }

    #[test]
    fn counts_files_and_filled_folders_as_occupied() {
        let (_folder, tmp) = temp_directory("links-");
        assert!(!occupied(FS, &join(&tmp, "missing")));
        assert!(!occupied(FS, &tmp));
        let file = join(&tmp, "file");
        write(&file);
        assert!(occupied(FS, &file));
        assert!(occupied(FS, &tmp));
    }

    #[test]
    fn links_every_entry_but_the_way_to_a_tracked_repository() {
        let (_folder, tmp) = temp_directory("links-");
        let (source, repository) = source(&tmp);
        let target = join(&tmp, "target");
        link_folder(
            FS,
            &source,
            &target,
            std::slice::from_ref(&repository),
            Some("docs"),
        )
        .unwrap();
        assert!(is_link(&join(&target, "notes.txt")));
        assert!(!FS.exists(&join(&target, "docs")));
        let libs = join(&target, "libs");
        assert!(!is_link(&libs));
        assert!(is_link(&join(&libs, "shared.txt")));
        assert!(!FS.exists(&join(&libs, "api")));
    }

    #[test]
    fn opens_a_linked_folder_for_a_worktree_and_leaves_what_it_did_not_link() {
        let (_folder, tmp) = temp_directory("links-");
        let (source, _) = source(&tmp);
        let target = join(&tmp, "target");
        link_folder(FS, &source, &target, &[], None).unwrap();
        let relative = join("libs", "api");
        assert!(open_linked_path(FS, &source, &target, &relative).unwrap());
        let libs = join(&target, "libs");
        assert!(!is_link(&libs));
        assert!(is_link(&join(&libs, "shared.txt")));
        assert!(!FS.exists(&join(&libs, "api")));

        unlink(&join(&target, "docs")).unwrap();
        symlink(&tmp, &join(&target, "docs")).unwrap();
        assert!(!open_linked_path(FS, &source, &target, "docs").unwrap());
        assert!(is_link(&join(&target, "docs")));
    }

    #[test]
    fn removes_links_without_touching_what_they_point_at() {
        let (_folder, tmp) = temp_directory("links-");
        let (source, repository) = source(&tmp);
        let target = join(&tmp, "target");
        link_folder(FS, &source, &target, &[repository], None).unwrap();
        symlink(&join(&tmp, "gone"), &join(&target, "dangling")).unwrap();
        assert!(holds_only_links(FS, &target).unwrap());
        assert!(remove_links(FS, &target).unwrap());
        assert!(!FS.exists(&target));
        assert!(FS.exists(&join(&join(&source, "docs"), "guide.md")));
        assert!(FS.exists(&join(&join(&source, "libs"), "shared.txt")));
    }

    #[test]
    fn keeps_files_and_checkouts() {
        let (_folder, tmp) = temp_directory("links-");
        let target = join(&tmp, "target");
        let checkout = join(&target, "checkout");
        std::fs::create_dir_all(join(&checkout, ".git")).unwrap();
        assert!(!holds_only_links(FS, &target).unwrap());
        assert!(!remove_links(FS, &target).unwrap());
        assert!(FS.exists(&checkout));
        std::fs::remove_dir_all(&checkout).unwrap();
        let file = join(&target, "own.txt");
        write(&file);
        assert!(!holds_only_links(FS, &target).unwrap());
        assert!(!remove_links(FS, &target).unwrap());
        assert!(FS.exists(&file));
    }
}
