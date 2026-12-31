//! Signs an MCP server in from the notice that says it needs one. The agent keeps the
//! credential: the user approves in a browser and pastes back the address it lands on.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use ortres_client::store::Row;
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};

use super::strings;
use crate::live;
use crate::live::commands::holds;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InlineButton, InputField};

/// `AuthProvidersManageScope`
const PROVIDERS_MANAGE: &str = "providers:manage";

/// When each server of each thread was signed in, by the environment's clock.
#[derive(Default)]
struct SignedIn(HashMap<(String, String), i64>);

impl Global for SignedIn {}

/// The sign-in a notice asks for.
#[derive(Clone)]
pub struct Request {
    thread: String,
    provider_thread: String,
    server: String,
    noticed: i64,
}

impl Request {
    pub fn of(item: &Row) -> Option<Self> {
        let server = item.get("mcpSignIn")?["server"].as_str()?;
        Some(Self {
            thread: item.str("threadId")?.to_owned(),
            provider_thread: item.str("providerThreadId")?.to_owned(),
            server: server.to_owned(),
            noticed: item
                .str("updatedAt")
                .and_then(date_parse)
                .unwrap_or_default(),
        })
    }

    fn input(&self) -> Value {
        json!({
            "threadId": self.thread,
            "providerThreadId": self.provider_thread,
            "server": self.server,
        })
    }
}

/// The button of the notice; `None` for a connection that may not sign providers in.
pub fn action(id: SharedString, request: Request, cx: &App) -> Option<AnyElement> {
    if !holds(cx, PROVIDERS_MANAGE) {
        return None;
    }
    let signed = cx.try_global::<SignedIn>().and_then(|signed| {
        let key = (request.thread.clone(), request.server.clone());
        signed.0.get(&key).copied()
    });
    // A notice newer than the sign-in means the server needs one again.
    if signed.is_some_and(|signed| request.noticed <= signed) {
        let colors = Theme::installed(cx).colors;
        let words = div()
            .text_sm()
            .text_color(colors.success_foreground)
            .child(strings::SIGNED_IN);
        return Some(words.into_any_element());
    }
    let button = InlineButton::new(id, strings::SIGN_IN)
        .on_click(move |_, window, cx| SignIn::open(request.clone(), window, cx));
    Some(button.into_any_element())
}

enum Phase {
    Starting,
    Ready {
        url: String,
        finishing: bool,
    },
    Failed {
        url: Option<String>,
        message: String,
    },
}

struct SignIn {
    request: Request,
    phase: Phase,
    callback: Entity<InputState>,
    _typed: Subscription,
}

impl SignIn {
    fn open(request: Request, window: &mut Window, cx: &mut App) {
        let title = strings::sign_in_to(&request.server);
        let body = cx.new(|cx| {
            let callback = input_state(window, cx, "");
            let typed =
                cx.subscribe(
                    &callback,
                    |this: &mut Self, _, event: &InputEvent, cx| match event {
                        InputEvent::PressEnter { .. } => this.finish(cx),
                        _ => cx.notify(),
                    },
                );
            Self {
                request,
                phase: Phase::Starting,
                callback,
                _typed: typed,
            }
        });
        body.update(cx, |body, cx| body.start(cx));
        open_with_content(window, cx, move |dialog, _, _| {
            dialog.title(title.clone()).w(px(512.)).child(body.clone())
        });
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Starting;
        cx.notify();
        let input = self.request.input();
        live::call(cx, "provider.mcpSignIn.start", input, |this, reply, cx| {
            match reply {
                Ok(reply) => match reply["authorizationUrl"].as_str() {
                    Some(url) => {
                        this.phase = Phase::Ready {
                            url: url.to_owned(),
                            finishing: false,
                        };
                    }
                    None => this.signed_in(&reply, cx),
                },
                Err(error) => {
                    this.phase = Phase::Failed {
                        url: None,
                        message: error.to_string(),
                    };
                }
            }
            cx.notify();
        });
    }

    fn url(&self) -> Option<&str> {
        match &self.phase {
            Phase::Starting => None,
            Phase::Ready { url, .. } => Some(url),
            Phase::Failed { url, .. } => url.as_deref(),
        }
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let callback = self.callback.read(cx).value().trim().to_owned();
        let is_finishing = matches!(
            self.phase,
            Phase::Ready {
                finishing: true,
                ..
            }
        );
        let Some(url) = self.url().map(str::to_owned) else {
            return;
        };
        if callback.is_empty() || is_finishing {
            return;
        }
        let mut input = self.request.input();
        input["callbackUrl"] = Value::String(callback);
        self.phase = Phase::Ready {
            url: url.clone(),
            finishing: true,
        };
        cx.notify();
        live::call(
            cx,
            "provider.mcpSignIn.complete",
            input,
            move |this, reply, cx| {
                match reply {
                    Ok(reply) => this.signed_in(&reply, cx),
                    Err(error) => {
                        this.phase = Phase::Failed {
                            url: Some(url),
                            message: error.to_string(),
                        };
                    }
                }
                cx.notify();
            },
        );
    }

    /// Remembers the sign-in and closes the dialog.
    fn signed_in(&mut self, reply: &Value, cx: &mut Context<Self>) {
        let at = reply["signedInAt"].as_str().and_then(date_parse);
        let key = (self.request.thread.clone(), self.request.server.clone());
        let at = at.unwrap_or(self.request.noticed);
        cx.default_global::<SignedIn>().0.insert(key, at);
        // The browser of the sign-in is in front now.
        let window = crate::shell::window(cx);
        cx.defer(move |cx| {
            if let Some(window) = window {
                // The window can be closed by now, and then there is no dialog left.
                let _ = window.update(cx, |_, window, cx| window.close_dialog(cx));
            }
        });
        cx.refresh_windows();
    }
}

impl Render for SignIn {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Theme::installed(cx).colors;
        let muted = colors.muted_foreground;
        let url = self.url().map(str::to_owned);
        let is_finishing = matches!(
            self.phase,
            Phase::Ready {
                finishing: true,
                ..
            }
        );
        let is_blank = self.callback.read(cx).value().trim().is_empty();
        let links = url.clone().map(|url| {
            let copied = url.clone();
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("mcp-open")
                        .label(strings::OPEN_PAGE)
                        .icon(IconName::ExternalLink)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                )
                .child(
                    Button::new("mcp-copy")
                        .label(strings::COPY_LINK)
                        .icon(IconName::Copy)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                        }),
                )
        });
        let field = url.is_some().then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(strings::ADDRESS)
                .child(
                    InputField::new("mcp-callback", self.callback.clone())
                        .disabled(is_finishing)
                        .aria_label(strings::ADDRESS),
                )
        });
        let problem = match &self.phase {
            Phase::Failed { message, .. } => Some(message.clone()),
            _ => None,
        };
        let go_on = if url.is_none() && problem.is_some() {
            Button::new("mcp-again")
                .label(strings::TRY_AGAIN)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.start(cx)))
        } else {
            Button::new("mcp-finish")
                .label(strings::FINISH)
                .size(ButtonSize::Sm)
                .disabled(url.is_none() || is_finishing || is_blank)
                .on_click(cx.listener(|this, _, _, cx| this.finish(cx)))
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .child(div().text_color(muted).child(strings::SIGN_IN_WORDS))
            .children(
                matches!(self.phase, Phase::Starting)
                    .then(|| div().text_color(muted).child(strings::STARTING)),
            )
            .children(links)
            .children(field)
            .children(
                problem.map(|words| div().text_color(colors.destructive_foreground).child(words)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("mcp-cancel")
                            .label(strings::CANCEL)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(go_on),
            )
    }
}
