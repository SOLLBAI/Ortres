const QUOTE: u8 = b'"';
const DELETE_CHARACTER: u32 = 0x7f;
const LOWEST_PRINTABLE: u32 = 0x20;

/// Include the a/ or b/ prefix in the quoted token, as Git does.
pub fn quote_git_patch_path(path: &str) -> String {
    let mut body = String::new();
    let mut quoting = false;
    for character in path.chars() {
        let escape: Option<&str> = match character {
            '"' => Some("\\\""),
            '\\' => Some("\\\\"),
            '\u{0007}' => Some("\\a"),
            '\u{0008}' => Some("\\b"),
            '\t' => Some("\\t"),
            '\n' => Some("\\n"),
            '\u{000b}' => Some("\\v"),
            '\u{000c}' => Some("\\f"),
            '\r' => Some("\\r"),
            _ => None,
        };
        if let Some(escape) = escape {
            body.push_str(escape);
            quoting = true;
            continue;
        }
        let code = character as u32;
        if code < LOWEST_PRINTABLE || code == DELETE_CHARACTER {
            body.push_str(&format!("\\{code:03o}"));
            quoting = true;
            continue;
        }
        body.push(character);
    }
    if quoting {
        format!("\"{body}\"")
    } else {
        path.to_string()
    }
}

fn named_escape(byte: u8) -> Option<u8> {
    match byte {
        b'"' => Some(0x22),
        b'\\' => Some(0x5c),
        b'a' => Some(0x07),
        b'b' => Some(0x08),
        b'f' => Some(0x0c),
        b'n' => Some(0x0a),
        b'r' => Some(0x0d),
        b't' => Some(0x09),
        b'v' => Some(0x0b),
        _ => None,
    }
}

// Octal escapes represent bytes; rejoin before UTF-8 decoding.
fn unescape_body(body: &str) -> String {
    if !body.contains('\\') {
        return body.to_string();
    }
    let input = body.as_bytes();
    let mut bytes: Vec<u8> = Vec::new();
    let mut at = 0;
    while at < input.len() {
        if input[at] != b'\\' {
            let Some(character) = body.get(at..).and_then(|rest| rest.chars().next()) else {
                break;
            };
            let end = at + character.len_utf8();
            if let Some(slice) = input.get(at..end) {
                bytes.extend_from_slice(slice);
            }
            at = end;
            continue;
        }
        let next_at = at + 1;
        let Some(&escaped) = input.get(next_at) else {
            bytes.push(0x5c);
            break;
        };
        if let Some(named) = named_escape(escaped) {
            bytes.push(named);
            at += 2;
            continue;
        }
        let octal = input.get(next_at..next_at + 3);
        if let Some(digits) = octal
            && digits.iter().all(|digit| (b'0'..=b'7').contains(digit))
        {
            let value = u16::from(digits[0] - b'0') * 64
                + u16::from(digits[1] - b'0') * 8
                + u16::from(digits[2] - b'0');
            bytes.push(value as u8);
            at += 4;
            continue;
        }
        let Some(character) = body.get(next_at..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        let mut buffer = [0u8; 4];
        bytes.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        at = next_at + character.len_utf8();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Unescape with or without quotes.
pub fn unquote_git_patch_path(token: &str) -> String {
    if token.len() >= 2
        && token.as_bytes()[0] == QUOTE
        && token.as_bytes()[token.len() - 1] == QUOTE
        && let Some(body) = token.get(1..token.len() - 1)
    {
        return unescape_body(body);
    }
    unescape_body(token)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn quotes_git_patch_paths() {
        assert_eq!(quote_git_patch_path("a/plain.txt"), "a/plain.txt");
        assert_eq!(quote_git_patch_path("a/with space.txt"), "a/with space.txt");
        assert_eq!(quote_git_patch_path("b/quote\"d"), r#""b/quote\"d""#);
        assert_eq!(quote_git_patch_path("a/back\\slash"), r#""a/back\\slash""#);
        assert_eq!(
            quote_git_patch_path("a/tab\tnew\nline"),
            r#""a/tab\tnew\nline""#
        );
        assert_eq!(
            quote_git_patch_path("a/bell\u{7}\u{8}\u{b}\u{c}\r"),
            r#""a/bell\a\b\v\f\r""#
        );
        assert_eq!(quote_git_patch_path("a/del\u{7f}"), r#""a/del\177""#);
        assert_eq!(quote_git_patch_path("a/ctl\u{1}"), r#""a/ctl\001""#);
        assert_eq!(quote_git_patch_path("a/héllo.txt"), "a/héllo.txt");
        assert_eq!(quote_git_patch_path("a/😀"), "a/😀");
    }

    #[test]
    fn unquotes_git_patch_paths() {
        assert_eq!(unquote_git_patch_path("\"a/tab\\tx\""), "a/tab\tx");
        assert_eq!(unquote_git_patch_path("a/plain"), "a/plain");
        assert_eq!(unquote_git_patch_path("\"a/h\\303\\251llo\""), "a/héllo");
        assert_eq!(unquote_git_patch_path("a/h\\303\\251llo"), "a/héllo");
        assert_eq!(unquote_git_patch_path("\"a/q\\\"x\\\\y\""), "a/q\"x\\y");
        assert_eq!(
            unquote_git_patch_path("\"a/\\a\\b\\f\\n\\r\\t\\v\""),
            "a/\u{7}\u{8}\u{c}\n\r\t\u{b}"
        );
        assert_eq!(unquote_git_patch_path("\"a/bad\\377x\""), "a/bad\u{fffd}x");
        assert_eq!(unquote_git_patch_path("\"a/trail\\\""), "a/trail\\");
        assert_eq!(unquote_git_patch_path("a/\\x41"), "a/x41");
        assert_eq!(unquote_git_patch_path("\"a/\\12\""), "a/12");
        assert_eq!(unquote_git_patch_path("\"\""), "");
        assert_eq!(unquote_git_patch_path("\""), "\"");
        assert_eq!(
            unquote_git_patch_path("\"\\357\\273\\277bom\""),
            "\u{feff}bom"
        );
        assert_eq!(unquote_git_patch_path("\"a/😀\\303\\251\""), "a/😀é");
        assert_eq!(unquote_git_patch_path("\"\\501\""), "A");
    }

    #[test]
    fn round_trips_quoted_paths() {
        for path in [
            "a/plain.txt",
            "a/with space.txt",
            "b/quote\"d",
            "a/back\\slash",
            "a/tab\tnew\nline",
            "a/bell\u{7}\u{8}\u{b}\u{c}\r",
            "a/del\u{7f}",
            "a/ctl\u{1}",
            "a/héllo.txt",
            "a/😀",
        ] {
            assert_eq!(unquote_git_patch_path(&quote_git_patch_path(path)), path);
        }
    }
}
