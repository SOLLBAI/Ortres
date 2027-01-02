//! The tray icon and its menu. While it shows, closing the window leaves the app running, with
//! its connection and its server, and the icon or a second start opens a window again.
//!
//! `tray-icon` would need GTK on Linux, so there `linux` speaks to the desktop's tray itself.

#[cfg(any(windows, target_os = "macos"))]
mod icon;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod icon;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
#[path = "no_icon.rs"]
mod icon;
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod sni;

use gpui_kit::*;
use icon::TrayIcon;

use super::update_offer::Label;
use tokio::sync::mpsc::unbounded_channel;

// The words of the desktop app's tray menu.
const OPEN_LABEL: &str = "Open Ortres";
const QUIT_LABEL: &str = "Quit Ortres";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(windows, target_os = "macos", target_os = "linux")),
    allow(dead_code)
)]
pub enum TrayCommand {
    Open,
    /// The entry of the menu about a new version.
    Update,
    Quit,
    /// The desktop's tray went, and with it the icon. Only Linux tells.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Lost,
}

struct Tray(TrayIcon);

impl Global for Tray {}

/// Shows the icon. Only on the main thread, once the app runs.
pub fn start(cx: &mut App) {
    let (sender, mut commands) = unbounded_channel();
    match TrayIcon::create(OPEN_LABEL, QUIT_LABEL, move |command| {
        let _ = sender.send(command);
    }) {
        Ok(icon) => cx.set_global(Tray(icon)),
        Err(error) => {
            if cfg!(any(windows, target_os = "macos", target_os = "linux")) {
                eprintln!("Failed to show the tray icon: {error}");
            }
            return;
        }
    }
    // Before the server stops, which takes a while: from here on the icon must not be clickable.
    cx.on_app_quit(|cx| {
        if cx.has_global::<Tray>() {
            cx.remove_global::<Tray>();
        }
        async {}
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Some(command) = commands.recv().await {
            cx.update(|cx| take(command, cx));
        }
    })
    .detach();
}

fn take(command: TrayCommand, cx: &mut App) {
    match command {
        TrayCommand::Open => super::window::open(cx),
        TrayCommand::Update => super::update_offer::click(cx),
        TrayCommand::Quit => super::quit::request(cx),
        // Nothing else could bring a closed window back.
        TrayCommand::Lost => {
            if cx.windows().is_empty() {
                super::window::open(cx);
            }
        }
    }
}

/// The entry about a new version is in the menu only while there is something to say.
pub fn set_update(label: Option<Label>, cx: &mut App) {
    if let Some(tray) = cx.try_global::<Tray>() {
        tray.0.set_update(label.as_ref());
    }
}

/// Whether the user can see the icon.
pub fn is_shown(cx: &App) -> bool {
    cx.try_global::<Tray>()
        .is_some_and(|tray| tray.0.is_shown())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[gpui_kit::test]
    fn a_vanished_icon_brings_the_closed_window_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        for _ in 0..2 {
            cx.update(|cx| take(TrayCommand::Lost, cx));
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        }
    }
}
