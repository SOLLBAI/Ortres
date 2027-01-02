use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::dialog as library;
use gpui_kit::component::{ActiveTheme as _, FocusTrapElement as _, IconName, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::behind::veil;
use super::button::{Button, ButtonSize, ButtonVariant};
use crate::theme::dialog_backdrop;

type OpenChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;
type Action = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub(crate) fn miniwindow_shade(background: Hsla, dark: bool) -> Hsla {
    background.opacity(if dark { 0.72 } else { 0.65 })
}

pub(crate) fn miniwindow_border(foreground: Hsla, dark: bool) -> Hsla {
    foreground.opacity(if dark { 0.34 } else { 0.23 })
}

/// Only the shade fades in. The form and its pointer and keyboard targets are ready immediately.
pub(crate) fn fade_backdrop<E: IntoElement + Styled + 'static>(
    backdrop: E,
    id: impl Into<ElementId>,
) -> impl IntoElement {
    backdrop.with_animation(
        id,
        Animation::new(Duration::from_millis(140)).with_easing(|t| t * (2. - t)),
        |shade, opacity| shade.opacity(opacity),
    )
}

/// Opens a dialog of the component library with content of its own. Enter never closes it: a
/// one-line field reports Enter and passes the key on, and without `on_ok` the library takes it for
/// its OK button and closes. A form submits from its field and closes itself when it has worked.
///
/// A question uses `open_dialog` itself. The web puts the focus on its Cancel, so Enter cancels.
pub fn open_with_content(
    window: &mut Window,
    cx: &mut App,
    build: impl Fn(library::Dialog, &mut Window, &mut App) -> library::Dialog + 'static,
) {
    window.open_dialog(cx, move |dialog, window, cx| {
        build(dialog, window, cx).on_ok(|_, _, _| false)
    });
}

/// Lays a dialog over the whole window. Its first focus is `focus`, and Escape closes it.
pub fn over_window(
    dialog: impl IntoElement,
    focus: &FocusHandle,
    window: &mut Window,
    on_escape: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let size = window.viewport_size();
    let layer = div()
        .relative()
        .w(size.width)
        .h(size.height)
        .occlude()
        .track_focus(focus)
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                on_escape(window, cx);
            }
        })
        .child(dialog.into_any_element());
    deferred(anchored().position(point(px(0.), px(0.))).child(layer))
        .with_priority(10)
        .into_any_element()
}

/// Dialog styling variants from `dialog.tsx`.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DialogVariant {
    #[default]
    Default,
    Framed,
    Media,
    /// `max-w-4xl`, for a table.
    Wide,
    WorkWindow,
    WorkWindowLarge,
}

impl DialogVariant {
    pub fn max_width(self) -> Pixels {
        match self {
            Self::Default | Self::Framed | Self::Media => px(512.),
            Self::Wide => px(896.),
            Self::WorkWindow => px(1600.),
            Self::WorkWindowLarge => px(1800.),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DialogFooterVariant {
    #[default]
    Default,
    Bare,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum DialogTitleSize {
    #[default]
    Default,
    Compact,
}

/// A dialog matching the web app's `Dialog` parts and open state.
#[derive(IntoElement)]
pub struct Dialog {
    id: SharedString,
    open: bool,
    dismissible: bool,
    show_close_button: bool,
    variant: DialogVariant,
    max_width: Option<Pixels>,
    title: Option<SharedString>,
    description: Option<SharedString>,
    children: Vec<AnyElement>,
    footer: Option<AnyElement>,
    on_open_change: Option<OpenChange>,
}

impl Dialog {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            open: false,
            dismissible: true,
            show_close_button: true,
            variant: DialogVariant::Default,
            max_width: None,
            title: None,
            description: None,
            children: Vec::new(),
            footer: None,
            on_open_change: None,
        }
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn dismissible(mut self, dismissible: bool) -> Self {
        self.dismissible = dismissible;
        self
    }

    pub fn show_close_button(mut self, show: bool) -> Self {
        self.show_close_button = show;
        self
    }

    pub fn variant(mut self, variant: DialogVariant) -> Self {
        self.variant = variant;
        self
    }

    /// A width other than the one of the variant, as `max-w-*` on the web popup.
    pub fn max_width(mut self, width: Pixels) -> Self {
        self.max_width = Some(width);
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn footer(mut self, footer: impl IntoElement) -> Self {
        self.footer = Some(footer.into_any_element());
        self
    }

    pub fn on_open_change(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(handler));
        self
    }

    /// Close the dialog if it is dismissible.
    pub fn close(&mut self) -> bool {
        if !self.open || !self.dismissible {
            return false;
        }
        self.open = false;
        true
    }

    /// Escape and other dismiss gestures close a dismissible dialog.
    pub fn request_close(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if !self.close() {
            return false;
        }
        if let Some(handler) = &self.on_open_change {
            handler(false, window, cx);
        }
        true
    }

    pub fn is_open(&self) -> bool {
        self.open
    }
}

impl RenderOnce for Dialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let theme = cx.theme();
        let mut popup = div()
            .id(ElementId::Name(format!("{}-popup", self.id).into()))
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .max_w(self.max_width.unwrap_or(self.variant.max_width()))
            .max_h_full()
            .occlude()
            .overflow_hidden()
            .rounded(px(14.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(miniwindow_border(theme.foreground, theme.is_dark()))
            .shadow_lg();
        if self.title.is_some() || self.description.is_some() {
            let mut header = div()
                .flex()
                .flex_col()
                .gap_2()
                .p_6()
                .when(!self.children.is_empty(), |this| this.pb_3());
            if let Some(title) = self.title {
                header = header.child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                );
            }
            if let Some(description) = self.description {
                header = header.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(description),
                );
            }
            popup = popup.child(header);
        }
        for child in self.children {
            popup = popup.child(child);
        }
        if let Some(footer) = self.footer {
            popup = popup.child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .px_6()
                    .py_4()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.72))
                    .rounded_b(px(13.))
                    .child(footer),
            );
        }
        if self.show_close_button {
            let handler = self.on_open_change.clone();
            let dismissible = self.dismissible;
            popup = popup.child(
                div().absolute().top_2().right_2().child(
                    Button::new(format!("{}-close", self.id))
                        .icon(IconName::Close)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Icon)
                        .aria_label("Close")
                        .on_click(move |event, window, cx| {
                            if dismissible && let Some(handler) = &handler {
                                handler(false, window, cx);
                            }
                            let _ = event;
                        }),
                ),
            );
        }
        let backdrop_id = format!("{}-backdrop", self.id);
        let shade = miniwindow_shade(theme.background, theme.is_dark());
        let _ = window;
        div()
            .id(ElementId::Name(backdrop_id.into()))
            // Nothing behind the backdrop takes the pointer.
            .occlude()
            .absolute()
            .inset_0()
            // A click beside the dialog must not reach the page under it.
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(veil(format!("{}-shade", self.id), shade, Size::default()))
            .child(popup)
            .into_any_element()
    }
}

/// Shared dialog header wrapper.
#[derive(IntoElement)]
pub struct DialogHeader {
    id: SharedString,
    children: Vec<AnyElement>,
}

impl DialogHeader {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            children: Vec::new(),
        }
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for DialogHeader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut header = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap_2()
            .p_6();
        for child in self.children {
            header = header.child(child);
        }
        header
    }
}

/// Shared dialog footer wrapper.
#[derive(IntoElement)]
pub struct DialogFooter {
    id: SharedString,
    variant: DialogFooterVariant,
    children: Vec<AnyElement>,
}

impl DialogFooter {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            variant: DialogFooterVariant::Default,
            children: Vec::new(),
        }
    }

    pub fn variant(mut self, variant: DialogFooterVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for DialogFooter {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let mut footer = div()
            .id(ElementId::Name(self.id))
            .flex()
            .justify_end()
            .gap_2()
            .px_6()
            .py_4()
            .when(self.variant == DialogFooterVariant::Default, |this| {
                this.border_t_1()
                    .border_color(theme.border)
                    .bg(theme.muted.opacity(0.72))
                    .rounded_b(px(13.))
            });
        for child in self.children {
            footer = footer.child(child);
        }
        footer
    }
}

/// Scrollable dialog body wrapper.
#[derive(IntoElement)]
pub struct DialogPanel {
    id: SharedString,
    space_y: bool,
    children: Vec<AnyElement>,
}

impl DialogPanel {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            space_y: true,
            children: Vec::new(),
        }
    }

    pub fn space_y(mut self, space_y: bool) -> Self {
        self.space_y = space_y;
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl RenderOnce for DialogPanel {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut panel = div()
            .id(ElementId::Name(self.id))
            .flex()
            .flex_col()
            .gap_4()
            .p_6()
            .overflow_y_scroll()
            .when(!self.space_y, |this| this.gap_0());
        for child in self.children {
            panel = panel.child(child);
        }
        panel
    }
}

/// A dialog action button, initially focused by alert dialogs in the web app.
#[derive(IntoElement)]
pub struct DialogAction {
    button: Button,
}

impl DialogAction {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            button: Button::new(id)
                .label(label)
                .variant(ButtonVariant::Default)
                .size(ButtonSize::Sm),
        }
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.button = self.button.variant(variant);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.button = self.button.disabled(disabled);
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_click(handler);
        self
    }
}

impl RenderOnce for DialogAction {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self.button, window, cx)
    }
}

/// A confirmation modal matching `alert-dialog.tsx`: no close button, not dismissible by
/// clicking outside, and its first action is the initial focus target.
#[derive(IntoElement)]
pub struct AlertDialog {
    id: SharedString,
    open: bool,
    title: Option<SharedString>,
    description: Option<SharedString>,
    children: Vec<AnyElement>,
    cancel_label: SharedString,
    confirm_label: SharedString,
    destructive: bool,
    pending: bool,
    on_open_change: Option<OpenChange>,
    on_confirm: Option<Action>,
    on_cancel: Option<Action>,
}

impl AlertDialog {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            open: false,
            title: None,
            description: None,
            children: Vec::new(),
            cancel_label: "Cancel".into(),
            confirm_label: "Continue".into(),
            destructive: false,
            pending: false,
            on_open_change: None,
            on_confirm: None,
            on_cancel: None,
        }
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel_label = label.into();
        self
    }

    pub fn confirm_label(mut self, label: impl Into<SharedString>) -> Self {
        self.confirm_label = label.into();
        self
    }

    pub fn destructive(mut self, destructive: bool) -> Self {
        self.destructive = destructive;
        self
    }

    pub fn pending(mut self, pending: bool) -> Self {
        self.pending = pending;
        self
    }

    pub fn on_open_change(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(handler));
        self
    }

    pub fn on_confirm(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_confirm = Some(Rc::new(handler));
        self
    }

    pub fn on_cancel(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_cancel = Some(Rc::new(handler));
        self
    }

    pub fn close(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        true
    }

    pub fn request_escape(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if !self.close() {
            return false;
        }
        if let Some(handler) = &self.on_open_change {
            handler(false, window, cx);
        }
        true
    }
}

/// The keyboard of an open question: its own focus, and what had it before.
struct AlertFocus {
    own: FocusHandle,
    before: Option<FocusHandle>,
}

impl AlertFocus {
    fn take(window: &mut Window, cx: &mut App) -> Self {
        let own = cx.focus_handle();
        let taken = own.clone();
        // It can hold the focus only once it is drawn.
        window.defer(cx, move |window, cx| window.focus(&taken, cx));
        Self {
            own,
            before: window.focused(cx),
        }
    }
}

impl RenderOnce for AlertDialog {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let focus_id = ElementId::Name(format!("{}-focus", self.id).into());
        let keyboard =
            window.use_keyed_state(focus_id, cx, |window, cx| AlertFocus::take(window, cx));
        let (focus, before) = {
            let keyboard = keyboard.read(cx);
            (keyboard.own.clone(), keyboard.before.clone())
        };
        let theme = cx.theme();
        let mut popup = div()
            .id(ElementId::Name(format!("{}-popup", self.id).into()))
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(512.))
            .max_h_full()
            .occlude()
            .overflow_hidden()
            .rounded(px(14.))
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border);
        let mut header = div().flex().flex_col().gap_2().p_6();
        if let Some(title) = self.title {
            header = header.child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            );
        }
        if let Some(description) = self.description {
            header = header.child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(description),
            );
        }
        popup = popup.child(header);
        for child in self.children {
            popup = popup.child(child);
        }
        let on_open_change = self.on_open_change.clone();
        let on_cancel = self.on_cancel.clone();
        let cancel: Action = Rc::new(move |event, window, cx| {
            if let Some(before) = &before {
                window.focus(before, cx);
            }
            if let Some(handler) = &on_open_change {
                handler(false, window, cx);
            }
            if let Some(action) = &on_cancel {
                action(event, window, cx);
            }
        });
        let cancel_by_key = cancel.clone();
        let confirm_handler = self.on_open_change.clone();
        let confirm_action = self.on_confirm.clone();
        let pending = self.pending;
        popup = popup.child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .px_6()
                .py_4()
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.muted.opacity(0.72))
                .rounded_b(px(13.))
                .child(
                    Button::new(format!("{}-cancel", self.id))
                        .label(self.cancel_label)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .disabled(pending)
                        .on_click(move |event, window, cx| cancel(event, window, cx)),
                )
                .child(
                    Button::new(format!("{}-confirm", self.id))
                        .label(self.confirm_label)
                        .variant(if self.destructive {
                            ButtonVariant::Destructive
                        } else {
                            ButtonVariant::Default
                        })
                        .size(ButtonSize::Sm)
                        .disabled(pending)
                        .on_click(move |event, window, cx| {
                            if let Some(action) = &confirm_action {
                                action(event, window, cx);
                            } else if let Some(handler) = &confirm_handler {
                                handler(false, window, cx);
                            }
                        }),
                ),
        );
        let held = focus.clone();
        div()
            // The web puts the focus on Cancel: Enter and Escape both leave things as they are.
            .on_key_down(move |event, window, cx| {
                let cancels = match event.keystroke.key.as_str() {
                    "escape" => true,
                    "enter" | "space" => held.is_focused(window),
                    _ => false,
                };
                if !cancels {
                    return;
                }
                cx.stop_propagation();
                if !pending && !event.is_held {
                    cancel_by_key(&ClickEvent::default(), window, cx);
                }
            })
            // Nothing behind the backdrop takes the pointer.
            .occlude()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(veil(
                format!("{}-shade", self.id),
                dialog_backdrop(theme.background, theme.is_dark()),
                Size::default(),
            ))
            .child(popup)
            .focus_trap(
                ElementId::Name(format!("{}-backdrop", self.id).into()),
                &focus,
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn dialog_keeps_parts_and_dismiss_rule() {
        let mut dialog = Dialog::new("settings-dialog")
            .open(true)
            .variant(DialogVariant::Framed)
            .title("Settings")
            .description("Change settings")
            .child(div().child("body"))
            .footer(DialogAction::new("save", "Save").on_click(|_, _, _| {}))
            .on_open_change(|_, _, _| {});
        assert!(dialog.is_open());
        assert_eq!(dialog.variant.max_width(), px(512.));
        assert_eq!(dialog.children.len(), 1);
        assert!(dialog.footer.is_some());
        assert!(dialog.on_open_change.is_some());
        assert!(dialog.close());
        assert!(!dialog.is_open());
        assert!(!dialog.close());

        let mut locked = Dialog::new("locked").open(true).dismissible(false);
        assert!(!locked.close());
        assert!(locked.is_open());
    }

    #[test]
    fn alert_dialog_defaults_and_escape() {
        let mut alert = AlertDialog::new("delete")
            .open(true)
            .title("Delete?")
            .description("This cannot be undone.")
            .destructive(true)
            .pending(false)
            .confirm_label("Delete")
            .cancel_label("Cancel")
            .on_confirm(|_, _, _| {});
        assert!(alert.open);
        assert!(alert.destructive);
        assert_eq!(alert.confirm_label, "Delete");
        assert!(alert.on_confirm.is_some());
        assert!(alert.close());
        assert!(!alert.open);
        assert!(!alert.close());
        assert_eq!(AlertDialog::new("x").cancel_label, "Cancel");
        assert_eq!(AlertDialog::new("x").confirm_label, "Continue");
        assert!(DialogTitleSize::Default == DialogTitleSize::Default);
        assert!(DialogFooterVariant::Bare != DialogFooterVariant::Default);
    }

    struct Behind {
        clicks: std::rc::Rc<std::cell::Cell<u32>>,
        alert: bool,
    }

    impl Render for Behind {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            let page = div()
                .id("page-behind")
                .absolute()
                .inset_0()
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
            let root = div().relative().size_full().child(page);
            if self.alert {
                root.child(AlertDialog::new("alert").open(true).title("Delete?"))
            } else {
                root.child(Dialog::new("dialog").open(true).title("Settings"))
            }
        }
    }

    #[gpui_kit::test]
    fn a_click_on_the_backdrop_stays_off_the_page(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        for alert in [false, true] {
            let clicks = std::rc::Rc::new(std::cell::Cell::new(0));
            let counted = clicks.clone();
            let (_, window) = cx.add_window_view(move |_, _| Behind {
                clicks: counted,
                alert,
            });
            window.run_until_parked();
            window.simulate_click(point(px(4.), px(4.)), Modifiers::default());
            assert_eq!(clicks.get(), 0);
        }
    }

    /// A page whose Enter and Escape do something, with a question over it when `asks`.
    struct Asking {
        page: FocusHandle,
        asks: bool,
        heard: Vec<&'static str>,
    }

    impl Render for Asking {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let screen = cx.weak_entity();
            div()
                .relative()
                .size_full()
                .track_focus(&self.page)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, _| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "escape") {
                        this.heard.push("page");
                    }
                }))
                .child(
                    AlertDialog::new("alert")
                        .open(self.asks)
                        .title("Delete?")
                        .on_open_change(move |_, _, cx| {
                            let _ = screen.update(cx, |this, cx| {
                                this.asks = false;
                                this.heard.push("closed");
                                cx.notify();
                            });
                        })
                        .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.asks = false;
                            this.heard.push("confirmed");
                            cx.notify();
                        })),
                )
        }
    }

    #[gpui_kit::test]
    fn a_question_takes_the_keyboard_and_gives_it_back(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let (view, window) = cx.add_window_view(|window, cx| {
            let page = cx.focus_handle();
            window.focus(&page, cx);
            Asking {
                page,
                asks: false,
                heard: Vec::new(),
            }
        });
        let mut ask = |keys: &str| {
            view.update(window, |this, cx| {
                this.asks = true;
                cx.notify();
            });
            window.run_until_parked();
            window.simulate_keystrokes(keys);
            window.run_until_parked();
            let back = window.update(|window, cx| view.read(cx).page.is_focused(window));
            let heard = view.update(window, |this, _| std::mem::take(&mut this.heard));
            (heard, back)
        };
        assert_eq!(ask("escape"), (vec!["closed"], true));
        assert_eq!(ask("enter"), (vec!["closed"], true));
    }
}
