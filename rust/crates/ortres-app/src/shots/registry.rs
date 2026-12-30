//! The screens the picture run knows about.
//!
//! Each later screen issue adds one `ScreenShot` here with:
//! - `id`: the name in `<screen-id>-<theme>-<size>.png`, e.g. `settings.general`;
//! - `data_dir`: its own folder under `src/shots/`, holding that screen's recorded data (never
//!   real accounts, names, secrets or paths);
//! - `build`: creates the screen's view from recorded data in `data_dir` for the current window.
//!
//! `build` is called once per theme and width; screens must not depend on global state or start
//! network calls. The shell (rail/title bar) belongs to the screen builder once F5 lands; until
//! then the placeholder stands in for it.

use gpui_kit::{AnyView, App, Window};

/// A screen the picture run draws. `Copy` so the runner can pass it to a window closure.
#[derive(Clone, Copy)]
pub struct ScreenShot {
    pub id: &'static str,
    pub data_dir: &'static str,
    pub build: fn(&mut Window, &mut App) -> AnyView,
}

/// Every screen to picture, in manifest order.
pub static SCREENSHOTS: &[ScreenShot] = &[crate::placeholder::SCREENSHOT];

/// Look a screen up by its id, for the Windows child process and the tests.
pub fn find(id: &str) -> Option<&'static ScreenShot> {
    SCREENSHOTS.iter().find(|screen| screen.id == id)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn screen_ids_are_unique_and_findable() {
        let mut ids: Vec<&str> = SCREENSHOTS.iter().map(|screen| screen.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), SCREENSHOTS.len());
        for screen in SCREENSHOTS {
            assert!(!screen.id.is_empty());
            assert!(!screen.data_dir.is_empty());
            assert!(find(screen.id).is_some());
        }
        assert!(find("placeholder").is_some());
        assert!(find("missing").is_none());
    }
}
