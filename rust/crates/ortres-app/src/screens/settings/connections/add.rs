//! The fields of `AddEnvironmentDialog.tsx`, also used by the pairing page.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use super::rules::{address, can_pair, pairing_fields, read_pairing_link};
use super::strings as copy;
use crate::live;
use crate::theme::Theme;
use crate::ui::input::{InputField, input_state};
use crate::ui::{Button, ButtonVariant};

/// The environment is saved and connects.
pub struct Added;

pub struct PairingForm {
    host: Entity<InputState>,
    code: Entity<InputState>,
    error: Option<SharedString>,
    is_adding: bool,
    /// The environment this address is a further route to.
    route_for: Option<String>,
    _events: [Subscription; 2],
}

impl EventEmitter<Added> for PairingForm {}

impl PairingForm {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = input_state(window, cx, copy::HOST_HINT);
        let code = input_state(window, cx, copy::PAIRING_CODE_HINT);
        host.update(cx, |state, cx| state.focus(window, cx));
        let events = [
            cx.subscribe_in(&host, window, |this, _, event, window, cx| match event {
                InputEvent::Change => this.split_link(window, cx),
                InputEvent::PressEnter { .. } => this.submit(cx),
                _ => {}
            }),
            cx.subscribe_in(&code, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(cx);
                }
            }),
        ];
        Self {
            host,
            code,
            error: None,
            is_adding: false,
            route_for: None,
            _events: events,
        }
    }

    pub fn with_host(self, host: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let host = host.to_owned();
        self.host
            .update(cx, |state, cx| state.set_value(host, window, cx));
        self
    }

    pub fn for_route(mut self, environment_id: String) -> Self {
        self.route_for = Some(environment_id);
        self
    }

    pub fn is_adding(&self) -> bool {
        self.is_adding
    }

    /// A pasted link fills both fields.
    fn split_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = read_pairing_link(&self.host.read(cx).value()) else {
            return;
        };
        if can_pair(&link) {
            self.error = None;
            self.host
                .update(cx, |state, cx| state.set_value(link.host, window, cx));
            self.code
                .update(cx, |state, cx| state.set_value(link.code, window, cx));
        } else {
            self.error = Some(copy::NEEDS_ENCRYPTION.into());
        }
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.is_adding {
            return;
        }
        let (host, code) = (self.host.read(cx).value(), self.code.read(cx).value());
        cx.notify();
        let fields = match pairing_fields(&host, &code) {
            Ok(fields) => fields,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        self.error = None;
        self.is_adding = true;
        live::pair_route(
            cx,
            self.route_for.clone(),
            address(&fields.host),
            fields.code,
            |this: &mut Self, result, cx| {
                this.is_adding = false;
                match result {
                    Ok(_) => cx.emit(Added),
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            },
        );
    }
}

impl Render for PairingForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        let field = |label: &'static str, state: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(180.))
                .gap_1p5()
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(label))
                .child(
                    InputField::new(format!("pairing-{label}"), state.clone())
                        .disabled(self.is_adding)
                        .aria_label(label),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_3()
                    .child(field(copy::HOST, &self.host))
                    .child(field(copy::PAIRING_CODE, &self.code)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::PASTE_NOTE),
            )
            .children(self.error.clone().map(|error| {
                div()
                    .text_xs()
                    .text_color(theme.colors.destructive)
                    .child(error)
            }))
            .child(
                Button::new("pairing-add")
                    .icon(IconName::Plus)
                    .label(match (self.is_adding, &self.route_for) {
                        (true, _) => copy::ADDING,
                        (false, Some(_)) => copy::ADD_ROUTE,
                        (false, None) => copy::ADD,
                    })
                    .variant(ButtonVariant::Outline)
                    .disabled(self.is_adding)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
            )
    }
}
