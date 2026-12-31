//! The Local models page, built from the shared settings controls.

use gpui_kit::component::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::*;

use super::{
    DraftIssues, InferenceModel, InferenceServer, InferenceServerDraft, LocalEngine,
    OnEngineAction, OnMutation, ScreenState, copy, fallback_description, status_label,
};
use crate::theme::Theme;
use crate::ui::{
    AlertDialog, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog,
    InputField, InputSize, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, Switch,
};

/// The fields of the server dialog.
#[derive(Clone)]
struct ServerForm {
    base_url: Entity<InputState>,
    name: Entity<InputState>,
    concurrency: Entity<InputState>,
    fallback: String,
    /// What the edited server has that the dialog does not show.
    draft: InferenceServerDraft,
    issues: DraftIssues,
}

#[derive(Clone)]
enum Open {
    Server(ServerForm),
    Models(String),
    Remove(String),
}

pub struct InferenceScreen {
    theme: Theme,
    model: InferenceModel,
    on_mutation: OnMutation,
    on_engine_action: OnEngineAction,
    open: Option<Open>,
}

impl InferenceScreen {
    pub fn new(
        theme: Theme,
        model: InferenceModel,
        on_mutation: OnMutation,
        on_engine_action: OnEngineAction,
    ) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            on_engine_action,
            open: None,
        }
    }

    pub fn model(&self) -> &InferenceModel {
        &self.model
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                on_click(this, window, cx);
                cx.notify();
            }))
    }

    fn close(&mut self) {
        self.open = None;
        self.model.dialog_open = false;
        self.model.editing_server = None;
    }

    fn open_server(
        &mut self,
        server: Option<InferenceServer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = server.as_ref().map(draft_of).unwrap_or_default();
        let mut field = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let form = ServerForm {
            base_url: field(draft.base_url.clone(), copy::URL_PLACEHOLDER, cx),
            name: field(draft.name.clone(), copy::NAME_DEFAULT, cx),
            concurrency: field(draft.max_concurrency.clone(), copy::SERVER_DEFAULT, cx),
            fallback: draft.fallback_server_id.clone(),
            draft,
            issues: DraftIssues::default(),
        };
        self.model.dialog_open = true;
        self.model.editing_server = server.map(|server| server.id);
        self.open = Some(Open::Server(form));
    }

    fn save_server(&mut self, cx: &mut Context<Self>) {
        let Some(Open::Server(form)) = &mut self.open else {
            return;
        };
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let draft = InferenceServerDraft {
            base_url: text(&form.base_url),
            name: text(&form.name),
            max_concurrency: text(&form.concurrency),
            fallback_server_id: form.fallback.clone(),
            ..form.draft.clone()
        };
        match self.model.save_server(&draft, &self.on_mutation) {
            Ok(()) => self.close(),
            Err(issues) => form.issues = issues,
        }
    }

    fn engine_controls(&self, engine: &LocalEngine, cx: &mut Context<Self>) -> Div {
        let mut controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_1();
        let actions = self.model.engine_actions(engine);
        let act = |action: &'static str,
                   label: &'static str,
                   variant: ButtonVariant,
                   cx: &mut Context<Self>| {
            let kind = engine.kind.clone();
            self.button(
                SharedString::from(format!("engine-{}-{action}", engine.kind)),
                label,
                variant,
                move |this, _, _| (this.on_engine_action)(&kind, action),
                cx,
            )
        };
        if actions.contains(&"restart") {
            controls = controls
                .child(act("restart", copy::RESTART, ButtonVariant::Outline, cx))
                .child(act("stop", copy::STOP, ButtonVariant::Outline, cx));
        }
        if actions.contains(&"start") {
            controls = controls.child(act("start", copy::START, ButtonVariant::Default, cx));
        }
        let kind = engine.kind.clone();
        controls = controls.child(self.button(
            SharedString::from(format!("engine-{}-models", engine.kind)),
            format!("{} ({})", copy::MODELS, engine.models.len()),
            ButtonVariant::GhostMuted,
            move |this, _, _| this.open = Some(Open::Models(kind.clone())),
            cx,
        ));
        for (action, label) in [
            ("options", copy::OPTIONS),
            ("update", copy::UPDATE),
            ("logs", copy::LOGS),
        ] {
            if actions.contains(&action) {
                controls = controls.child(act(action, label, ButtonVariant::GhostMuted, cx));
            }
        }
        controls
    }

    fn engines(&self, cx: &mut Context<Self>) -> SettingsSection {
        let mut section = SettingsSection::new("inference-engines", copy::LOCAL_MODEL_ENGINES);
        if self.model.engines.is_empty() {
            return section.child(
                SettingsRow::new(
                    "inference-no-engines",
                    if self.model.loading {
                        copy::SCANNING_ENGINES
                    } else {
                        copy::NO_ENGINE_DATA
                    },
                )
                .description(copy::ENGINE_SCAN_HINT),
            );
        }
        for engine in sorted_engines(&self.model.engines) {
            let badge = |name: &str, words: String, variant| {
                Badge::new(
                    SharedString::from(format!("engine-{}-{name}", engine.kind)),
                    words,
                )
                .variant(variant)
            };
            let (words, variant) = if engine.running {
                (copy::RUNNING, BadgeVariant::Success)
            } else if engine.installed {
                (copy::INSTALLED, BadgeVariant::Outline)
            } else {
                (copy::NOT_INSTALLED, BadgeVariant::Secondary)
            };
            let mut badges = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(badge("state", words.to_owned(), variant));
            if let Some(version) = &engine.version {
                badges = badges.child(badge(
                    "version",
                    format!("v{version}"),
                    BadgeVariant::Outline,
                ));
            }
            if engine.gateway_linked {
                badges = badges.child(badge(
                    "gateway",
                    copy::GATEWAY_LINKED.to_owned(),
                    BadgeVariant::Secondary,
                ));
            }
            let mut row = SettingsRow::new(
                format!("engine-{}", engine.kind),
                engine.display_name.clone(),
            )
            .title_suffix(badges);
            if !engine.installed {
                if let Some(hint) = &engine.install_hint {
                    row = row.description(copy::INSTALL_HINT.replace("{hint}", hint));
                }
            } else {
                row = row.control(self.engine_controls(engine, cx));
            }
            if let Some(error) = &engine.last_error {
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.error)
                        .child(error.clone()),
                );
            }
            section = section.child(row);
        }
        section
    }

    fn server(&self, server: &InferenceServer, cx: &mut Context<Self>) -> SettingsRow {
        let name = self.model.display_name(server);
        let snapshot = self.model.snapshot(&server.id).filter(|_| server.enabled);
        let badge = |words: &'static str, variant| {
            Badge::new(
                SharedString::from(format!("server-{}-status", server.id)),
                words,
            )
            .variant(variant)
        };
        let mut row = SettingsRow::new(format!("server-{}", server.id), name.clone());
        if !server.enabled {
            row = row.title_suffix(badge(copy::DISABLED, BadgeVariant::Outline));
        } else if let Some(snapshot) = snapshot {
            let variant = match snapshot.status.as_str() {
                "ready" => BadgeVariant::Success,
                "unreachable" => BadgeVariant::Warning,
                "error" => BadgeVariant::Error,
                _ => BadgeVariant::Outline,
            };
            row = row.title_suffix(badge(status_label(&snapshot.status), variant));
        }
        let mut details = vec![server.base_url.clone()];
        details.extend(fallback_description(server, &self.model.servers));
        row = row.description(details.join(" · "));
        if server.enabled {
            row = row.status(server_status(snapshot));
        }
        if self.model.read_only() {
            return row;
        }
        let id = server.id.clone();
        let enabled = Switch::new(SharedString::from(format!("server-{id}-enabled")))
            .checked(server.enabled)
            .aria_label(copy::USE_SERVER.replace("{name}", &name))
            .on_change(cx.listener(move |this, on: &bool, _: &mut Window, cx| {
                this.model.set_server_enabled(&id, *on, &this.on_mutation);
                cx.notify();
            }));
        let mut controls = div().flex().items_center().gap_1().child(enabled);
        let edit_label = if snapshot
            .is_some_and(|snapshot| matches!(snapshot.status.as_str(), "unreachable" | "error"))
        {
            copy::CHANGE_ADDRESS
        } else {
            copy::EDIT
        };
        let edited = server.clone();
        controls = controls.child(self.button(
            SharedString::from(format!("server-{}-edit", server.id)),
            edit_label,
            ButtonVariant::Ghost,
            move |this, window, cx| this.open_server(Some(edited.clone()), window, cx),
            cx,
        ));
        let removed = server.id.clone();
        controls = controls.child(self.button(
            SharedString::from(format!("server-{}-remove", server.id)),
            copy::REMOVE,
            ButtonVariant::Ghost,
            move |this, _, _| this.open = Some(Open::Remove(removed.clone())),
            cx,
        ));
        row.control(controls)
    }

    fn servers(&self, cx: &mut Context<Self>) -> SettingsSection {
        let mut section = SettingsSection::new("inference-servers", copy::INFERENCE_SERVERS);
        if !self.model.read_only() {
            let mut actions = div().flex().items_center().gap_1();
            if self.model.can_refresh && !self.model.servers.is_empty() {
                let label = if self.model.refreshing {
                    copy::CHECKING
                } else {
                    copy::REFRESH
                };
                actions = actions.child(
                    self.button(
                        "inference-refresh",
                        label,
                        ButtonVariant::GhostMuted,
                        |this, _, _| this.model.refreshing = true,
                        cx,
                    )
                    .disabled(self.model.refreshing),
                );
            }
            actions = actions.child(
                self.button(
                    "inference-add",
                    copy::ADD_SERVER,
                    ButtonVariant::Outline,
                    |this, window, cx| this.open_server(None, window, cx),
                    cx,
                )
                .icon(IconName::Plus),
            );
            section = section.header_action(actions);
        }
        if self.model.project_scoped {
            section = section.child(
                div()
                    .px_4()
                    .pt_3()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::PROJECT_SCOPED),
            );
        }
        if self.model.servers.is_empty() {
            return section.child(
                SettingsRow::new("inference-no-servers", copy::NO_MODEL_SERVERS)
                    .description(copy::EMPTY_STATE),
            );
        }
        for server in &self.model.servers {
            section = section.child(self.server(server, cx));
        }
        section
    }

    fn server_dialog(&self, form: ServerForm, cx: &mut Context<Self>) -> AnyElement {
        let editing = self.model.editing_server.as_deref();
        let title = self
            .model
            .servers
            .iter()
            .find(|server| Some(server.id.as_str()) == editing)
            .map(|server| copy::EDIT_NAME.replace("{name}", &self.model.display_name(server)))
            .unwrap_or_else(|| copy::ADD_INFERENCE_SERVER.to_owned());
        let field = |id: &'static str,
                     label: &'static str,
                     input: &Entity<InputState>,
                     issue: &Option<String>| {
            let mut column = div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_xs().child(label));
            column = column.child(
                InputField::new(id, input.clone())
                    .size(InputSize::Sm)
                    .invalid(issue.is_some())
                    .aria_label(label),
            );
            if let Some(issue) = issue {
                column = column.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.error)
                        .child(issue.clone()),
                );
            }
            column
        };
        let others = self
            .model
            .servers
            .iter()
            .filter(|server| Some(server.id.as_str()) != editing)
            .map(|server| (server.id.clone(), self.model.display_name(server)));
        let fallback = Choice::new("inference-fallback", form.fallback.clone())
            .options(std::iter::once((String::new(), copy::NONE.to_owned())).chain(others))
            .aria_label(copy::FALLBACK_SERVER)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    if let Some(Open::Server(form)) = &mut this.open {
                        form.fallback = value.to_string();
                        cx.notify();
                    }
                }),
            );
        let mut body = div()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(field(
                "inference-url",
                copy::BASE_URL,
                &form.base_url,
                &form.issues.base_url,
            ))
            .child(field(
                "inference-name",
                copy::NAME_OPTIONAL,
                &form.name,
                &form.issues.name,
            ))
            .child(field(
                "inference-concurrency",
                copy::MAX_CONCURRENCY,
                &form.concurrency,
                &form.issues.max_concurrency,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1p5()
                    .child(div().text_xs().child(copy::FALLBACK_SERVER))
                    .child(fallback),
            );
        if let Some(issue) = &form.issues.fallback_server_id {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.error)
                    .child(issue.clone()),
            );
        }
        let cancel = self.button(
            "inference-dialog-cancel",
            copy::CANCEL,
            ButtonVariant::Outline,
            |this, _, _| this.close(),
            cx,
        );
        let save = self.button(
            "inference-dialog-save",
            if editing.is_some() {
                copy::SAVE_CHANGES
            } else {
                copy::ADD_SERVER
            },
            ButtonVariant::Default,
            |this, _, cx| this.save_server(cx),
            cx,
        );
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.close();
                cx.notify();
            }
        });
        Dialog::new("inference-server-dialog")
            .open(true)
            .title(title)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(div().flex().justify_end().gap_2().child(cancel).child(save))
            .into_any_element()
    }

    fn models_dialog(&self, kind: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let engine = self
            .model
            .engines
            .iter()
            .find(|engine| engine.kind == kind)?;
        let mut body = div().px_6().pb_4().flex().flex_col().gap_2().text_xs();
        if engine.models.is_empty() {
            body = body.child(format!(
                "{} {}.",
                copy::NO_MODELS_FOUND,
                engine.display_name
            ));
        }
        for model in &engine.models {
            let mut line = div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(model.id.clone());
            if model.loaded {
                line = line.child(
                    Badge::new(
                        SharedString::from(format!("loaded-{}", model.id)),
                        copy::LOADED,
                    )
                    .variant(BadgeVariant::Success),
                );
            }
            body = body.child(line);
        }
        let done = self.button(
            "inference-models-close",
            copy::CLOSE,
            ButtonVariant::Default,
            |this, _, _| this.close(),
            cx,
        );
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.close();
                cx.notify();
            }
        });
        Some(
            Dialog::new("inference-models-dialog")
                .open(true)
                .title(format!("{} {}", engine.display_name, copy::MODELS))
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(div().flex().justify_end().child(done))
                .into_any_element(),
        )
    }

    fn remove_dialog(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let server = self.model.servers.iter().find(|server| server.id == id)?;
        let title = copy::REMOVE_TITLE.replace("{label}", &self.model.display_name(server));
        let removed = id.to_owned();
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.close();
                cx.notify();
            }
        });
        let confirm = cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
            this.model.remove_server(&removed, &this.on_mutation);
            this.close();
            cx.notify();
        });
        Some(
            AlertDialog::new("inference-remove-dialog")
                .open(true)
                .title(title)
                .description(copy::REMOVE_DESCRIPTION)
                .cancel_label(copy::CANCEL)
                .confirm_label(copy::REMOVE_SERVER)
                .destructive(true)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .on_confirm(confirm)
                .into_any_element(),
        )
    }

    fn notice(&self, title: String, description: Option<&'static str>) -> SettingsSection {
        let mut row = SettingsRow::new("inference-notice-row", title);
        if let Some(description) = description {
            row = row.description(description);
        }
        SettingsSection::new("inference-notice", copy::INFERENCE_SERVERS).child(row)
    }
}

fn draft_of(server: &InferenceServer) -> InferenceServerDraft {
    InferenceServerDraft {
        name: server.display_name.clone().unwrap_or_default(),
        base_url: server.base_url.clone(),
        enabled: server.enabled,
        max_concurrency: server
            .max_concurrency
            .map(|value| value.to_string())
            .unwrap_or_default(),
        fallback_server_id: server.fallback_server_id.clone().unwrap_or_default(),
        thinking_levels: server.thinking_levels.clone(),
    }
}

/// Running engines first, then installed ones, as the web app orders them.
pub(super) fn sorted_engines(engines: &[LocalEngine]) -> Vec<&LocalEngine> {
    let mut sorted: Vec<&LocalEngine> = engines.iter().collect();
    sorted.sort_by_key(|engine| (!engine.running, !engine.installed));
    sorted
}

fn server_status(snapshot: Option<&super::ServerSnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return copy::NOT_CHECKED.to_owned();
    };
    let mut lines: Vec<String> = snapshot.message.iter().cloned().collect();
    for model in &snapshot.models {
        lines.push(match model.context_window {
            Some(window) => format!("{} · {}K ctx", model.id, window / 1024),
            None => model.id.clone(),
        });
    }
    if snapshot.models.is_empty() && snapshot.status == "ready" {
        lines.push(copy::NO_MODELS_REPORTED.to_owned());
    }
    lines.join("\n")
}

impl Render for InferenceScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = SettingsPageContainer::new("settings-inference-page");
        match self.model.page_state() {
            ScreenState::Loading => {
                page = page.child(
                    SettingsSection::new("inference-loading", copy::LOCAL_MODEL_ENGINES)
                        .variant(SettingsSectionVariant::Plain)
                        .hide_title(true)
                        .child(
                            div()
                                .text_sm()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(copy::SCANNING_ENGINES),
                        ),
                );
            }
            ScreenState::Disconnected => {
                page = page.child(self.notice(
                    copy::NO_ENVIRONMENT.to_owned(),
                    Some(copy::NO_ENVIRONMENT_DESCRIPTION),
                ));
            }
            ScreenState::LacksInference => {
                let title = format!(
                    "{} {}",
                    self.model.environment_label,
                    copy::WITHOUT_INFERENCE
                );
                page = page.child(self.notice(title, None));
            }
            ScreenState::Empty | ScreenState::Ready => {
                if let Some(notice) = &self.model.notice {
                    page = page.child(
                        div()
                            .text_xs()
                            .text_color(self.theme.colors.error)
                            .child(notice.clone()),
                    );
                }
                page = page.child(self.engines(cx)).child(self.servers(cx));
            }
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-inference")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        let dialog = match self.open.clone() {
            Some(Open::Server(form)) => Some(self.server_dialog(form, cx)),
            Some(Open::Models(kind)) => self.models_dialog(&kind, cx),
            Some(Open::Remove(id)) => self.remove_dialog(&id, cx),
            None => None,
        };
        if let Some(dialog) = dialog {
            root = root.child(dialog);
        }
        root
    }
}
