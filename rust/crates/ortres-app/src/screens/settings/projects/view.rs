//! The Projects page, built from the shared settings controls.

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    LoadState, OnMutation, ProjectMember, ProjectsModel, SCRATCH_PROJECT_TITLE, copy,
    has_default_project_icon, tracked_folder_display_path,
};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog, InputField, InputSize,
    SettingResetButton, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, Switch,
};

/// The dialog over the page, with its text field.
#[derive(Clone)]
enum Open {
    Icon(Entity<InputState>),
    Folder(Entity<InputState>),
}

pub struct ProjectsScreen {
    theme: Theme,
    model: ProjectsModel,
    on_mutation: OnMutation,
    name: Option<(Entity<InputState>, Subscription)>,
    open: Option<Open>,
}

impl ProjectsScreen {
    pub fn new(theme: Theme, model: ProjectsModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            name: None,
            open: None,
        }
    }

    pub fn model(&self) -> &ProjectsModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.model.mutate(action, &self.on_mutation);
        cx.notify();
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        variant: ButtonVariant,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Sm)
            .disabled(!self.model.can_mutate())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                on_click(this, window, cx);
                cx.notify();
            }))
    }

    fn name_input(
        &mut self,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((input, _)) = &self.name {
            return input.clone();
        }
        let input = cx.new(|cx| InputState::new(window, cx).default_value(title));
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let title = input.read(cx).value().trim().to_owned();
                let current = this.model.project().map(|project| project.title.clone());
                if current.is_some_and(|current| current != title) {
                    this.dispatch(json!({ "type": "renameProject", "title": title }), cx);
                }
            }
        });
        self.name = Some((input.clone(), subscription));
        input
    }

    fn open_dialog(
        &mut self,
        dialog: fn(Entity<InputState>) -> Open,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        self.open = Some(dialog(input));
    }

    fn overview(
        &mut self,
        project: &ProjectMember,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let disabled = !self.model.can_mutate();
        let title = if project.title.is_empty() {
            SCRATCH_PROJECT_TITLE.to_owned()
        } else {
            project.title.clone()
        };
        let input = self.name_input(title, window, cx);
        let name = SettingsRow::new("projects-name-row", copy::NAME)
            .description(copy::NAME_DESCRIPTION)
            .control(
                div().w(rems(16.0)).child(
                    InputField::new("projects-name", input)
                        .size(InputSize::Sm)
                        .disabled(disabled)
                        .aria_label(copy::PROJECT_NAME),
                ),
            );
        let choose = self.button(
            "projects-icon",
            copy::CHOOSE_ICON,
            ButtonVariant::Outline,
            |this, window, cx| this.open_dialog(Open::Icon, copy::EMOJI_PLACEHOLDER, window, cx),
            cx,
        );
        let mut icon = SettingsRow::new("projects-icon-row", copy::PROJECT_ICON)
            .description(icon_words(project))
            .control(choose);
        let default_icon = has_default_project_icon(
            project.is_scratch,
            project.favicon_path.as_deref(),
            project.project_icon.as_ref(),
        );
        if !default_icon && !disabled {
            let listener = cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.dispatch(json!({ "type": "resetIcon" }), cx);
            });
            icon = icon.reset_action(
                SettingResetButton::new("projects-reset-icon", copy::RESET_ICON).on_click(listener),
            );
        }
        let pin = Switch::new("projects-pin")
            .checked(project.pinned)
            .disabled(disabled)
            .aria_label(copy::PIN_PROJECT)
            .on_change(cx.listener(|this, _: &bool, _: &mut Window, cx| {
                this.dispatch(json!({ "type": "togglePin" }), cx);
            }));
        let archive = self.button(
            "projects-archive",
            if project.archived {
                copy::UNARCHIVE
            } else {
                copy::ARCHIVE
            },
            ButtonVariant::Outline,
            |this, _, cx| this.dispatch(json!({ "type": "toggleArchive" }), cx),
            cx,
        );
        SettingsSection::new("projects-overview", copy::PROJECT)
            .hide_title(true)
            .child(name)
            .child(icon)
            .child(
                SettingsRow::new("projects-pin-row", copy::PIN)
                    .description(copy::PINNED_DESCRIPTION)
                    .control(pin),
            )
            .child(
                SettingsRow::new("projects-archive-row", copy::ARCHIVE)
                    .description(if project.archived {
                        copy::ARCHIVED_DESCRIPTION
                    } else {
                        copy::ARCHIVE_DESCRIPTION
                    })
                    .control(archive),
            )
    }

    fn new_threads(&self, project: &ProjectMember, cx: &mut Context<Self>) -> SettingsSection {
        let model = project
            .model
            .clone()
            .unwrap_or_else(|| copy::AUTOMATIC.to_owned());
        let workspace = Choice::new("projects-workspace", project.workspace.clone())
            .options([
                ("local", copy::CURRENT_CHECKOUT),
                ("worktree", copy::NEW_WORKTREE),
            ])
            .disabled(!self.model.can_mutate())
            .aria_label(copy::DEFAULT_WORKSPACE)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    this.dispatch(
                        json!({ "type": "setWorkspace", "workspace": value.as_ref() }),
                        cx,
                    );
                }),
            );
        SettingsSection::new("projects-new-threads", copy::NEW_THREADS)
            .child(
                SettingsRow::new("projects-model-row", copy::MODEL)
                    .description(copy::MODEL_DESCRIPTION)
                    .control(div().text_sm().child(model)),
            )
            .child(
                SettingsRow::new("projects-workspace-row", copy::WORKSPACE)
                    .description(copy::WORKSPACE_DESCRIPTION)
                    .control(workspace),
            )
    }

    fn actions(&self) -> SettingsSection {
        let mut section = SettingsSection::new("projects-actions", copy::ACTIONS).child(
            SettingsRow::new("projects-actions-row", copy::ACTIONS)
                .description(copy::ACTIONS_DESCRIPTION),
        );
        for (index, action) in self.model.visible_actions().iter().enumerate() {
            section = section.child(
                SettingsRow::new(format!("projects-action-{index}"), action.name.clone())
                    .description(action.script.clone()),
            );
        }
        section
    }

    fn repositories(&self, project: &ProjectMember, cx: &mut Context<Self>) -> SettingsSection {
        let add = self
            .button(
                "projects-add-folder",
                copy::ADD_FOLDER,
                ButtonVariant::Outline,
                |this, window, cx| {
                    this.open_dialog(Open::Folder, copy::FOLDER_PLACEHOLDER, window, cx)
                },
                cx,
            )
            .size(ButtonSize::Xs)
            .icon(IconName::Plus);
        let mut section = SettingsSection::new("projects-repositories", copy::REPOSITORIES).child(
            SettingsRow::new("projects-root-row", project.environment_label.clone())
                .description(project.workspace_root.clone())
                .control(add),
        );
        if project.folders.is_empty() {
            return section.child(
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::NO_FOLDERS),
            );
        }
        for folder in self.model.visible_folders() {
            let (words, variant) = match folder.state.as_str() {
                "git" => (copy::GIT_REPOSITORY, BadgeVariant::Outline),
                "missing" => (copy::MISSING, BadgeVariant::Warning),
                _ => (copy::FOLDER, BadgeVariant::Outline),
            };
            let path = folder.path.clone();
            let remove = self
                .button(
                    SharedString::from(format!("projects-remove-folder-{path}")),
                    copy::REMOVE,
                    ButtonVariant::Ghost,
                    move |this, _, cx| {
                        this.dispatch(json!({ "type": "removeFolder", "path": path }), cx)
                    },
                    cx,
                )
                .size(ButtonSize::Xs)
                .aria_label(copy::REMOVE_FROM_PROJECT.replace("{name}", &folder.name));
            section = section.child(
                SettingsRow::new(
                    format!("projects-folder-{}", folder.path),
                    folder.name.clone(),
                )
                .title_suffix(
                    Badge::new(
                        SharedString::from(format!("projects-kind-{}", folder.path)),
                        words,
                    )
                    .variant(variant),
                )
                .description(tracked_folder_display_path(
                    &folder.path,
                    &project.workspace_root,
                ))
                .control(remove),
            );
        }
        section
    }

    fn checkouts(&self) -> SettingsSection {
        let mut section = SettingsSection::new("projects-checkouts", copy::CHECKOUTS);
        for member in self.model.members.iter().take(self.model.visible_rows) {
            section = section.child(
                SettingsRow::new(
                    format!("projects-checkout-{}", member.id),
                    member.environment_label.clone(),
                )
                .description(member.workspace_root.clone()),
            );
        }
        section
    }

    fn dialog(&self, open: Open, cx: &mut Context<Self>) -> Dialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.open = None;
                cx.notify();
            }
        });
        let (title, description, label, confirm, input) = match &open {
            Open::Icon(input) => (
                copy::CHOOSE_PROJECT_ICON,
                None,
                copy::CUSTOM_EMOJI,
                copy::SAVE_ICON,
                input.clone(),
            ),
            Open::Folder(input) => (
                copy::ADD_FOLDER,
                Some(copy::TRACK_DESCRIPTION),
                copy::FOLDER_PATH,
                copy::ADD_FOLDER,
                input.clone(),
            ),
        };
        let body = div()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(div().text_xs().child(label))
            .child(
                InputField::new("projects-dialog-input", input)
                    .size(InputSize::Sm)
                    .aria_label(label),
            );
        let cancel = self.button(
            "projects-dialog-cancel",
            copy::CANCEL,
            ButtonVariant::Outline,
            |this, _, _| this.open = None,
            cx,
        );
        let confirm = self.button(
            "projects-dialog-confirm",
            confirm,
            ButtonVariant::Default,
            move |this, _, cx| {
                let (input, icon) = match &open {
                    Open::Icon(input) => (input, true),
                    Open::Folder(input) => (input, false),
                };
                let text = input.read(cx).value().trim().to_owned();
                if text.is_empty() {
                    return;
                }
                let action = if icon {
                    json!({ "type": "setIcon", "icon": { "kind": "emoji", "name": text } })
                } else {
                    json!({ "type": "addFolder", "path": text })
                };
                this.dispatch(action, cx);
                this.open = None;
            },
            cx,
        );
        let mut dialog = Dialog::new("projects-dialog")
            .open(true)
            .title(title)
            .on_open_change(move |open, window, cx| close(&open, window, cx));
        if let Some(description) = description {
            dialog = dialog.description(description);
        }
        dialog.child(body).footer(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(cancel)
                .child(confirm),
        )
    }
}

/// What the icon row says about the icon in use.
pub(super) fn icon_words(project: &ProjectMember) -> String {
    match &project.project_icon {
        Some(icon) if icon.kind == "lucide" => format!("{} · {}", icon.name, icon.color),
        Some(icon) => icon.name.clone(),
        None => project
            .favicon_path
            .clone()
            .unwrap_or_else(|| copy::AUTOMATIC.to_owned()),
    }
}

impl Render for ProjectsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::FAILED),
            LoadState::Disconnected => Some(copy::PROJECT_UNAVAILABLE),
            LoadState::NoPermission => Some(copy::SHARED_PERMISSION),
            LoadState::Ready if self.model.project().is_none() => Some(copy::ADD_PROJECT),
            LoadState::Ready => None,
        };
        let mut page = SettingsPageContainer::new("settings-projects-page");
        match (notice, self.model.project().cloned()) {
            (None, Some(project)) => {
                page = page
                    .child(self.overview(&project, window, cx))
                    .child(self.new_threads(&project, cx))
                    .child(self.actions())
                    .child(self.repositories(&project, cx))
                    .child(self.checkouts());
            }
            (notice, _) => {
                page = page.child(
                    SettingsSection::new("projects-notice", copy::PROJECT)
                        .variant(SettingsSectionVariant::Plain)
                        .hide_title(true)
                        .child(
                            div()
                                .text_sm()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(notice.unwrap_or(copy::ADD_PROJECT)),
                        ),
                );
            }
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-projects")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        if let Some(open) = self.open.clone() {
            root = root.child(self.dialog(open, cx));
        }
        root
    }
}
