//! The kit's icons, and the few shapes it lacks.

use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::Icon;
use gpui_kit::*;

const SQUARE_FILLED: &str = "icons/square-filled.svg";
/// Lucide's `square` with the web's `fill-current`.
const SQUARE_FILLED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/></svg>"#;

const SNAP_SHOT: &str = "icons/snap-shot.svg";
/// The web's own shape for SnapShots.
const SNAP_SHOT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3H6a3 3 0 0 0-3 3v2M16 3h2a3 3 0 0 1 3 3v2M21 16v2a3 3 0 0 1-3 3h-2M8 21H6a3 3 0 0 1-3-3v-2"/><rect width="10" height="8" x="7" y="8" rx="2"/><circle cx="12" cy="12" r="1.5"/></svg>"#;

// The web's Lucide release has these two marks, the kit's later one dropped every brand.
const GITLAB: &str = "icons/gitlab.svg";
const GITLAB_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m22 13.29-3.33-10a.42.42 0 0 0-.14-.18.38.38 0 0 0-.22-.11.39.39 0 0 0-.23.07.42.42 0 0 0-.14.18l-2.26 6.67H8.32L6.1 3.26a.42.42 0 0 0-.1-.18.38.38 0 0 0-.26-.08.39.39 0 0 0-.23.07.42.42 0 0 0-.14.18L2 13.29a.74.74 0 0 0 .27.83L12 21l9.69-6.88a.71.71 0 0 0 .31-.83Z"/></svg>"#;

const SLACK: &str = "icons/slack.svg";
const SLACK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="3" height="8" x="13" y="2" rx="1.5"/><path d="M19 8.5V10h1.5A1.5 1.5 0 1 0 19 8.5"/><rect width="3" height="8" x="8" y="14" rx="1.5"/><path d="M5 15.5V14H3.5A1.5 1.5 0 1 0 5 15.5"/><rect width="8" height="3" x="14" y="13" rx="1.5"/><path d="M15.5 19H14v1.5a1.5 1.5 0 1 0 1.5-1.5"/><rect width="8" height="3" x="2" y="8" rx="1.5"/><path d="M8.5 5H10V3.5A1.5 1.5 0 1 0 8.5 5"/></svg>"#;

pub fn gitlab_icon() -> Icon {
    Icon::empty().path(GITLAB)
}

pub fn slack_icon() -> Icon {
    Icon::empty().path(SLACK)
}

pub fn snap_shot_icon() -> Icon {
    Icon::empty().path(SNAP_SHOT)
}

pub fn stop_icon() -> Icon {
    Icon::empty().path(SQUARE_FILLED)
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == SQUARE_FILLED {
            return Ok(Some(Cow::Borrowed(SQUARE_FILLED_SVG)));
        }
        if path == GITLAB {
            return Ok(Some(Cow::Borrowed(GITLAB_SVG)));
        }
        if path == SLACK {
            return Ok(Some(Cow::Borrowed(SLACK_SVG)));
        }
        if path == SNAP_SHOT {
            return Ok(Some(Cow::Borrowed(SNAP_SHOT_SVG)));
        }
        if let Some(mark) = super::brand::asset(path) {
            return Ok(Some(mark));
        }
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        AllAssets.list(path)
    }
}
