//! JSON as JavaScript reads and writes it. `JSON.stringify` writes half an emoji, as cut text
//! can end in, as a lone surrogate escape such as `\ud83d`. `JSON.parse` reads it back, but a
//! Rust string cannot hold it. [`hide`] swaps each for a marker Rust can hold and
//! [`Hidden::show`] puts it back, so text rewritten through Rust keeps every character.

use serde::Serialize;
use serde_json::ser::{Formatter, PrettyFormatter};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::io;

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
    /// Whether any text holds a marker.
    pub marked: bool,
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

/// Marked text with each marker as U+FFFD, as UTF-8 encoders write half an emoji.
pub fn replace_marks(marked: &str) -> Option<String> {
    let mut readable = String::with_capacity(marked.len());
    for (index, part) in marked.split(OPEN).enumerate() {
        if index == 0 {
            readable.push_str(part);
        } else {
            readable.push('\u{fffd}');
            readable.push_str(part.split_once(CLOSE)?.1);
        }
    }
    Some(readable)
}

/// `JSON.parse`, with half an emoji read as U+FFFD.
pub fn parse(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str(text) {
        return Some(value);
    }
    let hidden = hide([text])?;
    let [marked] = &hidden.texts;
    serde_json::from_str(&replace_marks(marked)?).ok()
}

/// `String(value)` for a finite number.
pub fn number_text(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let sign = if value < 0.0 { "-" } else { "" };
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let digits = mantissa.replace('.', "");
    let exponent: i32 = exponent.parse().unwrap_or_default();
    // The decimal point sits after this many digits.
    let point = exponent + 1;
    let count = digits.len() as i32;
    if (count..=21).contains(&point) {
        let zeros = "0".repeat((point - count) as usize);
        return format!("{sign}{digits}{zeros}");
    }
    if (1..=21).contains(&point) {
        let (whole, fraction) = digits.split_at(point as usize);
        return format!("{sign}{whole}.{fraction}");
    }
    if (-5..=0).contains(&point) {
        let zeros = "0".repeat(-point as usize);
        return format!("{sign}0.{zeros}{digits}");
    }
    let (first, rest) = digits.split_at(1);
    let dot = if rest.is_empty() { "" } else { "." };
    let plus = if exponent > 0 { "+" } else { "" };
    format!("{sign}{first}{dot}{rest}e{plus}{exponent}")
}

struct JsFormatter;

impl Formatter for JsFormatter {
    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        self.write_f64(writer, value as f64)
    }

    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        self.write_f64(writer, value as f64)
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(number_text(value).as_bytes())
    }
}

/// `value` with the keys of each object in JavaScript's order: array indexes first, by number.
pub fn in_key_order(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(in_key_order).collect(),
        Value::Object(entries) => {
            let mut keys: Vec<_> = entries.keys().collect();
            keys.sort_by_key(|key| array_index(key).map_or((true, 0), |index| (false, index)));
            keys.into_iter()
                .filter_map(|key| Some((key.clone(), in_key_order(entries.get(key)?))))
                .collect::<Map<_, _>>()
                .into()
        }
        other => other.clone(),
    }
}

fn array_index(key: &str) -> Option<u32> {
    let index: u32 = key.parse().ok()?;
    (index != u32::MAX && index.to_string() == key).then_some(index)
}

struct JsPrettyFormatter(PrettyFormatter<'static>);

/// Numbers as [`JsFormatter`] writes them, and the layout of [`PrettyFormatter`].
impl Formatter for JsPrettyFormatter {
    fn write_i64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        JsFormatter.write_i64(writer, value)
    }

    fn write_u64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        JsFormatter.write_u64(writer, value)
    }

    fn write_f64<W: ?Sized + io::Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        JsFormatter.write_f64(writer, value)
    }

    fn begin_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_array(writer)
    }

    fn end_array<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array(writer)
    }

    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_array_value(writer, first)
    }

    fn end_array_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array_value(writer)
    }

    fn begin_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object(writer)
    }

    fn end_object<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object(writer)
    }

    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_object_key(writer, first)
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object_value(writer)
    }

    fn end_object_value<W: ?Sized + io::Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_value(writer)
    }
}

/// `JSON.stringify(value, null, 2)`.
pub fn stringify_pretty(value: &Value) -> serde_json::Result<String> {
    let mut text = Vec::new();
    let formatter = JsPrettyFormatter(PrettyFormatter::new());
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut text, formatter,
    ))?;
    String::from_utf8(text).map_err(serde::ser::Error::custom)
}

/// `JSON.stringify(value)`: serde_json's text with numbers spelled as JavaScript spells them.
pub fn stringify(value: &Value) -> serde_json::Result<String> {
    let mut text = Vec::new();
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut text,
        JsFormatter,
    ))?;
    String::from_utf8(text).map_err(serde::ser::Error::custom)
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
    fn spells_numbers_as_javascript_does() {
        for (value, text) in [
            (json!(0), "0"),
            (json!(-0.0), "0"),
            (json!(12), "12"),
            (json!(-12.5), "-12.5"),
            (json!(0.1), "0.1"),
            (json!(0.000001), "0.000001"),
            (json!(0.0000012), "0.0000012"),
            (json!(1e-7), "1e-7"),
            (json!(-1.25e-9), "-1.25e-9"),
            (json!(1e20), "100000000000000000000"),
            (json!(1e21), "1e+21"),
            (json!(1.5e300), "1.5e+300"),
            (
                json!(12_345_678_901_234_567_890_u64),
                "12345678901234567000",
            ),
            (json!(9_007_199_254_740_993_i64), "9007199254740992"),
            (
                json!({ "a": [1.0, "\u{7f}\u{1}\n"] }),
                "{\"a\":[1,\"\u{7f}\\u0001\\n\"]}",
            ),
        ] {
            assert_eq!(stringify(&value).expect("text"), text);
        }
    }

    #[test]
    fn writes_indented_text_in_the_order_of_javascript() {
        let value = json!({ "b": 1e21, "10": [], "9": { "x": [1.0, "a"] }, "09": {}, "a": null });
        let text = stringify_pretty(&in_key_order(&value)).expect("text");
        let lines = [
            "{",
            "  \"9\": {",
            "    \"x\": [",
            "      1,",
            "      \"a\"",
            "    ]",
            "  },",
            "  \"10\": [],",
            "  \"b\": 1e+21,",
            "  \"09\": {},",
            "  \"a\": null",
            "}",
        ];
        assert_eq!(text, lines.join("\n"));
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
