//! The app's own ways out: the quit shortcut and menu, the tray, and closing the window. A page
//! with a draft is asked first, as when it is left. A quit that the system asks for (the Dock's
//! menu, logging out, shutting down) does not come through here and nothing holds it up.

use gpui_kit::*;

use super::tray;
use crate::shell;

/// Quits, once a page with a draft has had its say.
pub fn request(cx: &mut App) {
    request_with(|| {}, cx);
}

/// [`request`], with what to note down once the quit is certain.
pub fn request_with(before: fn(), cx: &mut App) {
    // The caller may be in the middle of an update of the window.
    cx.defer(move |cx| {
        let go = move |cx: &mut App| {
            before();
            quit(cx);
        };
        if let Some(window) = cx.windows().first().copied()
            && ask_about_draft(Box::new(go), window, cx)
        {
            return;
        }
        go(cx);
    });
}

/// Closes the window, as `Close Window` does. Its own close button asks [`should_close`].
pub fn close_window(window: AnyWindowHandle, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| {
            if should_close(window, cx) {
                window.remove_window();
            }
        });
    });
}

/// Whether the window may go now. If not, the page asks and then does what was wanted: without
/// the tray icon closing the window is quitting.
pub fn should_close(window: &mut Window, cx: &mut App) -> bool {
    if !shell::has_draft(cx) {
        return true;
    }
    let handle = window.window_handle();
    if tray::is_shown(cx) {
        let close = move |cx: &mut App| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        };
        cx.defer(move |cx| {
            ask_about_draft(Box::new(close), handle, cx);
        });
    } else {
        request(cx);
    }
    false
}

/// Whether the page asks about its draft; `go` runs on a yes.
fn ask_about_draft(go: shell::Proceed, window: AnyWindowHandle, cx: &mut App) -> bool {
    let asked = shell::ask_about_draft(go, cx);
    if asked {
        // The question has to be seen, also when the tray or the menu was used.
        cx.activate(true);
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
    asked
}

fn quit(cx: &mut App) {
    #[cfg(test)]
    tests::count(cx);
    cx.quit();
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// How often the app quit; the test platform only pretends to.
    #[derive(Default)]
    pub(crate) struct Quits(pub usize);

    impl Global for Quits {}

    pub(super) fn count(cx: &mut App) {
        cx.default_global::<Quits>().0 += 1;
    }
}
