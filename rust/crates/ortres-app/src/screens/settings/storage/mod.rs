//! Settings → Storage / Maintenance (S18, #4182), following `MaintenanceSettingsPanel` with
//! `StorageSettings.tsx` and `DatabaseStorageNotice.tsx`. The worktree location and the rules that
//! delete worktrees are on the web's Worktrees page, which this app has no page for.
//! The running app reads the server; recorded data is for tests and pictures.

mod model;
pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;

pub use model::{
    CleanupCounts, CleanupEntry, CleanupReport, CleanupState, DatabaseNotice, LoadState,
    StorageModel, WorktreeRules,
};
pub use strings as copy;
pub use view::StorageScreen;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: StorageModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<StorageScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| StorageScreen::new(theme, model, on_mutation))
    })
}

pub const SCREEN_ID: &str = "S18";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        StorageScreen::connected(cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
