//! Installed packages and build caches that a kept worktree can lose without losing local work:
//! Git-ignored `node_modules` folders, and Git-ignored folders their own tool tagged with
//! `CACHEDIR.TAG`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ortres_fs::read_file::node_realpath;
use ortres_shared::git_patch_path::unquote_git_patch_path;
use ortres_shared::project_settings::WorktreeCleanupRules;

use super::CleanupError;
use super::inputs::StorageCleanupInputs;
use crate::git_execute::GitRun;
use crate::project::project_service::blocking;
use crate::worktrees_directory::{basename, join};

const KIB: usize = 1024;
/// Below this the space is not worth a reinstall. Packages that pnpm clones or hard links from its
/// store measure near zero, so those installs stay.
pub const REBUILDABLE_MIN_BYTES: u64 = 50 * 1024 * 1024;
// https://bford.info/cachedir/: how Cargo, uv and others mark a folder they can fill again.
const CACHE_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
const CACHE_TAG_MAX_BYTES: u64 = 4096;

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn cachedir_tagged(folder: &str) -> bool {
    let tag = join(folder, "CACHEDIR.TAG");
    let metadata = match fs::symlink_metadata(&tag) {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        _ => return false,
    };
    if metadata.len() > CACHE_TAG_MAX_BYTES {
        return false;
    }
    fs::read(tag).is_ok_and(|contents| contents.starts_with(CACHE_TAG_SIGNATURE))
}

/// Ignored `node_modules`, and ignored folders their own tool tagged as a cache. Any other may be
/// handmade. Git lists only folders that track nothing, never a symlink or a repository. HEAD
/// counts as tracked too: after `git rm --cached`, an edit to the file exists only on disk.
/// Folders are grouped by what has to go together.
pub async fn rebuildable_folders(
    inputs: &dyn StorageCleanupInputs,
    root: &str,
    rules: &WorktreeCleanupRules,
) -> Result<Vec<Vec<String>>, CleanupError> {
    // Bound to this folder, so `core.worktree` can't make Git answer for another one.
    let env = || {
        vec![
            ("GIT_DIR".to_owned(), join(root, ".git")),
            ("GIT_WORK_TREE".to_owned(), root.to_owned()),
        ]
    };
    let mut list = GitRun::new(
        "StorageCleanup.rebuildableFolders",
        root,
        owned(&[
            "-c",
            "core.quotePath=true",
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--with-tree=HEAD",
        ]),
    );
    list.env = env();
    list.max_output = 16 * KIB * KIB;
    list.append_truncation_marker = true;
    let ignored = inputs.execute(list).await?;
    if ignored.stdout_truncated {
        return Ok(Vec::new());
    }
    let mut packages: HashMap<String, String> = HashMap::new();
    let mut caches: HashMap<String, String> = HashMap::new();
    for line in ignored.stdout.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let entry = if line.starts_with('"') {
            unquote_git_patch_path(line)
        } else {
            line.to_owned()
        };
        let Some(name) = entry.strip_suffix('/') else {
            continue;
        };
        // A name that is not valid UTF-8 decodes to text that is not the path on disk.
        if entry.contains('\u{FFFD}') {
            continue;
        }
        let relative = name.replace('/', std::path::MAIN_SEPARATOR_STR);
        let folder = join(root, &relative);
        // Windows Git lists a junction as a folder, and its target can be anywhere.
        let target = folder.clone();
        let real = blocking(move || node_realpath(&target)).await.ok();
        if real.as_deref() != Some(folder.as_str()) {
            continue;
        }
        if basename(&folder) == "node_modules" {
            packages.insert(name.to_owned(), folder);
            continue;
        }
        // This rule promises to keep every ignored file outside node_modules.
        if rules.worktree_keep_when == "any-local-files" {
            continue;
        }
        let target = folder.clone();
        if blocking(move || cachedir_tagged(&target)).await {
            caches.insert(name.to_owned(), folder);
        }
    }
    let found: Vec<String> = packages.keys().chain(caches.keys()).cloned().collect();
    if found.is_empty() {
        return Ok(Vec::new());
    }
    // Git also lists a folder its rules keep when everything inside happens to be ignored, such as
    // a lone .env. Only a rule for the folder itself says that all of it can go.
    let mut check = GitRun::new(
        "StorageCleanup.ignoredFolders",
        root,
        owned(&["check-ignore", "-z", "--stdin"]),
    );
    check.env = env();
    check.stdin = Some(found.iter().map(|name| format!("{name}\0")).collect());
    check.allow_non_zero_exit = true;
    check.max_output = 16 * KIB * KIB;
    let checked = inputs.execute(check).await?;
    let names: Vec<&str> = checked.stdout.split('\0').collect();
    let installed: Vec<String> = names
        .iter()
        .filter_map(|name| packages.get(*name).cloned())
        .collect();
    let cached: Vec<Vec<String>> = names
        .iter()
        .filter_map(|name| caches.get(*name).map(|folder| vec![folder.clone()]))
        .collect();
    if installed.is_empty() {
        Ok(cached)
    } else {
        Ok(std::iter::once(installed).chain(cached).collect())
    }
}

/// A delete that was cut short left its rest here (see [`remove_rebuildable_folders`]).
pub fn holds_cut_delete(folder: &str) -> bool {
    match fs::read_dir(folder) {
        Ok(entries) => entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".removing-")
        }),
        Err(_) => true,
    }
}

/// Nested repositories and links are checked before anything inside is deleted.
fn inspect_no_repository(directory: &str, mut links: Option<&mut Vec<String>>) -> io::Result<()> {
    let mut names = HashSet::new();
    let mut children = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        names.insert(name.to_lowercase());
        let target = join(directory, &name);
        let file_type = entry.file_type()?;
        if file_type.is_symlink()
            && let Some(links) = links.as_deref_mut()
        {
            links.push(target);
        } else if file_type.is_dir() {
            children.push(target);
        }
    }
    if names.contains(".git")
        || (names.contains("head") && names.contains("objects") && names.contains("refs"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("'{directory}' is a Git repository"),
        ));
    }
    for child in children {
        inspect_no_repository(&child, links.as_deref_mut())?;
    }
    Ok(())
}

fn aside_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!(
        ".removing-{:x}{:x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed) ^ nanos as u64
    )
}

fn stage_rebuildable(
    folders: &[String],
    asides: &mut Vec<String>,
    moved: &mut Vec<(String, String)>,
    links: &mut Vec<String>,
    tags: &mut HashMap<String, Option<SystemTime>>,
) -> io::Result<()> {
    for folder in folders {
        // A folder swapped for a link since it was measured leads somewhere else.
        let metadata = fs::symlink_metadata(folder)?;
        let real = node_realpath(folder)?;
        if !metadata.is_dir() || real.as_str() != folder.as_str() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("'{folder}' is not a folder in this worktree"),
            ));
        }
        let names: Vec<String> = fs::read_dir(folder)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<_>>()?;
        let aside = join(folder, &aside_name());
        fs::create_dir(&aside)?;
        asides.push(aside.clone());
        for name in names {
            let from = join(folder, &name);
            let to = join(&aside, &name);
            let metadata = fs::symlink_metadata(&from)?;
            if name == "CACHEDIR.TAG" && metadata.file_type().is_file() {
                tags.insert(from, metadata.modified().ok());
                continue;
            }
            fs::rename(&from, &to)?;
            moved.push((from, to));
        }
    }
    // The last look before anything is deleted: a clone made since the folders were measured.
    for aside in asides.iter() {
        inspect_no_repository(aside, Some(&mut *links))?;
    }
    Ok(())
}

/// Deletes ignored folders that an install or build fills again, or leaves them all as they were.
/// Each folder's entries first move into a folder inside it. A file in use on Windows stops that
/// with nothing lost, and no installer mistakes a half-deleted folder for a finished install. A
/// delete that is cut short stays inside the ignored folder, where the next cleanup finds it.
pub fn remove_rebuildable_folders(folders: &[String]) -> io::Result<()> {
    let mut asides: Vec<String> = Vec::new();
    let mut moved: Vec<(String, String)> = Vec::new();
    let mut links: Vec<String> = Vec::new();
    // What marks a folder as deletable stays in place until everything else is gone.
    let mut tags: HashMap<String, Option<SystemTime>> = HashMap::new();
    let staged = stage_rebuildable(folders, &mut asides, &mut moved, &mut links, &mut tags);
    if let Err(error) = staged {
        // Something may have written the same name again. That one is newer, so the old one stays
        // aside.
        for (from, to) in moved.iter().rev() {
            if fs::symlink_metadata(from).is_err() {
                let _ = fs::rename(to, from);
            }
        }
        for aside in &asides {
            if fs::read_dir(aside).is_ok_and(|entries| entries.count() == 0) {
                let _ = fs::remove_dir(aside);
            }
        }
        return Err(error);
    }
    for link in &links {
        let _ = fs::remove_file(link).or_else(|_| fs::remove_dir(link));
    }
    for (index, folder) in folders.iter().enumerate() {
        let aside = &asides[index];
        fs::remove_dir_all(aside)?;
        if Path::new(aside).exists() {
            return Err(io::Error::other(format!(
                "'{aside}' is still there after deleting it"
            )));
        }
        // Anything written since the move is not what was measured, so it stays with its folder.
        let names: Vec<String> = fs::read_dir(folder)?
            .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
            .collect::<io::Result<_>>()?;
        let unchanged = names.iter().all(|name| {
            let entry = join(folder, name);
            let current = fs::symlink_metadata(&entry)
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            tags.get(&entry).is_some_and(|saved| *saved == current)
        });
        if !unchanged {
            continue;
        }
        for name in &names {
            let entry = join(folder, name);
            match fs::remove_file(&entry) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        match fs::remove_dir(folder) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
