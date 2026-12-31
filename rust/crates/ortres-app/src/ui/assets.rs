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
