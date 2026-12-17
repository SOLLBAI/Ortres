const ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS: usize = 80;
const PENDING_ATTACHMENT_THREAD_SEGMENT: &str = "pending";

/// JavaScript `String.prototype.trim` (U+0085 and U+200B are not whitespace there).
/// Mirrors `payload_scalars::js_trim` so this module builds without that crate module.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{D}'
                | '\u{20}'
                | '\u{A0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
        )
    })
}

/// `toSafeThreadAttachmentSegment`.
pub fn to_safe_thread_attachment_segment(thread_id: &str) -> Option<String> {
    let lowered = js_trim(thread_id).to_lowercase();

    // /[^a-z0-9_-]+/gi -> "-"
    let mut replaced = String::with_capacity(lowered.len());
    let mut in_separator = false;
    for c in lowered.chars() {
        let allowed = c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
        if allowed {
            replaced.push(c);
            in_separator = false;
        } else if !in_separator {
            replaced.push('-');
            in_separator = true;
        }
    }

    // /-+/g -> "-"
    let mut collapsed = String::with_capacity(replaced.len());
    let mut previous_dash = false;
    for c in replaced.chars() {
        if c == '-' {
            if !previous_dash {
                collapsed.push('-');
            }
            previous_dash = true;
        } else {
            collapsed.push(c);
            previous_dash = false;
        }
    }

    // /^[-_]+|[-_]+$/g -> ""
    let trimmed_edges = collapsed.trim_matches(|c| c == '-' || c == '_');
    let short: String = trimmed_edges
        .chars()
        .take(ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS)
        .collect();
    let segment = short.trim_end_matches(['-', '_']);
    if segment.is_empty() {
        return None;
    }
    if segment == PENDING_ATTACHMENT_THREAD_SEGMENT {
        Some(format!("_{PENDING_ATTACHMENT_THREAD_SEGMENT}"))
    } else {
        Some(segment.to_owned())
    }
}

fn is_uuid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, &byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `[a-z0-9_]+(?:-[a-z0-9_]+)*`, ASCII case-insensitive.
fn is_valid_thread_segment(segment: &str) -> bool {
    if segment.is_empty() {
        return false;
    }
    let mut part_len = 0usize;
    for &byte in segment.as_bytes() {
        if byte == b'-' {
            if part_len == 0 {
                return false;
            }
            part_len = 0;
        } else if byte.is_ascii_alphanumeric() || byte == b'_' {
            part_len += 1;
        } else {
            return false;
        }
    }
    part_len > 0
}

/// `parseThreadSegmentFromAttachmentId`.
pub fn parse_thread_segment_from_attachment_id(attachment_id: &str) -> Option<String> {
    let normalized = attachment_id.trim_start_matches(['/', '\\']);
    // Node runs NodePath.normalize here, which resolves "." and ".." (differently on Windows and
    // Linux). Real attachment ids have no "/", "\\" or ".", so any id that still has one is rejected.
    if normalized.is_empty()
        || normalized.starts_with("..")
        || normalized.contains(['/', '\\', '.', '\0'])
    {
        return None;
    }
    let bytes = normalized.as_bytes();

    // "uuid at the very end" first: <segment>-<uuid>
    if bytes.len() >= 2 + 36 {
        let uuid_start = bytes.len() - 36;
        if bytes[uuid_start - 1] == b'-' && is_uuid(&bytes[uuid_start..]) {
            let segment = &normalized[..uuid_start - 1];
            if is_valid_thread_segment(segment) {
                return Some(segment.to_ascii_lowercase());
            }
        }
    }

    // Then "<segment>-<uuid>-<ext>", ext 1..=10 ASCII alphanumerics at the end.
    for ext_len in 1..=10.min(bytes.len()) {
        let ext_start = bytes.len() - ext_len;
        let ext = &bytes[ext_start..];
        if !ext.iter().all(u8::is_ascii_alphanumeric) {
            break;
        }
        if ext_start == 0 || bytes[ext_start - 1] != b'-' {
            continue;
        }
        let uuid_end = ext_start - 1;
        if uuid_end < 36 + 2 {
            continue;
        }
        let uuid_start = uuid_end - 36;
        if bytes[uuid_start - 1] != b'-' || !is_uuid(&bytes[uuid_start..uuid_end]) {
            continue;
        }
        let segment = &normalized[..uuid_start - 1];
        if is_valid_thread_segment(segment) {
            return Some(segment.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    const U: &str = "0123abcd-4567-89ab-cdef-0123456789ab";
    const UU: &str = "0123ABCD-4567-89AB-CDEF-0123456789AB";

    #[test]
    fn turns_thread_ids_into_safe_segments() {
        let cases: &[(&str, Option<&str>)] = &[
            ("Thread_1", Some("thread_1")),
            ("  My Thread!! ", Some("my-thread")),
            ("--a--b__", Some("a-b")),
            ("pending", Some("_pending")),
            ("PENDING", Some("_pending")),
            ("!!!", None),
            ("", None),
            ("\u{65e5}\u{672c}", None),
            ("x__-y", Some("x__-y")),
            ("Ab-Cd", Some("ab-cd")),
            ("\u{130}stanbul", Some("i-stanbul")),
            ("a\u{1f600}b", Some("a-b")),
            ("_x_", Some("x")),
            ("a\tb", Some("a-b")),
        ];
        for (input, expected) in cases {
            assert_eq!(
                to_safe_thread_attachment_segment(input).as_deref(),
                *expected,
                "{input:?}"
            );
        }
        let long = "a".repeat(85);
        assert_eq!(
            to_safe_thread_attachment_segment(&long),
            Some("a".repeat(80))
        );
        let cut_dash = format!("{}-b", "a".repeat(79));
        assert_eq!(
            to_safe_thread_attachment_segment(&cut_dash),
            Some("a".repeat(79))
        );
    }

    #[test]
    fn reads_the_thread_segment_back_from_an_attachment_id() {
        let cases: Vec<(String, Option<&str>)> = vec![
            (format!("thread_1-{U}"), Some("thread_1")),
            (format!("Thread_1-{UU}-PNG"), Some("thread_1")),
            (format!("a-b-{U}"), Some("a-b")),
            (format!("a-b-{U}-abcdefghijk"), None),
            (format!("-{U}"), None),
            (format!("a--b-{U}"), None),
            (format!("x/{U}"), None),
            (format!("t-{U}.png"), None),
            (format!("../t-{U}"), None),
            (format!("t-{U}-"), None),
            ("t-0123abcd".to_owned(), None),
            (String::new(), None),
            (format!("/t-{U}"), Some("t")),
            (format!("t-{U}\u{0}"), None),
            (format!("\\t-{U}"), Some("t")),
            (format!("a\\t-{U}"), None),
            (format!("t-{U}-a1"), Some("t")),
            (format!("_x-{U}"), Some("_x")),
            (format!("a_-{U}"), Some("a_")),
            (format!("//t-{U}-jpg"), Some("t")),
            ("t-0123gbcd-4567-89ab-cdef-0123456789ab".to_owned(), None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                parse_thread_segment_from_attachment_id(&input).as_deref(),
                expected,
                "{input:?}"
            );
        }
    }
}
