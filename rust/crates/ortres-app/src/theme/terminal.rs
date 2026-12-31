//! The colours of a terminal's text, `TERMINAL_PALETTES` of the web app, and the 256 colours
//! that terminals build on them.

use gpui_kit::{Hsla, rgb};

use super::Appearance;

const LIGHT: [u32; 16] = [
    0x000000, 0xcd3131, 0x107c10, 0x949800, 0x0451a5, 0xbc05bc, 0x0598bc, 0x555555, 0x666666,
    0xcd3131, 0x14ce14, 0xb5ba00, 0x0451a5, 0xbc05bc, 0x0598bc, 0xa5a5a5,
];
const DARK: [u32; 16] = [
    0x000000, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
    0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xe5e5e5,
];

pub fn color(rgb_value: (u8, u8, u8)) -> Hsla {
    let (red, green, blue) = rgb_value;
    rgb(u32::from(red) << 16 | u32::from(green) << 8 | u32::from(blue)).into()
}

/// The colour a program names by its number.
pub fn indexed(appearance: Appearance, index: u8) -> Hsla {
    match index {
        0..=15 => {
            let palette = if matches!(appearance, Appearance::Dark) {
                &DARK
            } else {
                &LIGHT
            };
            rgb(palette[usize::from(index)]).into()
        }
        16..=231 => {
            let level = |step: u8| if step == 0 { 0 } else { 55 + step * 40 };
            let cube = index - 16;
            color((level(cube / 36), level(cube / 6 % 6), level(cube % 6)))
        }
        _ => {
            let grey = 8 + (index - 232) * 10;
            color((grey, grey, grey))
        }
    }
}
