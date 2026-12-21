#![allow(dead_code)]

//! Port of `apps/server/src/workspace/KnownWorkspaces.ts` (156 lines).
//!
//! Declarations: `UnknownWorkspaceError`, `isWithinRoot`, `KnownWorkspaces`,
//! `make`, `layer`. Depends on the `config` (#1021), `ProjectStore` (#1103),
//! `serverSettings` (#1134), `GitVcsDriver` (#1125), `worktreesDirectory`
//! (#2076), `HostProcess` (#1116), and `nodeSqliteClient` (#2116/#2184/#2185)
//! ports. Effects become futures over explicit injected dependencies.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::worktrees_directory::{is_filesystem_root, managed_worktrees_directories};

/// Worktree settings fields this service reads (`ServerSettings`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeSettingsLike {
    pub worktrees_directory: String,
    pub previous_worktrees_directories: Vec<String>,
}

/// `UnknownWorkspaceError` (lines 18–28).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownWorkspaceError {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
}

impl UnknownWorkspaceError {
    pub fn new(cwd: &str) -> Self {
        Self {
            cwd: cwd.to_string(),
            cause: None,
        }
    }

    pub fn with_cause(cwd: &str, cause: impl Into<String>) -> Self {
        Self {
            cwd: cwd.to_string(),
            cause: Some(cause.into()),
        }
    }

    pub fn message(&self) -> String {
        format!(
            "'{}' is not a registered project, a tracked folder, a managed worktree, or a thread's worktree.",
            self.cwd
        )
    }
}

impl std::fmt::Display for UnknownWorkspaceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for UnknownWorkspaceError {}

/// Resolve candidate and root consistently before checking containment.
pub fn is_within_root(candidate: &str, root: &str) -> bool {
    // Mirrors Path.relative(root, candidate) with the TS checks.
    let Some(relative) = relative_path(root, candidate) else {
        return false;
    };
    let separator = path_separator();
    relative.is_empty()
        || (relative != ".."
            && !relative.starts_with(&format!("..{separator}"))
            && !Path::new(&relative).is_absolute())
}

fn relative_path(from: &str, to: &str) -> Option<String> {
    let from_path = Path::new(from);
    let to_path = Path::new(to);
    // Path.relative fails (returns null in Effect's Path) across drives/roots.
    if from_path.is_absolute() != to_path.is_absolute() {
        return None;
    }
    let from_parts: Vec<String> = from_path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let to_parts: Vec<String> = to_path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    let mut common = 0;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    // Windows drive mismatch: no common prefix beyond differing roots.
    if cfg!(windows) && common == 0 && !from_parts.is_empty() && !to_parts.is_empty() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from_parts.len() {
        parts.push("..".to_string());
    }
    for part in &to_parts[common..] {
        parts.push(part.clone());
    }
    Some(parts.join(&path_separator().to_string()))
}

fn path_separator() -> char {
    if cfg!(windows) { '\\' } else { '/' }
}

fn resolve_lexical(value: &str) -> String {
    let path = Path::new(value);
    if path.is_absolute() {
        normalize_components(path).to_string_lossy().into_owned()
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
            .to_string_lossy()
            .into_owned()
    }
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// A project shell (`ProjectStore.listShells` rows this service reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectShell {
    pub id: String,
    pub workspace_root: String,
    pub tracked_folders: Vec<String>,
}

/// Settings-read slice.
pub type GetSettingsFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = WorktreeSettingsLike> + Send>> + Send + Sync>;

/// Shells-list slice.
pub type ListShellsFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Vec<ProjectShell>> + Send>> + Send + Sync>;

/// Thread-worktrees-list slice.
pub type ListThreadWorktreesFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Vec<(String, String)>> + Send>> + Send + Sync>;

/// Worktree-paths-list slice.
pub type ListWorktreePathsFn = Arc<
    dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Vec<String>, String>> + Send>>
        + Send
        + Sync,
>;

/// Injected dependencies for `make`.
pub struct KnownWorkspacesDeps {
    pub worktrees_dir: String,
    pub home_directory: String,
    pub get_settings: GetSettingsFn,
    pub list_shells: ListShellsFn,
    pub list_thread_worktrees: ListThreadWorktreesFn,
    pub list_worktree_paths: ListWorktreePathsFn,
}

/// `KnownWorkspaces` (`Context.Service`, lines 39–47): contains + assertContains.
pub struct KnownWorkspaces {
    deps: Arc<KnownWorkspacesDeps>,
}

impl KnownWorkspaces {
    /// `make` (lines 50–154).
    pub fn make(deps: KnownWorkspacesDeps) -> Self {
        Self {
            deps: Arc::new(deps),
        }
    }

    /// `layer` equivalent.
    pub fn layer(deps: KnownWorkspacesDeps) -> Self {
        Self::make(deps)
    }

    // Missing roots keep lexical paths; other resolution failures and filesystem roots grant nothing.
    fn resolve_root(&self, value: &str) -> Option<String> {
        let resolved = resolve_lexical(value);
        let root = match std::fs::canonicalize(&resolved) {
            Ok(real) => Some(real.to_string_lossy().into_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(resolved),
            Err(_) => None,
        }?;
        if is_filesystem_root(&root) {
            None
        } else {
            Some(root)
        }
    }

    /// `contains` (lines 71–141). Takes a symlink-resolved path.
    pub async fn contains(&self, real_path: &str) -> bool {
        let within = |root: &Option<String>| -> bool {
            root.as_deref()
                .is_some_and(|root| is_within_root(real_path, root))
        };

        let settings = (self.deps.get_settings)().await;
        let managed_directories = managed_worktrees_directories(
            &settings.worktrees_directory,
            &settings.previous_worktrees_directories,
            &self.deps.worktrees_dir,
            &self.deps.home_directory,
        );
        let managed: Vec<Option<String>> = managed_directories
            .iter()
            .map(|directory| self.resolve_root(directory))
            .collect();
        if managed.iter().any(&within) {
            return true;
        }

        let projects = (self.deps.list_shells)().await;
        for project in &projects {
            if within(&self.resolve_root(&project.workspace_root)) {
                return true;
            }
        }
        // After every project folder: most tracked folders sit inside one and need no lookup.
        for project in &projects {
            for folder in &project.tracked_folders {
                if within(&self.resolve_root(folder)) {
                    return true;
                }
            }
        }

        let threads = (self.deps.list_thread_worktrees)().await;
        let mut project_worktrees: HashMap<String, Vec<String>> = HashMap::new();
        for (worktree_path, project_id) in &threads {
            // Relative paths use server cwd; managed paths still need resolution to reject symlinks elsewhere.
            if !Path::new(worktree_path).is_absolute() {
                continue;
            }
            if !within(&self.resolve_root(worktree_path)) {
                continue;
            }
            let lexical = resolve_lexical(worktree_path);
            if managed_directories
                .iter()
                .any(|directory| is_within_root(&lexical, directory))
            {
                return true;
            }
            let Some(project) = projects
                .iter()
                .find(|candidate| &candidate.id == project_id)
            else {
                continue;
            };
            let listed = match project_worktrees.get(project_id) {
                Some(listed) => listed.clone(),
                None => {
                    let raw = (self.deps.list_worktree_paths)(project.workspace_root.clone())
                        .await
                        .unwrap_or_default();
                    let listed: Vec<String> = raw
                        .iter()
                        .filter_map(|path| self.resolve_root(path))
                        .collect();
                    project_worktrees.insert(project_id.clone(), listed.clone());
                    listed
                }
            };
            let Some(real) = self.resolve_root(worktree_path) else {
                continue;
            };
            if listed.contains(&real) {
                return true;
            }
        }
        false
    }

    /// `assertContains` (lines 143–151).
    pub async fn assert_contains(&self, cwd: &str) -> Result<(), UnknownWorkspaceError> {
        // `..` collapses on the path as named before symlinks resolve, as the write does.
        let resolved = resolve_lexical(cwd);
        let real_cwd = std::fs::canonicalize(&resolved)
            .map(|path| path.to_string_lossy().into_owned())
            .map_err(|error| UnknownWorkspaceError::with_cause(cwd, error.to_string()))?;
        if !self.contains(&real_cwd).await {
            return Err(UnknownWorkspaceError::new(cwd));
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    fn settings(worktrees_directory: &str, previous: &[&str]) -> WorktreeSettingsLike {
        WorktreeSettingsLike {
            worktrees_directory: worktrees_directory.to_string(),
            previous_worktrees_directories: previous
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
        }
    }

    fn deps(
        settings_value: WorktreeSettingsLike,
        projects: Vec<ProjectShell>,
        threads: Vec<(String, String)>,
        worktrees: HashMap<String, Vec<String>>,
    ) -> KnownWorkspacesDeps {
        KnownWorkspacesDeps {
            worktrees_dir: "/default-worktrees".to_string(),
            home_directory: "/home/test".to_string(),
            get_settings: Arc::new(move || {
                let value = settings_value.clone();
                Box::pin(async move { value })
            }),
            list_shells: Arc::new(move || {
                let projects = projects.clone();
                Box::pin(async move { projects })
            }),
            list_thread_worktrees: Arc::new(move || {
                let threads = threads.clone();
                Box::pin(async move { threads })
            }),
            list_worktree_paths: Arc::new(move |root| {
                let listed = worktrees.get(&root).cloned().unwrap_or_default();
                Box::pin(async move { Ok(listed) })
            }),
        }
    }

    // TS branch cases (no TS test exists): containment, managed/projects/tracked/thread-worktree
    #[test]
    fn within_root_matches_relative_rules() {
        let root = if cfg!(windows) { "C:\\ws" } else { "/ws" };
        let inside = join(root, "sub/project");
        let sibling = join(root, "../outside");
        assert!(is_within_root(&inside, root));
        assert!(is_within_root(root, root));
        assert!(!is_within_root(&sibling, root));
        assert!(!is_within_root("/other/project", root));
    }

    fn join(base: &str, child: &str) -> String {
        format!("{base}/{child}").replace('/', &path_separator().to_string())
    }

    #[tokio::test]
    async fn contains_via_managed_project_and_tracked_folders() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path().to_string_lossy().into_owned();
        let managed_dir = format!("{base}/managed");
        let project_root = format!("{base}/project");
        let tracked = format!("{base}/tracked");
        for path in [&managed_dir, &project_root, &tracked] {
            fs::create_dir_all(path).expect("mkdir");
        }
        let inside_managed = format!("{managed_dir}/wt");
        fs::create_dir_all(&inside_managed).expect("mkdir");
        let inside_project = format!("{project_root}/src");
        fs::create_dir_all(&inside_project).expect("mkdir");
        let inside_tracked = format!("{tracked}/src");
        fs::create_dir_all(&inside_tracked).expect("mkdir");
        let outside = format!("{base}/outside");
        fs::create_dir_all(&outside).expect("mkdir");

        let known = KnownWorkspaces::make(deps(
            settings(&managed_dir, &[]),
            vec![ProjectShell {
                id: "p1".to_string(),
                workspace_root: project_root.clone(),
                tracked_folders: vec![tracked.clone()],
            }],
            Vec::new(),
            HashMap::new(),
        ));
        assert!(known.contains(&inside_managed).await);
        assert!(known.contains(&inside_project).await);
        assert!(known.contains(&inside_tracked).await);
        assert!(!known.contains(&outside).await);
    }

    #[tokio::test]
    async fn contains_via_git_listed_thread_worktree() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path().to_string_lossy().into_owned();
        let project_root = format!("{base}/project");
        fs::create_dir_all(&project_root).expect("mkdir");
        let worktree = format!("{project_root}/wt-listed");
        fs::create_dir_all(&worktree).expect("mkdir");
        let outside = format!("{base}/outside");
        fs::create_dir_all(&outside).expect("mkdir");

        let known = KnownWorkspaces::make(deps(
            settings("", &[]),
            vec![ProjectShell {
                id: "p1".to_string(),
                workspace_root: project_root.clone(),
                tracked_folders: Vec::new(),
            }],
            vec![(worktree.clone(), "p1".to_string())],
            HashMap::from([(project_root.clone(), vec![worktree.clone()])]),
        ));
        // Inside the project root already grants it; the git-listed path also checks out.
        assert!(known.contains(&worktree).await);
        assert!(!known.contains(&outside).await);
    }

    #[tokio::test]
    async fn assert_contains_resolves_and_reports_unknown_workspace() {
        let directory = tempfile::tempdir().expect("tempdir");
        let base = directory.path().to_string_lossy().into_owned();
        let project_root = format!("{base}/project");
        fs::create_dir_all(&project_root).expect("mkdir");
        let known = KnownWorkspaces::make(deps(
            settings("", &[]),
            vec![ProjectShell {
                id: "p1".to_string(),
                workspace_root: project_root.clone(),
                tracked_folders: Vec::new(),
            }],
            Vec::new(),
            HashMap::new(),
        ));
        known.assert_contains(&project_root).await.expect("inside");
        let outside = format!("{base}/outside");
        fs::create_dir_all(&outside).expect("mkdir");
        let error = known.assert_contains(&outside).await.expect_err("outside");
        assert_eq!(error.cwd, outside);
        assert_eq!(
            error.message(),
            format!(
                "'{outside}' is not a registered project, a tracked folder, a managed worktree, or a thread's worktree."
            )
        );
        let missing = format!("{base}/missing");
        let error = known.assert_contains(&missing).await.expect_err("missing");
        assert_eq!(error.cwd, missing);
        assert!(
            error.cause.is_some(),
            "realpath failure carries the defect cause"
        );
    }

    #[test]
    fn unknown_workspace_error_message_matches_ts() {
        let error = UnknownWorkspaceError::new("/tmp/nope");
        assert_eq!(
            error.message(),
            "'/tmp/nope' is not a registered project, a tracked folder, a managed worktree, or a thread's worktree."
        );
        assert_eq!(error.cause, None);
    }
}
