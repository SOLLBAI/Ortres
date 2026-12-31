//! Which project and folder the open page is about, for a thread and for one not sent yet.

use gpui_kit::App;
use ortres_client::store::{Row, ShellSnapshot};
use ortres_shared::project_settings::{
    NewThreadEnvModeInput, ThreadEnvMode, resolve_new_thread_env_mode, resolve_project_settings,
};
use serde_json::Value;

use crate::live::Live;
use crate::screens::thread::page::{NewThread, ThreadContext};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub project: Option<Row>,
    /// `None` for a new thread.
    pub thread: Option<Row>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    /// The next message makes a worktree of its own.
    pub new_worktree: bool,
    pub start_from_origin: bool,
}

impl Place {
    pub fn read(context: &ThreadContext, cx: &App) -> Self {
        let shell = Live::get(cx).and_then(Live::shell);
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let open = context.timeline().map(|open| open.state());
        // The list leaves some threads out, such as archived ones; their own page has them.
        let own = open
            .as_ref()
            .and_then(|state| state.projection.as_ref())
            .map(|projection| &projection.thread);
        Self::of(snapshot, own, context.thread_id(), context.new_thread())
    }

    pub(super) fn of(
        snapshot: Option<&ShellSnapshot>,
        own: Option<&Row>,
        thread_id: Option<&str>,
        new_thread: &NewThread,
    ) -> Self {
        let project_of = |id: &str| {
            let projects = &snapshot?.projects;
            projects.iter().find(|row| row.id() == id).cloned()
        };
        let Some(thread_id) = thread_id else {
            return Self {
                project: new_thread
                    .project_id
                    .as_deref()
                    .and_then(project_of)
                    .or_else(|| snapshot.and_then(latest_project)),
                thread: None,
                branch: new_thread.branch.clone(),
                worktree_path: new_thread.worktree_path.clone(),
                new_worktree: new_thread.worktree_path.is_none()
                    && new_thread.new_worktree == Some(true),
                start_from_origin: new_thread.start_from_origin,
            };
        };
        let listed =
            snapshot.and_then(|shell| shell.threads.iter().find(|row| row.id() == thread_id));
        let Some(thread) = listed.or(own).cloned() else {
            return Self::default();
        };
        Self {
            project: thread.str("projectId").and_then(project_of),
            branch: thread.str("branch").map(str::to_owned),
            worktree_path: thread.str("worktreePath").map(str::to_owned),
            thread: Some(thread),
            new_worktree: false,
            start_from_origin: false,
        }
    }

    pub fn project_root(&self) -> Option<&str> {
        self.project.as_ref()?.str("workspaceRoot")
    }

    /// The folder that Git and the terminals of this page work in.
    pub fn cwd(&self) -> Option<&str> {
        self.worktree_path.as_deref().or(self.project_root())
    }

    pub fn is_scratch(&self) -> bool {
        let project = self.project.as_ref();
        project.is_some_and(|project| project.get("isScratch") == Some(&Value::Bool(true)))
    }

    pub fn tracks_folders(&self) -> bool {
        let project = self.project.as_ref();
        let folders = project.and_then(|project| project.get("trackedFolders")?.as_array());
        folders.is_some_and(|folders| !folders.is_empty())
    }

    /// `deriveCanInterruptRunningThread`
    pub fn is_running(&self) -> bool {
        let runtime = self.thread.as_ref().and_then(|row| row.get("runtime"));
        let status = runtime.and_then(|runtime| runtime.get("status")?.as_str());
        matches!(
            status,
            Some("preparing" | "starting" | "running" | "waiting")
        )
    }
}

/// The project of the thread that changed last, which is where the user most likely goes on.
fn latest_project(snapshot: &ShellSnapshot) -> Option<Row> {
    let latest = snapshot
        .threads
        .iter()
        .filter(|thread| thread.str("archivedAt").is_none())
        .max_by_key(|thread| thread.str("updatedAt").unwrap_or_default());
    let id = latest.and_then(|thread| thread.str("projectId"));
    let projects = &snapshot.projects;
    id.and_then(|id| projects.iter().find(|row| row.id() == id))
        .or_else(|| projects.first())
        .cloned()
}

/// Whether a new thread in `project` gets its own worktree, and whether that starts from the
/// remote's branch, unless the user says otherwise.
pub fn new_thread_defaults(config: &Value, project: &Row, has_threads: bool) -> (bool, bool) {
    let Some(settings) = config.get("settings").and_then(Value::as_object) else {
        return (false, false);
    };
    let resolved = resolve_project_settings(settings, Some(project.id()), None, Some(None));
    let mode = resolve_new_thread_env_mode(&NewThreadEnvModeInput {
        project_settings: &resolved,
        workspace_root: project.str("workspaceRoot"),
        new_projects_root: config.get("newProjectsRoot").and_then(Value::as_str),
        project_has_threads: has_threads,
    });
    let from_origin = resolved.settings.get("newWorktreesStartFromOrigin");
    (
        mode == ThreadEnvMode::Worktree,
        from_origin == Some(&Value::Bool(true)),
    )
}

/// `resolveBranchSelectionTarget`: where picking a ref takes the thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub checkout: String,
    pub worktree_path: Option<String>,
    /// The ref is checked out there already.
    pub reuses: bool,
}

pub fn target(
    project_root: &str,
    checkout_root: Option<&str>,
    worktree_path: Option<&str>,
    ref_worktree: Option<&str>,
    is_default: bool,
) -> Target {
    if let Some(folder) = ref_worktree {
        let same = |a: &str, b: &str| {
            let normal = ortres_paths::normalize_project_path_for_comparison;
            normal(a) == normal(b)
        };
        let is_project = match checkout_root {
            Some(root) => same(root, folder),
            None => same(project_root, folder),
        };
        return Target {
            checkout: folder.to_owned(),
            worktree_path: (!is_project).then(|| folder.to_owned()),
            reuses: true,
        };
    }
    let next = worktree_path.filter(|_| !is_default);
    Target {
        checkout: next.unwrap_or(project_root).to_owned(),
        worktree_path: next.map(str::to_owned),
        reuses: false,
    }
}

/// `resolvePreviousWorktreeSeed`: the worktree used last in this project, and its branch.
pub fn previous_worktree(
    threads: &[Row],
    project_id: &str,
    current: Option<&str>,
) -> Option<(String, Option<String>)> {
    let latest = threads
        .iter()
        .filter(|thread| {
            thread.str("projectId") == Some(project_id) && thread.str("archivedAt").is_none()
        })
        .filter_map(|thread| Some((thread.str("worktreePath")?, thread)))
        .filter(|(path, _)| Some(*path) != current)
        .max_by_key(|(_, thread)| thread.str("updatedAt").unwrap_or_default())?;
    let (path, thread) = latest;
    Some((path.to_owned(), thread.str("branch").map(str::to_owned)))
}
