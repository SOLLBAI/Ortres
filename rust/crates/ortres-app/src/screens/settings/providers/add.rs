//! The dialogs that add a provider instance (`AddProviderInstanceDialog.tsx`,
//! `AcpRegistrySearchStep.tsx`) and a usage source (`AddUsageLimitSourceDialog.tsx`).

use gpui_kit::component::IconName;
use gpui_kit::*;
use ortres_client::provider_instance_ids::{derive_available_instance_id, derive_instance_id};
use serde_json::{Map, Value, json};

use super::ProvidersScreen;
use super::drivers::{ACP_REGISTRY, Control, DRIVERS, Driver, config_fields, driver};
use super::rules;
use super::strings as copy;
use crate::live;
use crate::screens::settings::connected::{Notice, TextField, list, row_input, text};
use crate::ui::button::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::ui::dialog::{Dialog, DialogVariant};
use crate::ui::input::{InputField, InputSize};
use crate::ui::select::{Select, SelectOption, SelectSize};
use crate::ui::settings::SettingsRow;

const AGENT_ROW: f32 = 56.;
const AGENT_ROWS: usize = 5;

pub struct AddSource {
    pub http: bool,
}

/// Where the registry agent of the new instance comes from.
#[derive(Clone, Debug, PartialEq)]
enum Agent {
    Search,
    Found(Value),
    ById,
    Local,
}

pub struct AddProvider {
    driver: &'static Driver,
    step: usize,
    more: bool,
    agent: Agent,
    /// Choices of the config step; its text fields stay in the form.
    choices: Map<String, Value>,
    agents: Option<Result<Vec<Value>, SharedString>>,
    preparing: Option<String>,
    search: u64,
    tried: bool,
    saving: bool,
    error: Option<SharedString>,
}

impl AddProvider {
    fn is_registry(&self) -> bool {
        self.driver.kind == ACP_REGISTRY
    }

    /// Harnesses have a settings step; the agents of the registry are complete without one.
    fn last_step(&self) -> usize {
        if self.is_registry() { 1 } else { 2 }
    }
}

/// `isConfiguredAcpRegistryAgent`
fn is_added(config: &Value, agent: &str) -> bool {
    rules::rows(config)
        .iter()
        .any(|row| rules::managed_agent(row).as_deref() == Some(agent))
}

/// The id a new instance gets while its field was not touched.
pub fn suggested_id(driver: &Driver, label: &str, config: &Value) -> String {
    derive_available_instance_id(
        |label| {
            if !label.trim().is_empty() && label != driver.label {
                derive_instance_id(driver.kind, label)
            } else if driver.kind == ACP_REGISTRY {
                format!("{ACP_REGISTRY}_custom")
            } else {
                driver.kind.to_owned()
            }
        },
        label,
        &rules::taken_ids(config),
    )
}

impl ProvidersScreen {
    pub(super) fn open_add(&mut self, cx: &mut Context<Self>) {
        let first = DRIVERS
            .iter()
            .find(|driver| rules::driver_allowed(self.config(), driver.kind));
        self.add = first.map(|driver| AddProvider {
            driver,
            step: 0,
            more: false,
            agent: Agent::Search,
            choices: Map::new(),
            agents: None,
            preparing: None,
            search: 0,
            tried: false,
            saving: false,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn show_more(&mut self, cx: &mut Context<Self>) {
        let Some(add) = &mut self.add else {
            return;
        };
        add.more = true;
        if add.agents.is_none() {
            self.search_agents(cx);
        }
    }

    pub(super) fn close_add(&mut self, cx: &mut Context<Self>) {
        self.add = None;
        self.form.forget("add-");
        cx.notify();
    }

    pub(super) fn close_source(&mut self, cx: &mut Context<Self>) {
        self.add_source = None;
        self.form.forget("source-");
        cx.notify();
    }

    fn choose_driver(&mut self, driver: &'static Driver, agent: Agent, cx: &mut Context<Self>) {
        if let Some(add) = &mut self.add {
            add.driver = driver;
            add.choices = Map::new();
            add.tried = false;
            add.error = None;
            if agent == Agent::Local {
                add.choices.insert("source".to_owned(), json!("local"));
            }
            add.agent = agent;
        }
        self.form.forget("add-");
        cx.notify();
    }

    fn search_agents(&mut self, cx: &mut Context<Self>) {
        let query = self.form.value("add-query", cx).trim().to_owned();
        let Some(add) = &mut self.add else {
            return;
        };
        add.search += 1;
        add.agents = None;
        add.error = None;
        let search = add.search;
        let input = if query.is_empty() {
            json!({ "query": "", "limit": 100 })
        } else {
            json!({ "query": query })
        };
        live::call(
            cx,
            "server.searchAcpRegistry",
            input,
            move |this, result, cx| {
                if let Some(add) = this.add.as_mut().filter(|add| add.search == search) {
                    add.agents = Some(
                        result
                            .map(|answer| list(&answer, "agents").to_vec())
                            .map_err(|error| error.to_string().into()),
                    );
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn prepare_agent(&mut self, agent: Value, cx: &mut Context<Self>) {
        let (Some(add), Some(id)) = (&mut self.add, text(&agent, "id").map(str::to_owned)) else {
            return;
        };
        if add.preparing.is_some() {
            return;
        }
        add.preparing = Some(id.clone());
        add.error = None;
        live::call(
            cx,
            "server.prepareAcpRegistryAgent",
            json!({ "agentId": id }),
            move |this, result, cx| {
                let Some(add) = &mut this.add else {
                    return;
                };
                add.preparing = None;
                match result {
                    Ok(prepared) => {
                        let mut agent = agent;
                        if let Some(id) = prepared.get("agentId") {
                            agent["id"] = id.clone();
                        }
                        add.step = 1;
                        if let Some(driver) = driver(ACP_REGISTRY) {
                            this.choose_driver(driver, Agent::Found(agent), cx);
                        }
                    }
                    Err(error) => add.error = Some(error.to_string().into()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn new_label(&self, cx: &App) -> String {
        let Some(add) = &self.add else {
            return String::new();
        };
        if self.form.has("add-label") {
            return self.form.value("add-label", cx);
        }
        default_label(add)
    }

    pub(super) fn new_id(&self, cx: &App) -> String {
        let typed = self.form.value("add-id", cx);
        match &self.add {
            Some(add) if typed.trim().is_empty() => {
                suggested_id(add.driver, &self.new_label(cx), self.config())
            }
            _ => typed.trim().to_owned(),
        }
    }

    fn agent_error(&self, cx: &App) -> Option<&'static str> {
        let add = self.add.as_ref().filter(|add| add.is_registry())?;
        let is_empty = |key: &str| self.form.value(key, cx).trim().is_empty();
        match add.agent {
            Agent::Found(_) => None,
            Agent::Local if !is_empty("add-config-commandPath") => None,
            Agent::Local => Some(copy::EXECUTABLE_REQUIRED),
            Agent::ById if !is_empty("add-config-agentId") => None,
            Agent::ById | Agent::Search => Some(copy::SELECT_ACP),
        }
    }

    fn id_error(&self, cx: &App) -> Option<String> {
        let taken = rules::taken_ids(self.config());
        rules::instance_id_error(&self.new_id(cx), |id| taken.contains(id))
    }

    pub(super) fn next_step(&mut self, cx: &mut Context<Self>) {
        let agent_error = self.agent_error(cx).is_some();
        let id_error = self.id_error(cx).is_some();
        let Some(add) = &mut self.add else {
            return;
        };
        if (add.step == 0 && agent_error) || (add.step == 1 && id_error) {
            add.tried = true;
            return cx.notify();
        }
        if add.step < add.last_step() {
            add.step += 1;
            cx.notify();
        } else {
            self.create_instance(cx);
        }
    }

    fn new_config(&self, cx: &App) -> Map<String, Value> {
        let Some(add) = &self.add else {
            return Map::new();
        };
        let mut config = add.choices.clone();
        match &add.agent {
            Agent::Found(agent) => {
                config.insert("agentId".to_owned(), agent["id"].clone());
                config.insert("distribution".to_owned(), json!("auto"));
            }
            Agent::Local => {
                config.insert("commandArgs".to_owned(), json!([]));
            }
            Agent::Search | Agent::ById => {}
        }
        for field in add.driver.fields {
            let value = self.form.value(&format!("add-config-{}", field.key), cx);
            if !value.trim().is_empty() {
                config.insert(field.key.to_owned(), json!(value.trim()));
            }
        }
        if add.driver.kind == "codex" {
            config.insert("setupMode".to_owned(), json!("existing"));
        }
        config
    }

    fn create_instance(&mut self, cx: &mut Context<Self>) {
        let (id, label) = (self.new_id(cx), self.new_label(cx).trim().to_owned());
        let config = self.new_config(cx);
        let window = config.get("autoCompactWindow").and_then(Value::as_str);
        let refused = window.is_some_and(|value| !rules::accepts_compact_window(value));
        let color = self.form.value("add-color", cx);
        let Some(add) = self.add.as_mut().filter(|add| !add.saving) else {
            return;
        };
        if refused {
            add.error = Some(copy::COMPACT_WINDOW_ERROR.into());
            return cx.notify();
        }
        let mut instance = json!({ "driver": add.driver.kind, "enabled": true });
        if !label.is_empty() {
            instance["displayName"] = json!(label);
        }
        if let Some(color) = rules::accent_color(&color) {
            instance["accentColor"] = json!(color);
        }
        if !config.is_empty() {
            instance["config"] = Value::Object(config);
        }
        add.saving = true;
        add.error = None;
        let name = add.driver.label;
        live::call(
            cx,
            "server.updateSettings",
            rules::create(&id, instance),
            move |this, result, cx| {
                match result {
                    Ok(_) => {
                        this.close_add(cx);
                        this.notice = Some(Notice::success(
                            copy::ADDED_TITLE,
                            format!("{name} instance '{id}' was added."),
                        ));
                        this.select(id, cx);
                    }
                    Err(error) => {
                        if let Some(add) = &mut this.add {
                            add.saving = false;
                            add.error = Some(format!("{}. {error}", copy::ADD_FAILED).into());
                        }
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn add_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (step, last, saving, preparing) = self.add.as_ref().map(|add| {
            (
                add.step,
                add.last_step(),
                add.saving,
                add.preparing.is_some(),
            )
        })?;
        let body = match step {
            0 => self.provider_step(window, cx),
            1 => self.identity_step(window, cx),
            _ => self.config_step(window, cx),
        };
        let error = self.add.as_ref().and_then(|add| add.error.clone());
        let footer = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("add-back")
                    .label(if step == 0 { copy::CANCEL } else { copy::BACK })
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .disabled(saving || preparing)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        match this.add.as_mut().filter(|add| add.step > 0) {
                            Some(add) => {
                                add.step -= 1;
                                add.error = None;
                                cx.notify();
                            }
                            None => this.close_add(cx),
                        }
                    })),
            )
            .child(
                Button::new("add-next")
                    .label(if step < last {
                        copy::NEXT
                    } else if saving {
                        copy::ADDING
                    } else {
                        copy::ADD_INSTANCE
                    })
                    .size(ButtonSize::Sm)
                    .disabled(saving || preparing)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.next_step(cx))),
            );
        let close = cx.listener(|this, _: &bool, _, cx| this.close_add(cx));
        Some(
            Dialog::new("add-provider")
                .open(true)
                .variant(DialogVariant::Framed)
                .title(copy::ADD_PROVIDER)
                .description(format!(
                    "Add an account or configure a provider on {}.",
                    self.environment_label()
                ))
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(
                    div()
                        .id("add-provider-body")
                        .flex()
                        .flex_col()
                        .gap_3()
                        .px_6()
                        .pb_4()
                        .max_h(px(440.))
                        .overflow_y_scroll()
                        .child(self.steps(step, last))
                        .child(body)
                        .children(error.map(|error| self.dialog_error(error))),
                )
                .footer(footer)
                .into_any_element(),
        )
    }

    fn dialog_error(&self, error: impl Into<SharedString>) -> Div {
        div()
            .text_sm()
            .text_color(self.theme.colors.error_foreground)
            .child(error.into())
    }

    fn steps(&self, step: usize, last: usize) -> Div {
        let names = [copy::PROVIDER, copy::IDENTITY, copy::CONFIG];
        div()
            .flex()
            .gap_4()
            .text_size(self.theme.typography.text_2xs)
            .children(
                names
                    .iter()
                    .take(last + 1)
                    .enumerate()
                    .map(|(index, name)| {
                        div()
                            .text_color(if index == step {
                                self.theme.colors.foreground
                            } else {
                                self.theme.colors.muted_foreground
                            })
                            .child(format!("{}. {name}", index + 1))
                    }),
            )
    }

    fn driver_grid(&self, featured: bool, cx: &mut Context<Self>) -> Div {
        let chosen = self.add.as_ref().map(|add| add.driver.kind);
        let colors = &self.theme.colors;
        let ring = colors.ring;
        let allowed: Vec<_> = DRIVERS
            .iter()
            .filter(|driver| {
                driver.featured == featured
                    && driver.kind != ACP_REGISTRY
                    && rules::driver_allowed(self.config(), driver.kind)
            })
            .collect();
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(allowed.into_iter().map(|driver| {
                let selected = chosen == Some(driver.kind);
                div()
                    .id(SharedString::from(format!("add-driver-{}", driver.kind)))
                    .flex()
                    .items_center()
                    .w(px(216.))
                    .px_3()
                    .py_2()
                    .rounded(self.theme.sizes.radius_lg)
                    .border_1()
                    .border_color(if selected {
                        colors.primary
                    } else {
                        colors.border
                    })
                    .text_sm()
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |style| style.border_color(ring))
                    .role(Role::RadioButton)
                    .aria_label(driver.label)
                    .aria_selected(selected)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.choose_driver(driver, Agent::Search, cx);
                    }))
                    .child(div().flex_1().child(driver.label))
                    .children(driver.badge.map(|badge| {
                        div()
                            .text_size(self.theme.typography.text_2xs)
                            .text_color(colors.warning)
                            .child(badge)
                    }))
            }))
    }

    fn provider_step(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let more = self.add.as_ref().is_some_and(|add| add.more);
        let mut step = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.driver_grid(true, cx))
            .child(
                div().flex().child(
                    Button::new("add-more")
                        .label(if more {
                            copy::SHOW_LESS
                        } else {
                            copy::SHOW_MORE
                        })
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            match this.add.as_mut().filter(|add| add.more) {
                                Some(add) => add.more = false,
                                None => this.show_more(cx),
                            }
                            cx.notify();
                        })),
                ),
            );
        if more {
            step = step.child(self.driver_grid(false, cx));
            if rules::driver_allowed(self.config(), ACP_REGISTRY) {
                step = step.child(self.registry(window, cx));
            }
        }
        let error = self
            .agent_error(cx)
            .filter(|_| self.add.as_ref().is_some_and(|add| add.tried));
        step.children(error.map(|error| self.dialog_error(error)))
            .into_any_element()
    }

    fn registry(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let muted = self.theme.colors.muted_foreground;
        let chosen = self
            .add
            .as_ref()
            .filter(|add| add.is_registry())
            .map(|add| add.agent.clone());
        let pick = |id: &'static str, label: &'static str, agent: Agent| {
            Button::new(id)
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(driver) = driver(ACP_REGISTRY) {
                        this.choose_driver(driver, agent.clone(), cx);
                    }
                }))
        };
        let manually = pick("add-manual", copy::ENTER_MANUALLY, Agent::ById);
        let locally = pick("add-local", copy::LOCAL_COMMAND, Agent::Local);
        let back = pick("add-registry", copy::SEARCH_REGISTRY, Agent::Search);
        let block = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().text_color(muted).child(copy::FROM_REGISTRY));
        if matches!(chosen, Some(Agent::ById | Agent::Local)) {
            return block
                .child(div().flex().child(back))
                .child(self.config_fields(window, cx));
        }
        let query = self.form.draft(
            "add-query",
            TextField::new("", copy::SEARCH_AGENTS),
            window,
            cx,
            |this, _, cx| this.search_agents(cx),
        );
        block
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div().w(px(170.)).child(
                            InputField::new("add-query", query)
                                .size(InputSize::Sm)
                                .aria_label(copy::SEARCH_REGISTRY),
                        ),
                    )
                    .child(
                        IconButton::new("add-search", IconName::Search)
                            .label(copy::SEARCH)
                            .tooltip(copy::SEARCH)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.search_agents(cx)),
                            ),
                    )
                    .child(manually)
                    .child(locally),
            )
            .child(self.agent_list(cx))
    }

    fn agent_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let note = |text: &'static str| {
            div()
                .text_sm()
                .text_color(self.theme.colors.muted_foreground)
                .child(text)
        };
        match self.add.as_ref().and_then(|add| add.agents.as_ref()) {
            None => note(copy::SEARCHING).into_any_element(),
            Some(Err(error)) => self.dialog_error(error.clone()).into_any_element(),
            Some(Ok(agents)) if agents.is_empty() => div()
                .child(note(copy::NO_AGENTS))
                .child(note(copy::BROADER_SEARCH))
                .into_any_element(),
            Some(Ok(agents)) => {
                let agents = agents.clone();
                let height = px(AGENT_ROW * agents.len().min(AGENT_ROWS) as f32);
                uniform_list(
                    "add-agents",
                    agents.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .map(|index| this.agent_row(&agents[index], cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .w_full()
                .h(height)
                .into_any_element()
            }
        }
    }

    fn agent_row(&self, agent: &Value, cx: &mut Context<Self>) -> Div {
        let id = text(agent, "id").unwrap_or_default().to_owned();
        let name = text(agent, "name").unwrap_or(&id).to_owned();
        let preparing = self.add.as_ref().and_then(|add| add.preparing.as_ref());
        let added = is_added(self.config(), &id);
        let label = if added {
            copy::ADDED
        } else if preparing != Some(&id) {
            copy::ADD
        } else if text(agent, "distribution") == Some("binary") {
            copy::DOWNLOADING
        } else {
            copy::PREPARING
        };
        let about = text(agent, "website")
            .or_else(|| text(agent, "repository"))
            .filter(|url| super::auth::is_web_url(url))
            .map(str::to_owned);
        let chosen = agent.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(AGENT_ROW))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(div().truncate().child(name.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_size(self.theme.typography.text_2xs)
                            .text_color(self.theme.colors.muted_foreground)
                            .child(text(agent, "description").unwrap_or_default().to_owned()),
                    ),
            )
            .children(about.map(|url| {
                IconButton::new(format!("add-about-{id}"), IconName::ExternalLink)
                    .label(format!("About {name}"))
                    .tooltip(format!("About {name}"))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconXs)
                    .on_click(move |_, _, cx| cx.open_url(&url))
            }))
            .child(
                Button::new(format!("add-agent-{id}"))
                    .label(label)
                    .aria_label(format!("{label} {name}"))
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(added || preparing.is_some())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.prepare_agent(chosen.clone(), cx);
                    })),
            )
    }

    fn identity_step(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let label = self.add.as_ref().map(default_label).unwrap_or_default();
        let label = self.form.draft(
            "add-label",
            TextField::new(label, copy::LABEL_PLACEHOLDER),
            window,
            cx,
            |this, _, cx| this.next_step(cx),
        );
        let suggested = self.new_id(cx);
        let id = self
            .form
            .draft("add-id", TextField::default(), window, cx, |this, _, cx| {
                this.next_step(cx)
            });
        let color = self.form.draft(
            "add-color",
            TextField::default(),
            window,
            cx,
            |this, _, cx| this.next_step(cx),
        );
        let error = self
            .id_error(cx)
            .filter(|_| self.add.as_ref().is_some_and(|add| add.tried));
        let mut id_row = SettingsRow::new("add-id-row", copy::INSTANCE_ID)
            .description(copy::INSTANCE_ID_DESCRIPTION)
            .control(row_input("add-id", id, copy::INSTANCE_ID, false).w(px(190.)));
        if error.is_none() {
            id_row = id_row.status(suggested);
        }
        div()
            .flex()
            .flex_col()
            .child(
                SettingsRow::new("add-label-row", copy::LABEL)
                    .description(copy::LABEL_DESCRIPTION)
                    .control(row_input("add-label", label, copy::LABEL, false).w(px(190.))),
            )
            .child(id_row)
            .children(error.map(|error| self.dialog_error(error).px_4()))
            .child(
                SettingsRow::new("add-color-row", copy::ACCENT_COLOR)
                    .description(copy::ACCENT_COLOR_DESCRIPTION)
                    .control(row_input("add-color", color, copy::HEX_COLOR, false).w(px(110.))),
            )
            .into_any_element()
    }

    fn config_step(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let is_empty = self
            .add
            .as_ref()
            .is_none_or(|add| add.driver.fields.is_empty());
        if is_empty {
            return div().text_sm().child(copy::NO_CONFIG).into_any_element();
        }
        self.config_fields(window, cx).into_any_element()
    }

    fn config_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some((driver, choices)) = self
            .add
            .as_ref()
            .map(|add| (add.driver, Value::Object(add.choices.clone())))
        else {
            return div();
        };
        let mut rows = div().flex().flex_col();
        for field in config_fields(driver, &choices) {
            // Search, manual and local entry already decide the source of a registry agent.
            if driver.kind == ACP_REGISTRY && field.key == "source" {
                continue;
            }
            let key = format!("add-config-{}", field.key);
            let locked =
                rules::locked(self.config(), driver.kind, &format!("config.{}", field.key));
            let control = if let Control::Select(options) = field.control {
                let selected = text(&choices, field.key)
                    .or_else(|| options.first().map(|(value, _)| *value))
                    .unwrap_or_default()
                    .to_owned();
                let options = options
                    .iter()
                    .map(|(value, label)| SelectOption::new(*value, *label))
                    .collect();
                let state = self.form.select(
                    format!("add-choice-{}", field.key),
                    options,
                    &selected,
                    window,
                    cx,
                    move |this, value, _, cx| {
                        if let Some(add) = &mut this.add {
                            if value.is_empty() {
                                add.choices.shift_remove(field.key);
                            } else {
                                add.choices.insert(field.key.to_owned(), json!(value));
                            }
                        }
                        cx.notify();
                    },
                );
                div().w(px(190.)).child(
                    Select::new(key, state)
                        .size(SelectSize::Sm)
                        .disabled(locked)
                        .aria_label(field.label),
                )
            } else {
                let input = if field.control == Control::Secret {
                    TextField::secret(field.placeholder)
                } else {
                    TextField::new("", field.placeholder)
                };
                let state = self
                    .form
                    .draft(key.clone(), input, window, cx, |this, _, cx| {
                        this.next_step(cx);
                    });
                row_input(key, state, field.label, locked).w(px(190.))
            };
            let mut row =
                SettingsRow::new(format!("add-row-{}", field.key), field.label).control(control);
            if !field.description.is_empty() {
                row = row.description(field.description);
            }
            rows = rows.child(row);
        }
        rows
    }

    fn save_source(&mut self, cx: &mut Context<Self>) {
        let Some(http) = self.add_source.as_ref().map(|source| source.http) else {
            return;
        };
        let url = self.form.value("source-url", cx).trim().to_owned();
        let key = self.form.value("source-key", cx).trim().to_owned();
        let label = self.form.value("source-label", cx).trim().to_owned();
        if !rules::can_add_source(http, &url, &key) {
            return;
        }
        let id = rules::usage_source_id(self.config(), http, &url);
        let mut source = json!({
            "kind": if http { "http" } else { "cliproxy" },
            "url": url,
            "managementKey": key,
            "enabled": true,
        });
        if !label.is_empty() {
            source["label"] = json!(label);
        }
        self.close_source(cx);
        self.patch(json!({ "usageLimitSources": { id: source } }), cx);
    }

    pub(super) fn source_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let http = self.add_source.as_ref()?.http;
        let place = self.environment_label();
        let fields = [
            (
                "source-url",
                if http {
                    copy::ENDPOINT_URL
                } else {
                    copy::HUB_URL
                },
                TextField::new("", copy::URL_PLACEHOLDER),
            ),
            (
                "source-key",
                if http {
                    copy::BEARER_TOKEN
                } else {
                    copy::MANAGEMENT_KEY
                },
                TextField::secret(""),
            ),
            (
                "source-label",
                copy::LABEL_OPTIONAL,
                TextField::new("", copy::LABEL_DEFAULT),
            ),
        ];
        let mut body = div().flex().flex_col().gap_2().px_6().pb_4();
        for (key, label, field) in fields {
            let state = self
                .form
                .draft(key, field, window, cx, |this, _, cx| this.save_source(cx));
            body = body.child(div().text_sm().child(label)).child(
                InputField::new(key, state)
                    .size(InputSize::Sm)
                    .aria_label(label),
            );
        }
        let url = self.form.value("source-url", cx);
        let key = self.form.value("source-key", cx);
        let can_save = rules::can_add_source(http, &url, &key);
        let close = cx.listener(|this, _: &bool, _, cx| this.close_source(cx));
        Some(
            Dialog::new("add-source")
                .open(true)
                .title(if http {
                    copy::ADD_HTTP_TITLE
                } else {
                    copy::ADD_HUB_TITLE
                })
                .description(if http {
                    format!("Read quotas from an endpoint on {place}.")
                } else {
                    format!(
                        "Show the quota of every account the hub pools, next to the providers on {place}. The key stays on that server."
                    )
                })
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("source-cancel")
                                .label(copy::CANCEL)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_source(cx)),
                                ),
                        )
                        .child(
                            Button::new("source-save")
                                .label(if http { copy::ADD_SOURCE } else { copy::ADD_HUB })
                                .size(ButtonSize::Sm)
                                .disabled(!can_save)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.save_source(cx)),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn default_label(add: &AddProvider) -> String {
    match &add.agent {
        Agent::Found(agent) => text(agent, "name").unwrap_or_default().to_owned(),
        Agent::Local => copy::LOCAL_ACP.to_owned(),
        Agent::ById => String::new(),
        Agent::Search => add.driver.label.to_owned(),
    }
}
