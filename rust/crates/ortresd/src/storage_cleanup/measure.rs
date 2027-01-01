//! How much removing a worktree would free, and whether anything in it must not be removed.
//! The walk never follows a link; whatever it cannot read makes the answer "not inspected".

use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ortres_fs::read_file::node_realpath;
use serde_json::Value;

use super::inputs::StorageCleanupInputs;
use super::{ORPHAN_WORKTREE_GRACE_MS, inside, path_key, resolve};
use crate::git_execute::GitRun;
use crate::project::project_service::blocking;
use crate::worktrees_directory::{dirname, join};

pub const NOT_INSPECTED: &str = "worktree could not be fully inspected";
pub const NESTED_REPOSITORY: &str = "contains a nested Git repository";
/// For walks under a workspace lease, which provider startup waits on, or repeated under one.
pub const MEASURE_LIMIT: Duration = Duration::from_secs(30);
const ENTRY_LIMIT: usize = 2_000_000;
pub const SUBMODULE_FOREACH: &[&str] = &[
    "submodule",
    "foreach",
    "--recursive",
    "--quiet",
    "printf \"%s\\0\" \"$toplevel/$sm_path\"",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectRepositories {
    No,
    /// Below the root.
    Checkout,
    /// A plain folder is not a checkout, so a repository at its root counts like one below it.
    PlainFolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measurement {
    pub bytes: Option<u64>,
    pub reason: Option<String>,
}

impl Measurement {
    pub fn refused(reason: &str) -> Self {
        Self {
            bytes: None,
            reason: Some(reason.to_owned()),
        }
    }
}

/// Called before a folder of the walk is listed, so a test can act in between.
pub type OnReadDirectory = Arc<dyn Fn(&str) + Send + Sync>;

/// Stops the walk when the future that waits for it is dropped, as when it runs out of time.
struct Cancel(Arc<AtomicBool>);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// `path.isAbsolute(x) || x` starts with two separators: statting such a path makes Windows sign in
/// to its host with the user's credentials, and an agent can write it.
fn is_network_path(path: &str) -> bool {
    let mut characters = path.chars();
    matches!(characters.next(), Some('\\' | '/')) && matches!(characters.next(), Some('\\' | '/'))
}

/// `storeDir` and `virtualStoreDir` of `node_modules/.modules.yaml`: JSON since pnpm 11, YAML
/// before. Only plain top-level scalars are read from YAML; anything else leaves the store in.
fn modules_manifest(text: &str) -> Option<(String, Option<String>)> {
    if let Ok(manifest) = serde_json::from_str::<Value>(text) {
        let store = manifest["storeDir"].as_str()?.to_owned();
        let virtual_store = match manifest.get("virtualStoreDir") {
            None => None,
            Some(value) => Some(value.as_str()?.to_owned()),
        };
        return Some((store, virtual_store));
    }
    let scalar = |key: &str| -> Option<Option<String>> {
        let Some(value) = text
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
        else {
            return Some(None);
        };
        let value = value.trim();
        if let Some(quoted) = value.strip_prefix('\'') {
            return Some(Some(quoted.strip_suffix('\'')?.replace("''", "'")));
        }
        if value.starts_with('"') {
            return serde_json::from_str::<String>(value).ok().map(Some);
        }
        if value.is_empty() || value.starts_with(['[', '{', '&', '*', '!', '|', '>', '#']) {
            return None;
        }
        Some(Some(value.to_owned()))
    };
    Some((scalar("storeDir")??, scalar("virtualStoreDir")?))
}

#[cfg(unix)]
fn device(metadata: &Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::dev(metadata)
}

/// pnpm imports packages by clone or reflink when its store shares a device with the worktree.
/// Those files have one link but share blocks with the store, so removing them frees almost
/// nothing. A store on another device forces real copies, which still count.
fn shared_pnpm_virtual_store(root: &str) -> Option<String> {
    let node_modules = join(root, "node_modules");
    let text = fs::read_to_string(join(&node_modules, ".modules.yaml")).ok()?;
    let (store_dir, virtual_store_dir) = modules_manifest(&text)?;
    if is_network_path(&store_dir)
        || is_network_path(virtual_store_dir.as_deref().unwrap_or_default())
    {
        return None;
    }
    let virtual_store = crate::workspace_paths::path_resolve(&[
        &node_modules,
        virtual_store_dir.as_deref().unwrap_or(".pnpm"),
    ]);
    let store = fs::metadata(&store_dir).ok()?;
    let linked = fs::metadata(&virtual_store).ok()?;
    #[cfg(unix)]
    let same = device(&store) == device(&linked);
    // Windows gives no device id in std. Node compares them, so a store on the same drive is
    // skipped there too.
    #[cfg(not(unix))]
    let same = {
        let _ = (store, linked);
        let drive = |path: &str| path.get(..2).map(str::to_lowercase);
        drive(&resolve(&store_dir)) == drive(&virtual_store)
    };
    same.then_some(virtual_store)
}

/// The bytes removing a file frees: nothing for one with other links.
fn freed_bytes(metadata: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return 0;
        }
        metadata.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        metadata.len()
    }
}

/// A gitfile whose target is missing holds no repository data. An unreadable one counts. Parsed and
/// joined as Git does: only trailing CR/LF is stripped, and `..` is left to the kernel so a
/// symlinked parent resolves the same way.
fn is_dangling_gitfile(directory: &str, name: &str) -> bool {
    let git_path = join(directory, name);
    if !fs::symlink_metadata(&git_path).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let Ok(contents) = fs::read_to_string(&git_path) else {
        return false;
    };
    let contents = contents.trim_end_matches(['\r', '\n']);
    let Some(git_dir) = contents
        .strip_prefix("gitdir: ")
        .filter(|dir| !dir.is_empty())
    else {
        return false;
    };
    if is_network_path(git_dir) {
        return false;
    }
    let target = if std::path::Path::new(git_dir).is_absolute() {
        git_dir.to_owned()
    } else {
        format!("{directory}/{git_dir}")
    };
    matches!(fs::exists(target), Ok(false))
}

struct Walk {
    root: String,
    inspect: InspectRepositories,
    /// Measure only these folders inside the worktree. They must not hold any repository.
    folders: Option<Vec<String>>,
    /// Keys of the repositories Git already guards.
    repositories: HashSet<String>,
    module_stores: Vec<String>,
    cancelled: Arc<AtomicBool>,
    on_read_directory: Option<OnReadDirectory>,
}

/// One entry of the walk. `None` when it could not be fully looked at.
struct Seen {
    bytes: u64,
    names: Vec<String>,
    children: Vec<String>,
}

impl Walk {
    fn is_nested_repository(&self, target: &str, names: &[String]) -> bool {
        let key = path_key(target);
        if self.repositories.contains(&key)
            || (self.module_stores.iter()).any(|store| &key == store || inside(store, &key))
        {
            return false;
        }
        let markers: HashSet<String> = names.iter().map(|name| name.to_lowercase()).collect();
        markers.contains(".git")
            || (markers.contains("head") && markers.contains("objects") && markers.contains("refs"))
    }

    fn list(&self, directory: &str) -> io::Result<Vec<fs::DirEntry>> {
        if let Some(hook) = &self.on_read_directory {
            hook(directory);
        }
        fs::read_dir(directory)?.collect()
    }

    fn look(&self, target: &str, skipped: Option<&str>) -> io::Result<Option<Seen>> {
        let mut seen = Seen {
            bytes: 0,
            names: Vec::new(),
            children: Vec::new(),
        };
        let in_store = skipped.is_some_and(|store| target == store || inside(store, target));
        if in_store && self.inspect == InspectRepositories::No {
            return Ok(Some(seen));
        }
        let metadata = fs::symlink_metadata(target)?;
        if metadata.is_symlink() {
            return Ok(Some(seen));
        }
        if node_realpath(target)? != target {
            return Ok(None);
        }
        if metadata.is_dir() {
            for entry in self.list(target)? {
                // A name that is not text could not be walked or matched.
                let Ok(name) = entry.file_name().into_string() else {
                    return Ok(None);
                };
                // The store is excluded from reclaimed bytes; only its directories are walked.
                if !in_store || entry.file_type()?.is_dir() {
                    seen.children.push(name.clone());
                }
                seen.names.push(name);
            }
        } else if metadata.is_file() {
            // Removing a shared hardlink leaves its blocks allocated.
            seen.bytes = freed_bytes(&metadata);
        }
        Ok(Some(seen))
    }

    fn run(&self) -> io::Result<Measurement> {
        let skipped = shared_pnpm_virtual_store(&self.root);
        let mut pending = self
            .folders
            .clone()
            .unwrap_or_else(|| vec![self.root.clone()]);
        let mut entries = 1usize;
        let mut bytes = 0u64;
        while let Some(target) = pending.pop() {
            if self.cancelled.load(Ordering::Relaxed) {
                return Ok(Measurement::refused(NOT_INSPECTED));
            }
            let Some(mut seen) = self.look(&target, skipped.as_deref())? else {
                return Ok(Measurement::refused(NOT_INSPECTED));
            };
            if self.inspect != InspectRepositories::No
                && self.is_nested_repository(&target, &seen.names)
            {
                if self.folders.is_none() {
                    seen.names.retain(|name| {
                        name.to_lowercase() != ".git" || !is_dangling_gitfile(&target, name)
                    });
                }
                if self.is_nested_repository(&target, &seen.names) {
                    return Ok(Measurement::refused(NESTED_REPOSITORY));
                }
            }
            bytes += seen.bytes;
            entries += seen.names.len();
            if entries > ENTRY_LIMIT {
                return Ok(Measurement::refused(NOT_INSPECTED));
            }
            for name in seen.children {
                let child = join(&target, &name);
                if !inside(&self.root, &child) {
                    return Ok(Measurement::refused(NOT_INSPECTED));
                }
                pending.push(child);
            }
        }
        Ok(Measurement {
            bytes: Some(bytes),
            reason: None,
        })
    }
}

/// `measureWorktree`. No time limit: the entry cap bounds the walk, and a removal that timed out
/// would repeat the whole walk on every sweep without ever deleting the worktree.
pub async fn measure_worktree(
    inputs: &dyn StorageCleanupInputs,
    worktree_path: &str,
    inspect: InspectRepositories,
    on_read_directory: Option<OnReadDirectory>,
) -> Measurement {
    let refused = || Measurement::refused(NOT_INSPECTED);
    let path = worktree_path.to_owned();
    let Ok(root) = blocking(move || node_realpath(&path)).await else {
        return refused();
    };
    let mut repositories = HashSet::new();
    let mut module_stores = Vec::new();
    if inspect != InspectRepositories::PlainFolder {
        repositories.insert(path_key(&root));
    }
    if inspect == InspectRepositories::Checkout {
        let gitmodules = join(&root, ".gitmodules");
        let Ok(exists) = blocking(move || fs::exists(gitmodules)).await else {
            return refused();
        };
        if exists {
            let mut run = GitRun::new(
                "StorageCleanup.nestedRepositories",
                &root,
                SUBMODULE_FOREACH
                    .iter()
                    .map(|arg| (*arg).to_owned())
                    .collect(),
            );
            run.max_output = 64 * 1024;
            let Ok(submodules) = inputs.execute(run).await else {
                return refused();
            };
            if submodules.stdout_truncated || submodules.stderr_truncated {
                return refused();
            }
            for submodule in submodules
                .stdout
                .split('\0')
                .filter(|path| !path.is_empty())
            {
                let submodule = resolve(submodule);
                let git = join(&submodule, ".git");
                repositories.insert(path_key(&submodule));
                repositories.insert(path_key(&git));
                module_stores.push(path_key(&join(&git, "modules")));
            }
        }
    }
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    let walk = Walk {
        root,
        inspect,
        folders: None,
        repositories,
        module_stores,
        cancelled: Arc::clone(&cancel.0),
        on_read_directory,
    };
    blocking(move || walk.run().unwrap_or_else(|_| refused())).await
}

/// `measureWorktree` with only these folders inside the worktree. They must not hold any
/// repository.
pub async fn measure_folders(
    worktree_path: &str,
    folders: &[String],
    on_read_directory: Option<OnReadDirectory>,
) -> Measurement {
    let refused = || Measurement::refused(NOT_INSPECTED);
    let path = worktree_path.to_owned();
    let Ok(root) = blocking(move || node_realpath(&path)).await else {
        return refused();
    };
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    let folders = folders.to_vec();
    let walk = Walk {
        root,
        inspect: InspectRepositories::PlainFolder,
        folders: Some(folders),
        repositories: HashSet::new(),
        module_stores: Vec::new(),
        cancelled: Arc::clone(&cancel.0),
        on_read_directory,
    };
    blocking(move || walk.run().unwrap_or_else(|_| refused())).await
}

/// `measureWorktreeBounded`.
pub async fn measure_worktree_bounded(
    inputs: &dyn StorageCleanupInputs,
    worktree_path: &str,
    inspect: InspectRepositories,
    on_read_directory: Option<OnReadDirectory>,
) -> Measurement {
    let measured = measure_worktree(inputs, worktree_path, inspect, on_read_directory);
    tokio::time::timeout(MEASURE_LIMIT, measured)
        .await
        .unwrap_or_else(|_| Measurement::refused(NOT_INSPECTED))
}

/// A worktree is active when any file in it was touched in the grace window. The root's mtime alone
/// misses an agent working deep inside the checkout it created. An error when the root itself
/// cannot be read.
pub fn worktree_active(worktree_path: &str, now: i64) -> io::Result<bool> {
    let recent = now - ORPHAN_WORKTREE_GRACE_MS;
    if modified_after(&fs::metadata(worktree_path)?, recent) {
        return Ok(true);
    }
    let mut pending = vec![worktree_path.to_owned()];
    let mut visited = 0;
    while visited < 5000 {
        let Some(directory) = pending.pop() else {
            break;
        };
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name == "node_modules" || name == ".git" {
                continue;
            }
            let target = join(&directory, &name.to_string_lossy());
            if !inside(worktree_path, &target) {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(&target) else {
                continue;
            };
            if metadata.is_symlink() {
                continue;
            }
            visited += 1;
            if modified_after(&metadata, recent) {
                return Ok(true);
            }
            if metadata.is_dir() {
                pending.push(target);
            }
        }
    }
    Ok(false)
}

pub fn modified_millis(metadata: &Metadata) -> Option<i64> {
    let modified = metadata.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

fn modified_after(metadata: &Metadata, recent: i64) -> bool {
    modified_millis(metadata).is_some_and(|modified| modified > recent)
}

/// The parent folder's key, for walking up from a referenced path.
pub fn parent_key(key: &str) -> String {
    path_key(&dirname(key))
}
