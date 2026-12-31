//! The colour rules of `themePalette.ts`: what a theme file may say, and the shades the web app
//! works out from a colour somebody picked.

use gpui_kit::{Hsla, Rgba};

/// Red, green and blue from 0 to 255.
pub type Rgb = [f64; 3];

pub const WHITE: Rgb = [255., 255., 255.];
pub const BLACK: Rgb = [0., 0., 0.];
const LIGHT_FOREGROUND: Rgb = [255., 250., 255.];
const DARK_FOREGROUND: Rgb = [36., 21., 35.];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Oklch {
    pub l: f64,
    pub c: f64,
    pub h: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub color: Oklch,
    pub alpha: f64,
}

fn to_linear(channel: f64) -> f64 {
    let c = channel / 255.;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn from_linear(channel: f64) -> f64 {
    let c = if channel <= 0.0031308 {
        channel * 12.92
    } else {
        1.055 * channel.powf(1. / 2.4) - 0.055
    };
    (c.clamp(0., 1.) * 255.).round()
}

fn from_oklab(l: f64, a: f64, b: f64) -> Oklch {
    Oklch {
        l,
        c: a.hypot(b),
        h: b.atan2(a).to_degrees(),
    }
}

pub fn to_oklch(color: Rgb) -> Oklch {
    let [r, g, b] = color.map(to_linear);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    from_oklab(
        0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
    )
}

fn linear_channels(Oklch { l, c, h }: Oklch) -> [f64; 3] {
    let (sin, cos) = h.to_radians().sin_cos();
    let (a, b) = (c * cos, c * sin);
    let x = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let y = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let z = (l - 0.0894841775 * a - 1.291485548 * b).powi(3);
    [
        4.0767416621 * x - 3.3077115913 * y + 0.2309699292 * z,
        -1.2684380046 * x + 2.6097574011 * y - 0.3413193965 * z,
        -0.0041960863 * x - 0.7034186147 * y + 1.707614701 * z,
    ]
}

/// The most colourful shade of the same lightness and hue a screen can show.
fn in_gamut(color: Oklch) -> Oklch {
    let fits = |c: f64| {
        linear_channels(Oklch { c, ..color })
            .iter()
            .all(|channel| (-0.0001..=1.0001).contains(channel))
    };
    if fits(color.c) {
        return color;
    }
    let (mut low, mut high) = (0., color.c);
    while high - low > 0.000001 {
        let mid = (low + high) / 2.;
        if fits(mid) {
            low = mid;
        } else {
            high = mid;
        }
    }
    Oklch { c: low, ..color }
}

pub fn to_rgb(color: Oklch) -> Rgb {
    linear_channels(in_gamut(color)).map(from_linear)
}

/// `themeOklchToThemeColor`
pub fn css_in_gamut(color: Oklch) -> String {
    css(in_gamut(color), 1.)
}

fn number(value: f64, digits: usize) -> String {
    let text = format!("{value:.digits$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    if text == "-0" { "0" } else { text }.to_owned()
}

/// `formatOklchThemeColor`
pub fn css(color: Oklch, alpha: f64) -> String {
    let hue = if color.c < 0.0000005 {
        0.
    } else {
        color.h.rem_euclid(360.)
    };
    let body = format!(
        "{} {} {}",
        number(color.l, 6),
        number(color.c, 6),
        number(hue, 3)
    );
    if alpha < 1. {
        format!("oklch({body} / {})", number(alpha, 4))
    } else {
        format!("oklch({body})")
    }
}

pub fn css_of(color: Rgb) -> String {
    css(to_oklch(color), 1.)
}

fn hex_color(digits: &str) -> Option<(Rgb, f64)> {
    if !digits.is_ascii() {
        return None;
    }
    let channels: Vec<f64> = match digits.len() {
        3 | 4 => digits
            .chars()
            .map(|digit| digit.to_digit(16).map(|value| f64::from(value * 17)))
            .collect::<Option<_>>()?,
        6 | 8 => (0..digits.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(digits.get(at..at + 2)?, 16).ok())
            .map(|value| value.map(f64::from))
            .collect::<Option<_>>()?,
        _ => return None,
    };
    let alpha = channels.get(3).map_or(1., |alpha| alpha / 255.);
    Some(([channels[0], channels[1], channels[2]], alpha))
}

/// A number, or a share of `whole`; `none` counts as zero.
fn component(text: &str, whole: f64) -> Option<f64> {
    if text == "none" {
        return Some(0.);
    }
    let value = match text.strip_suffix('%') {
        Some(share) => share.parse::<f64>().ok()? / 100. * whole,
        None => text.parse::<f64>().ok()?,
    };
    value.is_finite().then_some(value)
}

fn angle(text: &str) -> Option<f64> {
    component(text.strip_suffix("deg").unwrap_or(text), 360.)
}

fn from_hsl(h: f64, s: f64, l: f64) -> Rgb {
    let chroma = s * l.min(1. - l);
    [0., 8., 4.].map(|n| {
        let k = (n + h.rem_euclid(360.) / 30.) % 12.;
        (l - chroma * (k - 3.).min(9. - k).clamp(-1., 1.)) * 255.
    })
}

/// A literal CSS colour: hex, `rgb()`, `hsl()`, `oklab()` or `oklch()`.
pub fn parse(value: &str) -> Option<Color> {
    let value = value.trim().to_ascii_lowercase();
    let (color, alpha) = if let Some(digits) = value.strip_prefix('#') {
        let (rgb, alpha) = hex_color(digits)?;
        (to_oklch(rgb), alpha)
    } else {
        let (name, rest) = value.strip_suffix(')')?.split_once('(')?;
        let (body, alpha) = match rest.split_once('/') {
            Some((body, alpha)) => (body, Some(alpha.trim())),
            None => (rest, None),
        };
        let mut parts: Vec<&str> = body
            .split([',', ' '])
            .filter(|part| !part.is_empty())
            .collect();
        let alpha = alpha.or_else(|| (parts.len() == 4).then(|| parts.remove(3)));
        let [first, second, third] = parts.as_slice() else {
            return None;
        };
        let color = match name {
            "rgb" | "rgba" => to_oklch([
                component(first, 255.)?,
                component(second, 255.)?,
                component(third, 255.)?,
            ]),
            "hsl" | "hsla" => to_oklch(from_hsl(
                angle(first)?,
                component(second.trim_end_matches('%'), 1.)? / 100.,
                component(third.trim_end_matches('%'), 1.)? / 100.,
            )),
            "oklab" => from_oklab(
                component(first, 1.)?,
                component(second, 0.4)?,
                component(third, 0.4)?,
            ),
            "oklch" => Oklch {
                l: component(first, 1.)?,
                c: component(second, 0.4)?,
                h: angle(third)?,
            },
            _ => return None,
        };
        (color, alpha.map_or(Some(1.), |alpha| component(alpha, 1.))?)
    };
    Some(Color {
        color: Oklch {
            l: color.l.clamp(0., 1.),
            c: color.c.max(0.),
            h: color.h,
        },
        alpha: alpha.clamp(0., 1.),
    })
}

/// `toCanonicalThemeColor`
pub fn canonical(value: &str) -> Option<String> {
    parse(value).map(|color| css(color.color, color.alpha))
}

pub fn hex(color: Rgb) -> String {
    let [r, g, b] = color.map(|channel| channel.round().clamp(0., 255.) as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// `themeColorToHex`
pub fn to_hex(value: &str) -> Option<String> {
    let color = parse(value)?;
    let opaque = hex(to_rgb(color.color));
    if color.alpha >= 1. {
        return Some(opaque);
    }
    Some(format!(
        "{opaque}{:02x}",
        (color.alpha * 255.).round() as u8
    ))
}

pub fn rgb_or(value: &str, fallback: Rgb) -> Rgb {
    parse(value).map_or(fallback, |color| to_rgb(color.color))
}

pub fn paint(value: &str) -> Option<Hsla> {
    let color = parse(value)?;
    let [r, g, b] = to_rgb(color.color).map(|channel| (channel / 255.) as f32);
    let a = color.alpha as f32;
    Some(Rgba { r, g, b, a }.into())
}

pub fn from_paint(color: Hsla) -> String {
    let Rgba { r, g, b, a } = color.into();
    let rgb = [r, g, b].map(|channel| f64::from(channel) * 255.);
    css(to_oklch(rgb), f64::from(a))
}

pub fn mix(base: Rgb, over: Rgb, amount: f64) -> Rgb {
    std::array::from_fn(|at| base[at] + (over[at] - base[at]) * amount)
}

pub fn luminance(color: Rgb) -> f64 {
    let [r, g, b] = color.map(|channel| {
        let ratio = channel / 255.;
        if ratio <= 0.03928 {
            ratio / 12.92
        } else {
            ((ratio + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Below this luminance white text reads better than black.
pub fn is_dark(color: Rgb) -> bool {
    luminance(color) < 0.179
}

pub fn contrast(first: Rgb, second: Rgb) -> f64 {
    let (a, b) = (luminance(first), luminance(second));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `solveOklchLightness` for one surface: the nearest lightness that reads on it.
pub fn readable_shade(base: Oklch, on: Rgb, least: f64, lighter: bool) -> Oklch {
    let reads = |l: f64| contrast(to_rgb(Oklch { l, ..base }), on) >= least;
    if reads(base.l) {
        return base;
    }
    let (mut low, mut high) = if lighter { (base.l, 1.) } else { (0., base.l) };
    for _ in 0..18 {
        let mid = (low + high) / 2.;
        if reads(mid) == lighter {
            high = mid;
        } else {
            low = mid;
        }
    }
    Oklch {
        l: if lighter { high } else { low },
        ..base
    }
}

/// `readableThemeColorOn`
pub fn readable_on(value: &str, surface: &str, least: f64) -> String {
    let (Some(color), Some(surface)) = (parse(value), parse(surface)) else {
        return value.to_owned();
    };
    let surface = to_rgb(surface.color);
    if contrast(to_rgb(color.color), surface) >= least {
        return value.to_owned();
    }
    hex(to_rgb(readable_shade(
        color.color,
        surface,
        least,
        is_dark(surface),
    )))
}

/// `readableThemeForeground`
pub fn foreground_on(background: Rgb) -> Rgb {
    let light = contrast(background, LIGHT_FOREGROUND);
    let dark = contrast(background, DARK_FOREGROUND);
    if light.max(dark) >= 4.5 {
        if light >= dark {
            LIGHT_FOREGROUND
        } else {
            DARK_FOREGROUND
        }
    } else if contrast(background, WHITE) >= contrast(background, BLACK) {
        WHITE
    } else {
        BLACK
    }
}

/// Whether [`foreground_on`] chose light text.
pub fn is_light_foreground(color: Rgb) -> bool {
    color == LIGHT_FOREGROUND || color == WHITE
}

/// `readableThemeText`: `foreground` softened as far as it still reads.
pub fn soft_text(background: Rgb, foreground: Rgb, least: f64) -> Rgb {
    if contrast(background, background) >= least {
        return background;
    }
    let (mut readable, mut low, mut high) = (foreground, 0., 1.);
    for _ in 0..12 {
        let amount = (low + high) / 2.;
        let candidate = mix(foreground, background, amount);
        if contrast(candidate, background) >= least {
            readable = candidate;
            low = amount;
        } else {
            high = amount;
        }
    }
    readable
}

/// `standardMutedThemeText`
pub fn muted_text(background: Rgb, foreground: Rgb) -> Rgb {
    let least = if is_dark(background) { 5.082 } else { 4.705 };
    soft_text(background, foreground, least)
}
