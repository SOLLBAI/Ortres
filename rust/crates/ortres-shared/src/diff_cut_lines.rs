pub fn cut_line_note(omitted_characters: u64) -> String {
    let n = crate::js_text::en_us_integer(omitted_characters);
    format!(" …[{n} more characters]")
}

fn is_note_pattern(s: &str) -> bool {
    if !s.starts_with(" …[") {
        return false;
    }
    if !s.ends_with(" more characters]") {
        return false;
    }
    let inner = &s[" …[".len()..s.len() - " more characters]".len()];
    if inner.is_empty() {
        return false;
    }
    for c in inner.chars() {
        if !(c.is_ascii_digit() || c == ',') {
            return false;
        }
    }
    true
}

/// Where the note starts, past its leading space, as a **byte** offset into `line`.
/// TypeScript returns a UTF-16 index; Rust callers slice `&str`, so this port returns bytes on purpose.
pub fn cut_line_note_start(line: &str) -> Option<usize> {
    if !line.ends_with(" more characters]") {
        return None;
    }
    for i in 0..line.len() {
        if !line.is_char_boundary(i) {
            continue;
        }
        let slice = &line[i..];
        if is_note_pattern(slice) {
            return Some(i + 1);
        }
    }
    None
}

pub fn has_cut_lines(patch: &str) -> bool {
    let mut start = 0;
    let chars: Vec<char> = patch.chars().collect();
    let mut i = 0;
    while i <= chars.len() {
        let is_end = i == chars.len();
        let is_sep = if !is_end {
            let c = chars[i];
            c == '\n' || c == '\r' || c == '\u{2028}' || c == '\u{2029}'
        } else {
            false
        };
        if is_end || is_sep {
            let piece: String = chars[start..i].iter().collect();
            if is_note_piece_end(&piece) {
                return true;
            }
            if is_end {
                break;
            }
            start = i + 1;
        }
        i += 1;
    }
    false
}

fn is_note_piece_end(piece: &str) -> bool {
    for i in 0..piece.len() {
        if !piece.is_char_boundary(i) {
            continue;
        }
        let slice = &piece[i..];
        if is_note_pattern(slice) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn note() {
        assert_eq!(cut_line_note(5), " …[5 more characters]");
        assert_eq!(cut_line_note(12345), " …[12,345 more characters]");
        assert_eq!(cut_line_note(1000000), " …[1,000,000 more characters]");
    }

    #[test]
    fn start() {
        assert_eq!(
            cut_line_note_start("+const x = 1; …[12,345 more characters]"),
            Some(14)
        );
        assert_eq!(cut_line_note_start("+x …[5 more characters]"), Some(3));
        assert_eq!(cut_line_note_start(" …[5 more characters]"), Some(1));
        assert_eq!(
            cut_line_note_start("a …[1 more characters] …[2 more characters]"),
            Some(25)
        );
        assert_eq!(cut_line_note_start("+x more characters]"), None);
        assert_eq!(cut_line_note_start("+x …[ more characters]"), None);
        assert_eq!(cut_line_note_start("+x…[5 more characters]"), None);
        assert_eq!(cut_line_note_start("+x …[1a more characters]"), None);
        assert_eq!(cut_line_note_start("+é …[5 more characters]"), Some(4));
    }

    #[test]
    fn has() {
        assert!(has_cut_lines("a\n+x …[5 more characters]\nb"));
        assert!(!has_cut_lines("a\n+x …[5 more characters] tail\nb"));
        assert!(!has_cut_lines(""));
    }
}
