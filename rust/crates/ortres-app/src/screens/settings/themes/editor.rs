//! The theme editor: `ThemeEditorPanel.tsx`. A panel over the whole window that paints the app
//! with its draft while it is open, so it is drawn by the shell and not by the settings page.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::color;
use super::definition::{Definition, appearance_from, appearance_name};
use super::draft::{Draft, GROUPS};
use super::library::{Library, apply, save};
use super::strings as copy;
use crate::theme::{Appearance, Theme};
use crate::ui::input::{input_state, textarea_state};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, IconButton, InputField, InputFont, InputSize, SegmentedTab,
    SegmentedTabs, Switch, TextareaField,
};

const MARGIN: f32 = 16.;
const WIDTH: f32 = 416.;
const MOST_HEIGHT: f32 = 672.;
const LEAST_WIDTH: f32 = 320.;
const LEAST_HEIGHT: f32 = 280.;

/// What the editor is opened with.
pub enum Session {
    Edit(Definition),
    New {
        /// The theme it starts from; `None` is the standard look.
        seed: Option<Definition>,
        name: String,
    },
}

struct ColorField {
    hex: Entity<InputState>,
    picker: Entity<ColorPickerState>,
    /// The colour the picker was given last.
    synced: String,
    _events: [Subscription; 2],
}

#[derive(Clone, Copy, PartialEq)]
enum Grip {
    /// Moving the panel by its header, held at this place of it.
    Move(Point<Pixels>),
    /// Its lower right corner.
    Resize,
}

pub struct ThemeEditor {
    draft: Draft,
    focus: FocusHandle,
    name: Entity<InputState>,
    filter: Entity<InputState>,
    css: Entity<TextareaState>,
    fields: HashMap<&'static str, ColorField>,
    css_open: bool,
    minimized: bool,
    error: Option<String>,
    /// Where the panel was drawn last.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    position: Option<Point<Pixels>>,
    size: Option<Size<Pixels>>,
    grip: Option<Grip>,
    _events: [Subscription; 2],
}

struct Open(Entity<ThemeEditor>);

impl Global for Open {}

/// Opens the editor in place of one that is open.
pub fn open(session: Session, library: &Library, window: &mut Window, cx: &mut App) {
    let appearance = library.appearance();
    let draft = match session {
        Session::Edit(theme) => Draft::new(Some(theme), None, "", appearance),
        Session::New { seed, name } => Draft::new(None, seed, &name, appearance),
    };
    let editor = cx.new(|cx| ThemeEditor::new(draft, window, cx));
    let name = editor.read(cx).name.clone();
    name.update(cx, |state, cx| state.focus(window, cx));
    cx.set_global(Open(editor));
    apply(cx);
    cx.refresh_windows();
}

/// Closes the open editor, or starts a theme from the one in use.
pub fn toggle(window: &mut Window, cx: &mut App) {
    if cx.has_global::<Open>() {
        return close(cx);
    }
    let library = Library::read(cx);
    let session = Session::New {
        seed: library.active().cloned(),
        name: String::new(),
    };
    open(session, &library, window, cx);
}

#[cfg(test)]
pub fn submit_open(cx: &mut App) {
    let editor = cx.global::<Open>().0.clone();
    editor.update(cx, |editor, cx| editor.submit(cx));
}

/// Drops the editor of a closed window, and its unsaved colours.
pub(super) fn release(cx: &mut App) {
    if cx.has_global::<Open>() {
        cx.remove_global::<Open>();
    }
}

fn close(cx: &mut App) {
    if cx.has_global::<Open>() {
        cx.remove_global::<Open>();
    }
    apply(cx);
    cx.refresh_windows();
}

/// The panel, while it is open.
pub fn overlay(cx: &App) -> Option<AnyView> {
    cx.try_global::<Open>().map(|open| open.0.clone().into())
}

/// The panel on a recorded theme, for pictures.
pub fn recorded_editor(window: &mut Window, cx: &mut App) -> AnyView {
    let appearance = Theme::installed(cx).appearance;
    let seed = Library::recorded().find("harbor-light").cloned();
    let draft = Draft::new(None, seed, "Harbor copy", appearance);
    cx.new(|cx| ThemeEditor::new(draft, window, cx)).into()
}

/// The app in the colours of the draft.
pub fn painted(library: &Library, cx: &App) -> Option<Theme> {
    let draft = &cx.try_global::<Open>()?.0.read(cx).draft;
    Some(library.painted(draft.appearance, Some(draft.colors())))
}

/// `isShortHexColor`: often a longer one on its way out, so it counts when the field is left.
fn is_short_hex(value: &str) -> bool {
    value
        .trim()
        .strip_prefix('#')
        .is_some_and(|digits| digits.len() < 6 && digits.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Keeps the header of the panel inside the window.
fn clamp(position: Point<Pixels>, width: Pixels, viewport: Size<Pixels>) -> Point<Pixels> {
    let inset = px(8.);
    let most = |space: Pixels, used: Pixels| (space - used - inset).max(inset);
    point(
        position.x.clamp(inset, most(viewport.width, width)),
        position.y.clamp(inset, most(viewport.height, px(48.))),
    )
}

impl ThemeEditor {
    fn new(draft: Draft, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let example = if draft.editing.is_some() {
            copy::THEME_NAME
        } else {
            copy::NAME_EXAMPLE
        };
        let name = input_state(window, cx, example);
        name.update(cx, |state, cx| {
            state.set_value(draft.name.clone(), window, cx);
        });
        let filter = input_state(window, cx, copy::FILTER_COLORS);
        let css = textarea_state(window, cx, "");
        css.update(cx, |state, cx| {
            state.set_value(draft.css.clone(), window, cx);
        });
        let events = [
            cx.subscribe(&name, |this, name, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.rename(name.read(cx).value().to_string(), cx);
                }
            }),
            cx.observe(&filter, |_, _, cx| cx.notify()),
        ];
        Self {
            draft,
            focus: cx.focus_handle(),
            name,
            filter,
            css,
            fields: HashMap::new(),
            css_open: false,
            minimized: false,
            error: None,
            bounds: Rc::default(),
            position: None,
            size: None,
            grip: None,
            _events: events,
        }
    }

    /// Paints the app again after a change of the draft.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
        apply(cx);
    }

    fn rename(&mut self, name: String, cx: &mut Context<Self>) {
        if self.draft.name == name {
            return;
        }
        self.draft.name = name;
        self.draft.follow_merge(&Library::read(cx));
        self.changed(cx);
    }

    fn set_color(&mut self, role: &str, value: &str, cx: &mut Context<Self>) {
        if self.draft.color(role) != value && color::parse(value).is_some() {
            self.draft.set_color(role, value);
            self.changed(cx);
        }
    }

    fn set_appearance(&mut self, appearance: Appearance, cx: &mut Context<Self>) {
        if let Some(reason) = self.draft.lock_reason(appearance, &Library::read(cx)) {
            self.error = Some(reason);
            cx.notify();
            return;
        }
        self.draft.appearance = appearance;
        self.changed(cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        self.draft.css = self.css.read(cx).value().to_string();
        let library = Library::read(cx);
        let saved = match self.draft.save(&library) {
            Ok(saved) => saved,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        let mut changes = if saved.choose {
            library.choose(&saved.theme.id)
        } else {
            Vec::new()
        };
        changes.push(match &saved.retired {
            Some(retired) => library.merge(&saved.theme, retired),
            None => library.install(std::slice::from_ref(&saved.theme)),
        });
        match save(&changes, cx) {
            Ok(()) => cx.defer(close),
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn drag(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grip) = self.grip else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.grip = None;
            cx.notify();
            return;
        }
        let bounds = self.bounds.get();
        let viewport = window.viewport_size();
        match grip {
            Grip::Move(held) => {
                self.position = Some(clamp(event.position - held, bounds.size.width, viewport));
            }
            Grip::Resize => {
                // The panel grows from where it is drawn, also when it was still parked.
                let origin = bounds.origin;
                self.position = Some(origin);
                let fit = |to: Pixels, from: Pixels, least: f32, space: Pixels| {
                    let most = (space - px(MARGIN) - from).max(px(least));
                    (to - from).clamp(px(least), most)
                };
                self.size = Some(size(
                    fit(event.position.x, origin.x, LEAST_WIDTH, viewport.width),
                    fit(event.position.y, origin.y, LEAST_HEIGHT, viewport.height),
                ));
            }
        }
        cx.notify();
    }

    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let title = if self.draft.editing.is_some() {
            copy::EDIT_THEME
        } else {
            copy::CREATE_THEME
        };
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .label(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::IconXs)
        };
        let (icon, label) = if self.minimized {
            (IconName::ChevronUp, copy::EXPAND)
        } else {
            (IconName::ChevronDown, copy::MINIMIZE)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(theme.colors.border.opacity(0.7))
            .px_3()
            .py_2()
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let held = event.position - this.bounds.get().origin;
                    this.grip = Some(Grip::Move(held));
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .when(!self.minimized, |it| {
                        it.child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(theme.colors.muted_foreground)
                                .child(copy::SELECT_COLOR),
                        )
                    }),
            )
            .child(
                button("theme-editor-minimize", icon, label).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.minimized = !this.minimized;
                        cx.notify();
                    },
                )),
            )
            .child(
                button("theme-editor-close", IconName::X, copy::CLOSE)
                    .on_click(|_, _, cx| cx.defer(close)),
            )
    }

    fn color_field(
        &mut self,
        role: &'static str,
        label: &'static str,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let value = self.draft.color(role).to_owned();
        let shown = color::to_hex(&value).unwrap_or_else(|| value.clone());
        let field = self
            .fields
            .entry(role)
            .or_insert_with(|| new_field(role, window, cx));
        let hex = field.hex.clone();
        let picker = field.picker.clone();
        let is_typing = hex.focus_handle(cx).is_focused(window);
        if !is_typing && *hex.read(cx).value() != *shown {
            hex.update(cx, |state, cx| {
                state.set_value(shown.clone(), window, cx);
            });
        }
        if field.synced != shown {
            field.synced.clone_from(&shown);
            // An open picker is where the colour comes from.
            if let Some(paint) = color::paint(&value)
                && !picker.read(cx).is_open()
            {
                picker.update(cx, |state, cx| state.set_value(paint, window, cx));
            }
        }
        let is_invalid = color::parse(&hex.read(cx).value()).is_none();
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_h_11()
            .min_w_0()
            .px_2()
            .py_1p5()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(label),
            )
            .child(ColorPicker::new(&picker).small().accessibility_label(label))
            .child(
                div().w(px(112.)).flex_none().child(
                    InputField::new(format!("{role}-hex"), hex)
                        .size(InputSize::Compact)
                        .font(InputFont::Mono)
                        .invalid(is_invalid)
                        .aria_label(copy::hex_value(label)),
                ),
            )
    }

    fn color_fields(&mut self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let column = || div().flex().flex_col();
        if !self.draft.advanced {
            return column()
                .gap_1()
                .child(self.color_field("canvas", copy::BACKGROUND, theme, window, cx))
                .child(self.color_field("accent", copy::ACCENT, theme, window, cx));
        }
        let query = self.filter.read(cx).value().to_string();
        let mut groups = Vec::new();
        for (title, families) in GROUPS {
            let mut fields = Vec::new();
            for family in families.iter().filter(|family| family.matches(&query)) {
                fields.push(self.color_field(family.role, family.label, theme, window, cx));
            }
            if fields.is_empty() {
                continue;
            }
            let heading = div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(*title);
            groups.push(
                column()
                    .gap_2()
                    .child(heading)
                    .child(column().gap_1().children(fields)),
            );
        }
        if groups.is_empty() {
            return column()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(copy::NO_MATCHES);
        }
        column().gap_5().children(groups)
    }

    fn colors_header(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let advanced = self.draft.advanced;
        let title = div()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(copy::COLORS),
            )
            .when(!advanced, |it| {
                it.child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::TWO_COLORS),
                )
            });
        div()
            .flex()
            .items_start()
            .gap_3()
            .child(title)
            .when(advanced, |it| {
                it.child(
                    div().w(px(140.)).child(
                        InputField::new("theme-filter", self.filter.clone())
                            .size(InputSize::Sm)
                            .aria_label(copy::FILTER_COLORS),
                    ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .pt_0p5()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(copy::ADVANCED)
                    .child(
                        Switch::new("theme-advanced")
                            .checked(advanced)
                            .aria_label(copy::USE_ADVANCED)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                this.draft.set_advanced(*on);
                                this.changed(cx);
                            })),
                    ),
            )
    }

    fn css_section(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().child(
                    Button::new("theme-css")
                        .icon(if self.css_open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(copy::CUSTOM_CSS)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.css_open = !this.css_open;
                            cx.notify();
                        })),
                ),
            )
            .when(self.css_open, |it| {
                it.child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::CUSTOM_CSS_DESCRIPTION),
                )
                .child(
                    TextareaField::new("theme-css-text", self.css.clone())
                        .height(px(160.))
                        .aria_label(copy::CUSTOM_CSS),
                )
            })
    }

    fn body(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let row = |label: &'static str, control: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(relative(0.33))
                        .flex_none()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(control))
        };
        let modes = SegmentedTabs::new(
            "theme-appearance",
            vec![
                SegmentedTab::new("light", copy::LIGHT),
                SegmentedTab::new("dark", copy::DARK),
            ],
            appearance_name(self.draft.appearance),
        )
        .aria_label(copy::THEME_APPEARANCE)
        .on_change(cx.listener(|this, mode: &str, _, cx| {
            if let Some(appearance) = appearance_from(mode) {
                this.set_appearance(appearance, cx);
            }
        }));
        let name = InputField::new("theme-name", self.name.clone())
            .size(InputSize::Sm)
            .aria_label(copy::THEME_NAME);
        div()
            .id("theme-editor-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .child(row(copy::THEME_NAME, name.into_any_element()))
            .children(
                self.error
                    .clone()
                    .map(|error| div().text_sm().text_color(theme.colors.error).child(error)),
            )
            .child(row(copy::APPEARANCE, modes.into_any_element()))
            .child(self.colors_header(theme, cx))
            .child(self.color_fields(theme, window, cx))
            .child(self.css_section(theme, cx))
    }

    fn footer(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let library = Library::read(cx);
        let target = self.draft.merge_target(&library);
        let (label, icon) = match (&self.draft.editing, target) {
            (Some(_), Some(target)) => (copy::merge_into(&target.label), None),
            (Some(_), None) => (copy::SAVE_CHANGES.to_owned(), None),
            (None, Some(_)) => {
                let label = match self.draft.appearance {
                    Appearance::Light => copy::ADD_LIGHT_PALETTE,
                    Appearance::Dark => copy::ADD_DARK_PALETTE,
                };
                (label.to_owned(), Some(IconName::Plus))
            }
            (None, None) => (copy::CREATE_THEME.to_owned(), Some(IconName::Paintbrush)),
        };
        let mut save = Button::new("theme-save")
            .label(label)
            .size(ButtonSize::Sm)
            .disabled(self.draft.name.trim().is_empty())
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx)));
        if let Some(icon) = icon {
            save = save.icon(icon);
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_end()
            .gap_2()
            .border_t_1()
            .border_color(theme.colors.border.opacity(0.7))
            .px_3()
            .py_2()
            .child(
                Button::new("theme-cancel")
                    .label(copy::CANCEL)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(|_, _, cx| cx.defer(close)),
            )
            .child(save)
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" || event.keystroke.modifiers.modified() {
            return;
        }
        // Settings below must not close too.
        cx.stop_propagation();
        let is_filtering = self.filter.focus_handle(cx).is_focused(window);
        if is_filtering && !self.filter.read(cx).value().is_empty() {
            self.filter
                .update(cx, |state, cx| state.set_value("", window, cx));
        } else {
            cx.defer(close);
        }
    }
}

fn new_field(role: &'static str, window: &mut Window, cx: &mut Context<ThemeEditor>) -> ColorField {
    let hex = input_state(window, cx, "");
    let picker = cx.new(|cx| ColorPickerState::new(window, cx));
    let events = [
        cx.subscribe_in(
            &hex,
            window,
            move |this, hex, event: &InputEvent, window, cx| {
                let value = hex.read(cx).value().to_string();
                let is_typing = hex.focus_handle(cx).is_focused(window);
                let is_left = matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. });
                let is_typed = matches!(event, InputEvent::Change) && is_typing;
                let shown = color::to_hex(this.draft.color(role));
                if shown.as_ref() == Some(&value) {
                    return;
                }
                if is_left || (is_typed && !is_short_hex(&value)) {
                    this.set_color(role, &value, cx);
                }
                cx.notify();
            },
        ),
        cx.subscribe(&picker, move |this, _, event: &ColorPickerEvent, cx| {
            let ColorPickerEvent::Change(Some(picked)) = event else {
                return;
            };
            let value = color::from_paint(*picked);
            this.set_color(role, &color::to_hex(&value).unwrap_or(value), cx);
        }),
    ];
    ColorField {
        hex,
        picker,
        synced: String::new(),
        _events: events,
    }
}

impl Render for ThemeEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let viewport = window.viewport_size();
        let widest = (viewport.width - px(2. * MARGIN)).max(px(LEAST_WIDTH));
        let highest = (viewport.height - px(2. * MARGIN)).max(px(LEAST_HEIGHT));
        let width = self.size.map_or(px(WIDTH), |size| size.width).min(widest);
        let bounds = Rc::clone(&self.bounds);
        let held = self.grip.is_some().then(|| cx.entity());
        let mut panel = div()
            .id("theme-editor")
            .absolute()
            .occlude()
            .flex()
            .flex_col()
            .overflow_hidden()
            .w(width)
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.popover)
            .text_color(theme.colors.popover_foreground)
            .shadow_lg()
            .role(Role::Dialog)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                canvas(
                    move |at, _, _| bounds.set(at),
                    move |_, _, window, _| {
                        if let Some(editor) = held {
                            follow_pointer(&editor, window);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
            .child(self.header(&theme, cx));
        panel = match self.position {
            Some(position) => {
                let position = clamp(position, width, viewport);
                panel.left(position.x).top(position.y)
            }
            None => panel.right(px(MARGIN)).bottom(px(MARGIN)),
        };
        if !self.minimized {
            panel = match self.size {
                Some(size) => panel.h(size.height.min(highest)),
                None => panel.max_h((viewport.height - px(96.)).min(px(MOST_HEIGHT))),
            };
            let grip = div()
                .absolute()
                .right_0()
                .bottom_0()
                .size_3()
                .cursor(CursorStyle::ResizeUpLeftDownRight)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.grip = Some(Grip::Resize);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                );
            panel = panel
                .child(self.body(&theme, window, cx))
                .child(self.footer(&theme, cx))
                .child(grip);
        }
        div().absolute().inset_0().child(panel)
    }
}

/// While the panel is held the whole window moves it, not only the part under the panel.
fn follow_pointer(editor: &Entity<ThemeEditor>, window: &mut Window) {
    let moved = editor.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase == DispatchPhase::Bubble {
            moved.update(cx, |editor, cx| editor.drag(event, window, cx));
        }
    });
    let left = editor.clone();
    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            left.update(cx, |editor, cx| {
                editor.grip = None;
                cx.notify();
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn short_colors_wait_until_the_field_is_left() {
        let hash = |digits: &str| format!("#{digits}");
        assert!(is_short_hex(&hash("fff")));
        assert!(!is_short_hex(&hash("ffffff")));
        assert!(!is_short_hex("oklch(0.6 0.2 280)"));
    }

    #[test]
    fn the_panel_stays_reachable_in_a_smaller_window() {
        let window = size(px(900.), px(600.));
        let at = clamp(point(px(2000.), px(-40.)), px(416.), window);
        assert_eq!(at, point(px(476.), px(8.)));
    }
}
