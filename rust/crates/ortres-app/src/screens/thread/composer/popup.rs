//! The lists that open above the message box and the parts around it, one at a time.

use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::state::Composer;
use crate::theme::Theme;

/// A click on the button of a list closes it before the button hears of the click.
const SAME_CLICK: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopupKind {
    /// The rare answers to the approval with this request id.
    MoreAnswers(String),
    Models,
    Effort,
    Permissions,
    Projects,
    Stash,
    /// The picture of the attachment with this id, large.
    Image(u64),
}

pub struct Popup {
    pub kind: PopupKind,
    pub highlighted: usize,
    pub focus: FocusHandle,
    pub search: Option<Entity<InputState>>,
    pub scroll: UniformListScrollHandle,
    _search: Option<Subscription>,
}

impl Popup {
    pub fn query(&self, cx: &App) -> SharedString {
        let search = self.search.as_ref();
        search.map_or_else(SharedString::default, |search| search.read(cx).value())
    }
}

/// One line of a list.
pub struct Choice {
    pub label: SharedString,
    pub description: Option<SharedString>,
    pub icon: Option<IconName>,
    pub is_checked: bool,
    pub is_disabled: bool,
}

impl Choice {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            description: None,
            icon: None,
            is_checked: false,
            is_disabled: false,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.is_checked = checked;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.is_disabled = disabled;
        self
    }
}

pub type Pick = fn(&mut Composer, usize, &mut Window, &mut Context<Composer>);

/// Where a list hangs on its button.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
}

/// `trigger` with the list above it.
pub fn anchored(trigger: impl IntoElement, edge: Edge, popup: Option<AnyElement>) -> Div {
    div()
        .relative()
        .flex_none()
        .child(trigger)
        .children(popup.map(|popup| {
            let place = div().absolute().bottom_full().mb(px(6.));
            let place = match edge {
                Edge::Left => place.left_0(),
                Edge::Right => place.right_0(),
            };
            deferred(place.child(popup)).with_priority(1)
        }))
}

/// The number of rows above and below, for the arrow keys. `None` for any other key.
pub fn step(event: &KeyDownEvent, highlighted: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match event.keystroke.key.as_str() {
        "down" => Some(if highlighted >= last {
            0
        } else {
            highlighted + 1
        }),
        "up" => Some(highlighted.checked_sub(1).unwrap_or(last).min(last)),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

impl Composer {
    pub fn popup_is(&self, kind: &PopupKind) -> bool {
        self.popup.as_ref().is_some_and(|popup| popup.kind == *kind)
    }

    /// Opens a list, or closes it when it is open.
    pub fn toggle_popup(
        &mut self,
        kind: PopupKind,
        search: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closed = self.closed_popup.take();
        let just_closed =
            closed.is_some_and(|(held, at)| held == kind && at.elapsed() < SAME_CLICK);
        if just_closed || self.popup_is(&kind) {
            self.close_popup(window, cx);
            return;
        }
        let search = search
            .map(|placeholder| cx.new(|cx| InputState::new(window, cx).placeholder(placeholder)));
        let typed = search.as_ref().map(|search| {
            cx.subscribe(search, |this, _, event, cx| {
                if matches!(event, InputEvent::Change)
                    && let Some(popup) = &mut this.popup
                {
                    popup.highlighted = 0;
                    popup.scroll.scroll_to_item(0, ScrollStrategy::Top);
                    cx.notify();
                }
            })
        });
        let focus = cx.focus_handle();
        match &search {
            Some(search) => search.update(cx, |search, cx| search.focus(window, cx)),
            None => focus.focus(window, cx),
        }
        self.menu.close();
        self.popup = Some(Popup {
            kind,
            highlighted: 0,
            focus,
            search,
            scroll: UniformListScrollHandle::new(),
            _search: typed,
        });
        cx.notify();
    }

    pub fn close_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.take().is_some() {
            self.focus(window, cx);
        }
        cx.notify();
    }

    /// The box of an open list; a click outside closes it.
    pub fn popup_surface(&self, id: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let font = theme.typography.interface_font_family.clone();
        let focus = self.popup.as_ref().map(|popup| popup.focus.clone());
        div()
            .id(id)
            .occlude()
            .when_some(focus, |surface, focus| surface.track_focus(&focus))
            .p_1()
            .bg(colors.popover)
            .text_color(colors.popover_foreground)
            .border_1()
            .border_color(colors.border)
            .rounded(sizes.radius_lg)
            .shadow_lg()
            .font_family(font)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if let Some(popup) = this.popup.take() {
                    this.closed_popup = Some((popup.kind, Instant::now()));
                    cx.notify();
                }
            }))
    }

    /// A list of a few choices, for the mouse and the arrow keys.
    pub fn choices(
        &mut self,
        id: &'static str,
        rows: Vec<Choice>,
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let highlighted = self.popup.as_ref().map_or(0, |popup| popup.highlighted);
        let enabled: Vec<bool> = rows.iter().map(|row| !row.is_disabled).collect();
        let list = rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| self.choice(id, index, row, index == highlighted, pick, cx));
        let list: Vec<AnyElement> = list.collect();
        self.popup_surface(id, cx)
            .min_w(px(224.))
            .max_w(px(320.))
            .role(Role::Menu)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" => this.close_popup(window, cx),
                    "enter" | "space" if enabled.get(highlighted) == Some(&true) => {
                        pick(this, highlighted, window, cx);
                    }
                    _ => {
                        if let Some(next) = step(event, highlighted, enabled.len())
                            && let Some(popup) = &mut this.popup
                        {
                            popup.highlighted = next;
                            cx.notify();
                        }
                    }
                }
            }))
            .children(list)
            .into_any_element()
    }

    fn choice(
        &self,
        id: &'static str,
        index: usize,
        row: Choice,
        is_highlighted: bool,
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes, text) = (theme.colors, theme.sizes, theme.typography.text_2xs);
        div()
            .id((id, index))
            .role(Role::MenuItem)
            .aria_label(row.label.clone())
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(sizes.radius_sm)
            .text_sm()
            .when(is_highlighted, |row| row.bg(colors.accent))
            .when(row.is_disabled, |row| row.opacity(0.5))
            .when(!row.is_disabled, |line| {
                line.cursor_pointer()
                    .hover(|line| line.bg(colors.accent))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        pick(this, index, window, cx);
                    }))
            })
            .children(
                row.icon
                    .map(|icon| Icon::new(icon).small().text_color(colors.icon_muted)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(row.label)
                    .children(row.description.map(|description| {
                        div()
                            .text_size(text)
                            .text_color(colors.secondary_label)
                            .child(description)
                    })),
            )
            .when(row.is_checked, |line| {
                line.child(Icon::new(IconName::Check).small())
            })
            .into_any_element()
    }
}
