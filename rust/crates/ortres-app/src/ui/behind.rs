//! The page behind a dialog, blurred as the web's `backdrop-filter: blur(4px)` has it.
//!
//! The engine cannot blur what lies under an element. So the window is photographed once, while
//! the dialog is drawn for the first time and the screen still shows the page without it. The
//! page stands still behind the dialog; nothing is blurred again. Only Windows gives the picture:
//! elsewhere the page is shaded and stays sharp.

use std::sync::Arc;

use gpui_kit::*;

use super::dialog::fade_backdrop;

/// The web's radius, in pixels of the page.
#[cfg(windows)]
const BLUR: f32 = 4.;
/// So many pixels of the window, each way, become one of the picture that is kept.
const SHRINK: usize = 4;

/// A small blurred picture: rows from the top, each pixel blue, green and red.
pub struct Soft {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

struct Behind(Option<Arc<RenderImage>>);

/// Shades the whole area it lies in and blurs the page under it, fading in. `id` tells it apart
/// from others of the window. `left_out` at the right end of the top stays as it is.
pub(crate) fn veil(
    id: impl Into<SharedString>,
    shade: Hsla,
    left_out: Size<Pixels>,
) -> impl IntoElement {
    let id = id.into();
    let fade = SharedString::from(format!("{id}-in"));
    let cover = canvas(
        move |_, window, cx| {
            let held = window.use_keyed_state(id, cx, |window, cx| {
                cx.on_release(|this: &mut Behind, cx| {
                    if let Some(image) = this.0.take() {
                        cx.drop_image(image, None);
                    }
                })
                .detach();
                Behind(soft_page(window).and_then(|soft| image_of(&framed(&soft), cx)))
            });
            held.read(cx).0.clone()
        },
        move |bounds, image, window, _| {
            let page = Bounds::new(Point::default(), window.viewport_size());
            let page = image
                .as_ref()
                .map_or(page, |image| around(page, image.size(0)));
            for part in parts(bounds, left_out) {
                if let Some(image) = &image {
                    // Without it the shade alone covers the page.
                    let _ = window.paint_image(
                        part,
                        page,
                        Corners::default(),
                        Arc::clone(image),
                        0,
                        false,
                    );
                }
                window.paint_quad(fill(part, shade));
            }
        },
    );
    fade_backdrop(cover.absolute().inset_0(), fade)
}

fn parts(bounds: Bounds<Pixels>, left_out: Size<Pixels>) -> Vec<Bounds<Pixels>> {
    if left_out.width <= px(0.) || left_out.height <= px(0.) {
        return vec![bounds];
    }
    let top = size(bounds.size.width - left_out.width, left_out.height);
    let rest = size(bounds.size.width, bounds.size.height - left_out.height);
    let under = point(bounds.origin.x, bounds.origin.y + left_out.height);
    vec![Bounds::new(bounds.origin, top), Bounds::new(under, rest)]
}

/// The picture with its edge repeated once around it: the engine fades the outermost pixels out.
fn framed(soft: &Soft) -> Soft {
    let (width, height) = (soft.width + 2, soft.height + 2);
    let mut pixels = Vec::with_capacity(width * height * 3);
    for row in 0..height {
        let row = row.saturating_sub(1).min(soft.height - 1);
        for column in 0..width {
            let column = column.saturating_sub(1).min(soft.width - 1);
            let at = (row * soft.width + column) * 3;
            pixels.extend_from_slice(&soft.pixels[at..at + 3]);
        }
    }
    Soft {
        width,
        height,
        pixels,
    }
}

/// Where a framed picture of `image` pixels goes, so that its frame lies outside of `page`.
fn around(page: Bounds<Pixels>, image: Size<DevicePixels>) -> Bounds<Pixels> {
    let across = page.size.width / (image.width.0 - 2).max(1) as f32;
    let down = page.size.height / (image.height.0 - 2).max(1) as f32;
    Bounds::new(
        point(page.origin.x - across, page.origin.y - down),
        size(page.size.width + across * 2., page.size.height + down * 2.),
    )
}

/// What `window` shows now, small and blurred.
#[cfg(windows)]
pub fn soft_page(window: &Window) -> Option<Soft> {
    // The picture is of the window with the keyboard; another one must not show its content.
    if !window.is_window_active() {
        return None;
    }
    let picture = ortres_winfd::active_window_picture()?;
    let small = shrink(&picture.pixels, picture.width, picture.height);
    Some(blur(small, BLUR * window.scale_factor() / SHRINK as f32))
}

#[cfg(not(windows))]
pub fn soft_page(_: &Window) -> Option<Soft> {
    None
}

/// The mean of each square of `SHRINK` pixels. `pixels` has four bytes for each.
#[cfg_attr(not(windows), allow(dead_code))]
fn shrink(pixels: &[u8], width: usize, height: usize) -> Soft {
    let (small_width, small_height) = (width.div_ceil(SHRINK), height.div_ceil(SHRINK));
    let mut small = Vec::with_capacity(small_width * small_height * 3);
    for rows in pixels.chunks(width * 4 * SHRINK) {
        let mut sums = vec![[0_u32; 4]; small_width];
        for row in rows.chunks_exact(width * 4) {
            for (sum, square) in sums.iter_mut().zip(row.chunks(SHRINK * 4)) {
                for pixel in square.as_chunks::<4>().0 {
                    for (total, value) in sum.iter_mut().zip([pixel[0], pixel[1], pixel[2], 1]) {
                        *total += u32::from(value);
                    }
                }
            }
        }
        for [blue, green, red, count] in sums {
            let mean = |total: u32| u8::try_from(total / count.max(1)).unwrap_or(u8::MAX);
            small.extend([mean(blue), mean(green), mean(red)]);
        }
    }
    Soft {
        width: small_width,
        height: small_height,
        pixels: small,
    }
}

/// A Gaussian blur, along the rows and then along the columns. The edge goes on outside.
#[cfg_attr(not(windows), allow(dead_code))]
fn blur(soft: Soft, sigma: f32) -> Soft {
    let reach = (sigma * 3.).ceil().max(1.) as usize;
    let weights: Vec<f32> = (0..=reach)
        .map(|at| (-((at * at) as f32) / (2. * sigma * sigma)).exp())
        .collect();
    let total = weights[0] + 2. * weights[1..].iter().sum::<f32>();
    let Soft {
        width,
        height,
        pixels,
    } = soft;
    let along = |from: &[u8], length: usize, step: usize, start: usize, to: &mut [u8]| {
        for at in 0..length {
            for channel in 0..3 {
                let value = |at: usize| f32::from(from[(start + at * step) * 3 + channel]);
                let mut sum = value(at) * weights[0];
                for (away, weight) in weights.iter().enumerate().skip(1) {
                    let (before, after) = (at.saturating_sub(away), (at + away).min(length - 1));
                    sum += (value(before) + value(after)) * weight;
                }
                to[(start + at * step) * 3 + channel] = (sum / total).round() as u8;
            }
        }
    };
    let mut rows = vec![0; pixels.len()];
    for row in 0..height {
        along(&pixels, width, 1, row * width, &mut rows);
    }
    let mut whole = vec![0; pixels.len()];
    for column in 0..width {
        along(&rows, height, width, column, &mut whole);
    }
    Soft {
        width,
        height,
        pixels: whole,
    }
}

fn image_of(soft: &Soft, cx: &App) -> Option<Arc<RenderImage>> {
    Image::from_bytes(ImageFormat::Bmp, bitmap(soft)?)
        .to_image_data(cx.svg_renderer())
        .ok()
}

/// The picture as a BMP file, the plainest that the engine reads.
fn bitmap(soft: &Soft) -> Option<Vec<u8>> {
    const HEADERS: u32 = 54;
    // Each row fills whole groups of four bytes.
    let padding = (4 - soft.width * 3 % 4) % 4;
    let length = u32::try_from((soft.width * 3 + padding) * soft.height).ok()?;
    let mut file = Vec::with_capacity(length as usize + HEADERS as usize);
    file.extend(b"BM");
    for value in [HEADERS + length, 0, HEADERS, 40] {
        file.extend(value.to_le_bytes());
    }
    file.extend(i32::try_from(soft.width).ok()?.to_le_bytes());
    file.extend(i32::try_from(soft.height).ok()?.to_le_bytes());
    // One plane of 24 bits.
    file.extend([1, 0, 24, 0]);
    for value in [0, length, 0, 0, 0, 0] {
        file.extend(u32::to_le_bytes(value));
    }
    // The file starts with the bottom row.
    for row in soft.pixels.chunks_exact((soft.width * 3).max(1)).rev() {
        file.extend_from_slice(row);
        file.extend(std::iter::repeat_n(0, padding));
    }
    Some(file)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    /// Black on the left and white on the right, seven wide and five high.
    fn halves() -> Vec<u8> {
        let row = (0..28).map(|at| if at < 16 { 0 } else { 255 });
        let row: Vec<u8> = row.collect();
        row.repeat(5)
    }

    #[test]
    fn squares_at_the_edge_count_only_their_own_pixels() {
        let small = shrink(&halves(), 7, 5);
        assert_eq!((small.width, small.height), (2, 2));
        assert_eq!(small.pixels, [0, 0, 0, 255, 255, 255].repeat(2));
    }

    #[test]
    fn a_blur_softens_an_edge_and_keeps_a_plain_page() {
        let plain = Soft {
            width: 9,
            height: 4,
            pixels: [10, 120, 240].repeat(36),
        };
        assert_eq!(blur(plain, 1.).pixels, [10, 120, 240].repeat(36));

        let mut row = vec![0; 15];
        row.extend([255; 15]);
        let edge = Soft {
            width: 10,
            height: 3,
            pixels: row.repeat(3),
        };
        let soft = blur(edge, 1.);
        let first: Vec<u8> = soft.pixels[..30].chunks(3).map(|pixel| pixel[0]).collect();
        assert!(first.is_sorted(), "{first:?}");
        assert!(first[4] > 40 && first[5] < 215, "{first:?}");
        assert_eq!((first[0], first[9]), (0, 255));
    }

    #[gpui_kit::test]
    fn the_engine_reads_the_picture(cx: &mut gpui_kit::TestAppContext) {
        let soft = Soft {
            width: 3,
            height: 2,
            pixels: (0..18).collect(),
        };
        let image = cx.update(|cx| image_of(&soft, cx)).unwrap();
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (3, 2));
        let bytes = image.as_bytes(0).unwrap();
        let colors: Vec<u8> = bytes
            .chunks(4)
            .flat_map(|pixel| pixel[..3].to_vec())
            .collect();
        assert_eq!(colors, soft.pixels);
    }

    #[test]
    fn the_frame_repeats_the_edge_and_lies_outside() {
        let soft = Soft {
            width: 2,
            height: 1,
            pixels: vec![1, 2, 3, 4, 5, 6],
        };
        let framed = framed(&soft);
        assert_eq!((framed.width, framed.height), (4, 3));
        let row = [1, 2, 3, 1, 2, 3, 4, 5, 6, 4, 5, 6];
        assert_eq!(framed.pixels, row.repeat(3));
        let page = Bounds::new(Point::default(), size(px(200.), px(100.)));
        let wide = Bounds::new(point(px(-100.), px(-100.)), size(px(400.), px(300.)));
        assert_eq!(around(page, size(DevicePixels(4), DevicePixels(3))), wide);
    }

    #[test]
    fn the_buttons_of_the_window_stay_out() {
        let whole = Bounds::new(Point::default(), size(px(800.), px(600.)));
        assert_eq!(parts(whole, Size::default()), [whole]);
        let parts = parts(whole, size(px(138.), px(40.)));
        assert_eq!(
            parts[0],
            Bounds::new(Point::default(), size(px(662.), px(40.)))
        );
        let under = Bounds::new(point(px(0.), px(40.)), size(px(800.), px(560.)));
        assert_eq!(parts[1], under);
    }
}
