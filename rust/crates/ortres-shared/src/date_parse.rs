//! JavaScript `Date.parse` as V8 reads it (`src/date/dateparser*`): the ES date-time string
//! format, then the lenient legacy forms. Years past what `jiff` holds count as invalid when
//! the text names no offset, since only local time would need them.

use std::iter::Peekable;
use std::str::Chars;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keyword {
    Month(i64),
    Zone(i64),
    AmPm(i64),
    TimeSeparator,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    /// Value of the first nine significant digits, and the number of characters.
    Number(i64, usize),
    Symbol(char),
    Word(Keyword, usize),
    Space,
    Unknown,
    End,
}

fn keyword(word: &str) -> Keyword {
    let mut prefix = ['\0'; 3];
    for (slot, letter) in prefix.iter_mut().zip(word.chars()) {
        *slot = letter.to_ascii_lowercase();
    }
    let found = match prefix {
        ['j', 'a', 'n'] => Keyword::Month(1),
        ['f', 'e', 'b'] => Keyword::Month(2),
        ['m', 'a', 'r'] => Keyword::Month(3),
        ['a', 'p', 'r'] => Keyword::Month(4),
        ['m', 'a', 'y'] => Keyword::Month(5),
        ['j', 'u', 'n'] => Keyword::Month(6),
        ['j', 'u', 'l'] => Keyword::Month(7),
        ['a', 'u', 'g'] => Keyword::Month(8),
        ['s', 'e', 'p'] => Keyword::Month(9),
        ['o', 'c', 't'] => Keyword::Month(10),
        ['n', 'o', 'v'] => Keyword::Month(11),
        ['d', 'e', 'c'] => Keyword::Month(12),
        ['a', 'm', '\0'] => Keyword::AmPm(0),
        ['p', 'm', '\0'] => Keyword::AmPm(12),
        ['u', 't', '\0' | 'c'] | ['z', '\0', '\0'] | ['g', 'm', 't'] => Keyword::Zone(0),
        ['e', 'd', 't'] => Keyword::Zone(-4),
        ['c', 'd', 't'] | ['e', 's', 't'] => Keyword::Zone(-5),
        ['c', 's', 't'] | ['m', 'd', 't'] => Keyword::Zone(-6),
        ['m', 's', 't'] | ['p', 'd', 't'] => Keyword::Zone(-7),
        ['p', 's', 't'] => Keyword::Zone(-8),
        ['t', '\0', '\0'] => Keyword::TimeSeparator,
        _ => Keyword::Other,
    };
    // Only a month name may be longer than its keyword.
    if word.chars().count() > 3 && !matches!(found, Keyword::Month(_)) {
        Keyword::Other
    } else {
        found
    }
}

struct Tokenizer<'a> {
    chars: Peekable<Chars<'a>>,
    next: Token,
}

impl<'a> Tokenizer<'a> {
    fn new(text: &'a str) -> Self {
        let mut tokenizer = Self {
            chars: text.chars().peekable(),
            next: Token::End,
        };
        tokenizer.next = tokenizer.scan();
        tokenizer
    }

    fn next(&mut self) -> Token {
        let token = self.next;
        self.next = self.scan();
        token
    }

    fn skip(&mut self, symbol: char) -> bool {
        let found = self.next == Token::Symbol(symbol);
        if found {
            self.next();
        }
        found
    }

    fn scan(&mut self) -> Token {
        let Some(first) = self.chars.next() else {
            return Token::End;
        };
        match first {
            '\0' => Token::End,
            '0'..='9' => {
                let mut value = 0;
                let mut significant = 0;
                let mut length = 0;
                let mut digit = Some(first);
                while let Some(current) = digit {
                    length += 1;
                    let number = i64::from(u32::from(current) - u32::from('0'));
                    if significant > 0 || number != 0 {
                        if significant < 9 {
                            value = value * 10 + number;
                        }
                        significant += 1;
                    }
                    digit = self.chars.next_if(char::is_ascii_digit);
                }
                Token::Number(value, length)
            }
            ':' | '-' | '+' | '.' | ')' => Token::Symbol(first),
            _ if first >= 'A' && !first.is_whitespace() => {
                let mut word = String::from(first);
                while let Some(letter) = self
                    .chars
                    .next_if(|next| *next >= 'A' && !next.is_whitespace())
                {
                    word.push(letter);
                }
                Token::Word(keyword(&word), word.chars().count())
            }
            _ if first.is_whitespace() || first == '\u{feff}' => Token::Space,
            '(' => {
                let mut open = 1;
                while open > 0 {
                    match self.chars.next() {
                        Some('(') => open += 1,
                        Some(')') => open -= 1,
                        Some(_) => {}
                        None => break,
                    }
                }
                Token::Unknown
            }
            _ => Token::Unknown,
        }
    }
}

#[derive(Default)]
struct Parts {
    day: Vec<i64>,
    named_month: Option<i64>,
    iso_date: bool,
    time: Vec<i64>,
    hour_offset: Option<i64>,
    zone_sign: Option<i64>,
    zone_hour: Option<i64>,
    zone_minute: Option<i64>,
}

impl Parts {
    fn add_day(&mut self, value: i64) -> Option<()> {
        (self.day.len() < 3).then(|| self.day.push(value))
    }

    fn add_time(&mut self, value: i64) -> Option<()> {
        (self.time.len() < 4).then(|| self.time.push(value))
    }

    fn finish_time(&mut self, value: i64) -> Option<()> {
        self.add_time(value)?;
        self.time.resize(4, 0);
        Some(())
    }

    fn set_zone(&mut self, hours: i64) {
        self.zone_sign = Some(if hours < 0 { -1 } else { 1 });
        self.zone_hour = Some(hours.abs());
        self.zone_minute = Some(0);
    }

    fn expects_zone_minute(&self, value: i64) -> bool {
        self.zone_hour.is_some() && self.zone_minute.is_none() && (0..=59).contains(&value)
    }

    fn expects_time(&self, value: i64) -> bool {
        match self.time.len() {
            1 | 2 => (0..=59).contains(&value),
            3 => (0..=999).contains(&value),
            _ => false,
        }
    }

    fn date(&self) -> Option<(i64, i64, i64)> {
        if self.day.is_empty() {
            return None;
        }
        let mut parts = [1; 3];
        for (slot, value) in parts.iter_mut().zip(&self.day) {
            *slot = *value;
        }
        let [first, second, third] = parts;
        let is_day = |value| (1..=31).contains(&value);
        let (mut year, month, day) = match self.named_month {
            None if self.iso_date || !is_day(first) => (first, second, third),
            None => (third, first, second),
            Some(month) if !is_day(first) => (first, month, second),
            Some(month) => (second, month, first),
        };
        if !self.iso_date {
            if (0..=49).contains(&year) {
                year += 2000;
            } else if (50..=99).contains(&year) {
                year += 1900;
            }
        }
        ((1..=12).contains(&month) && is_day(day)).then_some((year, month, day))
    }

    /// Milliseconds since midnight.
    fn time_of_day(&self) -> Option<i64> {
        let mut parts = [0; 4];
        for (slot, value) in parts.iter_mut().zip(&self.time) {
            *slot = *value;
        }
        let [mut hour, minute, second, millisecond] = parts;
        if let Some(offset) = self.hour_offset {
            if !(0..=12).contains(&hour) {
                return None;
            }
            hour = hour % 12 + offset;
        }
        let in_range = (0..=23).contains(&hour)
            && (0..=59).contains(&minute)
            && (0..=59).contains(&second)
            && (0..=999).contains(&millisecond);
        if !in_range && !(hour == 24 && minute == 0 && second == 0 && millisecond == 0) {
            return None;
        }
        Some(((hour * 60 + minute) * 60 + second) * 1000 + millisecond)
    }
}

/// The first three significant digits of a fraction of `length` digits.
fn milliseconds(value: i64, length: usize) -> i64 {
    match length {
        1 => value * 100,
        2 => value * 10,
        3 => value,
        _ => (3..length.min(9)).fold(value, |value, _| value / 10),
    }
}

/// `ParseES5DateTime`: `Ok(None)` when the whole text matched, `Ok(Some(token))` to carry on
/// with the legacy forms from `token`, and `Err` when the text can be neither.
fn parse_iso(scanner: &mut Tokenizer<'_>, parts: &mut Parts) -> Result<Option<Token>, ()> {
    match scanner.next {
        Token::Symbol(sign @ ('+' | '-')) => {
            let token = scanner.next();
            let Token::Number(year, 6) = scanner.next else {
                return Ok(Some(token));
            };
            scanner.next();
            if sign == '-' && year == 0 {
                return Ok(Some(token));
            }
            parts.day.push(if sign == '-' { -year } else { year });
        }
        Token::Number(year, 4) => {
            scanner.next();
            parts.day.push(year);
        }
        _ => return Ok(Some(scanner.next())),
    }
    if scanner.skip('-') {
        match scanner.next {
            Token::Number(month @ 1..=12, 2) => parts.day.push(month),
            _ => return Ok(Some(scanner.next())),
        }
        scanner.next();
        if scanner.skip('-') {
            match scanner.next {
                Token::Number(day @ 1..=31, 2) => parts.day.push(day),
                _ => return Ok(Some(scanner.next())),
            }
            scanner.next();
        }
    }
    if matches!(scanner.next, Token::Word(Keyword::TimeSeparator, _)) {
        scanner.next();
        let Token::Number(hour @ 0..=24, 2) = scanner.next() else {
            return Err(());
        };
        parts.time.push(hour);
        let past_midnight = |value: i64| hour == 24 && value > 0;
        if !scanner.skip(':') {
            return Err(());
        }
        match scanner.next() {
            Token::Number(minute @ 0..=59, 2) if !past_midnight(minute) => parts.time.push(minute),
            _ => return Err(()),
        }
        if scanner.skip(':') {
            match scanner.next() {
                Token::Number(second @ 0..=59, 2) if !past_midnight(second) => {
                    parts.time.push(second);
                }
                _ => return Err(()),
            }
            if scanner.skip('.') {
                match scanner.next() {
                    Token::Number(value, length) if !past_midnight(value) => {
                        parts.time.push(milliseconds(value, length));
                    }
                    _ => return Err(()),
                }
            }
        }
        match scanner.next {
            Token::Word(Keyword::Zone(0), 1) => {
                scanner.next();
                parts.set_zone(0);
            }
            Token::Symbol(sign @ ('+' | '-')) => {
                scanner.next();
                parts.zone_sign = Some(if sign == '+' { 1 } else { -1 });
                let (hour, minute) = match scanner.next() {
                    Token::Number(value, 4) => (value / 100, value % 100),
                    Token::Number(hour, 2) if scanner.skip(':') => match scanner.next() {
                        Token::Number(minute, 2) => (hour, minute),
                        _ => return Err(()),
                    },
                    _ => return Err(()),
                };
                if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) {
                    return Err(());
                }
                parts.zone_hour = Some(hour);
                parts.zone_minute = Some(minute);
            }
            _ => {}
        }
        if scanner.next != Token::End {
            return Err(());
        }
    } else if scanner.next != Token::End {
        return Ok(Some(scanner.next()));
    }
    // A date alone is UTC; a date and time without an offset is local.
    if parts.zone_hour.is_none() && parts.time.is_empty() {
        parts.set_zone(0);
    }
    parts.iso_date = true;
    Ok(None)
}

fn parse_legacy(scanner: &mut Tokenizer<'_>, parts: &mut Parts, first: Token) -> Option<()> {
    let mut has_read_number = !parts.day.is_empty();
    let mut token = first;
    while token != Token::End {
        match token {
            Token::Number(value, _) => {
                has_read_number = true;
                if scanner.skip(':') {
                    if scanner.skip(':') {
                        if !parts.time.is_empty() {
                            return None;
                        }
                        parts.add_time(value)?;
                        parts.add_time(0)?;
                    } else {
                        parts.add_time(value)?;
                        scanner.skip('.');
                    }
                } else if scanner.skip('.') && parts.expects_time(value) {
                    parts.add_time(value)?;
                    let Token::Number(fraction, length) = scanner.next() else {
                        return None;
                    };
                    parts.finish_time(milliseconds(fraction, length))?;
                } else if parts.expects_zone_minute(value) {
                    parts.zone_minute = Some(value);
                } else if parts.expects_time(value) {
                    parts.finish_time(value)?;
                    if !matches!(
                        scanner.next,
                        Token::End
                            | Token::Space
                            | Token::Word(Keyword::Zone(0), 1)
                            | Token::Symbol('+' | '-')
                    ) {
                        return None;
                    }
                } else {
                    parts.add_day(value)?;
                    scanner.skip('-');
                }
            }
            Token::Word(word, _) => match word {
                Keyword::AmPm(offset) if !parts.time.is_empty() => parts.hour_offset = Some(offset),
                Keyword::Month(month) => {
                    parts.named_month = Some(month);
                    scanner.skip('-');
                }
                Keyword::Zone(hours) if has_read_number => parts.set_zone(hours),
                // Other words may only lead, set off from the first number.
                _ if has_read_number || matches!(scanner.next, Token::Number(..)) => return None,
                _ => {}
            },
            Token::Symbol(sign @ ('+' | '-'))
                if (parts.zone_hour == Some(0) && parts.zone_minute == Some(0))
                    || !parts.time.is_empty() =>
            {
                parts.zone_sign = Some(if sign == '+' { 1 } else { -1 });
                let mut value = 0;
                let mut length = 0;
                if let Token::Number(number, digits) = scanner.next {
                    scanner.next();
                    (value, length) = (number, digits);
                }
                has_read_number = true;
                if scanner.next == Token::Symbol(':') {
                    parts.zone_hour = Some(value);
                    parts.zone_minute = None;
                } else {
                    let (hour, minute) = match length {
                        1 | 2 => (value, 0),
                        3 | 4 => (value / 100, value % 100),
                        _ => return None,
                    };
                    parts.zone_hour = Some(hour);
                    parts.zone_minute = Some(minute);
                }
            }
            Token::Symbol('+' | '-' | ')') if has_read_number => return None,
            _ => {}
        }
        token = scanner.next();
    }
    Some(())
}

/// Days from 1970-01-01 to a civil date; a day past the month's end rolls into the next one.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The instant a local wall-clock time, given as if it were UTC, names on this machine.
fn local_to_utc_millis(wall_millis: i64) -> Option<i64> {
    let wall =
        jiff::tz::Offset::UTC.to_datetime(jiff::Timestamp::from_millisecond(wall_millis).ok()?);
    let timestamp = jiff::tz::TimeZone::system().to_timestamp(wall).ok()?;
    Some(timestamp.as_millisecond())
}

/// `Date.parse(text)`; `None` for `NaN`.
pub fn date_parse(text: &str) -> Option<i64> {
    let mut scanner = Tokenizer::new(text);
    let mut parts = Parts::default();
    if let Some(token) = parse_iso(&mut scanner, &mut parts).ok()? {
        parse_legacy(&mut scanner, &mut parts, token)?;
    }
    let (year, month, day) = parts.date()?;
    let wall = days_from_civil(year, month, day) * 86_400_000 + parts.time_of_day()?;
    let millis = match parts.zone_sign {
        Some(sign) => {
            let seconds = parts.zone_hour.unwrap_or(0) * 3600 + parts.zone_minute.unwrap_or(0) * 60;
            if seconds > i64::from(i32::MAX) {
                return None;
            }
            wall - sign * seconds * 1000
        }
        None => local_to_utc_millis(wall)?,
    };
    (millis.abs() <= 8_640_000_000_000_000).then_some(millis)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    // Expected values are Node's `Date.parse` of the same text.
    #[test]
    fn reads_text_with_an_offset_as_date_parse_does() {
        for (text, expected) in [
            ("1970-02-30T00:00:00Z", Some(5_184_000_000)),
            ("Thu, 01 Jan 1970 00:00:01 GMT", Some(1000)),
            ("5 January 2026 12:00 UTC", Some(1_767_614_400_000)),
            ("1/2/2026 3:04 PM EST", Some(1_767_384_240_000)),
            (
                "January 2, 2026 03:04:05.5 GMT+0530",
                Some(1_767_303_245_500),
            ),
            ("2026-01-02 03:04:05Z", Some(1_767_323_045_000)),
            ("2026-01-02T24:00:00Z", Some(1_767_398_400_000)),
            ("2026-01-02T24:00:01Z", None),
            (
                "Fri Jan 02 2026 03:04:05 GMT-0800 (Pacific Standard Time)",
                Some(1_767_351_845_000),
            ),
            ("1970-01-01T00:00:01.5Z", Some(1500)),
            ("+002026-01-02T00:00Z", Some(1_767_312_000_000)),
            ("2026-13-01", None),
            ("2026-01-02 foo", None),
            ("12:00", None),
            ("", None),
        ] {
            assert_eq!(date_parse(text), expected, "{text}");
        }
    }

    // A text without an offset is local, so each is compared with the same wall time in UTC.
    #[test]
    fn reads_text_without_an_offset_as_local_time() {
        for (text, wall) in [
            ("Jan 5 2026", 1_767_571_200_000),
            ("2026/01/02 03:04:05", 1_767_323_045_000),
            ("2026-1-2", 1_767_312_000_000),
            ("5", 988_675_200_000),
            ("-000000-01-01", 978_307_200_000),
            ("2026-01-02T03:04:05", 1_767_323_045_000),
        ] {
            assert_eq!(date_parse(text), local_to_utc_millis(wall), "{text}");
        }
    }

    // In a process of its own, for a zone that is not the one of the machine that runs the tests.
    #[test]
    fn local_time_is_in_the_zone_of_the_machine() -> std::io::Result<()> {
        const CHILD: &str = "ORTRES_DATE_PARSE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            assert_eq!(date_parse("2026-01-02T03:04:05"), Some(1_767_297_845_000));
            return Ok(());
        }
        let child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "date_parse::tests::local_time_is_in_the_zone_of_the_machine",
            ])
            .env(CHILD, "1")
            .env("TZ", "Asia/Ho_Chi_Minh")
            .output()?;
        let output = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success(), "{output}");
        assert!(output.contains("1 passed"), "{output}");
        Ok(())
    }
}
