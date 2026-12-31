//! The simulator sends its framebuffer upright; a turned device is shown turned. The app links no
//! image library to write pixels with, so the turned pixels go back in as a bitmap.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::connection::Orientation;

/// Turns BGRA pixels of `width` by `height` the way the device is held.
pub fn turn(
    pixels: &[u8],
    (width, height): (usize, usize),
    orientation: Orientation,
) -> (Vec<u8>, (usize, usize)) {
    let size = match orientation {
        Orientation::Portrait | Orientation::UpsideDown => (width, height),
        Orientation::LandscapeLeft | Orientation::LandscapeRight => (height, width),
    };
    let mut turned = Vec::with_capacity(pixels.len());
    for y in 0..size.1 {
        for x in 0..size.0 {
            let (from_x, from_y) = match orientation {
                Orientation::Portrait => (x, y),
                // Clockwise.
                Orientation::LandscapeLeft => (y, height - 1 - x),
                Orientation::LandscapeRight => (width - 1 - y, x),
                Orientation::UpsideDown => (width - 1 - x, height - 1 - y),
            };
            let at = (from_y * width + from_x) * 4;
            turned.extend_from_slice(&pixels[at..at + 4]);
        }
    }
    (turned, size)
}

/// A 32-bit bitmap, its rows from the top.
fn bitmap(pixels: &[u8], (width, height): (usize, usize)) -> Vec<u8> {
    const HEAD: u32 = 54;
    let length = pixels.len() as u32;
    let mut file = Vec::with_capacity(HEAD as usize + pixels.len());
    file.extend_from_slice(b"BM");
    for value in [HEAD + length, 0, HEAD, 40, width as u32] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&(-(height as i32)).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    for value in [0, length, 0, 0, 0, 0] {
        file.extend_from_slice(&u32::to_le_bytes(value));
    }
    file.extend_from_slice(pixels);
    file
}

/// Decodes a frame as the device is held. A simulator that already draws sideways needs no turn.
pub fn decode_held(
    bytes: Vec<u8>,
    orientation: Orientation,
    renderer: SvgRenderer,
) -> Option<Arc<RenderImage>> {
    let decode = |format, bytes| {
        Image::from_bytes(format, bytes)
            .to_image_data(renderer.clone())
            .ok()
    };
    let image = decode(ImageFormat::Jpeg, bytes)?;
    let size = image.size(0);
    let size = (size.width.0 as usize, size.height.0 as usize);
    if orientation == Orientation::Portrait || size.0 > size.1 {
        return Some(image);
    }
    let (pixels, size) = turn(image.as_bytes(0)?, size, orientation);
    decode(ImageFormat::Bmp, bitmap(&pixels, size))
}
