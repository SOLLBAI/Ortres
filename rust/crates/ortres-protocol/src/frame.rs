//! WebSocket text framing: effect's JSON serialization, plus the frame parts
//! from `packages/shared/src/socketFrameParts.ts`, requested with `?frameParts`.

use std::io::{Read as _, Write as _};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::Value;

pub const FRAME_PARTS_QUERY_PARAM: &str = "frameParts";
/// A client that opts into compressed frames sends this at connect time; older clients stay plain.
pub const FRAME_COMPRESSION_QUERY_PARAM: &str = "compressFrames";
/// Other names accepted so a client can ask for compression without knowing the exact one.
pub const FRAME_COMPRESSION_QUERY_ALIASES: [&str; 5] = [
    "compress",
    "compression",
    "compressedFrames",
    "frameCompression",
    "gzip",
];
/// Frames shorter than this travel as they are: compressing them costs more than it saves.
pub const COMPRESS_FRAME_MIN_BYTES: usize = 1024;
const COMPRESSED_PREFIX: char = '\u{1f}';
const MAX_DECOMPRESSED_BYTES: u64 = 64 << 20;
const BASE64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
pub const FRAME_PART_BYTES: usize = 48 * 1024;
const PART_PREFIX: char = '\u{1e}';

/// Encodes a large text frame as a compressed text frame, so it passes through text channels such
/// as an encrypted socket as UTF-8.
pub fn compress_frame(frame: &str) -> String {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut output = String::new();
    if encoder.write_all(frame.as_bytes()).is_err() {
        return frame.to_owned();
    }
    let Ok(compressed) = encoder.finish() else {
        return frame.to_owned();
    };
    output.push(COMPRESSED_PREFIX);
    base64url_encode(&mut output, &compressed);
    output
}

pub fn is_compressed_frame(frame: &str) -> bool {
    frame.starts_with(COMPRESSED_PREFIX)
}

/// The plain frame of a compressed one; `None` when it cannot be read.
pub fn decompress_frame(frame: &str) -> Option<String> {
    let encoded = frame.strip_prefix(COMPRESSED_PREFIX)?;
    let compressed = base64url_decode(encoded)?;
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut plain = Vec::new();
    let mut limited = (&mut decoder).take(MAX_DECOMPRESSED_BYTES + 1);
    limited.read_to_end(&mut plain).ok()?;
    if plain.len() as u64 > MAX_DECOMPRESSED_BYTES {
        return None;
    }
    String::from_utf8(plain).ok()
}

fn base64url_encode(output: &mut String, bytes: &[u8]) {
    for chunk in bytes.chunks(3) {
        let buffer = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..chunk.len() + 1 {
            output.push(BASE64URL[(buffer >> (18 - 6 * index)) as usize & 0x3f] as char);
        }
    }
}

fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
        }
    }
    Some(output)
}
/// What the client's joiner yields for a held-back part, so it counts as liveness.
pub const PART_RECEIVED_FRAME: &str = r#"{"_tag":"Pong"}"#;

/// effect's `RpcSerialization.json` decode: one frame holds a message or an array of them.
pub fn decode_frame(frame: &str) -> Result<Vec<Value>, serde_json::Error> {
    Ok(match parse_json(frame)? {
        Value::Array(messages) => messages,
        message => vec![message],
    })
}

fn parse_json(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(text).or_else(|error| match replace_lone_surrogates(text) {
        Some(text) => serde_json::from_str(&text),
        None => Err(error),
    })
}

/// `JSON.parse` reads an escape for half a surrogate pair, which a client writes when it cuts text
/// inside an emoji. A Rust string cannot hold it, so it becomes U+FFFD, as when JavaScript encodes
/// it as UTF-8. `None` when there is none.
fn replace_lone_surrogates(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let unit = |start: usize| {
        let digits = bytes.get(start..start + 6)?.strip_prefix(b"\\u")?;
        u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] != b'\\' {
            position += 1;
            continue;
        }
        match unit(position) {
            Some(0xD800..=0xDBFF) if matches!(unit(position + 6), Some(0xDC00..=0xDFFF)) => {
                position += 12;
            }
            Some(0xD800..=0xDFFF) => {
                output.push_str(&text[copied..position]);
                output.push_str("\\ufffd");
                position += 6;
                copied = position;
            }
            // Past the escaped character, which may be a backslash itself.
            _ => position += 2,
        }
    }
    if copied == 0 {
        return None;
    }
    output.push_str(&text[copied..]);
    Some(output)
}

/// Splits a frame like `splitSocketFrame`: every part but the last starts with
/// U+001E, and each part's UTF-8 size, prefix included, stays within `part_bytes`.
pub fn split_frame(frame: &str, part_bytes: usize) -> Vec<String> {
    Frames::new(frame.to_string(), Some(part_bytes)).collect()
}

/// The frames of one text, each made when it is sent: all parts at once would hold a large
/// answer twice.
pub struct Frames {
    text: Option<String>,
    at: usize,
    part_bytes: Option<usize>,
}

impl Frames {
    /// Without `part_bytes` the text is one frame.
    pub(crate) fn new(text: String, part_bytes: Option<usize>) -> Self {
        // The JS original measures UTF-16 length; at most 3 UTF-8 bytes per code unit.
        let part_bytes =
            part_bytes.filter(|part_bytes| text.encode_utf16().count() * 3 > *part_bytes);
        Self {
            text: Some(text),
            at: 0,
            part_bytes,
        }
    }
}

impl Iterator for Frames {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        let Some(part_bytes) = self.part_bytes else {
            return self.text.take();
        };
        let rest = self.text.as_deref()?.get(self.at..)?;
        let room = part_bytes.saturating_sub(PART_PREFIX.len_utf8());
        if rest.len() <= room {
            let last = rest.to_string();
            self.text = None;
            return Some(last);
        }
        let mut end = room;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        // A character that fits no part has one of its own, so the iterator always ends.
        if end == 0 {
            end = rest.chars().next()?.len_utf8();
        }
        let mut part = String::with_capacity(end + PART_PREFIX.len_utf8());
        part.push(PART_PREFIX);
        part.push_str(rest.get(..end)?);
        self.at += end;
        Some(part)
    }
}

/// Client side: joins frame parts back into whole frames.
#[derive(Default)]
pub struct FrameJoiner {
    pending: String,
}

impl FrameJoiner {
    /// Returns the whole frame, or `PART_RECEIVED_FRAME` for a held-back part.
    pub fn push(&mut self, frame: &str) -> String {
        if let Some(part) = frame.strip_prefix(PART_PREFIX) {
            self.pending.push_str(part);
            return PART_RECEIVED_FRAME.to_string();
        }
        if self.pending.is_empty() {
            return frame.to_string();
        }
        let mut whole = std::mem::take(&mut self.pending);
        whole.push_str(frame);
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn a_large_frame_round_trips_compressed_and_plain_small_frames_stay_as_they_are() {
        let mut snapshot = String::from("[{\"thread\":{\"id\":\"thread-1\",\"items\":[");
        for index in 0..2_000 {
            snapshot.push_str(&format!(
                "{{\"id\":\"item-{index}\",\"type\":\"assistant_message\",\"text\":\"message {index}\"}},"
            ));
        }
        snapshot.push_str("]}}]");
        let compressed = compress_frame(&snapshot);
        assert!(is_compressed_frame(&compressed));
        assert!(
            compressed.len() * 2 < snapshot.len(),
            "{} compressed to {}",
            snapshot.len(),
            compressed.len()
        );
        assert_eq!(decompress_frame(&compressed), Some(snapshot));
        let small = r#"{"_tag":"Ping"}"#;
        assert!(!is_compressed_frame(small));
        assert_eq!(decompress_frame(small), None);
    }

    #[test]
    fn half_an_emoji_becomes_a_replacement_character() {
        let decoded = |text: &str| decode_frame(text).ok();
        for (text, value) in [
            (r#""a\ud83d""#, "a\u{fffd}"),
            (r#""\uDE00b""#, "\u{fffd}b"),
            (r#""\ude00\ud83d""#, "\u{fffd}\u{fffd}"),
            (r#""\ud83d\ud83d\ude00 é""#, "\u{fffd}\u{1f600} é"),
            (r#""\\ud83d \ud83d""#, "\\ud83d \u{fffd}"),
            (r#""\ud83d\n""#, "\u{fffd}\n"),
        ] {
            assert_eq!(decoded(text), Some(vec![json!(value)]), "{text}");
        }
        let key = decoded(r#"{"\ud83d":1}"#);
        assert_eq!(key, Some(vec![json!({ "\u{fffd}": 1 })]));
        // Still no JSON.
        for text in [r#""\ud83d"#, r#"{"a":"\ud83d",}"#, r#""\u12""#] {
            assert_eq!(decoded(text), None, "{text}");
        }
    }
}
