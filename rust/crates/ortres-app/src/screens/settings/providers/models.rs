//! The models of one instance: `ProviderModelsSection.tsx` and `modelOrdering.ts`.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::ProvidersScreen;
use super::rules::{Row, live_provider, with_field};
use super::strings as copy;
use crate::screens::settings::connected::{TextField, flag, list, text, update_settings};
use crate::ui::button::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::ui::input::{InputField, InputFont, InputSize};
use crate::ui::switch::{Switch, SwitchSize};

/// `FILTER_THRESHOLD`
const FILTER_THRESHOLD: usize = 8;
const MAX_SLUG: usize = 256;
const ROW_HEIGHT: f32 = 30.;
const LIST_ROWS: usize = 14;
/// `REASONING_DESCRIPTOR_IDS`
const REASONING_OPTIONS: &[&str] = &[
    "reasoningEffort",
    "effort",
    "reasoning",
    "variant",
    "reasoning_effort",
    "thinking_level",
    "thinking",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Favorite,
    Visible,
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub slug: String,
    pub name: String,
    pub custom: bool,
    pub hidden: bool,
    pub group: Group,
    pub labels: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Models {
    pub shown: Vec<Model>,
    /// Without the favorites the provider no longer reports.
    pub reported: usize,
    pub built_in: Vec<String>,
}

/// One line of the list: a group's name or a model of [`Models::shown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Heading(Group),
    Model(usize),
}

fn preferences<'a>(config: &'a Value, id: &str) -> &'a Value {
    config
        .get("settings")
        .and_then(|settings| settings.get("providerModelPreferences"))
        .and_then(|all| all.get(id))
        .unwrap_or(&Value::Null)
}

fn strings<'a>(value: &'a Value, key: &str) -> Vec<&'a str> {
    list(value, key).iter().filter_map(Value::as_str).collect()
}

fn favorites<'a>(config: &'a Value, id: &str) -> Vec<&'a str> {
    config
        .get("settings")
        .map_or(&[][..], |settings| list(settings, "favorites"))
        .iter()
        .filter(|favorite| text(favorite, "provider") == Some(id))
        .filter_map(|favorite| text(favorite, "model"))
        .collect()
}

/// `readCustomModelEntries`: `(slug, name)` of the instance's own models.
pub fn custom_models(row: &Row) -> Vec<(&str, &str)> {
    let mut seen = HashSet::new();
    if row.driver == "antigravity" {
        return Vec::new();
    }
    list(row.config(), "customModels")
        .iter()
        .filter_map(|entry| {
            let slug = entry
                .as_str()
                .map(str::trim)
                .or_else(|| text(entry, "slug"))?;
            (!slug.is_empty()).then(|| (slug, text(entry, "name").unwrap_or(slug)))
        })
        .filter(|(slug, _)| seen.insert(*slug))
        .collect()
}

fn options(model: &Value) -> &[Value] {
    model.get("capabilities").map_or(&[][..], |capabilities| {
        list(capabilities, "optionDescriptors")
    })
}

fn has_reasoning(model: &Value) -> bool {
    options(model).iter().any(|option| {
        (text(option, "type") == Some("select") && text(option, "role") == Some("reasoning"))
            || text(option, "id").is_some_and(|id| REASONING_OPTIONS.contains(&id))
    })
}

/// `describeModelCapabilities`
fn labels(model: &Value, slug: &str, custom: bool, others_reason: bool) -> String {
    let mut labels = Vec::new();
    let fast = options(model)
        .iter()
        .any(|option| match text(option, "id") {
            Some("fastMode") => true,
            Some("serviceTier") => list(option, "options").iter().any(|choice| {
                text(choice, "id") == Some("fast") || text(choice, "label") == Some("Fast")
            }),
            _ => false,
        });
    if fast {
        labels.push(copy::FAST_MODE);
    }
    let known = model.get("capabilities").is_some_and(Value::is_object);
    if others_reason
        && !custom
        && known
        && !matches!(slug, "default" | "auto")
        && !has_reasoning(model)
    {
        labels.push(copy::NO_REASONING);
    }
    labels.join(" · ")
}

impl Models {
    /// `held` keeps a model that was just shown or hidden at its place in the list.
    pub fn read(config: &Value, row: &Row, held: &HashMap<String, bool>) -> Self {
        let preferences = preferences(config, &row.id);
        let hidden: HashSet<&str> = strings(preferences, "hiddenModels").into_iter().collect();
        let favorites = favorites(config, &row.id);
        let order: HashMap<&str, usize> = strings(preferences, "modelOrder")
            .into_iter()
            .enumerate()
            .map(|(place, slug)| (slug, place))
            .collect();
        let reported = live_provider(config, &row.id).map_or(&[][..], |it| list(it, "models"));
        let others_reason = reported.iter().any(has_reasoning);
        let mut models = Vec::new();
        let mut built_in = Vec::new();
        let mut add = |slug: &str, name: &str, custom: bool, labels: String| {
            let is_hidden = !custom && hidden.contains(slug);
            let placed_hidden = !custom && *held.get(slug).unwrap_or(&is_hidden);
            models.push(Model {
                slug: slug.to_owned(),
                name: name.to_owned(),
                custom,
                hidden: is_hidden,
                group: if favorites.contains(&slug) {
                    Group::Favorite
                } else if placed_hidden {
                    Group::Hidden
                } else {
                    Group::Visible
                },
                labels,
            });
        };
        let mut seen = HashSet::new();
        for model in reported {
            let Some(slug) = text(model, "slug") else {
                continue;
            };
            if flag(model, "isCustom") != Some(true) && seen.insert(slug) {
                let name = text(model, "name").unwrap_or(slug);
                add(slug, name, false, labels(model, slug, false, others_reason));
                built_in.push(slug.to_owned());
            }
        }
        for (slug, name) in custom_models(row) {
            if seen.insert(slug) {
                let live = reported
                    .iter()
                    .find(|model| text(model, "slug") == Some(slug))
                    .unwrap_or(&Value::Null);
                add(slug, name, true, labels(live, slug, true, others_reason));
            }
        }
        let reported = seen.len();
        // A favorite the provider no longer reports keeps a row, or its star could not be cleared.
        for slug in &favorites {
            if seen.insert(slug) {
                add(slug, slug, false, String::new());
            }
        }
        models.sort_by_key(|model| {
            let place = order.get(model.slug.as_str()).copied();
            (model.group, place.unwrap_or(usize::MAX))
        });
        Self {
            shown: models,
            reported,
            built_in,
        }
    }

    pub fn lines(&self, filter: &str) -> Vec<Line> {
        let filter = filter.trim().to_lowercase();
        let has_favorites = self
            .shown
            .first()
            .is_some_and(|model| model.group == Group::Favorite);
        let mut lines = Vec::new();
        let mut group = None;
        for (index, model) in self.shown.iter().enumerate() {
            if !filter.is_empty()
                && !model.name.to_lowercase().contains(&filter)
                && !model.slug.to_lowercase().contains(&filter)
            {
                continue;
            }
            if group != Some(model.group) && (has_favorites || model.group == Group::Hidden) {
                lines.push(Line::Heading(model.group));
            }
            group = Some(model.group);
            lines.push(Line::Model(index));
        }
        lines
    }

    /// The whole order after moving a model by one place inside its group.
    pub fn moved(&self, slug: &str, down: bool) -> Option<Vec<&str>> {
        let from = self.shown.iter().position(|model| model.slug == slug)?;
        let to = if down { from + 1 } else { from.checked_sub(1)? };
        if self.shown.get(to)?.group != self.shown[from].group {
            return None;
        }
        let mut order: Vec<&str> = self.shown.iter().map(|model| model.slug.as_str()).collect();
        order.swap(from, to);
        Some(order)
    }

    pub fn all_built_in_hidden(&self) -> bool {
        !self.built_in.is_empty()
            && self
                .shown
                .iter()
                .filter(|model| self.built_in.contains(&model.slug))
                .all(|model| model.hidden)
    }

    pub fn summary(&self) -> String {
        let count = |number: usize, one: &str, many: &str| {
            format!("{number} {}", if number == 1 { one } else { many })
        };
        let favorites = self
            .shown
            .iter()
            .filter(|model| model.group == Group::Favorite)
            .count();
        let hidden = self.shown.iter().filter(|model| model.hidden).count();
        let mut summary = count(self.reported, "model", "models");
        if favorites > 0 {
            summary.push_str(&format!(" · {}", count(favorites, "favorite", "favorites")));
        }
        if hidden > 0 {
            summary.push_str(&format!(" · {hidden} hidden"));
        }
        summary
    }

    /// Why `slug` cannot be added as a custom model.
    pub fn add_error(&self, slug: &str) -> Option<String> {
        let slug = slug.trim();
        if slug.is_empty() {
            Some(copy::ENTER_SLUG.to_owned())
        } else if self.built_in.iter().any(|model| model == slug) {
            Some(copy::MODEL_BUILT_IN.to_owned())
        } else if slug.chars().count() > MAX_SLUG {
            Some(format!(
                "Model slugs must be {MAX_SLUG} characters or less."
            ))
        } else if self
            .shown
            .iter()
            .any(|model| model.custom && model.slug == slug)
        {
            Some(copy::MODEL_SAVED.to_owned())
        } else {
            None
        }
    }
}

/// The instance with a custom model added or removed; the other entries stay as they are stored.
pub fn with_custom_model(row: &Row, slug: &str, add: bool) -> Value {
    let mut entries = list(row.config(), "customModels").to_vec();
    if add {
        entries.push(json!(slug));
    } else {
        entries.retain(|entry| entry.as_str().map(str::trim).or(text(entry, "slug")) != Some(slug));
    }
    let config = with_field(row.config(), "customModels", Some(Value::Array(entries)));
    with_field(&row.instance, "config", Some(config))
}

/// The server keeps these lists as null until a client first writes them; the web app then sends
/// what it had stored itself. This app has none, so the change alone is complete.
fn hidden_patch(id: &str, models: &[&str], hidden: bool) -> Value {
    let changes: Vec<Value> = models
        .iter()
        .map(|model| json!({ "provider": id, "model": model, "hidden": hidden }))
        .collect();
    json!({ "setModelsHidden": changes })
}

impl ProvidersScreen {
    fn save_models(&mut self, patch: Value, cx: &mut Context<Self>) {
        update_settings(cx, patch, |this, result, cx| {
            this.report(copy::MODEL_PREFERENCES_FAILED, result.err(), cx);
        });
    }

    fn set_hidden(&mut self, id: &str, slug: &str, hidden: bool, cx: &mut Context<Self>) {
        self.held.entry(slug.to_owned()).or_insert(!hidden);
        self.save_models(hidden_patch(id, &[slug], hidden), cx);
    }

    fn set_favorite(&mut self, id: &str, slug: &str, favorite: bool, cx: &mut Context<Self>) {
        let change = json!({ "provider": id, "model": slug, "favorite": favorite });
        self.save_models(json!({ "setModelFavorites": [change] }), cx);
    }

    fn set_order(&mut self, id: &str, order: Vec<&str>, cx: &mut Context<Self>) {
        let change = json!({ "provider": id, "modelOrder": order });
        self.save_models(json!({ "setProviderModelOrder": change }), cx);
    }

    fn add_model(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let slug = self.form.value("model-add", cx).trim().to_owned();
        self.model_error = self.models(&row).add_error(&slug).map(Into::into);
        if self.model_error.is_none() {
            self.adding_model = false;
            self.form.forget("model-add");
            self.save_instance(&row, with_custom_model(&row, &slug, true), cx);
        }
        cx.notify();
    }

    fn remove_model(&mut self, slug: &str, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let models = self.models(&row);
        if models
            .shown
            .iter()
            .any(|model| model.slug == slug && model.group == Group::Favorite)
        {
            self.set_favorite(&row.id, slug, false, cx);
        }
        self.save_instance(&row, with_custom_model(&row, slug, false), cx);
    }

    fn models(&self, row: &Row) -> Models {
        let config = self.config.as_deref().unwrap_or(&Value::Null);
        Models::read(config, row, &self.held)
    }

    pub(super) fn models_section(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let models = self.models(row);
        let writes = self.can_write;
        let manages = self.can_manage;
        let shows_filter = models.reported > FILTER_THRESHOLD;
        let filter = if shows_filter {
            self.form.value("model-filter", cx)
        } else {
            String::new()
        };
        let lines = models.lines(&filter);
        let muted = self.theme.colors.muted_foreground;
        let small = self.theme.typography.text_2xs;
        let mut bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .pt_3();
        if shows_filter {
            let field = TextField::new("", copy::FILTER_MODELS);
            let state = self
                .form
                .draft("model-filter", field, window, cx, |_, _, _| {});
            bar = bar.child(
                div().w(px(180.)).child(
                    InputField::new("model-filter", state)
                        .size(InputSize::Sm)
                        .aria_label(copy::FILTER_MODELS),
                ),
            );
        }
        if !models.built_in.is_empty() {
            let hide = !models.all_built_in_hidden();
            let id = row.id.clone();
            let slugs = models.built_in.clone();
            bar = bar.child(
                Button::new("models-all")
                    .label(if hide {
                        copy::DISABLE_ALL
                    } else {
                        copy::ENABLE_ALL
                    })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .disabled(!writes)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.held.clear();
                        let slugs: Vec<&str> = slugs.iter().map(String::as_str).collect();
                        this.save_models(hidden_patch(&id, &slugs, hide), cx);
                    })),
            );
        }
        bar = bar.child(
            div()
                .flex_1()
                .text_size(small)
                .text_color(muted)
                .child(models.summary()),
        );
        let adds = row.driver != "antigravity" && manages;
        if adds && !self.adding_model {
            bar = bar.child(
                Button::new("model-add-open")
                    .icon(IconName::Plus)
                    .label(copy::ADD_CUSTOM_MODEL)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.adding_model = true;
                        cx.notify();
                    })),
            );
        }
        let body = if lines.is_empty() {
            let message = if filter.trim().is_empty() {
                copy::NO_MODELS
            } else {
                copy::NO_MODELS_MATCH
            };
            div()
                .px_4()
                .py_3()
                .text_sm()
                .text_color(muted)
                .child(message)
                .into_any_element()
        } else {
            let height = px(ROW_HEIGHT * lines.len().min(LIST_ROWS) as f32);
            let id = row.id.clone();
            let filtering = !filter.trim().is_empty();
            uniform_list(
                "provider-models",
                lines.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|line| match lines[line] {
                            Line::Heading(group) => this.group_heading(group),
                            Line::Model(index) => {
                                this.model_row(&id, &models, index, filtering, cx)
                            }
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .w_full()
            .h(height)
            .into_any_element()
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .pb_3()
            .child(
                div()
                    .px_4()
                    .pt_3()
                    .text_sm()
                    .text_color(muted)
                    .child(copy::MODELS_DESCRIPTION),
            )
            .child(bar)
            .child(body);
        if adds && self.adding_model {
            let placeholder = row
                .definition()
                .map_or("model-slug", |driver| driver.model_placeholder);
            let state = self.form.draft(
                "model-add",
                TextField::new("", placeholder),
                window,
                cx,
                |this, _, cx| this.add_model(cx),
            );
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .child(
                        div().flex_1().child(
                            InputField::new("model-add", state)
                                .size(InputSize::Sm)
                                .font(InputFont::Mono)
                                .aria_label(copy::ADD_CUSTOM_MODEL),
                        ),
                    )
                    .child(
                        Button::new("model-add-save")
                            .label(copy::ADD)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.add_model(cx)),
                            ),
                    )
                    .child(
                        Button::new("model-add-cancel")
                            .label(copy::CANCEL)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.adding_model = false;
                                this.model_error = None;
                                this.form.forget("model-add");
                                cx.notify();
                            })),
                    ),
            );
        }
        section
            .children(self.model_error.clone().map(|error| {
                div()
                    .px_4()
                    .text_sm()
                    .text_color(self.theme.colors.error_foreground)
                    .child(error)
            }))
            .into_any_element()
    }

    fn group_heading(&self, group: Group) -> AnyElement {
        div()
            .flex()
            .items_end()
            .h(px(ROW_HEIGHT))
            .px_4()
            .pb_1()
            .text_size(self.theme.typography.text_2xs)
            .text_color(self.theme.colors.muted_foreground)
            .child(match group {
                Group::Favorite => copy::FAVORITES,
                Group::Visible => copy::ALL_MODELS,
                Group::Hidden => copy::HIDDEN_FROM_PICKER,
            })
            .into_any_element()
    }

    fn model_row(
        &self,
        id: &str,
        models: &Models,
        index: usize,
        filtering: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model = &models.shown[index];
        let slug = model.slug.clone();
        let name = &model.name;
        let muted = self.theme.colors.muted_foreground;
        let small = self.theme.typography.text_2xs;
        let favorite = model.group == Group::Favorite;
        let key = |part: &str| format!("model-{part}-{slug}");
        let star = {
            let (id, slug) = (id.to_owned(), slug.clone());
            IconButton::new(
                key("star"),
                if favorite {
                    IconName::StarFill
                } else {
                    IconName::Star
                },
            )
            .label(if favorite {
                format!("Remove {name} from favorites")
            } else {
                format!("Add {name} to favorites")
            })
            .tooltip(if favorite {
                copy::REMOVE_FAVORITE
            } else {
                copy::ADD_FAVORITE
            })
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconMicro)
            .disabled(!self.can_write)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_favorite(&id, &slug, !favorite, cx);
            }))
        };
        let step = |down: bool, cx: &mut Context<Self>| {
            let order = models.moved(&slug, down);
            let order: Option<Vec<String>> =
                order.map(|order| order.into_iter().map(str::to_owned).collect());
            let id = id.to_owned();
            let (part, icon, tooltip) = if down {
                ("down", IconName::ArrowDown, copy::MOVE_DOWN)
            } else {
                ("up", IconName::ArrowUp, copy::MOVE_UP)
            };
            IconButton::new(key(part), icon)
                .label(format!("Move {name} {part}"))
                .tooltip(tooltip)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconMicro)
                .disabled(!self.can_write || order.is_none())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if let Some(order) = &order {
                        let order = order.iter().map(String::as_str).collect();
                        this.set_order(&id, order, cx);
                    }
                }))
        };
        let mut row = div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(ROW_HEIGHT))
            .px_4()
            .when(model.hidden, |row| row.opacity(0.5))
            .child(star)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(div().truncate().child(name.clone()))
                    .when(*name != slug, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(small)
                                .text_color(muted)
                                .child(slug.clone()),
                        )
                    })
                    .when(model.custom, |row| {
                        row.child(div().text_size(small).text_color(muted).child(copy::CUSTOM))
                    }),
            )
            .child(
                div()
                    .text_size(small)
                    .text_color(muted)
                    .child(model.labels.clone()),
            );
        if !model.hidden && !filtering {
            row = row.child(step(false, cx)).child(step(true, cx));
        }
        if model.custom {
            let slug = slug.clone();
            row = row.child(
                IconButton::new(key("remove"), IconName::Close)
                    .label(format!("Remove {slug}"))
                    .tooltip(copy::REMOVE_CUSTOM_MODEL)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconMicro)
                    .disabled(!self.can_manage)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.remove_model(&slug, cx);
                    })),
            );
        }
        let id = id.to_owned();
        let shown = cx.listener(move |this, shown: &bool, _, cx| {
            this.set_hidden(&id, &slug, !shown, cx);
        });
        row.child(
            Switch::new(format!("model-shown-{}", model.slug))
                .size(SwitchSize::Sm)
                .checked(!model.hidden)
                .disabled(!self.can_write || model.custom)
                .tooltip(if model.custom {
                    copy::CUSTOM_ALWAYS_SHOWN
                } else if model.hidden {
                    copy::HIDDEN_FROM_PICKER
                } else {
                    copy::SHOWN_IN_PICKER
                })
                .aria_label(format!("Show {name} in the model picker"))
                .on_change(shown),
        )
        .into_any_element()
    }
}
