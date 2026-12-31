//! What the worktree dialogs send, and which repositories a new worktree takes
//! (`ParallelWorktreesDialog.tsx`, `threadRepositories.ts`).

use ortres_client::store::Row;
use ortres_client::thread_title::derive_thread_title_seed;
use serde_json::{Value, json};

use super::strings;
use crate::live::commands::new_id;

/// `TASK_FOLDER_DEFAULT_REPOSITORIES_MAX`: with more, the server takes none by itself.
const TAKEN_BY_DEFAULT: usize = 8;

/// One task per line; blank lines and repeated tasks are ignored.
pub fn tasks(text: &str) -> Vec<&str> {
    let mut tasks = Vec::new();
    for task in text.lines().map(str::trim) {
        if !task.is_empty() && !tasks.contains(&task) {
            tasks.push(task);
        }
    }
    tasks
}

/// What the new threads take over from the one the dialog was opened in.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub project_id: String,
    pub project_title: String,
    pub branch: String,
    model_selection: Value,
    runtime_mode: Value,
    interaction_mode: Value,
}

impl Origin {
    /// `None` for a thread without a branch, which has no worktree to start from.
    pub fn of(project: &Row, thread: &Row) -> Option<Self> {
        let held = |key: &str| thread.get(key).cloned().unwrap_or_default();
        Some(Self {
            project_id: project.id().to_owned(),
            project_title: project.str("title").unwrap_or_default().to_owned(),
            branch: thread.str("branch")?.to_owned(),
            model_selection: held("modelSelection"),
            runtime_mode: held("runtimeMode"),
            interaction_mode: held("interactionMode"),
        })
    }

    fn launch(&self, title: &str, text: &str, strategy: Value) -> Value {
        json!({
            "commandId": new_id(),
            "creationSource": "web",
            "threadId": new_id(),
            "projectId": self.project_id,
            "title": title,
            "generateTitle": true,
            "modelSelection": self.model_selection,
            "runtimeMode": self.runtime_mode,
            "interactionMode": self.interaction_mode,
            "workspaceStrategy": strategy,
            "initialMessage": { "messageId": new_id(), "text": text, "attachments": [] },
        })
    }

    /// The `orchestration.launchThread` requests: one for each task, or a single agent that
    /// splits the text and starts the workers.
    pub fn launches(&self, text: &str, agent_splits: bool) -> Vec<Value> {
        if agent_splits {
            let title = strings::COORDINATOR_TITLE.replace("{project}", &self.project_title);
            let prompt = strings::COORDINATOR_PROMPT.replace("{brief}", text.trim());
            let strategy = json!({ "type": "root", "branch": self.branch });
            return vec![self.launch(&title, &prompt, strategy)];
        }
        let strategy = json!({ "type": "worktree", "baseRef": self.branch });
        tasks(text)
            .into_iter()
            .map(|task| {
                let title = derive_thread_title_seed(task, &[]);
                self.launch(&title, task, strategy.clone())
            })
            .collect()
    }
}

/// A tracked repository that a new worktree can take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub path: String,
    pub name: String,
    /// From the project's folder, when it is inside it.
    pub relative: Option<String>,
}

/// `worktreeRepositoryChoices`
pub fn repositories(folders: &Value, project_root: &str) -> Vec<Repository> {
    let root = project_root.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let folders = folders.as_array().into_iter().flatten();
    folders
        .filter(|folder| folder["state"] == "git")
        .filter_map(|folder| {
            let path = folder["path"].as_str()?;
            let inside = path.replace('\\', "/");
            let inside = inside
                .strip_prefix(root)
                .and_then(|rest| rest.strip_prefix('/'));
            Some(Repository {
                path: path.to_owned(),
                name: folder["name"].as_str().unwrap_or(path).to_owned(),
                relative: inside.filter(|it| !it.is_empty()).map(str::to_owned),
            })
        })
        .collect()
}

pub fn matches(repository: &Repository, filter: &str) -> bool {
    let filter = filter.trim().to_lowercase();
    let place = repository.relative.as_ref().unwrap_or(&repository.path);
    repository.name.to_lowercase().contains(&filter) || place.to_lowercase().contains(&filter)
}

/// `WorktreeRepositorySelection`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub selected: Vec<String>,
    pub label: String,
    /// Nothing is selected only because there are too many to take them all.
    pub needs_choice: bool,
}

/// `resolveWorktreeRepositorySelection`; `chosen` is `None` until the user chooses.
pub fn selection(choices: &[Repository], chosen: Option<&[String]>) -> Selection {
    let all_by_default = choices.len() <= TAKEN_BY_DEFAULT;
    let is_selected = |choice: &&Repository| {
        chosen.map_or(all_by_default, |chosen| chosen.contains(&choice.path))
    };
    let selected = choices.iter().filter(is_selected);
    let selected: Vec<String> = selected.map(|choice| choice.path.clone()).collect();
    let needs_choice = chosen.is_none() && !all_by_default;
    let label = match selected.len() {
        _ if needs_choice => strings::CHOOSE_REPOSITORIES.to_owned(),
        0 => strings::NO_REPOSITORIES.to_owned(),
        1 => strings::ONE_REPOSITORY.to_owned(),
        count if count == choices.len() => strings::ALL_REPOSITORIES.to_owned(),
        count => strings::SOME_REPOSITORIES.replace("{count}", &count.to_string()),
    };
    Selection {
        selected,
        label,
        needs_choice,
    }
}

/// The selection after one repository is ticked or unticked, in the order of `choices`.
pub fn toggled(choices: &[Repository], selected: &[String], path: &str, on: bool) -> Vec<String> {
    choices
        .iter()
        .filter(|choice| {
            if choice.path == path {
                on
            } else {
                selected.contains(&choice.path)
            }
        })
        .map(|choice| choice.path.clone())
        .collect()
}
