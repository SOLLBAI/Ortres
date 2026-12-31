//! The marks of providers and source control hosts, drawn from the web app's SVG paths.

use std::borrow::Cow;

use gpui_kit::*;

pub use super::brand_marks::MARKS;
use crate::theme::{Appearance, Theme};

/// One path of a mark and its colour.
pub struct Layer {
    /// Light and dark theme; `None` follows the text.
    pub color: Option<(u32, u32)>,
    pub even_odd: bool,
    pub transform: &'static str,
    pub d: &'static str,
}

pub struct Mark {
    /// A provider driver, a source control host or a tracker.
    pub id: &'static str,
    pub view_box: &'static str,
    pub layers: &'static [Layer],
}

/// Google's mark is a picture in the web app too.
const ANTIGRAVITY: &str = "antigravity";
const PICTURE: &str = "brands/antigravity.png";
const PICTURE_PNG: &[u8] = include_bytes!("antigravity.png");

fn mark(id: &str) -> Option<&'static Mark> {
    MARKS.iter().find(|mark| mark.id == id)
}

/// The mark of one brand, `None` for a name without one.
#[derive(IntoElement)]
pub struct BrandIcon {
    /// `None` is the picture.
    mark: Option<&'static Mark>,
    size: Pixels,
    color: Option<Hsla>,
}

impl BrandIcon {
    pub fn of(id: &str) -> Option<Self> {
        let mark = mark(id);
        (mark.is_some() || id == ANTIGRAVITY).then_some(Self {
            mark,
            size: px(16.),
            color: None,
        })
    }

    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// The colour of the parts that follow the text.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
}

impl RenderOnce for BrandIcon {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = Theme::installed(cx);
        let dark = theme.appearance == Appearance::Dark;
        let text = self.color.unwrap_or(theme.colors.foreground);
        let side = self.size;
        let base = div().relative().flex_none().size(side);
        let Some(mark) = self.mark else {
            return base.child(img(PICTURE).size(side));
        };
        base.children(mark.layers.iter().enumerate().map(|(at, layer)| {
            let color = layer.color.map_or(text, |(light, night)| {
                rgb(if dark { night } else { light }).into()
            });
            svg()
                .path(format!("brands/{}/{at}.svg", mark.id))
                .absolute()
                .top_0()
                .left_0()
                .size(side)
                .text_color(color)
        }))
    }
}

/// The file behind a `brands/…` path.
pub(super) fn asset(path: &str) -> Option<Cow<'static, [u8]>> {
    if path == PICTURE {
        return Some(Cow::Borrowed(PICTURE_PNG));
    }
    let (id, file) = path.strip_prefix("brands/")?.split_once('/')?;
    let mark = mark(id)?;
    let layer = mark
        .layers
        .get(file.strip_suffix(".svg")?.parse::<usize>().ok()?)?;
    Some(Cow::Owned(document(mark.view_box, layer)?.into_bytes()))
}

/// One layer as a picture of its own, on a square around the mark as the web centres it.
fn document(view_box: &str, layer: &Layer) -> Option<String> {
    let mut numbers = view_box.split_whitespace().map(str::parse::<f64>);
    let mut next = || numbers.next()?.ok();
    let (x, y, width, height) = (next()?, next()?, next()?, next()?);
    let side = width.max(height);
    let (x, y) = (x - (side - width) / 2.0, y - (side - height) / 2.0);
    let rule = if layer.even_odd { "evenodd" } else { "nonzero" };
    let transform = if layer.transform.is_empty() {
        String::new()
    } else {
        format!(r#" transform="{}""#, layer.transform)
    };
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{side}" height="{side}" viewBox="{x} {y} {side} {side}"><path fill="#000" fill-rule="{rule}"{transform} d="{}"/></svg>"##,
        layer.d
    ))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn every_layer_is_a_picture() {
        let mut ids = std::collections::BTreeSet::new();
        for mark in MARKS {
            assert!(ids.insert(mark.id), "{} twice", mark.id);
            for at in 0..mark.layers.len() {
                let path = format!("brands/{}/{at}.svg", mark.id);
                assert!(asset(&path).is_some(), "{path}");
            }
        }
        assert!(asset(PICTURE).is_some());
        assert!(asset("brands/unknown/0.svg").is_none());
    }
}
