//! Signs an MCP server in from the notice that says it needs one. The agent keeps the
//! credential: the user approves in a browser and pastes back the address it lands on.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use ortres_client::store::Row;
use ortres_shared::date_parse::date_parse;
use serde_json::{Value, json};

use super::strings;
use crate::data::LOCAL_ENVIRONMENT;
use crate::live::{self, Live};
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

/// Servers turned off from a sign-in notice, so its notice goes away at once.
#[derive(Default)]
struct TurnedOff(HashSet<String>);

impl Global for TurnedOff {}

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
    if is_turned_off(&request.server, cx) {
        let colors = Theme::installed(cx).colors;
        let words = div()
            .text_sm()
            .text_color(colors.muted_foreground)
            .child(strings::TURNED_OFF);
        return Some(words.into_any_element());
    }
    let sign_in = InlineButton::new(id.clone(), strings::SIGN_IN)
        .on_click(move |_, window, cx| SignIn::open(request.clone(), window, cx));
    let turn_off_server = request.server.clone();
    let turn_off = InlineButton::new(SharedString::from(format!("{id}-off")), strings::TURN_OFF)
        .on_click(move |_, _, cx| turn_off(&turn_off_server, cx));
    Some(
        h_flex()
            .gap_2()
            .child(sign_in)
            .child(turn_off)
            .into_any_element(),
    )
}

fn is_turned_off(server: &str, cx: &App) -> bool {
    cx.try_global::<TurnedOff>()
        .is_some_and(|off| off.0.contains(server))
}

fn project_roots(cx: &App) -> Value {
    let shell = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.shell(Some(LOCAL_ENVIRONMENT)).ok());
    let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
    let projects = snapshot.map_or(&[][..], |snapshot| snapshot.projects.as_slice());
    projects
        .iter()
        .filter(|project| {
            project
                .value()
                .get("isScratch")
                .and_then(Value::as_bool)
                != Some(true)
        })
        .filter_map(|project| {
            let path = project.str("workspaceRoot")?;
            Some(json!({ "path": path, "title": project.str("title").unwrap_or(path) }))
        })
        .collect()
}

fn turn_off(server: &str, cx: &mut App) {
    let input = json!({
        "name": server,
        "projectRoots": project_roots(cx),
        "enabled": false,
    });
    let request = live::request(cx, move |data| async move {
        data.call(None, "server.setAgentMcpServerEnabled", input)
            .await
    });
    let server = server.to_owned();
    cx.spawn(async move |cx| {
        if request.await.is_ok() {
            cx.update(|cx| {
                cx.default_global::<TurnedOff>().0.insert(server);
                cx.refresh_windows();
            });
        }
    })
    .detach();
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

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;
    use gpui_kit::test::TestWindowExt as _;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

    use super::*;
    use crate::data::{Data, EnvironmentTransport};

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    struct Recorded {
        calls: Mutex<Vec<(String, Value)>>,
    }

    impl EnvironmentTransport for Recorded {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }
        fn server_config(&self) -> Option<Arc<Value>> {
            Some(Arc::new(json!({ "settings": {} })))
        }
        fn call(&self, method: String, payload: Value) -> Reply<Value> {
            self.calls.lock().unwrap().push((method, payload));
            Box::pin(async { Ok(json!({})) })
        }
        fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
            Box::pin(async { Err(RpcError::Disconnected) })
        }
    }

    struct Notice {
        request: Request,
    }

    impl Render for Notice {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                action(
                    SharedString::from("sign-in"),
                    self.request.clone(),
                    cx,
                )
                .expect("the turn-off action"),
            )
        }
    }

    #[gpui_kit::test]
    fn turning_off_from_the_notice_disables_the_server_and_hides_the_notice(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Recorded {
            calls: Mutex::new(Vec::new()),
        });
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
            cx.set_global(Live::with_data(Arc::new(data)));
            cx.default_global::<TurnedOff>();
        });
        let row = Row::from(json!({
            "id": "notice-1",
            "threadId": "thread-1",
            "providerThreadId": "provider-thread-1",
            "updatedAt": "2026-01-01T00:00:00.000Z",
            "mcpSignIn": { "server": "docs-search" },
        }));
        let request = Request::of(&row).expect("a sign-in request");
        let (_view, window) = cx.add_window_view(|_, _| Notice { request });
        window.run_until_parked();
        window.update(|window, cx| {
            window.render_frame(cx);
            window.click(SharedString::from("sign-in-off"), cx);
        });
        window.run_until_parked();

        let calls = server.calls.lock().unwrap();
        let (method, payload) = calls
            .iter()
            .find(|(method, _)| method == "server.setAgentMcpServerEnabled")
            .expect("the server is turned off");
        assert_eq!(method, "server.setAgentMcpServerEnabled");
        assert_eq!(
            payload,
            &json!({
                "name": "docs-search",
                "projectRoots": [],
                "enabled": false,
            })
        );
        drop(calls);
        window.update(|_, cx| {
            assert!(is_turned_off("docs-search", cx));
        });
    }
}