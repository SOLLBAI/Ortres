//! Settings → Projects: one project's name, icon, pin and archive, the defaults of its new
//! threads, its actions, its tracked folders and its removal (`ProjectSettingsPanel.tsx` and its
//! sibling panels). The project comes from the shell, what overrides the server's defaults from
//! the settings.

mod layout;
pub mod strings;
mod view;

pub use view::ProjectsScreen;

use gpui_kit::*;
use ortres_shared::project_settings::{
    LegacyProjectSettingsFields, ThreadEnvMode, resolve_project_settings,
};
use serde_json::{Map, Value, json};

use crate::screens::settings::connected::{flag, list, text};

pub use strings as copy;

/// `PROJECT_ICON_COLORS`
pub const ICON_COLORS: [&str; 18] = [
    "gray", "red", "orange", "amber", "yellow", "lime", "green", "emerald", "teal", "cyan", "sky",
    "blue", "indigo", "violet", "purple", "fuchsia", "pink", "rose",
];

/// What the page shows of one project.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub title: String,
    pub root: String,
    pub is_scratch: bool,
    pub favicon_path: Option<String>,
    /// Null for the automatic icon.
    pub icon: Value,
    pub pinned: bool,
    pub archived: bool,
    /// The name and the path of each tracked folder.
    pub folders: Vec<(String, String)>,
    /// The model of new threads; `None` picks one by itself.
    pub model: Option<Value>,
    /// `local` or `worktree`.
    pub workspace: String,
}

/// The project as `projects` lists it, with the server's settings for it applied.
pub fn project(row: &Value, settings: &Value) -> Project {
    let id = text(row, "id").unwrap_or_default().to_owned();
    let legacy = LegacyProjectSettingsFields {
        default_model_selection: row
            .get("defaultModelSelection")
            .and_then(|it| serde_json::from_value(it.clone()).ok()),
        default_thread_env_mode: match text(row, "defaultThreadEnvMode") {
            Some("local") => Some(ThreadEnvMode::Local),
            Some("worktree") => Some(ThreadEnvMode::Worktree),
            _ => None,
        },
    };
    let no_settings = Map::new();
    let settings = settings.as_object().unwrap_or(&no_settings);
    let resolved = resolve_project_settings(settings, Some(&id), Some(&legacy), None);
    let effective = |key: &str| resolved.settings.get(key);
    Project {
        title: text(row, "title").unwrap_or(copy::NO_PROJECT).to_owned(),
        root: text(row, "workspaceRoot").unwrap_or_default().to_owned(),
        is_scratch: flag(row, "isScratch") == Some(true),
        favicon_path: text(row, "faviconPath").map(str::to_owned),
        icon: row.get("projectIcon").cloned().unwrap_or_default(),
        pinned: text(row, "pinnedAt").is_some(),
        archived: text(row, "archivedAt").is_some(),
        folders: list(row, "trackedFolders")
            .iter()
            .filter_map(|folder| {
                let path = text(folder, "path")?;
                let name = text(folder, "name").unwrap_or(path);
                Some((name.to_owned(), path.to_owned()))
            })
            .collect(),
        model: effective("defaultModelSelection")
            .filter(|it| it.is_object())
            .cloned(),
        workspace: effective("defaultThreadEnvMode")
            .and_then(Value::as_str)
            .unwrap_or("local")
            .to_owned(),
        id,
    }
}

/// The request that keeps one default of new threads for one project: an override in the
/// server's settings, or the project's own field on a server without overrides.
pub fn default_request(
    config: &Value,
    project_id: &str,
    key: &str,
    value: Value,
) -> (&'static str, Value) {
    let overrides = config.pointer("/environment/capabilities/projectSettingsOverrides");
    if overrides != Some(&Value::Bool(true)) {
        return update_request(project_id, json!({ key: value }));
    }
    let held = &config["settings"]["projectSettingsOverrides"][project_id];
    let mut entry = held.as_object().cloned().unwrap_or_default();
    entry.insert(key.to_owned(), value);
    (
        "server.updateSettings",
        json!({ "patch": { "projectSettingsOverrides": { project_id: entry } } }),
    )
}

/// `project.update` with `fields`.
pub fn update_request(project_id: &str, fields: Value) -> (&'static str, Value) {
    mutation("project.update", project_id, fields)
}

pub fn delete_request(project_id: &str) -> (&'static str, Value) {
    mutation("project.delete", project_id, json!({ "force": true }))
}

fn mutation(kind: &str, project_id: &str, mut command: Value) -> (&'static str, Value) {
    command["type"] = kind.into();
    command["commandId"] = crate::live::commands::new_id().into();
    command["projectId"] = project_id.into();
    ("projects.mutate", command)
}

/// `defaultProjectIcon`: a scratch project has a drawn icon of its own, others none.
pub fn default_icon(is_scratch: bool) -> Value {
    if is_scratch {
        json!({ "kind": "lucide", "name": "message-square-dashed", "color": "gray" })
    } else {
        Value::Null
    }
}

pub fn has_default_icon(project: &Project) -> bool {
    project.favicon_path.is_none() && project.icon == default_icon(project.is_scratch)
}

/// What the icon row says about the icon in use.
pub fn icon_words(project: &Project) -> String {
    let part = |key: &str| text(&project.icon, key).unwrap_or_default();
    match text(&project.icon, "kind") {
        Some("lucide") => format!("{} · {}", part("name"), part("color")),
        Some("monogram") => format!("{} · {}", part("text"), part("color")),
        Some("emoji") => part("emoji").to_owned(),
        _ => project
            .favicon_path
            .clone()
            .unwrap_or_else(|| copy::AUTOMATIC.to_owned()),
    }
}

/// One or two letters or numbers.
pub fn is_monogram(typed: &str) -> bool {
    let count = typed.chars().count();
    (1..=2).contains(&count) && typed.chars().all(char::is_alphanumeric)
}

/// `trackedFolderDisplayPath`: relative to the workspace root, else the absolute path.
pub fn tracked_folder_display_path(path: &str, root: &str) -> String {
    let root = root.trim_end_matches(['/', '\\']);
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix(['/', '\\']))
        .unwrap_or(path)
        .to_owned()
}

/// The threads that thread lists show; side chats and subagents go with their parent.
pub fn thread_count<'a>(threads: impl Iterator<Item = &'a Value>, project_id: &str) -> usize {
    threads
        .filter(|thread| text(thread, "projectId") == Some(project_id))
        .filter(|thread| {
            !matches!(
                text(&thread["lineage"], "relationshipToParent"),
                Some("side_chat" | "subagent")
            )
        })
        .count()
}

/// The question before a removal (`planProjectRemoval`): the title and what follows it.
pub fn removal_question(project: &Project, environment: &str, threads: usize) -> (String, String) {
    let title = match threads {
        0 => format!("Remove project \"{}\"?", project.title),
        1 => format!(
            "Remove project \"{}\" and delete its 1 thread?",
            project.title
        ),
        _ => format!(
            "Remove project \"{}\" and delete its {threads} threads?",
            project.title
        ),
    };
    let mut lines = vec![format!("Path: {}", project.root)];
    if !environment.is_empty() {
        lines.push(format!("Environment: {environment}"));
    }
    lines.push(
        if threads > 0 {
            copy::THREADS_ARE_DELETED
        } else {
            copy::ARCHIVED_ARE_DELETED
        }
        .to_owned(),
    );
    lines.push(copy::FILES_ARE_KEPT.to_owned());
    (title, lines.join("\n"))
}

pub const SCREEN_ID: &str = "S19";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    let wanted = shell.route().query("project");
    let key = format!("{SCREEN_ID}:{}", wanted.clone().unwrap_or_default());
    shell.view("main", key, window, cx, move |_, cx| {
        ProjectsScreen::new(wanted, cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
