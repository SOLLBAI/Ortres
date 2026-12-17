#![allow(dead_code)]

//! Legacy service owner checks ported from `apps/server/src/legacyServerOwner.ts`.

fn is_js_space(value: char) -> bool {
    matches!(
        value,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn windows_system32_path(env: &dyn Fn(&str) -> Option<String>, executable: &str) -> String {
    let root = ["SystemRoot", "SYSTEMROOT", "windir"]
        .iter()
        .filter_map(|key| env(key))
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    format!("{root}\\System32\\{executable}")
}

fn windows_powershell_path(env: &dyn Fn(&str) -> Option<String>) -> String {
    windows_system32_path(env, "WindowsPowerShell\\v1.0\\powershell.exe")
}

/// Returns `{ command, args, env }` from `legacyOwnerStartTimeCommand`.
pub fn legacy_owner_start_time_command(
    pid: u32,
    platform: &str,
    host_env: &dyn Fn(&str) -> Option<String>,
) -> (String, Vec<String>, [(&'static str, &'static str); 2]) {
    let windows = platform == "win32";
    let command = if windows {
        windows_powershell_path(host_env)
    } else {
        "ps".to_string()
    };
    let args = if windows {
        vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            format!(
                "(Get-Process -Id {pid} -ErrorAction Stop).StartTime.ToUniversalTime().ToString('o')"
            ),
        ]
    } else {
        vec![
            "-p".to_string(),
            pid.to_string(),
            "-o".to_string(),
            "lstart=".to_string(),
        ]
    };
    (command, args, [("LC_ALL", "C"), ("TZ", "UTC")])
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn month_from_name(name: &str) -> Option<i64> {
    let prefix = name.get(..3)?;
    [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|month| prefix.eq_ignore_ascii_case(month))
    .map(|index| index as i64 + 1)
}

fn parse_fixed_digits(bytes: &[u8], range: std::ops::Range<usize>) -> Option<i64> {
    let slice = bytes.get(range)?;
    if slice.is_empty() || !slice.iter().all(u8::is_ascii_digit) {
        return None;
    }
    slice.iter().try_fold(0i64, |value, byte| {
        value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))
    })
}

fn parse_iso_utc_millis(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.len() < 19
        || bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || !matches!(bytes.get(10), Some(b'T' | b't'))
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let year = parse_fixed_digits(bytes, 0..4)?;
    let month = parse_fixed_digits(bytes, 5..7)?;
    let day = parse_fixed_digits(bytes, 8..10)?;
    let hour = parse_fixed_digits(bytes, 11..13)?;
    let minute = parse_fixed_digits(bytes, 14..16)?;
    let second = parse_fixed_digits(bytes, 17..19)?;
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    let mut cursor = 19usize;
    let mut millis = 0i64;
    if bytes.get(cursor) == Some(&b'.') {
        cursor += 1;
        let start = cursor;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == start {
            return None;
        }
        let fraction = bytes.get(start..cursor)?;
        for index in 0..3 {
            let digit = fraction.get(index).map_or(0, |byte| i64::from(byte - b'0'));
            millis = millis * 10 + digit;
        }
    }
    let mut offset_ms = 0i64;
    match bytes.get(cursor) {
        None => {}
        Some(b'Z' | b'z') if cursor + 1 == bytes.len() => {}
        Some(sign @ (b'+' | b'-'))
            if cursor + 6 == bytes.len() && bytes.get(cursor + 3) == Some(&b':') =>
        {
            let offset_hours = parse_fixed_digits(bytes, cursor + 1..cursor + 3)?;
            let offset_minutes = parse_fixed_digits(bytes, cursor + 4..cursor + 6)?;
            if offset_hours > 23 || offset_minutes > 59 {
                return None;
            }
            let offset = offset_hours * 3_600_000 + offset_minutes * 60_000;
            offset_ms = if *sign == b'+' { offset } else { -offset };
        }
        _ => return None,
    }
    let days = days_from_civil(year, month, day);
    let time_ms = hour * 3_600_000 + minute * 60_000 + second * 1_000 + millis;
    Some(days * 86_400_000 + time_ms - offset_ms)
}

fn parse_time_of_day(text: &str) -> Option<(i64, i64, i64)> {
    let mut parts = text.split(':');
    let hour = parts.next()?.parse::<i64>().ok()?;
    let minute = parts.next()?.parse::<i64>().ok()?;
    let second = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
    {
        return None;
    }
    Some((hour, minute, second))
}

fn parse_posix_millis(text: &str) -> Option<i64> {
    let tokens: Vec<&str> = text
        .split(is_js_space)
        .filter(|token| !token.is_empty())
        .collect();
    let mut index = 0usize;
    if month_from_name(tokens.get(index)?).is_none() {
        index += 1;
    }
    let month = month_from_name(tokens.get(index)?)?;
    index += 1;
    let day = tokens.get(index)?.parse::<i64>().ok()?;
    index += 1;
    let (hour, minute, second) = parse_time_of_day(tokens.get(index)?)?;
    index += 1;
    let year = tokens.get(index)?.parse::<i64>().ok()?;
    index += 1;
    if !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    if let Some(zone) = tokens.get(index)
        && !zone.eq_ignore_ascii_case("UTC")
        && !zone.eq_ignore_ascii_case("GMT")
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1_000)
}

fn parse_js_date(text: &str) -> Option<i64> {
    let trimmed = js_trim(text);
    if trimmed.len() >= 5
        && trimmed.as_bytes().get(4) == Some(&b'-')
        && trimmed.as_bytes().iter().take(4).all(u8::is_ascii_digit)
    {
        parse_iso_utc_millis(trimmed)
    } else {
        parse_posix_millis(trimmed)
    }
}

pub fn legacy_owner_started_before_record(
    output: Option<&str>,
    recorded_at: i64,
    platform: &str,
) -> bool {
    let Some(output) = output else {
        return true;
    };
    let trimmed = js_trim(output);
    let parsed = if platform == "win32" {
        parse_js_date(trimmed)
    } else {
        parse_js_date(&format!("{trimmed} UTC"))
    };
    match parsed {
        Some(started_at) => started_at <= recorded_at.saturating_add(1_000),
        None => true,
    }
}
