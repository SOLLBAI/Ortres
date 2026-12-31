//! The window of a running app: it goes when the user closes it and comes back when asked.

use gpui_kit::*;

use super::tray;
use crate::screens::{add_project, settings, thread};
use crate::shell::{self, Shell};

/// What the next window starts from.
#[derive(Default)]
struct Windows {
    /// One is on its way.
    opening: bool,
    /// The page the last one showed.
    page: Option<String>,
    /// There has been one before the one that opens now.
    again: bool,
}

impl Global for Windows {}

/// Decides what a closed window means. Call before the first window opens.
pub fn keep(cx: &mut App) {
    cx.set_quit_mode(QuitMode::Explicit);
    cx.on_window_closed(|cx, _| closed(cx)).detach();
}

/// Without an icon nothing could bring the window back, so closing it quits.
fn closed(cx: &mut App) {
    if !cx.windows().is_empty() {
        return;
    }
    if !tray::is_shown(cx) {
        cx.quit();
        return;
    }
    // What holds views of the closed window goes with it.
    thread::composer::state::release(cx);
    add_project::clones::release(cx);
    shell::sidebar::release(cx);
    settings::themes::release(cx);
}

/// Shows the window: the one there is, or a new one.
pub fn open(cx: &mut App) {
    cx.activate(true);
    let windows = cx.windows();
    if !windows.is_empty() {
        for window in windows {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        }
        return;
    }
    let state = cx.default_global::<Windows>();
    if std::mem::replace(&mut state.opening, true) {
        return;
    }
    let opening = crate::open_app_window(cx);
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| match opened {
            Ok((window, shell)) => opened_window(window, &shell, cx),
            Err(error) => {
                eprintln!("Could not open the window: {error:#}");
                cx.default_global::<Windows>().opening = false;
                if !tray::is_shown(cx) {
                    cx.quit();
                }
            }
        });
    })
    .detach();
}

fn opened_window(window: AnyWindowHandle, shell: &Entity<Shell>, cx: &mut App) {
    let state = cx.default_global::<Windows>();
    state.opening = false;
    let again = std::mem::replace(&mut state.again, true);
    let page = state.page.clone();
    cx.observe(shell, |shell, cx| {
        let page = shell.read(cx).route().pathname().to_owned();
        cx.default_global::<Windows>().page = Some(page);
    })
    .detach();
    if !again {
        return;
    }
    if let Some(page) = page {
        shell::navigate(page, cx);
    }
    // The shell starts this on a new connection, and this window's is not new.
    let _ = window.update(cx, |_, window, cx| add_project::clones::watch(window, cx));
}
