//! The picture of an Android device: H.264 decoded by openh264, away from the window's thread.
//! Every packet is decoded in order and only the newest picture is drawn.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use openh264::decoder::Decoder;
use openh264::formats::YUVSource as _;
use openh264::nal_units;
use ortres_client::connection::AndroidVideo;

/// The largest side and area a stream may have: what is allocated for it follows from them.
const MAX_SIDE: u64 = 4096;
const MAX_PIXELS: u64 = 4096 * 2304;
/// A key frame that did not come is asked for again after this.
const ASK_AGAIN: Duration = Duration::from_secs(1);
const BITMAP_HEAD: usize = 54;

/// What a run of packets led to.
#[derive(Default)]
pub struct Drawn {
    pub image: Option<Arc<RenderImage>>,
    /// The server should send a key frame.
    pub ask_key: bool,
    /// The stream cannot be shown.
    pub failed: bool,
}

/// The decoder of one stream and what it needs between frames.
#[derive(Default)]
pub struct Video {
    decoder: Option<Decoder>,
    /// Nothing but a key frame can follow a loss or new parameters.
    awaiting_key: bool,
    asked: Option<Instant>,
    /// The picture as a bitmap file, kept so that each frame does not allocate it anew.
    bitmap: Vec<u8>,
}

/// What the NAL units of a packet hold.
#[derive(Default)]
struct Units {
    parameters: bool,
    slice: bool,
    key: bool,
}

/// `None` for a size beyond the bound, parameters that cannot be read, or layered video, whose
/// sizes are declared elsewhere.
fn units(data: &[u8]) -> Option<Units> {
    let mut held = Units::default();
    for unit in nal_units(data) {
        let at = unit.iter().position(|byte| *byte == 1)? + 1;
        let Some((&head, payload)) = unit.get(at..).and_then(<[u8]>::split_first) else {
            continue;
        };
        match head & 0x1f {
            1 => held.slice = true,
            5 => (held.slice, held.key) = (true, true),
            7 => {
                let (width, height) = size(payload)?;
                if !fits(width, height) {
                    return None;
                }
                held.parameters = true;
            }
            15 | 20 => return None,
            _ => {}
        }
    }
    Some(held)
}

fn fits(width: u64, height: u64) -> bool {
    width <= MAX_SIDE && height <= MAX_SIDE && width * height <= MAX_PIXELS
}

struct Bits {
    bytes: Vec<u8>,
    at: usize,
}

impl Bits {
    fn bit(&mut self) -> Option<u64> {
        let byte = *self.bytes.get(self.at / 8)?;
        let bit = byte >> (7 - self.at % 8) & 1;
        self.at += 1;
        Some(bit.into())
    }

    fn bits(&mut self, count: u32) -> Option<u64> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | self.bit()?))
    }

    /// An unsigned Exp-Golomb number.
    fn number(&mut self) -> Option<u64> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.bits(zeros)?)
    }
}

/// The coded size that a sequence parameter set declares, before cropping.
fn size(payload: &[u8]) -> Option<(u64, u64)> {
    let mut bytes = Vec::with_capacity(payload.len());
    let mut zeros = 0;
    for &byte in payload {
        // A 3 after two zeros is there to keep a start code from appearing.
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        bytes.push(byte);
    }
    let mut bits = Bits { bytes, at: 0 };
    let profile = bits.bits(8)?;
    bits.bits(16)?;
    bits.number()?;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        let chroma = bits.number()?;
        if chroma == 3 {
            bits.bit()?;
        }
        bits.number()?;
        bits.number()?;
        bits.bit()?;
        if bits.bit()? == 1 {
            let lists = if chroma == 3 { 12 } else { 8 };
            for list in 0..lists {
                if bits.bit()? == 0 {
                    continue;
                }
                let (mut last, mut next) = (8, 8);
                for _ in 0..if list < 6 { 16 } else { 64 } {
                    if next != 0 {
                        // A signed number: odd ones count up, even ones down.
                        let coded = bits.number()?;
                        let half = coded.div_ceil(2) % 256;
                        let delta = if coded % 2 == 1 { half } else { 256 - half };
                        next = (last + delta) % 256;
                    }
                    if next != 0 {
                        last = next;
                    }
                }
            }
        }
    }
    bits.number()?;
    match bits.number()? {
        0 => {
            bits.number()?;
        }
        1 => {
            bits.bit()?;
            bits.number()?;
            bits.number()?;
            let cycle = bits.number()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                bits.number()?;
            }
        }
        _ => {}
    }
    bits.number()?;
    bits.bit()?;
    let width = bits.number()? + 1;
    let height = bits.number()? + 1;
    let fields = 2 - bits.bit()?;
    Some((width * 16, height * fields * 16))
}

/// The head of a 32-bit bitmap whose rows run from the top.
fn head(bitmap: &mut [u8], width: usize, height: usize) {
    let length = (width * height * 4) as u32;
    let start = BITMAP_HEAD as u32;
    let words = [
        (2, start + length),
        (10, start),
        (14, 40),
        (18, width as u32),
        (22, (height as u32).wrapping_neg()),
        // One plane of 32 bits.
        (26, 1 | 32 << 16),
        (34, length),
    ];
    bitmap[..BITMAP_HEAD].fill(0);
    bitmap[..2].copy_from_slice(b"BM");
    for (at, word) in words {
        bitmap[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
}

impl Video {
    /// Decodes the packets that wait, in order. Only the last picture among them is drawn.
    pub fn take(&mut self, packets: Vec<AndroidVideo>, renderer: &SvgRenderer) -> Drawn {
        let mut drawn = Drawn::default();
        let mut read = Vec::with_capacity(packets.len());
        for packet in packets {
            match packet {
                AndroidVideo::Restart | AndroidVideo::Lost => read.push(None),
                AndroidVideo::Packet { data, key } => match units(&data) {
                    Some(units) => read.push(Some((data, key, units))),
                    None => {
                        drawn.failed = true;
                        return drawn;
                    }
                },
            }
        }
        let newest = read
            .iter()
            .rposition(|packet| packet.as_ref().is_some_and(|(_, _, units)| units.slice));
        let mut wants_key = false;
        for (index, packet) in read.into_iter().enumerate() {
            let Some((data, key, units)) = packet else {
                self.decoder = None;
                wants_key = true;
                continue;
            };
            let key = units.key || key == Some(true);
            if self.decoder.is_none() {
                if !units.parameters {
                    wants_key = true;
                    continue;
                }
                let Ok(decoder) = Decoder::new() else {
                    drawn.failed = true;
                    return drawn;
                };
                self.decoder = Some(decoder);
                self.awaiting_key = true;
            }
            if self.awaiting_key && !key {
                wants_key = true;
                // Parameters that come on their own are taken in before their key frame.
                if units.slice || !units.parameters {
                    continue;
                }
            }
            let Some(decoder) = &mut self.decoder else {
                continue;
            };
            let Ok(picture) = decoder.decode(&data) else {
                drawn.failed = true;
                return drawn;
            };
            if key {
                (self.awaiting_key, wants_key) = (false, false);
            }
            let Some(picture) = picture.filter(|_| Some(index) == newest) else {
                continue;
            };
            let (width, height) = picture.dimensions();
            if !fits(width as u64, height as u64) || width == 0 || height == 0 {
                drawn.failed = true;
                return drawn;
            }
            self.bitmap.resize(BITMAP_HEAD + width * height * 4, 0);
            head(&mut self.bitmap, width, height);
            let pixels = &mut self.bitmap[BITMAP_HEAD..];
            picture.write_rgba8(pixels);
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            // The app links no image library to make a picture of pixels, so the kit reads them.
            let file = Image::from_bytes(ImageFormat::Bmp, std::mem::take(&mut self.bitmap));
            drawn.image = file.to_image_data(renderer.clone()).ok();
            self.bitmap = file.bytes;
        }
        let due = self.asked.is_none_or(|at| at.elapsed() >= ASK_AGAIN);
        if wants_key && due {
            self.asked = Some(Instant::now());
            drawn.ask_key = true;
        }
        drawn
    }
}
