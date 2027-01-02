//! The window of a running app: it goes when the user closes it and comes back when asked.

use gpui_kit::*;

use super::{tray, update_offer};
use crate::screens::{add_project, settings, thread};
use crate::shell::{self, Shell};

/// What the next window starts from.
#[derive(Default)]
struct Windows {
    /// One is on its way.
    opening: bool,
    /// The page the last one showed, or the one the next one is asked to show.
    page: Option<String>,
}

impl Global for Windows {}

/// Decides what a closed window means. Call before the first window opens.
pub fn keep(cx: &mut App) {
    cx.set_quit_mode(QuitMode::Explicit);
    cx.on_window_closed(|cx, window| closed(cx, window))
        .detach();
}

/// Without an icon nothing could bring the window back, so closing it quits.
fn closed(cx: &mut App, window: WindowId) {
    super::popout::closed(window, cx);
    thread::voice::window_closed(cx);
    if !cx.windows().is_empty() {
        return;
    }
    if !goes_on(cx) {
        cx.quit();
        return;
    }
    release(cx);
    rest(cx);
}

/// Whether the app goes on with no window: with an icon to come back by, and unless "Keep running
/// in the background" is off.
pub(super) fn goes_on(cx: &App) -> bool {
    let preferences = crate::live::Live::get(cx).map(|live| live.preferences().values());
    let chosen = preferences.and_then(|held| held["keepRunningInBackground"].as_bool());
    stays(tray::is_shown(cx), chosen, cfg!(target_os = "macos"))
}

/// macOS keeps an app whose windows are closed, as the web app does.
fn stays(tray_shown: bool, chosen: Option<bool>, is_mac: bool) -> bool {
    tray_shown && (is_mac || chosen.unwrap_or(true))
}

/// Gives the graphics devices back while only the tray icon shows. Windows only: elsewhere the
/// switch also takes the app out of the Dock. Call with no window open.
pub(crate) fn rest(cx: &mut App) {
    if cfg!(windows) && cx.windows().is_empty() {
        // Windows has switched by the time the task exists.
        cx.request_windowing(WindowingRequest::Headless)
            .detach_and_log_err(cx);
    }
}

/// Undoes `rest`, which a window needs.
fn wake(cx: &mut App) {
    if cfg!(windows) && cx.graphical_environment().is_none() {
        let environment = GraphicalEnvironment::detect();
        cx.request_windowing(WindowingRequest::Windowed(environment))
            .detach_and_log_err(cx);
    }
}

/// Drops what holds views of the closed window.
pub(crate) fn release(cx: &mut App) {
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
    wake(cx);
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

/// Shows the window on the page at `path`.
pub fn open_at(path: String, cx: &mut App) {
    if cx.windows().is_empty() {
        cx.default_global::<Windows>().page = Some(path);
        open(cx);
    } else {
        open(cx);
        shell::navigate(path, cx);
    }
}

fn opened_window(window: AnyWindowHandle, shell: &Entity<Shell>, cx: &mut App) {
    let state = cx.default_global::<Windows>();
    state.opening = false;
    let page = state.page.clone();
    cx.observe(shell, |shell, cx| {
        let page = shell.read(cx).route().pathname().to_owned();
        cx.default_global::<Windows>().page = Some(page);
    })
    .detach();
    if let Some(page) = page {
        shell::navigate(page, cx);
    }
    let _ = window.update(cx, |_, window, cx| {
        update_offer::drawn(window);
        // The shell starts this on a new connection, which a reopened window does not see.
        add_project::clones::watch(window, cx);
    });
    super::popout::restore(cx);
}

#[cfg(test)]
mod close_tests {
    use core::prelude::v1::test;

    use super::stays;

    #[test]
    fn closing_quits_when_keeping_in_the_background_is_off() {
        assert!(stays(true, None, false));
        assert!(!stays(true, Some(false), false));
        assert!(stays(true, Some(false), true));
        assert!(!stays(false, Some(true), false));
    }
}
