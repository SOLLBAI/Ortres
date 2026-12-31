//! The Projects page, built from the shared settings controls.

use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::*;
use serde_json::{Value, json};

use super::{Project, copy};
use crate::data::{ORCHESTRATION_OPERATE, SETTINGS_WRITE};
use crate::live::commands::{Question, ask, reason};
use crate::live::{self, Live};
use crate::screens::settings::connected::{
    Form, Notice, ServerState, TextField, holds_scope, list, ready_config, reset_button, row_input,
    text,
};
use crate::screens::settings::fields::Page;
use crate::screens::settings::model_choice::ModelChoice;
use crate::screens::thread::scripts::{self, Listed, ScriptsRow};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, Dialog, InputField, InputSize, Select, SelectOption,
    SettingsPageContainer, SettingsRow, SettingsSection, SettingsSectionVariant, Switch,
};

/// What one render reads.
#[derive(Clone)]
struct Data {
    projects: Vec<Value>,
    threads: Vec<Value>,
    config: Arc<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IconKind {
    Emoji,
    Monogram,
}

/// The dialog over the page.
#[derive(Clone, Debug, PartialEq)]
enum Open {
    Icon { kind: IconKind, color: String },
    Folder,
}

pub struct ProjectsScreen {
    /// The data of the pictures; the running app reads the server.
    recorded: Option<Data>,
    selected: Option<String>,
    form: Form,
    pub(super) notice: Option<Notice>,
    open: Option<Open>,
    scripts: Option<(String, Entity<ScriptsRow>, Subscription)>,
    pub(super) layout: super::layout::Layout,
    _live: Subscription,
}

impl Page for ProjectsScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }

    fn tell(&mut self, notice: Notice) {
        self.notice = Some(notice);
    }
}

impl ProjectsScreen {
    pub fn new(selected: Option<String>, cx: &mut Context<Self>) -> Self {
        Self {
            recorded: None,
            selected,
            form: Form::default(),
            notice: None,
            open: None,
            scripts: None,
            layout: Default::default(),
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let mut screen = Self::new(None, cx);
        screen.recorded = Some(Data {
            projects: list(&recorded, "projects").to_vec(),
            threads: list(&recorded, "threads").to_vec(),
            config: Arc::new(recorded["config"].clone()),
        });
        screen
    }

    fn data(&self, cx: &App) -> Option<Data> {
        if let Some(recorded) = &self.recorded {
            return Some(recorded.clone());
        }
        let config = ready_config(cx)?;
        let shell = Live::get(cx).and_then(Live::shell)?;
        let snapshot = shell.snapshot.as_ref()?;
        let values = |rows: &[ortres_client::store::Row]| {
            rows.iter().map(|row| row.value().clone()).collect()
        };
        Some(Data {
            projects: values(&snapshot.projects),
            threads: values(&snapshot.threads),
            config,
        })
    }

    /// The chosen project, or the first one.
    fn chosen(&self, data: &Data) -> Option<Project> {
        let wanted = self.selected.as_deref();
        let row = data
            .projects
            .iter()
            .find(|row| text(row, "id") == wanted)
            .or_else(|| data.projects.first())?;
        Some(super::project(row, &data.config["settings"]))
    }

    fn can_change(&self, cx: &App) -> bool {
        self.recorded.is_some() || holds_scope(ORCHESTRATION_OPERATE, cx)
    }

    fn send(
        &mut self,
        request: (&'static str, Value),
        failed: &'static str,
        cx: &mut Context<Self>,
    ) {
        let (method, payload) = request;
        live::call(cx, method, payload, move |this: &mut Self, answer, cx| {
            if let Err(error) = answer {
                this.form.forget("project-");
                this.notice = Some(Notice::error(failed, reason(&error)));
                cx.notify();
            }
        });
    }

    /// `project.update` of the shown project.
    fn update(&mut self, id: &str, fields: Value, failed: &'static str, cx: &mut Context<Self>) {
        self.send(super::update_request(id, fields), failed, cx);
    }

    fn keep_default(&mut self, key: &'static str, value: Value, cx: &mut Context<Self>) {
        let Some(data) = self.data(cx) else {
            return;
        };
        let Some(project) = self.chosen(&data) else {
            return;
        };
        let request = super::default_request(&data.config, &project.id, key, value);
        self.send(request, copy::NOT_SAVED, cx);
    }

    fn picker(
        &mut self,
        data: &Data,
        project: &Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let options = data
            .projects
            .iter()
            .filter_map(|row| {
                let id = text(row, "id")?.to_owned();
                let title = text(row, "title").unwrap_or(copy::NO_PROJECT).to_owned();
                Some(SelectOption::new(id, title))
            })
            .collect();
        let state = self.form.select(
            "shown",
            options,
            &project.id,
            window,
            cx,
            |this: &mut Self, id, _, cx| {
                this.selected = Some(id);
                this.notice = None;
                this.open = None;
                this.form.forget("project-");
                cx.notify();
            },
        );
        SettingsSection::new("projects-picker", copy::PROJECT)
            .hide_title(true)
            .child(
                SettingsRow::new("projects-picker-row", copy::PROJECT)
                    .description(copy::CHOOSE_PROJECT)
                    .control(
                        div()
                            .w(px(240.))
                            .child(Select::new("projects-shown", state).aria_label(copy::PROJECT)),
                    ),
            )
    }

    fn overview(
        &mut self,
        project: &Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let disabled = !self.can_change(cx);
        let id = project.id.clone();
        let field = TextField::new(project.title.clone(), "");
        let title = project.title.clone();
        let input = self.form.text(
            format!("project-name-{id}"),
            field,
            window,
            cx,
            move |this: &mut Self, typed, _, cx| {
                let typed = typed.trim().to_owned();
                if typed.is_empty() {
                    this.form.forget("project-name-");
                    this.notice = Some(Notice::error(copy::EMPTY_TITLE, ""));
                    cx.notify();
                } else if typed != title {
                    this.update(&id, json!({ "title": typed }), copy::FAILED_RENAME, cx);
                }
            },
        );
        let mut name = SettingsRow::new("projects-name-row", copy::NAME)
            .description(copy::NAME_DESCRIPTION)
            .control(row_input(
                "projects-name",
                input,
                copy::PROJECT_NAME,
                disabled,
            ));
        if project.is_scratch && project.title != copy::NO_PROJECT && !disabled {
            let id = project.id.clone();
            name = name.reset_action(reset_button(
                "projects-reset-name",
                copy::RESET_NAME,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let fields = json!({ "title": copy::NO_PROJECT });
                    this.update(&id, fields, copy::FAILED_RENAME, cx);
                }),
            ));
        }
        let choose = Button::new("projects-icon")
            .label(copy::CHOOSE_ICON)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(disabled)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.form.forget("icon-");
                this.open = Some(Open::Icon {
                    kind: IconKind::Emoji,
                    color: "gray".to_owned(),
                });
                cx.notify();
            }));
        let mut icon = SettingsRow::new("projects-icon-row", copy::PROJECT_ICON)
            .description(super::icon_words(project))
            .control(choose);
        if !super::has_default_icon(project) && !disabled {
            let (id, is_scratch) = (project.id.clone(), project.is_scratch);
            icon = icon.reset_action(reset_button(
                "projects-reset-icon",
                copy::RESET_ICON,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let fields = json!({
                        "faviconPath": null,
                        "projectIcon": super::default_icon(is_scratch),
                    });
                    this.update(&id, fields, copy::FAILED_ICON, cx);
                }),
            ));
        }
        let (id, pinned) = (project.id.clone(), project.pinned);
        let pin = Switch::new("projects-pin")
            .checked(pinned)
            .disabled(disabled)
            .aria_label(copy::PIN_PROJECT)
            .on_change(cx.listener(move |this, pin: &bool, _: &mut Window, cx| {
                let failed = if *pin {
                    copy::FAILED_PIN
                } else {
                    copy::FAILED_UNPIN
                };
                this.update(&id, json!({ "pinned": pin }), failed, cx);
            }));
        let (id, archived) = (project.id.clone(), project.archived);
        let archive = Button::new("projects-archive")
            .label(if archived {
                copy::UNARCHIVE
            } else {
                copy::ARCHIVE
            })
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(disabled)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let failed = if archived {
                    copy::FAILED_UNARCHIVE
                } else {
                    copy::FAILED_ARCHIVE
                };
                this.update(&id, json!({ "archived": !archived }), failed, cx);
            }));
        let mut section = SettingsSection::new("projects-overview", copy::PROJECT).hide_title(true);
        if disabled {
            section = section.child(SettingsRow::new("projects-limited", copy::CANNOT_CHANGE));
        }
        section
            .child(name)
            .child(icon)
            .child(
                SettingsRow::new("projects-pin-row", copy::PIN)
                    .description(copy::PINNED_DESCRIPTION)
                    .control(pin),
            )
            .child(
                SettingsRow::new("projects-archive-row", copy::ARCHIVE)
                    .description(if archived {
                        copy::ARCHIVED_DESCRIPTION
                    } else {
                        copy::ARCHIVE_DESCRIPTION
                    })
                    .control(archive),
            )
    }

    fn new_threads(
        &mut self,
        data: &Data,
        project: &Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let can_write = self.recorded.is_some() || holds_scope(SETTINGS_WRITE, cx);
        let is_locked = !(can_write && self.can_change(cx));
        let picker = ModelChoice {
            key: "project-model",
            label: copy::MODEL,
            config: &data.config,
            selection: project.model.clone(),
            none: Some(copy::AUTOMATIC),
            writes_text: false,
            is_locked,
            commit: |this: &mut Self, value, cx| {
                this.keep_default("defaultModelSelection", value, cx);
            },
        }
        .draw(self, window, cx);
        let mut model = SettingsRow::new("projects-model-row", copy::MODEL)
            .description(copy::MODEL_DESCRIPTION)
            .control(picker);
        if project.model.is_some() && !is_locked {
            model = model.reset_action(reset_button(
                "projects-reset-model",
                copy::RESET_MODEL,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.keep_default("defaultModelSelection", Value::Null, cx);
                }),
            ));
        }
        let workspace = Choice::new("projects-workspace", project.workspace.clone())
            .options([
                ("local", copy::CURRENT_CHECKOUT),
                ("worktree", copy::NEW_WORKTREE),
            ])
            .disabled(is_locked)
            .aria_label(copy::DEFAULT_WORKSPACE)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    this.keep_default("defaultThreadEnvMode", json!(value.as_ref()), cx);
                }),
            );
        SettingsSection::new("projects-new-threads", copy::NEW_THREADS)
            .child(model)
            .child(
                SettingsRow::new("projects-workspace-row", copy::WORKSPACE)
                    .description(copy::WORKSPACE_DESCRIPTION)
                    .control(workspace),
            )
    }

    /// The actions of the shown project; the part of the thread page keeps them.
    fn actions_of(&mut self, id: &str, cx: &mut Context<Self>) -> Entity<ScriptsRow> {
        if let Some((shown, row, _)) = &self.scripts
            && shown == id
        {
            return row.clone();
        }
        let row = scripts::for_project(id, cx);
        let changed = cx.observe(&row, |_, _, cx| cx.notify());
        self.scripts = Some((id.to_owned(), row.clone(), changed));
        row
    }

    fn actions(&mut self, project: &Project, cx: &mut Context<Self>) -> SettingsSection {
        let row = self.actions_of(&project.id, cx);
        let can_write = self.recorded.is_some() || holds_scope(SETTINGS_WRITE, cx);
        let (listed, offered): (Vec<Listed>, Vec<String>) = {
            let row = row.read(cx);
            (row.listed(cx), row.offered_names())
        };
        let button = |id: SharedString, label: &'static str| {
            Button::new(id)
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(!can_write)
        };
        let owner = row.clone();
        let add = button("projects-add-action".into(), copy::ADD_ACTION)
            .icon(IconName::Plus)
            .on_click(move |_, window, cx| {
                owner.update(cx, |row, cx| row.open_editor(None, window, cx));
            });
        let mut section = SettingsSection::new("projects-actions", copy::ACTIONS).child(
            SettingsRow::new("projects-actions-row", copy::ACTIONS)
                .description(copy::ACTIONS_DESCRIPTION)
                .control(add),
        );
        for action in listed {
            let (owner, id) = (row.clone(), action.id.clone());
            let edit = button(format!("projects-edit-{}", action.id).into(), copy::EDIT).on_click(
                move |_, window, cx| {
                    owner.update(cx, |row, cx| row.open_editor(Some(&id), window, cx));
                },
            );
            let mut shown = SettingsRow::new(format!("projects-action-{}", action.id), action.name)
                .description(action.command)
                .control(edit);
            if let Some(shortcut) = action.shortcut {
                shown = shown.status(shortcut);
            }
            section = section.child(shown);
        }
        for name in offered {
            let (owner, wanted) = (row.clone(), name.clone());
            let import = button(format!("projects-import-{name}").into(), copy::IMPORT_FROM)
                .on_click(move |_, window, cx| {
                    owner.update(cx, |row, cx| row.import_offered(&wanted, window, cx));
                });
            section = section
                .child(SettingsRow::new(format!("projects-offered-{name}"), name).control(import));
        }
        section
    }

    fn repositories(
        &self,
        data: &Data,
        project: &Project,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let disabled = !self.can_change(cx);
        let add = Button::new("projects-add-folder")
            .label(copy::ADD_FOLDER)
            .icon(IconName::Plus)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Xs)
            .disabled(disabled)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.form.forget("folder-");
                this.open = Some(Open::Folder);
                cx.notify();
            }));
        let machine = text(&data.config["environment"], "label").unwrap_or(copy::PROJECT);
        let mut section = SettingsSection::new("projects-repositories", copy::REPOSITORIES).child(
            SettingsRow::new("projects-root-row", machine.to_owned())
                .description(project.root.clone())
                .control(add),
        );
        if project.folders.is_empty() {
            return section.child(
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(Theme::installed(cx).colors.muted_foreground)
                    .child(copy::NO_FOLDERS),
            );
        }
        for (name, path) in &project.folders {
            let (id, untrack) = (project.id.clone(), path.clone());
            let remove = Button::new(format!("projects-remove-folder-{path}"))
                .label(copy::REMOVE)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .disabled(disabled)
                .aria_label(copy::REMOVE_FROM_PROJECT.replace("{name}", name))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let fields = json!({ "untrackFolders": [untrack] });
                    this.update(&id, fields, copy::FAILED_REMOVE_FOLDER, cx);
                }));
            section = section.child(
                SettingsRow::new(format!("projects-folder-{path}"), name.clone())
                    .description(super::tracked_folder_display_path(path, &project.root))
                    .control(remove),
            );
        }
        section
    }

    fn danger(&self, data: &Data, project: &Project, cx: &mut Context<Self>) -> SettingsSection {
        let threads = super::thread_count(data.threads.iter(), &project.id);
        let environment = text(&data.config["environment"], "label").unwrap_or_default();
        let (title, description) = super::removal_question(project, environment, threads);
        let question = Question {
            title: title.into(),
            description: description.into(),
            confirm: copy::REMOVE_PROJECT.into(),
            destructive: true,
        };
        let id = project.id.clone();
        let screen = cx.weak_entity();
        let remove = Button::new("projects-remove")
            .label(copy::REMOVE_PROJECT)
            .variant(ButtonVariant::DestructiveOutline)
            .size(ButtonSize::Sm)
            .disabled(!self.can_change(cx))
            .on_click(move |_, window, cx| {
                let (screen, id) = (screen.clone(), id.clone());
                ask(window, cx, question.clone(), move |_, cx| {
                    let _ = screen.update(cx, |this, cx| {
                        this.selected = None;
                        this.send(super::delete_request(&id), copy::FAILED_REMOVE, cx);
                    });
                });
            });
        SettingsSection::new("projects-danger", copy::DANGER).child(
            SettingsRow::new("projects-remove-row", copy::REMOVE_PROJECT)
                .description(copy::REMOVE_DESCRIPTION)
                .control(remove),
        )
    }

    /// Takes over what the dialog holds; `false` while it cannot be used.
    fn confirm(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(data) = self.data(cx) else {
            return false;
        };
        let (Some(project), Some(open)) = (self.chosen(&data), self.open.clone()) else {
            return false;
        };
        match open {
            Open::Folder => {
                let path = self.form.value("folder-path", cx).trim().to_owned();
                if path.is_empty() {
                    return false;
                }
                let name = path.trim_end_matches(['/', '\\']);
                let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
                let fields = json!({ "trackFolders": [{ "name": name, "path": path }] });
                self.update(&project.id, fields, copy::FAILED_ADD_FOLDER, cx);
            }
            Open::Icon { kind, color } => {
                let icon = match kind {
                    IconKind::Emoji => {
                        let emoji = self.form.value("icon-emoji", cx).trim().to_owned();
                        if emoji.is_empty() {
                            return false;
                        }
                        json!({ "kind": "emoji", "emoji": emoji })
                    }
                    IconKind::Monogram => {
                        let letters = self.form.value("icon-letters", cx).trim().to_owned();
                        if !super::is_monogram(&letters) {
                            return false;
                        }
                        json!({ "kind": "monogram", "text": letters, "color": color })
                    }
                };
                let fields = json!({ "faviconPath": null, "projectIcon": icon });
                self.update(&project.id, fields, copy::FAILED_ICON, cx);
            }
        }
        self.open = None;
        cx.notify();
        true
    }

    fn dialog(&mut self, open: Open, window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.open = None;
                cx.notify();
            }
        });
        let submit = |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
            this.confirm(cx);
        };
        let mut body = div().px_6().pb_4().flex().flex_col().gap_3();
        let (title, description, confirm) = match &open {
            Open::Folder => {
                let field = TextField::new("", copy::FOLDER_PLACEHOLDER);
                let input = self.form.draft("folder-path", field, window, cx, submit);
                body = body.child(labelled(copy::FOLDER_PATH, "projects-folder", input));
                (copy::ADD_FOLDER, copy::TRACK_DESCRIPTION, copy::ADD_FOLDER)
            }
            Open::Icon { kind, color } => {
                let kinds = Choice::new(
                    "projects-icon-kind",
                    if *kind == IconKind::Emoji {
                        "emoji"
                    } else {
                        "monogram"
                    },
                )
                .options([("emoji", copy::EMOJI), ("monogram", copy::MONOGRAM)])
                .aria_label(copy::ICON_TYPE)
                .on_pick(cx.listener(|this, value: &SharedString, _, cx| {
                    if let Some(Open::Icon { kind, .. }) = &mut this.open {
                        *kind = if value.as_ref() == "emoji" {
                            IconKind::Emoji
                        } else {
                            IconKind::Monogram
                        };
                        cx.notify();
                    }
                }));
                body = body.child(div().flex().child(kinds));
                if *kind == IconKind::Emoji {
                    let field = TextField::new("", copy::EMOJI_PLACEHOLDER);
                    let input = self.form.draft("icon-emoji", field, window, cx, submit);
                    body = body.child(labelled(copy::CUSTOM_EMOJI, "projects-emoji", input));
                } else {
                    let field = TextField::new("", "");
                    let input = self.form.draft("icon-letters", field, window, cx, submit);
                    let colors = Choice::new("projects-icon-color", color.clone())
                        .options(super::ICON_COLORS.map(|color| (color, color)))
                        .aria_label(copy::COLOR)
                        .on_pick(cx.listener(|this, value: &SharedString, _, cx| {
                            if let Some(Open::Icon { color, .. }) = &mut this.open {
                                *color = value.to_string();
                                cx.notify();
                            }
                        }));
                    body = body
                        .child(labelled(copy::LETTERS, "projects-letters", input))
                        .child(div().text_xs().child(copy::LETTERS_HELP))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .child(copy::COLOR)
                                .child(colors),
                        );
                }
                (copy::CHOOSE_PROJECT_ICON, copy::ICON_KINDS, copy::SAVE_ICON)
            }
        };
        let cancel = Button::new("projects-dialog-cancel")
            .label(copy::CANCEL)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.open = None;
                cx.notify();
            }));
        let confirm = Button::new("projects-dialog-confirm")
            .label(confirm)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.confirm(cx);
            }));
        Dialog::new("projects-dialog")
            .open(true)
            .title(title)
            .description(description)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(cancel)
                    .child(confirm),
            )
    }
}

fn labelled(
    label: &'static str,
    id: &'static str,
    input: Entity<gpui_kit::component::input::InputState>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(div().text_xs().child(label))
        .child(
            InputField::new(id, input)
                .size(InputSize::Sm)
                .aria_label(label),
        )
}

impl Render for ProjectsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let mut page = SettingsPageContainer::new("settings-projects-page");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let data = self.data(cx);
        let shown = data.as_ref().and_then(|data| self.chosen(data));
        match (data, shown) {
            (Some(data), Some(project)) => {
                page = page
                    .child(self.picker(&data, &project, window, cx))
                    .child(self.overview(&project, window, cx))
                    .child(self.new_threads(&data, &project, window, cx))
                    .child(self.actions(&project, cx))
                    .child(self.repositories(&data, &project, cx));
                if let Some(layout) = self.worktree_layout(&project.id, project.is_scratch, cx) {
                    page = page.child(layout);
                }
                page = page.child(self.danger(&data, &project, cx));
            }
            (data, _) => {
                let state = ServerState::read(cx);
                page = match (data, state.notice()) {
                    (None, Some(notice)) => page.child(notice),
                    (data, _) => page.child(
                        SettingsSection::new("projects-notice", copy::PROJECT)
                            .variant(SettingsSectionVariant::Plain)
                            .hide_title(true)
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.colors.muted_foreground)
                                    .child(if data.is_some() {
                                        copy::ADD_PROJECT
                                    } else {
                                        "Loading…"
                                    }),
                            ),
                    ),
                };
            }
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-projects")
                .size_full()
                .overflow_y_scroll()
                .bg(theme.colors.background)
                .text_color(theme.colors.foreground)
                .child(page),
        );
        if let Some(open) = self.open.clone() {
            root = root.child(self.dialog(open, window, cx));
        }
        root
    }
}
