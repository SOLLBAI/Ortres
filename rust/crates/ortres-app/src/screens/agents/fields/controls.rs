//! Controls that follow a value and tell their page when the user changes it.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::combobox::{Combobox, ComboboxEvent, ComboboxState};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select as KitSelect, SelectEvent, SelectState};
use gpui_kit::component::{Icon, IndexPath, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::kit::pressable;
use super::strings as s;
use crate::theme::Theme;
use crate::ui::input::{input_state, textarea_state};
use crate::ui::{Badge, BadgeVariant, InputField, InputSize, SelectOption, TextareaField};

type Options = SearchableVec<SelectOption>;

/// A one-line text field.
pub struct Line {
    pub state: Entity<InputState>,
    _changes: Subscription,
}

impl Line {
    pub fn new<V: 'static>(
        value: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let state = input_state(window, cx, placeholder);
        state.update(cx, |state, cx| {
            state.set_value(value.to_owned(), window, cx);
        });
        let changes = cx.subscribe_in(&state, window, move |view, state, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                let value = state.read(cx).value().to_string();
                on_change(view, value, window, cx);
            }
        });
        Self {
            state,
            _changes: changes,
        }
    }

    /// Takes a value that was changed somewhere else.
    pub fn follow(&self, value: &str, window: &mut Window, cx: &mut App) {
        if self.state.read(cx).value().as_ref() != value {
            self.state.update(cx, |state, cx| {
                state.set_value(value.to_owned(), window, cx);
            });
        }
    }

    pub fn field(&self, id: impl Into<SharedString>, label: &'static str) -> InputField {
        InputField::new(id, self.state.clone())
            .size(InputSize::Sm)
            .aria_label(label)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }
}

/// A text field of several lines.
pub struct Block {
    pub state: Entity<TextareaState>,
    _changes: Subscription,
}

impl Block {
    pub fn new<V: 'static>(
        value: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        Self::over(
            textarea_state(window, cx, placeholder),
            value,
            window,
            cx,
            on_change,
        )
    }

    /// As tall as its text, between `rows.0` and `rows.1` lines. Enter submits.
    pub fn growing<V: 'static>(
        value: &str,
        placeholder: &'static str,
        rows: (usize, usize),
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(placeholder)
                .auto_grow(rows.0, rows.1)
        });
        state.update(cx, |state, cx| state.set_submit_on_enter(true, cx));
        Self::over(state, value, window, cx, on_change)
    }

    fn over<V: 'static>(
        state: Entity<TextareaState>,
        value: &str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        state.update(cx, |state, cx| {
            state.set_value(value.to_owned(), window, cx);
        });
        let changes = cx.subscribe_in(&state, window, move |view, state, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                let value = state.read(cx).value().to_string();
                on_change(view, value, window, cx);
            }
        });
        Self {
            state,
            _changes: changes,
        }
    }

    pub fn follow(&self, value: &str, window: &mut Window, cx: &mut App) {
        if self.state.read(cx).value().as_ref() != value {
            self.state.update(cx, |state, cx| {
                state.set_value(value.to_owned(), window, cx);
            });
        }
    }

    pub fn field(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        height: Pixels,
    ) -> TextareaField {
        TextareaField::new(id, self.state.clone())
            .height(height)
            .aria_label(label)
    }
}

/// A list to pick one of, with a search field when it can be long.
pub struct Choice {
    state: Entity<SelectState<Options>>,
    options: Vec<SelectOption>,
    _changes: Subscription,
}

impl Choice {
    pub fn new<V: 'static>(
        searchable: bool,
        window: &mut Window,
        cx: &mut Context<V>,
        on_pick: impl Fn(&mut V, &str, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let state = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx)
                .searchable(searchable)
        });
        let changes = cx.subscribe_in(&state, window, move |view, _, event, window, cx| {
            let SelectEvent::Confirm(picked): &SelectEvent<Options> = event;
            if let Some(value) = picked {
                on_pick(view, value, window, cx);
            }
        });
        Self {
            state,
            options: Vec::new(),
            _changes: changes,
        }
    }

    /// The control with `options`, showing `value`, or `missing` when that is none of them.
    pub fn show(
        &mut self,
        options: Vec<SelectOption>,
        value: &str,
        missing: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) -> KitSelect<Options> {
        if self.options != options {
            self.options.clone_from(&options);
            self.state.update(cx, |state, cx| {
                state.set_items(SearchableVec::new(options), window, cx);
                state.set_selected_index(None, window, cx);
            });
        }
        let index = self
            .options
            .iter()
            .position(|option| option.value().as_ref() == value);
        let shown = self
            .state
            .read(cx)
            .selected_value()
            .map(|value| value.to_string());
        let wanted = index.map(|_| value.to_owned());
        if shown != wanted {
            self.state.update(cx, |state, cx| {
                state.set_selected_index(index.map(IndexPath::new), window, cx);
            });
        }
        KitSelect::new(&self.state)
            .with_size(Size::Small)
            .placeholder(missing)
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| state.focus(window, cx));
    }
}

/// `ModelPicker`: the words of its search field and its empty list.
pub fn as_model_picker(select: KitSelect<Options>) -> KitSelect<Options> {
    select
        .search_placeholder(s::SEARCH_MODELS)
        .empty(|_, cx| empty_list(s::NO_MODELS, cx))
}

fn empty_list(words: &'static str, cx: &App) -> Div {
    div()
        .p_2()
        .text_center()
        .text_xs()
        .text_color(Theme::installed(cx).colors.muted_foreground)
        .child(words)
}

/// A list to pick several of (`MultiSelectPicker`), with a chip for each one that is picked.
pub struct Several {
    state: Entity<ComboboxState<Options>>,
    options: Vec<SelectOption>,
    _changes: Subscription,
}

impl Several {
    pub fn new<V: 'static>(
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, Vec<String>, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let state = cx.new(|cx| {
            ComboboxState::new(SearchableVec::new(Vec::new()), Vec::new(), window, cx)
                .multiple(true)
                .searchable(true)
        });
        let changes = cx.subscribe_in(&state, window, move |view, _, event, window, cx| {
            if let ComboboxEvent::Change(values) = event {
                let values = values.iter().map(ToString::to_string).collect();
                on_change(view, values, window, cx);
            }
        });
        Self {
            state,
            options: Vec::new(),
            _changes: changes,
        }
    }

    pub fn show(
        &mut self,
        options: Vec<SelectOption>,
        picked: &[String],
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) -> Combobox<Options> {
        let new_options = self.options != options;
        if new_options {
            self.options.clone_from(&options);
            self.state.update(cx, |state, cx| {
                state.set_items(SearchableVec::new(options), window, cx);
            });
        }
        let shown: Vec<String> = self
            .state
            .read(cx)
            .selected_values()
            .iter()
            .map(ToString::to_string)
            .collect();
        if new_options || shown != picked {
            let values: Vec<SharedString> = picked.iter().cloned().map(Into::into).collect();
            self.state.update(cx, |state, cx| {
                state.set_selected_values(&values, window, cx);
            });
        }
        Combobox::new(&self.state)
            .with_size(Size::Small)
            .search_placeholder(s::SEARCH_OPTIONS)
            .empty(|_, cx| empty_list(s::NO_OPTIONS, cx))
            .render_trigger(move |_, _, cx| {
                let theme = Theme::installed(cx);
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_color(theme.colors.muted_foreground)
                    .child(div().min_w_0().truncate().child(placeholder))
                    .child(Icon::new(IconName::ChevronsUpDown).size(px(12.)))
            })
    }
}

/// A caption above a control, with a line below it.
pub fn field(
    label: impl Into<SharedString>,
    hint: Option<&'static str>,
    control: impl IntoElement,
    theme: &Theme,
) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap_1()
        .child(caption(label))
        .child(control)
        .when_some(hint, |this, hint| this.child(note(hint, theme)))
}

pub fn caption(label: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .child(label.into())
}

pub fn note(words: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(theme.typography.text_2xs)
        .text_color(theme.colors.muted_foreground)
        .child(words.into())
}

pub fn problem(words: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    let words = words.into();
    div()
        .id(words.clone())
        .role(Role::Alert)
        .text_size(theme.typography.text_2xs)
        .text_color(theme.colors.destructive)
        .child(words)
}

/// Two columns that become one when the page is narrow. Each child takes half.
pub fn columns(narrow: bool, children: impl IntoIterator<Item = AnyElement>) -> Div {
    div()
        .grid()
        .grid_cols(if narrow { 1 } else { 2 })
        .gap_3()
        .children(children)
}

pub type Press = Rc<dyn Fn(&mut Window, &mut App)>;

/// One box of related settings (`SettingsGroup.tsx`). A foldable one opens on its heading.
pub struct Group {
    pub id: &'static str,
    pub title: &'static str,
    pub hint: Option<&'static str>,
    /// A label, and whether it is a problem.
    pub status: Option<(SharedString, bool)>,
    /// Whether it is open, and what turns that over. `None` cannot be folded.
    pub fold: Option<(bool, Press)>,
}

impl Group {
    pub fn show(self, children: Vec<AnyElement>, theme: &Theme) -> Div {
        let heading = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_sm()
                    .line_height(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title),
            )
            .when_some(self.hint, |this, hint| {
                this.child(
                    div()
                        .text_xs()
                        .line_height(relative(1.625))
                        .text_color(theme.colors.muted_foreground)
                        .child(hint),
                )
            });
        let card = div()
            .flex()
            .flex_col()
            .min_w_0()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card.opacity(0.4));
        let Some((open, toggle)) = self.fold else {
            return card.gap_4().p(px(14.)).child(heading).children(children);
        };
        let hover = theme.colors.muted.opacity(0.4);
        card.child(
            pressable(self.id, theme)
                .aria_expanded(open)
                .aria_label(self.title)
                .flex()
                .items_start()
                .gap_3()
                .p(px(14.))
                .rounded(theme.sizes.radius_xl)
                .hover(move |style| style.bg(hover))
                .on_click(move |_, window, cx| toggle(window, cx))
                .child(heading)
                .when_some(self.status, |this, (label, invalid)| {
                    this.child(Badge::new(format!("{}-status", self.id), label).variant(
                        if invalid {
                            BadgeVariant::Error
                        } else {
                            BadgeVariant::Secondary
                        },
                    ))
                })
                .child(
                    Icon::new(if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .size_4()
                    .text_color(theme.colors.muted_foreground),
                ),
        )
        .when(open, |this| {
            this.child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap_4()
                    .px(px(14.))
                    .pb(px(14.))
                    .children(children),
            )
        })
    }
}
