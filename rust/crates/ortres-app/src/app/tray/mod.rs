//! The tray icon and its menu. While it shows, closing the window leaves the app running, with
//! its connection and its server, and the icon or a second start opens a window again.
//!
//! Linux has no icon, because `tray-icon` would need GTK there, so closing the window quits.

#[cfg(any(windows, target_os = "macos"))]
mod icon;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "no_icon.rs"]
mod icon;

use gpui_kit::*;
use icon::TrayIcon;

use super::update_offer::Label;
use tokio::sync::mpsc::unbounded_channel;

// The words of the desktop app's tray menu.
const OPEN_LABEL: &str = "Open Ortres";
const QUIT_LABEL: &str = "Quit Ortres";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub enum TrayCommand {
    Open,
    /// The entry of the menu about a new version.
    Update,
    Quit,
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
            if cfg!(any(windows, target_os = "macos")) {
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
            cx.update(|cx| match command {
                TrayCommand::Open => super::window::open(cx),
                TrayCommand::Update => super::update_offer::click(cx),
                TrayCommand::Quit => super::quit::request(cx),
            });
        }
    })
    .detach();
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
