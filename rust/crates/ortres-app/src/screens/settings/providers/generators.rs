//! Text generators: model APIs that only write text. The rows, the two-step dialog that adds or
//! edits one, and its model list. Follows `TextGeneratorsSettings.tsx` and `textGenerators.ts`.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::connected::{Notice, TextField, list, text, update_settings};
use super::super::inference::secret;
use super::super::model_choice::offered;
use super::strings as copy;
use super::{ProvidersScreen, Question};
use crate::live;
use crate::ui::BrandIcon;
use crate::ui::button::{Button, ButtonSize, ButtonVariant};
use crate::ui::dialog::Dialog;
use crate::ui::input::{InputField, InputSize};
use crate::ui::loading::Spinner;
use crate::ui::settings::{SettingsRow, SettingsSection};
use crate::ui::{ActionMenu, Choice, Switch};

struct Preset {
    id: &'static str,
    label: &'static str,
    kind: &'static str,
    base_url: &'static str,
}

const fn preset(
    id: &'static str,
    label: &'static str,
    kind: &'static str,
    base_url: &'static str,
) -> Preset {
    Preset {
        id,
        label,
        kind,
        base_url,
    }
}

const COMPATIBLE: &str = "openaiCompatible";
const CUSTOM: &str = "custom";

const PRESETS: [Preset; 5] = [
    preset("openai", "OpenAI", COMPATIBLE, "https://api.openai.com/v1"),
    preset(
        "openrouter",
        "OpenRouter",
        COMPATIBLE,
        "https://openrouter.ai/api/v1",
    ),
    preset(
        "llmgateway",
        "LLM Gateway",
        COMPATIBLE,
        "https://api.llmgateway.io/v1",
    ),
    preset(
        "anthropic",
        "Anthropic",
        "anthropic",
        "https://api.anthropic.com/v1",
    ),
    preset(CUSTOM, "Custom (OpenAI-compatible)", COMPATIBLE, ""),
];

/// The text tasks a generator can write, in the order the settings pages show them.
const TASKS: [(&str, &str); 3] = [
    (
        "textGenerationModelSelection",
        "Thread titles and other generated text",
    ),
    (
        "sourceControlWriterModelSelection",
        "Commit messages, pull requests, and branch names",
    ),
    (
        "speechPostProcessingModelSelection",
        "Voice transcript cleanup",
    ),
];

/// A longer model list gets a search field.
const SEARCHED_ABOVE: usize = 8;

/// Whether a model is one of those searched for; `needle` is in lower case.
pub(super) fn matches_model(id: &str, name: &str, needle: &str) -> bool {
    id.to_lowercase().contains(needle) || name.to_lowercase().contains(needle)
}

/// The open add or edit dialog.
pub(super) struct Wizard {
    /// The saved generator being edited; a new one gets its id when it is first saved.
    id: Option<String>,
    existing: Option<Value>,
    preset: usize,
    /// The secret provider the key is read from; `None` for a typed value.
    source: Option<String>,
    /// "Use it", after the service answered.
    connected: Option<Vec<(String, String)>>,
    checking: bool,
    error: Option<String>,
}

/// The open model list of one generator.
pub(super) struct ModelList {
    id: String,
    name: String,
    models: Option<Result<Vec<(String, String)>, String>>,
    refreshing: bool,
    search: Option<(Entity<InputState>, Subscription)>,
}

#[derive(Default)]
pub(super) struct Generators {
    pub wizard: Option<Wizard>,
    pub viewing: Option<ModelList>,
    /// Per task, the model last tried and what it answered; `None` while it runs.
    tests: HashMap<&'static str, (String, Option<Result<(), String>>)>,
}

/// `textGeneratorBrand`: whose mark stands for a generator.
pub(super) fn brand(kind: &str, base_url: &str) -> &'static str {
    if kind == "anthropic" {
        return "anthropic";
    }
    let authority = host(base_url);
    let (name, port) = authority.split_once(':').unwrap_or((authority, ""));
    let under = |domain: &str| {
        name == domain
            || name
                .strip_suffix(domain)
                .is_some_and(|it| it.ends_with('.'))
    };
    if under("openrouter.ai") {
        "openrouter"
    } else if under("llmgateway.io") {
        "llmgateway"
    } else if name == "api.openai.com" {
        "openai"
    } else if port == "11434" || name.contains("ollama") {
        "ollama"
    } else {
        "openaiCompatible"
    }
}

/// The brand's mark, or a server for an endpoint of no known brand.
fn mark(brand: &str, size: f32) -> AnyElement {
    match BrandIcon::of(brand) {
        Some(icon) => icon.size(px(size)).into_any_element(),
        None => Icon::new(IconName::Server)
            .with_size(Size::Size(px(size)))
            .into_any_element(),
    }
}

fn host(base_url: &str) -> &str {
    let rest = base_url.split_once("://").map_or(base_url, |it| it.1);
    rest.split('/').next().unwrap_or(rest)
}

/// Whether the server takes this address: a web address without sign-in, query or fragment.
pub(super) fn accepts_base_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|rest| !host(rest).is_empty() && !host(rest).contains('@'))
        && !url.contains(['?', '#', ' '])
        && url.len() <= 2048
}

pub(super) fn display_name(config: &Value) -> String {
    if let Some(label) = text(config, "label") {
        return label.to_owned();
    }
    let base_url = text(config, "baseUrl").unwrap_or_default();
    PRESETS
        .iter()
        .find(|it| it.base_url == base_url && Some(it.kind) == text(config, "kind"))
        .map_or_else(|| host(base_url).to_owned(), |it| it.label.to_owned())
}

/// The first free id starting from `base`.
pub(super) fn next_id(config: &Value, base: &str) -> String {
    let settings = &config["settings"];
    let is_taken = |id: &str| {
        settings["providerInstances"].get(id).is_some()
            || settings["textGenerators"].get(id).is_some()
            || super::drivers::driver(id).is_some()
            || list(config, "providers")
                .iter()
                .any(|provider| text(provider, "instanceId") == Some(id))
    };
    let mut id = base.to_owned();
    let mut suffix = 2;
    while is_taken(&id) {
        id = format!("{base}-{suffix}");
        suffix += 1;
    }
    id
}

fn models_of(answer: &Value) -> Vec<(String, String)> {
    list(answer, "models")
        .iter()
        .filter_map(|model| {
            let id = text(model, "id")?;
            Some((id.to_owned(), text(model, "name").unwrap_or(id).to_owned()))
        })
        .collect()
}

impl ProvidersScreen {
    fn generator(&self, id: &str) -> Option<&Value> {
        self.settings().get("textGenerators")?.get(id)
    }

    pub(super) fn generator_name(&self, id: &str) -> String {
        self.generator(id).map_or_else(String::new, display_name)
    }

    pub(super) fn save_generator(&mut self, id: &str, config: Value, cx: &mut Context<Self>) {
        let patch = json!({ "textGenerators": { id: config } });
        update_settings(cx, patch, |this, result, cx| {
            if let Err(error) = result {
                this.notice = Some(Notice::error(copy::NOT_SAVED, error));
                cx.notify();
            }
        });
    }

    fn open_wizard(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.form.forget("generator-");
        let existing = id.as_deref().and_then(|id| self.generator(id).cloned());
        let source = existing
            .as_ref()
            .and_then(|it| text(&it["apiKey"], "provider"))
            .map(str::to_owned);
        self.generators.wizard = Some(Wizard {
            source,
            id,
            existing,
            preset: 0,
            connected: None,
            checking: false,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn close_generator_dialogs(&mut self, cx: &mut Context<Self>) {
        self.generators.wizard = None;
        self.generators.viewing = None;
        self.form.forget("generator-");
        cx.notify();
    }

    /// The settings the dialog holds, if the service can be asked with them.
    fn drafted(&self, cx: &App) -> Option<Value> {
        let wizard = self.generators.wizard.as_ref()?;
        let preset = PRESETS.get(wizard.preset)?;
        let existing = wizard.existing.as_ref();
        let typed = |key: &str| self.form.value(key, cx).trim().to_owned();
        let base_url = if self.form.has("generator-url") {
            typed("generator-url")
        } else {
            existing
                .and_then(|it| text(it, "baseUrl"))
                .unwrap_or(preset.base_url)
                .to_owned()
        };
        let key = typed("generator-key");
        let source = wizard.source.as_deref();
        let held = existing.map(|it| &it["apiKey"]);
        let had_reference = held.is_some_and(|it| it["provider"].is_string());
        let reference = if self.form.has("generator-reference") {
            typed("generator-reference")
        } else {
            held.and_then(|it| text(it, "reference"))
                .unwrap_or_default()
                .to_owned()
        };
        if !accepts_base_url(&base_url)
            || (source.is_some() && reference.is_empty())
            || (existing.is_none() && preset.id != CUSTOM && source.is_none() && key.is_empty())
        {
            return None;
        }
        // A saved key arrives redacted; sending the marker back keeps it.
        let typed_key = if source.is_some() { "" } else { key.as_str() };
        let api_key = secret::key_override(source, &reference, typed_key, had_reference)
            .unwrap_or_else(|| match (key.is_empty(), held) {
                (true, Some(held)) => held.clone(),
                _ => json!(key),
            });
        let kind = existing
            .and_then(|it| text(it, "kind"))
            .unwrap_or(preset.kind);
        let enabled = existing.is_none_or(|it| it["enabled"] != false);
        let mut config =
            json!({ "kind": kind, "baseUrl": base_url, "apiKey": api_key, "enabled": enabled });
        let label = typed("generator-label");
        if !label.is_empty() {
            config["label"] = json!(label);
        }
        Some(config)
    }

    /// Checks the settings by listing the service's models, then saves the generator.
    fn connect_generator(&mut self, cx: &mut Context<Self>) {
        let Some(config) = self.drafted(cx) else {
            return;
        };
        let new_id = {
            let Some(wizard) = self.generators.wizard.as_ref().filter(|it| !it.checking) else {
                return;
            };
            wizard.id.clone().unwrap_or_else(|| {
                let base = PRESETS.get(wizard.preset).map_or(CUSTOM, |it| it.id);
                next_id(self.config(), base)
            })
        };
        if let Some(wizard) = &mut self.generators.wizard {
            wizard.checking = true;
            wizard.error = None;
        }
        let input = json!({ "id": new_id, "config": config });
        live::call(
            cx,
            "server.listTextGeneratorModels",
            input,
            move |this, result, cx| {
                let Some(wizard) = this.generators.wizard.as_mut().filter(|it| it.checking) else {
                    return;
                };
                wizard.checking = false;
                match result {
                    Ok(answer) => {
                        wizard.id = Some(new_id.clone());
                        wizard.existing = Some(config.clone());
                        wizard.connected = Some(models_of(&answer));
                        this.save_generator(&new_id, config, cx);
                    }
                    Err(error) => wizard.error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn list_models(&mut self, id: String, refresh: bool, cx: &mut Context<Self>) {
        let name = self.generator_name(&id);
        let kept = self
            .generators
            .viewing
            .take()
            .filter(|it| refresh && it.id == id)
            .and_then(|it| it.models);
        self.generators.viewing = Some(ModelList {
            id: id.clone(),
            name,
            models: kept,
            refreshing: refresh,
            search: None,
        });
        let input = json!({ "id": id, "refresh": refresh });
        live::call(
            cx,
            "server.listTextGeneratorModels",
            input,
            move |this, result, cx| {
                let Some(open) = this.generators.viewing.as_mut().filter(|it| it.id == id) else {
                    return;
                };
                open.refreshing = false;
                match result {
                    Ok(answer) => open.models = Some(Ok(models_of(&answer))),
                    Err(error) if refresh => {
                        let title = format!("Couldn't load {} models", open.name);
                        this.notice = Some(Notice::error(title, error));
                    }
                    Err(error) => open.models = Some(Err(error.to_string())),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Has the model of one task answer a tiny prompt.
    fn test_model(
        &mut self,
        task: &'static str,
        instance: String,
        model: String,
        cx: &mut Context<Self>,
    ) {
        let tried = format!("{instance}:{model}");
        self.generators.tests.insert(task, (tried.clone(), None));
        let input = json!({ "id": instance, "test": true, "model": model });
        live::call(
            cx,
            "server.listTextGeneratorModels",
            input,
            move |this, result, cx| {
                let answer = result.map(|_| ()).map_err(|error| error.to_string());
                this.generators.tests.insert(task, (tried, Some(answer)));
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn generators_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let writes = self.can_write;
        let mut section = SettingsSection::new("text-generators", copy::TEXT_GENERATORS);
        if writes {
            section = section.header_action(
                Button::new("generator-add")
                    .icon(IconName::Plus)
                    .label(copy::ADD_GENERATOR)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.open_wizard(None, cx)),
                    ),
            );
        }
        let saved = self.settings()["textGenerators"].as_object();
        if saved.is_none_or(serde_json::Map::is_empty) {
            return section.child(
                SettingsRow::new("generators-none", copy::NO_GENERATORS)
                    .description(copy::NO_GENERATORS_DESCRIPTION),
            );
        }
        for (id, config) in saved.into_iter().flatten() {
            let name = display_name(config);
            let enabled = config["enabled"] != false;
            let address = text(config, "baseUrl").unwrap_or_default();
            let address = address.split_once("://").map_or(address, |it| it.1);
            let off = if enabled { "" } else { "Off · " };
            let kind = text(config, "kind").unwrap_or_default();
            let base_url = text(config, "baseUrl").unwrap_or_default();
            let mut row = SettingsRow::new(format!("generator-{id}"), name.clone())
                .title_prefix(mark(brand(kind, base_url), 16.))
                .description(format!("{off}{address}"));
            if writes {
                let screen = cx.weak_entity();
                let (edit, show, remove) = (id.clone(), id.clone(), id.clone());
                let (on_edit, on_show, on_remove) = (screen.clone(), screen.clone(), screen);
                let mut menu = ActionMenu::new(
                    format!("generator-menu-{id}"),
                    format!("More actions for {name}"),
                )
                .item(copy::EDIT, move |_, cx| {
                    let _ = on_edit.update(cx, |this, cx| {
                        this.open_wizard(Some(edit.clone()), cx);
                    });
                });
                menu = if enabled {
                    menu.item(copy::SHOW_MODELS, move |_, cx| {
                        let _ = on_show.update(cx, |this, cx| {
                            this.list_models(show.clone(), false, cx);
                        });
                    })
                } else {
                    menu.disabled_item(copy::SHOW_MODELS)
                };
                menu = menu.item(copy::REMOVE, move |_, cx| {
                    let _ = on_remove.update(cx, |this, cx| {
                        this.question = Some(Question::RemoveGenerator(remove.clone()));
                        cx.notify();
                    });
                });
                let (id, config) = (id.clone(), config.clone());
                let switch = Switch::new(format!("generator-on-{id}"))
                    .checked(enabled)
                    .aria_label(format!("Enable {name}"))
                    .on_change(cx.listener(move |this, next: &bool, _, cx| {
                        let mut config = config.clone();
                        config["enabled"] = json!(next);
                        this.save_generator(&id, config, cx);
                    }));
                row = row.control(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(menu)
                        .child(switch),
                );
            }
            section = section.child(row);
        }
        section
    }

    fn connect_step(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        use gpui_kit::component::ActiveTheme as _;
        let Some(wizard) = &self.generators.wizard else {
            return div();
        };
        let (preset_at, existing, checking) =
            (wizard.preset, wizard.existing.clone(), wizard.checking);
        let error = wizard.error.clone();
        let source = wizard.source.clone();
        let reference = existing
            .as_ref()
            .and_then(|it| text(&it["apiKey"], "reference"))
            .unwrap_or_default()
            .to_owned();
        let Some(preset) = PRESETS.get(preset_at) else {
            return div();
        };
        let mut body = div().flex().flex_col().gap_4().px_6().pb_4().text_sm();
        if existing.is_none() {
            let colors = &self.theme.colors;
            let (primary, border, ring, hover) =
                (colors.primary, colors.border, colors.ring, colors.accent);
            let services = PRESETS.iter().enumerate().map(|(at, service)| {
                let selected = at == preset_at;
                let label = if service.id == CUSTOM {
                    "Custom"
                } else {
                    service.label
                };
                let logo = brand(service.kind, service.base_url);
                div()
                    .id(SharedString::from(format!(
                        "generator-service-{}",
                        service.id
                    )))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .w(px(104.))
                    .px_2()
                    .py_3()
                    .rounded_lg()
                    .border_1()
                    .text_center()
                    .border_color(if selected { primary } else { border })
                    .when(selected, |it| it.bg(primary.opacity(0.05)))
                    .when(!selected, |it| {
                        it.text_color(colors.muted_foreground)
                            .hover(move |style| style.bg(hover.opacity(0.5)))
                    })
                    .cursor_pointer()
                    .tab_index(0)
                    .focus_visible(move |style| style.border_color(ring))
                    .role(Role::RadioButton)
                    .aria_label(label)
                    .aria_selected(selected)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(wizard) = &mut this.generators.wizard {
                            if wizard.checking {
                                return;
                            }
                            wizard.preset = at;
                            wizard.error = None;
                        }
                        // The address of the last service does not belong to this one.
                        this.form.forget("generator-url");
                        cx.notify();
                    }))
                    .child(mark(logo, 20.))
                    .child(label)
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(copy::SERVICE)
                    .child(div().flex().flex_wrap().gap_2().children(services)),
            );
        }
        let saved_url = existing.as_ref().and_then(|it| text(it, "baseUrl"));
        let shows_url = match saved_url {
            None => preset.id == CUSTOM,
            Some(url) => !PRESETS.iter().any(|it| it.base_url == url),
        };
        let key_required = existing.is_none() && preset.id != CUSTOM;
        let placeholder = if existing.is_none() && preset.id == CUSTOM {
            "e.g. My local model".to_owned()
        } else {
            existing
                .as_ref()
                .map_or_else(|| preset.label.to_owned(), display_name)
        };
        let fields = [
            (
                "generator-url",
                copy::BASE_URL,
                TextField::new(
                    saved_url.unwrap_or_default().to_owned(),
                    "http://localhost:11434/v1",
                ),
                shows_url,
            ),
            (
                "generator-key",
                if key_required {
                    copy::API_KEY
                } else {
                    copy::API_KEY_OPTIONAL
                },
                TextField::secret(""),
                true,
            ),
            (
                "generator-label",
                copy::NAME_OPTIONAL,
                TextField::new(
                    existing
                        .as_ref()
                        .and_then(|it| text(it, "label"))
                        .unwrap_or_default()
                        .to_owned(),
                    placeholder,
                ),
                true,
            ),
        ];
        let sources = secret::sources(self.config());
        let held = source.clone().unwrap_or_default();
        for (key, label, field, shown) in fields {
            if !shown {
                continue;
            }
            let offers = key == "generator-key" && (!sources.is_empty() || !held.is_empty());
            let choice = offers.then(|| {
                let known = held.is_empty() || sources.iter().any(|(id, _)| *id == held);
                let unknown = (!known).then(|| (held.clone(), held.clone()));
                Choice::new("generator-key-source", held.clone())
                    .options(
                        std::iter::once((String::new(), copy::KEY_VALUE.to_owned()))
                            .chain(sources.clone())
                            .chain(unknown),
                    )
                    .aria_label(copy::KEY_SOURCE)
                    .disabled(checking)
                    .on_pick(cx.listener(|this, value: &SharedString, _, cx| {
                        if let Some(wizard) = &mut this.generators.wizard {
                            wizard.source = (!value.is_empty()).then(|| value.to_string());
                            wizard.error = None;
                            cx.notify();
                        }
                    }))
            });
            // With a provider picked, the field takes the reference instead of the key.
            let (key, field) = match (key, source.is_some()) {
                ("generator-key", true) => {
                    ("generator-reference", TextField::new(reference.clone(), ""))
                }
                _ => (key, field),
            };
            let state = self.form.draft(key, field, window, cx, |this, _, cx| {
                this.connect_generator(cx);
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1p5()
                    .child(label)
                    .children(choice)
                    .child(
                        div().w_full().child(
                            InputField::new(key, state)
                                .size(InputSize::Sm)
                                .disabled(checking)
                                .aria_label(label),
                        ),
                    ),
            );
        }
        body.children(error.map(|error| div().text_color(cx.theme().danger).child(error)))
    }

    fn use_step(&self, models: &[(String, String)], cx: &mut Context<Self>) -> Div {
        use gpui_kit::component::ActiveTheme as _;
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let id = self
            .generators
            .wizard
            .as_ref()
            .and_then(|it| it.id.clone())
            .unwrap_or_default();
        let name = self
            .generators
            .wizard
            .as_ref()
            .and_then(|it| it.existing.as_ref())
            .map(display_name)
            .unwrap_or_default();
        let count = models.len();
        let noun = if count == 1 { "model" } else { "models" };
        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .px_6()
            .pb_4()
            .text_sm()
            .child(div().text_color(muted).child(format!(
                "{name} is connected and lists {count} {noun}. Switch any of these to it, or keep what they use now."
            )));
        for (task, label) in TASKS {
            let settings = self.settings();
            let own = settings.get(task).filter(|it| !it.is_null());
            let selection = own.or_else(|| settings.get("textGenerationModelSelection"));
            let instance = selection.and_then(|it| text(it, "instanceId"));
            let model = selection.and_then(|it| text(it, "model"));
            let (instance, model) = (
                instance.unwrap_or_default().to_owned(),
                model.unwrap_or_default().to_owned(),
            );
            let value = format!("{instance}\n{model}");
            let mut options = offered(self.config(), selection, true);
            for (slug, shown) in models {
                let option = format!("{id}\n{slug}");
                match options.iter_mut().find(|(it, _)| *it == option) {
                    Some(found) => found.1 = format!("{name} · {shown}"),
                    None => options.push((option, format!("{name} · {shown}"))),
                }
            }
            let tried = format!("{instance}:{model}");
            let test = self.generators.tests.get(task).filter(|it| it.0 == tried);
            let line = match test.map(|it| &it.1) {
                Some(Some(Err(error))) => Some((error.clone(), danger)),
                Some(Some(Ok(()))) => Some((format!("{model} answered. It works."), muted)),
                _ => own
                    .is_none()
                    .then(|| (copy::FOLLOWS_TEXT_MODEL.to_owned(), muted)),
            };
            let testing = matches!(test, Some((_, None)));
            let screen = cx.weak_entity();
            let picker = Choice::new(format!("generator-task-{task}"), value)
                .options(options)
                .aria_label(label)
                .on_pick(move |picked, _, cx| {
                    let Some((instance, model)) = picked.split_once('\n') else {
                        return;
                    };
                    let patch = json!({ task: { "instanceId": instance, "model": model } });
                    let _ = screen.update(cx, |_, cx| {
                        update_settings(cx, patch, |this: &mut Self, result, cx| {
                            if let Err(error) = result {
                                this.notice = Some(Notice::error(copy::NOT_SAVED, error));
                                cx.notify();
                            }
                        });
                    });
                });
            // Only a generator's model is cheap to try; an agent would start a whole session.
            let testable = self.generator(&instance).is_some() || instance == id;
            let test = testable.then(|| {
                let (instance, model) = (instance.clone(), model.clone());
                Button::new(format!("generator-test-{task}"))
                    .label(copy::TEST)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .loading(testing)
                    .disabled(testing)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.test_model(task, instance.clone(), model.clone(), cx);
                    }))
            });
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(picker)
                            .children(test),
                    )
                    .children(
                        line.map(|(line, color)| div().text_xs().text_color(color).child(line)),
                    ),
            );
        }
        body
    }

    pub(super) fn generator_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.generators.viewing.is_some() {
            return self.models_dialog(window, cx);
        }
        let wizard = self.generators.wizard.as_ref()?;
        let title = match (&wizard.id, &wizard.existing) {
            (Some(_), Some(saved)) => format!("Edit {}", display_name(saved)),
            _ => copy::ADD_GENERATOR_TITLE.to_owned(),
        };
        let (connected, checking, editing) = (
            wizard.connected.clone(),
            wizard.checking,
            wizard.existing.is_some(),
        );
        let close = cx.listener(|this, _: &bool, _, cx| this.close_generator_dialogs(cx));
        let mut footer = div().flex().justify_end().gap_2();
        let body = match &connected {
            Some(models) => {
                footer = footer
                    .child(
                        Button::new("generator-back")
                            .label(copy::BACK)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(wizard) = &mut this.generators.wizard {
                                    wizard.connected = None;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("generator-done")
                            .label(copy::DONE)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.close_generator_dialogs(cx);
                            })),
                    );
                self.use_step(models, cx)
            }
            None => {
                let body = self.connect_step(window, cx);
                let label = if checking {
                    copy::CONNECTING_GENERATOR
                } else if editing {
                    copy::SAVE_AND_CONTINUE
                } else {
                    copy::CONNECT
                };
                footer = footer
                    .child(
                        Button::new("generator-cancel")
                            .label(copy::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.close_generator_dialogs(cx);
                            })),
                    )
                    .child(
                        Button::new("generator-connect")
                            .label(label)
                            .size(ButtonSize::Sm)
                            .loading(checking)
                            .disabled(checking || self.drafted(cx).is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.connect_generator(cx);
                            })),
                    );
                body
            }
        };
        Some(
            Dialog::new("text-generator")
                .open(true)
                .title(title)
                .description(copy::GENERATOR_DIALOG_DESCRIPTION)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(footer)
                .into_any_element(),
        )
    }

    fn models_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        use gpui_kit::component::ActiveTheme as _;
        let muted = cx.theme().muted_foreground;
        let many = self
            .generators
            .viewing
            .as_ref()
            .and_then(|it| it.models.as_ref())
            .is_some_and(|it| {
                it.as_ref()
                    .is_ok_and(|models| models.len() > SEARCHED_ABOVE)
            });
        if many && self.generators.viewing.as_ref()?.search.is_none() {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(copy::SEARCH_MODELS));
            let typed = cx.subscribe(&state, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
            state.update(cx, |state, cx| state.focus(window, cx));
            self.generators.viewing.as_mut()?.search = Some((state, typed));
        }
        let open = self.generators.viewing.as_ref()?;
        let search = open
            .search
            .as_ref()
            .filter(|_| many)
            .map(|(state, _)| state);
        let needle = search.map_or_else(String::new, |state| {
            state.read(cx).value().trim().to_lowercase()
        });
        let description = match &open.models {
            None => copy::LOADING_MODELS.to_owned(),
            Some(Err(_)) => copy::MODELS_FAILED.to_owned(),
            Some(Ok(models)) => {
                let noun = if models.len() == 1 { "model" } else { "models" };
                format!(
                    "{} {noun} available. Pick one in a text generation model picker.",
                    models.len()
                )
            }
        };
        let body = div()
            .id("generator-models")
            .flex()
            .flex_col()
            .max_h(px(320.))
            .overflow_y_scroll()
            .px_6()
            .pb_4()
            .text_sm();
        let body = match &open.models {
            None => body.child(Spinner::new("generator-models-loading")),
            Some(Err(error)) => {
                body.child(div().text_color(cx.theme().danger).child(error.clone()))
            }
            Some(Ok(models)) => {
                let shown: Vec<_> = models
                    .iter()
                    .filter(|(id, name)| matches_model(id, name, &needle))
                    .collect();
                if shown.is_empty() {
                    body.child(div().py_2().text_color(muted).child(copy::NO_MODELS_MATCH))
                } else {
                    body.children(shown.into_iter().map(|(id, name)| {
                        div()
                            .py_2()
                            .child(div().truncate().child(name.clone()))
                            .children((id != name).then(|| {
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(id.clone())
                            }))
                    }))
                }
            }
        };
        let id = open.id.clone();
        let close = cx.listener(|this, _: &bool, _, cx| this.close_generator_dialogs(cx));
        let footer = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("generator-models-refresh")
                    .label(copy::REFRESH_MODELS)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .loading(open.refreshing)
                    .disabled(open.refreshing)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.list_models(id.clone(), true, cx);
                    })),
            )
            .child(
                Button::new("generator-models-done")
                    .label(copy::DONE)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.close_generator_dialogs(cx);
                    })),
            );
        let field = search.map(|state| {
            div().px_6().pb_2().child(
                InputField::new("generator-model-search", state.clone())
                    .size(InputSize::Sm)
                    .aria_label(copy::SEARCH_MODELS),
            )
        });
        Some(
            Dialog::new("generator-model-list")
                .open(true)
                .title(format!("{} models", open.name))
                .description(description)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(div().children(field).child(body))
                .footer(footer)
                .into_any_element(),
        )
    }
}
