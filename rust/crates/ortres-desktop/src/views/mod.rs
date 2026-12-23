//! The screens inside the window. A view keeps only its own interface state, reads the server
//! through [`ViewContext`] and returns what the user asked for as an [`Action`]; `app.rs` acts
//! on it, so no view reaches into another.
//!
//! Views draw every frame, so they must not block, parse or sort data that did not change.

pub mod changes;
mod clock;
pub mod composer;
pub mod palette;
mod requests;
pub mod settings;
pub mod sidebar;
pub mod timeline;

use eframe::egui::Color32;

use crate::i18n::I18n;
use crate::server::Server;
use crate::unported::Screen;
use crate::window_shell::ThemeTokens;
use changes::Selection;
use settings::ClientSettings;

pub struct ViewContext<'a> {
    /// `None` when no server was given.
    pub server: Option<&'a Server>,
    pub i18n: &'a I18n,
    pub tokens: &'a ThemeTokens,
    /// What the content area shows.
    pub screen: &'a Screen,
    /// This device's preferences.
    pub preferences: &'a ClientSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Shows a screen in the content area, or in the browser when it has no native view.
    Open(Screen),
    TogglePalette,
    ToggleTheme,
    ToggleRightPanel,
    /// Shows what the open thread or one of its turns changed, in place of the conversation.
    ShowChanges(Selection),
    /// Closes that view, or opens it for the whole thread.
    ToggleChanges,
    /// Changes and saves one of this device's preferences.
    SetPreference {
        key: String,
        value: serde_json::Value,
    },
}

pub fn color(hex: &str) -> Color32 {
    Color32::from_hex(hex).unwrap_or(Color32::PLACEHOLDER)
}
