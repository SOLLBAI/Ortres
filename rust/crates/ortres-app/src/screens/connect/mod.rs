//! `/pair` (T7, #4224): `HostedPairingRouteSurface` for a pairing link, and the fields of the
//! environments page without one. Ortres Connect is left out: the web app of this fork cannot sign
//! in to it (`apps/web/src/cloud/managedAuth.tsx`).

pub mod ssh_password;
mod strings;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::url::parse_url;

use crate::live;
use crate::screens::settings::connections::{
    Added, PairingFields, PairingForm, address, pairing_fields, read_pairing_link,
};
use crate::shell::navigate;
use crate::shell::route::Route;
use crate::theme::Theme;
use crate::theme::wordmark::wordmark;
use crate::ui::{Button, ButtonSize, ButtonVariant};

use strings as copy;

/// Stands for the missing host of a link that only has a path.
const NO_HOST: &str = "https://pairing.invalid";

/// What a pairing link asks for: the address and the code to send there.
#[derive(Clone, PartialEq, Eq)]
struct Request {
    address: String,
    code: String,
}

impl Request {
    /// `None` when the route is the bare page.
    fn read(route: &Route) -> Option<Result<Self, &'static str>> {
        if route.href() == route.pathname() {
            return None;
        }
        let link = format!("{NO_HOST}{}", route.href());
        let Some(fields) = read_pairing_link(&link).filter(|it| it.host != NO_HOST) else {
            return Some(Err(copy::MISSING));
        };
        Some(Self::checked(&fields, &link))
    }

    fn checked(fields: &PairingFields, link: &str) -> Result<Self, &'static str> {
        let address = address(&fields.host);
        if parse_url(&address, None).is_none() {
            return Err(copy::INVALID_HOST);
        }
        pairing_fields(link, "")?;
        Ok(Self {
            address,
            code: fields.code.clone(),
        })
    }

    /// The origin shows the scheme along with the host.
    fn origin(&self) -> String {
        parse_url(&self.address, None).map_or_else(
            || self.address.clone(),
            |url| url.origin().ascii_serialization(),
        )
    }
}

/// The link the page was opened with. The route forgets it at once, as it holds a code.
#[derive(Default)]
struct Opened(Option<Result<Request, &'static str>>);

impl Global for Opened {}

enum State {
    Form(Entity<PairingForm>, #[allow(dead_code)] Subscription),
    /// Nothing is sent to the host of the link before the person agrees.
    Confirm(Request),
    Pairing(Request),
    Paired(SharedString),
    Failed(SharedString, Option<Request>),
}

pub struct PairScreen {
    state: State,
    _opened: Subscription,
}

impl PairScreen {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| PairingForm::new(window, cx));
        let added = cx.subscribe(&form, |_, _, _: &Added, cx| navigate("/", cx));
        let mut this = Self {
            state: State::Form(form, added),
            _opened: cx.observe_global::<Opened>(Self::take_link),
        };
        this.take_link(cx);
        this
    }

    /// A made-up link, for the picture.
    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(window, cx);
        this.state = State::Confirm(Request {
            address: "http://100.64.0.7:3773".to_owned(),
            code: String::new(),
        });
        this
    }

    fn take_link(&mut self, cx: &mut Context<Self>) {
        let link = cx
            .try_global::<Opened>()
            .is_some_and(|it| it.0.is_some())
            .then(|| cx.global_mut::<Opened>().0.take())
            .flatten();
        match link {
            None => return,
            Some(Ok(request)) => self.state = State::Confirm(request),
            Some(Err(error)) => self.state = State::Failed(error.into(), None),
        }
        cx.notify();
    }

    fn pair(&mut self, request: Request, cx: &mut Context<Self>) {
        self.state = State::Pairing(request.clone());
        cx.notify();
        live::pair(
            cx,
            request.address.clone(),
            request.code.clone(),
            move |this: &mut Self, result, cx| {
                this.state = match result {
                    Ok(label) => State::Paired(copy::saved(&label).into()),
                    Err(error) => {
                        let error = copy::failed(&error.to_string());
                        State::Failed(error.into(), Some(request))
                    }
                };
                cx.notify();
            },
        );
    }

    fn send_button(
        id: &'static str,
        label: &'static str,
        request: &Request,
        cx: &mut Context<Self>,
    ) -> Button {
        let request = request.clone();
        Button::new(id)
            .label(label)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.pair(request.clone(), cx);
            }))
    }
}

fn leave_button(label: &'static str) -> Button {
    Button::new("pair-leave")
        .label(label)
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Sm)
        .on_click(|_, _, cx| navigate("/", cx))
}

impl Render for PairScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::screens::settings::connections::strings as fields;
        let theme = Theme::installed(cx).clone();
        let colors = &theme.colors;
        let mut buttons = div().flex().flex_wrap().gap_2().mt_6();
        let mut form = None;
        let mut asked = None;
        let (title, description): (&str, SharedString) = match &self.state {
            State::Form(fields, _) => {
                form = Some(fields.clone());
                buttons = buttons.child(leave_button(copy::CANCEL));
                (fields::ADD_TITLE, fields::ADD_DESCRIPTION.into())
            }
            State::Confirm(request) => {
                asked = Some(request);
                buttons = buttons
                    .child(Self::send_button("pair-add", copy::ADD, request, cx))
                    .child(leave_button(copy::CANCEL));
                (copy::CONFIRM_TITLE, copy::CONFIRM.into())
            }
            State::Pairing(request) => {
                asked = Some(request);
                buttons = buttons.child(
                    Button::new("pair-busy")
                        .label(copy::PAIRING_BUTTON)
                        .size(ButtonSize::Sm)
                        .disabled(true),
                );
                (copy::PAIRING_TITLE, copy::PAIRING.into())
            }
            State::Paired(message) => {
                buttons = buttons.child(leave_button(copy::OPEN_APP));
                (copy::PAIRED_TITLE, message.clone())
            }
            State::Failed(message, request) => {
                asked = request.as_ref();
                if let Some(request) = request {
                    buttons = buttons.child(Self::send_button(
                        "pair-again",
                        copy::TRY_AGAIN,
                        request,
                        cx,
                    ));
                }
                buttons = buttons.child(leave_button(copy::CANCEL));
                (copy::FAILED_TITLE, message.clone())
            }
        };
        let host = asked.map(|request| {
            div()
                .flex()
                .gap_1()
                .mt_5()
                .rounded(px(8.))
                .border_1()
                .border_color(colors.border.opacity(0.7))
                .p_3()
                .text_xs()
                .text_color(colors.muted_foreground)
                .child(copy::HOST)
                .child(
                    div()
                        .font_family(theme.typography.code_font_family.clone())
                        .text_color(colors.foreground.opacity(0.8))
                        .child(request.origin()),
                )
        });
        div()
            .id("pair")
            .flex()
            .size_full()
            .items_center()
            .justify_center()
            .overflow_y_scroll()
            .bg(colors.background)
            .text_color(colors.foreground)
            .px_6()
            .py_10()
            .child(
                div()
                    .w_full()
                    .max_w(px(576.))
                    .rounded(px(16.))
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.popover)
                    .p_6()
                    .child(wordmark(cx).w(px(180.)))
                    .child(
                        div()
                            .mt_6()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_sm()
                            .text_color(colors.muted_foreground)
                            .child(description),
                    )
                    .children(host)
                    .when_some(form, |it, form| it.child(div().mt_6().child(form)))
                    .child(buttons),
            )
    }
}

pub const SCREEN_ID: &str = "T7";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    if let Some(link) = Request::read(shell.route()) {
        shell.forget_query();
        cx.set_global(Opened(Some(link)));
    }
    shell.view("main", SCREEN_ID, window, cx, PairScreen::new)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    fn read(route: &str) -> Option<Result<(String, String), &'static str>> {
        let link = Request::read(&Route::parse(route))?;
        Some(link.map(|it| (it.origin(), it.code)))
    }

    #[test]
    fn a_link_names_a_host_and_a_code_or_says_what_is_missing() {
        assert_eq!(read("/pair"), None);
        assert_eq!(read("/pair#token=ABCD"), Some(Err(copy::MISSING)));
        assert_eq!(
            read("/pair?host=http%3A%2F%2F100.64.0.7%3A3773#token=ABCD"),
            Some(Ok(("http://100.64.0.7:3773".to_owned(), "ABCD".to_owned())))
        );
    }

    #[gpui_kit::test]
    fn a_link_waits_for_a_yes_and_is_taken_once(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
            cx.set_global(Opened(Some(Ok(Request {
                address: "http://127.0.0.1:9".to_owned(),
                code: "ABCD".to_owned(),
            }))));
        });
        let (screen, window) = cx.add_window_view(PairScreen::new);
        window.run_until_parked();
        screen.update(window, |screen, cx| {
            assert!(matches!(screen.state, State::Confirm(_)));
            assert!(cx.global::<Opened>().0.is_none());
        });
    }
}
