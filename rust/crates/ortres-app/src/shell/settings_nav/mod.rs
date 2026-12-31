//! Settings as the web draws it: a sheet over the app with its own sidebar, a breadcrumb and a
//! close button (`SettingsSidebarNav.tsx` and the settings route layout).

mod model;
pub mod strings;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::input::{Escape, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{FocusTrapElement as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use strings as s;

use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{
    ButtonSize, ButtonVariant, Control as _, IconButton, InputField, InputSize, Tooltip,
    snap_shot_icon,
};

/// Below this the sidebar is a column of icons, as the web's `md`.
const NARROW: f32 = 768.0;
const WIDTH: f32 = 240.0;
const COMPACT_WIDTH: f32 = 56.0;

fn entry_icon(path: &str) -> Icon {
    model::icon(path).map_or_else(snap_shot_icon, Icon::new)
}

pub struct SettingsNav {
    theme: Theme,
    path: String,
    config: Option<Arc<Value>>,
    input: Entity<InputState>,
    /// The narrow sidebar opened over the page to search.
    expanded: bool,
    highlighted: usize,
    /// One stop per entry, for the arrows.
    stops: HashMap<&'static str, FocusHandle>,
    results: ScrollHandle,
    _input: Subscription,
}

impl SettingsNav {
    pub fn new(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = input_state(window, cx, s::SEARCH);
        let _input = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            match event {
                InputEvent::Change => this.highlighted = 0,
                InputEvent::Focus => this.expanded = true,
                InputEvent::Blur => this.expanded = !this.query(cx).is_empty(),
                InputEvent::PressEnter { .. } => this.open_result(this.highlighted, window, cx),
            }
            cx.notify();
        });
        let stops = model::GROUPS
            .iter()
            .flat_map(|group| group.paths)
            .map(|path| (*path, cx.focus_handle().tab_stop(true)))
            .collect();
        Self {
            theme,
            path: String::new(),
            config: None,
            input,
            expanded: false,
            highlighted: 0,
            stops,
            results: ScrollHandle::new(),
            _input,
        }
    }

    /// What the page under the sidebar is, and what the server offers.
    pub fn show(&mut self, theme: &Theme, path: &str, config: Option<Arc<Value>>) {
        self.theme = theme.clone();
        path.clone_into(&mut self.path);
        self.config = config;
    }

    /// The web's `/` and find shortcuts.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded = true;
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_owned()
    }

    fn available(&self) -> model::Availability {
        model::Availability::from_config(self.config.as_deref())
    }

    fn found(&self, cx: &App) -> Vec<model::Found> {
        model::search(&self.query(cx), self.available())
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.highlighted = 0;
        cx.notify();
    }

    fn open_result(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(found) = self.found(cx).into_iter().nth(index) else {
            return;
        };
        self.clear(window, cx);
        self.expanded = false;
        crate::shell::replace(format!("{}#{}", found.path, found.target), cx);
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let count = self.found(cx).len();
        if count == 0 {
            return;
        }
        let step = if down { 1 } else { count - 1 };
        self.highlighted = (self.highlighted + step) % count;
        cx.stop_propagation();
        self.results.scroll_to_item(self.highlighted);
        cx.notify();
    }

    /// Arrows move between the entries without opening them.
    fn on_entry_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let available = self.available();
        let paths: Vec<&str> = model::GROUPS
            .iter()
            .flat_map(|group| available.paths(group))
            .collect();
        let focused = |path: &&str| {
            let stop = self.stops.get(*path);
            stop.is_some_and(|stop| stop.is_focused(window))
        };
        let Some(at) = paths.iter().position(focused) else {
            return;
        };
        let last = paths.len() - 1;
        let next = match event.keystroke.key.as_str() {
            "down" => (at + 1).min(last),
            "up" => at.saturating_sub(1),
            "home" => 0,
            "end" => last,
            _ => return,
        };
        cx.stop_propagation();
        if let Some(stop) = paths.get(next).and_then(|path| self.stops.get(*path)) {
            window.focus(&stop.clone(), cx);
        }
    }

    fn row(&self, id: SharedString) -> Stateful<Div> {
        let colors = &self.theme.colors;
        let hover = colors.sidebar_row_hover;
        h_flex()
            .id(ElementId::Name(id))
            .w_full()
            .gap_2()
            .px_2()
            .rounded(self.theme.sizes.radius_md)
            .text_sm()
            .hover(move |row| row.bg(hover))
    }

    fn entry(&self, path: &'static str, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        let label = model::label(path).unwrap_or_default();
        let active = model::is_active(&self.path, path);
        let row = self
            .row(path.into())
            .control(Role::Button, label, cx)
            .aria_selected(active)
            .h_8()
            .when(compact, |row| row.justify_center())
            .text_color(colors.sidebar_muted_foreground)
            .when(active, |row| {
                row.bg(colors.sidebar_row_active)
                    .text_color(colors.sidebar_foreground)
                    .font_weight(FontWeight::MEDIUM)
            })
            .when_some(self.stops.get(path), |row, stop| row.track_focus(stop))
            .child(
                entry_icon(path)
                    .size(px(16.))
                    .text_color(colors.sidebar_icon_color),
            )
            .when(!compact, |row| {
                row.child(div().min_w_0().truncate().child(label))
            })
            .when(compact, |row| {
                row.tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
            })
            .on_click(move |_, _, cx| crate::shell::replace(path, cx));
        row.into_any_element()
    }

    fn entries(&self, compact: bool, cx: &mut Context<Self>) -> Div {
        let available = self.available();
        let muted = self.theme.colors.sidebar_muted_foreground;
        let border = self.theme.colors.sidebar_border;
        let mut groups = Vec::new();
        for (index, group) in model::GROUPS.iter().enumerate() {
            let rows: Vec<AnyElement> = available
                .paths(group)
                .map(|path| self.entry(path, compact, cx))
                .collect();
            let column = v_flex()
                .id(("settings-nav-group", index))
                .role(Role::Group)
                .aria_label(group.heading)
                .gap_1()
                .when(compact && index > 0, |group| {
                    group.pt_4().border_t_1().border_color(border)
                })
                .when(!compact && !group.heading_hidden, |column| {
                    column.child(
                        div()
                            .px_2()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(muted)
                            .child(group.heading),
                    )
                })
                .children(rows);
            groups.push(column);
        }
        v_flex()
            .gap_4()
            .on_key_down(cx.listener(Self::on_entry_key))
            .children(groups)
    }

    fn search_box(&self, searching: bool, cx: &mut Context<Self>) -> Div {
        let muted = self.theme.colors.sidebar_muted_foreground;
        h_flex()
            .h_8()
            .gap_2()
            .px_2()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(false, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(true, cx)))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if !this.query(cx).is_empty() {
                    cx.stop_propagation();
                    this.clear(window, cx);
                }
            }))
            .child(Icon::new(IconName::Search).size(px(16.)).text_color(muted))
            .child(
                div().flex_1().min_w_0().child(
                    InputField::new("settings-search", self.input.clone())
                        .size(InputSize::Compact)
                        .aria_label(s::SEARCH_SETTINGS),
                ),
            )
            .child(if searching {
                IconButton::new("settings-search-clear", IconName::X)
                    .label(s::CLEAR_SEARCH)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconMicro)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clear(window, cx);
                        this.focus_search(window, cx);
                    }))
                    .into_any_element()
            } else {
                div()
                    .px_1p5()
                    .rounded(self.theme.sizes.radius_sm)
                    .border_1()
                    .border_color(self.theme.colors.sidebar_border)
                    .text_xs()
                    .text_color(muted)
                    .child("/")
                    .into_any_element()
            })
    }

    fn results(&self, found: &[model::Found], cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        if found.is_empty() {
            return div()
                .px_2()
                .py_6()
                .text_center()
                .text_xs()
                .text_color(colors.sidebar_muted_foreground)
                .child(s::NOTHING_FOUND)
                .into_any_element();
        }
        let rows = found.iter().enumerate().map(|(index, found)| {
            let active = index == self.highlighted;
            self.row(format!("settings-result-{index}").into())
                .role(Role::ListBoxOption)
                .aria_label(found.title)
                .aria_selected(active)
                .flex_none()
                .items_start()
                .min_h_10()
                .py_1p5()
                .cursor_pointer()
                .when(active, |row| row.bg(colors.sidebar_row_active))
                .child(
                    entry_icon(found.path)
                        .size(px(16.))
                        .mt(px(2.))
                        .text_color(colors.sidebar_icon_color),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(found.title),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(colors.sidebar_muted_foreground)
                                .child(model::label(found.path).unwrap_or_default()),
                        ),
                )
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.highlighted != index {
                        this.highlighted = index;
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_result(index, window, cx);
                }))
        });
        v_flex()
            .id("settings-results")
            .role(Role::ListBox)
            .aria_label(s::RESULTS)
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.results)
            .children(rows.collect::<Vec<_>>())
            .into_any_element()
    }
}

impl Render for SettingsNav {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width < px(NARROW);
        let compact = narrow && !self.expanded;
        let found = self.found(cx);
        let searching = !self.query(cx).is_empty();
        let body = if compact {
            v_flex()
                .id("settings-nav-scroll")
                .flex_1()
                .min_h_0()
                .gap_2()
                .overflow_y_scroll()
                .child(
                    h_flex().w_full().justify_center().child(
                        IconButton::new("settings-search-open", IconName::Search)
                            .label(s::SEARCH_SETTINGS)
                            .tooltip(s::SEARCH_SETTINGS)
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconSm)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.focus_search(window, cx);
                            })),
                    ),
                )
                .child(self.entries(true, cx))
                .into_any_element()
        } else if searching {
            self.results(&found, cx)
        } else {
            v_flex()
                .id("settings-nav-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(self.entries(false, cx))
                .into_any_element()
        };
        v_flex()
            .id("settings-nav")
            .role(Role::Navigation)
            .aria_label(s::SECTIONS)
            .h_full()
            .flex_shrink_0()
            .gap_2()
            .p_2()
            .border_r_1()
            .border_color(self.theme.colors.sidebar_border)
            .bg(self.theme.colors.sidebar)
            .text_color(self.theme.colors.sidebar_foreground)
            .map(|nav| match (narrow, compact) {
                (_, true) => nav.w(px(COMPACT_WIDTH)),
                (true, false) => nav.absolute().inset_0().occlude(),
                (false, false) => nav.w(px(WIDTH)),
            })
            .when(!compact, |nav| nav.child(self.search_box(searching, cx)))
            .child(body)
    }
}

/// The sheet Settings and Usage lie on, over the app. A click beside it closes it. Settings
/// brings its sidebar and gets a breadcrumb; other pages draw their own header.
pub fn sheet(
    theme: &Theme,
    label: &'static str,
    nav: Option<Entity<SettingsNav>>,
    pathname: &str,
    page: AnyElement,
    focus: &FocusHandle,
    window: &Window,
) -> AnyElement {
    let colors = &theme.colors;
    let size = window.viewport_size();
    let inset = if size.width >= px(1024.) {
        px(40.)
    } else if size.width >= px(640.) {
        px(24.)
    } else {
        px(0.)
    };
    let narrow = size.width < px(NARROW);
    let muted = colors.muted_foreground;
    let crumbs = h_flex()
        .id("settings-breadcrumb")
        .aria_label(s::BREADCRUMB)
        .gap_1p5()
        .min_w_0()
        .text_sm()
        .map(|crumbs| match model::label(pathname) {
            Some(label) => crumbs
                .child(div().text_color(muted).child(s::SETTINGS))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(14.))
                        .text_color(muted),
                )
                .child(div().truncate().child(label)),
            None => crumbs.child(s::SETTINGS),
        });
    let header = h_flex()
        .h(px(48.))
        .flex_shrink_0()
        .gap_3()
        .pl_5()
        .pr_2()
        .border_b_1()
        .border_color(colors.border)
        .child(crumbs)
        .child(div().flex_1())
        .child(
            IconButton::new("settings-close", IconName::X)
                .label(s::CLOSE)
                .tooltip(s::CLOSE_ESC)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconSm)
                .on_click(|_, _, cx| crate::shell::close_modal(cx)),
        );
    let card = h_flex()
        .id("settings-sheet")
        .role(Role::Dialog)
        .aria_label(label)
        .track_focus(focus)
        .occlude()
        .relative()
        .items_stretch()
        .size_full()
        .max_w(px(1280.))
        .max_h(px(960.))
        .overflow_hidden()
        .bg(colors.background)
        .when(inset > px(0.), |card| {
            card.rounded(theme.sizes.radius_2xl)
                .border_1()
                .border_color(colors.border)
                .shadow_lg()
        })
        // The narrow sidebar opened to search lies over the page, not beside it.
        .children(nav.clone())
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .when(narrow, |column| column.overflow_hidden())
                .when(nav.is_some(), |column| column.child(header))
                .child(v_flex().flex_1().min_h_0().w_full().child(page)),
        )
        .focus_trap("settings-trap", focus);
    div()
        .id("settings-backdrop")
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .p(inset)
        .bg(theme.dialog_backdrop())
        .on_click(|_, _, cx| crate::shell::close_modal(cx))
        .child(card)
        .into_any_element()
}
