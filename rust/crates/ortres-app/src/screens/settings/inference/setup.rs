//! "Use a local model": finds a server, links an agent to it and makes its model the default, as
//! `UseLocalModelDialog.tsx` and `localModelSetup.logic.ts` do.

use gpui_kit::component::input::InputState;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::super::connected::ready_config;
use super::{
    DiscoveredModel, DiscoveredServer, ProviderInfo, copy, health, inference_server_id_from_name,
    local_model_agent_choices, normalize_inference_server_base_url,
};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Dialog, InputField, InputSize,
};

pub struct Closed;

enum Search {
    Searching,
    Failed(String),
    /// The servers and whether every listening port was looked at.
    Done(Vec<Value>, bool),
}

enum Progress {
    Choose,
    Connecting(String),
    Done(Vec<String>, String),
    Incomplete {
        title: String,
        message: String,
        can_retry: bool,
    },
}

/// What connecting writes; a registered server and a linked agent are reused.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub server_id: String,
    pub server_name: String,
    /// The entry to save; `None` when the registered one already fits.
    pub server_config: Option<Value>,
    pub instance_id: String,
    pub mutation: Option<Value>,
}

fn same_address(left: &str, right: &str) -> bool {
    let trim = |url: &str| url.trim().trim_end_matches('/').to_owned();
    trim(left) == trim(right)
}

fn host_and_port(url: &str) -> (String, String) {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let authority = rest.split('/').next().unwrap_or(rest);
    let default = if scheme == "https" { "443" } else { "80" };
    match authority.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host.to_owned(), port.to_owned()),
        _ => (authority.to_owned(), default.to_owned()),
    }
}

fn first_free(
    candidates: &[String],
    taken: &Map<String, Value>,
    decode: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let free = |raw: &str| decode(raw).filter(|id| !taken.contains_key(id));
    let first = candidates.first()?;
    candidates
        .iter()
        .find_map(|raw| free(raw))
        .or_else(|| (2..100).find_map(|suffix| free(&format!("{first}-{suffix}"))))
}

/// `planLocalModelSetup`
pub fn plan(
    settings: &Value,
    server: &Value,
    driver: &str,
    agent: &str,
    machine: &str,
) -> Option<Plan> {
    let none = Map::new();
    let servers = settings["inferenceServers"].as_object().unwrap_or(&none);
    let instances = settings["providerInstances"].as_object().unwrap_or(&none);
    let base_url = server["baseUrl"].as_str()?;
    let registered = server["registeredServerId"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            let at_address = servers.iter().find(|(_, config)| {
                same_address(config["baseUrl"].as_str().unwrap_or_default(), base_url)
            });
            at_address.map(|(id, _)| id.clone())
        })
        .and_then(|id| Some((servers.get(&id)?, id)));
    let (server_id, server_name, server_config) = match registered {
        Some((config, id)) => {
            let name = config["displayName"].as_str().unwrap_or(&id).to_owned();
            let enabled = (config["enabled"] == false).then(|| {
                let mut config = config.clone();
                config["enabled"] = json!(true);
                config
            });
            (id, name, enabled)
        }
        None => {
            let (host, port) = host_and_port(base_url);
            let lower = host.to_ascii_lowercase();
            let loopback = ["localhost", "127.0.0.1", "::1", "[::1]"].contains(&lower.as_str());
            let name = if loopback { machine.to_owned() } else { host };
            let candidates = [name.clone(), format!("{name}-{port}")];
            let id = first_free(&candidates, servers, inference_server_id_from_name)?;
            let shown = if Some(&id) == inference_server_id_from_name(&name).as_ref() {
                name
            } else {
                format!("{name} :{port}")
            };
            let config = json!({
                "displayName": shown,
                "baseUrl": base_url,
                "apiKey": "",
                "enabled": true,
            });
            (id, shown, Some(config))
        }
    };
    let linked = instances.iter().find(|(_, instance)| {
        instance["driver"] == driver && instance["inferenceServerId"] == server_id.as_str()
    });
    let (instance_id, mutation) = match linked {
        Some((id, instance)) => {
            let mutation = (instance["enabled"] == false).then(|| {
                let mut instance = instance.clone();
                instance["enabled"] = json!(true);
                json!({ "operation": "upsert", "instanceId": id, "instance": instance })
            });
            (id.clone(), mutation)
        }
        None => {
            let candidates = [format!("{driver}-{server_id}")];
            let id = first_free(&candidates, instances, |raw| {
                (raw.len() <= 64).then(|| raw.to_owned())
            })?;
            let instance = json!({
                "driver": driver,
                "displayName": format!("{agent} · {server_name}"),
                "inferenceServerId": server_id,
                "enabled": true,
            });
            let mutation = json!({ "operation": "create", "instanceId": id, "instance": instance });
            (id, Some(mutation))
        }
    };
    Some(Plan {
        server_id,
        server_name,
        server_config,
        instance_id,
        mutation,
    })
}

/// `linkedModelSlug`: the entry that goes through the app's gateway comes first.
pub fn linked_model_slug(models: &[Value], server_id: &str, model_id: &str) -> Option<String> {
    let slugs = || models.iter().filter_map(|model| model["slug"].as_str());
    let managed = format!("t3-{server_id}/{model_id}");
    let suffix = format!("/{model_id}");
    slugs()
        .find(|slug| *slug == managed)
        .or_else(|| slugs().find(|slug| *slug == model_id))
        // Another server's gateway entry would send threads to the wrong machine.
        .or_else(|| slugs().find(|slug| !slug.starts_with("t3-") && slug.ends_with(&suffix)))
        .map(str::to_owned)
}

fn background_writing(settings: &Value) -> &'static str {
    if settings["textGenerationModelSelectionExplicit"] == true {
        "the model you chose for it"
    } else if settings["textGenerationFallback"] == "any" {
        "local models first, then any provider"
    } else {
        "local models"
    }
}

fn discovered(server: &Value) -> DiscoveredServer {
    let text = |key: &str| server[key].as_str().map(str::to_owned);
    let models = server["models"].as_array().into_iter().flatten();
    DiscoveredServer {
        base_url: text("baseUrl").unwrap_or_default(),
        engine: text("engine"),
        status: text("status").unwrap_or_default(),
        registered_server_id: text("registeredServerId"),
        api_protocols: server["apiProtocols"].as_array().map(|held| {
            let held = held.iter().filter_map(Value::as_str);
            held.map(str::to_owned).collect()
        }),
        models: models
            .map(|model| DiscoveredModel {
                id: model["id"].as_str().unwrap_or_default().to_owned(),
                context_window: model["servedContextWindow"].as_u64(),
            })
            .collect(),
    }
}

fn providers(config: &Value) -> Vec<ProviderInfo> {
    let providers = config["providers"].as_array().into_iter().flatten();
    providers
        .map(|provider| ProviderInfo {
            driver: provider["driver"].as_str().unwrap_or_default().to_owned(),
            installed: provider["installed"] == true,
            enabled: provider["enabled"] == true,
        })
        .collect()
}

/// A server already in use comes first, so reopening does not suggest a switch.
pub fn default_selection(servers: &[Value]) -> Option<(String, String)> {
    let ready = || servers.iter().filter(|server| server["status"] == "ready");
    let pick = ready()
        .find(|server| server["registeredServerId"].is_string())
        .or_else(|| ready().next())?;
    let model = pick["models"][0]["id"].as_str()?;
    Some((pick["baseUrl"].as_str()?.to_owned(), model.to_owned()))
}

struct Chosen {
    server: Value,
    model: String,
    driver: Option<(String, String)>,
}

pub struct LocalSetup {
    theme: Theme,
    search: Search,
    search_failures: Vec<Value>,
    address: Entity<InputState>,
    address_error: Option<String>,
    picked: Option<(String, String)>,
    driver: Option<String>,
    progress: Progress,
    _live: Subscription,
}

impl EventEmitter<Closed> for LocalSetup {}

fn machine(config: &Value) -> String {
    let label = config["environment"]["label"].as_str();
    label.unwrap_or_default().to_owned()
}

impl LocalSetup {
    pub fn new(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("http://localhost:11434/v1"));
        let mut setup = Self {
            theme,
            search: Search::Searching,
            search_failures: Vec::new(),
            address,
            address_error: None,
            picked: None,
            driver: None,
            progress: Progress::Choose,
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        };
        setup.run_search(None, cx);
        setup
    }

    fn run_search(&mut self, address: Option<String>, cx: &mut Context<Self>) {
        self.search = Search::Searching;
        self.search_failures.clear();
        let input = address
            .as_ref()
            .map_or_else(|| json!({}), |url| json!({ "baseUrl": url }));
        live::call(
            cx,
            "server.discoverInferenceServers",
            input,
            move |this: &mut Self, result, cx| {
                this.search = match result {
                    Ok(value) => {
                        let servers = value["servers"].as_array().cloned().unwrap_or_default();
                        this.search_failures =
                            value["failures"].as_array().cloned().unwrap_or_default();
                        let typed = servers.iter().find(|server| {
                            address.as_deref() == server["baseUrl"].as_str()
                                && server["status"] == "ready"
                        });
                        if let Some(typed) = typed
                            && let Some(model) = typed["models"][0]["id"].as_str()
                        {
                            let url = typed["baseUrl"].as_str().unwrap_or_default();
                            this.picked = Some((url.to_owned(), model.to_owned()));
                        }
                        Search::Done(servers, value["searchedListeningPorts"] == true)
                    }
                    Err(error) => Search::Failed(error.to_string()),
                };
                cx.notify();
            },
        );
    }

    fn check_address(&mut self, cx: &mut Context<Self>) {
        let typed = self.address.read(cx).value().to_string();
        match normalize_inference_server_base_url(&typed) {
            Ok(url) => {
                self.address_error = None;
                self.run_search(Some(url), cx);
            }
            Err(message) => self.address_error = Some(message),
        }
        cx.notify();
    }

    fn servers(&self) -> &[Value] {
        match &self.search {
            Search::Done(servers, _) => servers,
            Search::Searching | Search::Failed(_) => &[],
        }
    }

    fn chosen(&self, config: &Value) -> Option<Chosen> {
        let servers = self.servers();
        let serves = |(url, model): &(String, String)| {
            let server = servers
                .iter()
                .find(|server| server["baseUrl"] == url.as_str())?;
            let mut models = server["models"].as_array().into_iter().flatten();
            models
                .any(|held| held["id"] == model.as_str())
                .then(|| (server.clone(), model.clone()))
        };
        let (server, model) = self
            .picked
            .as_ref()
            .and_then(serves)
            .or_else(|| default_selection(servers).as_ref().and_then(serves))?;
        let choices =
            local_model_agent_choices(&discovered(&server), &providers(config), &machine(config));
        let driver = choices
            .iter()
            .find(|choice| {
                Some(&choice.driver) == self.driver.as_ref() && choice.unavailable_reason.is_none()
            })
            .or_else(|| choices.iter().find(|choice| choice.recommended))
            .map(|choice| (choice.driver.clone(), choice.label.clone()));
        Some(Chosen {
            server,
            model,
            driver,
        })
    }

    fn incomplete(&mut self, title: impl Into<String>, message: impl Into<String>, retry: bool) {
        self.progress = Progress::Incomplete {
            title: title.into(),
            message: message.into(),
            can_retry: retry,
        };
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(config) = ready_config(cx) else {
            return;
        };
        let Some(Chosen {
            server,
            model,
            driver: Some((driver, agent)),
        }) = self.chosen(&config)
        else {
            return;
        };
        let machine = machine(&config);
        let Some(plan) = plan(&config["settings"], &server, &driver, &agent, &machine) else {
            return;
        };
        if plan.server_config.is_none() && plan.mutation.is_none() {
            self.check_server(plan, model, agent, cx);
            return;
        }
        self.progress = Progress::Connecting(copy::SAVING.to_owned());
        let mut patch = json!({});
        if let Some(server) = &plan.server_config {
            let mut servers = Map::new();
            servers.insert(plan.server_id.clone(), server.clone());
            patch = json!({ "inferenceServers": servers });
        }
        let mut input = json!({ "patch": patch });
        if let Some(mutation) = &plan.mutation {
            input["providerInstanceMutation"] = mutation.clone();
        }
        live::call(
            cx,
            "server.updateSettings",
            input,
            move |this: &mut Self, result, cx| {
                match result {
                    Ok(_) => this.check_server(plan, model, agent, cx),
                    Err(error) => {
                        this.incomplete(copy::NOTHING_SAVED, error.to_string(), false);
                    }
                }
                cx.notify();
            },
        );
    }

    fn check_server(&mut self, plan: Plan, model: String, agent: String, cx: &mut Context<Self>) {
        self.progress = Progress::Connecting(format!("Checking {}…", plan.server_name));
        let input = json!({ "id": plan.server_id });
        live::call(
            cx,
            "server.refreshInferenceServers",
            input,
            move |this: &mut Self, result, cx| {
                let checked = result.unwrap_or_default();
                let servers = checked["inferenceServers"].as_array().into_iter().flatten();
                let snapshot = servers
                    .into_iter()
                    .find(|server| server["id"] == plan.server_id.as_str());
                if snapshot.is_some_and(|snapshot| snapshot["status"] == "ready") {
                    this.load_model(plan, model, agent, cx);
                } else {
                    let message = snapshot
                        .and_then(|snapshot| snapshot["message"].as_str())
                        .unwrap_or("It did not answer the check. Start it and try again.");
                    let title = format!("{} is saved but not ready", plan.server_name);
                    this.incomplete(title, message, true);
                }
                cx.notify();
            },
        );
    }

    fn load_model(&mut self, plan: Plan, model: String, agent: String, cx: &mut Context<Self>) {
        self.progress = Progress::Connecting(format!("Loading the models {agent} lists…"));
        let input = json!({ "instanceId": plan.instance_id, "refreshModels": true });
        live::call(
            cx,
            "server.refreshProviders",
            input,
            move |this: &mut Self, result, cx| {
                let answer = result.unwrap_or_default();
                let providers = answer["providers"].as_array().into_iter().flatten();
                let listed = providers
                    .into_iter()
                    .find(|provider| provider["instanceId"] == plan.instance_id.as_str());
                let config = ready_config(cx).unwrap_or_default();
                let machine = machine(&config);
                let name = &plan.server_name;
                if listed.is_some_and(|provider| provider["installed"] == false) {
                    this.incomplete(
                        format!("{agent} is not installed on {machine}"),
                        format!(
                            "{name} is saved and linked. Install {agent}, or pick another agent \
                             and try again."
                        ),
                        true,
                    );
                    cx.notify();
                    return;
                }
                let models = listed.and_then(|provider| provider["models"].as_array());
                let models = models.map_or(&[][..], Vec::as_slice);
                let Some(slug) = linked_model_slug(models, &plan.server_id, &model) else {
                    this.incomplete(
                        format!("{agent} does not list {model} yet"),
                        format!(
                            "{agent} is linked to {name}, but its model list has not caught up. \
                             Try again in a moment."
                        ),
                        true,
                    );
                    cx.notify();
                    return;
                };
                this.save_default(plan, slug, model, agent, cx);
                cx.notify();
            },
        );
    }

    fn save_default(
        &mut self,
        plan: Plan,
        slug: String,
        model: String,
        agent: String,
        cx: &mut Context<Self>,
    ) {
        let selection = json!({ "instanceId": plan.instance_id, "model": slug });
        let input = json!({ "patch": { "defaultModelSelection": selection } });
        live::call(
            cx,
            "server.updateSettings",
            input,
            move |this: &mut Self, result, cx| {
                if let Err(error) = result {
                    this.incomplete(copy::DEFAULT_MODEL_NOT_SAVED, error.to_string(), true);
                } else {
                    let config = ready_config(cx).unwrap_or_default();
                    let lines = vec![
                        format!("Model server: {}", plan.server_name),
                        format!("Agent: {agent}"),
                        format!("New threads on {} use {model}", machine(&config)),
                    ];
                    let note = format!(
                        "Background writing (titles, commit messages, pull request text) uses {}.",
                        background_writing(&config["settings"])
                    );
                    this.progress = Progress::Done(lines, note);
                }
                cx.notify();
            },
        );
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                on_click(this, cx);
                cx.notify();
            }))
    }

    fn muted(&self, words: impl Into<SharedString>) -> Div {
        div()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(words.into())
    }

    fn found(&self, config: &Value, chosen: Option<&Chosen>, cx: &mut Context<Self>) -> Div {
        let machine = machine(config);
        let column = div().flex().flex_col().gap_2();
        let servers = match &self.search {
            Search::Searching => {
                let words = format!("Looking for model servers on {machine}…");
                return column.child(self.muted(words));
            }
            Search::Failed(message) => {
                let words = div().text_xs().text_color(self.theme.colors.error);
                return column.child(words.child(message.clone()));
            }
            Search::Done(servers, ports) if servers.is_empty() => {
                let place = if *ports { "." } else { " at the usual ports." };
                let mut words = column.child(self.muted(format!(
                    "No model server answered on {machine}{place} Start one, or enter its \
                     address below."
                )));
                for failure in &self.search_failures {
                    let line = format!(
                        "{}: {}",
                        failure["baseUrl"].as_str().unwrap_or_default(),
                        failure["reason"].as_str().unwrap_or("did not answer")
                    );
                    words = words.child(
                        div()
                            .text_xs()
                            .text_color(self.theme.colors.error)
                            .child(line),
                    );
                }
                return words;
            }
            Search::Done(servers, _) => servers,
        };
        let mut column = column;
        for (index, server) in servers.iter().enumerate() {
            let url = server["baseUrl"].as_str().unwrap_or_default().to_owned();
            let heading = match server["engine"].as_str() {
                Some(engine) => format!("{engine} · {url}"),
                None => url.clone(),
            };
            let mut top = div().flex().flex_wrap().items_center().gap_1p5();
            top = top.child(self.muted(heading));
            if let Some(id) = server["registeredServerId"].as_str() {
                let held = &config["settings"]["inferenceServers"][id]["displayName"];
                let name = held.as_str().unwrap_or(id);
                let badge = Badge::new(
                    SharedString::from(format!("setup-added-{index}")),
                    format!("Added as {name}"),
                );
                top = top.child(badge.variant(BadgeVariant::Outline));
            }
            let needs_key = server["status"] == "needs-key";
            if needs_key {
                let badge = Badge::new(
                    SharedString::from(format!("setup-key-{index}")),
                    "Needs an API key",
                );
                top = top.child(badge.variant(BadgeVariant::Warning));
            }
            let mut card = div()
                .flex()
                .flex_col()
                .items_start()
                .gap_1p5()
                .p_2p5()
                .border_1()
                .border_color(self.theme.colors.border)
                .rounded(self.theme.sizes.radius_md)
                .child(top);
            if needs_key {
                card = card.child(self.muted(
                    "It answered, but lists its models only with a key. Add it in Settings, \
                     Inference, with its key.",
                ));
            } else {
                for model in server["models"].as_array().into_iter().flatten() {
                    let id = model["id"].as_str().unwrap_or_default().to_owned();
                    let selected = chosen.is_some_and(|chosen| {
                        chosen.model == id && chosen.server["baseUrl"] == url.as_str()
                    });
                    let label = match health::model_context(model) {
                        Some(context) => format!("{id} · {context}"),
                        None => id.clone(),
                    };
                    let picked = (url.clone(), id.clone());
                    card = card.child(self.button(
                        SharedString::from(format!("setup-model-{index}-{id}")),
                        label,
                        if selected {
                            ButtonVariant::Secondary
                        } else {
                            ButtonVariant::Ghost
                        },
                        move |this, _| this.picked = Some(picked.clone()),
                        cx,
                    ));
                }
            }
            column = column.child(card);
        }
        for failure in &self.search_failures {
            let line = format!(
                "{}: {}",
                failure["baseUrl"].as_str().unwrap_or_default(),
                failure["reason"].as_str().unwrap_or("did not answer")
            );
            column = column.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.error)
                    .child(line),
            );
        }
        column
    }

    fn agents(&self, config: &Value, chosen: &Chosen, cx: &mut Context<Self>) -> Div {
        let machine = machine(config);
        let choices =
            local_model_agent_choices(&discovered(&chosen.server), &providers(config), &machine);
        let mut column = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_sm().child(copy::AGENT));
        for choice in choices {
            let selected = chosen
                .driver
                .as_ref()
                .is_some_and(|(driver, _)| *driver == choice.driver);
            let driver = choice.driver.clone();
            let pick = self
                .button(
                    SharedString::from(format!("setup-agent-{}", choice.driver)),
                    choice.label.clone(),
                    if selected {
                        ButtonVariant::Secondary
                    } else {
                        ButtonVariant::Outline
                    },
                    move |this, _| this.driver = Some(driver.clone()),
                    cx,
                )
                .disabled(choice.unavailable_reason.is_some());
            let mut top = div().flex().items_center().gap_1p5().child(pick);
            if choice.recommended {
                let id = SharedString::from(format!("setup-recommended-{}", choice.driver));
                let badge = Badge::new(id, copy::RECOMMENDED);
                top = top.child(badge.variant(BadgeVariant::Success));
            }
            if choice.experimental {
                let id = SharedString::from(format!("setup-experimental-{}", choice.driver));
                let badge = Badge::new(id, copy::EXPERIMENTAL);
                top = top.child(badge.variant(BadgeVariant::Outline));
            }
            let mut row = div().flex().flex_col().gap_0p5().child(top);
            if let Some(reason) = choice.unavailable_reason {
                row = row.child(self.muted(reason));
            } else if choice.unchecked {
                let words = format!("Not set up on {machine} yet; checked when you connect.");
                row = row.child(self.muted(words));
            }
            column = column.child(row);
        }
        column
    }

    fn choose(&self, config: &Value, cx: &mut Context<Self>) -> Div {
        let chosen = self.chosen(config);
        let machine = machine(config);
        let mut body = div().flex().flex_col().gap_4();
        if let Progress::Incomplete { title, message, .. } = &self.progress {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .p_2p5()
                    .border_1()
                    .border_color(self.theme.colors.warning)
                    .rounded(self.theme.sizes.radius_md)
                    .child(div().text_sm().child(title.clone()))
                    .child(self.muted(message.clone())),
            );
        }
        let again = self
            .button(
                "setup-search",
                copy::SEARCH_AGAIN,
                ButtonVariant::GhostMuted,
                |this, cx| this.run_search(None, cx),
                cx,
            )
            .disabled(matches!(self.search, Search::Searching));
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .child(format!("Inference servers on {machine}")),
            )
            .child(again);
        let check = self
            .button(
                "setup-check",
                copy::CHECK,
                ButtonVariant::Outline,
                |this, cx| this.check_address(cx),
                cx,
            )
            .disabled(matches!(self.search, Search::Searching));
        let field = InputField::new("setup-address", self.address.clone())
            .size(InputSize::Sm)
            .invalid(self.address_error.is_some())
            .aria_label(copy::OR_ENTER_ADDRESS);
        let mut address = div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(div().text_xs().child(copy::OR_ENTER_ADDRESS))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(field))
                    .child(check),
            );
        if let Some(error) = &self.address_error {
            let words = div().text_xs().text_color(self.theme.colors.error);
            address = address.child(words.child(error.clone()));
        }
        body = body
            .child(heading)
            .child(self.found(config, chosen.as_ref(), cx))
            .child(address);
        let Some(chosen) = chosen else {
            return body;
        };
        body = body.child(self.agents(config, &chosen, cx));
        if let Some((driver, agent)) = &chosen.driver
            && let Some(plan) = plan(&config["settings"], &chosen.server, driver, agent, &machine)
        {
            let server = if plan.server_config.is_none() {
                format!("use the model server {}", plan.server_name)
            } else {
                format!("add the model server {}", plan.server_name)
            };
            let link = if plan.mutation.is_none() {
                format!("use {agent}, already linked to it")
            } else {
                format!("link {agent} to it")
            };
            body = body.child(self.muted(format!(
                "On {machine}: {server}, {link}, and make {} the default for new threads.",
                chosen.model
            )));
        }
        body
    }
}

impl Render for LocalSetup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = ready_config(cx).unwrap_or_default();
        let machine = machine(&config);
        let busy = matches!(self.progress, Progress::Connecting(_));
        let body = match &self.progress {
            Progress::Done(lines, note) => {
                let mut body = div().flex().flex_col().gap_2();
                for line in lines {
                    body = body.child(div().text_sm().child(line.clone()));
                }
                body.child(self.muted(note.clone()))
            }
            Progress::Connecting(message) => div().child(self.muted(message.clone())),
            Progress::Choose | Progress::Incomplete { .. } => self.choose(&config, cx),
        };
        let mut footer = div().flex().justify_end().gap_2();
        if matches!(self.progress, Progress::Done(..)) {
            footer = footer.child(self.button(
                "setup-done",
                copy::DONE,
                ButtonVariant::Default,
                |_, cx| cx.emit(Closed),
                cx,
            ));
        } else {
            let ready = self.chosen(&config).is_some_and(|chosen| {
                chosen.driver.is_some() && chosen.server["status"] == "ready"
            });
            let retry = matches!(
                self.progress,
                Progress::Incomplete {
                    can_retry: true,
                    ..
                }
            );
            let cancel = self
                .button(
                    "setup-cancel",
                    copy::CANCEL,
                    ButtonVariant::Outline,
                    |_, cx| cx.emit(Closed),
                    cx,
                )
                .disabled(busy);
            let connect = self
                .button(
                    "setup-connect",
                    if retry {
                        copy::TRY_AGAIN
                    } else {
                        copy::USE_THIS_MODEL
                    },
                    ButtonVariant::Default,
                    |this, cx| this.connect(cx),
                    cx,
                )
                .disabled(busy || !ready);
            footer = footer.child(cancel).child(connect);
        }
        let close = cx.listener(move |_, open: &bool, _: &mut Window, cx| {
            if !*open && !busy {
                cx.emit(Closed);
            }
        });
        Dialog::new("local-setup-dialog")
            .open(true)
            .dismissible(!busy)
            .title(copy::USE_LOCAL_MODEL)
            .description(format!(
                "Find a model server on {machine} (Ollama, LM Studio, llama.cpp, vLLM, SGLang, \
                 TensorFold) and run new threads on it. Nothing leaves your hardware."
            ))
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(
                div()
                    .id("local-setup-body")
                    .max_h(px(440.))
                    .overflow_y_scroll()
                    .px_6()
                    .pb_4()
                    .child(body),
            )
            .footer(footer)
    }
}
