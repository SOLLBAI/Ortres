#![allow(dead_code)]

//! Port of `apps/server/src/preview/ServerBrowserPage.ts` lines 614-944
//! (X312), the parts that do not need a live Playwright `Page`:
//! `shrinkPng` over a minimal CDP trait, `pngSize`/`scaledSize`/`jpegSize`,
//! `dottedPattern`/`maskTree`, `VALUE_TOO_LONG`, `isTimeout`,
//! `frameUnanswered`, `namedTargetTimeout`, and the focus-text-target
//! predicate.
//!
//! `capture`/`runSnapshot`/`click`/`clickTarget`/`renderingOf` still need
//! the part-1 `Page` surface (`frames`/`mainFrame`/`context`/`evaluate`/
//! `ariaSnapshot`/`mouse`) and the generated `PreviewAutomationSnapshot*`
//! contract types, neither of which exists in Rust yet; those stay NOT DONE
//! for later parts (see PR body). `SnapshotInput`/`FocusCandidate` are
//! kept as the shapes the TS declares so later parts fill them without
//! redefining them.

use std::future::Future;
use std::ops::Range;
use std::pin::Pin;

use regex::Regex;
use serde_json::json;

use super::{
    Error, MASKED_VALUE, MAX_TARGET_CHARS, ServerBrowserOperationError, with_actionability_reason,
};

/// Minimal CDP session surface `shrinkPng` uses: `Page.getFrameTree`,
/// `Page.createIsolatedWorld`, `Runtime.callFunctionOn`.
pub trait CdpSession {
    fn get_frame_tree<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + 'a>>;
    fn create_isolated_world<'a>(
        &'a self,
        frame_id: &'a str,
        world_name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<i64, Error>> + Send + 'a>>;
    fn call_function_on<'a>(
        &'a self,
        function_declaration: &'a str,
        execution_context_id: i64,
        args: Vec<serde_json::Value>,
    ) -> Pin<Box<dyn Future<Output = Result<CdpCallResult, Error>> + Send + 'a>>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct CdpCallResult {
    pub value: Option<serde_json::Value>,
    pub exception_details: bool,
}

/// `SHRINK_PNG` page script (lines 600-612), run in the page's own isolated
/// world since the server has no image library.
#[rustfmt::skip]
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

/// Chromium sizes the capture, so the reported size is read from the PNG header.
pub fn png_size(base64_png: &str) -> (u32, u32) {
    let header = decode_base64_prefix(base64_png, 32);
    let width = header
        .get(16..20)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .unwrap_or(0);
    let height = header
        .get(20..24)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .unwrap_or(0);
    (width, height)
}

fn decode_base64_prefix(value: &str, max_chars: usize) -> Vec<u8> {
    let take: String = value.chars().take(max_chars).collect();
    decode_base64(&take)
}

/// Small standard-alphabet base64 decoder (no new crate in ortresd
/// dependencies); invalid input decodes to whatever whole quanta were read,
/// matching `Buffer.from(x, "base64")` leniency at the call sites here.
fn decode_base64(value: &str) -> Vec<u8> {
    fn sextet(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(b - b'0' + 52)),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = value
        .bytes()
        .filter(|b| sextet(*b).is_some() || *b == b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            break;
        }
        let mut vals = [0_u32; 4];
        let mut pad = 0_usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                pad += 1;
                vals[i] = 0;
            } else {
                vals[i] = sextet(b).unwrap_or(0);
            }
        }
        let triple = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((triple >> 16) as u8);
        if pad < 2 && chunk.len() > 2 {
            out.push((triple >> 8) as u8);
        }
        if pad < 1 && chunk.len() > 3 {
            out.push(triple as u8);
        }
    }
    out
}

fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// `jpegSize` (lines 486-510): walk JPEG markers to the first SOF.
pub fn jpeg_size(base64_jpeg: &str) -> Result<(u32, u32), Error> {
    let invalid = || Error {
        name: "Error".into(),
        message: "Invalid JPEG screenshot.".into(),
    };
    let bytes = decode_base64(base64_jpeg);
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return Err(invalid());
    }
    let mut offset = 2_usize;
    while offset < bytes.len() {
        if bytes[offset] != 0xff {
            return Err(invalid());
        }
        offset += 1;
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let Some(&marker) = bytes.get(offset) else {
            break;
        };
        offset += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if offset + 2 > bytes.len() {
            break;
        }
        let length = usize::from(u16::from_be_bytes([bytes[offset], bytes[offset + 1]]));
        if length < 2 || offset + length > bytes.len() {
            break;
        }
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            if length < 7 {
                break;
            }
            let height = u32::from(u16::from_be_bytes([bytes[offset + 3], bytes[offset + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[offset + 5], bytes[offset + 6]]));
            if width != 0 && height != 0 {
                return Ok((width, height));
            }
            break;
        }
        offset += length;
    }
    Err(invalid())
}

/// `scaledSize` (lines 512-515).
pub fn scaled_size(size: (u32, u32), scale: f64) -> (u32, u32) {
    if scale < 1.0 {
        (
            round_half_up(size.0 as f64 * scale),
            round_half_up(size.1 as f64 * scale),
        )
    } else {
        size
    }
}

fn round_half_up(value: f64) -> u32 {
    // JS Math.round: half rounds toward +Infinity.
    (value + 0.5).floor().max(0.0) as u32
}

/// `shrinkPng` (lines 614-634).
pub async fn shrink_png(
    cdp: &(impl CdpSession + ?Sized),
    png: &str,
    scale: f64,
) -> Result<String, Error> {
    let (width, height) = png_size(png);
    let frame_tree = cdp.get_frame_tree().await?;
    let frame_id = extract_frame_id(&frame_tree);
    let execution_context_id = cdp
        .create_isolated_world(&frame_id, "t3-preview-screenshot")
        .await?;
    let result = cdp
        .call_function_on(
            SHRINK_PNG,
            execution_context_id,
            vec![
                serde_json::json!(png),
                serde_json::json!(round_half_up(f64::from(width) * scale)),
                serde_json::json!(round_half_up(f64::from(height) * scale)),
            ],
        )
        .await?;
    if result.exception_details {
        return Err(Error {
            name: "Error".into(),
            message: "The snapshot could not shrink its screenshot.".into(),
        });
    }
    match result.value {
        Some(serde_json::Value::String(s)) => Ok(s),
        _ => Err(Error {
            name: "Error".into(),
            message: "The snapshot could not shrink its screenshot.".into(),
        }),
    }
}

fn extract_frame_id(frame_tree_json: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(frame_tree_json) else {
        return String::new();
    };
    value
        .get("frameTree")
        .and_then(|t| t.get("frame"))
        .and_then(|f| f.get("id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// `VALUE_TOO_LONG` (line 311).
pub const VALUE_TOO_LONG: &str =
    "A password field holds a value too long to hide, so no snapshot was taken.";

pub fn value_too_long_error() -> ServerBrowserOperationError {
    ServerBrowserOperationError::new("PreviewAutomationExecutionError", VALUE_TOO_LONG)
}

/// `isTimeout` (line 309): `cause instanceof Error && cause.name === "TimeoutError"`.
pub fn is_timeout(cause: &Error) -> bool {
    cause.name == "TimeoutError"
}

/// `frameUnanswered` (lines 302-307); `FRAME_ANSWER_MS` lives in part 1.
pub fn frame_unanswered() -> ServerBrowserOperationError {
    ServerBrowserOperationError::with_detail(
        "PreviewAutomationTimeoutError",
        &format!(
            "A frame on the page didn't answer within {}ms, so its content couldn't be checked for hidden values. Try the snapshot again.",
            super::FRAME_ANSWER_MS
        ),
        Some(json!({ "timeoutMs": super::FRAME_ANSWER_MS, "pendingStages": ["frames"] })),
    )
}

/// The forms hidden values can take in a page's text (`dottedPattern`).
#[derive(Debug, Clone)]
pub struct Dotted {
    /// Finds where a form may start. The `regex` crate has no lookaround for the word boundaries.
    pattern: Regex,
    /// Longest first, so a form inside another never leaves the rest showing. The flag marks forms
    /// of short values, which only count as whole words to avoid masking unrelated text.
    forms: Vec<(String, bool)>,
}

impl Dotted {
    fn matches(&self, text: &str) -> Vec<Range<usize>> {
        let mut found = Vec::new();
        let mut at = 0;
        while let Some(start) = self.pattern.find_at(text, at).map(|found| found.start()) {
            let (before, rest) = text.split_at(start);
            let after_word = before.chars().next_back().is_some_and(is_word_char);
            let form = self.forms.iter().find(|(form, word)| {
                rest.strip_prefix(form.as_str()).is_some_and(|after| {
                    !word || !(after_word || after.chars().next().is_some_and(is_word_char))
                })
            });
            at = match form {
                Some((form, _)) => {
                    found.push(start..start + form.len());
                    start + form.len()
                }
                None => start + rest.chars().next().map_or(1, char::len_utf8),
            };
        }
        found
    }

    pub fn mask(&self, text: &str) -> String {
        self.mask_except(text, |_| false)
    }

    fn mask_except(&self, text: &str, kept: impl Fn(&Range<usize>) -> bool) -> String {
        let mut masked = String::with_capacity(text.len());
        let mut at = 0;
        for found in self.matches(text) {
            masked.push_str(&text[at..found.start]);
            at = found.end;
            masked.push_str(if kept(&found) {
                &text[found]
            } else {
                MASKED_VALUE
            });
        }
        masked.push_str(&text[at..]);
        masked
    }
}

/// `dottedPattern`: `None` without values, `VALUE_TOO_LONG` when the pattern gets too big.
pub fn dotted_pattern(values: &[String]) -> Result<Option<Dotted>, ServerBrowserOperationError> {
    let mut forms: Vec<(String, bool)> = Vec::new();
    for value in values.iter().filter(|value| !value.is_empty()) {
        let json = serde_json::to_string(value).unwrap_or_default();
        let word = value.encode_utf16().count() < 4;
        for form in [value.clone(), strip_json_quotes(&json), quoted_form(value)] {
            let doubled = form.replace('\'', "''");
            for form in [form, doubled] {
                if !forms.iter().any(|known| known.0 == form && known.1 == word) {
                    forms.push((form, word));
                }
            }
        }
    }
    if forms.is_empty() {
        return Ok(None);
    }
    forms.sort_by_key(|(form, _)| std::cmp::Reverse(form.encode_utf16().count()));
    let sources: Vec<String> = forms
        .iter()
        .map(|(form, _)| escape_regex_literal(form))
        .collect();
    let pattern = Regex::new(&sources.join("|")).map_err(|_| value_too_long_error())?;
    Ok(Some(Dotted { pattern, forms }))
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn strip_json_quotes(json: &str) -> String {
    json.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(json)
        .to_owned()
}

fn quoted_form(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if matches!(ch, '\\' | '"' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t') || ch.is_control() {
            let encoded = serde_json::to_string(&ch.to_string()).unwrap_or_default();
            let inner = strip_json_quotes(&encoded);
            if matches!(ch, '\\' | '"' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t') {
                out.push_str(&inner);
            } else {
                out.push_str(&format!("\\x{:02x}", ch as u32));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn escape_regex_literal(form: &str) -> String {
    let mut out = String::new();
    for ch in form.chars() {
        if matches!(
            ch,
            '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Playwright's tree lines (line 461-462). Recognize only its attributes so
/// name text cannot spoof them.
fn tree_line_regex() -> Option<Regex> {
    Regex::new(r##"^(\s*- '?[^\s\"':]+)( \"(?:[^\"\\]|\\.)*\"| \/(?:.*?\/)?)?((?: \[(?:active|checked(?:=mixed)?|disabled|expanded|level=\d+|pressed(?:=mixed)?|selected|ref=(?:f\d+)?e\d+|cursor=pointer|box=-?\d+,-?\d+,\d+,\d+)\])*'?)(:.*)?$"##).ok()
}

/// Preserve roles and attributes so refs work; unquoted /.../ names can make
/// matches cross boundaries (`maskTree`, lines 465-478).
pub fn mask_tree(tree: &str, dotted: &Dotted) -> String {
    let pattern = tree_line_regex();
    tree.split('\n')
        .map(|line| {
            let (name_end, attrs_end, line_end) =
                match pattern.as_ref().and_then(|p| p.captures(line)) {
                    Some(caps) => {
                        let name = caps.get(1).map(|m| m.end()).unwrap_or(0);
                        let attrs = caps.get(2).map(|m| m.end()).unwrap_or(name);
                        let end = caps.get(3).map(|m| m.end()).unwrap_or(attrs);
                        (name, attrs, end)
                    }
                    None => (0, 0, 0),
                };
            dotted.mask_except(line, |found| {
                found.end <= name_end || (found.start >= attrs_end && found.end <= line_end)
            })
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `SnapshotInput` (lines 636-645) — page/CDP fields stay generic until
/// part 1 gains the Playwright surface; console/network/actionTimeline are
/// contract payloads carried as `Value` records.
#[derive(Debug, Clone)]
pub struct SnapshotInput {
    pub render_scale: f64,
    pub render_at_display: bool,
    pub full_screenshot: Option<bool>,
    pub console_entries: Vec<serde_json::Value>,
    pub network_entries: Vec<serde_json::Value>,
    pub action_timeline: Vec<serde_json::Value>,
}

/// `namedTargetTimeout` (lines 835-866). `count` is injected because the
/// part-1 `Locator` trait has no `count` yet; callers pass the locator's
/// 250ms-capped count or `None` for "unknown".
pub fn named_target_timeout(
    selector: Option<&str>,
    cause: &Error,
    count: Option<usize>,
) -> ServerBrowserOperationError {
    if cause.name != "TimeoutError" {
        return ServerBrowserOperationError::new("PreviewAutomationExecutionError", &cause.message);
    }
    let selector_json = serde_json::to_string(&selector.unwrap_or("")).unwrap_or_default();
    let target = if selector_json.chars().count() > MAX_TARGET_CHARS {
        format!(
            "{}...",
            selector_json
                .chars()
                .take(MAX_TARGET_CHARS)
                .collect::<String>()
        )
    } else {
        selector_json.clone()
    };
    let reason = match count {
        None => format!(
            "The click may have happened; check the page before retrying. Whether {target} still matches an element is unknown."
        ),
        Some(0) => format!(
            "The click may have happened and removed its target or navigated; check the page before retrying. No element matches {target} after the timeout; take a fresh snapshot and use its locator."
        ),
        Some(_) => format!(
            "The click may have happened; check the page before retrying. {target} still matches an element after the timeout."
        ),
    };
    let message = with_actionability_reason(&reason, cause);
    // The warning leads and the target is capped, so a reply cut short still carries the warning:
    // the TS prepends via withActionabilityReason(reason, cause) keeping `reason` as the message
    // start; here `detail.reason` must equal the full message.
    ServerBrowserOperationError::with_detail(
        "PreviewAutomationTimeoutError",
        &message,
        Some(json!({ "reason": message })),
    )
}

/// `FocusCandidate` (lines 895-905) — the page-side shape
/// `focusTextTarget` is serialized against; only the fields the predicate
/// reads are modeled.
#[derive(Debug, Clone, Default)]
pub struct FocusCandidate {
    pub tag_name: String,
    pub input_type: Option<String>,
    pub disabled: bool,
    pub read_only: bool,
    pub is_content_editable: bool,
    pub shadow_active: Option<Box<FocusCandidate>>,
    pub has_focus_method: bool,
    pub root_active_is_self: bool,
    pub root_active_is_contained: bool,
    pub shadow_root: Option<Box<FocusCandidate>>,
}

const NON_TEXT_TYPES: [&str; 10] = [
    "button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit",
];

/// `focusTextTarget` (lines 908-942) without the browser: descend shadow
/// roots for the no-target case, reject frame-like tags, require an
/// enabled focused text control, then report whether the root's active
/// element is the element or is contained by it. The `focus?.()` side
/// effect is modeled by `has_focus_method` + the caller performing it;
/// `focus_called` in tests stands in for the call.
pub fn focus_text_target(
    target: Option<&FocusCandidate>,
    document_active: Option<&FocusCandidate>,
) -> bool {
    let mut element: Option<&FocusCandidate> = target;
    if target.is_none() {
        element = document_active;
        while let Some(inner) = element
            .and_then(|e| e.shadow_active.as_deref())
            .or_else(|| {
                element
                    .and_then(|e| e.shadow_root.as_deref())
                    .and_then(|r| r.shadow_active.as_deref())
            })
        {
            element = Some(inner);
        }
        // Focus inside a frame cannot be checked from here, and an editable frame would pass as contentEditable.
        if let Some(el) = element
            && matches!(
                el.tag_name.as_str(),
                "IFRAME" | "FRAME" | "FENCEDFRAME" | "OBJECT" | "EMBED"
            )
        {
            return false;
        }
    }
    let Some(element) = element else { return false };
    // Require an enabled, focused text target to avoid losing input or sending it to the previous field.
    let non_text = NON_TEXT_TYPES.contains(&element.input_type.as_deref().unwrap_or("text"));
    let text_control = element.tag_name == "TEXTAREA" || (element.tag_name == "INPUT" && !non_text);
    if !(text_control || element.is_content_editable) || element.disabled || element.read_only {
        return false;
    }
    element.root_active_is_self || element.root_active_is_contained
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn b64(bytes: &[u8]) -> String {
        encode_base64(bytes)
    }

    #[test]
    fn jpeg_size_reads_valid_and_rejects_invalid_frames() {
        // TS test case: frame [0xff,0xd8,0xff,0xc0,0,7,8,0,24,0,32] -> {width:32,height:24}
        let frame = [0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 24, 0, 32];
        assert_eq!(jpeg_size(&b64(&frame)).unwrap(), (32, 24));
        for bytes in [
            vec![],
            vec![0xff, 0xd8, 0xff, 0xe1, 0, 20, 1],
            frame[..frame.len() - 1].to_vec(),
            vec![0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 0, 0, 32],
            vec![0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 24, 0, 0],
        ] {
            let err = jpeg_size(&b64(&bytes)).unwrap_err();
            assert_eq!(err.message, "Invalid JPEG screenshot.");
        }
    }

    #[test]
    fn png_size_and_scaled_size() {
        let mut png = vec![0_u8; 24];
        png[16..20].copy_from_slice(&800_u32.to_be_bytes());
        png[20..24].copy_from_slice(&600_u32.to_be_bytes());
        assert_eq!(png_size(&b64(&png)), (800, 600));
        assert_eq!(scaled_size((800, 600), 0.5), (400, 300));
        assert_eq!(scaled_size((800, 600), 1.0), (800, 600));
        // Math.round(2.5) == 3, Math.round(3.5) == 4 (half toward +Infinity).
        assert_eq!(scaled_size((5, 7), 0.5), (3, 4));
    }

    #[test]
    fn dotted_pattern_masks_values_and_word_boundaries() {
        let long = dotted_pattern(&["hunter2secret".to_owned()])
            .expect("pattern")
            .expect("some");
        assert_eq!(
            long.mask("the password is hunter2secretly ok"),
            "the password is ••••••••ly ok"
        );
        let short = dotted_pattern(&["ab".to_owned()])
            .expect("pattern")
            .expect("some");
        assert_eq!(short.mask("ab cab ab_ (ab)"), "•••••••• cab ab_ (••••••••)");
        // In a tree line the name segment is kept; only matches outside it
        // mask, and only with clean word boundaries (`xabx` touches word
        // chars on both sides so it stays verbatim).
        assert_eq!(mask_tree("- ab: ab xabx", &short), "- ab: •••••••• xabx");
        assert!(dotted_pattern(&[]).expect("empty").is_none());
        let masked = mask_tree("- textbox \"hunter2secret\":", &long);
        assert_eq!(masked, "- textbox \"••••••••\":");
    }

    struct FakeCdp;
    impl CdpSession for FakeCdp {
        fn get_frame_tree<'a>(
            &'a self,
        ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + 'a>> {
            Box::pin(async { Ok(r#"{"frameTree":{"frame":{"id":"F1"}}}"#.to_owned()) })
        }
        fn create_isolated_world<'a>(
            &'a self,
            frame_id: &'a str,
            world_name: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<i64, Error>> + Send + 'a>> {
            Box::pin(async move {
                assert_eq!(frame_id, "F1");
                assert_eq!(world_name, "t3-preview-screenshot");
                Ok(42)
            })
        }
        fn call_function_on<'a>(
            &'a self,
            function_declaration: &'a str,
            execution_context_id: i64,
            _args: Vec<serde_json::Value>,
        ) -> Pin<Box<dyn Future<Output = Result<CdpCallResult, Error>> + Send + 'a>> {
            Box::pin(async move {
                assert!(function_declaration.contains("createImageBitmap"));
                assert_eq!(execution_context_id, 42);
                Ok(CdpCallResult {
                    value: Some(serde_json::json!("QUJD")),
                    exception_details: false,
                })
            })
        }
    }

    #[tokio::test]
    async fn shrink_png_happy_path_and_exception() {
        assert_eq!(
            shrink_png(&FakeCdp, &b64(&[0_u8; 24]), 0.5)
                .await
                .expect("shrunk"),
            "QUJD"
        );
        struct Boom;
        impl CdpSession for Boom {
            fn get_frame_tree<'a>(
                &'a self,
            ) -> Pin<Box<dyn Future<Output = Result<String, Error>> + Send + 'a>> {
                Box::pin(async { Ok(r#"{"frameTree":{"frame":{"id":"F1"}}}"#.to_owned()) })
            }
            fn create_isolated_world<'a>(
                &'a self,
                _: &'a str,
                _: &'a str,
            ) -> Pin<Box<dyn Future<Output = Result<i64, Error>> + Send + 'a>> {
                Box::pin(async { Ok(1) })
            }
            fn call_function_on<'a>(
                &'a self,
                _: &'a str,
                _: i64,
                _: Vec<serde_json::Value>,
            ) -> Pin<Box<dyn Future<Output = Result<CdpCallResult, Error>> + Send + 'a>>
            {
                Box::pin(async {
                    Ok(CdpCallResult {
                        value: None,
                        exception_details: true,
                    })
                })
            }
        }
        let err = shrink_png(&Boom, &b64(&[0_u8; 24]), 1.0).await.unwrap_err();
        assert_eq!(err.message, "The snapshot could not shrink its screenshot.");
    }

    #[test]
    fn named_target_timeout_messages() {
        let cause = Error {
            name: "TimeoutError".into(),
            message: "Timeout 500ms exceeded.\n- element is not visible".into(),
        };
        let zero = named_target_timeout(Some(".gone"), &cause, Some(0));
        assert!(
            zero.message
                .contains("No element matches \".gone\" after the timeout")
        );
        assert!(
            zero.message
                .contains("Playwright last saw: element is not visible.")
        );
        let some = named_target_timeout(Some("button"), &cause, Some(2));
        assert!(
            some.message
                .contains("\"button\" still matches an element after the timeout")
        );
        let unknown = named_target_timeout(Some("button"), &cause, None);
        assert!(
            unknown
                .message
                .contains("still matches an element is unknown")
        );
        let other = named_target_timeout(
            Some("button"),
            &Error {
                name: "Error".into(),
                message: "boom".into(),
            },
            Some(0),
        );
        assert_eq!(other.message, "boom");
    }

    #[test]
    fn focus_text_target_rules() {
        let text = FocusCandidate {
            tag_name: "INPUT".into(),
            input_type: Some("text".into()),
            has_focus_method: true,
            root_active_is_self: true,
            ..Default::default()
        };
        assert!(focus_text_target(Some(&text), None));
        let button = FocusCandidate {
            tag_name: "INPUT".into(),
            input_type: Some("button".into()),
            root_active_is_self: true,
            ..Default::default()
        };
        assert!(!focus_text_target(Some(&button), None));
        let disabled = FocusCandidate {
            tag_name: "TEXTAREA".into(),
            disabled: true,
            root_active_is_self: true,
            ..Default::default()
        };
        assert!(!focus_text_target(Some(&disabled), None));
        let editable = FocusCandidate {
            tag_name: "DIV".into(),
            is_content_editable: true,
            root_active_is_contained: true,
            ..Default::default()
        };
        assert!(focus_text_target(Some(&editable), None));
        assert!(!focus_text_target(None, None));
        let iframe = FocusCandidate {
            tag_name: "IFRAME".into(),
            ..Default::default()
        };
        assert!(!focus_text_target(None, Some(&iframe)));
    }
}
