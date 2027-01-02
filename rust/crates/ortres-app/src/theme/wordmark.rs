//! The "ORTRES" wordmark above the box of a new thread, from `ortresWordmarkSvg`.

mod splash;

pub(crate) use splash::Splash;

use std::sync::{Arc, LazyLock};

use gpui_kit::*;

use super::{Appearance, Theme};

const SILVER: &str = "M36 10H114A26 26 0 0 1 140 36V64A26 26 0 0 1 114 90H36A26 26 0 0 1 10 64V36A26 26 0 0 1 36 10Z M190 110V10H288A22 22 0 0 1 310 32V34A22 22 0 0 1 288 56H190M256 56L318 110 M415 10V110 M520 110V10H618A22 22 0 0 1 640 32V34A22 22 0 0 1 618 56H520M586 56L648 110 M810 10H690V90H810 M980 10H870A20 20 0 0 0 850 30A20 20 0 0 0 870 50H950A20 20 0 0 1 970 70A20 20 0 0 1 950 90H840";
const ACCENT: &str = "M350 10H480 M700 50H792";
/// The drawing with the room for its glow.
const SIZE: (f32, f32) = (1028., 148.);

/// `ORTRES_WORDMARK_TONES`
struct Tone {
    silver: &'static [(&'static str, &'static str)],
    accent: &'static [(&'static str, &'static str)],
    bevel: &'static str,
    slit: &'static str,
    glow: f32,
}

const CHROME: Tone = Tone {
    silver: &[
        ("0", "#ffffff"),
        ("0.36", "#e6e8ef"),
        ("0.5", "#9da2ae"),
        ("0.58", "#cfd2db"),
        ("1", "#f5f6f9"),
    ],
    accent: &[
        ("0", "#c9b5ff"),
        ("0.45", "#8d60ff"),
        ("0.6", "#6c3cf0"),
        ("1", "#ab8dff"),
    ],
    bevel: "#555866",
    slit: "#2a2b33",
    glow: 0.55,
};

const GRAPHITE: Tone = Tone {
    silver: &[
        ("0", "#5a5e6a"),
        ("0.4", "#3a3d47"),
        ("0.52", "#1d1f26"),
        ("0.6", "#3b3e48"),
        ("1", "#5d616d"),
    ],
    accent: &[("0", "#8f6bff"), ("0.5", "#6a3df0"), ("1", "#8a66ff")],
    bevel: "#9a9daa",
    slit: "#e8e9ee",
    glow: 0.25,
};

static DARK: LazyLock<Arc<Image>> = LazyLock::new(|| draw(&CHROME));
static LIGHT: LazyLock<Arc<Image>> = LazyLock::new(|| draw(&GRAPHITE));

fn draw(tone: &Tone) -> Arc<Image> {
    draw_with_shine(tone, None)
}

fn draw_with_shine(tone: &Tone, center: Option<f32>) -> Arc<Image> {
    let gradient = |id: &str, stops: &[(&str, &str)]| {
        let stops = stops
            .iter()
            .map(|(at, color)| format!(r#"<stop offset="{at}" stop-color="{color}"/>"#));
        let stops: String = stops.collect();
        format!(
            r#"<linearGradient id="{id}" x1="0" y1="0" x2="0" y2="100" gradientUnits="userSpaceOnUse">{stops}</linearGradient>"#
        )
    };
    let (silver, accent) = (gradient("s", tone.silver), gradient("a", tone.accent));
    let (bevel, slit, glow) = (tone.bevel, tone.slit, tone.glow);
    let (width, height) = SIZE;
    let (shine_gradient, shine) = center.map_or_else(
        || (String::new(), String::new()),
        |x| {
            let start = x - 125.;
            let end = x + 125.;
            (
                format!(r##"<linearGradient id="shine" x1="{start}" y1="0" x2="{end}" y2="0" gradientUnits="userSpaceOnUse"><stop offset="0" stop-color="#bf9bff" stop-opacity="0"/><stop offset=".28" stop-color="#bf9bff" stop-opacity=".36"/><stop offset=".5" stop-color="#fff" stop-opacity=".95"/><stop offset=".72" stop-color="#bf9bff" stop-opacity=".36"/><stop offset="1" stop-color="#bf9bff" stop-opacity="0"/></linearGradient>"##),
                format!(r#"<path d="{SILVER} {ACCENT}" stroke="url(#shine)" stroke-width="20"/>"#),
            )
        },
    );
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="-24 -24 {width} {height}"><defs>{silver}{accent}{shine_gradient}<clipPath id="c"><rect x="-10" y="0" width="1000" height="100"/></clipPath><clipPath id="b"><rect x="-10" y="-1.5" width="1000" height="103"/></clipPath><filter id="g" x="-10%" y="-60%" width="120%" height="220%"><feGaussianBlur stdDeviation="9"/></filter></defs><g filter="url(#g)"><path d="{SILVER} {ACCENT}" fill="none" stroke="#8b5cf6" stroke-opacity="{glow}" stroke-width="26" clip-path="url(#c)"/></g><path d="{SILVER} {ACCENT}" fill="none" clip-path="url(#b)" stroke="{bevel}" stroke-width="23"/><g clip-path="url(#c)" fill="none"><path d="{SILVER}" stroke="url(#s)" stroke-width="20"/><path d="{ACCENT}" stroke="url(#a)" stroke-width="20"/>{shine}<path d="M415 24V100" stroke="{slit}" stroke-width="2.2"/></g></svg>"##
    );
    Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
}

static DARK_FLAT: LazyLock<Arc<Image>> = LazyLock::new(|| draw(&Tone { glow: 0., ..CHROME }));
static LIGHT_FLAT: LazyLock<Arc<Image>> = LazyLock::new(|| {
    draw(&Tone {
        glow: 0.,
        ..GRAPHITE
    })
});

const MARK_SVG: &str = include_str!("../../assets/ortres-mark.svg");

/// The mark of the sidebar's head, from `assets/brand/ortres-mark.svg`.
static MARK: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        MARK_SVG.as_bytes().to_vec(),
    ))
});

pub fn mark() -> Img {
    img(Arc::clone(&MARK))
}

/// The wordmark without its glow, 20 px high, as beside the mark in the sidebar.
pub fn small_wordmark(cx: &App) -> Img {
    let image = match Theme::installed(cx).appearance {
        Appearance::Light => &LIGHT_FLAT,
        Appearance::Dark => &DARK_FLAT,
    };
    img(Arc::clone(image)).h_5().w(px(20. * SIZE.0 / SIZE.1))
}

pub fn wordmark(cx: &App) -> Img {
    let image = match Theme::installed(cx).appearance {
        Appearance::Light => &LIGHT,
        Appearance::Dark => &DARK,
    };
    wordmark_size(img(Arc::clone(image)))
}

fn wordmark_size(image: Img) -> Img {
    image
        .w(relative(0.88))
        .max_w(px(640.))
        .aspect_ratio(SIZE.0 / SIZE.1)
}
