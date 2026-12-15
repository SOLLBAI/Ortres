//! WebSocket text framing: effect's JSON serialization, plus the frame parts
//! from `packages/shared/src/socketFrameParts.ts`, requested with `?frameParts`.

use serde_json::Value;

pub const FRAME_PARTS_QUERY_PARAM: &str = "frameParts";
pub const FRAME_PART_BYTES: usize = 48 * 1024;
const PART_PREFIX: char = '\u{1e}';
/// What the client's joiner yields for a held-back part, so it counts as liveness.
pub const PART_RECEIVED_FRAME: &str = r#"{"_tag":"Pong"}"#;

/// effect's `RpcSerialization.json` decode: one frame holds a message or an array of them.
pub fn decode_frame(frame: &str) -> Result<Vec<Value>, serde_json::Error> {
    Ok(match serde_json::from_str(frame)? {
        Value::Array(messages) => messages,
        message => vec![message],
    })
}

/// Splits a frame like `splitSocketFrame`: every part but the last starts with
/// U+001E, and each part's UTF-8 size, prefix included, stays within `part_bytes`.
pub fn split_frame(frame: &str, part_bytes: usize) -> Vec<String> {
    // The JS original measures UTF-16 length; at most 3 UTF-8 bytes per code unit.
    if frame.encode_utf16().count() * 3 <= part_bytes {
        return vec![frame.to_string()];
    }
    let prefix_len = PART_PREFIX.len_utf8();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut bytes = prefix_len;
    for (index, ch) in frame.char_indices() {
        let size = ch.len_utf8();
        if bytes + size > part_bytes {
            let mut part = String::with_capacity(index - start + prefix_len);
            part.push(PART_PREFIX);
            part.push_str(&frame[start..index]);
            parts.push(part);
            start = index;
            bytes = prefix_len;
        }
        bytes += size;
    }
    parts.push(frame[start..].to_string());
    parts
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
