//! The Agent profiles page, built from the shared settings controls.

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::*;
use serde_json::json;

use super::super::connected::Notice;
use super::{
    AGENT_PROFILE_DESCRIPTION_MAX_LENGTH, AGENT_PROFILE_ICON_MAX_LENGTH,
    AGENT_PROFILE_NAME_MAX_LENGTH, AccessState, AgentProfile, AgentProfileAction,
    AgentProfileIssue, AgentProfilesModel, EnvironmentLoad, EnvironmentProfiles,
    INTERACTION_MODE_OPTIONS, OnAction, RUNTIME_MODE_OPTIONS, agent_profile_draft_problem, copy,
    fits, interaction_mode_label, issue_reason_label, runtime_mode_label, server,
    split_agent_profiles,
};
use crate::data::StreamWatch;
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{
    ActionMenu, AlertDialog, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice,
    Dialog, InputField, InputSize, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, TextareaField,
};

use super::{AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH, AGENT_PROFILE_MAX_COUNT};

/// The text fields of the profile editor.
#[derive(Clone)]
struct Editor {
    icon: Entity<InputState>,
    name: Entity<InputState>,
    description: Entity<InputState>,
    instructions: Entity<TextareaState>,
}

pub struct AgentProfilesScreen {
    theme: Theme,
    model: AgentProfilesModel,
    on_action: OnAction,
    editor: Option<Editor>,
    alert: Option<Notice>,
    live: Option<Following>,
}

/// The subscription of a connected screen.
struct Following {
    watch: Option<StreamWatch>,
    asked: bool,
    _changes: Subscription,
}

impl AgentProfilesScreen {
    pub fn new(theme: Theme, model: AgentProfilesModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
            editor: None,
            alert: None,
            live: None,
        }
    }

    /// The screen on the active server.
    pub fn live(theme: Theme, cx: &mut Context<Self>) -> Self {
        let (state, label, can_manage) = server(cx);
        let model = AgentProfilesModel::from_server(&state, &label, can_manage, None, None);
        let mut screen = Self::new(theme, model, std::sync::Arc::new(|_| {}));
        screen.live = Some(Following {
            watch: None,
            asked: false,
            _changes: cx.observe_global::<Live>(|this: &mut Self, cx| this.follow(cx)),
        });
        screen.follow(cx);
        screen
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let (state, label, can_manage) = server(cx);
        let Some(live) = &mut self.live else {
            return;
        };
        if state != super::ServerState::Ready {
            live.watch = None;
            live.asked = false;
        } else if !live.asked {
            live.asked = true;
            live::run(
                cx,
                |data| async move { data.watch_agent_profiles(None).await },
                |this: &mut Self, watch, cx| {
                    if let Some(live) = &mut this.live {
                        match watch {
                            Ok(watch) => live.watch = Some(watch),
                            Err(error) => {
                                this.alert = Some(Notice::error(copy::COULD_NOT_LOAD, error));
                            }
                        }
                    }
                    cx.notify();
                },
            );
        }
        let watch = self.live.as_ref().and_then(|live| live.watch.as_ref());
        let latest = watch.and_then(StreamWatch::latest);
        let error = watch.and_then(StreamWatch::error);
        let server =
            AgentProfilesModel::from_server(&state, &label, can_manage, latest.as_ref(), error);
        if self.model.follow(server) {
            cx.notify();
        }
    }

    /// Runs a change of the model and sends what it asked for.
    fn act(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut AgentProfilesModel, &OnAction),
    ) {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = std::sync::Arc::clone(&asked);
        let collect: OnAction = std::sync::Arc::new(move |action| {
            if let Ok(mut held) = sink.lock() {
                held.push(action);
            }
        });
        change(&mut self.model, &collect);
        let actions = asked
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default();
        for action in actions {
            (self.on_action)(action.clone());
            if self.live.is_some() {
                self.send(action, cx);
            }
        }
        cx.notify();
    }

    fn send(&mut self, action: AgentProfileAction, cx: &mut Context<Self>) {
        let (method, input) = match action {
            AgentProfileAction::Create { fields, .. } => {
                ("agentProfiles.create", fields.to_input())
            }
            AgentProfileAction::Update {
                id,
                expected_revision,
                fields,
                ..
            } => {
                let mut input = fields.to_input();
                input["id"] = json!(id);
                input["expectedRevision"] = json!(expected_revision);
                ("agentProfiles.update", input)
            }
            AgentProfileAction::SetArchived { id, archived, .. } => {
                let title = if archived {
                    copy::COULD_NOT_ARCHIVE
                } else {
                    copy::COULD_NOT_RESTORE
                };
                let input = json!({ "id": id, "archived": archived });
                return self.change("agentProfiles.setArchived", input, id, title, cx);
            }
            AgentProfileAction::Delete { id, .. } => {
                let input = json!({ "id": id });
                return self.change(
                    "agentProfiles.delete",
                    input,
                    id,
                    copy::COULD_NOT_DELETE,
                    cx,
                );
            }
            _ => return,
        };
        live::call(cx, method, input, |this: &mut Self, answer, cx| {
            this.model
                .finish_save(answer.map(|_| ()).map_err(|error| error.to_string()));
            cx.notify();
        });
    }

    /// A change of one profile from its row.
    fn change(
        &mut self,
        method: &'static str,
        input: serde_json::Value,
        id: String,
        title: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.alert = None;
        live::call(cx, method, input, move |this: &mut Self, answer, cx| {
            this.model.clear_archive_result(&id);
            if let Err(error) = answer {
                this.alert = Some(Notice::error(title, error));
            }
            cx.notify();
        });
    }

    pub fn model(&self) -> &AgentProfilesModel {
        &self.model
    }

    /// The fields are made when the editor first draws, so a model opened elsewhere gets them too.
    fn editor_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Editor {
        if let Some(editor) = &self.editor {
            return editor.clone();
        }
        let draft = self.model.draft.clone();
        let mut line = |value: String,
                        placeholder: &'static str,
                        max_length: usize,
                        cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
                    .validate(move |text, _| fits(text, max_length))
            })
        };
        let icon = line(draft.icon, "🤖", AGENT_PROFILE_ICON_MAX_LENGTH, cx);
        let name = line(
            draft.name,
            copy::NAME_PLACEHOLDER,
            AGENT_PROFILE_NAME_MAX_LENGTH,
            cx,
        );
        let description = line(
            draft.description,
            "",
            AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
            cx,
        );
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(copy::INSTRUCTIONS_PLACEHOLDER)
                .default_value(draft.instructions)
        });
        let editor = Editor {
            icon,
            name,
            description,
            instructions,
        };
        self.editor = Some(editor.clone());
        editor
    }

    fn open(
        &mut self,
        environment_id: &str,
        profile: Option<&AgentProfile>,
        cx: &mut Context<Self>,
    ) {
        self.editor = None;
        self.act(cx, |model, on_action| {
            model.open_editor(environment_id, profile, on_action);
        });
    }

    fn new_button(
        &self,
        id: impl Into<SharedString>,
        environment_id: String,
        variant: ButtonVariant,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(copy::NEW_PROFILE)
            .icon(IconName::Plus)
            .variant(variant)
            .size(ButtonSize::Xs)
            .disabled(!enabled)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.open(&environment_id, None, cx);
                }),
            )
    }

    fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .px_4()
            .py_2()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(text.into())
    }

    fn profile(
        &self,
        environment_id: &str,
        profile: &AgentProfile,
        can_manage: bool,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let archived = profile.archived_at.is_some();
        let title = match &profile.icon {
            Some(icon) => format!("{icon} {}", profile.name),
            None => profile.name.clone(),
        };
        let mut row = SettingsRow::new(
            format!("agent-profile-{environment_id}-{}", profile.id),
            title,
        );
        if archived {
            row = row.title_suffix(
                Badge::new(
                    SharedString::from(format!("agent-profile-archived-{}", profile.id)),
                    copy::ARCHIVED,
                )
                .variant(BadgeVariant::Outline),
            );
        }
        if let Some(description) = &profile.description {
            row = row.description(description.clone());
        }
        let status = status_words(profile);
        if !status.is_empty() {
            row = row.status(status);
        }

        let mut menu = ActionMenu::new(
            format!("agent-profile-menu-{environment_id}-{}", profile.id),
            copy::ACTIONS_FOR.replace("{name}", &profile.name),
        )
        .disabled(!can_manage || self.model.action_busy(&profile.id));
        let screen = cx.entity();
        if !profile.instructions_visible {
            menu = menu.disabled_item(copy::EDIT);
        } else {
            let (screen, environment_id, profile) =
                (screen.clone(), environment_id.to_owned(), profile.clone());
            menu = menu.item(copy::EDIT, move |_, cx| {
                screen.update(cx, |this, cx| {
                    this.open(&environment_id, Some(&profile), cx);
                });
            });
        }
        {
            let (screen, environment_id, profile) =
                (screen.clone(), environment_id.to_owned(), profile.clone());
            let label = if archived {
                copy::RESTORE
            } else {
                copy::ARCHIVE
            };
            menu = menu.item(label, move |_, cx| {
                screen.update(cx, |this, cx| {
                    this.act(cx, |model, on_action| {
                        model.set_archived(&environment_id, &profile, !archived, on_action);
                    });
                });
            });
        }
        if archived {
            let (environment_id, profile) = (environment_id.to_owned(), profile.clone());
            menu = menu.item(copy::DELETE, move |_, cx| {
                screen.update(cx, |this, cx| {
                    this.act(cx, |model, on_action| {
                        model.request_delete(
                            &environment_id,
                            &profile.id,
                            &profile.name,
                            false,
                            on_action,
                        );
                    });
                });
            });
        }
        row.control(menu)
    }

    fn issue(
        &self,
        environment_id: &str,
        issue: &AgentProfileIssue,
        can_manage: bool,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let (environment, id) = (environment_id.to_owned(), issue.id.clone());
        let delete = Button::new(SharedString::from(format!(
            "agent-profile-issue-{environment_id}-{}",
            issue.id
        )))
        .label(copy::DELETE)
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Sm)
        .disabled(!can_manage || self.model.action_busy(&issue.id))
        .on_click(
            cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                this.act(cx, |model, on_action| {
                    model.request_delete(&environment, &id, &id, true, on_action);
                });
            }),
        );
        SettingsRow::new(
            format!("agent-profile-bad-{environment_id}-{}", issue.id),
            issue.id.clone(),
        )
        .control(delete)
        .child(
            div()
                .text_xs()
                .text_color(self.theme.colors.error)
                .child(issue_reason_label(&issue.reason)),
        )
    }

    fn environment(
        &self,
        environment: &EnvironmentProfiles,
        show_title: bool,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let id = environment.environment_id.clone();
        let mut section = SettingsSection::new(
            SharedString::from(format!("agent-profiles-{id}")),
            environment.label.clone(),
        )
        .hide_title(!show_title);
        if !environment.connected {
            return section.child(
                SettingsRow::new("agent-profiles-offline", copy::ENVIRONMENT_DISCONNECTED)
                    .description(copy::RECONNECT_LABEL.replace("{label}", &environment.label)),
            );
        }
        let (directory, profiles, issues) = match &environment.load {
            EnvironmentLoad::Loading => {
                return section.child(SettingsRow::new("agent-profiles-loading", copy::LOADING));
            }
            EnvironmentLoad::Failed(error) => {
                return section.child(
                    SettingsRow::new("agent-profiles-failed", copy::COULD_NOT_LOAD)
                        .description(error.clone()),
                );
            }
            EnvironmentLoad::Loaded {
                directory,
                profiles,
                issues,
            } => (directory, profiles, issues),
        };
        let can_manage = environment.can_manage;
        let (active, archived) = split_agent_profiles(profiles);
        if profiles.is_empty() {
            let new = self.new_button(
                SharedString::from(format!("agent-profiles-first-{id}")),
                id.clone(),
                ButtonVariant::Default,
                can_manage,
                cx,
            );
            section = section.child(
                SettingsRow::new("agent-profiles-none", copy::NO_PROFILES)
                    .description(copy::NO_PROFILES_DESCRIPTION)
                    .control(new),
            );
        }
        for profile in &active {
            section = section.child(self.profile(&id, profile, can_manage, cx));
        }
        if !archived.is_empty() {
            let open = self.model.archived_open.contains(&id);
            let environment_id = id.clone();
            let toggle = Button::new(SharedString::from(format!("agent-profiles-archive-{id}")))
                .label(copy::ARCHIVED_COUNT.replace("{count}", &archived.len().to_string()))
                .icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::Xs)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.act(cx, |model, on_action| {
                            model.toggle_archived(&environment_id, !open, on_action);
                        });
                    }),
                );
            section = section.child(div().flex().px_2().py_1().child(toggle));
            if open {
                for profile in &archived {
                    section = section.child(self.profile(&id, profile, can_manage, cx));
                }
            }
        }
        for issue in issues {
            section = section.child(self.issue(&id, issue, can_manage, cx));
        }
        section
            .child(self.muted(copy::STORED_AS_FILES.replace("{directory}", directory)))
            .child(
                self.muted(
                    copy::FILES_USED
                        .replace("{count}", &(profiles.len() + issues.len()).to_string())
                        .replace("{max}", &AGENT_PROFILE_MAX_COUNT.to_string()),
                ),
            )
    }

    fn editor_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Dialog {
        let fields = self.editor_fields(window, cx);
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let (icon, name, description) = (
            text(&fields.icon),
            text(&fields.name),
            text(&fields.description),
        );
        let instructions = fields.instructions.read(cx).value().to_string();
        self.model.patch_draft(|draft| {
            draft.icon = icon;
            draft.name = name;
            draft.description = description;
            draft.instructions = instructions;
        });
        let draft = self.model.draft.clone();
        let editing = draft.editing.is_some();
        let can_manage = self
            .model
            .editor
            .as_ref()
            .is_some_and(|editor| self.model.can_manage(&editor.environment_id));

        let label = |text: &'static str| div().text_xs().child(text);
        let saving = self.model.saving;
        let field = |id: &'static str, text: &'static str, input: Entity<InputState>| {
            div().flex().flex_col().gap_1p5().child(label(text)).child(
                InputField::new(id, input)
                    .size(InputSize::Sm)
                    .disabled(saving)
                    .aria_label(text),
            )
        };
        let mode = |id: &'static str,
                    title: &'static str,
                    value: &str,
                    options: &[&'static str],
                    words: fn(&str) -> &'static str,
                    runtime: bool,
                    cx: &mut Context<Self>| {
            let choice = Choice::new(id, value.to_owned())
                .options(
                    std::iter::once((String::new(), copy::USE_COMPOSER_CHOICE.to_owned())).chain(
                        options
                            .iter()
                            .map(|value| ((*value).to_owned(), words(value).to_owned())),
                    ),
                )
                .aria_label(title)
                .on_pick(
                    cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                        let value = value.to_string();
                        this.model.patch_draft(|draft| {
                            if runtime {
                                draft.runtime_mode = value;
                            } else {
                                draft.interaction_mode = value;
                            }
                        });
                        cx.notify();
                    }),
                );
            div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1p5()
                .child(label(title))
                .child(choice)
        };
        let runtime = mode(
            "agent-profile-runtime",
            copy::RUNTIME_MODE,
            &draft.runtime_mode,
            &RUNTIME_MODE_OPTIONS,
            runtime_mode_label,
            true,
            cx,
        );
        let interaction = mode(
            "agent-profile-interaction",
            copy::INTERACTION_MODE,
            &draft.interaction_mode,
            &INTERACTION_MODE_OPTIONS,
            interaction_mode_label,
            false,
            cx,
        );
        let mut body = div().px_6().pb_4().flex().flex_col().gap_4();
        if let Some(error) = &self.model.editor_error {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.error)
                    .child(error.clone()),
            );
        }
        let length = draft.instructions.encode_utf16().count();
        let body = body
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(div().w(rems(6.0)).child(field(
                        "agent-profile-icon",
                        copy::ICON,
                        fields.icon.clone(),
                    )))
                    .child(div().flex_1().child(field(
                        "agent-profile-name",
                        copy::NAME,
                        fields.name.clone(),
                    ))),
            )
            .child(field(
                "agent-profile-description",
                copy::DESCRIPTION,
                fields.description.clone(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(label(copy::INSTRUCTIONS))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(self.theme.colors.muted_foreground)
                                    .child(format!(
                                        "{length} / {AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH}"
                                    )),
                            ),
                    )
                    .child(
                        TextareaField::new("agent-profile-instructions", fields.instructions)
                            .invalid(length > AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH)
                            .disabled(saving)
                            .aria_label(copy::INSTRUCTIONS),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(runtime)
                    .child(interaction),
            );
        let cancel = Button::new("agent-profile-cancel")
            .label(copy::CANCEL)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(self.model.saving)
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.act(cx, AgentProfilesModel::close_editor);
            }));
        let save = Button::new("agent-profile-save")
            .label(if editing {
                copy::SAVE_PROFILE
            } else {
                copy::CREATE_PROFILE
            })
            .size(ButtonSize::Sm)
            .disabled(
                self.model.saving || !can_manage || agent_profile_draft_problem(&draft).is_some(),
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.act(cx, AgentProfilesModel::submit);
            }));
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.act(cx, AgentProfilesModel::close_editor);
            }
        });
        Dialog::new("agent-profile-editor")
            .open(true)
            .title(if editing {
                copy::EDIT_PROFILE
            } else {
                copy::NEW_PROFILE_TITLE
            })
            .description(copy::EDITOR_DESCRIPTION)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(div().flex().justify_end().gap_2().child(cancel).child(save))
    }

    fn delete_dialog(&self, name: &str, cx: &mut Context<Self>) -> AlertDialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.act(cx, AgentProfilesModel::cancel_delete);
            }
        });
        let confirm = cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
            this.act(cx, AgentProfilesModel::confirm_delete);
        });
        AlertDialog::new("agent-profile-delete")
            .open(true)
            .title(copy::DELETE_CONFIRM.replace("{name}", name))
            .description(copy::DELETE_IRREVERSIBLE)
            .cancel_label(copy::CANCEL)
            .confirm_label(copy::DELETE)
            .destructive(true)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .on_confirm(confirm)
    }
}

/// The line under a profile: its model, and that its instructions cannot be read here.
pub(super) fn status_words(profile: &AgentProfile) -> String {
    let hidden = (!profile.instructions_visible).then_some(copy::INSTRUCTIONS_HIDDEN);
    profile
        .model_selection
        .as_ref()
        .and_then(|selection| selection["model"].as_str())
        .into_iter()
        .chain(hidden)
        .collect::<Vec<_>>()
        .join(" · ")
}

impl Render for AgentProfilesScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut header = SettingsSection::new("agent-profiles", copy::AGENT_PROFILES)
            .variant(SettingsSectionVariant::Plain);
        let mut sections = Vec::new();
        let problem = match &self.model.access {
            AccessState::Ready => None,
            AccessState::Disconnected => Some(copy::CONNECT_DISCONNECTED.to_owned()),
            AccessState::Checking => Some(copy::CHECKING_ACCESS.to_owned()),
            AccessState::Denied(reason) => Some(reason.clone()),
        };
        if let Some(problem) = problem {
            header = header.child(self.muted(problem));
        } else {
            let first = self
                .model
                .environments
                .iter()
                .find(|environment| environment.connected);
            let id = first
                .map(|environment| environment.environment_id.clone())
                .unwrap_or_default();
            let new = self.new_button(
                "agent-profiles-new",
                id,
                ButtonVariant::GhostMuted,
                self.model.can_create(),
                cx,
            );
            header = header.header_action(new);
            if self.model.environments.is_empty() {
                sections.push(
                    SettingsSection::new("agent-profiles-empty", copy::NO_ENVIRONMENTS)
                        .hide_title(true)
                        .child(
                            SettingsRow::new("agent-profiles-empty-row", copy::NO_ENVIRONMENTS)
                                .description(copy::CONNECT_ENVIRONMENT),
                        ),
                );
            } else {
                header = header.child(self.muted(copy::INSTRUCTIONS_NOTE));
                let show_title = self.model.environments.len() > 1;
                for environment in &self.model.environments {
                    sections.push(self.environment(environment, show_title, cx));
                }
            }
        }
        let mut page = SettingsPageContainer::new("settings-agent-profiles-page");
        if let Some(alert) = &self.alert {
            page = page.child(alert.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.alert = None;
                cx.notify();
            })));
        }
        let waiting = self.live.as_ref().and_then(|_| server(cx).0.notice());
        match waiting {
            Some(notice) => page = page.child(notice),
            None => {
                page = page.child(header);
                for section in sections {
                    page = page.child(section);
                }
            }
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-agent-profiles")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        if self.model.editor.is_some() {
            root = root.child(self.editor_dialog(window, cx));
        } else {
            self.editor = None;
        }
        if let Some(target) = self.model.confirm_delete.clone() {
            root = root.child(self.delete_dialog(&target.name, cx));
        }
        root
    }
}
