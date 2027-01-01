//! The widths of the list and the panel beside the open conversation, which the user can drag.

use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::AgentsPage;
use super::strings as s;
use crate::live;
use crate::theme::Theme;

const DEFAULT: f32 = 300.;
const MIN: f32 = 240.;
/// What the conversation between them keeps.
const MAIN_MIN: f32 = 400.;
const STEP: f32 = 16.;
/// Dragging changes the width all the time; the file is written once it rests.
const SAVE_AFTER: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    List,
    Panel,
}

impl Side {
    const fn preference(self) -> &'static str {
        match self {
            Self::List => "agentsListWidth",
            Self::Panel => "agentsPanelWidth",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Columns {
    pub list: f32,
    pub panel: f32,
}

impl Columns {
    pub fn load(preferences: &Value) -> Self {
        let width = |side: Side| {
            let held = preferences.get(side.preference()).and_then(Value::as_f64);
            held.map_or(DEFAULT, |width| (width as f32).max(MIN))
        };
        Self {
            list: width(Side::List),
            panel: width(Side::Panel),
        }
    }

    /// The widths in a page this wide. Without room the panel gives way first, then the list.
    pub fn fit(self, page: f32, has_panel: bool) -> Self {
        let beside = if has_panel { self.panel } else { 0. };
        let missing = (self.list + beside + MAIN_MIN - page).max(0.);
        let panel = (self.panel - missing).max(MIN.min(self.panel));
        let gained = if has_panel { self.panel - panel } else { 0. };
        Self {
            list: (self.list - (missing - gained)).max(MIN),
            panel,
        }
    }

    /// Gives one side `width`, as far as the other and the conversation keep their room.
    pub fn resize(&mut self, side: Side, width: f32, page: f32, has_panel: bool) {
        let shown = self.fit(page, has_panel);
        let other = match side {
            Side::List if has_panel => shown.panel,
            Side::List => 0.,
            Side::Panel => shown.list,
        };
        let width = width.min(page - MAIN_MIN - other).max(MIN);
        match side {
            Side::List => self.list = width,
            Side::Panel => self.panel = width,
        }
    }
}

/// What is dragged: the edge of this side.
pub struct Edge(pub Side);

impl Render for Edge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl AgentsPage {
    fn set_width(&mut self, side: Side, width: f32, cx: &mut Context<Self>) {
        let has_panel = self.panel_beside;
        self.columns.resize(side, width, self.page_width, has_panel);
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                let width = match side {
                    Side::List => this.columns.list,
                    Side::Panel => this.columns.panel,
                };
                // The width holds until the app closes, also when the file cannot be written.
                let _ = live::save_preferences(cx, &[(side.preference(), json!(width.round()))]);
            });
        }));
        cx.notify();
    }

    pub(super) fn drag_edge(&mut self, event: &DragMoveEvent<Edge>, cx: &mut Context<Self>) {
        let (side, at) = (event.drag(cx).0, event.event.position.x);
        let width = match side {
            Side::List => at - event.bounds.left(),
            Side::Panel => event.bounds.right() - at,
        };
        self.set_width(side, f32::from(width), cx);
    }

    /// The handle on the inner edge of a side, to lie over it.
    pub(super) fn edge(&self, side: Side, theme: &Theme, cx: &Context<Self>) -> AnyElement {
        let shown = self.columns.fit(self.page_width, self.panel_beside);
        let (id, label, width) = match side {
            Side::List => ("agents-list-edge", s::RESIZE_LIST, shown.list),
            Side::Panel => ("agents-panel-edge", s::RESIZE_PANEL, shown.panel),
        };
        let line = theme.colors.ring.opacity(0.6);
        let handle = div()
            .id(id)
            .role(Role::Splitter)
            .aria_label(label)
            .tab_index(0)
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(4.))
            .cursor_col_resize()
            .hover(move |style| style.bg(line))
            .focus_visible(move |style| style.bg(line))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let step = match event.keystroke.key.as_str() {
                    "right" => STEP,
                    "left" => -STEP,
                    _ => return,
                };
                cx.stop_propagation();
                let wider = if side == Side::List { step } else { -step };
                this.set_width(side, width + wider, cx);
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.set_width(side, DEFAULT, cx);
                }
            }))
            .on_drag(Edge(side), move |_, _, _, cx| cx.new(|_| Edge(side)));
        match side {
            Side::List => handle.right_0(),
            Side::Panel => handle.left_0(),
        }
        .test_support()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    const WIDE: f32 = 1400.;

    fn columns(list: f32, panel: f32) -> Columns {
        Columns { list, panel }
    }

    #[test]
    fn the_conversation_keeps_its_room() {
        let mut held = columns(300., 300.);
        held.resize(Side::List, 2000., WIDE, true);
        assert_eq!(held, columns(700., 300.));
        held.resize(Side::List, 10., WIDE, true);
        assert_eq!(held, columns(240., 300.));
        held.resize(Side::List, 2000., WIDE, false);
        assert_eq!(held, columns(1000., 300.));
        let mut held = columns(300., 300.);
        held.resize(Side::Panel, 2000., WIDE, true);
        assert_eq!(held, columns(300., 700.));
    }

    #[test]
    fn a_smaller_window_takes_from_the_panel_first() {
        let held = columns(400., 500.);
        assert_eq!(held.fit(WIDE, true), held);
        assert_eq!(held.fit(1200., true), columns(400., 400.));
        assert_eq!(held.fit(960., true), columns(320., 240.));
        assert_eq!(held.fit(500., true), columns(240., 240.));
        assert_eq!(held.fit(700., false).list, 300.);
    }

    #[test]
    fn what_was_saved_comes_back() {
        assert_eq!(Columns::load(&Value::Null), columns(300., 300.));
        let held = json!({"agentsListWidth": 420, "agentsPanelWidth": 20});
        assert_eq!(Columns::load(&held), columns(420., 240.));
    }
}
