//! The native Ortres app in GPUI (foundation F1, #4143).
//!
//! Notes for the foundation issues that build on this crate:
//! - F2 and F3 add `theme.rs` and `ui/`. Colours, sizes and fonts are named only in `theme.rs`;
//!   screens use controls from `ui/` and never name a colour or font themselves.
//! - F4 adds the server connection through `ortres-client` (live calls and `Replay (dev)`).
//! - F5 adds navigation, rail, title bar and a folder per screen under `screens/`; the window
//!   opened here is the single application window and lives until the user closes it.
//! - F6 and F8 add tests and recorded data in temporary folders; never use a real profile or
//!   account, and keep secrets, names and paths out of recorded material and pictures.
//! - `ortres-desktop` (egui) stays untouched until Z3 switches over. Nothing here may import it.
//!
//! Window lifecycle: `run` initialises GPUI Kit once, then `open_app_window` opens one window.
//! `gpui_kit::open_window` returns a task; keep it (or detach it) because dropping it cancels the
//! open. Closing the last window ends the application; tests close through `Window::remove_window`
//! and assert that no windows remain. Tests use the `test-support` dev feature and the gpui-kit
//! test platform (headless), so they run on CI without a desktop session.

extern crate gpui_kit as gpui;

use gpui_kit::assets::AllAssets;
use gpui_kit::*;

/// The content of the foundation window. Later issues replace this with the shell and screens
/// while keeping this crate as the only GPUI entry point.
pub struct AppRoot;

impl Render for AppRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child("Ortres")
    }
}

/// Open the one application window. Call after `gpui_kit::init`; the task resolves once the
/// window exists and is cancelled if dropped.
pub fn open_app_window(cx: &mut App) -> Task<Result<(AnyWindowHandle, Entity<AppRoot>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| AppRoot))
}

/// Run the native application. The assets and `gpui_kit::init` are set up before the window is
/// opened, as every foundation screen expects. Closing the window returns from this call cleanly.
pub fn run() {
    gpui_kit::application().with_assets(AllAssets).run(|cx| {
        gpui_kit::init(cx);
        cx.activate(true);
        open_app_window(cx).detach_and_log_err(cx);
    });
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::future::Future as _;
    use std::task::{Context as TaskContext, Poll};

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, Task, TestAppContext};

    use super::open_app_window;

    fn ready<T: 'static>(task: Task<T>) -> T {
        let mut task = std::pin::pin!(task);
        match task
            .as_mut()
            .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
        {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("the task has not finished; run the executor first"),
        }
    }

    #[gpui_kit::test]
    fn opens_one_window_and_closes_cleanly(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let opening = cx.update(open_app_window);
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the window opens");
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the window draws and closes");
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
    }
}
