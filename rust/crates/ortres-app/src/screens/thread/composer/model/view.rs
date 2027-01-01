//! The buttons under the text and the lists they open.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, MoveDown, MoveLeft, MoveRight, MoveUp, OutdentInline,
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
use super::options::{effort_bars, summary};
use super::state::RUNTIME_MODES;
use super::strings as copy;
use crate::live::Live;
use crate::screens::thread::composer::banner;
use crate::screens::thread::composer::control::control;
use crate::screens::thread::composer::popup::{Choice, Edge, PopupKind, anchored};
use crate::screens::thread::composer::state::Composer;
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, BrandIcon, ButtonSize, ButtonVariant, IconButton, InlineButton,
    Tooltip, TooltipSide,
};

const ROW_HEIGHT: Pixels = px(32.);
const LISTS_HEIGHT: Pixels = px(400.);
const LISTS_WIDTH: Pixels = px(480.);
pub(super) const COLUMN_WIDTH: Pixels = px(192.);

/// `EffortGlyph`: rising bars on whole pixels, the ones past the current level dimmed.
fn glyph(count: usize, filled: usize, cx: &App) -> Div {
    let color = Theme::installed(cx).colors.foreground;
    let step = (6. / count.saturating_sub(1).max(1) as f32).round().max(1.);
    let bars = (0..count).map(|index| {
        let height = 12. - (count - 1 - index) as f32 * step;
        let opacity = if index < filled { 0.8 } else { 0.32 };
        div().w(px(2.)).h(px(height)).bg(color.opacity(opacity))
    });
    div()
        .h(px(12.))
        .flex()
        .items_end()
        .gap(px(2.))
        .children(bars)
}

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

/// The models of the provider `tab` that were used most, best first.
fn frequent(config: &Value, tab: &str) -> Vec<Model> {
    let mut found = models(config);
    found.retain(|model| model.instance_id == tab && model.unavailable.is_none());
    let slugs = rank_frequently_used_models(&RankFrequentlyUsedModelsInput {
        usage: &usage(config),
        provider: tab,
        available_slugs: &found.iter().map(|model| model.slug.clone()).collect(),
        limit: None,
        excluded_slugs: None,
    });
    let place = |model: &Model| slugs.iter().position(|slug| model.slug == *slug);
    found.retain(|model| place(model).is_some());
    found.sort_by_key(place);
    found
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

/// The driver of an instance, which its logo goes by.
fn driver_of<'a>(config: Option<&'a Value>, instance_id: &str) -> Option<&'a str> {
    config?
        .get("providers")?
        .as_array()?
        .iter()
        .find(|provider| text(provider, "instanceId") == Some(instance_id))
        .and_then(|provider| text(provider, "driver"))
}

/// The logo of a provider, else the letters the web app shows for one without a logo.
fn mark(driver: Option<&str>, name: &str, size: Pixels, cx: &App) -> AnyElement {
    if let Some(brand) = driver.and_then(BrandIcon::of) {
        return brand.size(size).into_any_element();
    }
    let words = name.split_whitespace();
    let letters: String = match words.clone().count() {
        0 | 1 => name.chars().take(2).collect(),
        _ => words
            .take(2)
            .filter_map(|word| word.chars().next())
            .collect(),
    };
    div()
        .flex_none()
        .size(size)
        .flex()
        .items_center()
        .justify_center()
        .text_size(Theme::installed(cx).typography.text_3xs)
        .line_height(relative(1.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(letters.to_uppercase())
        .into_any_element()
}

impl Composer {
    /// The model, its effort, and what the agent may do without asking.
    pub fn draw_pickers(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .justify_end()
            .gap(px(2.))
            .child(self.model_button(cx))
            .children(self.effort_button(cx))
            .children(if self.strip.is_some() && self.thread_id().is_none() {
                // The row under the box names them.
                None
            } else {
                self.mode_button(false, cx)
            })
            .children(self.profile_button(cx))
            .into_any_element()
    }

    /// The name of the model that answers next.
    pub(super) fn model_name(&self, cx: &App) -> Option<String> {
        let (config, held) = (self.config(cx), self.selection(cx)?);
        let (instance_id, slug) = (text(&held, "instanceId")?, text(&held, "model")?);
        let model = config
            .as_deref()
            .and_then(|config| find_model(config, instance_id, slug));
        let name = model.and_then(|model| text(model, "name"));
        Some(name.unwrap_or(slug).to_owned())
    }

    /// The logo of the provider, or of the first three where several models answer.
    fn model_logos(&self, cx: &App) -> Option<AnyElement> {
        const SHOWN: usize = 3;
        let config = self.config(cx)?;
        let fanout = self.picks.fanout.clone();
        let several = fanout.filter(|_| self.thread_id().is_none());
        let held = several.or_else(|| Some(vec![self.selection(cx)?]))?;
        let providers = providers(&config);
        let logos = held.iter().take(SHOWN).filter_map(|held| {
            let instance_id = text(held, "instanceId")?;
            let provider = providers.iter().find(|it| it.instance_id == instance_id)?;
            let driver = driver_of(Some(&config), instance_id);
            Some(mark(driver, provider.name, px(16.), cx))
        });
        let logos: Vec<_> = logos.collect();
        if logos.is_empty() {
            return None;
        }
        let theme = Theme::installed(cx);
        let fill = banner::fill(theme);
        let is_stack = held.len() > 1;
        // In a stack each covers the edge of the one before.
        let place = move |index: usize, logo: AnyElement| {
            div()
                .flex_none()
                .when(is_stack, |place| place.rounded_full().bg(fill))
                .when(index > 0, |place| place.ml(px(-4.)))
                .child(logo)
        };
        let rest = held.len().saturating_sub(SHOWN);
        let rest = (rest > 0).then(|| {
            div()
                .flex_none()
                .text_size(theme.typography.text_3xs)
                .child(format!("+{rest}"))
        });
        let row = div()
            .id("composer-model-logo")
            .flex()
            .flex_none()
            .items_center()
            .children(
                logos
                    .into_iter()
                    .enumerate()
                    .map(|(index, logo)| place(index, logo)),
            )
            .children(rest)
            .test_support();
        Some(row.into_any_element())
    }

    fn model_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let is_open = self.popup_is(&PopupKind::Models);
        let popup = is_open.then(|| self.model_list(cx));
        let is_loading = self.is_loading();
        let is_pending = is_loading || self.config(cx).is_none();
        let several = self.picks.fanout.as_ref().map(Vec::len);
        let several = several.filter(|_| self.thread_id().is_none());
        let label = match several
            .map(|count| format!("{count} models"))
            .or_else(|| self.model_name(cx))
        {
            Some(name) => name,
            None if is_pending => "…".to_owned(),
            None => copy::NO_MODELS.to_owned(),
        };
        let said = match summary(&self.controls(cx)) {
            Some(detail) => format!("{label}, {detail}"),
            None => label.clone(),
        };
        let button = control(
            "composer-model",
            None,
            SharedString::default(),
            is_open,
            is_loading,
            cx,
        )
        .children(self.model_logos(cx))
        .child(div().min_w_0().truncate().child(label))
        .aria_label(said)
        // The one button of the row that gives way (`max-w-56`, and its padding).
        .flex_shrink_1()
        .min_w_0()
        .max_w(px(242.))
        .when(!is_loading, |button| {
            button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_models(window, cx);
            }))
        })
        .test_support();
        anchored(button, Edge::Right, popup)
            .flex()
            .flex_shrink_1()
            .min_w_0()
            .into_any_element()
    }

    /// `ThinkingEffortPicker`
    fn effort_button(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(effort) = self.effort(cx).filter(|effort| !effort.is_switch()) else {
            let is_known = !self.is_loading() && self.model_name(cx).is_some();
            return (is_known && self.config(cx).is_some()).then(|| {
                div()
                    .flex_none()
                    .px_2()
                    .whitespace_nowrap()
                    .text_sm()
                    .text_color(Theme::installed(cx).colors.muted_foreground)
                    .child(copy::NO_EFFORT)
                    .into_any_element()
            });
        };
        let label = effort.current().unwrap_or_default().to_owned();
        let current = effort.current_level().unwrap_or_default();
        let is_open = self.popup_is(&PopupKind::Effort);
        let popup = is_open.then(|| {
            let rows = effort.levels.iter().enumerate().map(|(index, level)| {
                let row = Choice::new(level.label.clone());
                row.checked(index == current).without_mark()
            });
            self.choices(
                "composer-effort-list",
                rows.collect(),
                Self::pick_effort,
                cx,
            )
        });
        let said = format!("{}: {label}", effort.label);
        let preferences = Live::get(cx).map(|live| live.preferences().values());
        let bars = preferences.and_then(|held| effort_bars(&effort, held));
        let (icon, label) = match bars {
            Some(_) => (None, String::new()),
            None => (Some(IconName::Gauge), label),
        };
        let button = control("composer-effort", icon, label.into(), is_open, false, cx)
            .children(bars.map(|(count, filled)| glyph(count, filled, cx)))
            .aria_label(said)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.toggle_popup_at(PopupKind::Effort, current, window, cx);
            }));
        Some(anchored(button, Edge::Left, popup).into_any_element())
    }

    fn pick_effort(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(effort) = self.effort(cx)
            && let Some(level) = effort.levels.get(index)
        {
            self.pick_option_value(&effort.id, json!(level.id), window, cx);
        }
        self.close_popup(window, cx);
    }

    /// The mode, while it is not the one new threads start with.
    pub(in crate::screens::thread::composer) fn mode_button(
        &mut self,
        in_strip: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mode = self.runtime_mode(cx);
        if !in_strip && mode == self.default_runtime_mode(cx) {
            return None;
        }
        let (_, label, description, icon) = RUNTIME_MODES.iter().find(|(id, ..)| *id == mode)?;
        let is_open = self.popup_is(&PopupKind::Permissions);
        let popup = is_open.then(|| {
            let highlighted = self.popup.as_ref().map_or(0, |popup| popup.highlighted);
            let section = self.permissions(highlighted, cx);
            self.popup_frame(section, cx)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    let count = this.offered_modes(cx).len();
                    let Some(popup) = &mut this.popup else {
                        return;
                    };
                    match event.keystroke.key.as_str() {
                        "left" | "up" => popup.highlighted = popup.highlighted.saturating_sub(1),
                        "right" | "down" => {
                            popup.highlighted = (popup.highlighted + 1).min(count - 1);
                        }
                        "enter" | "space" => {
                            let index = popup.highlighted;
                            this.pick_mode(index, window, cx);
                        }
                        "escape" => this.close_popup(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .into_any_element()
        });
        let is_loading = self.is_loading();
        let tip = format!("{}: {label}. {description}", copy::PERMISSIONS);
        let button = control(
            "composer-mode",
            Some(*icon),
            (*label).into(),
            is_open,
            is_loading,
            cx,
        )
        .aria_label(format!("{}: {label}", copy::PERMISSIONS))
        .when(in_strip, |button| {
            let muted = Theme::installed(cx).colors.muted_foreground;
            button.text_xs().text_color(muted)
        })
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .when(!is_loading, |button| {
            button.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let current = this.mode_index(cx);
                this.toggle_popup_at(PopupKind::Permissions, current, window, cx);
            }))
        });
        Some(anchored(button, Edge::Left, popup).into_any_element())
    }

    /// `ComposerPermissionsSection`: the modes as one row, with the shown one named below.
    pub(super) fn permissions(&self, shown: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let current = self.mode_index(cx);
        let offered = self.offered_modes(cx);
        let last = offered.len().saturating_sub(1);
        let modes = offered.iter().enumerate().map(|(index, mode)| {
            let (_, label, _, icon) = RUNTIME_MODES[*mode];
            div()
                .id(("composer-mode", index))
                .role(Role::MenuItemRadio)
                .aria_label(label)
                .aria_selected(index == current)
                .flex_1()
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(index == 0, |mode| mode.rounded_l(sizes.radius_md))
                .when(index == last, |mode| mode.rounded_r(sizes.radius_md))
                .when(index == current, |mode| {
                    mode.bg(colors.input.opacity(0.72))
                        .text_color(colors.foreground)
                })
                .when(index == shown && index != current, |mode| {
                    mode.bg(colors.accent).text_color(colors.foreground)
                })
                .on_hover(cx.listener(move |this, is_over: &bool, _, cx| {
                    this.preview_mode(if *is_over { index } else { current }, cx);
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_mode(index, window, cx);
                }))
                .child(Icon::new(icon).size(px(14.)))
        });
        let modes: Vec<_> = modes.collect();
        let named = offered.get(shown).map(|mode| RUNTIME_MODES[*mode]);
        div()
            .id("composer-permissions")
            .role(Role::Menu)
            .aria_label(copy::PERMISSIONS)
            .w(px(298.))
            .p_1()
            .rounded(sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.muted_foreground)
            .shadow_lg()
            .child(
                div()
                    .px_2()
                    .py(px(6.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .text_xs()
                    .line_height(px(16.))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(copy::PERMISSIONS),
                    )
                    .child(
                        div()
                            .flex()
                            .p(px(2.))
                            .rounded(sizes.radius_lg)
                            .bg(colors.input.opacity(0.4))
                            .children(modes),
                    )
                    .children(named.map(|(_, label, description, _)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_sm()
                                    .when(shown == current, |label| {
                                        label.text_color(colors.foreground)
                                    })
                                    .child(label),
                            )
                            // Two lines, so that the box keeps its height.
                            .child(div().min_h(px(32.)).child(description))
                    })),
            )
    }

    pub(super) fn model_lines(&self, cx: &App) -> Vec<Line> {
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
    /// Shift+Enter on the list, as Shift on a click; `false` when no model is under the keys.
    fn toggle_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let is_list = self
            .popup
            .as_ref()
            .is_some_and(|popup| popup.nested.is_none() && popup.column.is_none());
        if !is_list {
            return false;
        }
        let lines = self.model_lines(cx);
        let line = self.highlighted_line(&lines).map(|index| &lines[index]);
        let Some(Line::Model {
            instance_id,
            slug,
            unavailable: None,
            ..
        }) = line
        else {
            return false;
        };
        self.toggle_model(instance_id, slug, window, cx);
        true
    }

    pub(super) fn highlighted_line(&self, lines: &[Line]) -> Option<usize> {
        let from = self.popup.as_ref()?.highlighted;
        (from..lines.len()).find(|index| lines[*index].can_highlight())
    }

    pub(super) fn move_line(&mut self, down: bool, cx: &mut Context<Self>) {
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

    pub(super) fn pick_line(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    /// The picker's own shortcuts: the next provider, and the model at a place in the list.
    fn picker_command(
        &mut self,
        keys: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = ModifierState {
            control: keys.modifiers.control,
            alt: keys.modifiers.alt,
            shift: keys.modifiers.shift,
            platform: keys.modifiers.platform,
        };
        let context = ShortcutContext {
            composer_focus: true,
            model_picker_open: true,
            ..ShortcutContext::default()
        };
        let keymap = shortcuts::keymap(cx);
        let is_mac = cfg!(target_os = "macos");
        match keymap.command_for(&keys.key, modifiers, context, is_mac) {
            Some("modelPicker.previousProvider") => self.turn_tab(false, cx),
            Some("modelPicker.nextProvider") => self.turn_tab(true, cx),
            Some("modelPicker.toggle") => self.close_popup(window, cx),
            Some(command) => {
                let Some(number) = command
                    .strip_prefix("modelPicker.jump.")
                    .and_then(|number| number.parse::<usize>().ok())
                else {
                    return false;
                };
                let lines = self.model_lines(cx);
                let mut models = lines.iter().enumerate().filter(|(_, line)| {
                    matches!(
                        line,
                        Line::Model {
                            unavailable: None,
                            ..
                        }
                    )
                });
                if let Some((index, _)) = models.nth(number.saturating_sub(1)) {
                    self.pick_line(index, window, cx);
                }
            }
            None => return false,
        }
        true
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
    pub(super) fn turn_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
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
        let (colors, sizes) = (theme.colors, theme.sizes);
        let line = colors.border.opacity(0.7);
        let shade = colors.muted.opacity(0.4);
        let config = self.config(cx);
        let lines = self.model_lines(cx);
        let is_in_column = (self.popup.as_ref()).is_some_and(|popup| popup.column.is_some());
        let highlighted = self.highlighted_line(&lines).filter(|_| !is_in_column);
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
        let is_searching = popup.is_some_and(|popup| !popup.query(cx).trim().is_empty());
        let frequent = config
            .as_deref()
            .zip(self.picks.tab.as_deref())
            .filter(|_| !is_searching)
            .and_then(|(config, tab)| self.frequent_models(frequent(config, tab), cx));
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
        let list = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(line)
            .bg(shade)
            .children(frequent)
            .children(search.map(|search| {
                let icon = Icon::new(IconName::Search)
                    .size(px(16.))
                    .text_color(colors.muted_foreground.opacity(0.55));
                let field = Input::new(&search)
                    .small()
                    .appearance(false)
                    .bordered(false)
                    .prefix(icon);
                div().flex_none().px_3().pt(px(9.)).child(
                    div()
                        .h(px(33.))
                        .border_b_1()
                        .border_color(colors.ring)
                        // The field has a padding of its own.
                        .child(div().ml(px(-8.)).child(field)),
                )
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .pt(px(10.))
                    .pb(px(6.))
                    .map(|frame| {
                        if count == 0 {
                            frame
                                .text_center()
                                .text_sm()
                                .text_color(colors.muted_foreground)
                                .child(div().p_2().child(empty))
                        } else {
                            frame.child(rows)
                        }
                    }),
            );
        let surface = div()
            .id("composer-model-list")
            .rounded(sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .shadow_lg()
            .overflow_hidden();
        self.popup_frame(surface, cx)
            .role(Role::Dialog)
            .aria_label("Model")
            .flex()
            .flex_col()
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.picker_key("escape", window, cx);
            }))
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if enter.shift && this.thread_id().is_none() && this.toggle_highlighted(window, cx)
                {
                    cx.stop_propagation();
                    return;
                }
                this.picker_key("enter", window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                this.picker_key("up", window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                this.picker_key("down", window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                this.picker_key("left", window, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                this.picker_key("right", window, cx);
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                this.picker_key("tab", window, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                this.picker_key("shift-tab", window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let keys = &event.keystroke;
                if this.picker_command(keys, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                let is_back = keys.key == "tab" && keys.modifiers.shift;
                let key = if is_back { "shift-tab" } else { &keys.key };
                this.picker_key(key, window, cx);
            }))
            .child(
                div()
                    .h(LISTS_HEIGHT)
                    .flex()
                    .child(
                        div()
                            .w(LISTS_WIDTH)
                            .flex()
                            .overflow_hidden()
                            .children(tabs)
                            .child(list),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(COLUMN_WIDTH)
                            .border_l_1()
                            .border_color(line)
                            .bg(shade)
                            .child(self.effort_column(cx)),
                    ),
            )
            .child(self.picker_footer(cx))
            .into_any_element()
    }

    /// The models used most, above the search.
    fn frequent_models(&self, models: Vec<Model>, cx: &mut Context<Self>) -> Option<AnyElement> {
        if models.is_empty() {
            return None;
        }
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let selection = self.selection(cx);
        let config = self.config(cx);
        let rows = models.into_iter().enumerate().map(|(index, model)| {
            let fanned = self.is_fanned_out(&model.instance_id, &model.slug);
            let is_selected = fanned.unwrap_or_else(|| {
                selection.as_ref().is_some_and(|held| {
                    text(held, "instanceId") == Some(&model.instance_id)
                        && text(held, "model") == Some(&model.slug)
                })
            });
            let provider = &model.searchable.provider_display_name;
            div()
                .id(("model-frequent", index))
                .role(Role::Button)
                .aria_label(model.label.clone())
                .w_full()
                .px_2()
                .py(px(6.))
                .flex()
                .items_center()
                .gap_2()
                .rounded(sizes.radius_md)
                .cursor_pointer()
                .hover(|row| row.bg(colors.accent.opacity(0.6)))
                .text_sm()
                .child(mark(
                    driver_of(config.as_deref(), &model.instance_id),
                    provider,
                    px(16.),
                    cx,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(model.label.clone()),
                )
                .when(is_selected, |row| {
                    row.child(Icon::new(IconName::Check).size(px(14.)))
                })
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    let (instance_id, slug) = (model.instance_id.clone(), model.slug.clone());
                    if event.modifiers().shift && this.thread_id().is_none() {
                        this.toggle_model(&instance_id, &slug, window, cx);
                        return;
                    }
                    this.pick_model(instance_id, slug, window, cx);
                }))
        });
        let rows: Vec<_> = rows.collect();
        let reset = InlineButton::new("model-usage-reset", copy::RESET).on_click(cx.listener(
            |this, _, _, cx| {
                this.update_settings(json!({ "resetModelUsage": true }), cx);
            },
        ));
        Some(
            div()
                .flex_none()
                .px_2()
                .pt_2()
                .pb(px(6.))
                .border_b_1()
                .border_color(colors.border.opacity(0.7))
                .child(
                    div()
                        .px_1()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.muted_foreground)
                        .child(copy::FREQUENT)
                        .child(reset),
                )
                .child(div().mt_1().children(rows))
                .into_any_element(),
        )
    }

    /// The favourites and the providers, one below the other.
    fn model_tabs(&self, config: &Value, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let shown = self.picks.tab.as_deref();
        let tab = |at: usize, id: Option<String>, name: String, face: AnyElement, ready: bool| {
            let is_shown = shown == id.as_deref();
            div()
                .id(("model-tab", at))
                .role(Role::Tab)
                .aria_label(name.clone())
                .aria_selected(is_shown)
                .relative()
                .flex_none()
                .size(px(36.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(sizes.radius_md)
                .cursor_pointer()
                .hover(|tab| tab.bg(colors.foreground.opacity(0.1)))
                .tooltip(move |window, cx| {
                    let tip = Tooltip::new(name.clone()).side(TooltipSide::Left);
                    tip.build(window, cx)
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.open_tab(id.clone(), cx);
                }))
                .child(div().when(!ready, |face| face.opacity(0.5)).child(face))
                .when(is_shown, |tab| {
                    tab.child(
                        div()
                            .absolute()
                            .top(px(8.))
                            .right_0()
                            .w(px(3.))
                            .h(px(20.))
                            .rounded_full()
                            .bg(colors.primary),
                    )
                })
        };
        let star = Icon::new(IconName::StarFill).size(px(20.));
        let favorites = tab(
            0,
            None,
            copy::FAVORITES.to_owned(),
            star.into_any_element(),
            true,
        );
        let mut tabs = Vec::new();
        for (index, provider) in providers(config).into_iter().enumerate() {
            let name = if provider.is_ready {
                provider.name.to_owned()
            } else {
                let message = provider.message.unwrap_or_default();
                format!("{}: {}. {message}", provider.name, copy::UNAVAILABLE)
            };
            tabs.push(tab(
                index + 1,
                Some(provider.instance_id.to_owned()),
                name,
                mark(
                    driver_of(Some(config), provider.instance_id),
                    provider.name,
                    px(24.),
                    cx,
                ),
                provider.is_ready,
            ));
        }
        div()
            .id("model-tabs")
            .role(Role::TabList)
            .aria_label(copy::PROVIDERS)
            .flex_none()
            .w(px(44.))
            .h_full()
            .p_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .bg(colors.muted.opacity(0.3))
            .child(favorites)
            .child(div().flex_none().h(px(1.)).bg(colors.border.opacity(0.7)))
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
        let (colors, sizes) = (theme.colors, theme.sizes);
        let group = SharedString::from(format!("model-line-{index}"));
        let is_highlighted = highlighted == Some(index);
        let over = colors.foreground.opacity(0.09);
        let row = div()
            .id(("model-line", index))
            .group(group.clone())
            .h(ROW_HEIGHT)
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .rounded(sizes.radius_sm)
            .text_sm()
            .when(is_highlighted, |row| row.bg(over));
        let (instance_id, slug, label, provider, is_favorite, unavailable) = match line {
            Line::Heading(words) => {
                return row
                    .child(div().min_w_0().truncate().child(words.clone()))
                    .into_any_element();
            }
            Line::Legacy => {
                let words = if self.picks.shows_legacy {
                    copy::SHOW_LESS
                } else {
                    copy::SHOW_MORE
                };
                return row
                    .role(Role::ListBoxOption)
                    .aria_label(words)
                    .cursor_pointer()
                    .hover(|row| row.bg(over).text_color(colors.foreground))
                    .text_color(if is_highlighted {
                        colors.foreground
                    } else {
                        colors.muted_foreground
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.pick_line(index, window, cx);
                    }))
                    .child(words)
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
        let fanned = self.is_fanned_out(instance_id, slug);
        let is_selected = fanned.unwrap_or_else(|| {
            self.selection(cx).is_some_and(|held| {
                text(&held, "instanceId") == Some(instance_id) && text(&held, "model") == Some(slug)
            })
        });
        let (toggled_instance, toggled_slug) = (instance_id.to_owned(), slug.to_owned());
        let favorite = json!({ "setModelFavorites": [{
            "provider": instance_id, "model": slug, "favorite": !is_favorite,
        }] });
        let star = if is_favorite {
            copy::REMOVE_FAVORITE
        } else {
            copy::ADD_FAVORITE
        };
        let icon = if is_favorite {
            Icon::new(IconName::StarFill).text_color(colors.warning)
        } else {
            Icon::new(IconName::Star)
        };
        let star = IconButton::new(format!("model-favorite-{index}"), icon)
            .label(star)
            .tooltip(star)
            .size(ButtonSize::IconXs)
            .variant(ButtonVariant::GhostMuted)
            .disabled(unavailable.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.update_settings(favorite.clone(), cx);
            }));
        // Under the favorites every star is on, so it shows only where it can be used.
        let shows_star = is_highlighted || (is_favorite && self.picks.tab.is_some());
        row.role(Role::ListBoxOption)
            .aria_label(format!("{label}, {provider}"))
            .aria_selected(is_selected)
            .when(unavailable.is_some(), |row| row.opacity(0.64))
            .when(unavailable.is_none(), |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(over))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.modifiers().shift && this.thread_id().is_none() {
                            this.toggle_model(&toggled_instance, &toggled_slug, window, cx);
                            return;
                        }
                        this.pick_line(index, window, cx);
                    }))
            })
            .child(mark(
                driver_of(self.config(cx).as_deref(), instance_id),
                provider,
                px(16.),
                cx,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().min_w_0().truncate().child(label.clone()))
                    .when(is_selected, |row| {
                        row.child(Icon::new(IconName::Check).size(px(14.)))
                    })
                    .when(unavailable.is_some(), |row| {
                        row.child(
                            Badge::new(format!("model-unavailable-{index}"), copy::UNAVAILABLE)
                                .variant(BadgeVariant::Outline)
                                .size(BadgeSize::Sm),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .when(!shows_star, |star| {
                        star.opacity(0.).group_hover(group, |star| star.opacity(1.))
                    })
                    .child(star),
            )
            .into_any_element()
    }
}
