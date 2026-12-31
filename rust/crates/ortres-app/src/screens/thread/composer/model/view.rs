//! The buttons under the text and the lists they open.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, MoveDown, MoveUp, OutdentInline,
};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::model_frequency::{
    ModelUsageTally, RankFrequentlyUsedModelsInput, rank_frequently_used_models,
};
use ortres_client::model_search::rank_model_picker_search;
use ortres_client::provider_skills::text;
use serde_json::{Value, json};

use super::catalog::{Model, find_model, models, providers};
use super::options::{Control, summary};
use super::state::RUNTIME_MODES;
use super::strings as copy;
use crate::screens::thread::composer::popup::{Choice, Edge, PopupKind, anchored};
use crate::screens::thread::composer::state::Composer;
use crate::screens::thread::composer::strings::PROVIDER_SETTINGS_PATH;
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, IconButton, Tooltip,
    TooltipSide,
};

const ROW_HEIGHT: Pixels = px(32.);
const LIST_HEIGHT: Pixels = px(288.);

/// The favourites as (instance id, slug).
pub fn favorites(config: &Value) -> impl Iterator<Item = (&str, &str)> {
    let held = config
        .get("settings")
        .and_then(|settings| settings.get("favorites"));
    let held = held.and_then(Value::as_array).into_iter().flatten();
    held.filter_map(|entry| Some((text(entry, "provider")?, text(entry, "model")?)))
}

fn usage(config: &Value) -> Vec<ModelUsageTally> {
    let held = config
        .get("settings")
        .and_then(|settings| settings.get("modelUsage"));
    let held = held.and_then(Value::as_array).into_iter().flatten();
    held.filter_map(|entry| {
        Some(ModelUsageTally {
            provider: text(entry, "provider")?.to_owned(),
            model: text(entry, "model")?.to_owned(),
            count: entry.get("count")?.as_i64()?,
            last_used_at: entry.get("lastUsedAt")?.as_i64()?,
        })
    })
    .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Heading(String),
    Frequent,
    Model {
        instance_id: String,
        slug: String,
        label: String,
        provider: String,
        is_favorite: bool,
        unavailable: Option<String>,
    },
    Legacy,
}

impl Line {
    fn can_highlight(&self) -> bool {
        matches!(self, Self::Model { .. } | Self::Legacy)
    }
}

/// The lines of one tab: `tab` is a provider, or `None` for the favourites.
pub fn lines(config: &Value, tab: Option<&str>, query: &str, shows_legacy: bool) -> Vec<Line> {
    let favorites: Vec<(&str, &str)> = favorites(config).collect();
    let mut found = models(config);
    for model in &mut found {
        let id = (model.instance_id.as_str(), model.slug.as_str());
        model.searchable.is_favorite = favorites.contains(&id);
    }
    found.retain(|model| match tab {
        Some(tab) => model.instance_id == tab,
        None => model.searchable.is_favorite,
    });
    let line = |model: &Model| Line::Model {
        instance_id: model.instance_id.clone(),
        slug: model.slug.clone(),
        label: model.label.clone(),
        provider: model.searchable.provider_display_name.clone(),
        is_favorite: model.searchable.is_favorite,
        unavailable: model.unavailable.clone(),
    };
    if !query.trim().is_empty() {
        let ranked = rank_model_picker_search(&found, query, |model| model.searchable.clone());
        return ranked.into_iter().map(line).collect();
    }
    let mut lines = Vec::new();
    if let Some(tab) = tab {
        let available = found.iter().filter(|model| model.unavailable.is_none());
        let available = available.map(|model| model.slug.clone()).collect();
        let frequent = rank_frequently_used_models(&RankFrequentlyUsedModelsInput {
            usage: &usage(config),
            provider: tab,
            available_slugs: &available,
            limit: None,
            excluded_slugs: None,
        });
        if !frequent.is_empty() {
            lines.push(Line::Frequent);
            let found = &found;
            let models = frequent
                .iter()
                .filter_map(|slug| found.iter().find(|model| model.slug == *slug));
            lines.extend(models.map(line));
        }
    }
    let mut heading = None;
    for model in found.iter().filter(|model| !model.is_legacy) {
        let sub_provider = model.searchable.sub_provider.as_ref();
        if tab.is_some() && sub_provider != heading {
            heading = sub_provider;
            lines.extend(sub_provider.cloned().map(Line::Heading));
        }
        lines.push(line(model));
    }
    if found.iter().any(|model| model.is_legacy) {
        lines.push(Line::Legacy);
        if shows_legacy {
            let legacy = found.iter().filter(|model| model.is_legacy);
            lines.extend(legacy.map(line));
        }
    }
    lines
}

impl Composer {
    /// The model, its options, and what the agent may do without asking.
    pub fn draw_pickers(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .min_w_0()
            .child(self.model_button(cx))
            .children(self.effort_button(cx))
            .child(self.mode_button(cx))
            .into_any_element()
    }

    fn model_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let config = self.config(cx);
        let selection = self.selection(cx);
        let label = selection.as_ref().and_then(|held| {
            let (instance_id, slug) = (text(held, "instanceId")?, text(held, "model")?);
            let model = config
                .as_deref()
                .and_then(|config| find_model(config, instance_id, slug));
            let name = model.and_then(|model| text(model, "name"));
            Some(name.unwrap_or(slug).to_owned())
        });
        let popup = self
            .popup_is(&PopupKind::Models)
            .then(|| self.model_list(cx));
        let is_loading = self.is_loading();
        let button = Button::new("composer-model")
            .label(label.unwrap_or_else(|| {
                if is_loading || config.is_none() {
                    "…".to_owned()
                } else {
                    copy::NO_MODELS.to_owned()
                }
            }))
            .aria_label("Model")
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Ghost)
            .disabled(is_loading)
            .on_click(cx.listener(|this, _, window, cx| this.open_models(window, cx)));
        anchored(button, Edge::Left, popup).into_any_element()
    }

    /// Every level of every option, with what picking it sets.
    fn levels(controls: &[Control]) -> Vec<(Choice, String, Value)> {
        let mut rows = Vec::new();
        for control in controls {
            if control.is_switch() {
                let is_on = control.value == Some(Value::Bool(true));
                let state = if is_on { copy::ON } else { copy::OFF };
                let row = Choice::new(control.label.clone())
                    .description(state)
                    .checked(is_on);
                rows.push((row, control.id.clone(), Value::Bool(!is_on)));
                continue;
            }
            for level in &control.levels {
                let mut notes: Vec<String> = Vec::new();
                if !control.is_reasoning {
                    notes.push(control.label.clone());
                }
                if level.is_default {
                    notes.push(copy::DEFAULT.to_owned());
                }
                notes.extend(level.description.clone());
                let is_current = control.value == Some(json!(level.id));
                let row = Choice::new(level.label.clone()).checked(is_current);
                let row = if notes.is_empty() {
                    row
                } else {
                    row.description(notes.join(" · "))
                };
                rows.push((row, control.id.clone(), json!(level.id)));
            }
        }
        rows
    }

    fn effort_button(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let controls = self.controls(cx);
        if controls.is_empty() {
            return None;
        }
        let popup = self.popup_is(&PopupKind::Effort).then(|| {
            let rows = Self::levels(&controls).into_iter().map(|(row, ..)| row);
            self.choices("composer-effort-list", rows.collect(), Self::pick_level, cx)
        });
        let label = summary(&controls).unwrap_or_else(|| copy::EFFORT.to_owned());
        let button = Button::new("composer-effort")
            .label(label)
            .aria_label(copy::EFFORT)
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Ghost)
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_popup(PopupKind::Effort, None, window, cx);
            }));
        Some(anchored(button, Edge::Left, popup).into_any_element())
    }

    fn pick_level(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mut rows = Self::levels(&self.controls(cx));
        if index < rows.len() {
            let (_, id, value) = rows.swap_remove(index);
            self.pick_option_value(&id, value, window, cx);
        }
        self.close_popup(window, cx);
    }

    fn mode_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.runtime_mode(cx);
        let popup = self.popup_is(&PopupKind::Permissions).then(|| {
            let offered = self.offered_modes(cx);
            let rows = offered.into_iter().map(|index| {
                let (id, label, description, icon) = RUNTIME_MODES[index];
                Choice::new(label)
                    .description(description)
                    .icon(icon)
                    .checked(id == mode)
            });
            self.choices("composer-mode-list", rows.collect(), Self::pick_mode, cx)
        });
        let shown = RUNTIME_MODES.iter().find(|(id, ..)| *id == mode);
        let button = Button::new("composer-mode")
            .aria_label(copy::PERMISSIONS)
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Ghost)
            .disabled(self.is_loading())
            .on_click(cx.listener(|this, _, window, cx| {
                this.toggle_popup(PopupKind::Permissions, None, window, cx);
            }));
        let button = match shown {
            Some((_, label, description, icon)) => {
                button.label(*label).icon(*icon).tooltip(*description)
            }
            None => button.label(mode.clone()),
        };
        anchored(button, Edge::Left, popup).into_any_element()
    }

    fn model_lines(&self, cx: &App) -> Vec<Line> {
        let query = self.popup.as_ref().map(|popup| popup.query(cx));
        let config = self.config(cx);
        config.map_or_else(Vec::new, |config| {
            lines(
                &config,
                self.picks.tab.as_deref(),
                &query.unwrap_or_default(),
                self.picks.shows_legacy,
            )
        })
    }

    /// The line the keys act on: the highlighted one, or the first after it that can be picked.
    fn highlighted_line(&self, lines: &[Line]) -> Option<usize> {
        let from = self.popup.as_ref()?.highlighted;
        (from..lines.len()).find(|index| lines[*index].can_highlight())
    }

    fn move_line(&mut self, down: bool, cx: &mut Context<Self>) {
        let lines = self.model_lines(cx);
        let Some(shown) = self.highlighted_line(&lines) else {
            return;
        };
        let can = |index: &usize| lines[*index].can_highlight();
        let next = if down {
            (shown + 1..lines.len())
                .find(can)
                .or_else(|| (0..shown).find(can))
        } else {
            let before = (0..shown).rfind(can);
            before.or_else(|| (shown + 1..lines.len()).rfind(can))
        };
        if let (Some(next), Some(popup)) = (next, &mut self.popup) {
            popup.highlighted = next;
            popup.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn pick_line(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.model_lines(cx).get(index) {
            Some(Line::Legacy) => {
                self.picks.shows_legacy = !self.picks.shows_legacy;
                cx.notify();
            }
            Some(Line::Model {
                instance_id,
                slug,
                unavailable: None,
                ..
            }) => self.pick_model(instance_id.clone(), slug.clone(), window, cx),
            _ => {}
        }
    }

    fn open_tab(&mut self, tab: Option<String>, cx: &mut Context<Self>) {
        self.picks.tab = tab;
        self.picks.shows_legacy = false;
        if let Some(popup) = &mut self.popup {
            popup.highlighted = 0;
            popup.scroll.scroll_to_item(0, ScrollStrategy::Top);
        }
        cx.notify();
    }

    /// Goes to the next or previous provider.
    fn turn_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(config) = self.config(cx) else {
            return;
        };
        let mut tabs: Vec<Option<&str>> = vec![None];
        tabs.extend(
            providers(&config)
                .iter()
                .map(|provider| Some(provider.instance_id)),
        );
        let shown = tabs
            .iter()
            .position(|tab| *tab == self.picks.tab.as_deref())
            .unwrap_or_default();
        let step = if forward { 1 } else { tabs.len() - 1 };
        let next = tabs[(shown + step) % tabs.len()].map(str::to_owned);
        self.open_tab(next, cx);
    }

    fn model_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, small) = (theme.colors, theme.typography.text_2xs);
        let config = self.config(cx);
        let lines = self.model_lines(cx);
        let highlighted = self.highlighted_line(&lines);
        let count = lines.len();
        let tabs = config.as_deref().map(|config| self.model_tabs(config, cx));
        let empty = if config.is_none() {
            copy::NOT_CONNECTED
        } else if self.picks.tab.is_none() {
            copy::NO_FAVORITES
        } else {
            copy::NO_MODELS
        };
        let popup = self.popup.as_ref();
        let search = popup.and_then(|popup| popup.search.clone());
        let scroll = popup.map(|popup| popup.scroll.clone()).unwrap_or_default();
        let this = cx.entity().downgrade();
        let rows = uniform_list("composer-models", count, move |visible, _, cx| {
            let drawn = this.update(cx, |this, cx| {
                visible
                    .map(|index| this.model_line(index, &lines[index], highlighted, cx))
                    .collect::<Vec<_>>()
            });
            drawn.unwrap_or_default()
        })
        .track_scroll(&scroll)
        .size_full();
        let settings = Button::new("model-provider-settings")
            .label(copy::PROVIDER_SETTINGS)
            .size(ButtonSize::Xs)
            .variant(ButtonVariant::GhostMuted)
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_popup(window, cx);
                crate::shell::navigate(PROVIDER_SETTINGS_PATH, cx);
            }));
        self.popup_surface("composer-model-list", cx)
            .role(Role::Dialog)
            .aria_label("Model")
            .w(px(420.))
            .flex()
            .gap_1()
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                cx.stop_propagation();
                this.close_popup(window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                cx.stop_propagation();
                let lines = this.model_lines(cx);
                if let Some(index) = this.highlighted_line(&lines) {
                    this.pick_line(index, window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.move_line(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.move_line(true, cx);
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                cx.stop_propagation();
                this.turn_tab(true, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                cx.stop_propagation();
                this.turn_tab(false, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => this.close_popup(window, cx),
                    "up" => this.move_line(false, cx),
                    "down" => this.move_line(true, cx),
                    "tab" => this.turn_tab(!event.keystroke.modifiers.shift, cx),
                    _ => return,
                }
                window.prevent_default();
                cx.stop_propagation();
            }))
            .children(tabs)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(search.map(|search| {
                        Input::new(&search)
                            .small()
                            .prefix(Icon::new(IconName::Search).small())
                    }))
                    .child(div().h(LIST_HEIGHT).map(|frame| {
                        if count == 0 {
                            frame
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(small)
                                .text_color(colors.secondary_label)
                                .child(empty)
                        } else {
                            frame.child(rows)
                        }
                    }))
                    .child(div().flex().justify_end().child(settings)),
            )
            .into_any_element()
    }

    /// The favourites and the providers, one below the other.
    fn model_tabs(&self, config: &Value, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let shown = self.picks.tab.as_deref();
        let tab = |index: usize, id: Option<String>, name: String, face: AnyElement, is_ready| {
            let is_shown = shown == id.as_deref();
            div()
                .id(("model-tab", index))
                .role(Role::Tab)
                .aria_label(name.clone())
                .aria_selected(is_shown)
                .flex_none()
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(sizes.radius_md)
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .when(!is_ready, |tab| tab.opacity(0.5))
                .when(is_shown, |tab| tab.bg(colors.accent))
                .hover(|tab| tab.bg(colors.accent))
                .tooltip(move |window, cx| {
                    let tip = Tooltip::new(name.clone()).side(TooltipSide::Left);
                    tip.build(window, cx)
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open_tab(id.clone(), cx);
                }))
                .child(face)
        };
        let star = Icon::new(IconName::Star).small().into_any_element();
        let mut tabs = vec![tab(0, None, copy::FAVORITES.to_owned(), star, true)];
        for (index, provider) in providers(config).into_iter().enumerate() {
            let name = if provider.is_ready {
                provider.name.to_owned()
            } else {
                let message = provider.message.unwrap_or_default();
                format!("{}: {}. {message}", provider.name, copy::UNAVAILABLE)
            };
            let face: String = provider.name.chars().take(2).collect();
            tabs.push(tab(
                index + 1,
                Some(provider.instance_id.to_owned()),
                name,
                face.into_any_element(),
                provider.is_ready,
            ));
        }
        div()
            .id("model-tabs")
            .role(Role::TabList)
            .flex_none()
            .w(px(40.))
            .h(LIST_HEIGHT)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .children(tabs)
            .into_any_element()
    }

    fn model_line(
        &self,
        index: usize,
        line: &Line,
        highlighted: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, small) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        let row = div()
            .id(("model-line", index))
            .h(ROW_HEIGHT)
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .rounded(sizes.radius_sm);
        let heading = |row: Stateful<Div>, words: String| {
            row.text_size(small)
                .text_color(colors.secondary_label)
                .child(div().flex_1().min_w_0().truncate().child(words))
        };
        let (instance_id, slug, label, provider, is_favorite, unavailable) = match line {
            Line::Heading(words) => return heading(row, words.clone()).into_any_element(),
            Line::Frequent => {
                let reset = Button::new("model-usage-reset")
                    .label(copy::RESET)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::GhostMuted)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.update_settings(json!({ "resetModelUsage": true }), cx);
                    }));
                let row = heading(row, copy::FREQUENT.to_owned());
                return row.child(reset).into_any_element();
            }
            Line::Legacy => {
                let words = if self.picks.shows_legacy {
                    copy::SHOW_LESS
                } else {
                    copy::SHOW_MORE
                };
                return heading(row, words.to_owned())
                    .cursor_pointer()
                    .when(highlighted == Some(index), |row| row.bg(colors.accent))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_line(index, window, cx);
                    }))
                    .into_any_element();
            }
            Line::Model {
                instance_id,
                slug,
                label,
                provider,
                is_favorite,
                unavailable,
            } => (
                instance_id,
                slug,
                label,
                provider,
                *is_favorite,
                unavailable,
            ),
        };
        let selection = self.selection(cx);
        let is_selected = selection.is_some_and(|held| {
            text(&held, "instanceId") == Some(instance_id) && text(&held, "model") == Some(slug)
        });
        let favorite = json!({ "setModelFavorites": [{
            "provider": instance_id, "model": slug, "favorite": !is_favorite,
        }] });
        let star = if is_favorite {
            copy::REMOVE_FAVORITE
        } else {
            copy::ADD_FAVORITE
        };
        let star = IconButton::new(
            format!("model-favorite-{index}"),
            if is_favorite {
                IconName::StarFill
            } else {
                IconName::Star
            },
        )
        .label(star)
        .tooltip(star)
        .size(ButtonSize::IconXs)
        .variant(ButtonVariant::GhostMuted)
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.update_settings(favorite.clone(), cx);
        }));
        row.role(Role::ListBoxOption)
            .aria_label(label.clone())
            .aria_selected(is_selected)
            .text_sm()
            .when(highlighted == Some(index), |row| row.bg(colors.accent))
            .when(unavailable.is_some(), |row| row.opacity(0.6))
            .when(unavailable.is_none(), |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(colors.accent))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_line(index, window, cx);
                    }))
            })
            .child(div().min_w_0().truncate().child(label.clone()))
            .when(is_selected, |row| {
                row.child(Icon::new(IconName::Check).small())
            })
            .child(div().flex_1())
            .when(self.picks.tab.is_none(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .text_size(small)
                        .text_color(colors.secondary_label)
                        .child(provider.clone()),
                )
            })
            .when(unavailable.is_some(), |row| {
                row.child(
                    Badge::new(format!("model-unavailable-{index}"), copy::UNAVAILABLE)
                        .variant(BadgeVariant::Outline)
                        .size(BadgeSize::Sm),
                )
            })
            .child(star)
            .into_any_element()
    }
}
