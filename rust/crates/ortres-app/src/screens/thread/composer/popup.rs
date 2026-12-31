//! The lists that open above the message box and the parts around it, one at a time.

use std::time::{Duration, Instant};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::state::Composer;
use crate::theme::Theme;
use crate::ui::{MenuItem, MenuPopup, MenuRadioItem, Tooltip, TooltipSide};

/// A click on the button of a list closes it before the button hears of the click.
const SAME_CLICK: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopupKind {
    /// The rare answers to the approval with this request id.
    MoreAnswers(String),
    Models,
    Effort,
    /// The choices of the model option with this id.
    ModelOption(String),
    Permissions,
    Projects,
    Profiles,
    Stash,
    /// The picture of the attachment with this id, large.
    Image(u64),
}

pub struct Popup {
    pub kind: PopupKind,
    pub highlighted: usize,
    /// The row of the effort column the keys act on, instead of the list of models.
    pub column: Option<usize>,
    /// A list that hangs on a row of this one, and its highlighted row.
    pub nested: Option<(PopupKind, usize)>,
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
    label: SharedString,
    tip: Option<SharedString>,
    warning: Option<SharedString>,
    /// Whether it is the current one, in a list where one is.
    is_checked: Option<bool>,
    has_no_mark: bool,
    is_disabled: bool,
}

impl Choice {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            tip: None,
            warning: None,
            is_checked: None,
            has_no_mark: false,
            is_disabled: false,
        }
    }

    pub fn tip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tip = Some(tip.into());
        self
    }

    /// Marks the row with a warning sign, which says why under the pointer.
    pub fn warning(mut self, warning: impl Into<SharedString>) -> Self {
        self.warning = Some(warning.into());
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.is_checked = Some(checked);
        self
    }

    /// Shows the current one by its background alone.
    pub fn without_mark(mut self) -> Self {
        self.has_no_mark = true;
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

/// `trigger` with the list above it, moved as far as the window needs.
pub fn anchored(trigger: impl IntoElement, edge: Edge, popup: Option<AnyElement>) -> Div {
    div()
        .relative()
        .flex_none()
        .child(trigger)
        .children(popup.map(|popup| {
            let place = div().absolute().top(px(-4.));
            let (place, corner) = match edge {
                Edge::Left => (place.left_0(), Anchor::BottomLeft),
                Edge::Right => (place.right_0(), Anchor::BottomRight),
            };
            place.child(floating(corner, popup))
        }))
}

/// `popup` over the page, with `corner` where it is drawn.
pub fn floating(corner: Anchor, popup: impl IntoElement) -> Deferred {
    let place = gpui_kit::anchored()
        .anchor(corner)
        .snap_to_window_with_margin(Edges::all(px(8.)))
        .child(popup);
    deferred(place).with_priority(1)
}

/// The number of rows above and below, for the arrow keys. `None` for any other key.
pub fn step(key: &str, highlighted: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match key {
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
            column: None,
            nested: None,
            focus,
            search,
            scroll: UniformListScrollHandle::new(),
            _search: typed,
        });
        cx.notify();
    }

    pub fn close_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.viewed.clear();
        if self.popup.take().is_some() {
            self.focus(window, cx);
        }
        cx.notify();
    }

    /// Opens a list with this row highlighted, or closes it when it is open.
    pub fn toggle_popup_at(
        &mut self,
        kind: PopupKind,
        highlighted: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_popup(kind, None, window, cx);
        if let Some(popup) = &mut self.popup {
            popup.highlighted = highlighted;
        }
    }

    /// Opens or closes a list on a row of the open one.
    pub fn toggle_nested(&mut self, kind: PopupKind, highlighted: usize, cx: &mut Context<Self>) {
        let closed = self.closed_popup.take();
        let just_closed =
            closed.is_some_and(|(held, at)| held == kind && at.elapsed() < SAME_CLICK);
        if let Some(popup) = &mut self.popup {
            let is_open = popup.nested.as_ref().is_some_and(|(held, _)| *held == kind);
            popup.nested = (!is_open && !just_closed).then_some((kind, highlighted));
        }
        cx.notify();
    }

    /// Makes `surface` an open list: it has the keyboard, and a click outside closes it.
    pub fn popup_frame(&self, surface: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let focus = self.popup.as_ref().map(|popup| popup.focus.clone());
        surface
            .occlude()
            .when_some(focus, |surface, focus| surface.track_focus(&focus))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                // The click may be in the list that hangs on this one.
                if this
                    .popup
                    .as_ref()
                    .is_some_and(|popup| popup.nested.is_some())
                {
                    return;
                }
                if let Some(popup) = this.popup.take() {
                    this.closed_popup = Some((popup.kind, Instant::now()));
                    cx.notify();
                }
            }))
    }

    /// The same for the list that hangs on a row of another.
    pub fn nested_frame(&self, surface: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        surface
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if let Some(popup) = &mut this.popup
                    && let Some((kind, _)) = popup.nested.take()
                {
                    this.closed_popup = Some((kind, Instant::now()));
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
        let list = self.choice_rows(id, rows, highlighted, pick, cx);
        self.popup_frame(div().id(id), cx)
            .role(Role::Menu)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" => this.close_popup(window, cx),
                    "enter" | "space" if enabled.get(highlighted) == Some(&true) => {
                        pick(this, highlighted, window, cx);
                    }
                    _ => {
                        if let Some(next) = step(&event.keystroke.key, highlighted, enabled.len())
                            && let Some(popup) = &mut this.popup
                        {
                            popup.highlighted = next;
                            cx.notify();
                        }
                    }
                }
            }))
            .child(list)
            .into_any_element()
    }

    pub fn choice_rows(
        &self,
        id: &'static str,
        rows: Vec<Choice>,
        highlighted: usize,
        pick: Pick,
        cx: &mut Context<Self>,
    ) -> MenuPopup {
        let theme = Theme::installed(cx);
        let (accent, radius) = (theme.colors.accent, theme.sizes.radius_sm);
        let mut list = MenuPopup::new(format!("{id}-rows"));
        for (index, row) in rows.into_iter().enumerate() {
            let name = format!("{id}-{index}");
            let click = cx.listener(move |this, _: &ClickEvent, window, cx| {
                pick(this, index, window, cx);
            });
            let item = match row.is_checked {
                Some(is_checked) => MenuRadioItem::new(name, row.label, is_checked)
                    .hide_indicator(row.has_no_mark)
                    .disabled(row.is_disabled)
                    .on_click(click)
                    .into_any_element(),
                None => {
                    let item = MenuItem::new(name, row.label)
                        .selected(index == highlighted)
                        .disabled(row.is_disabled)
                        .on_click(click);
                    match row.warning {
                        Some(warning) => item.warning(warning),
                        None => item,
                    }
                    .into_any_element()
                }
            };
            list = list.child(
                div()
                    .id((id, index))
                    .rounded(radius)
                    .when(index == highlighted, |row| row.bg(accent))
                    .when_some(row.tip, |row, tip| {
                        row.tooltip(move |window, cx| {
                            let tip = Tooltip::new(tip.clone()).side(TooltipSide::Right);
                            tip.build(window, cx)
                        })
                    })
                    .child(item),
            );
        }
        list
    }
}
