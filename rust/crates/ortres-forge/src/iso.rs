//! ISO 8601 dates as JavaScript's `toISOString` writes them, which is also what
//! Effect's `DateTime.formatIso` and the server's stored dates use.

const MAX_MILLIS: i64 = 253_402_300_799_999;

/// `DateTime.formatIso` for whole milliseconds in years 1970 to 9999.
pub fn format(millis: f64) -> Option<String> {
    if millis.fract() != 0.0 || !(0.0..=MAX_MILLIS as f64).contains(&millis) {
        return None;
    }
    let millis = millis as i64;
    let (year, month, day) = civil_from_days(millis.div_euclid(86_400_000));
    let of_day = millis.rem_euclid(86_400_000);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        of_day / 3_600_000,
        of_day / 60_000 % 60,
        of_day / 1_000 % 60,
        of_day % 1_000
    ))
}

/// Milliseconds for a date in exactly the form [`format`] writes. JavaScript reads
/// many more forms; any other text is `None`, for Node to read.
pub fn parse(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let shape = b"0000-00-00T00:00:00.000Z";
    if bytes.len() != shape.len()
        || !bytes.iter().zip(shape).all(|(byte, want)| {
            if *want == b'0' {
                byte.is_ascii_digit()
            } else {
                byte == want
            }
        })
    {
        return None;
    }
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
    let millis = days * 86_400_000
        + number(11..13)? * 3_600_000
        + number(14..16)? * 60_000
        + number(17..19)? * 1_000
        + number(20..23)?;
    // Writing it back rejects a field out of range, such as February 30 or hour 24.
    (format(millis as f64)? == text).then_some(millis)
}

/// Howard Hinnant's `civil_from_days`, for days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn formats_dates_like_to_iso_string() {
        assert_eq!(format(0.0).as_deref(), Some("1970-01-01T00:00:00.000Z"));
        assert_eq!(
            format(1_765_800_123_456.0).as_deref(),
            Some("2025-12-15T12:02:03.456Z")
        );
        assert_eq!(
            format(951_782_400_000.0).as_deref(),
            Some("2000-02-29T00:00:00.000Z")
        );
        assert_eq!(
            format(253_402_300_799_999.0).as_deref(),
            Some("9999-12-31T23:59:59.999Z")
        );
        assert_eq!(format(253_402_300_800_000.0), None);
        assert_eq!(format(1.5), None);
        assert_eq!(format(-1.0), None);
    }

    #[test]
    fn parses_only_what_it_writes() {
        assert_eq!(parse("2025-12-15T12:02:03.456Z"), Some(1_765_800_123_456));
        assert_eq!(parse("2000-02-29T00:00:00.000Z"), Some(951_782_400_000));
        assert_eq!(parse("1970-01-01T00:00:00.000Z"), Some(0));
        for text in [
            "2025-02-30T00:00:00.000Z",
            "2025-12-15T24:00:00.000Z",
            "2025-12-15T12:02:03Z",
            "2025-12-15T12:02:03.456+00:00",
            "2025-12-15 12:02:03.456Z",
            "1969-12-31T23:59:59.999Z",
            "+02025-12-15T12:02:03.456Z",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
