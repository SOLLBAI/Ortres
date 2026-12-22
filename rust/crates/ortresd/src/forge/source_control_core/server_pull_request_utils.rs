#![allow(dead_code)]

//! Port of `packages/source-control-core/src/server/pullRequestUtils.ts`.

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

pub fn trim_optional_string(value: Option<&str>) -> Option<String> {
    let trimmed = value.map(js_trim).unwrap_or("");
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub fn is_commit_sha(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn take_digits(bytes: &[u8], index: &mut usize, count: usize) -> Option<i64> {
    let end = index.checked_add(count)?;
    let slice = bytes.get(*index..end)?;
    if !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut value = 0i64;
    for byte in slice {
        value = value * 10 + i64::from(byte - b'0');
    }
    *index = end;
    Some(value)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let (adjust_year, shifted_month) = if month <= 2 {
        (1i64, month + 9)
    } else {
        (0i64, month - 3)
    };
    let year = year - adjust_year;
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Parse the ISO/ECMAScript forms accepted by `Effect DateTime.make`.
pub(crate) fn parse_js_iso_timestamp(value: &str) -> Option<jiff::Timestamp> {
    let bytes = value.as_bytes();
    let mut index = 0usize;
    let year = if matches!(bytes.first(), Some(b'+' | b'-')) {
        let negative = bytes.first() == Some(&b'-');
        index += 1;
        let magnitude = take_digits(bytes, &mut index, 6)?;
        if negative { -magnitude } else { magnitude }
    } else {
        take_digits(bytes, &mut index, 4)?
    };
    let mut month = 1i64;
    let mut day = 1i64;
    let mut has_month = false;
    let mut has_day = false;
    if bytes.get(index) == Some(&b'-') {
        index += 1;
        month = take_digits(bytes, &mut index, 2)?;
        has_month = true;
        if bytes.get(index) == Some(&b'-') {
            index += 1;
            day = take_digits(bytes, &mut index, 2)?;
            has_day = true;
        }
    }
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut millisecond = 0i64;
    let has_time = index < bytes.len();
    if has_time {
        if !has_day {
            return None;
        }
        match bytes.get(index) {
            Some(b'T' | b't' | b' ') => index += 1,
            _ => return None,
        }
        hour = take_digits(bytes, &mut index, 2)?;
        if bytes.get(index) != Some(&b':') {
            return None;
        }
        index += 1;
        minute = take_digits(bytes, &mut index, 2)?;
        if bytes.get(index) == Some(&b':') {
            index += 1;
            second = take_digits(bytes, &mut index, 2)?;
            if bytes.get(index) == Some(&b'.') {
                index += 1;
                let fraction_start = index;
                while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                    index += 1;
                }
                let fraction = bytes.get(fraction_start..index)?;
                if fraction.is_empty() {
                    return None;
                }
                let mut scale = 100i64;
                for digit in fraction.iter().copied().take(3) {
                    millisecond += i64::from(digit - b'0') * scale;
                    scale /= 10;
                }
            }
        }
    }
    let mut offset_minutes = 0i64;
    match bytes.get(index) {
        None => {}
        Some(b'Z' | b'z') => index += 1,
        Some(b'+' | b'-') => {
            let sign = if bytes.get(index) == Some(&b'-') {
                -1i64
            } else {
                1i64
            };
            index += 1;
            let offset_hour = take_digits(bytes, &mut index, 2)?;
            if bytes.get(index) == Some(&b':') {
                index += 1;
            }
            let offset_minute = take_digits(bytes, &mut index, 2)?;
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            offset_minutes = sign * (offset_hour * 60 + offset_minute);
        }
        _ => return None,
    }
    if index != bytes.len() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if !has_month && has_time {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let local_millis = days
        .checked_mul(86_400_000)?
        .checked_add(hour * 3_600_000)?
        .checked_add(minute * 60_000)?
        .checked_add(second * 1_000)?
        .checked_add(millisecond)?;
    let utc_millis = local_millis.checked_sub(offset_minutes * 60_000)?;
    jiff::Timestamp::from_millisecond(utc_millis).ok()
}

/// Normalize host timestamps to UTC for cross-host string sorting.
pub fn to_iso_utc(value: &str) -> String {
    let timestamp = parse_js_iso_timestamp(value).or_else(|| value.parse::<jiff::Timestamp>().ok());
    match timestamp {
        Some(timestamp) => {
            let zoned = jiff::tz::TimeZone::UTC.to_datetime(timestamp);
            let millisecond = zoned.millisecond();
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{millisecond:03}Z",
                zoned.year(),
                zoned.month() as u8,
                zoned.day(),
                zoned.hour(),
                zoned.minute(),
                zoned.second()
            )
        }
        None => value.to_owned(),
    }
}

pub fn normalize_ref_name(ref_name: &str) -> String {
    let trimmed = js_trim(ref_name);
    trimmed
        .strip_prefix("refs/heads/")
        .unwrap_or(trimmed)
        .to_owned()
}

pub fn normalize_host(host: &str) -> String {
    js_trim(host).to_lowercase()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn trims_optional_strings_and_maps_blank_to_none() {
        assert_eq!(trim_optional_string(None), None);
        assert_eq!(trim_optional_string(Some("   ")), None);
        assert_eq!(
            trim_optional_string(Some("  main  ")),
            Some("main".to_owned())
        );
        assert_eq!(
            trim_optional_string(Some("\u{feff}main\u{a0}")),
            Some("main".to_owned())
        );
    }

    #[test]
    fn accepts_only_7_to_64_hex_digits_as_commit_shas() {
        assert!(is_commit_sha("0123abc"));
        assert!(is_commit_sha("ABCDEF0123456789"));
        assert!(is_commit_sha(&"a1".repeat(32)));
        assert!(!is_commit_sha("0123ab"));
        assert!(!is_commit_sha(&"a".repeat(65)));
        assert!(!is_commit_sha("0123abcg"));
        assert!(!is_commit_sha(" 0123abc"));
    }

    #[test]
    fn normalizes_valid_timestamps_to_iso_utc_with_milliseconds() {
        assert_eq!(
            to_iso_utc("2026-06-17T12:00:00Z"),
            "2026-06-17T12:00:00.000Z"
        );
        assert_eq!(
            to_iso_utc("2026-06-17T14:00:00.120+02:00"),
            "2026-06-17T12:00:00.120Z"
        );
    }

    #[test]
    fn leaves_unparseable_timestamps_untouched() {
        assert_eq!(to_iso_utc("not a date"), "not a date");
        assert_eq!(to_iso_utc("2026-13-01"), "2026-13-01");
        assert_eq!(to_iso_utc("2026-06-32"), "2026-06-32");
        assert_eq!(to_iso_utc("2026-06-17T25:00:00"), "2026-06-17T25:00:00");
        assert_eq!(
            to_iso_utc("2026-06-17T12:00:00 +02:00"),
            "2026-06-17T12:00:00 +02:00"
        );
    }

    #[test]
    fn normalizes_date_only_and_partial_iso_timestamps_like_effect_datetime() {
        assert_eq!(to_iso_utc("2026-06-17"), "2026-06-17T00:00:00.000Z");
        assert_eq!(to_iso_utc("2026-06"), "2026-06-01T00:00:00.000Z");
        assert_eq!(to_iso_utc("2026"), "2026-01-01T00:00:00.000Z");
        assert_eq!(
            to_iso_utc("2026-06-17T12:00:00"),
            "2026-06-17T12:00:00.000Z"
        );
        assert_eq!(to_iso_utc("2026-06-17 12:00"), "2026-06-17T12:00:00.000Z");
        assert_eq!(to_iso_utc("2026-06-17T12:00"), "2026-06-17T12:00:00.000Z");
        assert_eq!(
            to_iso_utc("2026-06-17t12:00:00z"),
            "2026-06-17T12:00:00.000Z"
        );
        assert_eq!(
            to_iso_utc("2026-06-17T12:00:00-0500"),
            "2026-06-17T17:00:00.000Z"
        );
        assert_eq!(
            to_iso_utc("2026-06-17T12:00:00.5"),
            "2026-06-17T12:00:00.500Z"
        );
        assert_eq!(
            to_iso_utc("2026-06-17T12:00:00.123456789Z"),
            "2026-06-17T12:00:00.123Z"
        );
        assert_eq!(to_iso_utc("2026-02-30"), "2026-03-02T00:00:00.000Z");
    }

    #[test]
    fn matches_effect_for_supported_timestamp_inputs() {
        for (input, expected) in [
            ("2026-06-17", "2026-06-17T00:00:00.000Z"),
            ("2026-06", "2026-06-01T00:00:00.000Z"),
            ("2026-06-17T14:00:00+02:00", "2026-06-17T12:00:00.000Z"),
            ("2026-02-30", "2026-03-02T00:00:00.000Z"),
            ("not a date", "not a date"),
        ] {
            assert_eq!(to_iso_utc(input), expected, "{input}");
        }
    }

    #[test]
    fn trims_and_strips_heads_prefix_from_ref_names() {
        assert_eq!(
            normalize_ref_name("  refs/heads/feature/login  "),
            "feature/login"
        );
        assert_eq!(normalize_ref_name("refs/tags/v1"), "refs/tags/v1");
        assert_eq!(normalize_ref_name("main"), "main");
        assert_eq!(normalize_ref_name("refs/heads/"), "");
    }

    #[test]
    fn trims_and_lowercases_hosts() {
        assert_eq!(normalize_host("  GitHub.COM "), "github.com");
        assert_eq!(normalize_host("LOCALHOST"), "localhost");
    }
}
