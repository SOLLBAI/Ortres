//! The native Ortres app in GPUI (foundation F1, #4143).
//!
//! Notes for the foundation issues that build on this crate:
//! - Colours, sizes and fonts are named only in `theme/`; screens use controls from `ui/` and
//!   never name a colour or font themselves.
//! - `data/` is the only way to the server, through `ortres-client`.
//! - `shell/` has the navigation, rail and title bar. Every screen has its folder under
//!   `screens/`; the window opened here is the single application window.
//! - The `shots` program draws the screens for their pictures. Never use a real profile or
//!   account, and keep secrets, names and paths out of recorded data and pictures.
//! - `ortres-desktop` (egui) stays untouched until Z3 switches over. Nothing here may import it.
//!
//! Window lifecycle: `run` initialises GPUI Kit once, then `open_app_window` opens one window.
//! `gpui_kit::open_window` returns a task; keep it (or detach it) because dropping it cancels the
//! open. What closing the window means is decided in `app::window`; tests close through
//! `Window::remove_window` and assert that no windows remain. Tests use the `test-support`
//! dev feature and the gpui-kit test platform (headless), so they run on CI without a desktop
//! session.

#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::field_reassign_with_default
    )
)]

extern crate gpui_kit as gpui;

pub mod app;
pub mod data;
pub mod live;
pub mod screens;
pub mod shell;
#[cfg(test)]
mod start_test;
pub mod teams;
pub mod theme;
pub mod ui;

use gpui_kit::*;
use tokio::sync::mpsc::UnboundedReceiver;

use shell::Shell;

/// Open the one application window. Call after `gpui_kit::init`; the task resolves once the
/// window exists and is cancelled if dropped.
pub fn open_app_window(cx: &mut App) -> Task<Result<(AnyWindowHandle, Entity<Shell>)>> {
    shell::open_shell_window(cx)
}

/// Run the native application. The assets and `gpui_kit::init` are set up before the window is
/// opened, as every foundation screen expects. It returns when the app quits.
pub(crate) fn run(
    options: live::Options,
    plan: Option<app::local_server::Plan>,
    updates: Option<std::sync::Arc<app::update::Updates>>,
    mut requests: UnboundedReceiver<app::instance::Request>,
) {
    let application = gpui_kit::application().with_assets(ui::Assets);
    // A click on the Dock icon of macOS.
    application.on_reopen(app::window::open);
    application.run(move |cx| {
        gpui_kit::init(cx);
        theme::load_fonts(cx);
        // What the system files the app's notifications under.
        cx.set_app_identity("com.sollbai.ortres.native", "Ortres Native");
        ortres_client::connection::trust_certificates(|| {
            rustls_native_certs::load_native_certs().certs
        });
        live::report_profiles(cx);
        live::Live::start(&options, cx);
        let drafts =
            live::Live::get(cx).and_then(|live| live.preferences().beside("composer-drafts.json"));
        if let Some(path) = drafts {
            screens::thread::composer::state::keep_drafts(path, cx);
        }
        teams::Teams::shared(cx);
        app::window::keep(cx);
        app::menu::start(cx);
        app::tray::start(cx);
        if let Some(updates) = updates {
            app::update_offer::follow(updates, cx);
        }
        // Also for a start without a window.
        shell::notifications::shared(cx);
        if !options.background {
            match &options.page {
                Some(page) => app::window::open_at(page.clone(), cx),
                None => app::window::open(cx),
            }
        } else if app::tray::is_shown(cx) {
            app::window::rest(cx);
        }
        app::update_offer::begin(plan, options.background, cx);
        cx.spawn(async move |cx| {
            while let Some(request) = requests.recv().await {
                cx.update(|cx| take(request, cx));
            }
        })
        .detach();
    });
}

/// What a later start of the app asks of this one.
fn take(request: app::instance::Request, cx: &mut App) {
    use app::instance::Request;
    match request {
        Request::Open => app::window::open(cx),
        Request::Stay => {}
        Request::Quit => cx.quit(),
        Request::Workspace(workspace) => app::activation::open(workspace, cx),
    }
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
