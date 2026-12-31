//! The local servers that a thread's terminals and agent started (`ThreadServersPanel.tsx`).

mod strings;
#[cfg(test)]
mod tests;

use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::preview::is_loopback_host;
use serde_json::{Value, json};

use super::details::row;
use crate::data::{PREVIEW_OPERATE, TERMINAL_OPERATE};
use crate::live::commands::{holds, notify, notify_failure, reason};
use crate::live::{self, Live};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton, Spinner};

pub const SCREEN_ID: &str = "T9";
pub const IMPLEMENTED: bool = true;

/// `SERVER_PAGE_COUNT`
const PAGE: usize = 4;

/// The servers are a part of the thread page, so their address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`), as a tab of its own.
pub fn part(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    Some(cx.new(|cx| ServersView::new(context, true, cx)).into())
}

/// The same list as a section of the thread details, which is not there while none runs.
pub fn section(context: &Entity<ThreadContext>, cx: &mut App) -> AnyView {
    let context = context.clone();
    cx.new(|cx| ServersView::new(context, false, cx)).into()
}

/// The section with recorded servers, for pictures.
pub fn recorded(cx: &mut App) -> AnyView {
    cx.new(|cx| {
        let context =
            cx.new(|cx| ThreadContext::new(&crate::shell::route::Route::parse("/new"), cx));
        let mut view = ServersView::new(context, false, cx);
        view.servers = Some(of_thread(&fixture(), "thread-1"));
        view
    })
    .into()
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_default()
}

/// `useThreadDiscoveredPorts`
fn of_thread(list: &Value, thread_id: &str) -> Vec<Value> {
    let servers = list["servers"].as_array().into_iter().flatten();
    let is_own = |server: &&Value| {
        server["terminal"]["threadId"] == thread_id || server["agent"]["threadId"] == thread_id
    };
    servers.filter(is_own).cloned().collect()
}

/// How many rows a click on the last one leaves shown.
fn next_count(shown: usize, total: usize) -> usize {
    if total > shown { shown + PAGE } else { PAGE }
}

struct ServersView {
    context: Entity<ThreadContext>,
    /// A tab says that it has nothing; a section goes away.
    is_tab: bool,
    /// `None` until the server answered.
    servers: Option<Vec<Value>>,
    error: Option<String>,
    shown: usize,
    stopping: Option<u64>,
    /// The thread whose list is followed.
    thread: Option<String>,
    following: live::Following,
    _context: Subscription,
}

impl ServersView {
    fn new(context: Entity<ThreadContext>, is_tab: bool, cx: &mut Context<Self>) -> Self {
        let changed = cx.observe(&context, |this, _, cx| this.follow(cx));
        let mut this = Self {
            context,
            is_tab,
            servers: None,
            error: None,
            shown: PAGE,
            stopping: None,
            thread: None,
            following: live::Following::default(),
            _context: changed,
        };
        this.follow(cx);
        this
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let thread = self.context.read(cx).thread_id().map(str::to_owned);
        let connected = Live::get(cx).is_some_and(|live| live.data().is_some());
        let is_due = connected && (thread != self.thread || self.following.is_due(cx));
        let Some(thread) = thread.filter(|_| is_due) else {
            return;
        };
        let own = thread.clone();
        let task = live::follow(
            cx,
            "subscribeDiscoveredLocalServers",
            json!({}),
            move |this: &mut Self, list, cx| {
                this.error = None;
                let servers = Some(of_thread(&list, &own));
                if this.servers != servers {
                    this.servers = servers;
                    cx.notify();
                }
            },
            |this, error, cx| {
                this.error = error.as_ref().map(reason);
                this.servers.get_or_insert_default();
                this.following.end();
                cx.notify();
            },
        );
        self.thread = Some(thread);
        self.following.start(task, cx);
    }

    fn open(&mut self, server: &Value, outside: bool, window: &mut Window, cx: &mut Context<Self>) {
        let url = server["url"].as_str().unwrap_or_default().to_owned();
        let handle = window.window_handle();
        if outside {
            let own = Live::get(cx).and_then(|live| live.web_base_url().map(is_local));
            if own == Some(true) {
                cx.open_url(&url);
            } else {
                // The address would open whatever this computer has on that port.
                let detail = strings::OTHER_MACHINE.replace("{port}", &port(server).to_string());
                let note = Notification::error(detail).title(strings::BROWSER_FAILED);
                notify(handle, note, cx);
            }
            return;
        }
        let Some(thread_id) = self.context.read(cx).thread_id() else {
            return;
        };
        let request = json!({ "threadId": thread_id, "url": url });
        live::call(
            cx,
            "preview.open",
            request,
            move |this: &mut Self, answer, cx| match answer {
                Ok(_) => this.context.update(cx, |_, cx| {
                    cx.emit(ThreadEvent::OpenPanel(PanelTab::Browser));
                }),
                Err(error) => notify_failure(handle, strings::PREVIEW_FAILED, &error, cx),
            },
        );
    }

    fn stop(&mut self, server: &Value, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping.is_some() {
            return;
        }
        self.stopping = Some(port(server));
        cx.notify();
        let request = json!({ "pid": server["pid"], "port": server["port"] });
        let handle = window.window_handle();
        live::call(
            cx,
            "preview.stopLocalServer",
            request,
            move |this: &mut Self, answer, cx| {
                this.stopping = None;
                if let Err(error) = answer {
                    notify_failure(handle, strings::STOP_FAILED, &error, cx);
                }
                cx.notify();
            },
        );
    }

    fn render_server(
        &self,
        index: usize,
        server: &Value,
        can_stop: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let port = port(server);
        let can_stop = can_stop && server["pid"].is_number();
        let starter = if server["terminal"].is_null() {
            strings::AGENT
        } else {
            strings::TERMINAL
        };
        let detail = match server["processName"].as_str() {
            Some(process) => format!("{starter} · {process}"),
            None => starter.to_owned(),
        };
        let click = if cfg!(target_os = "macos") {
            "⌘-click"
        } else {
            "Ctrl-click"
        };
        let label = format!("localhost:{port}");
        let end = px(if can_stop { 24. } else { 0. });
        let content = row::two_lines(
            row::icon(IconName::Globe, theme),
            label.clone(),
            detail.clone(),
            end,
            theme,
        );
        let group = SharedString::from(format!("server-{index}"));
        let (clicked, stopped) = (server.clone(), server.clone());
        div()
            .relative()
            .group(group.clone())
            .child(
                row::button(group.clone(), format!("{label} {detail}"), content)
                    .h_auto()
                    .py_1()
                    .tooltip(strings::HINT.replace("{click}", click))
                    .disabled(!holds(cx, PREVIEW_OPERATE))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.open(&clicked, event.modifiers().secondary(cx), window, cx);
                    })),
            )
            .when(can_stop, |item| {
                let button = IconButton::new(format!("server-stop-{index}"), IconName::Square)
                    .label(strings::STOP.replace("{port}", &port.to_string()))
                    .tooltip(strings::STOP_SERVER)
                    .variant(ButtonVariant::GhostDestructive)
                    .size(ButtonSize::IconXs)
                    .disabled(self.stopping.is_some())
                    .loading(self.stopping == Some(port))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.stop(&stopped, window, cx);
                    }));
                item.child(row::actions(group, false, button, window, cx))
            })
    }
}

fn port(server: &Value) -> u64 {
    server["port"].as_u64().unwrap_or_default()
}

/// Whether the server at `address` is this computer, so that its localhost is ours.
fn is_local(address: &str) -> bool {
    let host = address.split_once("://").map_or(address, |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(name, _)| name);
    is_loopback_host(host)
}

impl Render for ServersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let servers = self.servers.clone().unwrap_or_default();
        if servers.is_empty() && !self.is_tab {
            return div().into_any_element();
        }
        let config = Live::get(cx).and_then(Live::server_config);
        let supports_stop = config.is_none_or(|config| {
            config.pointer("/environment/capabilities/localServerStop") == Some(&Value::Bool(true))
        });
        let can_stop = supports_stop && holds(cx, TERMINAL_OPERATE);
        let rows: Vec<_> = servers
            .iter()
            .take(self.shown)
            .enumerate()
            .map(|(index, server)| self.render_server(index, server, can_stop, &theme, window, cx))
            .collect();
        let hidden = servers.len().saturating_sub(self.shown);
        let total = servers.len();
        let muted = |text: String| {
            div()
                .px_2p5()
                .py_1p5()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        row::section(
            "details-servers",
            strings::SERVERS,
            Some((strings::SERVERS.into(), None)),
            !self.is_tab,
            &theme,
        )
        .when(self.is_tab, |section| {
            section.size_full().overflow_y_scroll()
        })
        .children(rows)
        .when(self.is_tab && self.servers.is_none(), |section| {
            section.child(Spinner::new("servers-loading").label(strings::LOADING))
        })
        .children(self.error.clone().map(muted))
        .when(total > PAGE, |section| {
            section.child(
                row::show_more("servers-more", hidden == 0, hidden.min(PAGE), &theme).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.shown = next_count(this.shown, total);
                        cx.notify();
                    }),
                ),
            )
        })
        .into_any_element()
    }
}
