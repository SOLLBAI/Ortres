//! Settings → Providers (S1): the instances of every harness, their accounts, settings and
//! models, the usage sources, and the background checks. Follows `ProviderSettingsPanel.tsx`.

mod add;
mod auth;
mod detected;
mod drivers;
mod editor;
mod generators;
mod models;
mod project;
mod rules;
mod setup;
pub mod strings;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::add::{AddProvider, AddSource};
use self::auth::AuthPanel;
use self::rules::{Row, StatusKey, UpdateState};
use self::strings as copy;
use super::connected::{
    Form, Notice, ServerState, TextField, holds_scope, list, ready_config, reset_button, row_input,
    text, update_settings,
};
use crate::data::DataError;
use crate::live::commands::now_ms;
use crate::live::{self, Live};
use crate::screens::pull_requests::detail::model::relative_time;
use crate::theme::Theme;
use crate::ui::BrandIcon;
use crate::ui::button::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::ui::dialog::AlertDialog;
use crate::ui::select::{Select, SelectOption, SelectSize};
use crate::ui::settings::{SettingsRow, SettingsSection};
use crate::ui::switch::Switch;

/// Below this window width the list stands above the open instance instead of beside it.
const WIDE: f32 = 1040.;

/// What the open question asks before it is done.
#[derive(Clone, Debug, PartialEq)]
enum Question {
    Delete(String),
    Reset(String),
    RemoveSource(rules::UsageSource),
    SignOut(String),
    RemoveGenerator(String),
    RemoveRuntime,
}

pub struct ProvidersScreen {
    theme: Theme,
    state: ServerState,
    config: Option<Arc<Value>>,
    selected: Option<String>,
    form: Form,
    notice: Option<Notice>,
    question: Option<Question>,
    can_write: bool,
    can_manage: bool,
    /// The project whose provider switches show; `None` for all projects.
    project: Option<String>,
    projects: Vec<(String, String)>,
    refreshing: bool,
    updating: HashSet<String>,
    held: HashMap<String, bool>,
    adding_model: bool,
    model_error: Option<SharedString>,
    adding_variable: bool,
    variable_is_plain: bool,
    auth: Option<AuthPanel>,
    setup: Option<setup::SetupPanel>,
    add: Option<AddProvider>,
    add_source: Option<AddSource>,
    detected: detected::Detected,
    generators: generators::Generators,
    live: Option<Subscription>,
    /// Only the dialog that adds an agent is drawn, over another page.
    dialog_only: bool,
}

impl ProvidersScreen {
    fn new(theme: Theme, state: ServerState, config: Option<Arc<Value>>) -> Self {
        Self {
            theme,
            state,
            config,
            selected: None,
            form: Form::default(),
            notice: None,
            question: None,
            can_write: true,
            can_manage: true,
            project: None,
            projects: Vec::new(),
            refreshing: false,
            updating: HashSet::new(),
            held: HashMap::new(),
            adding_model: false,
            model_error: None,
            adding_variable: false,
            variable_is_plain: false,
            auth: None,
            setup: None,
            add: None,
            add_source: None,
            detected: detected::Detected::default(),
            generators: generators::Generators::default(),
            live: None,
            dialog_only: false,
        }
    }

    /// The screen on the data recorded in this folder.
    pub fn recorded(theme: Theme) -> Self {
        let config = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        Self::new(theme, ServerState::Ready, Some(Arc::new(config)))
    }

    /// The screen on the active server, which it follows and changes.
    pub fn live(theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::new(theme, ServerState::read(cx), ready_config(cx));
        screen.read_scopes(cx);
        screen.projects = project::projects(cx);
        screen.follow_auth(cx);
        screen.follow_setup(cx);
        screen.live = Some(cx.observe_global::<Live>(|this, cx| {
            let state = ServerState::read(cx);
            let config = ready_config(cx);
            let same = match (&this.config, &config) {
                (Some(old), Some(new)) => Arc::ptr_eq(old, new) || old == new,
                (old, new) => old.is_none() && new.is_none(),
            };
            let auth_changed = this.auth.as_mut().is_some_and(AuthPanel::changed);
            let setup_changed = this.setup.as_mut().is_some_and(setup::SetupPanel::changed);
            if auth_changed || setup_changed {
                this.advance_setup(cx);
            }
            let projects = project::projects(cx);
            if state == this.state
                && same
                && !auth_changed
                && !setup_changed
                && projects == this.projects
            {
                return;
            }
            // A scan belongs to the machine it ran on.
            let machine = |it: &Option<Arc<Value>>| {
                let id = it
                    .as_deref()
                    .map(|it| it["environment"]["environmentId"].clone());
                id.unwrap_or(Value::Null)
            };
            if machine(&this.config) != machine(&config) {
                this.detected = detected::Detected::default();
                this.generators = generators::Generators::default();
            }
            this.state = state;
            this.projects = projects;
            if !same {
                this.config = config;
            }
            this.read_scopes(cx);
            this.follow_auth(cx);
            this.follow_setup(cx);
            cx.notify();
        }));
        screen
    }

    /// `AddProviderInstanceDialog` with `showMoreProviders`, for a page of its own.
    pub(crate) fn browse_registry(theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::live(theme, cx);
        screen.dialog_only = true;
        screen.open_add(cx);
        screen.show_more(cx);
        screen
    }

    /// Whether that dialog is still open.
    pub(crate) fn is_adding(&self) -> bool {
        self.add.is_some()
    }

    fn read_scopes(&mut self, cx: &App) {
        self.can_write = holds_scope(crate::data::SETTINGS_WRITE, cx);
        self.can_manage = holds_scope(crate::data::PROVIDERS_MANAGE, cx);
    }

    fn config(&self) -> &Value {
        self.config.as_deref().unwrap_or(&Value::Null)
    }

    fn settings(&self) -> &Value {
        self.config().get("settings").unwrap_or(&Value::Null)
    }

    fn environment_label(&self) -> String {
        self.config()
            .get("environment")
            .and_then(|environment| text(environment, "label"))
            .unwrap_or("this device")
            .to_owned()
    }

    fn row(&self, id: &str) -> Option<Row> {
        rules::rows(self.config())
            .into_iter()
            .find(|row| row.id == id)
    }

    fn selected_row(&self) -> Option<Row> {
        let mut rows = rules::rows(self.config());
        let place = rows
            .iter()
            .position(|row| Some(&row.id) == self.selected.as_ref())
            .unwrap_or(0);
        (place < rows.len()).then(|| rows.swap_remove(place))
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&id) {
            self.selected = Some(id);
            self.held.clear();
            self.adding_model = false;
            self.model_error = None;
            self.adding_variable = false;
            self.form.forget("model-");
            self.form.forget("variable-new-");
            self.form.forget("auth-");
            self.follow_auth(cx);
            self.follow_setup(cx);
        }
        cx.notify();
    }

    fn report(&mut self, title: &'static str, error: Option<DataError>, cx: &mut Context<Self>) {
        if let Some(error) = error {
            self.notice = Some(Notice::error(title, error));
            cx.notify();
        }
    }

    /// Stores `next` and shows it at once, so that a second change before the server has answered
    /// builds on the first one.
    fn save_instance(&mut self, row: &Row, next: Value, cx: &mut Context<Self>) {
        self.save_titled(row, next, copy::UPDATE_FAILED.into(), cx);
    }

    fn save_titled(
        &mut self,
        row: &Row,
        next: Value,
        failure: SharedString,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage || next == row.instance {
            return;
        }
        let request = rules::upsert(self.config(), row, next.clone());
        if let Some(config) = &mut self.config
            && let Some(settings) = Arc::make_mut(config)
                .get_mut("settings")
                .and_then(Value::as_object_mut)
        {
            let instances = settings
                .entry("providerInstances")
                .or_insert_with(|| json!({}));
            if let Some(instances) = instances.as_object_mut() {
                instances.insert(row.id.clone(), next);
            }
        }
        let id = row.id.clone();
        live::call(
            cx,
            "server.updateSettings",
            request,
            move |this, result, cx| {
                if let Err(error) = result {
                    this.config = ready_config(cx);
                    this.form.forget(&format!("instance-{id}-"));
                    this.notice = Some(Notice::error(failure, error));
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    /// Changes the stored instance `id` as it is now.
    fn edit(&mut self, id: &str, change: impl FnOnce(&Row) -> Value, cx: &mut Context<Self>) {
        if let Some(row) = self.row(id) {
            let next = change(&row);
            self.save_instance(&row, next, cx);
        }
    }

    fn remove_instance(&mut self, id: String, deletes: bool, cx: &mut Context<Self>) {
        let agent = self
            .row(&id)
            .filter(|_| deletes)
            .and_then(|row| rules::managed_agent(&row));
        live::call(
            cx,
            "server.updateSettings",
            rules::remove(&id),
            move |this, result, cx| {
                if let Err(error) = result {
                    let title = if deletes {
                        copy::DELETE_FAILED
                    } else {
                        copy::RESET_FAILED
                    };
                    return this.report(title, Some(error), cx);
                }
                this.form.forget(&format!("instance-{id}-"));
                // The server decides whether another instance still uses the agent's files.
                if let Some(agent) = agent {
                    live::call(
                        cx,
                        "server.uninstallAcpRegistryManagedBinary",
                        json!({ "agentId": agent }),
                        |this, result, cx| this.report(copy::FILES_REMAIN, result.err(), cx),
                    );
                }
            },
        );
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        live::call(
            cx,
            "server.refreshProviders",
            json!({ "refreshModels": true, "reloadSecrets": true }),
            |this, result, cx| {
                this.refreshing = false;
                this.report(copy::REFRESH_FAILED, result.err(), cx);
                cx.notify();
            },
        );
        cx.notify();
    }

    fn run_update(&mut self, row: &Row, target: Option<String>, cx: &mut Context<Self>) {
        if !self.updating.insert(row.id.clone()) {
            return;
        }
        let mut input = json!({ "provider": row.driver, "instanceId": row.id });
        if let Some(target) = target {
            input["targetVersion"] = json!(target);
        }
        let id = row.id.clone();
        let label = row
            .definition()
            .map_or(row.driver.clone(), |driver| driver.label.to_owned());
        live::call(
            cx,
            "server.updateProvider",
            input,
            move |this, result, cx| {
                this.updating.remove(&id);
                if let Err(error) = result {
                    this.notice = Some(Notice::error(format!("Could not update {label}"), error));
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn patch(&mut self, patch: Value, cx: &mut Context<Self>) {
        update_settings(cx, patch, |this, result, cx| {
            this.report(copy::SETTINGS_FAILED, result.err(), cx);
            this.form.forget("page-");
            cx.notify();
        });
    }

    fn answer(&mut self, cx: &mut Context<Self>) {
        match self.question.take() {
            Some(Question::Delete(id)) => self.remove_instance(id, true, cx),
            Some(Question::Reset(id)) => self.remove_instance(id, false, cx),
            Some(Question::RemoveSource(source)) => {
                self.patch(json!({ "usageLimitSources": { source.id: null } }), cx);
            }
            Some(Question::SignOut(id)) => self.sign_out(id, cx),
            Some(Question::RemoveGenerator(id)) => self.save_generator(&id, Value::Null, cx),
            Some(Question::RemoveRuntime) => self.remove_runtime(cx),
            None => {}
        }
        cx.notify();
    }

    fn question_dialog(&self, cx: &mut Context<Self>) -> Option<AlertDialog> {
        let question = self.question.as_ref()?;
        let name = |id: &str| self.row(id).map_or_else(|| id.to_owned(), |row| row.name());
        let (title, description, confirm) = match question {
            Question::Delete(id) => (
                format!("Remove the {} provider instance?", name(id)),
                copy::REMOVAL_CONSEQUENCE.to_owned(),
                copy::REMOVE,
            ),
            Question::Reset(id) => {
                let turns_off = self
                    .row(id)
                    .is_some_and(|row| row.enabled() && !rules::enabled(&json!({ "driver": id })));
                let more = if turns_off { copy::ALSO_TURNED_OFF } else { "" };
                (
                    format!("Reset the {} provider to its defaults?", name(id)),
                    format!("{} {more}", copy::REMOVAL_CONSEQUENCE),
                    copy::RESET,
                )
            }
            Question::RemoveSource(source) => (
                format!("Remove {}?", source.label),
                copy::SOURCE_REMOVAL.to_owned(),
                copy::REMOVE,
            ),
            Question::SignOut(id) => (
                format!("Sign out of {} on {}?", name(id), self.environment_label()),
                "This stops running threads that share this sign-in. Thread history is kept."
                    .to_owned(),
                copy::SIGN_OUT,
            ),
            Question::RemoveRuntime => self.runtime_removal(),
            Question::RemoveGenerator(id) => (
                format!("Remove {}?", self.generator_name(id)),
                format!(
                    "This deletes the API key stored on {}. Anything set to use this generator falls back to the text generation model.",
                    self.environment_label()
                ),
                copy::REMOVE,
            ),
        };
        let close = cx.listener(|this, _: &bool, _, cx| {
            this.question = None;
            cx.notify();
        });
        Some(
            AlertDialog::new("providers-question")
                .open(true)
                .title(title)
                .description(description)
                .cancel_label(copy::CANCEL)
                .confirm_label(confirm)
                .destructive(true)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| this.answer(cx))),
        )
    }

    fn close_dialogs(&mut self, cx: &mut Context<Self>) {
        self.question = None;
        self.close_add(cx);
        self.close_source(cx);
        self.close_generator_dialogs(cx);
        self.close_picker(cx);
    }

    /// Whether an update runs, was asked for here, or is queued on the server.
    fn is_updating(&self, id: &str, live: Option<&Value>) -> bool {
        self.updating.contains(id)
            || live
                .and_then(rules::update_state)
                .is_some_and(|state| matches!(state, UpdateState::Running(_)))
    }

    fn status_color(&self, key: StatusKey) -> Option<Hsla> {
        match key {
            StatusKey::Error => Some(self.theme.colors.destructive),
            StatusKey::Warning => Some(self.theme.colors.warning),
            StatusKey::Disabled | StatusKey::Neutral | StatusKey::Ready => None,
        }
    }

    /// The brand's mark, else the first letter, framed in the instance's accent colour.
    fn mark(&self, row: &Row) -> Div {
        let accent = text(&row.instance, "accentColor")
            .and_then(rules::accent_color)
            .and_then(|color| Rgba::try_from(color).ok())
            .map(Hsla::from);
        let brand = BrandIcon::of(&row.driver);
        let face = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size_6()
            .rounded(self.theme.sizes.radius_md)
            .text_sm()
            .when_some(accent, |face, accent| {
                face.border_1().border_color(accent).text_color(accent)
            });
        match brand {
            Some(brand) => face.child(brand.size(px(18.))),
            None => {
                let letter = row.definition().map_or(row.driver.as_str(), |it| it.label);
                face.bg(self.theme.colors.muted)
                    .child(letter.chars().take(1).collect::<String>())
            }
        }
    }

    fn list_row(&self, row: &Row, selected: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        let live = rules::live_provider(self.config(), &row.id);
        let enabled = self.enabled_in_scope(row);
        let scoped = self.active_project().is_some();
        let status = rules::status(live, enabled);
        let attention = matches!(status.key, StatusKey::Error | StatusKey::Warning);
        let line = if self.is_updating(&row.id, live) {
            copy::UPDATING.to_owned()
        } else {
            match &status.detail {
                Some(detail) if attention => format!("{} · {detail}", status.headline),
                _ => status.headline.clone(),
            }
        };
        let version = live
            .and_then(|live| text(live, "version"))
            .map(rules::version_label);
        let has_advice = live.is_some_and(|live| rules::advice(live, enabled).is_some());
        let blocked = !enabled && !rules::driver_allowed(self.config(), &row.driver);
        let id = row.id.clone();
        let pick = row.id.clone();
        let ring = colors.ring;
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .when(selected, |it| it.bg(colors.foreground.opacity(0.06)))
            .child(
                div()
                    .id(SharedString::from(format!("provider-{}", row.id)))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_3()
                    .rounded(self.theme.sizes.radius_md)
                    .border_1()
                    .border_color(colors.transparent)
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |style| style.border_color(ring))
                    .role(Role::Button)
                    .aria_label(format!("Select {}", row.name()))
                    .aria_selected(selected)
                    .when(!enabled && !selected, |it| it.opacity(0.6))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select(pick.clone(), cx);
                    }))
                    .child(self.mark(row))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .text_sm()
                                    .child(div().truncate().child(row.name()))
                                    .children(version.map(|version| {
                                        div()
                                            .text_size(self.theme.typography.text_2xs)
                                            .text_color(colors.muted_foreground)
                                            .child(version)
                                    }))
                                    .when(has_advice, |it| {
                                        it.child(
                                            component::Icon::new(IconName::Info)
                                                .size_3()
                                                .text_color(colors.muted_foreground),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_size(self.theme.typography.text_2xs)
                                    .text_color(colors.muted_foreground)
                                    .children(self.status_color(status.key).map(|color| {
                                        div().flex_none().size_1p5().rounded_full().bg(color)
                                    }))
                                    .child(div().truncate().child(line)),
                            ),
                    ),
            )
            .children(self.override_marks(row, cx))
            .child(
                Switch::new(format!("provider-enabled-{}", row.id))
                    .checked(enabled)
                    .disabled(!self.can_manage || blocked || (scoped && !self.can_write))
                    .aria_label(format!("Enable {}", row.name()))
                    .when_some(
                        blocked.then(|| rules::managed_by(self.config())),
                        |it, reason| it.tooltip(reason),
                    )
                    .on_change(cx.listener(move |this, on: &bool, _, cx| {
                        let on = *on;
                        if this.active_project().is_some() {
                            return this.write_override(&id, Some(on), cx);
                        }
                        this.edit(
                            &id,
                            |row| rules::with_field(&row.instance, "enabled", Some(json!(on))),
                            cx,
                        );
                    })),
            )
            .into_any_element()
    }

    fn list(&self, rows: &[Row], selected: Option<&str>, cx: &mut Context<Self>) -> Div {
        let list = div().flex().flex_col().py_1().children(
            rows.iter()
                .map(|row| self.list_row(row, selected == Some(row.id.as_str()), cx)),
        );
        list.when(self.can_add_provider(), |list| {
            list.child(
                div().px_3().py_2().child(
                    Button::new("provider-add")
                        .icon(IconName::Plus)
                        .label(copy::ADD_PROVIDER)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_add(cx))),
                ),
            )
        })
    }

    fn can_add_provider(&self) -> bool {
        self.can_manage
            && drivers::DRIVERS
                .iter()
                .any(|driver| rules::driver_allowed(self.config(), driver.kind))
    }

    /// `Checked 2m ago`, from the newest answer of any provider.
    fn last_checked(&self) -> String {
        let newest = list(self.config(), "providers")
            .iter()
            .filter_map(|provider| text(provider, "checkedAt"))
            .max();
        match newest {
            Some(at) => format!("Checked {}", relative_time(at, now_ms())),
            None => copy::REFRESH.to_owned(),
        }
    }

    fn heading(&self, cx: &mut Context<Self>) -> Div {
        let add = self.can_add_provider().then(|| {
            IconButton::new("providers-add-heading", IconName::Plus)
                .label(copy::ADD_PROVIDER)
                .tooltip(copy::ADD_PROVIDER)
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::IconXs)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_add(cx)))
        });
        let checked = if self.refreshing {
            copy::REFRESHING.to_owned()
        } else {
            self.last_checked()
        };
        div()
            .flex()
            .items_center()
            .min_h_7()
            .gap_1()
            .px_4()
            .child(
                div()
                    .text_base()
                    .line_height(px(24.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(copy::PROVIDERS),
            )
            .children(add)
            .child(div().flex_1())
            .child(
                Button::new("providers-refresh")
                    .icon(IconName::RefreshCw)
                    .label(checked)
                    .aria_label(copy::REFRESH)
                    .tooltip(copy::REFRESH)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::Xs)
                    .disabled(self.refreshing)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx))),
            )
    }

    fn usage_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let sources = rules::usage_sources(self.config());
        let mut section = SettingsSection::new("usage-providers", copy::USAGE_PROVIDERS);
        if sources.is_empty() {
            section = section.child(SettingsRow::new("usage-none", copy::NO_USAGE_SOURCES));
        }
        for source in sources {
            let id = source.id.clone();
            let mut row = SettingsRow::new(format!("usage-{id}"), source.label.clone())
                .description(source.description.clone());
            if self.can_write {
                row = row.control(
                    Button::new(format!("usage-remove-{id}"))
                        .label(copy::REMOVE)
                        .aria_label(format!("Remove {}", source.label))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.question = Some(Question::RemoveSource(source.clone()));
                            cx.notify();
                        })),
                );
            }
            section = section.child(row);
        }
        if self.can_write {
            let open = |id: &'static str, label, http| {
                Button::new(id)
                    .label(label)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.add_source = Some(AddSource { http });
                        cx.notify();
                    }))
            };
            section = section.child(
                div()
                    .flex()
                    .gap_2()
                    .px_4()
                    .pb_3()
                    .child(open("usage-add-hub", copy::ADD_HUB, false))
                    .child(open("usage-add-http", copy::ADD_HTTP_SOURCE, true)),
            );
        }
        section
    }

    fn advanced_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let (seconds, preset) = rules::health_interval(self.settings());
        let never = rules::stores_never(self.settings());
        let compaction = rules::idle_compaction(self.settings()).to_owned();
        let writes = self.can_write;
        let interval = self.form.text(
            "page-interval",
            TextField::new(seconds.to_string(), ""),
            window,
            cx,
            |this, value, _, cx| match value.trim().parse::<u64>() {
                Ok(seconds) if seconds <= u64::from(u32::MAX) => {
                    let patch = rules::health_interval_patch(this.settings(), Some(seconds));
                    this.patch(patch, cx);
                }
                _ => {
                    this.form.forget("page-");
                    cx.notify();
                }
            },
        );
        let modes = vec![
            SelectOption::new("onReturn", "When you return"),
            SelectOption::new("beforeCacheExpires", "Before the cache expires (beta)"),
            SelectOption::new("off", "Never").disabled(!never),
        ];
        let mode = self.form.select(
            "page-compaction",
            modes,
            &compaction,
            window,
            cx,
            |this, mode, _, cx| {
                let patch = rules::idle_compaction_patch(this.settings(), &mode);
                this.patch(patch, cx);
            },
        );
        SettingsSection::new("providers-advanced", copy::ADVANCED)
            .child(
                SettingsRow::new("health-interval", copy::HEALTH_INTERVAL)
                    .description(copy::HEALTH_INTERVAL_DESCRIPTION)
                    .control(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                row_input(
                                    "page-interval",
                                    interval,
                                    copy::HEALTH_INTERVAL_INPUT,
                                    !writes,
                                )
                                .w(px(96.)),
                            )
                            .child(div().text_sm().child(copy::SECONDS))
                            .children((writes && seconds != preset).then(|| {
                                reset_button(
                                    "health-reset",
                                    copy::RESET_HEALTH_INTERVAL,
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        let patch =
                                            rules::health_interval_patch(this.settings(), None);
                                        this.patch(patch, cx);
                                    }),
                                )
                            })),
                    ),
            )
            .child(
                SettingsRow::new("compact-idle", copy::COMPACT_IDLE)
                    .description(copy::COMPACT_IDLE_DESCRIPTION)
                    .control(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div().w(px(240.)).child(
                                    Select::new("page-compaction", mode)
                                        .size(SelectSize::Sm)
                                        .disabled(!writes)
                                        .aria_label(copy::COMPACT_IDLE),
                                ),
                            )
                            .children((writes && compaction != "onReturn").then(|| {
                                reset_button(
                                    "compact-reset",
                                    copy::RESET_COMPACT_IDLE,
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        let patch = rules::idle_compaction_patch(
                                            this.settings(),
                                            "onReturn",
                                        );
                                        this.patch(patch, cx);
                                    }),
                                )
                            })),
                    ),
            )
    }

    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let rows = rules::rows(self.config());
        let selected = self.selected_row();
        let wide = window.viewport_size().width >= px(WIDE);
        let border = self.theme.colors.border;
        let list = self.list(&rows, selected.as_ref().map(|row| row.id.as_str()), cx);
        let detail = match &selected {
            Some(row) => self.editor(row, window, cx),
            None => div()
                .p_6()
                .text_sm()
                .text_color(self.theme.colors.muted_foreground)
                .child(copy::NO_PROVIDERS)
                .into_any_element(),
        };
        let limited = (!self.can_manage).then(|| {
            SettingsRow::new("limited", copy::LIMITED_PERMISSIONS).description(format!(
                "This session can view {}'s providers but can't change their settings.",
                self.environment_label()
            ))
        });
        let notice = self.notice.as_ref().map(|notice| {
            notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            }))
        });
        // A scan asks the server, so it waits until the page is looked at.
        if self.live.is_some() && self.can_manage && self.detected.scan.is_none() {
            self.scan(false, cx);
        }
        let restricted =
            self.config()["managedPolicy"]["limits"]["providers"]["allowedDrivers"].is_array();
        let generators = (!restricted).then(|| self.generators_section(cx));
        let detected = self.can_manage.then(|| self.detected_section(window, cx));
        div()
            .flex()
            .flex_col()
            .gap_8()
            .w_full()
            .max_w(px(896.))
            .mx_auto()
            .px_6()
            .pt_6()
            .pb_12()
            .children(notice)
            .children(self.scope_sentence(cx))
            .children(detected)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(self.heading(cx))
                    .children(limited)
                    .child(
                        div()
                            .flex()
                            .when(!wide, |card| card.flex_col())
                            .rounded(self.theme.sizes.radius_xl)
                            .border_1()
                            .border_color(border.opacity(0.6))
                            .bg(self.theme.colors.card.opacity(0.4))
                            .child(if wide {
                                list.flex_none()
                                    .w(px(272.))
                                    .border_r_1()
                                    .border_color(border)
                            } else {
                                list.border_b_1().border_color(border)
                            })
                            .child(div().flex_1().min_w_0().p_4().child(detail)),
                    ),
            )
            .child(self.usage_section(cx))
            .children(generators)
            .child(self.advanced_section(window, cx))
    }
}

impl Render for ProvidersScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dialog_only {
            return div()
                .children(self.add_dialog(window, cx))
                .into_any_element();
        }
        let page = match self.state.notice() {
            Some(notice) => div().p_6().child(notice),
            None => self.page(window, cx),
        };
        let dialog = self
            .question_dialog(cx)
            .map(IntoElement::into_any_element)
            .or_else(|| self.add_dialog(window, cx))
            .or_else(|| self.source_dialog(window, cx))
            .or_else(|| self.generator_dialog(window, cx))
            .or_else(|| self.picker_dialog(cx));
        div()
            .relative()
            .size_full()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .text_size(rems(1.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.close_dialogs(cx);
                }
            }))
            .child(
                div()
                    .id("settings-providers")
                    .size_full()
                    .overflow_y_scroll()
                    .child(page),
            )
            .children(dialog)
            .into_any_element()
    }
}

/// Whether this computer's policy lets agents of the ACP Registry be added.
pub(crate) fn allows_registry(config: &Value) -> bool {
    rules::driver_allowed(config, drivers::ACP_REGISTRY)
}

/// The name of a harness; one from a newer server keeps its own id.
pub fn driver_label(kind: &str) -> &str {
    drivers::driver(kind).map_or(kind, |driver| driver.label)
}

pub const SCREEN_ID: &str = "S1";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        ProvidersScreen::live(theme, cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
