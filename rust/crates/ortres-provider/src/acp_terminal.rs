#![allow(dead_code)]
use serde_json::Value;

pub const MAX_AGENT_TERMINAL_OUTPUT_CHARS: usize = 320 * 1024;
pub const MAX_ACP_TERMINAL_OUTPUT_BYTES: usize = 4 * MAX_AGENT_TERMINAL_OUTPUT_CHARS;
pub const ACP_TERMINAL_OUTPUT_TRIM_BYTES: usize = 256 * 1024;
pub const MAX_ACP_TERMINAL_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpAgentTerminalState {
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub output: String,
    pub output_bytes: usize,
    pub exit_status: Option<Value>,
    pub pending_output_bytes: Option<Vec<u8>>,
}

fn is_base64_data_code(c: u8) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'+' || c == b'/'
}

pub fn decode_base64_terminal_frame(encoded: &str) -> Option<Vec<u8>> {
    if encoded.len() > MAX_ACP_TERMINAL_FRAME_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = encoded.as_bytes();
    let padding = if encoded.ends_with("==") {
        2
    } else if encoded.ends_with('=') {
        1
    } else {
        0
    };
    let data_len = encoded.len() - padding;
    if !encoded.len().is_multiple_of(4) && encoded.len() % 4 == 1
        || (padding > 0 && !encoded.len().is_multiple_of(4))
        || (padding == 1 && data_len % 4 != 3)
        || (padding == 2 && data_len % 4 != 2)
    {
        return None;
    }
    // Actually original checks: len%4==1 -> None; padding>0 && len%4!=0 -> None; So equivalent to len%4!=0 when padding>0
    // Keep original semantics but use is_multiple_of where possible
    if encoded.len() % 4 == 1
        || (padding > 0 && !encoded.len().is_multiple_of(4))
        || (padding == 1 && data_len % 4 != 3)
        || (padding == 2 && data_len % 4 != 2)
    {
        return None;
    }
    for &b in &bytes[..data_len] {
        if !is_base64_data_code(b) {
            return None;
        }
    }
    let decoded = base64_decode_standard(encoded)?;
    if decoded.len() > MAX_ACP_TERMINAL_FRAME_BYTES {
        return None;
    }
    Some(decoded)
}

fn base64_char_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode_standard(encoded: &str) -> Option<Vec<u8>> {
    let bytes = encoded.as_bytes();
    let data_len = if encoded.ends_with("==") {
        encoded.len() - 2
    } else if encoded.ends_with('=') {
        encoded.len() - 1
    } else {
        encoded.len()
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < data_len {
        let remaining = data_len - i;
        if remaining >= 4 {
            let v0 = base64_char_value(bytes[i])? as u32;
            let v1 = base64_char_value(bytes[i + 1])? as u32;
            let v2 = base64_char_value(bytes[i + 2])? as u32;
            let v3 = base64_char_value(bytes[i + 3])? as u32;
            out.push(((v0 << 2) | (v1 >> 4)) as u8);
            out.push((((v1 & 0x0F) << 4) | (v2 >> 2)) as u8);
            out.push((((v2 & 0x03) << 6) | v3) as u8);
            i += 4;
        } else if remaining == 3 {
            let v0 = base64_char_value(bytes[i])? as u32;
            let v1 = base64_char_value(bytes[i + 1])? as u32;
            let v2 = base64_char_value(bytes[i + 2])? as u32;
            out.push(((v0 << 2) | (v1 >> 4)) as u8);
            out.push((((v1 & 0x0F) << 4) | (v2 >> 2)) as u8);
            i += 3;
        } else if remaining == 2 {
            let v0 = base64_char_value(bytes[i])? as u32;
            let v1 = base64_char_value(bytes[i + 1])? as u32;
            out.push(((v0 << 2) | (v1 >> 4)) as u8);
            i += 2;
        } else {
            break;
        }
    }
    Some(out)
}

pub fn trailing_incomplete_utf8_start(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return bytes.len();
    }
    let mut idx = bytes.len() - 1;
    while idx > 0 && (bytes[idx] & 0xC0) == 0x80 {
        idx -= 1;
    }
    if (bytes[idx] & 0xC0) == 0x80 {
        return bytes.len();
    }
    let lead = bytes[idx];
    let expected_len = if (0xC2..=0xDF).contains(&lead) {
        2
    } else if (0xE0..=0xEF).contains(&lead) {
        3
    } else if (0xF0..=0xF4).contains(&lead) {
        4
    } else {
        1
    };
    if bytes.len() - idx < expected_len {
        idx
    } else {
        bytes.len()
    }
}

fn decode_terminal_output_chunk(
    pending: Option<&[u8]>,
    encoded: &str,
) -> Option<(String, Option<Vec<u8>>)> {
    let frame = decode_base64_terminal_frame(encoded)?;
    let mut combined = Vec::new();
    if let Some(p) = pending {
        combined.extend_from_slice(p);
    }
    combined.extend_from_slice(&frame);
    let complete_end = trailing_incomplete_utf8_start(&combined);
    let complete = &combined[..complete_end];
    let text = String::from_utf8_lossy(complete).into_owned();
    if complete_end == combined.len() {
        Some((text, None))
    } else {
        Some((text, Some(combined[complete_end..].to_vec())))
    }
}

fn append_terminal_output(output: &str, output_bytes: usize, text: &str) -> (String, usize) {
    let combined = format!("{output}{text}");
    let combined_bytes = output_bytes + text.len();
    let excess = combined_bytes as i64 - MAX_ACP_TERMINAL_OUTPUT_BYTES as i64;
    if excess <= 0 {
        return (combined, combined_bytes);
    }
    let mut start_byte = 0usize;
    let mut dropped_bytes = 0usize;
    for ch in combined.chars() {
        if dropped_bytes >= (excess as usize + ACP_TERMINAL_OUTPUT_TRIM_BYTES) {
            break;
        }
        dropped_bytes += ch.len_utf8();
        start_byte += ch.len_utf8();
    }
    let rest = combined[start_byte..].to_owned();
    let rest_bytes = combined_bytes - dropped_bytes;
    (rest, rest_bytes)
}

pub fn apply_acp_agent_terminal_update(
    previous: Option<&AcpAgentTerminalState>,
    update: &Value,
) -> AcpAgentTerminalState {
    let mut current = previous.cloned().unwrap_or_default();

    let session_update = update
        .get("sessionUpdate")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if session_update == "terminal_output_chunk" {
        let data = match update.get("data").and_then(|v| v.as_str()) {
            Some(d) => d,
            None => return current,
        };
        let pending_slice = current.pending_output_bytes.as_deref();
        let (text, new_pending) = match decode_terminal_output_chunk(pending_slice, data) {
            Some(d) => d,
            None => return current,
        };
        let (new_output, new_bytes) =
            append_terminal_output(&current.output, current.output_bytes, &text);
        current.output = new_output;
        current.output_bytes = new_bytes;
        current.pending_output_bytes = new_pending;
        return current;
    }

    if let Some(cmd_val) = update.get("command") {
        if cmd_val.is_null() {
            current.command = None;
        } else if let Some(s) = cmd_val.as_str() {
            current.command = Some(s.to_owned());
        }
    }
    if let Some(cwd_val) = update.get("cwd") {
        if cwd_val.is_null() {
            current.cwd = None;
        } else if let Some(s) = cwd_val.as_str() {
            current.cwd = Some(s.to_owned());
        }
    }
    if let Some(out_val) = update.get("output") {
        if out_val.is_null() {
            current.output = String::new();
            current.output_bytes = 0;
            current.pending_output_bytes = None;
        } else if let Some(obj) = out_val.as_object()
            && let Some(data) = obj.get("data").and_then(|v| v.as_str())
            && let Some((text, pending)) = decode_terminal_output_chunk(None, data)
        {
            let (new_output, new_bytes) = append_terminal_output("", 0, &text);
            current.output = new_output;
            current.output_bytes = new_bytes;
            current.pending_output_bytes = pending;
        }
    }
    if let Some(exit_val) = update.get("exitStatus") {
        if exit_val.is_null() {
            current.exit_status = None;
        } else {
            let pending_text = match &current.pending_output_bytes {
                Some(p) => String::from_utf8_lossy(p).into_owned(),
                None => String::new(),
            };
            let (new_output, new_bytes) =
                append_terminal_output(&current.output, current.output_bytes, &pending_text);
            current.output = new_output;
            current.output_bytes = new_bytes;
            current.pending_output_bytes = None;
            current.exit_status = Some(exit_val.clone());
        }
    }

    current
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b64(data: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        let mut i = 0;
        while i < data.len() {
            let b0 = data[i];
            let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
            let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };
            let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
            out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
            if i + 1 < data.len() {
                out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
            if i + 2 < data.len() {
                out.push(TABLE[(triple & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
            i += 3;
        }
        out
    }

    #[test]
    fn snapshot_then_chunk_then_exit() {
        let upd1 = json!({"sessionUpdate":"terminal_update","terminalId":"terminal-1","command":"pnpm test","cwd":"/workspace","output":{"data":"Zmlyc3QgbGluZQo="}});
        let s1 = apply_acp_agent_terminal_update(None, &upd1);
        assert_eq!(s1.command, Some("pnpm test".to_owned()));
        assert_eq!(s1.cwd, Some("/workspace".to_owned()));

        let upd2 = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"terminal-1","data":"c2Vjb25kIGxpbmUK"});
        let s2 = apply_acp_agent_terminal_update(Some(&s1), &upd2);
        let upd3 = json!({"sessionUpdate":"terminal_update","terminalId":"terminal-1","exitStatus":{"exitCode":0}});
        let s3 = apply_acp_agent_terminal_update(Some(&s2), &upd3);
        assert_eq!(s3.command, Some("pnpm test".to_owned()));
        assert_eq!(s3.cwd, Some("/workspace".to_owned()));
        assert_eq!(s3.output, "first line\nsecond line\n");
        assert_eq!(s3.output_bytes, 23);
        assert_eq!(s3.exit_status, Some(json!({"exitCode":0})));
        assert_eq!(s3.pending_output_bytes, None);
    }

    #[test]
    fn split_character() {
        let upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":"QfCf"});
        let s = apply_acp_agent_terminal_update(None, &upd);
        assert_eq!(s.output, "A");
        assert_eq!(s.pending_output_bytes, Some(vec![0xF0, 0x9F]));

        let upd2 = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":"mYJC"});
        let s2 = apply_acp_agent_terminal_update(Some(&s), &upd2);
        assert_eq!(s2.output, "A🙂B");
        assert_eq!(s2.pending_output_bytes, None);
        assert_eq!(s2.output_bytes, 6);
    }

    #[test]
    fn tail_retention() {
        let mut state: Option<AcpAgentTerminalState> = None;
        let mut full_text = String::new();
        for index in 0..64 {
            let text = format!("{}{}", (index % 10).to_string().repeat(64 * 1024 - 1), "é");
            full_text.push_str(&text);
            let upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":b64(text.as_bytes())});
            let next = apply_acp_agent_terminal_update(state.as_ref(), &upd);
            state = Some(next);
        }
        let final_state = state.unwrap();
        assert!(final_state.output_bytes <= MAX_ACP_TERMINAL_OUTPUT_BYTES);
        assert_eq!(final_state.output_bytes, final_state.output.len());
        let tail_chars = 320 * 1024;
        let expected_tail: String = full_text
            .chars()
            .rev()
            .take(tail_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let actual_tail: String = final_state
            .output
            .chars()
            .rev()
            .take(tail_chars)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        assert_eq!(actual_tail, expected_tail);
    }

    #[test]
    fn trim_at_boundary() {
        let cap = 1280 * 1024;
        let step = 256 * 1024;
        let a_block = "a".repeat(step) + "é" + &"a".repeat(cap - step - 3);
        let seeded_upd = json!({"sessionUpdate":"terminal_update","terminalId":"terminal-cap","output":{"data":b64(a_block.as_bytes())}});
        let seeded = apply_acp_agent_terminal_update(None, &seeded_upd);
        assert_eq!(seeded.output_bytes, cap - 1);

        let full_upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"terminal-cap","data":b64(b"b")});
        let full = apply_acp_agent_terminal_update(Some(&seeded), &full_upd);
        assert_eq!(full.output_bytes, cap);
        assert_eq!(full.output.chars().count(), cap - 1);

        let trimmed_upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"terminal-cap","data":b64(b"c")});
        let trimmed = apply_acp_agent_terminal_update(Some(&full), &trimmed_upd);
        assert_eq!(trimmed.output_bytes, cap - step - 1);
        assert_eq!(trimmed.output.chars().count(), cap - step - 1);
        assert!(trimmed.output.starts_with("aa"));
        assert!(trimmed.output.ends_with("abc"));

        let appended_upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"terminal-cap","data":b64("🙂".as_bytes())});
        let appended = apply_acp_agent_terminal_update(Some(&trimmed), &appended_upd);
        assert!(appended.output.ends_with("abc🙂"));
        assert_eq!(appended.output_bytes, cap - step + 3);
        assert_eq!(appended.output.len(), appended.output_bytes);

        let refilled_upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"terminal-cap","data":b64("x".repeat(step - 3).as_bytes())});
        let refilled = apply_acp_agent_terminal_update(Some(&appended), &refilled_upd);
        assert_eq!(refilled.output_bytes, cap);

        let pending_upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"terminal-cap","data":"8J8="});
        let pending = apply_acp_agent_terminal_update(Some(&refilled), &pending_upd);
        let exited_upd = json!({"sessionUpdate":"terminal_update","terminalId":"terminal-cap","exitStatus":{"exitCode":1}});
        let exited = apply_acp_agent_terminal_update(Some(&pending), &exited_upd);
        assert!(exited.output.ends_with("xxx\u{FFFD}"));
        assert_eq!(exited.output_bytes, cap - step);
        assert_eq!(exited.output.len(), exited.output_bytes);
        assert_eq!(exited.pending_output_bytes, None);

        let cleared_upd =
            json!({"sessionUpdate":"terminal_update","terminalId":"terminal-cap","output":null});
        let cleared = apply_acp_agent_terminal_update(Some(&exited), &cleared_upd);
        assert_eq!(cleared.output, "");
        assert_eq!(cleared.output_bytes, 0);
        assert_eq!(cleared.exit_status, Some(json!({"exitCode":1})));
    }

    #[test]
    fn malformed_frames() {
        let seeded_upd =
            json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":"a2VwdA=="});
        let seeded = apply_acp_agent_terminal_update(None, &seeded_upd);
        let bad_upd =
            json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":"not base64!"});
        let after_bad = apply_acp_agent_terminal_update(Some(&seeded), &bad_upd);
        assert_eq!(after_bad, seeded);

        let big = b64(&vec![0u8; 16 * 1024 * 1024 + 1]);
        let big_upd = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":big});
        let after_big = apply_acp_agent_terminal_update(Some(&seeded), &big_upd);
        assert_eq!(after_big, seeded);
    }

    #[test]
    fn decoder() {
        assert_eq!(decode_base64_terminal_frame("aGk="), Some(b"hi".to_vec()));
        assert_eq!(decode_base64_terminal_frame("aGk"), Some(b"hi".to_vec()));
        assert_eq!(decode_base64_terminal_frame("YQ"), Some(vec![0x61]));
        assert_eq!(decode_base64_terminal_frame("Y"), None);
        assert_eq!(decode_base64_terminal_frame("aG=k"), None);
        assert_eq!(decode_base64_terminal_frame("a==="), None);
        assert_eq!(decode_base64_terminal_frame(""), Some(vec![]));
    }

    #[test]
    fn clearing_fields() {
        let upd1 = json!({"sessionUpdate":"terminal_update","terminalId":"t","command":"pnpm test","cwd":"/workspace","output":{"data":"Zmlyc3QgbGluZQo="}});
        let s1 = apply_acp_agent_terminal_update(None, &upd1);
        let upd2 = json!({"sessionUpdate":"terminal_output_chunk","terminalId":"t","data":"c2Vjb25kIGxpbmUK"});
        let s2 = apply_acp_agent_terminal_update(Some(&s1), &upd2);
        let upd3 =
            json!({"sessionUpdate":"terminal_update","terminalId":"t","exitStatus":{"exitCode":0}});
        let s3 = apply_acp_agent_terminal_update(Some(&s2), &upd3);
        let clear_upd = json!({"sessionUpdate":"terminal_update","terminalId":"t","command":null,"cwd":null,"exitStatus":null});
        let cleared = apply_acp_agent_terminal_update(Some(&s3), &clear_upd);
        assert_eq!(cleared.command, None);
        assert_eq!(cleared.cwd, None);
        assert_eq!(cleared.exit_status, None);
        assert_eq!(cleared.output, s3.output);
    }
}
