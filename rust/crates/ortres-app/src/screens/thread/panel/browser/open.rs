//! Where a click on a link goes, the thread's browser tab or the system browser
//! (`browserLinkTarget.ts` and `useOpenLink.ts`).

use gpui_kit::*;
use serde_json::Value;

use super::view::{open_payload, project, record_visit, server_browser};
use crate::data::PREVIEW_OPERATE;
use crate::live::{self, Live};
use crate::screens::thread::page::ThreadContext;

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
    let thread = context.and_then(|context| context.read(cx).thread_id().map(str::to_owned));
    let url = url.to_owned();
    // The click's window can be read only once its own update is over.
    cx.defer(move |cx| {
        let held = cx
            .active_window()
            .and_then(|window| window.update(cx, |_, window, _| window.modifiers()).ok())
            .unwrap_or_default();
        go(url, thread, held.platform || held.control, cx);
    });
}

/// A link of a terminal: there the modifier is what makes the click follow the link at all, so it
/// does not also ask for the system browser.
pub fn open_terminal_link(url: &str, thread_id: &str, cx: &mut App) {
    go(url.to_owned(), Some(thread_id.to_owned()), false, cx);
}

fn is_web(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

/// The thread whose browser tab takes the link; `None` leaves it to the system browser.
fn in_app(url: &str, thread: Option<String>, modified: bool, cx: &App) -> Option<String> {
    let preferred = Live::get(cx).is_some_and(|live| {
        live.preferences().values()["browserLinkTarget"].as_str() == Some("app")
    });
    let possible =
        !modified && preferred && is_web(url) && server_browser(cx) && may(PREVIEW_OPERATE, cx);
    // A thread that was not sent yet has no browser tab to show the page.
    thread.filter(|thread| possible && project(thread, cx).0.is_some())
}

fn go(url: String, thread: Option<String>, modified: bool, cx: &mut App) {
    let Some(thread) = in_app(&url, thread, modified, cx) else {
        cx.open_url(&url);
        return;
    };
    let payload = open_payload(&thread, &url, cx);
    cx.new(|_| Opening).update(cx, |_, cx| {
        let opening = cx.entity();
        live::call(cx, "preview.open", payload, move |_, result, cx| {
            let _opening = opening;
            match result {
                Ok(page) => {
                    record_visit(&thread, &url, cx);
                    show_page(thread, page, cx);
                }
                Err(_) => cx.open_url(&url),
            }
        });
    });
}
