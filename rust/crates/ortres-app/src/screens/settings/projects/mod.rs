//! Settings → Projects (S19, #4183): one project's name, icon, checkouts/repositories, defaults
//! and actions from `ProjectSettingsPanel.tsx` and its sibling panels. Recorded fixture state,
//! one mutation callback (F4 orchestration commands / server settings). Lists are capped to the
//! visible window.

pub mod strings;
mod view;

pub use view::ProjectsScreen;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectIcon {
    pub kind: String,
    pub name: String,
    pub color: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectFolder {
    pub name: String,
    pub path: String,
    pub state: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectAction {
    pub name: String,
    pub script: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectMember {
    pub id: String,
    pub environment_id: String,
    pub environment_label: String,
    pub title: String,
    pub is_scratch: bool,
    pub has_custom_title: bool,
    pub favicon_path: Option<String>,
    pub project_icon: Option<ProjectIcon>,
    pub pinned: bool,
    pub archived: bool,
    pub workspace_root: String,
    pub workspace: String,
    pub model: Option<String>,
    pub fallback_model: Option<String>,
    pub default_environment: String,
    pub permissions: String,
    pub auto_pull: bool,
    pub folders: Vec<ProjectFolder>,
    pub actions: Vec<ProjectAction>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectsModel {
    pub state: LoadState,
    pub can_write: bool,
    pub can_write_all: bool,
    pub members: Vec<ProjectMember>,
    /// Index of the project shown on screen; the rest are the other environments' checkouts.
    pub selected: usize,
    pub icon_picker_open: bool,
    pub add_folder_open: bool,
    pub draft_title: String,
    pub draft_folder: String,
    pub visible_rows: usize,
}

impl Default for ProjectsModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            can_write_all: true,
            members: Vec::new(),
            selected: 0,
            icon_picker_open: false,
            add_folder_open: false,
            draft_title: String::new(),
            draft_folder: String::new(),
            visible_rows: 12,
        }
    }
}

impl ProjectsModel {
    pub fn from_fixture(value: &Value) -> Self {
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canWriteAll").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let members = value
            .get("projects")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| ProjectMember {
                        id: text(item, "id"),
                        environment_id: text(item, "environmentId"),
                        environment_label: text(item, "environmentLabel"),
                        title: text(item, "title"),
                        is_scratch: item
                            .get("isScratch")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        has_custom_title: item
                            .get("hasCustomTitle")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        favicon_path: item
                            .get("faviconPath")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        project_icon: item.get("projectIcon").and_then(|icon| {
                            icon.as_object().map(|_| ProjectIcon {
                                kind: text(icon, "kind"),
                                name: text(icon, "name"),
                                color: text(icon, "color"),
                            })
                        }),
                        pinned: item.get("pinned").and_then(Value::as_bool).unwrap_or(false),
                        archived: item
                            .get("archived")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        workspace_root: text(item, "workspaceRoot"),
                        workspace: text(item, "workspace"),
                        model: item.get("model").and_then(Value::as_str).map(str::to_owned),
                        fallback_model: item
                            .get("fallbackModel")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        default_environment: text(item, "defaultEnvironment"),
                        permissions: text(item, "permissions"),
                        auto_pull: item
                            .get("autoPull")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        folders: item
                            .get("folders")
                            .and_then(Value::as_array)
                            .map(|folders| {
                                folders
                                    .iter()
                                    .map(|folder| ProjectFolder {
                                        name: text(folder, "name"),
                                        path: text(folder, "path"),
                                        state: text(folder, "state"),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        actions: item
                            .get("actions")
                            .and_then(Value::as_array)
                            .map(|actions| {
                                actions
                                    .iter()
                                    .map(|action| ProjectAction {
                                        name: text(action, "name"),
                                        script: text(action, "script"),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            state,
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_write_all: value
                .get("canWriteAll")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            members,
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn project(&self) -> Option<&ProjectMember> {
        self.members.get(self.selected)
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write && self.can_write_all
    }

    /// The one mutation path. Omitted from a patch until F4 exposes the command names in this crate.
    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("renameProject") => {
                let Some(title) = action.get("title").and_then(Value::as_str) else {
                    return;
                };
                let title = title.trim();
                if title.is_empty() {
                    return;
                }
                for member in &mut self.members {
                    member.title = title.to_owned();
                    member.has_custom_title = true;
                }
            }
            Some("setIcon") => {
                if let Some(icon) = action.get("icon") {
                    let icon = ProjectIcon {
                        kind: icon
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("lucide")
                            .to_owned(),
                        name: icon
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        color: icon
                            .get("color")
                            .and_then(Value::as_str)
                            .unwrap_or("gray")
                            .to_owned(),
                    };
                    for member in &mut self.members {
                        member.favicon_path = None;
                        member.project_icon = Some(icon.clone());
                    }
                    self.icon_picker_open = false;
                }
            }
            Some("resetIcon") => {
                for member in &mut self.members {
                    let (favicon, icon) = default_project_icon(member.is_scratch);
                    member.favicon_path = favicon;
                    member.project_icon = icon;
                }
            }
            Some("setWorkspace") => {
                let Some(workspace) = action.get("workspace").and_then(Value::as_str) else {
                    return;
                };
                for member in &mut self.members {
                    member.workspace = workspace.to_owned();
                }
            }
            Some("togglePin") => {
                let next = !self.project().is_some_and(|member| member.pinned);
                for member in &mut self.members {
                    member.pinned = next;
                }
            }
            Some("toggleArchive") => {
                let next = !self.project().is_some_and(|member| member.archived);
                for member in &mut self.members {
                    member.archived = next;
                }
            }
            Some("addFolder") => {
                let Some(path) = action.get("path").and_then(Value::as_str) else {
                    return;
                };
                let path = path.trim();
                if path.is_empty() {
                    return;
                }
                let name = path.rsplit('/').next().unwrap_or(path).to_owned();
                for member in &mut self.members {
                    if !member.folders.iter().any(|folder| folder.path == path) {
                        member.folders.push(ProjectFolder {
                            name: name.clone(),
                            path: path.to_owned(),
                            state: "git".to_owned(),
                        });
                    }
                }
                self.draft_folder.clear();
                self.add_folder_open = false;
            }
            Some("removeFolder") => {
                if let Some(path) = action.get("path").and_then(Value::as_str) {
                    for member in &mut self.members {
                        member.folders.retain(|folder| folder.path != path);
                    }
                }
            }
            Some("addAction") => {
                if let Some(action_value) = action.get("action") {
                    let action = ProjectAction {
                        name: action_value
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("Action")
                            .to_owned(),
                        script: action_value
                            .get("script")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    };
                    for member in &mut self.members {
                        member.actions.push(action.clone());
                    }
                }
            }
            Some("openIconPicker") => self.icon_picker_open = true,
            Some("closeIconPicker") => self.icon_picker_open = false,
            Some("openAddFolder") => self.add_folder_open = true,
            Some("closeAddFolder") => self.add_folder_open = false,
            _ => return,
        }
        on_mutation(&action);
    }

    /// Visible folder/action slice so long lists only draw the rows on screen.
    pub fn visible_folders(&self) -> &[ProjectFolder] {
        self.project()
            .map(|member| {
                let end = member.folders.len().min(self.visible_rows);
                &member.folders[..end]
            })
            .unwrap_or(&[])
    }

    pub fn visible_actions(&self) -> &[ProjectAction] {
        self.project()
            .map(|member| {
                let end = member.actions.len().min(self.visible_rows);
                &member.actions[..end]
            })
            .unwrap_or(&[])
    }
}

/// `SCRATCH_PROJECT_TITLE` from `ProjectSettingsPanel.logic.ts`.
pub const SCRATCH_PROJECT_TITLE: &str = copy::NO_PROJECT;

/// `projectGroupTitleNeedsUpdate`.
pub fn project_group_title_needs_update(
    members: &[(String, bool)],
    next_title: &str,
    was_edited: bool,
) -> bool {
    was_edited
        && members
            .iter()
            .any(|(title, custom)| title != next_title || !*custom)
}

/// `defaultProjectIcon`.
pub fn default_project_icon(is_scratch: bool) -> (Option<String>, Option<ProjectIcon>) {
    (
        None,
        is_scratch.then(|| ProjectIcon {
            kind: "lucide".to_owned(),
            name: "message-square-dashed".to_owned(),
            color: "gray".to_owned(),
        }),
    )
}

/// `hasDefaultProjectIcon`.
pub fn has_default_project_icon(
    is_scratch: bool,
    favicon_path: Option<&str>,
    icon: Option<&ProjectIcon>,
) -> bool {
    if favicon_path.is_some() {
        return false;
    }
    if !is_scratch {
        return icon.is_none();
    }
    icon.is_some_and(|icon| {
        icon.kind == "lucide" && icon.name == "message-square-dashed" && icon.color == "gray"
    })
}

/// `trackedFolderDisplayPath`: relative to the workspace root, else the absolute path.
pub fn tracked_folder_display_path(path: &str, workspace_root: &str) -> String {
    let root = workspace_root.trim_end_matches('/');
    path.strip_prefix(&format!("{root}/"))
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_owned())
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: ProjectsModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<ProjectsScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| ProjectsScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S19";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
