//! A searchable list in a popup, as the web app's `Combobox` with a search field: type to
//! narrow, arrows to move, Enter to choose. The popover around it closes with Escape.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::component::input::{InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{InputField, InputSize};

const ROW_HEIGHT: f32 = 32.0;
const SHOWN_ROWS: usize = 9;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub value: SharedString,
    pub label: SharedString,
    /// Muted text at the end of the row.
    pub detail: Option<SharedString>,
    pub icon: Option<IconName>,
    pub selected: bool,
    pub disabled: bool,
    /// Stays in the list whatever is typed.
    pub always: bool,
}

impl Item {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            detail: None,
            icon: None,
            selected: false,
            disabled: false,
            always: false,
        }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn always(mut self) -> Self {
        self.always = true;
        self
    }
}

pub enum PickerEvent {
    Picked {
        value: SharedString,
        shift: bool,
    },
    QueryChanged(SharedString),
    /// The last row came into view, so a list that has more can load it.
    EndReached,
}

pub struct Picker {
    items: Rc<Vec<Item>>,
    /// Indexes into `items` of the rows shown.
    shown: Vec<usize>,
    highlighted: usize,
    empty: SharedString,
    input: Entity<InputState>,
    scroll: UniformListScrollHandle,
    _input: Subscription,
}

impl EventEmitter<PickerEvent> for Picker {}

/// The rows whose label has `query`, in their order.
pub fn matching(items: &[Item], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    (0..items.len())
        .filter(|&index| {
            let item = &items[index];
            item.always || item.label.to_lowercase().contains(&query)
        })
        .collect()
}

impl Picker {
    pub fn new(
        placeholder: impl Into<SharedString>,
        empty: impl Into<SharedString>,
        items: Vec<Item>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = input_state(window, cx, placeholder);
        let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.highlighted = 0;
                this.filter(cx);
                cx.emit(PickerEvent::QueryChanged(this.input.read(cx).value()));
            }
            InputEvent::PressEnter { shift, .. } => this.pick(this.highlighted, *shift, cx),
            InputEvent::Focus | InputEvent::Blur => {}
        });
        input.update(cx, |input, cx| input.focus(window, cx));
        let mut this = Self {
            shown: Vec::new(),
            items: Rc::new(items),
            highlighted: 0,
            empty: empty.into(),
            input,
            scroll: UniformListScrollHandle::new(),
            _input: subscription,
        };
        this.filter(cx);
        this
    }

    pub fn set_items(&mut self, items: Vec<Item>, cx: &mut Context<Self>) {
        if *self.items != items {
            self.items = Rc::new(items);
            self.filter(cx);
        }
    }

    fn filter(&mut self, cx: &mut Context<Self>) {
        self.shown = matching(&self.items, &self.input.read(cx).value());
        self.highlighted = self.highlighted.min(self.shown.len().saturating_sub(1));
        cx.notify();
    }

    fn pick(&mut self, position: usize, shift: bool, cx: &mut Context<Self>) {
        let item = self.shown.get(position).and_then(|&at| self.items.get(at));
        if let Some(item) = item.filter(|item| !item.disabled) {
            cx.emit(PickerEvent::Picked {
                value: item.value.clone(),
                shift,
            });
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let last = self.shown.len().saturating_sub(1);
        self.highlighted = if down {
            (self.highlighted + 1).min(last)
        } else {
            self.highlighted.saturating_sub(1)
        };
        // A single-line field would swallow the key without using it.
        cx.stop_propagation();
        self.scroll
            .scroll_to_item(self.highlighted, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn row(&self, position: usize, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.items.get(*self.shown.get(position)?)?;
        let muted = theme.colors.muted_foreground;
        let row = h_flex()
            .id(("picker-row", position))
            .role(Role::ListBoxOption)
            .aria_label(item.label.clone())
            .aria_selected(item.selected)
            .h(px(ROW_HEIGHT))
            .w_full()
            .gap_2()
            .px_2()
            .rounded(theme.sizes.radius_md)
            .text_color(if item.disabled {
                muted
            } else {
                theme.colors.popover_foreground
            })
            .when(position == self.highlighted, |row| {
                row.bg(theme.colors.accent)
            })
            .when(!item.disabled, |row| {
                row.cursor_pointer()
                    .hover(|row| row.bg(theme.colors.accent))
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.pick(position, event.modifiers().shift, cx);
                    }))
            })
            .children(
                item.icon
                    .map(|icon| Icon::new(icon).size(px(16.)).text_color(muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(item.label.clone()),
            )
            .children(item.detail.clone().map(|detail| {
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(muted)
                    .child(detail)
            }))
            .when(item.selected, |row| {
                row.child(Icon::new(IconName::Check).size(px(14.)))
            });
        Some(row.into_any_element())
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let count = self.shown.len();
        let height = px(ROW_HEIGHT * count.min(SHOWN_ROWS) as f32);
        let list = {
            let theme = theme.clone();
            uniform_list(
                "picker-rows",
                count,
                cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                    if range.end == this.shown.len() {
                        cx.emit(PickerEvent::EndReached);
                    }
                    range
                        .filter_map(|position| this.row(position, &theme, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .w_full()
            .h(height)
        };
        v_flex()
            .w(px(288.))
            .gap_1()
            .text_sm()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(false, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(true, cx)))
            .child(InputField::new("picker-search", self.input.clone()).size(InputSize::Compact))
            .child(if count == 0 {
                div()
                    .py_4()
                    .text_center()
                    .text_color(theme.colors.muted_foreground)
                    .child(self.empty.clone())
                    .into_any_element()
            } else {
                list.into_any_element()
            })
    }
}
