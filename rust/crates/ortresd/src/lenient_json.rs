#![allow(dead_code)]
use serde_json::Value;

fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'
            | '\u{2001}'
            | '\u{2002}'
            | '\u{2003}'
            | '\u{2004}'
            | '\u{2005}'
            | '\u{2006}'
            | '\u{2007}'
            | '\u{2008}'
            | '\u{2009}'
            | '\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn is_line_terminator(ch: char) -> bool {
    matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// Try to match a JS string literal starting at `i` in `chars`.
/// Returns Some(end_exclusive) if a closing `"` is found, None otherwise.
/// Implements `"(?:[^\"\\]|\\.)*"` but with `\\` escaping a next char that is not a line terminator.
fn string_literal_end(chars: &[char], i: usize) -> Option<usize> {
    if chars.get(i) != Some(&'"') {
        return None;
    }
    let mut j = i + 1;
    while j < chars.len() {
        let c = chars[j];
        if c == '"' {
            return Some(j + 1);
        }
        if c == '\\' {
            if j + 1 < chars.len() {
                let next = chars[j + 1];
                if is_line_terminator(next) {
                    return None;
                }
                j += 2;
            } else {
                return None;
            }
        } else {
            j += 1;
        }
    }
    None
}

fn strip_comments(input_chars: &[char]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < input_chars.len() {
        // Check for string literal at i
        if input_chars[i] == '"' {
            if let Some(end) = string_literal_end(input_chars, i) {
                // copy the literal
                for ch in input_chars.iter().skip(i).take(end - i) {
                    out.push(*ch);
                }
                i = end;
                continue;
            } else {
                // no match: copy the quote
                out.push('"');
                i += 1;
                continue;
            }
        }
        // Check for //
        if i + 1 < input_chars.len() && input_chars[i] == '/' && input_chars[i + 1] == '/' {
            // skip up to \r or \n or end
            i += 2;
            while i < input_chars.len() {
                let c = input_chars[i];
                if c == '\r' || c == '\n' {
                    break;
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        // Check for /*
        if i + 1 < input_chars.len() && input_chars[i] == '/' && input_chars[i + 1] == '*' {
            if let Some(close) = find_block_comment_end(input_chars, i + 2) {
                i = close;
                out.push(' ');
                continue;
            } else {
                out.push('/');
                i += 1;
                continue;
            }
        }
        out.push(input_chars[i]);
        i += 1;
    }
    out
}

fn find_block_comment_end(chars: &[char], start: usize) -> Option<usize> {
    let mut k = start;
    while k + 1 < chars.len() {
        if chars[k] == '*' && chars[k + 1] == '/' {
            return Some(k + 2);
        }
        k += 1;
    }
    None
}

/// Pass 1 + pass 2 combined as spec describes: pass 1 is strip_comments, pass 2 is strip_trailing_commas applied to pass1 result.
pub fn strip_lenient_json(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let pass1 = strip_comments(&chars);
    let pass1_chars: Vec<char> = pass1.chars().collect();
    strip_trailing_commas(&pass1_chars)
}

fn strip_trailing_commas(chars: &[char]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '"' {
            if let Some(end) = string_literal_end(chars, i) {
                for ch in chars.iter().skip(i).take(end - i) {
                    out.push(*ch);
                }
                i = end;
                continue;
            } else {
                out.push('"');
                i += 1;
                continue;
            }
        }
        if chars[i] == ',' {
            // look ahead: skip run of JS whitespace
            let mut j = i + 1;
            while j < chars.len() && is_js_whitespace(chars[j]) {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                // write the whitespace run and that bracket, drop comma
                for ch in chars.iter().skip(i + 1).take(j - i) {
                    out.push(*ch);
                }
                i = j + 1;
                continue;
            }
            out.push(',');
            i += 1;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `strip_lenient_json`, then `serde_json::from_str`. `None` when serde_json rejects the text.
pub fn parse_lenient_json(input: &str) -> Option<Value> {
    let stripped = strip_lenient_json(input);
    serde_json::from_str::<Value>(&stripped).ok()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn check_strip(input: &str, expected_strip: &str) {
        let got = strip_lenient_json(input);
        pretty_assertions::assert_eq!(got, expected_strip, "strip mismatch for input {:?}", input);
    }

    fn check_parse(input: &str, expected: Option<&str>) {
        let parsed = parse_lenient_json(input);
        match expected {
            None => assert!(
                parsed.is_none(),
                "expected fail but got {:?} for input {:?}",
                parsed,
                input
            ),
            Some(json_str) => {
                let expected_val: serde_json::Value = serde_json::from_str(json_str).unwrap();
                let got_str = serde_json::to_string(&parsed.unwrap()).unwrap();
                let expected_str = serde_json::to_string(&expected_val).unwrap();
                pretty_assertions::assert_eq!(
                    got_str,
                    expected_str,
                    "parse mismatch for input {:?}",
                    input
                );
            }
        }
    }

    #[test]
    fn lenient_json_strip_and_parse() {
        // #1
        check_strip("{\"a\": 1, // note\n \"b\": 2}", "{\"a\": 1,  \n \"b\": 2}");
        check_parse("{\"a\": 1, // note\n \"b\": 2}", Some(r#"{"a":1,"b":2}"#));
        // #2
        check_strip(
            "{\"url\": \"http://x.test/*y*/\", /* block\n comment */ \"n\": [1, 2, ],}",
            "{\"url\": \"http://x.test/*y*/\",   \"n\": [1, 2 ]}",
        );
        check_parse(
            "{\"url\": \"http://x.test/*y*/\", /* block\n comment */ \"n\": [1, 2, ],}",
            Some(r#"{"url":"http://x.test/*y*/","n":[1,2]}"#),
        );
        // #3
        check_strip("[1,\n  2,\n]", "[1,\n  2\n]");
        check_parse("[1,\n  2,\n]", Some("[1,2]"));
        // #4
        let input4 = "{\"s\": \"a\\\"//b\", \"t\": 1}";
        check_strip(input4, input4);
        check_parse(input4, Some(r#"{"s":"a\"//b","t":1}"#));
        // #5
        check_strip("{\"a\": [1,,]}", "{\"a\": [1,]}");
        check_parse("{\"a\": [1,,]}", None);
        // #6
        check_strip("/* unterminated", "/* unterminated");
        check_parse("/* unterminated", None);
        // #7
        let input7 = "{\"x\": \"\\u00e9 // not a comment\"}";
        check_strip(input7, input7);
        // Node parses \u00e9 inside string -> é
        check_parse(input7, Some(r#"{"x":"é // not a comment"}"#));
        // #8
        check_strip("\"open // c", "\"open  ");
        check_parse("\"open // c", None);
        // #9
        check_strip("{\"a\":1}// trailing", "{\"a\":1} ");
        check_parse("{\"a\":1}// trailing", Some(r#"{"a":1}"#));
        // #10 - u{2028} inside
        let input10 = "{\"a\":1,\u{2028}}";
        let strip10 = "{\"a\":1\u{2028}}";
        check_strip(input10, strip10);
        check_parse(input10, None);
        // #11
        check_strip("", "");
        check_parse("", None);
        // #12
        check_strip("  ", "  ");
        check_parse("  ", None);
        // #13 literal newline inside string
        let input13 = "{\"k\": \"line\nbreak\"}";
        check_strip(input13, input13);
        check_parse(input13, None);
    }

    #[test]
    fn duplicate_keys() {
        let val = parse_lenient_json("{\"a\":1,\"b\":2,\"a\":3}").unwrap();
        let s = serde_json::to_string(&val).unwrap();
        assert_eq!(s, "{\"a\":3,\"b\":2}");
    }

    #[test]
    fn lone_surrogate_and_big_exponent() {
        assert!(parse_lenient_json("\"\\ud800\"").is_none());
        assert!(parse_lenient_json("1e400").is_none());
    }
}
