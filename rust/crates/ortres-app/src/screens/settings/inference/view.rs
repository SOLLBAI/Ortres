//! The Local models page, built from the shared settings controls.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::connected::{Notice, ServerState, ready_config};
use super::{
    DraftIssues, InferenceModel, InferenceServer, InferenceServerDraft, LocalEngine,
    OnEngineAction, OnMutation, ScreenState, copy, fallback_description, health, secret, setup,
    status_label,
};
use crate::theme::Theme;
use crate::ui::{
    AlertDialog, Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, Dialog,
    InputField, InputSize, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsSectionVariant, Switch,
};

/// The fields of the server dialog.
#[derive(Clone)]
pub(super) struct ServerForm {
    api_key: Entity<InputState>,
    base_url: Entity<InputState>,
    name: Entity<InputState>,
    concurrency: Entity<InputState>,
    fallback: String,
    /// What the edited server has that the dialog does not show.
    draft: InferenceServerDraft,
    issues: DraftIssues,
    /// The secret provider the key is read from; `None` for a typed value.
    pub(super) source: Option<String>,
    pub(super) reference: Entity<InputState>,
    had_reference: bool,
    missing_reference: bool,
    /// What the last check of the reference said.
    pub(super) checked: Option<String>,
}

#[derive(Clone)]
pub(super) enum Open {
    Server(Box<ServerForm>),
    Models(String, Entity<InputState>),
    Remove(String),
    Options(String, Box<OptionsForm>),
    /// The engine and its log lines.
    Logs(String, Vec<String>),
    /// The server and what answers on its host.
    Find(String, Found),
    Setup(Entity<setup::LocalSetup>),
}

#[derive(Clone)]
pub(super) enum Found {
    Searching,
    Failed(String),
    Servers(Vec<Value>),
}

/// The launch options of one engine, one input per field the web has as text.
#[derive(Clone)]
pub(super) struct OptionsForm {
    texts: Vec<(&'static str, &'static str, Entity<InputState>)>,
    cache: String,
    flash_attention: bool,
    auto_register: bool,
}

/// The text options: key, label, and whether the value is a number.
const TEXT_OPTIONS: [(&str, &str, bool); 8] = [
    ("host", copy::HOST, false),
    ("port", copy::PORT, true),
    ("model", copy::DEFAULT_MODEL, false),
    ("contextLength", copy::CONTEXT_LENGTH, true),
    ("gpuLayers", copy::GPU_LAYERS, true),
    ("memoryLimitGb", copy::MEMORY_LIMIT, true),
    ("parallelSlots", copy::PARALLEL_SLOTS, true),
    ("extraArgs", copy::EXTRA_CLI_ARGUMENTS, false),
];

const CACHE_CHOICES: [&str; 5] = ["auto", "f16", "q8_0", "q4_0", "fp8"];

const THINKING_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

pub struct InferenceScreen {
    theme: Theme,
    pub(super) model: InferenceModel,
    pub(super) on_mutation: OnMutation,
    on_engine_action: OnEngineAction,
    pub(super) open: Option<Open>,
    pub(super) live: Option<Subscription>,
    pub(super) listed: bool,
    pub(super) scanning: bool,
    /// The engine or model an action is running for.
    pub(super) busy: Option<String>,
    pub(super) feedback: Option<String>,
    pub(super) alert: Option<Notice>,
    /// The servers' last checks as the server sent them.
    pub(super) snapshots_raw: Vec<Value>,
    pub(super) usage: Option<Value>,
    /// How often the server checks its model servers, in milliseconds.
    pub(super) probe_interval: f64,
    /// The models being sent test images, by server and model.
    pub(super) checking_images: HashSet<(String, String)>,
    /// Why the last check of a model could not finish.
    pub(super) image_notes: HashMap<(String, String), String>,
    /// The API key the dialog saves in place of a typed one.
    pub(super) key_override: Option<Value>,
    setup_events: Option<Subscription>,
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
            live: None,
            listed: false,
            scanning: false,
            busy: None,
            feedback: None,
            alert: None,
            snapshots_raw: Vec::new(),
            usage: None,
            probe_interval: 0.0,
            checking_images: HashSet::new(),
            image_notes: HashMap::new(),
            key_override: None,
            setup_events: None,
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

    fn open_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = self.theme.clone();
        let dialog = cx.new(|cx| setup::LocalSetup::new(theme, window, cx));
        self.setup_events = Some(cx.subscribe(&dialog, |this, _, _: &setup::Closed, cx| {
            this.close();
            cx.notify();
        }));
        self.model.dialog_open = true;
        self.open = Some(Open::Setup(dialog));
    }

    fn open_server(
        &mut self,
        server: Option<InferenceServer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = server.as_ref().map(draft_of).unwrap_or_default();
        let api_key = cx.new(|cx| InputState::new(window, cx).masked(true));
        let stored = server.as_ref().and_then(|server| {
            let config = ready_config(cx)?;
            secret::stored(&config, &server.id)
        });
        let had_reference = stored.is_some();
        let (source, reference) = stored.map_or_else(
            || (None, String::new()),
            |(provider, reference)| (Some(provider), reference),
        );
        let reference = cx.new(|cx| InputState::new(window, cx).default_value(reference));
        let mut field = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let form = ServerForm {
            api_key,
            base_url: field(draft.base_url.clone(), copy::URL_PLACEHOLDER, cx),
            name: field(draft.name.clone(), copy::NAME_DEFAULT, cx),
            concurrency: field(draft.max_concurrency.clone(), copy::SERVER_DEFAULT, cx),
            fallback: draft.fallback_server_id.clone(),
            draft,
            issues: DraftIssues::default(),
            source,
            reference,
            had_reference,
            missing_reference: false,
            checked: None,
        };
        self.model.dialog_open = true;
        self.model.editing_server = server.map(|server| server.id);
        self.open = Some(Open::Server(Box::new(form)));
    }

    fn save_server(&mut self, cx: &mut Context<Self>) {
        let Some(Open::Server(form)) = &mut self.open else {
            return;
        };
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let reference = text(&form.reference);
        form.missing_reference = form.source.is_some() && reference.trim().is_empty();
        if form.missing_reference {
            return;
        }
        let typed = text(&form.api_key);
        self.key_override = secret::key_override(
            form.source.as_deref(),
            &reference,
            &typed,
            form.had_reference,
        );
        let draft = InferenceServerDraft {
            base_url: text(&form.base_url),
            name: text(&form.name),
            max_concurrency: text(&form.concurrency),
            fallback_server_id: form.fallback.clone(),
            api_key: if form.source.is_some() {
                String::new()
            } else {
                typed
            },
            ..form.draft.clone()
        };
        let mut saved = Ok(());
        self.change(cx, |model, on_mutation| {
            saved = model.save_server(&draft, on_mutation);
        });
        match saved {
            Ok(()) => self.close(),
            Err(issues) => {
                if let Some(Open::Server(form)) = &mut self.open {
                    form.issues = issues;
                }
            }
        }
    }

    fn engine_action(
        &mut self,
        kind: &str,
        action: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        (self.on_engine_action)(kind, action);
        match action {
            "options" => self.open_options(kind, window, cx),
            "logs" => {
                let lines = self
                    .model
                    .engines
                    .iter()
                    .find(|engine| engine.kind == kind)
                    .map(|engine| engine.recent_logs.clone())
                    .unwrap_or_default();
                self.open = Some(Open::Logs(kind.to_owned(), lines));
                self.read_logs(kind, cx);
            }
            _ => self.run_engine(kind, action, cx),
        }
    }

    fn open_options(&mut self, kind: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(engine) = self.model.engines.iter().find(|engine| engine.kind == kind) else {
            return;
        };
        let stored = engine.launch_config.clone();
        let texts = TEXT_OPTIONS
            .into_iter()
            .map(|(key, label, _)| {
                let value = match &stored[key] {
                    Value::String(text) => text.clone(),
                    Value::Number(number) => number.to_string(),
                    _ => String::new(),
                };
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
                (key, label, input)
            })
            .collect();
        let form = OptionsForm {
            texts,
            cache: stored["kvCacheQuant"].as_str().unwrap_or("auto").to_owned(),
            flash_attention: stored["flashAttention"] == true,
            auto_register: stored["autoRegister"] != false,
        };
        self.open = Some(Open::Options(kind.to_owned(), Box::new(form)));
    }

    fn save_options(&mut self, cx: &mut Context<Self>) {
        let Some(Open::Options(kind, form)) = self.open.clone() else {
            return;
        };
        let mut config = serde_json::Map::new();
        for (key, _, input) in &form.texts {
            let text = input.read(cx).value().trim().to_owned();
            let number = TEXT_OPTIONS
                .iter()
                .any(|(name, _, number)| name == key && *number);
            if text.is_empty() {
                continue;
            }
            if !number {
                config.insert((*key).to_owned(), json!(text));
            } else if let Ok(whole) = text.parse::<u64>() {
                config.insert((*key).to_owned(), json!(whole));
            } else if *key == "memoryLimitGb"
                && let Ok(part) = text.parse::<f64>()
            {
                config.insert((*key).to_owned(), json!(part));
            }
        }
        config.insert("kvCacheQuant".to_owned(), json!(form.cache));
        config.insert("flashAttention".to_owned(), json!(form.flash_attention));
        config.insert("autoRegister".to_owned(), json!(form.auto_register));
        self.save_launch_config(&kind, Value::Object(config), cx);
        self.close();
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
                move |this, window, cx| this.engine_action(&kind, action, window, cx),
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
            move |this, window, cx| {
                let pull = cx.new(|cx| InputState::new(window, cx));
                this.feedback = None;
                this.open = Some(Open::Models(kind.clone(), pull));
            },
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
        if self.live.is_some() {
            let label = if self.scanning {
                copy::SCANNING
            } else {
                copy::REFRESH
            };
            section = section.header_action(
                self.button(
                    "inference-scan",
                    label,
                    ButtonVariant::GhostMuted,
                    |this, _, cx| this.list_engines(true, cx),
                    cx,
                )
                .disabled(self.scanning),
            );
        }
        if self.model.engines.is_empty() {
            return section.child(
                SettingsRow::new(
                    "inference-no-engines",
                    if self.model.loading || self.scanning {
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
        let checked = self
            .snapshots_raw
            .iter()
            .find(|held| server.enabled && held["id"] == server.id.as_str());
        let mut details = vec![server.base_url.clone()];
        details.extend(checked.and_then(|held| held["engine"].as_str().map(str::to_owned)));
        details.extend(
            server
                .max_concurrency
                .map(|limit| format!("T3 sends up to {limit}")),
        );
        details.extend(fallback_description(server, &self.model.servers));
        row = row.description(details.join(" · "));
        if server.enabled {
            let usage = self.usage.as_ref();
            let now = crate::screens::agents::workspace::now_ms();
            let freshness =
                checked.and_then(|held| health::freshness(held, self.probe_interval, now));
            row = row.status(server_status(
                snapshot, checked, usage, &server.id, freshness,
            ));
        }
        if self.model.read_only() {
            return row;
        }
        let id = server.id.clone();
        let enabled = Switch::new(SharedString::from(format!("server-{id}-enabled")))
            .checked(server.enabled)
            .aria_label(copy::USE_SERVER.replace("{name}", &name))
            .on_change(cx.listener(move |this, on: &bool, _: &mut Window, cx| {
                this.change(cx, |model, on_mutation| {
                    model.set_server_enabled(&id, *on, on_mutation);
                });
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
        if edit_label == copy::CHANGE_ADDRESS && self.model.can_discover {
            let (found, address) = (server.id.clone(), server.base_url.clone());
            controls = controls.child(self.button(
                SharedString::from(format!("server-{}-find", server.id)),
                copy::FIND_SERVER,
                ButtonVariant::Ghost,
                move |this, _, cx| this.find_server(found.clone(), &address, cx),
                cx,
            ));
        }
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
        for (model, line) in self.image_checks(server, checked, cx) {
            row = row.child(line.id(SharedString::from(format!("images-{}-{model}", server.id))));
        }
        row.control(controls)
    }

    /// Under a ready server, each model that has no fresh answer to whether it reads images.
    fn image_checks(
        &self,
        server: &InferenceServer,
        checked: Option<&Value>,
        cx: &mut Context<Self>,
    ) -> Vec<(String, Div)> {
        let Some(held) = checked.filter(|held| held["status"] == "ready") else {
            return Vec::new();
        };
        let now = crate::screens::agents::workspace::now_ms();
        let models = held["models"].as_array().into_iter().flatten();
        models
            .filter_map(|model| {
                let id = model["id"].as_str()?;
                let words = health::image_check(model, now)?;
                let key = (server.id.clone(), id.to_owned());
                let is_checking = self.checking_images.contains(&key);
                let note = self.image_notes.get(&key).cloned();
                let asked = key.clone();
                let button = self.button(
                    SharedString::from(format!("check-images-{}-{id}", server.id)),
                    if is_checking {
                        copy::CHECKING_IMAGES
                    } else {
                        words
                    },
                    ButtonVariant::Ghost,
                    move |this, _, cx| this.check_images(asked.clone(), cx),
                    cx,
                );
                let line = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(id.to_owned())
                    .child(button.disabled(is_checking));
                let note = note.map(|note| {
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.warning)
                        .child(note)
                });
                Some((id.to_owned(), div().child(line).children(note)))
            })
            .collect()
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
                        |this, _, cx| this.refresh_servers(cx),
                        cx,
                    )
                    .disabled(self.model.refreshing),
                );
            }
            if self.live.is_some() && self.model.can_discover {
                actions = actions.child(
                    self.button(
                        "inference-find-servers",
                        copy::FIND_SERVERS,
                        ButtonVariant::Outline,
                        |this, window, cx| this.open_setup(window, cx),
                        cx,
                    )
                    .icon(IconName::Search),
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
            let mut row = SettingsRow::new("inference-no-servers", copy::NO_MODEL_SERVERS)
                .description(copy::EMPTY_STATE);
            if self.live.is_some() && !self.model.read_only() && self.model.can_discover {
                row = row.control(self.button(
                    "inference-find-local",
                    copy::FIND_LOCAL_MODELS,
                    ButtonVariant::Default,
                    |this, window, cx| this.open_setup(window, cx),
                    cx,
                ));
            }
            return section.child(row);
        }
        for server in &self.model.servers {
            section = section.child(self.server(server, cx));
        }
        section
    }

    fn key_field(&self, form: &ServerForm, cx: &mut Context<Self>) -> Div {
        let sources = ready_config(cx).map_or_else(Vec::new, |config| secret::sources(&config));
        let colors = &self.theme.colors;
        let mut column = div()
            .flex()
            .flex_col()
            .items_start()
            .gap_1p5()
            .child(div().text_xs().child(copy::API_KEY_OPTIONAL));
        let held = form.source.clone().unwrap_or_default();
        if !sources.is_empty() || !held.is_empty() {
            let known = held.is_empty() || sources.iter().any(|(id, _)| *id == held);
            let unknown = (!known).then(|| (held.clone(), held.clone()));
            let choice = Choice::new("inference-key-source", held.clone())
                .options(
                    std::iter::once((String::new(), copy::VALUE.to_owned()))
                        .chain(sources)
                        .chain(unknown),
                )
                .aria_label(copy::KEY_SOURCE)
                .on_pick(
                    cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                        if let Some(Open::Server(form)) = &mut this.open {
                            form.source = (!value.is_empty()).then(|| value.to_string());
                            form.checked = None;
                            cx.notify();
                        }
                    }),
                );
            column = column.child(choice);
        }
        let (id, input) = if held.is_empty() {
            ("inference-key", &form.api_key)
        } else {
            ("inference-key-reference", &form.reference)
        };
        column = column.child(
            div().w_full().child(
                InputField::new(id, input.clone())
                    .size(InputSize::Sm)
                    .invalid(form.missing_reference)
                    .aria_label(copy::API_KEY_OPTIONAL),
            ),
        );
        if held.is_empty() {
            return column;
        }
        if form.missing_reference {
            let words = div().text_xs().text_color(colors.error);
            column = column.child(words.child(copy::INVALID_REFERENCE));
        }
        let can_check = ready_config(cx).is_some_and(|config| {
            config["environment"]["capabilities"]["secretSourceCheck"] == true
        });
        if can_check {
            column = column.child(self.button(
                "inference-key-check",
                copy::CHECK_SECRET,
                ButtonVariant::Outline,
                |this, _, cx| this.check_secret(cx),
                cx,
            ));
        }
        if let Some(said) = &form.checked {
            let words = div().text_xs().text_color(colors.muted_foreground);
            column = column.child(words.child(said.clone()));
        }
        column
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
        let mut levels = div().flex().flex_wrap().gap_1p5();
        for level in THINKING_LEVELS {
            let on = form.draft.thinking_levels.iter().any(|held| held == level);
            levels = levels.child(self.button(
                SharedString::from(format!("inference-thinking-{level}")),
                level,
                if on {
                    ButtonVariant::Secondary
                } else {
                    ButtonVariant::Outline
                },
                move |this, _, _| {
                    if let Some(Open::Server(form)) = &mut this.open {
                        let held = &mut form.draft.thinking_levels;
                        if held.iter().any(|value| value == level) {
                            held.retain(|value| value != level);
                        } else {
                            held.push(level.to_owned());
                        }
                    }
                },
                cx,
            ));
        }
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
            .child(self.key_field(&form, cx))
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
                    .gap_1p5()
                    .child(div().text_xs().child(copy::THINKING_LEVELS))
                    .child(levels),
            )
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

    fn models_dialog(
        &self,
        kind: &str,
        pull: &Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let engine = self
            .model
            .engines
            .iter()
            .find(|engine| engine.kind == kind)?;
        let mut body = div().px_6().pb_4().flex().flex_col().gap_2().text_xs();
        let editable = self.model.controls_engine();
        let busy = self.busy.is_some();
        if editable && engine.can_pull {
            let (kind, input) = (engine.kind.clone(), pull.clone());
            let label = if busy { copy::PULLING } else { copy::PULL };
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            InputField::new("inference-pull-name", pull.clone())
                                .size(InputSize::Sm)
                                .aria_label(copy::PULL),
                        ),
                    )
                    .child(
                        self.button(
                            "inference-pull",
                            label,
                            ButtonVariant::Default,
                            move |this, _, cx| {
                                let model = input.read(cx).value().trim().to_owned();
                                if !model.is_empty() {
                                    this.manage_model(&kind, "pull", model, cx);
                                }
                            },
                            cx,
                        )
                        .disabled(busy),
                    ),
            );
        }
        if let Some(feedback) = &self.feedback {
            body = body.child(
                div()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(feedback.clone()),
            );
        }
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
            if let Some(quantization) = &model.quantization {
                line = line.child(
                    Badge::new(
                        SharedString::from(format!("quantization-{}", model.id)),
                        quantization.clone(),
                    )
                    .variant(BadgeVariant::Outline),
                );
            }
            if let Some(bytes) = model.size_bytes {
                line = line.child(
                    div()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(format!("{:.1} GB", bytes as f64 / 1_073_741_824.0)),
                );
            }
            if model.loaded {
                line = line.child(
                    Badge::new(
                        SharedString::from(format!("loaded-{}", model.id)),
                        copy::LOADED,
                    )
                    .variant(BadgeVariant::Success),
                );
            }
            if editable {
                let mut actions = Vec::new();
                if engine.can_load {
                    actions.push(if model.loaded {
                        ("unload", copy::UNLOAD)
                    } else {
                        ("load", copy::LOAD)
                    });
                }
                if engine.can_delete {
                    actions.push(("delete", copy::DELETE_MODEL));
                }
                let mut controls = div().flex().flex_1().justify_end().gap_1();
                for (action, label) in actions {
                    let (kind, id) = (engine.kind.clone(), model.id.clone());
                    controls = controls.child(
                        self.button(
                            SharedString::from(format!("model-{action}-{id}")),
                            label,
                            ButtonVariant::Outline,
                            move |this, _, cx| this.manage_model(&kind, action, id.clone(), cx),
                            cx,
                        )
                        .disabled(busy),
                    );
                }
                if !engine.can_load {
                    let (kind, id) = (engine.kind.clone(), model.id.clone());
                    let stored = engine.launch_config.clone();
                    controls = controls.child(self.button(
                        SharedString::from(format!("model-use-{id}")),
                        copy::USE_ON_START,
                        ButtonVariant::Outline,
                        move |this, _, cx| {
                            let mut config = if stored.is_object() {
                                stored.clone()
                            } else {
                                json!({})
                            };
                            config["model"] = json!(id);
                            this.save_launch_config(&kind, config, cx);
                        },
                        cx,
                    ));
                }
                line = line.child(controls);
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
            this.change(cx, |model, on_mutation| {
                model.remove_server(&removed, on_mutation);
            });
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

    fn closing_dialog(
        &self,
        id: &'static str,
        title: String,
        body: Div,
        footer: Div,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.close();
                cx.notify();
            }
        });
        Dialog::new(id)
            .open(true)
            .title(title)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(footer)
            .into_any_element()
    }

    fn engine_name(&self, kind: &str) -> String {
        self.model
            .engines
            .iter()
            .find(|engine| engine.kind == kind)
            .map_or_else(|| kind.to_owned(), |engine| engine.display_name.clone())
    }

    fn logs_dialog(&self, kind: &str, lines: &[String], cx: &mut Context<Self>) -> AnyElement {
        let mut body = div()
            .id("inference-log-lines")
            .max_h(rems(20.0))
            .overflow_y_scroll()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .text_xs();
        if lines.is_empty() {
            body = body.child(copy::NO_LOG_LINES);
        }
        for line in lines {
            body = body.child(div().child(line.clone()));
        }
        let engine = kind.to_owned();
        let refresh = self.button(
            "inference-logs-refresh",
            copy::REFRESH_LOGS,
            ButtonVariant::Outline,
            move |this, _, cx| this.read_logs(&engine, cx),
            cx,
        );
        let done = self.button(
            "inference-logs-close",
            copy::CLOSE,
            ButtonVariant::Default,
            |this, _, _| this.close(),
            cx,
        );
        self.closing_dialog(
            "inference-logs-dialog",
            format!("{} {}", self.engine_name(kind), copy::LOGS),
            div().child(body),
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(refresh)
                .child(done),
            cx,
        )
    }

    fn options_dialog(&self, kind: &str, form: &OptionsForm, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div()
            .id("inference-options")
            .max_h(rems(26.0))
            .overflow_y_scroll()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .text_xs();
        for (key, label, input) in &form.texts {
            body = body.child(
                div().flex().flex_col().gap_1p5().child(*label).child(
                    InputField::new(*key, input.clone())
                        .size(InputSize::Sm)
                        .aria_label(*label),
                ),
            );
        }
        let cache = Choice::new("inference-kv-cache", form.cache.clone())
            .options(CACHE_CHOICES.map(|choice| {
                let label = if choice == "auto" { copy::AUTO } else { choice };
                (choice, label)
            }))
            .aria_label(copy::KV_CACHE)
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    if let Some(Open::Options(_, form)) = &mut this.open {
                        form.cache = value.to_string();
                        cx.notify();
                    }
                }),
            );
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(copy::KV_CACHE)
                .child(cache),
        );
        let flash = Switch::new("inference-flash-attention")
            .checked(form.flash_attention)
            .aria_label(copy::FLASH_ATTENTION)
            .on_change(cx.listener(|this, on: &bool, _: &mut Window, cx| {
                if let Some(Open::Options(_, form)) = &mut this.open {
                    form.flash_attention = *on;
                    cx.notify();
                }
            }));
        let register = Switch::new("inference-auto-register")
            .checked(form.auto_register)
            .aria_label(copy::AUTO_REGISTER)
            .on_change(cx.listener(|this, on: &bool, _: &mut Window, cx| {
                if let Some(Open::Options(_, form)) = &mut this.open {
                    form.auto_register = *on;
                    cx.notify();
                }
            }));
        for (label, description, switch) in [
            (
                copy::FLASH_ATTENTION,
                copy::FLASH_ATTENTION_DESCRIPTION,
                flash,
            ),
            (
                copy::AUTO_REGISTER,
                copy::AUTO_REGISTER_DESCRIPTION,
                register,
            ),
        ] {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div().flex_1().child(label).child(
                            div()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(description),
                        ),
                    )
                    .child(switch),
            );
        }
        let cancel = self.button(
            "inference-options-cancel",
            copy::CANCEL,
            ButtonVariant::Outline,
            |this, _, _| this.close(),
            cx,
        );
        let save = self.button(
            "inference-options-save",
            copy::SAVE,
            ButtonVariant::Default,
            |this, _, cx| this.save_options(cx),
            cx,
        );
        self.closing_dialog(
            "inference-options-dialog",
            format!("{} {}", self.engine_name(kind), copy::OPTIONS),
            div().child(body),
            div().flex().justify_end().gap_2().child(cancel).child(save),
            cx,
        )
    }

    fn find_dialog(&self, id: &str, found: &Found, cx: &mut Context<Self>) -> Option<AnyElement> {
        let server = self.model.servers.iter().find(|server| server.id == id)?;
        let mut body = div().px_6().pb_4().flex().flex_col().gap_2().text_xs();
        match found {
            Found::Searching => body = body.child(copy::SEARCHING),
            Found::Failed(message) => {
                body = body.child(
                    div()
                        .text_color(self.theme.colors.error)
                        .child(message.clone()),
                );
            }
            Found::Servers(servers) => {
                let others: Vec<&Value> = servers
                    .iter()
                    .filter(|found| found["baseUrl"] != server.base_url.as_str())
                    .collect();
                if others.is_empty() {
                    body = body.child(copy::NOTHING_ELSE_ANSWERED);
                }
                for other in others {
                    let address = other["baseUrl"].as_str().unwrap_or_default().to_owned();
                    let models: Vec<&str> = other["models"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|model| model["id"].as_str())
                        .collect();
                    let id = server.id.clone();
                    let moved = address.clone();
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div().flex_1().child(address.clone()).child(
                                    div()
                                        .text_color(self.theme.colors.muted_foreground)
                                        .child(models.join(" · ")),
                                ),
                            )
                            .child(self.button(
                                SharedString::from(format!("found-{address}")),
                                copy::USE_THIS_ADDRESS,
                                ButtonVariant::Outline,
                                move |this, _, cx| {
                                    let Some(mut server) = this
                                        .model
                                        .servers
                                        .iter()
                                        .find(|server| server.id == id)
                                        .cloned()
                                    else {
                                        return;
                                    };
                                    server.base_url = moved.clone();
                                    let patch =
                                        json!({ id.clone(): super::server_config_value(&server) });
                                    this.save_servers(&patch, cx);
                                    this.close();
                                },
                                cx,
                            )),
                    );
                }
            }
        }
        let done = self.button(
            "inference-find-close",
            copy::CLOSE,
            ButtonVariant::Default,
            |this, _, _| this.close(),
            cx,
        );
        Some(self.closing_dialog(
            "inference-find-dialog",
            copy::FIND_NAME.replace("{name}", &self.model.display_name(server)),
            body,
            div().flex().justify_end().child(done),
            cx,
        ))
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
        api_key: String::new(),
    }
}

/// Running engines first, then installed ones, as the web app orders them.
pub(super) fn sorted_engines(engines: &[LocalEngine]) -> Vec<&LocalEngine> {
    let mut sorted: Vec<&LocalEngine> = engines.iter().collect();
    sorted.sort_by_key(|engine| (!engine.running, !engine.installed));
    sorted
}

pub(super) fn server_status(
    snapshot: Option<&super::ServerSnapshot>,
    checked: Option<&Value>,
    usage: Option<&Value>,
    id: &str,
    freshness: Option<String>,
) -> String {
    let Some(snapshot) = snapshot else {
        return copy::NOT_CHECKED.to_owned();
    };
    let mut lines: Vec<String> = snapshot.message.iter().cloned().collect();
    lines.extend(freshness);
    lines.extend(
        usage
            .into_iter()
            .flat_map(|usage| health::request_health(usage, id)),
    );
    if let Some(checked) = checked {
        lines.extend(health::load(checked));
        lines.extend(health::prompt_cache(checked));
    }
    for model in &snapshot.models {
        let raw = checked.and_then(|held| {
            let mut models = held["models"].as_array().into_iter().flatten();
            models.find(|raw| raw["id"] == model.id.as_str())
        });
        let context = match raw {
            Some(raw) => health::model_context(raw),
            None => model
                .context_window
                .map(|window| format!("{}K ctx", window / 1024)),
        };
        let mut line = match context {
            Some(context) => format!("{} · {context}", model.id),
            None => model.id.clone(),
        };
        if let Some(images) = raw.and_then(health::image_words) {
            line = format!("{line} · {images}");
        }
        lines.push(line);
    }
    if snapshot.models.is_empty() && snapshot.status == "ready" {
        lines.push(copy::NO_MODELS_REPORTED.to_owned());
    }
    lines.join("\n")
}

impl Render for InferenceScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut page = SettingsPageContainer::new("settings-inference-page");
        if let Some(alert) = &self.alert {
            page = page.child(alert.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.alert = None;
                cx.notify();
            })));
        }
        let waiting = self
            .live
            .as_ref()
            .and_then(|_| ServerState::read(cx).notice());
        let shown = waiting.is_none().then(|| self.model.page_state());
        if let Some(notice) = waiting {
            page = page.child(notice);
        }
        match shown {
            None => {}
            Some(state) => match state {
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
            },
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
            Some(Open::Server(form)) => Some(self.server_dialog(*form, cx)),
            Some(Open::Models(kind, pull)) => self.models_dialog(&kind, &pull, cx),
            Some(Open::Options(kind, form)) => Some(self.options_dialog(&kind, &form, cx)),
            Some(Open::Logs(kind, lines)) => Some(self.logs_dialog(&kind, &lines, cx)),
            Some(Open::Find(id, found)) => self.find_dialog(&id, &found, cx),
            Some(Open::Setup(dialog)) => Some(dialog.into_any_element()),
            Some(Open::Remove(id)) => self.remove_dialog(&id, cx),
            None => None,
        };
        if let Some(dialog) = dialog {
            root = root.child(dialog);
        }
        root
    }
}
