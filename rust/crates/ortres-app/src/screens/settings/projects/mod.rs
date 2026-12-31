//! Settings → Projects (S19, #4183): one project's name, icon, checkouts/repositories, defaults
//! and actions from `ProjectSettingsPanel.tsx` and its sibling panels. Recorded fixture state,
//! one mutation callback (F4 orchestration commands / server settings), F2 theme tokens, and
//! private controls following F3 #4145 until F3 lands. Lists are capped to the visible window.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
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

pub struct ProjectsScreen {
    theme: Theme,
    model: ProjectsModel,
    on_mutation: OnMutation,
}

impl ProjectsScreen {
    pub fn new(theme: Theme, model: ProjectsModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &ProjectsModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
        cx.notify();
    }
}

impl Render for ProjectsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let button = |id: String, label: &'static str, action: Value, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.dispatch(action.clone(), cx);
                        },
                    ))
                })
                .child(label)
                .into_any_element()
        };
        let row = |title: String, detail: String, actions: Vec<AnyElement>| {
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_4()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().child(title))
                        .when(!detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(detail),
                            )
                        }),
                )
                .child(div().flex().items_center().gap_2().children(actions))
                .into_any_element()
        };
        let card = |rows: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(rows)
                .into_any_element()
        };
        let content: AnyElement = match self.model.state {
            LoadState::Loading => div().text_color(muted).child("Loading…").into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child("An error occurred.")
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::PROJECT_UNAVAILABLE)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::SHARED_PERMISSION)
                .into_any_element(),
            LoadState::Ready => {
                let Some(project) = self.model.project().cloned() else {
                    return div()
                        .size_full()
                        .bg(theme.colors.background)
                        .text_color(theme.colors.foreground)
                        .p_8()
                        .child(copy::ADD_PROJECT)
                        .into_any_element();
                };
                let overview_rows = vec![
                    row(
                        copy::NAME.to_owned(),
                        if project.title.is_empty() {
                            SCRATCH_PROJECT_TITLE.to_owned()
                        } else {
                            project.title.clone()
                        },
                        vec![button(
                            "projects-rename".to_owned(),
                            copy::NAME,
                            json!({ "type": "renameProject", "title": project.title }),
                            cx,
                        )],
                    ),
                    row(
                        copy::PROJECT_ICON.to_owned(),
                        project
                            .project_icon
                            .as_ref()
                            .map(|icon| icon.name.clone())
                            .unwrap_or_else(|| copy::AUTOMATIC.to_owned()),
                        vec![button(
                            "projects-icon".to_owned(),
                            copy::CHOOSE_ICON,
                            json!({ "type": "openIconPicker" }),
                            cx,
                        )],
                    ),
                    row(
                        copy::PIN.to_owned(),
                        copy::PINNED_DESCRIPTION.to_owned(),
                        vec![button(
                            "projects-pin".to_owned(),
                            copy::PIN,
                            json!({ "type": "togglePin" }),
                            cx,
                        )],
                    ),
                    row(
                        copy::ARCHIVE.to_owned(),
                        String::new(),
                        vec![button(
                            "projects-archive".to_owned(),
                            copy::ARCHIVE,
                            json!({ "type": "toggleArchive" }),
                            cx,
                        )],
                    ),
                ];
                let checkout_rows: Vec<AnyElement> = self
                    .model
                    .members
                    .iter()
                    .take(self.model.visible_rows)
                    .map(|member| {
                        row(
                            member.environment_label.clone(),
                            tracked_folder_display_path(
                                &member.workspace_root,
                                &member.workspace_root,
                            ),
                            vec![button(
                                format!("projects-remove-{}", member.id),
                                copy::REMOVE,
                                json!({ "type": "noop" }),
                                cx,
                            )],
                        )
                    })
                    .collect();
                let folder_rows = self
                    .model
                    .visible_folders()
                    .iter()
                    .map(|folder| {
                        row(
                            folder.name.clone(),
                            match folder.state.as_str() {
                                "git" => copy::GIT_REPOSITORY.to_owned(),
                                "missing" => copy::MISSING.to_owned(),
                                _ => copy::FOLDER.to_owned(),
                            },
                            vec![button(
                                format!("projects-remove-folder-{}", folder.path),
                                copy::REMOVE,
                                json!({ "type": "removeFolder", "path": folder.path }),
                                cx,
                            )],
                        )
                    })
                    .collect();
                let action_rows = self
                    .model
                    .visible_actions()
                    .iter()
                    .map(|action| row(action.name.clone(), action.script.clone(), vec![]))
                    .collect();
                let defaults_rows = vec![
                    row(
                        copy::MODEL.to_owned(),
                        copy::MODEL_DESCRIPTION.to_owned(),
                        vec![
                            div()
                                .child(
                                    project
                                        .model
                                        .clone()
                                        .unwrap_or_else(|| copy::AUTOMATIC.to_owned()),
                                )
                                .into_any_element(),
                        ],
                    ),
                    row(
                        copy::WORKSPACE.to_owned(),
                        copy::WORKSPACE_DESCRIPTION.to_owned(),
                        vec![div().child(project.workspace.clone()).into_any_element()],
                    ),
                    row(
                        copy::FALLBACK_MODEL.to_owned(),
                        copy::FALLBACK_DESCRIPTION.to_owned(),
                        vec![
                            div()
                                .child(
                                    project
                                        .fallback_model
                                        .clone()
                                        .unwrap_or_else(|| "None".to_owned()),
                                )
                                .into_any_element(),
                        ],
                    ),
                    row(
                        copy::DEFAULT_PERMISSIONS.to_owned(),
                        copy::PERMISSIONS_DESCRIPTION.to_owned(),
                        vec![div().child(project.permissions.clone()).into_any_element()],
                    ),
                    row(
                        copy::AUTO_PULL.to_owned(),
                        String::new(),
                        vec![
                            div()
                                .child(if project.auto_pull { "On" } else { "Off" })
                                .into_any_element(),
                        ],
                    ),
                ];
                let mut sections = vec![
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child(copy::PROJECT),
                        )
                        .child(card(overview_rows))
                        .into_any_element(),
                ];
                if !checkout_rows.is_empty() {
                    sections.push(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(copy::CHECKOUTS),
                            )
                            .child(card(checkout_rows))
                            .into_any_element(),
                    );
                }
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(theme.typography.text_2xs)
                                        .text_color(muted)
                                        .child(copy::REPOSITORIES),
                                )
                                .child(button(
                                    "projects-add-folder".to_owned(),
                                    copy::ADD_FOLDER,
                                    json!({ "type": "openAddFolder" }),
                                    cx,
                                )),
                        )
                        .child(card(folder_rows))
                        .into_any_element(),
                );
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child(copy::ACTIONS),
                        )
                        .child(card(action_rows))
                        .into_any_element(),
                );
                sections.push(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.typography.text_2xs)
                                .text_color(muted)
                                .child("Defaults"),
                        )
                        .child(card(defaults_rows))
                        .into_any_element(),
                );
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .children(sections)
                    .into_any_element()
            }
        };
        div()
            .id("settings-projects")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child(copy::PROJECT))
                    .when(self.model.icon_picker_open, |el| {
                        el.child(
                            div()
                                .rounded(theme.sizes.radius_xl)
                                .border_1()
                                .border_color(theme.colors.border)
                                .bg(theme.colors.popover)
                                .p_4()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(copy::CHOOSE_PROJECT_ICON)
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(button(
                                            "icon-picker-lucide".to_owned(),
                                            copy::ICONS,
                                            json!({ "type": "closeIconPicker" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "icon-picker-emoji".to_owned(),
                                            copy::EMOJI,
                                            json!({ "type": "closeIconPicker" }),
                                            cx,
                                        ))
                                        .child(button(
                                            "icon-picker-monogram".to_owned(),
                                            copy::MONOGRAM,
                                            json!({ "type": "closeIconPicker" }),
                                            cx,
                                        )),
                                )
                                .child(button(
                                    "icon-picker-cancel".to_owned(),
                                    copy::CANCEL,
                                    json!({ "type": "closeIconPicker" }),
                                    cx,
                                )),
                        )
                    })
                    .child(content),
            )
            .into_any_element()
    }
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
