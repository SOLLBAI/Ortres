use serde_json::json;

use super::{Error, FRAME_ANSWER_MS, ServerBrowserOperationError};

pub const VALUE_TOO_LONG: &str =
    "A password field holds a value too long to hide, so no snapshot was taken.";

pub fn frame_unanswered() -> ServerBrowserOperationError {
    ServerBrowserOperationError::with_detail(
        "PreviewAutomationTimeoutError",
        &format!(
            "A frame on the page didn't answer within {FRAME_ANSWER_MS}ms, so its content couldn't be checked for hidden values. Try the snapshot again."
        ),
        Some(json!({
            "timeoutMs": FRAME_ANSWER_MS,
            "pendingStages": ["frames"],
        })),
    )
}

pub fn is_timeout(cause: &Error) -> bool {
    cause.name == "TimeoutError"
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

fn decode_base64(encoded: &str) -> Vec<u8> {
    let mut values = Vec::new();
    for byte in encoded.bytes() {
        if byte == b'=' {
            break;
        }
        if let Some(value) = base64_value(byte) {
            values.push(value);
        }
    }
    let mut bytes = Vec::with_capacity(values.len() / 4 * 3 + 2);
    for chunk in values.chunks(4) {
        let Some(&first) = chunk.first() else {
            continue;
        };
        let Some(&second) = chunk.get(1) else {
            continue;
        };
        let first = u32::from(first);
        let second = u32::from(second);
        bytes.push(((first << 2) | (second >> 4)) as u8);
        let Some(&third) = chunk.get(2) else {
            continue;
        };
        let third = u32::from(third);
        bytes.push((((second & 0x0f) << 4) | (third >> 2)) as u8);
        let Some(&fourth) = chunk.get(3) else {
            continue;
        };
        let fourth = u32::from(fourth);
        bytes.push((((third & 0x03) << 6) | fourth) as u8);
    }
    bytes
}

fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u16::from_be_bytes(slice))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(offset..end)?.try_into().ok()?;
    Some(u32::from_be_bytes(slice))
}

pub fn png_size(base64: &str) -> Option<(u32, u32)> {
    let header = decode_base64(base64.get(..32).unwrap_or(base64));
    let width = read_u32_be(&header, 16)?;
    let height = read_u32_be(&header, 20)?;
    Some((width, height))
}

fn invalid_jpeg() -> Error {
    Error {
        name: "Error".to_string(),
        message: "Invalid JPEG screenshot.".to_string(),
    }
}

pub fn jpeg_size(base64: &str) -> Result<(u32, u32), Error> {
    let bytes = decode_base64(base64);
    if bytes.len() < 4 || read_u16_be(&bytes, 0) != Some(0xffd8) {
        return Err(invalid_jpeg());
    }
    let mut offset = 2;
    while offset < bytes.len() {
        if bytes.get(offset) != Some(&0xff) {
            return Err(invalid_jpeg());
        }
        offset += 1;
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let Some(marker) = bytes.get(offset).copied() else {
            break;
        };
        offset += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        let Some(length) = read_u16_be(&bytes, offset) else {
            break;
        };
        if length < 2 || offset + usize::from(length) > bytes.len() {
            break;
        }
        if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
            if length < 7 {
                break;
            }
            let height = read_u16_be(&bytes, offset + 3);
            let width = read_u16_be(&bytes, offset + 5);
            if let (Some(height), Some(width)) = (height, width)
                && width != 0
                && height != 0
            {
                return Ok((u32::from(width), u32::from(height)));
            }
            break;
        }
        offset += usize::from(length);
    }
    Err(invalid_jpeg())
}

pub fn scaled_size(size: (u32, u32), scale: f64) -> (u32, u32) {
    if scale < 1.0 {
        (
            (f64::from(size.0) * scale).round() as u32,
            (f64::from(size.1) * scale).round() as u32,
        )
    } else {
        size
    }
}

pub const SHRINK_PNG: &str = r#"async function (png, width, height) {
  const bytes = Uint8Array.from(atob(png), (char) => char.charCodeAt(0));
  const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
  // Namespaced, as an XML document's createElement makes a plain element with no getContext.
  const canvas = document.createElementNS("http://www.w3.org/1999/xhtml", "canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  context.imageSmoothingQuality = "high";
  context.drawImage(bitmap, 0, 0, width, height);
  bitmap.close();
  return canvas.toDataURL("image/png").slice("data:image/png;base64,".length);
}"#;

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;
    use pretty_assertions::assert_eq;

    fn encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::new();
        for chunk in bytes.chunks(3) {
            let first = u32::from(chunk[0]);
            let second = u32::from(chunk.get(1).copied().unwrap_or(0));
            let third = u32::from(chunk.get(2).copied().unwrap_or(0));
            encoded.push(char::from(ALPHABET[(first >> 2) as usize]));
            encoded.push(char::from(
                ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize],
            ));
            if chunk.len() > 1 {
                encoded.push(char::from(
                    ALPHABET[(((second & 0x0f) << 2) | (third >> 6)) as usize],
                ));
            } else {
                encoded.push('=');
            }
            if chunk.len() > 2 {
                encoded.push(char::from(ALPHABET[(third & 0x3f) as usize]));
            } else {
                encoded.push('=');
            }
        }
        encoded
    }

    #[test]
    fn reads_valid_dimensions_and_rejects_invalid_or_incomplete_frames() {
        let frame = [0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 24, 0, 32];
        assert_eq!(jpeg_size(&encode(&frame)), Ok((32, 24)));
        let invalid = vec![
            Vec::new(),
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 20, 1],
            frame[..frame.len() - 1].to_vec(),
            [&frame[..7], &[0u8, 0, 0, 32][..]].concat(),
            [&frame[..9], &[0u8, 0][..]].concat(),
        ];
        for bytes in invalid {
            assert_eq!(
                jpeg_size(&encode(&bytes)),
                Err(Error {
                    name: "Error".to_string(),
                    message: "Invalid JPEG screenshot.".to_string(),
                })
            );
        }
    }
}
