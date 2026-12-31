//! The kit's icons, and the few shapes it lacks.

use std::borrow::Cow;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::Icon;
use gpui_kit::*;

const SQUARE_FILLED: &str = "icons/square-filled.svg";
/// Lucide's `square` with the web's `fill-current`.
const SQUARE_FILLED_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect width="18" height="18" x="3" y="3" rx="2"/></svg>"#;

pub fn stop_icon() -> Icon {
    Icon::empty().path(SQUARE_FILLED)
}

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == SQUARE_FILLED {
            return Ok(Some(Cow::Borrowed(SQUARE_FILLED_SVG)));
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
