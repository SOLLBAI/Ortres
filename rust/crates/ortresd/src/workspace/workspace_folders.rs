#![allow(dead_code)]

//! Port of `apps/server/src/workspace/WorkspaceFolders.ts`.
//!
//! `ProjectStoreV2.get` and `TaskFolderStore.findContaining` are inputs. The disk is read on
//! blocking threads, one folder after another.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt};
use ortres_fs::metadata::namespaced_path;
use ortres_fs::read_file::node_realpath;
use ortres_orchestration::project_commands::ProjectTrackedFolder;
use ortres_paths::expand_home_path;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimeWorkspace, ProviderAdapterV2RuntimeWorkspaceFolder,
};
use ortres_shared::js_text::{is_js_space, js_trim, js_trim_end, js_trim_start};
use ortres_shared::t3_project_file::parse_t3_project_file;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::known_workspaces::is_within_root;
use crate::lenient_json::parse_lenient_json;
use crate::workspace_paths::{path_relative, path_resolve};

/// `PROJECT_TRACKED_FOLDERS_MAX` in packages/contracts/src/project.ts.
pub(crate) const PROJECT_TRACKED_FOLDERS_MAX: usize = 128;
/// Each one costs a status per turn.
const THREAD_SUBMODULES_MAX: usize = 32;
/// What `ProjectTrackedFolder.name` allows, in UTF-16 units.
const FOLDER_NAME_MAX: usize = 128;
const CODE_WORKSPACE_EXTENSION: &str = ".code-workspace";
const T3_PROJECT_FILE_NAME: &str = "t3.json";

/// A tracked folder a thread works in, besides its own cwd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadFolder {
    pub name: String,
    pub path: String,
    pub is_git_repository: bool,
    /// The folder `path` is a checkout of. Absent when `path` is that folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadWorkspace {
    pub folders: Vec<ThreadFolder>,
    /// Paths of the folders outside the thread's cwd, which an agent needs granted to reach.
    pub extra_roots: Vec<String>,
}

impl From<ThreadWorkspace> for ProviderAdapterV2RuntimeWorkspace {
    fn from(workspace: ThreadWorkspace) -> Self {
        Self {
            folders: workspace
                .folders
                .into_iter()
                .map(|folder| ProviderAdapterV2RuntimeWorkspaceFolder {
                    name: folder.name,
                    path: folder.path,
                    is_git_repository: folder.is_git_repository,
                })
                .collect(),
            extra_roots: workspace.extra_roots,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceFoldersOperation {
    List,
    Scan,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub struct WorkspaceFoldersError {
    pub operation: WorkspaceFoldersOperation,
    pub detail: String,
}

impl WorkspaceFoldersError {
    fn list(detail: impl Into<String>) -> Self {
        Self {
            operation: WorkspaceFoldersOperation::List,
            detail: detail.into(),
        }
    }

    fn scan(detail: impl Into<String>) -> Self {
        Self {
            operation: WorkspaceFoldersOperation::Scan,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for WorkspaceFoldersError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for WorkspaceFoldersError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceFolderState {
    Git,
    Plain,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceFolder {
    pub name: String,
    pub path: String,
    pub state: WorkspaceFolderState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceListFoldersResult {
    pub folders: Vec<WorkspaceFolder>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceScannedFolderSource {
    Child,
    CodeWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceScannedFolder {
    pub path: String,
    pub name: String,
    pub is_git_repository: bool,
    pub source: WorkspaceScannedFolderSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceScanFoldersResult {
    pub workspace_root: String,
    pub is_git_repository: bool,
    pub code_workspace_file: Option<String>,
    pub folders: Vec<WorkspaceScannedFolder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFolderRepository {
    pub repository_path: String,
    pub worktree_path: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFolder {
    pub root: String,
    pub project_id: String,
    pub project_root: String,
    pub anchor: String,
    pub project_path: String,
    pub project_is_worktree: bool,
    pub repositories: Vec<TaskFolderRepository>,
}

/// The members of a project row this service reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFolders {
    pub workspace_root: String,
    pub tracked_folders: Vec<ProjectTrackedFolder>,
}

/// The `FileSystem` calls the walk makes.
pub trait FolderFileSystem: Send + Sync {
    /// `readDirectory`: the names, unsorted.
    fn read_directory(&self, path: &str) -> io::Result<Vec<String>>;
    /// `stat(path).type === "Directory"`, through links.
    fn is_directory(&self, path: &str) -> io::Result<bool>;
    /// `exists`, with a failure to look taken as absent.
    fn exists(&self, path: &str) -> bool;
    fn real_path(&self, path: &str) -> io::Result<String>;
    /// Fails for anything but a file: a pipe would never end.
    fn read_file_string(&self, path: &str) -> io::Result<String>;
}

pub struct HostFolderFileSystem;

impl FolderFileSystem for HostFolderFileSystem {
    fn read_directory(&self, path: &str) -> io::Result<Vec<String>> {
        std::fs::read_dir(namespaced_path(path))?
            .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
            .collect()
    }

    fn is_directory(&self, path: &str) -> io::Result<bool> {
        Ok(std::fs::metadata(namespaced_path(path))?.is_dir())
    }

    fn exists(&self, path: &str) -> bool {
        let path = namespaced_path(path);
        // Node's `access` sees a dangling link on Windows only: it reads the link's attributes.
        if cfg!(windows) {
            std::fs::symlink_metadata(path).is_ok()
        } else {
            std::fs::metadata(path).is_ok()
        }
    }

    fn real_path(&self, path: &str) -> io::Result<String> {
        node_realpath(path)
    }

    fn read_file_string(&self, path: &str) -> io::Result<String> {
        let path = namespaced_path(path);
        if !std::fs::metadata(&path)?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let bytes = std::fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
    }
}

/// `path.basename` of a resolved path.
fn basename(path: &str) -> &str {
    let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let path = if cfg!(windows) && path.as_bytes().get(1) == Some(&b':') {
        &path[2..]
    } else {
        path
    };
    let trimmed = path.trim_end_matches(separator);
    trimmed
        .rfind(separator)
        .map_or(trimmed, |index| &trimmed[index + 1..])
}

fn join(folder: &str, name: &str) -> String {
    path_resolve(&[folder, name])
}

/// `names.toSorted()`: by UTF-16 code units.
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    names
}

fn is_visible(name: &str) -> bool {
    !name.starts_with('.') && name != "node_modules"
}

fn bounded_name(name: &str) -> String {
    let trimmed = js_trim_start(name);
    let mut units = 0;
    let end = trimmed
        .char_indices()
        .find(|(_, c)| {
            units += c.len_utf16();
            units > FOLDER_NAME_MAX
        })
        .map_or(trimmed.len(), |(index, _)| index);
    js_trim_end(&trimmed[..end]).to_owned()
}

/// Submodule paths a `.gitmodules` file declares, relative to its folder with `/` separators.
pub fn parse_gitmodules_paths(text: &str) -> Vec<String> {
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter_map(|line| {
            let value = js_trim_start(js_trim_start(line).strip_prefix("path")?)
                .strip_prefix('=')?
                .trim_matches(is_js_space);
            // The pattern's `.` matches no line terminator.
            if value.contains(['\r', '\u{2028}', '\u{2029}']) {
                return None;
            }
            let normalized = value.replace('"', "").replace('\\', "/");
            let normalized = normalized.trim_end_matches('/');
            (!normalized.is_empty()).then(|| normalized.to_owned())
        })
        .collect()
}

/// `folderProbes`, with the services they share.
struct Probes<'a> {
    file_system: &'a dyn FolderFileSystem,
}

impl Probes<'_> {
    /// Sandboxes and containment checks work on what a path resolves to, not on a link's name.
    fn real_path(&self, target: &str) -> String {
        self.file_system
            .real_path(target)
            .unwrap_or_else(|_| target.to_owned())
    }

    /// A repository is a folder with its own `.git`; a folder deeper inside one is plain files.
    fn state(&self, folder: &str) -> WorkspaceFolderState {
        if self.file_system.exists(&join(folder, ".git")) {
            WorkspaceFolderState::Git
        } else if self.file_system.exists(folder) {
            WorkspaceFolderState::Plain
        } else {
            WorkspaceFolderState::Missing
        }
    }

    fn classify_all(&self, folders: Vec<ProjectTrackedFolder>) -> Vec<WorkspaceFolder> {
        folders
            .into_iter()
            .map(|folder| WorkspaceFolder {
                state: self.state(&folder.path),
                name: folder.name,
                path: folder.path,
                discovered: folder.discovered,
            })
            .collect()
    }

    /// A linked worktree and a submodule keep `.git` as a file; both follow another repository.
    fn owns_history(&self, folder: &str) -> bool {
        self.file_system
            .is_directory(&join(folder, ".git"))
            .unwrap_or(false)
    }

    fn child_folders(&self, folder: &str) -> Vec<String> {
        sorted(self.file_system.read_directory(folder).unwrap_or_default())
            .into_iter()
            .filter(|name| is_visible(name))
            .map(|name| join(folder, &name))
            .collect()
    }

    fn read_text(&self, path: &str) -> String {
        self.file_system.read_file_string(path).unwrap_or_default()
    }

    /// The paths of the folders that resolve outside `cwd`, as named and as resolved.
    fn extra_roots(&self, folders: &[ThreadFolder], cwd: &str) -> Vec<String> {
        let mut roots = Vec::new();
        for folder in folders {
            let real = self.real_path(&folder.path);
            if is_within_root(&real, cwd) {
                continue;
            }
            for root in [folder.path.clone(), real] {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
        }
        roots
    }
}

struct NamedFolder {
    path: String,
    name: String,
    source: WorkspaceScannedFolderSource,
}

/// `Schema.optional(Schema.String)`: `Err` when the member is there and no string.
fn optional_string<'a>(object: &'a Value, key: &str) -> Result<Option<&'a str>, ()> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or(()),
    }
}

/// The `path` and `name` of each folder a `.code-workspace` document lists.
fn decode_code_workspace(text: &str) -> Option<Vec<(Option<String>, Option<String>)>> {
    let document = parse_lenient_json(text)?;
    let Some(folders) = document.as_object()?.get("folders") else {
        return Some(Vec::new());
    };
    folders
        .as_array()?
        .iter()
        .map(|folder| {
            folder.as_object()?;
            Some((
                optional_string(folder, "path").ok()?.map(str::to_owned),
                optional_string(folder, "name").ok()?.map(str::to_owned),
            ))
        })
        .collect()
}

fn read_code_workspace_folders(
    file_system: &dyn FolderFileSystem,
    root: &str,
    file_name: &str,
) -> Option<Vec<NamedFolder>> {
    let text = file_system.read_file_string(&join(root, file_name)).ok()?;
    let folders = decode_code_workspace(&text)?
        .into_iter()
        .filter_map(|(path, name)| {
            let path = path?;
            let folder_path = js_trim(&path);
            if folder_path.is_empty() {
                return None;
            }
            let resolved = path_resolve(&[root, folder_path]);
            let mut name = bounded_name(name.as_deref().unwrap_or_default());
            if name.is_empty() {
                name = bounded_name(basename(&resolved));
            }
            Some(NamedFolder {
                path: resolved,
                name,
                source: WorkspaceScannedFolderSource::CodeWorkspace,
            })
        })
        .collect();
    Some(folders)
}

fn resolve_workspace_root(workspace_root: &str, home_directory: &str) -> String {
    path_resolve(&[&expand_home_path(js_trim(workspace_root), home_directory)])
}

/// Finds the repositories under `workspace_root` and the folders its `.code-workspace` file lists.
/// No `limit` returns them all.
pub(crate) fn scan_folders(
    file_system: &dyn FolderFileSystem,
    home_directory: &str,
    workspace_root: &str,
    limit: Option<usize>,
) -> Result<WorkspaceScanFoldersResult, WorkspaceFoldersError> {
    let probes = Probes { file_system };
    let root = resolve_workspace_root(workspace_root, home_directory);
    let names = sorted(
        file_system
            .read_directory(&root)
            .map_err(|_| WorkspaceFoldersError::scan(format!("Could not read {root}.")))?,
    );
    let listed = names
        .iter()
        .find(|name| name.ends_with(CODE_WORKSPACE_EXTENSION))
        .and_then(|name| {
            let folders = read_code_workspace_folders(file_system, &root, name)?;
            Some((join(&root, name), folders))
        });
    let (code_workspace_file, mut named) = match listed {
        Some((file, folders)) => (Some(file), folders),
        None => (None, Vec::new()),
    };
    // A worktree of another repository is that repository's, so only folders with their own
    // history are offered. A plain child is looked into once: wrappers keep repositories under
    // folders such as `src` or `packages`.
    let child = |path: String, name: &str| NamedFolder {
        name: bounded_name(name),
        path,
        source: WorkspaceScannedFolderSource::Child,
    };
    for name in names.iter().filter(|name| is_visible(name)) {
        let folder_path = join(&root, name);
        if probes.owns_history(&folder_path) {
            named.push(child(folder_path, name));
        } else if !file_system.exists(&join(&folder_path, ".git")) {
            for nested in probes.child_folders(&folder_path) {
                if probes.owns_history(&nested) {
                    let name = basename(&nested).to_owned();
                    named.push(child(nested, &name));
                }
            }
        }
    }
    let submodules: HashSet<String> =
        parse_gitmodules_paths(&probes.read_text(&join(&root, ".gitmodules")))
            .into_iter()
            .collect();
    let real_root = probes.real_path(&root);
    let mut seen = HashSet::new();
    let mut folders = Vec::new();
    // The limit counts the folders that exist: dead entries must not hide them.
    for folder in named {
        if limit.is_some_and(|limit| folders.len() >= limit) {
            break;
        }
        let real = probes.real_path(&folder.path);
        // The scanned folder and its parents are never tracked, however a link names them.
        if seen.contains(&real) || is_within_root(&real_root, &real) {
            continue;
        }
        seen.insert(real);
        // Submodules follow their parent repository.
        let relative = path_relative(&root, &folder.path).replace(std::path::MAIN_SEPARATOR, "/");
        if submodules.contains(&relative) {
            continue;
        }
        let state = probes.state(&folder.path);
        if state != WorkspaceFolderState::Missing {
            folders.push(WorkspaceScannedFolder {
                path: folder.path,
                name: folder.name,
                is_git_repository: state == WorkspaceFolderState::Git,
                source: folder.source,
            });
        }
    }
    Ok(WorkspaceScanFoldersResult {
        is_git_repository: file_system.exists(&join(&root, ".git")),
        workspace_root: root,
        code_workspace_file,
        folders,
    })
}

/// The repositories inside a project folder, read from disk: the ones a scan finds there, less
/// those the project's `t3.json` leaves out. A folder outside it is never found this way, since
/// tracking one grants agents a place they could not reach before.
pub fn discover_folders(
    file_system: &dyn FolderFileSystem,
    home_directory: &str,
    workspace_root: &str,
) -> Vec<ProjectTrackedFolder> {
    let probes = Probes { file_system };
    let root = resolve_workspace_root(workspace_root, home_directory);
    let project_file = parse_t3_project_file(&probes.read_text(&join(&root, T3_PROJECT_FILE_NAME)));
    let ignored: Vec<String> = project_file
        .as_ref()
        .and_then(|file| file.get("ignoreRepositories")?.as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|entry| path_resolve(&[&root, entry]))
        .collect();
    // Everything the scan could find would be dropped, so skip the walk.
    if ignored.iter().any(|entry| is_within_root(&root, entry)) {
        return Vec::new();
    }
    // Uncapped: the folders outside the project are dropped below, and must not use up the room.
    let Ok(scan) = scan_folders(file_system, home_directory, workspace_root, None) else {
        return Vec::new();
    };
    let real_root = probes.real_path(&root);
    scan.folders
        .into_iter()
        .filter(|folder| {
            folder.is_git_repository
                && !ignored
                    .iter()
                    .any(|entry| is_within_root(&folder.path, entry))
        })
        // A link to a repository elsewhere is not inside the project, whatever its name says, and
        // a worktree a workspace file lists follows another repository.
        .filter(|folder| {
            let real = probes.real_path(&folder.path);
            real != real_root
                && is_within_root(&real, &real_root)
                && probes.owns_history(&folder.path)
        })
        .map(|folder| ProjectTrackedFolder {
            path: folder.path,
            name: folder.name,
            discovered: Some(true),
        })
        .collect()
}

/// The found repositories, then the folders someone added. Someone chose the added ones, so the
/// found ones give way when both do not fit.
pub fn merge_project_folders(
    discovered: Vec<ProjectTrackedFolder>,
    tracked_folders: &[ProjectTrackedFolder],
) -> Vec<ProjectTrackedFolder> {
    let found: HashSet<&str> = discovered
        .iter()
        .map(|folder| folder.path.as_str())
        .collect();
    let added: Vec<_> = tracked_folders
        .iter()
        .filter(|folder| folder.discovered != Some(true) && !found.contains(folder.path.as_str()))
        .take(PROJECT_TRACKED_FOLDERS_MAX)
        .cloned()
        .collect();
    let mut merged = discovered;
    merged.truncate(PROJECT_TRACKED_FOLDERS_MAX - added.len());
    merged.extend(added);
    merged
}

/// Every folder a project works in besides its own: the repositories found inside it now, then
/// the folders someone added. Read from disk each time, so a clone or a removal shows at once.
pub fn project_folders(
    file_system: &dyn FolderFileSystem,
    home_directory: &str,
    project: &ProjectFolders,
) -> Vec<ProjectTrackedFolder> {
    merge_project_folders(
        discover_folders(file_system, home_directory, &project.workspace_root),
        &project.tracked_folders,
    )
}

/// `list`, for a project that was read.
pub(crate) fn listed_folders(
    file_system: &dyn FolderFileSystem,
    home_directory: &str,
    project: &ProjectFolders,
) -> WorkspaceListFoldersResult {
    let folders = project_folders(file_system, home_directory, project);
    WorkspaceListFoldersResult {
        folders: Probes { file_system }.classify_all(folders),
    }
}

/// Whether two tracked lists name the same folders in the same order.
pub fn same_project_folders(left: &[ProjectTrackedFolder], right: &[ProjectTrackedFolder]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(folder, other)| {
            folder.path == other.path
                && folder.name == other.name
                && (folder.discovered == Some(true)) == (other.discovered == Some(true))
        })
}

/// A folder to look for submodules in. `identity` is `path` in the checkout the thread's was made
/// from: it names the same submodule in every worktree.
struct SubmoduleRoot {
    path: String,
    identity: String,
}

/// Shared by one listing: a `.gitmodules` file is untrusted, and one that repeats a path or links
/// back to its parent would otherwise be walked without end.
struct SubmoduleBudget {
    left: usize,
    visited: HashSet<String>,
}

fn submodules_below(
    probes: &Probes<'_>,
    root: &SubmoduleRoot,
    budget: &mut SubmoduleBudget,
    found: &mut Vec<ThreadFolder>,
) {
    let mut relatives = HashSet::new();
    for relative in parse_gitmodules_paths(&probes.read_text(&join(&root.path, ".gitmodules"))) {
        let folder = path_resolve(&[&root.path, &relative]);
        let identity = path_resolve(&[&root.identity, &relative]);
        if !relatives.insert(relative)
            || folder == root.path
            || !is_within_root(&folder, &root.path)
        {
            continue;
        }
        // One that was never initialized is an empty folder.
        if budget.left == 0 || !probes.file_system.exists(&join(&folder, ".git")) {
            continue;
        }
        let real = probes.real_path(&folder);
        // A committed link on the way must not lead the thread out of its repository.
        if !is_within_root(&real, &probes.real_path(&root.path)) || !budget.visited.insert(real) {
            continue;
        }
        budget.left -= 1;
        found.push(ThreadFolder {
            name: basename(&folder).to_owned(),
            path: folder.clone(),
            is_git_repository: true,
            repository_path: (identity != folder).then(|| identity.clone()),
        });
        let below = SubmoduleRoot {
            path: folder,
            identity,
        };
        submodules_below(probes, &below, budget, found);
    }
}

fn submodules_of(probes: &Probes<'_>, roots: &[SubmoduleRoot]) -> Vec<ThreadFolder> {
    let mut budget = SubmoduleBudget {
        left: THREAD_SUBMODULES_MAX,
        visited: roots
            .iter()
            .map(|root| probes.real_path(&root.path))
            .collect(),
    };
    let mut found = Vec::new();
    for root in roots {
        submodules_below(probes, root, &mut budget, &mut found);
    }
    found.retain(|folder| !roots.iter().any(|root| root.path == folder.path));
    found
}

/// A task folder's worktrees stand in for the tracked folders: the thread is told about, granted
/// and checkpoints only those, never the checkouts they were made from.
fn for_task_folder(
    probes: &Probes<'_>,
    worktree_path: &str,
    task_folder: TaskFolder,
) -> ThreadWorkspace {
    let folders: Vec<_> = task_folder
        .repositories
        .into_iter()
        .map(|repository| ThreadFolder {
            name: repository.name,
            path: repository.worktree_path,
            is_git_repository: true,
            repository_path: Some(repository.repository_path),
        })
        .collect();
    let extra_roots = probes.extra_roots(&folders, &probes.real_path(worktree_path));
    ThreadWorkspace {
        folders,
        extra_roots,
    }
}

fn for_project(
    file_system: &dyn FolderFileSystem,
    home_directory: &str,
    project: &ProjectFolders,
) -> ThreadWorkspace {
    let probes = Probes { file_system };
    let folders: Vec<_> = probes
        .classify_all(project_folders(file_system, home_directory, project))
        .into_iter()
        .filter(|folder| folder.state != WorkspaceFolderState::Missing)
        .map(|folder| ThreadFolder {
            name: folder.name,
            path: folder.path,
            is_git_repository: folder.state == WorkspaceFolderState::Git,
            repository_path: None,
        })
        .collect();
    // Both spellings are granted: agents are told the stored path, sandboxes check the real one.
    let extra_roots = probes.extra_roots(&folders, &probes.real_path(&project.workspace_root));
    ThreadWorkspace {
        folders,
        extra_roots,
    }
}

/// `ProjectStoreV2.get`, by project id.
pub type GetProjectFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Option<ProjectFolders>, String>> + Send + Sync>;

/// `TaskFolderStore.findContaining`, by path. The error is the `TaskFolderError`'s `detail`.
pub type FindContainingTaskFolderFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Option<TaskFolder>, String>> + Send + Sync>;

#[derive(Clone)]
pub struct WorkspaceFoldersDeps {
    pub home_directory: String,
    pub file_system: Arc<dyn FolderFileSystem>,
    pub get_project: GetProjectFn,
    pub find_containing_task_folder: FindContainingTaskFolderFn,
}

impl WorkspaceFoldersDeps {
    async fn read_project(
        &self,
        project_id: String,
    ) -> Result<ProjectFolders, WorkspaceFoldersError> {
        (self.get_project)(project_id.clone())
            .await
            .map_err(|_| WorkspaceFoldersError::list("Failed to read project."))?
            .ok_or_else(|| {
                WorkspaceFoldersError::list(format!("Project {project_id} was not found."))
            })
    }

    /// Runs a walk on a blocking thread, with the file system and the home directory.
    async fn walk<T: Send + 'static>(
        &self,
        operation: WorkspaceFoldersOperation,
        walk: impl FnOnce(&dyn FolderFileSystem, &str) -> T + Send + 'static,
    ) -> Result<T, WorkspaceFoldersError> {
        let file_system = Arc::clone(&self.file_system);
        let home_directory = self.home_directory.clone();
        tokio::task::spawn_blocking(move || walk(file_system.as_ref(), &home_directory))
            .await
            .map_err(|error| WorkspaceFoldersError {
                operation,
                detail: error.to_string(),
            })
    }
}

/// `WorkspaceFolders`.
#[derive(Clone)]
pub struct WorkspaceFolders {
    deps: WorkspaceFoldersDeps,
}

impl WorkspaceFolders {
    pub fn new(deps: WorkspaceFoldersDeps) -> Self {
        Self { deps }
    }

    /// The tracked folders a thread reaches. A thread in a task folder reaches that folder's
    /// worktrees; one in a single worktree reaches none, since the project's checkouts are shared.
    pub fn for_thread(
        &self,
        project_id: &str,
        worktree_path: Option<&str>,
    ) -> BoxFuture<'static, Result<ThreadWorkspace, WorkspaceFoldersError>> {
        let deps = self.deps.clone();
        let project_id = project_id.to_owned();
        let worktree_path = worktree_path.map(str::to_owned);
        async move {
            let Some(worktree_path) = worktree_path else {
                let project = deps.read_project(project_id).await?;
                return deps
                    .walk(WorkspaceFoldersOperation::List, move |file_system, home| {
                        for_project(file_system, home, &project)
                    })
                    .await;
            };
            let task_folder = (deps.find_containing_task_folder)(worktree_path.clone())
                .await
                .map_err(WorkspaceFoldersError::list)?;
            let Some(task_folder) = task_folder else {
                return Ok(ThreadWorkspace::default());
            };
            deps.walk(WorkspaceFoldersOperation::List, move |file_system, _| {
                for_task_folder(&Probes { file_system }, &worktree_path, task_folder)
            })
            .await
        }
        .boxed()
    }

    /// Submodules checked out inside the thread's cwd or its folders. Their repository owns how
    /// they get there, so they are reviewed like the folders but never granted or announced.
    /// `folders` are the thread's `for_thread` folders, so the project is walked once.
    pub fn submodules(
        &self,
        project_id: &str,
        worktree_path: Option<&str>,
        folders: &[ThreadFolder],
    ) -> BoxFuture<'static, Result<Vec<ThreadFolder>, WorkspaceFoldersError>> {
        let deps = self.deps.clone();
        let project_id = project_id.to_owned();
        let own = worktree_path.map(|path| path_resolve(&[path]));
        let below: Vec<_> = folders
            .iter()
            .filter(|folder| folder.is_git_repository)
            .map(|folder| SubmoduleRoot {
                path: folder.path.clone(),
                identity: folder
                    .repository_path
                    .clone()
                    .unwrap_or_else(|| folder.path.clone()),
            })
            .collect();
        async move {
            // A worktree can outlive its project record; its submodules are then named by where
            // they are.
            let project_root = deps
                .read_project(project_id)
                .await
                .ok()
                .map(|project| path_resolve(&[&project.workspace_root]));
            let Some(path) = own.or_else(|| project_root.clone()) else {
                return Ok(Vec::new());
            };
            let identity = project_root.unwrap_or_else(|| path.clone());
            let mut roots = vec![SubmoduleRoot { path, identity }];
            roots.extend(below);
            deps.walk(WorkspaceFoldersOperation::List, move |file_system, _| {
                submodules_of(&Probes { file_system }, &roots)
            })
            .await
        }
        .boxed()
    }

    pub fn list(
        &self,
        project_id: &str,
    ) -> BoxFuture<'static, Result<WorkspaceListFoldersResult, WorkspaceFoldersError>> {
        let deps = self.deps.clone();
        let project_id = project_id.to_owned();
        async move {
            let project = deps.read_project(project_id).await?;
            deps.walk(WorkspaceFoldersOperation::List, move |file_system, home| {
                listed_folders(file_system, home, &project)
            })
            .await
        }
        .boxed()
    }

    pub fn scan(
        &self,
        workspace_root: &str,
    ) -> BoxFuture<'static, Result<WorkspaceScanFoldersResult, WorkspaceFoldersError>> {
        let deps = self.deps.clone();
        let workspace_root = workspace_root.to_owned();
        async move {
            deps.walk(WorkspaceFoldersOperation::Scan, move |file_system, home| {
                scan_folders(
                    file_system,
                    home,
                    &workspace_root,
                    Some(PROJECT_TRACKED_FOLDERS_MAX),
                )
            })
            .await?
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use rusqlite::{Connection, params};
    use serde_json::json;

    use super::*;
    use crate::task_folder::{candidates, task_folder_answer};

    const PROJECT_ID: &str = "project:workspace-folders";

    fn service(
        project: Option<ProjectFolders>,
        find_containing_task_folder: FindContainingTaskFolderFn,
    ) -> WorkspaceFolders {
        WorkspaceFolders::new(WorkspaceFoldersDeps {
            home_directory: "/unused-home".to_owned(),
            file_system: Arc::new(HostFolderFileSystem),
            get_project: Arc::new(move |_| std::future::ready(Ok(project.clone())).boxed()),
            find_containing_task_folder,
        })
    }

    fn no_task_folder() -> FindContainingTaskFolderFn {
        Arc::new(|_| std::future::ready(Ok(None)).boxed())
    }

    fn service_for(workspace_root: &str, tracked: &[ProjectTrackedFolder]) -> WorkspaceFolders {
        service(
            Some(ProjectFolders {
                workspace_root: workspace_root.to_owned(),
                tracked_folders: tracked.to_vec(),
            }),
            no_task_folder(),
        )
    }

    fn added(name: &str, path: &str) -> ProjectTrackedFolder {
        ProjectTrackedFolder {
            path: path.to_owned(),
            name: name.to_owned(),
            discovered: None,
        }
    }

    /// Resolved, so a linked temp directory does not show up as a second spelling of each path.
    fn temp_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = node_realpath(dir.path().to_str().unwrap()).unwrap();
        (dir, path)
    }

    fn at(base: &str, parts: &[&str]) -> String {
        parts
            .iter()
            .fold(base.to_owned(), |path, part| join(&path, part))
    }

    fn make_dir(path: &str) {
        std::fs::create_dir_all(namespaced_path(path)).unwrap();
    }

    fn write(path: &str, text: &str) {
        std::fs::write(namespaced_path(path), text).unwrap();
    }

    /// A junction on Windows, where a symlink needs a privilege.
    fn link_folder(target: &str, link: &str) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J", link, target])
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    // WorkspaceFolders.test.ts:57
    #[tokio::test]
    async fn scans_child_repositories_and_the_folders_a_code_workspace_file_lists() {
        let (_dir, tmp) = temp_dir();
        let root = at(&tmp, &["wrapper"]);
        let outside = at(&tmp, &["outside"]);
        // Labels are cut at 128 UTF-16 units; an emoji across the cut is left out whole.
        let cut = format!("{}🚀", "a".repeat(127));
        let fits = format!("{}🚀", "b".repeat(126));
        let padded = format!("{}🚀", " ".repeat(127));
        for folder in [
            ".git",
            &format!("{cut}/.git"),
            &format!("{fits}/.git"),
            &format!("{padded}/.git"),
            "api/.git",
            "web/.git",
            "sub/.git",
            "notes",
            "src/svc/.git",
            "tree",
            ".hidden/.git",
            "node_modules/.git",
            "../outside/.git",
        ] {
            make_dir(&join(&root, folder));
        }
        link_folder(&outside, &join(&root, "linked"));
        link_folder(&root, &join(&root, "self"));
        // A worktree of `api`: its history is that repository's.
        write(
            &at(&root, &["tree", ".git"]),
            &format!(
                "gitdir: {}\n",
                at(&root, &["api", ".git", "worktrees", "tree"])
            ),
        );
        write(
            &join(&root, ".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = https://example.test/sub.git\n",
        );
        let gone: String = (0..130)
            .map(|index| format!(r#"{{ "path": "gone-{index}" }},"#))
            .collect();
        write(
            &join(&root, "team.code-workspace"),
            &format!(
                r#"{{
          // Editors write comments and trailing commas here.
          "folders": [
            // Entries that lead nowhere take none of the room the real ones need.
            {gone}
            {{ "path": "api", "name": "API" }},
            {{ "path": "notes" }},
            {{ "path": "../outside" }},
            {{ "path": "gone" }},
            {{ "path": "." }},
          ],
        }}"#
            ),
        );

        let folders = service(None, no_task_folder());
        let scanned = folders
            .scan(&format!("{root}{}", std::path::MAIN_SEPARATOR))
            .await
            .unwrap();
        let folder = |path: String, name: &str, git: bool, source: &str| json!({ "path": path, "name": name, "isGitRepository": git, "source": source });
        assert_eq!(
            serde_json::to_value(scanned).unwrap(),
            json!({
                "workspaceRoot": root,
                "isGitRepository": true,
                "codeWorkspaceFile": join(&root, "team.code-workspace"),
                "folders": [
                    folder(join(&root, "api"), "API", true, "code-workspace"),
                    folder(join(&root, "notes"), "notes", false, "code-workspace"),
                    folder(outside, "outside", true, "code-workspace"),
                    folder(join(&root, &padded), "🚀", true, "child"),
                    folder(join(&root, &cut), &"a".repeat(127), true, "child"),
                    folder(join(&root, &fits), &fits, true, "child"),
                    // One level below a plain folder is looked into.
                    folder(at(&root, &["src", "svc"]), "svc", true, "child"),
                    folder(join(&root, "web"), "web", true, "child"),
                ],
            })
        );
        let gone = join(&root, "gone");
        let error = folders.scan(&gone).await.unwrap_err();
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "_tag": "WorkspaceFoldersError",
                "operation": "scan",
                "detail": format!("Could not read {gone}."),
            })
        );
    }

    // WorkspaceFolders.test.ts:157
    #[tokio::test]
    async fn finds_the_repositories_inside_a_project_folder_from_disk_each_time() {
        let (_dir, tmp) = temp_dir();
        let root = join(&tmp, "wrapper");
        let outside = join(&tmp, "outside");
        let repository = |name: &str| at(&root, &["src", name]);
        for folder in [
            "src/api/.git",
            "src/notes",
            "docs/.git",
            "vendor/big/.git",
            "tree",
        ] {
            make_dir(&join(&root, folder));
        }
        // A worktree of `docs` follows that repository, even when a workspace file lists it.
        write(
            &at(&root, &["tree", ".git"]),
            &format!(
                "gitdir: {}\n",
                at(&root, &["docs", ".git", "worktrees", "tree"])
            ),
        );
        write(
            &join(&root, "team.code-workspace"),
            r#"{"folders":[{"path":"tree"}]}"#,
        );
        make_dir(&join(&outside, ".git"));
        // A link to a repository elsewhere is not inside the project.
        link_folder(&outside, &join(&root, "linked"));
        write(
            &join(&root, "t3.json"),
            r#"{"ignoreRepositories":["vendor/big"]}"#,
        );
        // The stored list is only trusted for what someone added.
        let folders = service_for(
            &root,
            &[
                ProjectTrackedFolder {
                    discovered: Some(true),
                    ..added("gone", &join(&root, "gone"))
                },
                added("Outside", &outside),
            ],
        );
        let listed = async || -> Vec<(String, String)> {
            let listed = folders.list(PROJECT_ID).await.unwrap();
            listed
                .folders
                .into_iter()
                .map(|folder| (folder.name, folder.path))
                .collect()
        };
        assert_eq!(
            listed().await,
            [
                ("docs".to_owned(), join(&root, "docs")),
                ("api".to_owned(), repository("api")),
                ("Outside".to_owned(), outside.clone()),
            ]
        );
        make_dir(&join(&repository("web"), ".git"));
        std::fs::remove_dir_all(repository("api")).unwrap();
        assert_eq!(
            listed().await,
            [
                ("docs".to_owned(), join(&root, "docs")),
                ("web".to_owned(), repository("web")),
                ("Outside".to_owned(), outside.clone()),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn reads_nothing_but_files() {
        let (_dir, root) = temp_dir();
        write(&join(&root, "t3.json"), "{}");
        let read = |path: &str| HostFolderFileSystem.read_file_string(path);
        assert_eq!(read(&join(&root, "t3.json")).unwrap(), "{}");
        assert!(read(&root).is_err());
        assert!(read("/dev/null").is_err());
    }

    #[derive(Default)]
    struct CountingFileSystem {
        probed: Mutex<Vec<String>>,
    }

    impl FolderFileSystem for CountingFileSystem {
        fn read_directory(&self, path: &str) -> io::Result<Vec<String>> {
            self.probed.lock().unwrap().push(path.to_owned());
            HostFolderFileSystem.read_directory(path)
        }
        fn is_directory(&self, path: &str) -> io::Result<bool> {
            self.probed.lock().unwrap().push(path.to_owned());
            HostFolderFileSystem.is_directory(path)
        }
        fn exists(&self, path: &str) -> bool {
            HostFolderFileSystem.exists(path)
        }
        fn real_path(&self, path: &str) -> io::Result<String> {
            HostFolderFileSystem.real_path(path)
        }
        fn read_file_string(&self, path: &str) -> io::Result<String> {
            HostFolderFileSystem.read_file_string(path)
        }
    }

    // WorkspaceFolders.test.ts:211
    #[test]
    fn does_not_walk_a_projects_folders_when_t3_json_ignores_the_whole_project() {
        let (_dir, root) = temp_dir();
        for folder in ["api/.git", "src/web/.git", "notes"] {
            make_dir(&join(&root, folder));
        }
        let counting = CountingFileSystem::default();
        assert_eq!(discover_folders(&counting, "", &root).len(), 2);
        assert!(counting.probed.lock().unwrap().len() > 1);

        write(&join(&root, "t3.json"), r#"{"ignoreRepositories":["."]}"#);
        let counting = CountingFileSystem::default();
        assert_eq!(discover_folders(&counting, "", &root), []);
        let mut probed = counting.probed.into_inner().unwrap();
        probed.retain(|target| *target != root);
        assert_eq!(probed, Vec::<String>::new());
    }

    // WorkspaceFolders.test.ts:248
    #[tokio::test]
    async fn keeps_the_folders_someone_added_when_a_project_holds_more_than_fit() {
        let (_dir, tmp) = temp_dir();
        let root = join(&tmp, "wrapper");
        let outside = join(&tmp, "outside");
        let long_name = "r".repeat(200);
        make_dir(&at(&root, &["src", &long_name, ".git"]));
        for index in 0..130 {
            make_dir(&at(&root, &["src", &format!("s{index}"), ".git"]));
        }
        make_dir(&outside);
        let folders = service_for(&root, &[added("Outside", &outside)])
            .list(PROJECT_ID)
            .await
            .unwrap()
            .folders;
        assert_eq!(folders.len(), 128);
        assert_eq!(folders[0].name, "r".repeat(128));
        assert_eq!(folders[0].path, at(&root, &["src", &long_name]));
        let last = folders.last().unwrap();
        assert_eq!(
            (last.name.as_str(), last.path.as_str()),
            ("Outside", outside.as_str())
        );
    }

    // WorkspaceFolders.test.ts:283
    #[tokio::test]
    async fn reports_each_tracked_folders_state_and_grants_a_thread_the_ones_outside() {
        let (_dir, tmp) = temp_dir();
        let root = join(&tmp, "app");
        let inside = added("web", &at(&tmp, &["app", "packages", "web"]));
        let repository = added("api", &join(&tmp, "api"));
        let missing = added("gone", &join(&tmp, "gone"));
        let linked = added("shared", &at(&tmp, &["app", "linked"]));
        let shared = join(&tmp, "shared");
        let worktree = join(&tmp, "tree");
        // `lib` is checked out with a submodule of its own; `docs` was never initialized. A path
        // listed twice is one submodule. `ext` is a link out of the repository, so what it leads
        // to is no submodule of it.
        let gitmodules = "[submodule \"lib\"]\n\tpath = vendor/lib\n[submodule \"docs\"]\n\tpath = docs\n[submodule \"again\"]\n\tpath = vendor/lib\n[submodule \"out\"]\n\tpath = ext/x\n";
        for checkout in [&root, &worktree] {
            let lib = at(checkout, &["vendor", "lib"]);
            make_dir(&at(&lib, &["deep", ".git"]));
            make_dir(&join(checkout, "docs"));
            write(&join(&lib, ".git"), "gitdir: x\n");
            write(&join(checkout, ".gitmodules"), gitmodules);
            write(
                &join(&lib, ".gitmodules"),
                "[submodule \"deep\"]\n\tpath = deep\n",
            );
        }
        make_dir(&inside.path);
        make_dir(&join(&repository.path, ".git"));
        make_dir(&shared);
        link_folder(&shared, &linked.path);
        make_dir(&at(&tmp, &["elsewhere", "x", ".git"]));
        link_folder(&join(&tmp, "elsewhere"), &join(&root, "ext"));

        let folders = service_for(
            &root,
            &[
                inside.clone(),
                repository.clone(),
                missing.clone(),
                linked.clone(),
            ],
        );
        assert_eq!(
            serde_json::to_value(folders.list(PROJECT_ID).await.unwrap()).unwrap(),
            json!({ "folders": [
                { "name": "web", "path": inside.path, "state": "plain" },
                { "name": "api", "path": repository.path, "state": "git" },
                { "name": "gone", "path": missing.path, "state": "missing" },
                { "name": "shared", "path": linked.path, "state": "plain" },
            ]})
        );
        let workspace = folders.for_thread(PROJECT_ID, None).await.unwrap();
        assert_eq!(
            serde_json::to_value(&workspace).unwrap(),
            json!({
                "folders": [
                    { "name": "web", "path": inside.path, "isGitRepository": false },
                    { "name": "api", "path": repository.path, "isGitRepository": true },
                    { "name": "shared", "path": linked.path, "isGitRepository": false },
                ],
                // A link inside the project folder still leads outside it.
                "extraRoots": [repository.path, linked.path, shared],
            })
        );
        assert_eq!(
            folders
                .for_thread(PROJECT_ID, Some(&worktree))
                .await
                .unwrap(),
            ThreadWorkspace::default()
        );
        let submodule = |name: &str, path: String, repository_path: Option<String>| ThreadFolder {
            name: name.to_owned(),
            path,
            is_git_repository: true,
            repository_path,
        };
        assert_eq!(
            folders
                .submodules(PROJECT_ID, None, &workspace.folders)
                .await
                .unwrap(),
            [
                submodule("lib", at(&root, &["vendor", "lib"]), None),
                submodule("deep", at(&root, &["vendor", "lib", "deep"]), None),
            ]
        );
        // A worktree reaches its own submodules, named by where the project folder has them.
        assert_eq!(
            folders
                .submodules(PROJECT_ID, Some(&worktree), &[])
                .await
                .unwrap(),
            [
                submodule(
                    "lib",
                    at(&worktree, &["vendor", "lib"]),
                    Some(at(&root, &["vendor", "lib"])),
                ),
                submodule(
                    "deep",
                    at(&worktree, &["vendor", "lib", "deep"]),
                    Some(at(&root, &["vendor", "lib", "deep"])),
                ),
            ]
        );
        // Without its project record, a worktree's submodules are named by where they are.
        let orphaned = service(None, no_task_folder());
        assert_eq!(
            orphaned
                .submodules(PROJECT_ID, Some(&worktree), &[])
                .await
                .unwrap(),
            [
                submodule("lib", at(&worktree, &["vendor", "lib"]), None),
                submodule("deep", at(&worktree, &["vendor", "lib", "deep"]), None),
            ]
        );
        assert_eq!(
            orphaned.submodules(PROJECT_ID, None, &[]).await.unwrap(),
            []
        );
    }

    /// `TaskFolderStore.findContaining` over a database, as the server's own reads do it.
    fn find_containing(connection: Connection) -> FindContainingTaskFolderFn {
        let connection = Mutex::new(connection);
        Arc::new(move |path| {
            let answer =
                task_folder_answer(&connection.lock().unwrap(), &candidates(&path).unwrap())
                    .unwrap();
            let found = serde_json::from_value(answer["taskFolder"].clone()).unwrap();
            std::future::ready(Ok(found)).boxed()
        })
    }

    // WorkspaceFolders.test.ts:385
    #[tokio::test]
    async fn gives_a_task_folder_thread_its_worktrees_never_the_checkouts_they_came_from() {
        let (_dir, tmp) = temp_dir();
        let ctx = at(&tmp, &["x", "ctx"]);
        let app = at(&tmp, &["x", "app"]);
        let lib = at(&ctx, &["vendor", "lib"]);
        // The worktrees directory is reached through a link, as on a machine that moved it.
        let real_worktrees = at(&tmp, &["disk", "worktrees"]);
        let real_task_root = at(&real_worktrees, &["x", "feature-0123"]);
        let worktrees = join(&tmp, "worktrees");
        let task_root = at(&worktrees, &["x", "feature-0123"]);
        for directory in [
            &lib,
            &app,
            &at(&real_task_root, &["ctx", "vendor", "lib"]),
            &join(&real_task_root, "app"),
            &at(&real_worktrees, &["x", "single"]),
        ] {
            make_dir(directory);
        }
        link_folder(&real_worktrees, &worktrees);
        let task_folder = TaskFolder {
            root: task_root.clone(),
            project_id: PROJECT_ID.to_owned(),
            project_root: ctx.clone(),
            anchor: join(&tmp, "x"),
            project_path: join(&task_root, "ctx"),
            project_is_worktree: true,
            repositories: vec![
                TaskFolderRepository {
                    repository_path: app.clone(),
                    worktree_path: join(&task_root, "app"),
                    name: "app".to_owned(),
                },
                TaskFolderRepository {
                    repository_path: lib.clone(),
                    worktree_path: at(&task_root, &["ctx", "vendor", "lib"]),
                    name: "lib".to_owned(),
                },
            ],
        };
        let connection = Connection::open_in_memory().unwrap();
        ortres_store::migrations::run_migration_module(128, &connection).unwrap();
        connection
            .execute(
                "INSERT INTO task_folders (root, real_root, project_id, project_root, anchor,
                   project_path, project_is_worktree, repositories_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '2026-06-21T00:00:00.000Z')",
                params![
                    task_folder.root,
                    node_realpath(&task_root).unwrap(),
                    task_folder.project_id,
                    task_folder.project_root,
                    task_folder.anchor,
                    task_folder.project_path,
                    task_folder.project_is_worktree,
                    serde_json::to_string(&task_folder.repositories).unwrap(),
                ],
            )
            .unwrap();
        let find = find_containing(connection);
        let folders = service(
            Some(ProjectFolders {
                workspace_root: ctx.clone(),
                tracked_folders: vec![added("app", &app), added("lib", &lib)],
            }),
            Arc::clone(&find),
        );
        // The thread stores the path as named; a sandbox or Git may hand back the resolved one.
        for worktree_path in [join(&task_root, "ctx"), join(&real_task_root, "ctx")] {
            let workspace = folders
                .for_thread(PROJECT_ID, Some(&worktree_path))
                .await
                .unwrap();
            assert_eq!(
                serde_json::to_value(&workspace).unwrap(),
                json!({
                    "folders": [
                        {
                            "name": "app",
                            "path": join(&task_root, "app"),
                            "isGitRepository": true,
                            "repositoryPath": app,
                        },
                        {
                            "name": "lib",
                            "path": at(&task_root, &["ctx", "vendor", "lib"]),
                            "isGitRepository": true,
                            "repositoryPath": lib,
                        },
                    ],
                    // Only the sibling lies outside the thread's folder, under both spellings.
                    "extraRoots": [join(&task_root, "app"), join(&real_task_root, "app")],
                })
            );
            let runtime = ProviderAdapterV2RuntimeWorkspace::from(workspace);
            assert_eq!(runtime.folders[0].path, join(&task_root, "app"));
            assert_eq!(runtime.extra_roots.len(), 2);
        }
        assert_eq!(
            find(at(&real_task_root, &["app", "src"])).await.unwrap(),
            Some(task_folder)
        );
        // A single worktree beside it is no task folder.
        assert_eq!(
            folders
                .for_thread(PROJECT_ID, Some(&at(&worktrees, &["x", "single"])))
                .await
                .unwrap(),
            ThreadWorkspace::default()
        );
    }

    #[tokio::test]
    async fn names_what_could_not_be_read() {
        let detail = |error: WorkspaceFoldersError| {
            assert_eq!(error.operation, WorkspaceFoldersOperation::List);
            error.to_string()
        };
        let mut deps = service(None, no_task_folder()).deps;
        let folders = WorkspaceFolders::new(deps.clone());
        assert_eq!(
            detail(folders.list(PROJECT_ID).await.unwrap_err()),
            "Project project:workspace-folders was not found."
        );
        deps.get_project = Arc::new(|_| std::future::ready(Err("locked".to_owned())).boxed());
        deps.find_containing_task_folder = Arc::new(|_| {
            std::future::ready(Err("Could not read task folders.".to_owned())).boxed()
        });
        let folders = WorkspaceFolders::new(deps);
        assert_eq!(
            detail(folders.for_thread(PROJECT_ID, None).await.unwrap_err()),
            "Failed to read project."
        );
        assert_eq!(
            detail(
                folders
                    .for_thread(PROJECT_ID, Some("/w"))
                    .await
                    .unwrap_err()
            ),
            "Could not read task folders."
        );
    }

    #[test]
    fn a_workspace_file_that_does_not_decode_lists_nothing() {
        let (_dir, root) = temp_dir();
        make_dir(&at(&root, &["api", ".git"]));
        for (text, reads) in [
            ("{", false),
            ("[]", false),
            (r#"{"folders":null}"#, false),
            (r#"{"folders":[{"path":1}]}"#, false),
            (r#"{"folders":["api"]}"#, false),
            ("{}", true),
            (r#"{"folders":[{"path":" "},{"uri":"x"}]}"#, true),
        ] {
            write(&join(&root, "a.code-workspace"), text);
            let scanned = scan_folders(&HostFolderFileSystem, "", &root, None).unwrap();
            assert_eq!(scanned.code_workspace_file.is_some(), reads, "{text}");
            assert_eq!(scanned.folders.len(), 1, "{text}");
        }
    }

    #[test]
    fn walks_no_more_submodules_than_a_listing_may_hold() {
        let (_dir, root) = temp_dir();
        let mut gitmodules = String::from("path = .\npath = ../out\n");
        for index in 0..40 {
            make_dir(&at(&root, &[&format!("m{index}"), ".git"]));
            gitmodules.push_str(&format!("path = m{index}\n"));
        }
        // It links back to its parent.
        link_folder(&root, &at(&root, &["m0", "up"]));
        write(&at(&root, &["m0", ".gitmodules"]), "path = up\n");
        write(&join(&root, ".gitmodules"), &gitmodules);
        make_dir(&join(&root, ".git"));
        let probes = Probes {
            file_system: &HostFolderFileSystem,
        };
        let roots = [SubmoduleRoot {
            path: root.clone(),
            identity: root.clone(),
        }];
        let found = submodules_of(&probes, &roots);
        assert_eq!(found.len(), THREAD_SUBMODULES_MAX);
        assert_eq!(found[1].path, join(&root, "m1"));
    }

    #[test]
    fn parses_gitmodules_as_node_does() {
        assert_eq!(
            parse_gitmodules_paths(
                "[s]\n  path = \"a\\\\b/\" \npathx = c\n path=\n\u{a0}path\t=\td//\r\npath = a\rb\npath = \u{2028}e\u{2028}\n"
            ),
            ["a//b", "d", "e"]
        );
    }

    #[test]
    fn merges_and_compares_tracked_folders() {
        let found = |path: &str| ProjectTrackedFolder {
            discovered: Some(true),
            ..added(path, path)
        };
        let tracked = [
            found("/old"),
            added("again", "/a"),
            ProjectTrackedFolder {
                discovered: Some(false),
                ..added("b", "/b")
            },
        ];
        let merged = merge_project_folders(vec![found("/a")], &tracked);
        assert_eq!(merged, [found("/a"), tracked[2].clone()]);
        assert!(same_project_folders(
            &merged,
            &[found("/a"), added("b", "/b")]
        ));
        assert!(!same_project_folders(
            &merged,
            &[added("/a", "/a"), added("b", "/b")]
        ));
        assert!(!same_project_folders(&merged, &merged[..1]));
        let many: Vec<_> = (0..200).map(|i| added("x", &format!("/{i}"))).collect();
        let merged = merge_project_folders(vec![found("/a")], &many);
        assert_eq!(merged, many[..PROJECT_TRACKED_FOLDERS_MAX]);
    }
}
