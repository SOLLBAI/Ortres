#![allow(dead_code)]

pub const PASTED_TEXT_ATTACHMENT_THRESHOLD_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PastedTextDisposition {
    Attachment,
    Inline,
}

/// The fields of the DOM `KeyboardEvent` the TS reads.
#[derive(Debug, Clone, Default)]
pub struct PasteKeyEvent {
    pub key: String,
    pub code: Option<String>,
    /// `metaKey`
    pub meta_key: bool,
    /// `ctrlKey`
    pub ctrl_key: bool,
    /// `altKey`
    pub alt_key: bool,
    /// `shiftKey`
    pub shift_key: bool,
}

/// Non-Latin layouts (Cyrillic, Greek) report the typed letter; fall back to the physical key.
fn is_v_key(event: &PasteKeyEvent) -> bool {
    let key = event.key.to_lowercase();
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), None) if letter.is_ascii_lowercase() => key == "v",
        _ => event.code.as_deref() == Some("KeyV"),
    }
}

pub fn is_paste_as_text_shortcut(event: &PasteKeyEvent, mac_platform: bool) -> bool {
    is_v_key(event)
        && event.shift_key
        && !event.alt_key
        && if mac_platform {
            event.meta_key && !event.ctrl_key
        } else {
            event.ctrl_key && !event.meta_key
        }
}

/// The threshold is byte-based: character counts substantially understate the
/// context cost of some Unicode-heavy clipboard contents.
pub fn pasted_text_disposition(
    text: &str,
    can_attach: bool,
    bypass_auto_attachment: bool,
    would_exceed_input_limit: bool,
) -> PastedTextDisposition {
    if bypass_auto_attachment || !can_attach || text.is_empty() {
        return PastedTextDisposition::Inline;
    }
    if would_exceed_input_limit
        || text.encode_utf16().count() >= PASTED_TEXT_ATTACHMENT_THRESHOLD_BYTES
        || text.len() >= PASTED_TEXT_ATTACHMENT_THRESHOLD_BYTES
    {
        PastedTextDisposition::Attachment
    } else {
        PastedTextDisposition::Inline
    }
}

pub fn next_pasted_text_file_name(existing_names: &[&str]) -> String {
    let names: Vec<String> = existing_names
        .iter()
        .map(|name| name.to_lowercase())
        .collect();
    let is_taken = |candidate: &str| names.iter().any(|name| name == candidate);
    if !is_taken("pasted-text.txt") {
        return "pasted-text.txt".to_owned();
    }
    let mut sequence = 2usize;
    loop {
        let candidate = format!("pasted-text-{sequence}.txt");
        if !is_taken(&candidate) {
            return candidate;
        }
        sequence += 1;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSelectionReplacement {
    pub value: String,
    /// UTF-16 code units.
    pub cursor: usize,
}

/// `start`/`end` are UTF-16 code unit offsets and may be out of range or negative, as in TS.
pub fn replace_text_selection(
    value: &str,
    start: i64,
    end: i64,
    text: &str,
) -> TextSelectionReplacement {
    let units: Vec<u16> = value.encode_utf16().collect();
    let len = units.len() as i64;
    let s = start.clamp(0, len);
    let e = std::cmp::max(s, std::cmp::min(len, end));
    let start_index = s as usize;
    let end_index = e as usize;
    let replacement: Vec<u16> = text.encode_utf16().collect();
    let cursor = start_index + replacement.len();
    let mut result =
        Vec::with_capacity(start_index + replacement.len() + (units.len() - end_index));
    result.extend_from_slice(&units[..start_index]);
    result.extend_from_slice(&replacement);
    result.extend_from_slice(&units[end_index..]);
    TextSelectionReplacement {
        value: String::from_utf16_lossy(&result),
        cursor,
    }
}

/// All lengths and offsets are UTF-16 code units.
pub fn would_text_paste_exceed_limit(
    value_length: i64,
    start: i64,
    end: i64,
    text_length: i64,
    max_length: i64,
) -> bool {
    let s = start.clamp(0, value_length);
    let e = std::cmp::max(s, std::cmp::min(value_length, end));
    (value_length as i128) - ((e - s) as i128) + (text_length as i128) > (max_length as i128)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn chord(key: &str, code: Option<&str>) -> PasteKeyEvent {
        PasteKeyEvent {
            key: key.to_owned(),
            code: code.map(str::to_owned),
            ctrl_key: true,
            shift_key: true,
            ..PasteKeyEvent::default()
        }
    }

    #[test]
    fn recognises_paste_as_text_on_non_mac_keyboards() {
        assert!(is_paste_as_text_shortcut(&chord("М", Some("KeyV")), false));
        assert!(!is_paste_as_text_shortcut(&chord("k", Some("KeyV")), false));
        assert!(is_paste_as_text_shortcut(
            &chord("V", Some("Period")),
            false
        ));
        assert!(!is_paste_as_text_shortcut(&chord("М", None), false));
        assert!(is_paste_as_text_shortcut(
            &chord("Enter", Some("KeyV")),
            false
        ));
    }

    #[test]
    fn requires_the_platform_modifier_without_the_other_one() {
        let mut event = chord("v", None);
        assert!(!is_paste_as_text_shortcut(&event, true));

        event.meta_key = true;
        event.ctrl_key = false;
        assert!(is_paste_as_text_shortcut(&event, true));

        event.alt_key = true;
        assert!(!is_paste_as_text_shortcut(&event, true));

        let mut without_shift = chord("v", None);
        without_shift.shift_key = false;
        assert!(!is_paste_as_text_shortcut(&without_shift, false));

        let mut with_meta = chord("v", None);
        with_meta.meta_key = true;
        assert!(!is_paste_as_text_shortcut(&with_meta, false));
    }

    #[test]
    fn chooses_inline_or_attachment_from_the_flags() {
        assert_eq!(
            pasted_text_disposition("hi", true, false, false),
            PastedTextDisposition::Inline
        );
        assert_eq!(
            pasted_text_disposition("", true, false, true),
            PastedTextDisposition::Inline
        );
        assert_eq!(
            pasted_text_disposition("hi", false, false, true),
            PastedTextDisposition::Inline
        );
        assert_eq!(
            pasted_text_disposition("hi", true, true, true),
            PastedTextDisposition::Inline
        );
        assert_eq!(
            pasted_text_disposition("hi", true, false, true),
            PastedTextDisposition::Attachment
        );
    }

    #[test]
    fn attaches_at_the_utf16_or_byte_threshold() {
        let disposition = |text: &str| pasted_text_disposition(text, true, false, false);
        assert_eq!(
            disposition(&"a".repeat(32768)),
            PastedTextDisposition::Attachment
        );
        assert_eq!(
            disposition(&"a".repeat(32767)),
            PastedTextDisposition::Inline
        );
        assert_eq!(
            disposition(&"é".repeat(16384)),
            PastedTextDisposition::Attachment
        );
        assert_eq!(
            disposition(&format!("{}a", "é".repeat(16383))),
            PastedTextDisposition::Inline
        );
        assert_eq!(
            disposition(&"😀".repeat(8192)),
            PastedTextDisposition::Attachment
        );
        assert_eq!(
            disposition(&format!("{}abc", "😀".repeat(8191))),
            PastedTextDisposition::Inline
        );
    }

    #[test]
    fn suggests_the_next_free_attachment_name() {
        assert_eq!(next_pasted_text_file_name(&[]), "pasted-text.txt");
        assert_eq!(
            next_pasted_text_file_name(&["Pasted-Text.TXT"]),
            "pasted-text-2.txt"
        );
        assert_eq!(
            next_pasted_text_file_name(&[
                "pasted-text.txt",
                "pasted-text-2.txt",
                "PASTED-TEXT-3.txt"
            ]),
            "pasted-text-4.txt"
        );
        assert_eq!(
            next_pasted_text_file_name(&["pasted-text-2.txt"]),
            "pasted-text.txt"
        );
    }

    #[test]
    fn replaces_the_selection_in_utf16_units() {
        assert_eq!(
            replace_text_selection("hello world", 6, 11, "there"),
            TextSelectionReplacement {
                value: "hello there".to_owned(),
                cursor: 11,
            }
        );
        assert_eq!(
            replace_text_selection("abc", -5, 99, "x"),
            TextSelectionReplacement {
                value: "x".to_owned(),
                cursor: 1,
            }
        );
        assert_eq!(
            replace_text_selection("abc", 2, 1, "XY"),
            TextSelectionReplacement {
                value: "abXYc".to_owned(),
                cursor: 4,
            }
        );
        assert_eq!(
            replace_text_selection("a😀b", 1, 3, "-"),
            TextSelectionReplacement {
                value: "a-b".to_owned(),
                cursor: 2,
            }
        );
        assert_eq!(
            replace_text_selection("a😀b", 2, 2, "é"),
            TextSelectionReplacement {
                value: "a\u{FFFD}é\u{FFFD}b".to_owned(),
                cursor: 3,
            }
        );
    }

    #[test]
    fn checks_the_input_limit_after_replacing_the_selection() {
        assert!(!would_text_paste_exceed_limit(10, 2, 5, 5, 12));
        assert!(would_text_paste_exceed_limit(10, 2, 5, 6, 12));
        assert!(would_text_paste_exceed_limit(10, 8, 100, 5, 12));
        assert!(would_text_paste_exceed_limit(10, -3, -1, 3, 12));
    }

    #[test]
    fn exposes_the_attachment_threshold() {
        assert_eq!(PASTED_TEXT_ATTACHMENT_THRESHOLD_BYTES, 32768);
    }
}
