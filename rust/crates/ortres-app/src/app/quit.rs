//! The app's own ways out: the quit shortcut and menu, the tray, and closing the window. A page
//! with a draft is asked first, as when it is left. A quit that the system asks for (the Dock's
//! menu, logging out, shutting down) does not come through here and nothing holds it up.

use std::time::Duration;

use gpui_kit::*;

use super::window as app_window;
use crate::screens::thread::panel::file;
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

/// What [`confirm`] asks, with the word that says yes.
pub(crate) struct Question {
    pub title: String,
    pub detail: String,
    pub answer: &'static str,
}

const DRAFT_LOST: &str = "Unsaved changes will be lost.";

/// A question of [`confirm`] is on screen, or the window for it on its way.
#[derive(Default)]
struct Asking(bool);

impl Global for Asking {}

/// Asks on the window, which is brought to the front and opened when there is none, and quits
/// on a yes, after `before`. A draft is named in the same question, so the page does not ask
/// a second one.
pub(crate) fn confirm(question: Question, before: fn(), cx: &mut App) {
    cx.defer(move |cx| {
        if std::mem::replace(&mut cx.default_global::<Asking>().0, true) {
            return;
        }
        cx.spawn(async move |cx| {
            let Question {
                title,
                detail,
                answer,
            } = question;
            let detail = |cx: &App| match shell::has_draft(cx) {
                true => format!("{detail}\n\n{DRAFT_LOST}"),
                false => detail,
            };
            let yes = prompt(cx, &title, detail, answer).await;
            cx.update(|cx| {
                cx.default_global::<Asking>().0 = false;
                if yes {
                    before();
                    quit(cx);
                }
            });
        })
        .detach();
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

/// Whether the window may go now. If not, the page asks and then does what was wanted: closing
/// the window is quitting when the app does not go on without one.
pub fn should_close(window: &mut Window, cx: &mut App) -> bool {
    let has_draft = shell::has_draft(cx);
    // A closed file writes itself, for which the app has to go on.
    let goes_on = app_window::goes_on(cx);
    if !has_draft && (goes_on || !file::pending(cx)) {
        return !cx.try_global::<Leaving>().is_some_and(|it| it.0);
    }
    let handle = window.window_handle();
    if goes_on {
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

/// A quit is waiting for files to be written, or asks what to do as one could not be.
#[derive(Default)]
struct Leaving(bool);

impl Global for Leaving {}

const NOT_SAVED: &str = "A file could not be saved";
const NOT_SAVED_DETAIL: &str = "Quitting now loses the last edits.";

/// Quits, once the edited files are on their servers.
fn quit(cx: &mut App) {
    if !file::pending(cx) {
        return now(cx);
    }
    if std::mem::replace(&mut cx.default_global::<Leaving>().0, true) {
        return;
    }
    let written = file::flush(cx);
    cx.spawn(async move |cx| {
        let quits = written.await
            || prompt(cx, NOT_SAVED, |_| NOT_SAVED_DETAIL.to_owned(), "Confirm").await;
        cx.update(|cx| {
            cx.default_global::<Leaving>().0 = false;
            if quits {
                now(cx);
            }
        });
    })
    .detach();
}

/// Whether the user said `answer` rather than "Cancel". The window is brought to the front,
/// and opened when the question came from the tray without one.
async fn prompt(
    cx: &mut AsyncApp,
    title: &str,
    detail: impl FnOnce(&App) -> String,
    answer: &'static str,
) -> bool {
    if cx.update(|cx| cx.windows().is_empty()) {
        cx.update(app_window::open);
    }
    let mut waited = 0;
    let window = loop {
        match cx.update(|cx| cx.windows().first().copied()) {
            Some(window) => break window,
            None if waited < 100 => waited += 1,
            None => return false,
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    };
    let answered = cx.update_window(window, |_, window, cx| {
        cx.activate(true);
        window.activate_window();
        let detail = detail(cx);
        let answers = ["Cancel", answer];
        window.prompt(PromptLevel::Warning, title, Some(&detail), &answers, cx)
    });
    match answered {
        Ok(answered) => matches!(answered.await, Ok(1)),
        Err(_) => false,
    }
}

fn now(cx: &mut App) {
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
