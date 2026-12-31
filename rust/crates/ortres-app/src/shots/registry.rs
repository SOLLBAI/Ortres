//! The screens the picture run knows about.
//!
//! Each screen issue adds one `ScreenShot` here. `build` creates the screen from the recorded
//! data in its own folder (never real accounts, names, secrets or paths). It is called once per
//! theme and width, and must not start network calls.

use gpui_kit::{AnyView, App, Window};
use ortres_app::theme::Theme;

/// A screen the picture run draws. `Copy` so the runner can pass it to a window closure.
#[derive(Clone, Copy)]
pub struct ScreenShot {
    /// The name in `<screen-id>-<theme>-<size>.png`, e.g. `settings.general`.
    pub id: &'static str,
    pub build: fn(&Theme, &mut Window, &mut App) -> AnyView,
}

/// Every screen to picture, in manifest order.
pub static SCREENSHOTS: &[ScreenShot] = &[
    ScreenShot {
        id: "shell",
        build: crate::foundation::shell,
    },
    ScreenShot {
        id: "controls",
        build: crate::foundation::controls,
    },
    ScreenShot {
        id: "markdown",
        build: crate::foundation::markdown,
    },
];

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
            assert!(find(screen.id).is_some());
        }
        assert!(find("shell").is_some());
        assert!(find("missing").is_none());
    }
}
