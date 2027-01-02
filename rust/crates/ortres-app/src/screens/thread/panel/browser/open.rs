//! Where a click on a link goes, the thread's browser tab or the system browser
//! (`browserLinkTarget.ts` and `useOpenLink.ts`).

use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde_json::Value;

use super::view::{open_payload, project, record_visit};
use crate::data::{LOCAL_ENVIRONMENT, PREVIEW_OPERATE};
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;
use ortres_shared::host_classification::is_local_loopback_host;

use super::super::shared::may;

/// The page a link last opened and its thread, so that the page's tab comes forward.
pub(super) struct Opened {
    pub thread: String,
    pub page: Value,
}

impl Global for Opened {}

/// Brings the page that `preview.open` answered with to the front of its thread's panel.
pub fn show_page(thread: String, page: Value, cx: &mut App) {
    cx.set_global(Opened { thread, page });
}

/// Holds the call that opens the page until the server has answered.
struct Opening;

/// Opens a link clicked in a thread. The secondary modifier asks for the system browser.
pub fn open_link(url: &str, context: Option<&Entity<ThreadContext>>, cx: &mut App) {
    let (thread, environment) = match context {
        Some(context) => {
            let context = context.read(cx);
            (
                context.thread_id().map(str::to_owned),
                context.environment_id().map(str::to_owned),
            )
        }
        None => (None, None),
    };
    let url = url.to_owned();
    // The click's window can be read only once its own update is over.
    cx.defer(move |cx| {
        let held = cx
            .active_window()
            .and_then(|window| window.update(cx, |_, window, _| window.modifiers()).ok())
            .unwrap_or_default();
        go(url, thread, environment, held.platform || held.control, cx);
    });
}

/// A link of a terminal: there the modifier is what makes the click follow the link at all, so it
/// does not also ask for the system browser.
pub fn open_terminal_link(url: &str, thread_id: &str, cx: &mut App) {
    go(url.to_owned(), Some(thread_id.to_owned()), None, false, cx);
}

fn is_web(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

fn is_loopback_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        format!("[{}]", v6.split(']').next().unwrap_or_default())
    } else {
        authority.split(':').next().unwrap_or_default().to_owned()
    };
    is_local_loopback_host(&host) || host == "0.0.0.0"
}

fn server_browser_for(environment: Option<&str>, cx: &App) -> bool {
    Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.server_config(environment).ok())
        .and_then(|config| {
            config
                .pointer("/environment/capabilities/serverBrowser")?
                .as_bool()
        })
        .unwrap_or(false)
}

/// The thread whose browser tab takes the link; `None` leaves it to the system browser.
fn in_app(
    url: &str,
    thread: Option<String>,
    environment: Option<&str>,
    modified: bool,
    cx: &App,
) -> Option<String> {
    let preferred = Live::get(cx).is_some_and(|live| {
        live.preferences().values()["browserLinkTarget"].as_str() == Some("app")
    });
    let possible = !modified
        && preferred
        && is_web(url)
        && server_browser_for(environment, cx)
        && may(PREVIEW_OPERATE, cx);
    // A thread that was not sent yet has no browser tab to show the page.
    thread.filter(|thread| possible && project(thread, cx).0.is_some())
}

fn notify_remote_loopback(environment: &str, cx: &mut App) {
    let machine = Live::get(cx)
        .and_then(|live| {
            live.saved()
                .iter()
                .find(|saved| saved.id == environment)
                .map(|saved| saved.label.clone())
        })
        .unwrap_or_else(|| environment.to_owned());
    if let Some(window) = cx.active_window() {
        crate::live::commands::notify(
            window,
            Notification::warning(format!(
                "This link points to localhost on {machine}, not on this computer."
            ))
            .title("Link not opened here"),
            cx,
        );
    }
}

fn go(
    url: String,
    thread: Option<String>,
    environment: Option<String>,
    modified: bool,
    cx: &mut App,
) {
    let remote = environment
        .as_deref()
        .is_some_and(|id| id != LOCAL_ENVIRONMENT);
    if remote && is_loopback_url(&url) && is_web(&url) {
        let target = thread.filter(|thread| {
            server_browser_for(environment.as_deref(), cx)
                && may(PREVIEW_OPERATE, cx)
                && project(thread, cx).0.is_some()
        });
        if let Some(thread) = target {
            open_in_app(thread, url, environment, true, cx);
        } else if let Some(environment) = environment {
            notify_remote_loopback(&environment, cx);
        }
        return;
    }
    let Some(thread) = in_app(&url, thread, environment.as_deref(), modified, cx) else {
        cx.open_url(&url);
        return;
    };
    open_in_app(thread, url, environment, false, cx);
}

fn open_in_app(
    thread: String,
    url: String,
    environment: Option<String>,
    remote_loopback: bool,
    cx: &mut App,
) {
    let payload = open_payload(&thread, &url, cx);
    let fallback_environment = environment.clone();
    cx.new(|_| Opening).update(cx, |_, cx| {
        let opening = cx.entity();
        live::call_in(
            cx,
            environment,
            "preview.open",
            payload,
            move |_, result, cx| {
                let _opening = opening;
                match result {
                    Ok(page) => {
                        record_visit(&thread, &url, cx);
                        show_page(thread, page, cx);
                    }
                    Err(_) if remote_loopback => {
                        if let Some(environment) = fallback_environment {
                            notify_remote_loopback(&environment, cx);
                        }
                    }
                    Err(_) => cx.open_url(&url),
                }
            },
        );
    });
}
