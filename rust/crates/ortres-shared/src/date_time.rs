//! Effect's `DateTime.make` of a string, which unlike `Date.parse` reads a time without a zone as
//! UTC.

use std::borrow::Cow;

use crate::date_parse::date_parse;
use crate::js_text::js_trim;

/// Epoch milliseconds, `None` when `text` is no time.
pub fn date_time_make(text: &str) -> Option<i64> {
    if is_date_only(text) || has_zone(text) {
        date_parse(text)
    } else {
        date_parse(&format!("{text}Z"))
    }
}

/// What the clock of this computer shows at `ms`, as if that were a time in UTC.
pub fn local_wall_ms(ms: i64) -> Option<i64> {
    let instant = jiff::Timestamp::from_millisecond(ms).ok()?;
    let offset = jiff::tz::TimeZone::system().to_offset(instant);
    Some(ms + i64::from(offset.seconds()) * 1000)
}

/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`, or the same with a signed six digit year.
fn is_date_only(text: &str) -> bool {
    fn digits(text: &str, count: usize) -> Option<&str> {
        let head = text.get(..count)?;
        head.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| &text[count..])
    }
    let year = match text.strip_prefix(['+', '-']) {
        Some(signed) => digits(signed, 6),
        None => digits(text, 4),
    };
    let Some(mut rest) = year else {
        return false;
    };
    for _ in 0..2 {
        if let Some(next) = rest.strip_prefix('-').and_then(|part| digits(part, 2)) {
            rest = next;
        }
    }
    rest.is_empty()
}

/// `hasZone` in Effect's `DateTime`: an offset sign or a zone name after the first number,
/// parenthesised comments aside.
fn has_zone(text: &str) -> bool {
    let text = without_comments(text);
    let text = js_trim(&text);
    if text.ends_with(']') {
        return true;
    }
    let Some(first) = text.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    let date = text[first..].to_ascii_lowercase();
    let offset = date.char_indices().any(|(index, sign)| {
        let before = &date[..index];
        sign == '+'
            || (sign == '-'
                && (!before.ends_with(|c: char| c.is_ascii_alphanumeric())
                    || before.ends_with("am")
                    || before.ends_with("pm")
                    || ends_in_time(before)))
    });
    offset
        || date.split(|c: char| !c.is_ascii_lowercase()).any(|word| {
            matches!(
                word,
                "z" | "gmt"
                    | "ut"
                    | "utc"
                    | "est"
                    | "edt"
                    | "cst"
                    | "cdt"
                    | "mst"
                    | "mdt"
                    | "pst"
                    | "pdt"
            )
        })
}

/// `\d:\D*\d+(\.\d+)?` at the end of `text`, what a `-` offset follows.
fn ends_in_time(text: &str) -> bool {
    fn before_number(text: &str) -> Option<&str> {
        let head = text.trim_end_matches(|c: char| c.is_ascii_digit());
        (head.len() < text.len()).then_some(head)
    }
    let after_clock = |head: &str| {
        let hours = head.trim_end_matches(|c: char| !c.is_ascii_digit());
        !hours.is_empty() && head[hours.len()..].starts_with(':')
    };
    before_number(text).is_some_and(|head| {
        after_clock(head)
            || head
                .strip_suffix('.')
                .and_then(before_number)
                .is_some_and(after_clock)
    })
}

fn without_comments(text: &str) -> Cow<'_, str> {
    let Some(first) = text.find('(') else {
        return Cow::Borrowed(text);
    };
    let mut result = format!("{} ", &text[..first]);
    let mut depth = 1_i32;
    for c in text[first + 1..].chars() {
        match c {
            '(' => {
                if depth == 0 {
                    result.push(' ');
                }
                depth += 1;
            }
            _ if depth == 0 => result.push(c),
            ')' => depth -= 1,
            _ => {}
        }
    }
    Cow::Owned(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_without_a_zone_is_utc() {
        let midnight = date_time_make("2026-01-01T00:00:00Z");
        for text in [
            "2026-01-01T00:00:00",
            "2026-01-01",
            "2026-01-01T07:00:00+07:00",
        ] {
            assert_eq!(date_time_make(text), midnight, "{text}");
        }
        assert_eq!(date_time_make("soon"), None);
    }
}
