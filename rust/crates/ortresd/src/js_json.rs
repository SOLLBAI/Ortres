//! Reads stored JSON that JavaScript wrote. `JSON.stringify` writes half an emoji, as cut text
//! can end in, as a lone surrogate escape such as `\ud83d`. `JSON.parse` reads it back, but a
//! Rust string cannot hold it. [`hide`] swaps each for a marker Rust can hold and
//! [`Hidden::show`] puts it back, so text rewritten through Rust keeps every character.

use serde_json::Value;
use std::borrow::Cow;

/// Noncharacters, which JavaScript never writes for text of its own.
const OPEN: char = '\u{fdd0}';
const CLOSE: char = '\u{fdd1}';

fn unit(bytes: &[u8]) -> Option<u32> {
    let [b'\\', b'u', digits @ ..] = bytes.get(..6)? else {
        return None;
    };
    u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// JSON texts whose lone surrogate escapes are markers.
pub struct Hidden<'a, const N: usize> {
    pub texts: [Cow<'a, str>; N],
    marked: bool,
}

impl<const N: usize> Hidden<'_, N> {
    /// Undoes [`hide`] on JSON text written from its texts.
    pub fn show(&self, text: String) -> String {
        if !self.marked {
            return text;
        }
        text.replace(OPEN, "\\u").replace(CLOSE, "")
    }
}

/// `None` when a marker could be mistaken for text already there.
pub fn hide<const N: usize>(texts: [&str; N]) -> Option<Hidden<'_, N>> {
    let mut readable = true;
    let hidden = texts.map(|text| {
        mark(text).unwrap_or_else(|| {
            readable = false;
            Cow::Borrowed(text)
        })
    });
    let marked = hidden.iter().any(|text| matches!(text, Cow::Owned(_)));
    let mistakable = marked && texts.iter().any(|text| text.contains([OPEN, CLOSE]));
    (readable && !mistakable).then_some(Hidden {
        texts: hidden,
        marked,
    })
}

/// `text` with every lone surrogate escape as a marker.
fn mark(text: &str) -> Option<Cow<'_, str>> {
    let bytes = text.as_bytes();
    let mut hidden = String::new();
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = text.get(at..).and_then(|rest| rest.find('\\')) {
        at += found;
        let Some(first) = bytes.get(at..).and_then(unit) else {
            // Another escape: skip what it escapes, so `\\ud83d` is not read as one.
            at += 1 + text
                .get(at + 1..)
                .and_then(|rest| rest.chars().next())
                .map_or(0, char::len_utf8);
            continue;
        };
        let paired = (0xd800..0xdc00).contains(&first)
            && bytes
                .get(at + 6..)
                .and_then(unit)
                .is_some_and(|second| (0xdc00..0xe000).contains(&second));
        if paired {
            at += 12;
            continue;
        }
        if (0xd800..0xe000).contains(&first) {
            hidden.push_str(text.get(copied..at)?);
            hidden.push(OPEN);
            hidden.push_str(text.get(at + 2..at + 6)?);
            hidden.push(CLOSE);
            copied = at + 6;
        }
        at += 6;
    }
    if copied == 0 {
        return Some(Cow::Borrowed(text));
    }
    hidden.push_str(text.get(copied..)?);
    Some(Cow::Owned(hidden))
}

/// `JSON.parse`, with half an emoji read as U+FFFD.
pub fn parse(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let hidden = hide([text])?;
    let [marked] = &hidden.texts;
    let mut readable = String::with_capacity(marked.len());
    for (index, part) in marked.split(OPEN).enumerate() {
        if index == 0 {
            readable.push_str(part);
        } else {
            readable.push('\u{fffd}');
            readable.push_str(part.split_once(CLOSE)?.1);
        }
    }
    serde_json::from_str(&readable).ok()
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn carries_half_an_emoji_through_a_rewrite() {
        for text in [
            r#"{"a":"cut \ud83d","\udc00":"\uD83D\uD83D"}"#,
            r#"["\ud83dA","\\ud83d","\\\ud83d"]"#,
        ] {
            assert!(serde_json::from_str::<Value>(text).is_err());
            let hidden = hide([text]).expect("hidden");
            let value: Value = serde_json::from_str(&hidden.texts[0]).expect("parses");
            assert_eq!(hidden.show(value.to_string()), text);
        }
    }

    #[test]
    fn leaves_other_text_alone() {
        for text in [
            r#""\ud83d\ude00 \u00e9 \\ud83d \n""#,
            "plain",
            r"\",
            r"\u12",
        ] {
            let hidden = hide([text]).expect("hidden");
            assert_eq!(hidden.texts, [text]);
            assert_eq!(hidden.show(text.to_string()), text);
        }
        let marker = "\"\u{fdd0}\"";
        let kept = hide([marker]).expect("hidden").show(marker.to_string());
        assert_eq!(kept, marker);
        assert!(hide([marker, r#""\ud83d""#]).is_none());
    }

    #[test]
    fn parses_half_an_emoji_as_a_replacement_character() {
        assert_eq!(
            parse(r#"[{"label":"cut \ud83d"}]"#),
            Some(json!([{ "label": "cut \u{fffd}" }]))
        );
        assert_eq!(parse("{"), None);
    }
}
