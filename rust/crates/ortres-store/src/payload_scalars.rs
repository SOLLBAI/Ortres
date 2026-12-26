use serde_json::Value;

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn is_ascii_ws(c: char) -> bool {
    matches!(c, '\u{20}' | '\u{9}'..='\u{d}')
}

pub fn js_trim(text: &str) -> &str {
    let trimmed_start = text.trim_start_matches(is_js_space);
    trimmed_start.trim_end_matches(is_js_space)
}

fn ascii_trim(text: &str) -> &str {
    text.trim_matches(is_ascii_ws)
}

/// A string `TrimmedNonEmptyString` would keep as is. Rust and JavaScript trim
/// different characters, so any edge whitespace by either rule goes to Node.
pub fn is_untrimmed(text: &str) -> bool {
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    !text.starts_with(edge) && !text.ends_with(edge)
}

pub fn trimmed_non_empty(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    let t = js_trim(s);
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

pub fn trimmed(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    Some(js_trim(s).to_owned())
}

pub fn git_ref_name(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    let t = ascii_trim(s);
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

fn is_safe_int_number(v: &Value) -> Option<i64> {
    let n = match v {
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                i as f64
            } else {
                num.as_f64()?
            }
        }
        _ => return None,
    };
    if !n.is_finite() || n.fract() != 0.0 {
        return None;
    }
    const MAX_SAFE: f64 = 9007199254740991.0;
    if n.abs() > MAX_SAFE {
        return None;
    }
    Some(n as i64)
}

pub fn non_negative_int(value: &Value) -> Option<i64> {
    let n = is_safe_int_number(value)?;
    if n >= 0 { Some(n) } else { None }
}

pub fn positive_int(value: &Value) -> Option<i64> {
    let n = is_safe_int_number(value)?;
    if n >= 1 { Some(n) } else { None }
}

pub fn provider_slug(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    let t = js_trim(s);
    if t.is_empty() || t.len() > 64 {
        return None;
    }
    let chars: Vec<char> = t.chars().collect();
    if !chars[0].is_ascii_alphabetic() {
        return None;
    }
    if !chars
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
    {
        return None;
    }
    Some(t.to_owned())
}

pub fn agent_profile_id(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    if s.is_empty() || s.len() > 48 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes.len() != s.len() {
        return None;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return None;
    }
    for &b in &bytes[1..] {
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return None;
        }
    }
    let lower = s.to_ascii_lowercase();
    if matches!(lower.as_str(), "con" | "prn" | "aux" | "nul") {
        return None;
    }
    if (lower.starts_with("com") || lower.starts_with("lpt"))
        && lower.len() == 4
        && lower[3..].chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(s.to_owned())
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y - i32::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as i32;
    era as i64 * 146097 + doe as i64 - 719468
}

pub fn iso_millis(text: &str) -> Option<i64> {
    // The slices below are by byte, and would panic inside a longer character.
    if text.is_empty() || !text.is_ascii() {
        return None;
    }
    if text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}') != text {
        return None;
    }
    let mut rest = text;
    let year: i32;
    if rest.starts_with('+') || rest.starts_with('-') {
        if rest.len() < 7 {
            return None;
        }
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let year_part = &rest[1..7];
        if !year_part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let y: i32 = year_part.parse().ok()?;
        year = sign * y;
        rest = &rest[7..];
    } else {
        if rest.len() < 4 {
            return None;
        }
        let year_part = &rest[..4];
        if !year_part.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        year = year_part.parse().ok()?;
        rest = &rest[4..];
    }
    if !rest.starts_with('-') {
        return None;
    }
    if rest.len() < 3 || !rest[1..3].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let month: u32 = rest[1..3].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    rest = &rest[3..];
    if !rest.starts_with('-') || rest.len() < 3 || !rest[1..3].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let day: u32 = rest[1..3].parse().ok()?;
    if !(1..=31).contains(&day) {
        return None;
    }
    rest = &rest[3..];
    if rest.is_empty() {
        let base_days = days_from_civil(year, month, 1) + (day as i64 - 1);
        return Some(base_days * 86400000);
    }
    let sep = rest.chars().next()?;
    if sep != 'T' && sep != 't' && sep != ' ' {
        return None;
    }
    rest = &rest[1..];
    if rest.len() < 5
        || !rest[0..2].chars().all(|c| c.is_ascii_digit())
        || rest.chars().nth(2) != Some(':')
        || !rest[3..5].chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let hour: u32 = rest[0..2].parse().ok()?;
    let minute: u32 = rest[3..5].parse().ok()?;
    if hour > 24 || minute > 59 {
        return None;
    }
    rest = &rest[5..];
    let mut second: u32 = 0;
    let mut millis: u32 = 0;
    if rest.starts_with(':') {
        if rest.len() < 3 || !rest[1..3].chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        second = rest[1..3].parse().ok()?;
        if second > 59 {
            return None;
        }
        rest = &rest[3..];
        if rest.starts_with('.') {
            rest = &rest[1..];
            let mut frac_digits = String::new();
            for ch in rest.chars() {
                if ch.is_ascii_digit() {
                    frac_digits.push(ch);
                } else {
                    break;
                }
            }
            if frac_digits.is_empty() {
                return None;
            }
            let mut ms_str = String::new();
            for (i, ch) in frac_digits.chars().enumerate() {
                if i < 3 {
                    ms_str.push(ch);
                }
            }
            while ms_str.len() < 3 {
                ms_str.push('0');
            }
            millis = ms_str.parse().ok()?;
            rest = &rest[frac_digits.len()..];
        }
    }
    if hour == 24 && (minute != 0 || second != 0 || millis != 0) {
        return None;
    }
    let mut offset_minutes: i32 = 0;
    if rest.is_empty() || (rest.len() == 1 && (rest == "Z" || rest == "z")) {
    } else {
        if rest.len() != 6 {
            return None;
        }
        let sign = rest.chars().next()?;
        if sign != '+' && sign != '-' {
            return None;
        }
        if rest.chars().nth(3) != Some(':') {
            return None;
        }
        let hh = &rest[1..3];
        let mm = &rest[4..6];
        if !hh.chars().all(|c| c.is_ascii_digit()) || !mm.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let oh: i32 = hh.parse().ok()?;
        let om: i32 = mm.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        let total = oh * 60 + om;
        offset_minutes = if sign == '+' { total } else { -total };
    }
    let mut d = day as i32;
    let mut h = hour as i32;
    if h == 24 {
        h = 0;
        d += 1;
    }
    let base = days_from_civil(year, month, 1) + (d as i64 - 1);
    let mut time_ms = (h as i64 * 3600 + minute as i64 * 60 + second as i64) * 1000 + millis as i64;
    time_ms -= offset_minutes as i64 * 60 * 1000;
    let mut total_days = base;
    while time_ms < 0 {
        time_ms += 86400000;
        total_days -= 1;
    }
    while time_ms >= 86400000 {
        time_ms -= 86400000;
        total_days += 1;
    }
    Some(total_days * 86400000 + time_ms)
}

pub fn format_iso_millis(millis: i64) -> String {
    let days = millis.div_euclid(86400000);
    let time_ms = millis.rem_euclid(86400000);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    y += i64::from(m <= 2);
    let year = y as i32;
    let month = m as u32;
    let day = d as u32;
    let hour = (time_ms / 3600000) as u32;
    let minute = ((time_ms % 3600000) / 60000) as u32;
    let second = ((time_ms % 60000) / 1000) as u32;
    let ms = (time_ms % 1000) as u32;
    let year_str = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        let sign = if year < 0 { '-' } else { '+' };
        let abs = year.unsigned_abs();
        format!("{sign}{abs:06}")
    };
    format!("{year_str}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

pub fn iso_time(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    let ms = iso_millis(s)?;
    Some(format_iso_millis(ms))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn iso_cases() {
        let cases = vec![
            ("2026-01-01T00:00:00.000Z", Some("2026-01-01T00:00:00.000Z")),
            ("2026-01-01T00:00:00Z", Some("2026-01-01T00:00:00.000Z")),
            ("2026-01-01T00:00:00.5Z", Some("2026-01-01T00:00:00.500Z")),
            (
                "2026-01-01T00:00:00.123456Z",
                Some("2026-01-01T00:00:00.123Z"),
            ),
            (
                "2026-01-01T02:30:00+02:00",
                Some("2026-01-01T00:30:00.000Z"),
            ),
            ("2026-01-01T00:00:00", Some("2026-01-01T00:00:00.000Z")),
            ("2026-01-01", Some("2026-01-01T00:00:00.000Z")),
            ("2026-01-01 10:00:00Z", Some("2026-01-01T10:00:00.000Z")),
            ("2026-02-30T00:00:00Z", Some("2026-03-02T00:00:00.000Z")),
            ("2026-01-01T24:00:00Z", Some("2026-01-02T00:00:00.000Z")),
            (
                "+012026-01-01T00:00:00.000Z",
                Some("+012026-01-01T00:00:00.000Z"),
            ),
            ("1969-12-31T23:59:59.999Z", Some("1969-12-31T23:59:59.999Z")),
            ("2026-01-01t00:00:00z", Some("2026-01-01T00:00:00.000Z")),
            ("2026-01-01T00:00Z", Some("2026-01-01T00:00:00.000Z")),
            ("garbage", None),
            ("", None),
            ("  2026-01-01T00:00:00Z", None),
        ];
        for (input, expected) in cases {
            assert_eq!(
                iso_time(&json!(input)),
                expected.map(|s| s.to_owned()),
                "input {}",
                input
            );
        }
        assert_eq!(iso_time(&json!(5)), None);
        for input in [
            "202é-01-01",
            "+00202é-01-01",
            "2026-0é-01",
            "2026-01-0é",
            "2026-01-01é00:00:00Z",
            "2026-01-01T0é:00:00Z",
            "2026-01-01T00:0é:00Z",
            "2026-01-01T00:00:0éZ",
            "2026-01-01T00:00:00.é",
            "2026-01-01T00:00:00+0é:00",
            "２０２６-01-01",
        ] {
            assert_eq!(iso_time(&json!(input)), None, "{input}");
        }
        assert_eq!(iso_millis("1970-01-01T00:00:01.000Z"), Some(1000));
        assert_eq!(iso_millis("1969-12-31T23:59:59.999Z"), Some(-1));
        assert_eq!(format_iso_millis(-1), "1969-12-31T23:59:59.999Z");
    }

    #[test]
    fn trim_cases() {
        assert_eq!(trimmed_non_empty(&json!(" a ")), Some("a".to_owned()));
        assert_eq!(trimmed_non_empty(&json!("")), None);
        assert_eq!(trimmed_non_empty(&json!("   ")), None);
        assert_eq!(
            trimmed_non_empty(&json!("\u{00a0}x\u{3000}")),
            Some("x".to_owned())
        );
        assert_eq!(trimmed_non_empty(&json!("\u{feff}y")), Some("y".to_owned()));
        assert_eq!(
            trimmed_non_empty(&json!("\u{0085}z\u{0085}")),
            Some("\u{0085}z\u{0085}".to_owned())
        );
        assert_eq!(
            trimmed_non_empty(&json!("\u{200b}q")),
            Some("\u{200b}q".to_owned())
        );
        assert_eq!(
            trimmed_non_empty(&json!("\t\nw\r\u{000b}\u{000c}")),
            Some("w".to_owned())
        );
        assert_eq!(trimmed(&json!("  ")), Some("".to_owned()));
    }

    #[test]
    fn git_ref() {
        assert_eq!(git_ref_name(&json!(" main ")), Some("main".to_owned()));
        assert_eq!(
            git_ref_name(&json!("\u{00a0}main\u{3000}")),
            Some("\u{00a0}main\u{3000}".to_owned())
        );
        assert_eq!(git_ref_name(&json!("\t\n")), None);
        assert_eq!(
            git_ref_name(&json!("feature/x")),
            Some("feature/x".to_owned())
        );
    }

    #[test]
    fn ints() {
        assert_eq!(non_negative_int(&json!(0)), Some(0));
        assert_eq!(positive_int(&json!(0)), None);
        assert_eq!(non_negative_int(&json!(1)), Some(1));
        assert_eq!(positive_int(&json!(1)), Some(1));
        assert_eq!(non_negative_int(&json!(1.0)), Some(1));
        assert_eq!(positive_int(&json!(1.0)), Some(1));
        assert_eq!(non_negative_int(&json!(1.5)), None);
        assert_eq!(positive_int(&json!(1.5)), None);
        assert_eq!(non_negative_int(&json!(-1)), None);
        assert_eq!(non_negative_int(&json!("1")), None);
        assert_eq!(non_negative_int(&json!(9007199254740993i64)), None);
        assert_eq!(non_negative_int(&json!(1e21)), None);
    }

    #[test]
    fn slugs() {
        assert_eq!(provider_slug(&json!(" codex ")), Some("codex".to_owned()));
        assert_eq!(
            provider_slug(&json!("codex_2-b")),
            Some("codex_2-b".to_owned())
        );
        assert_eq!(provider_slug(&json!("2codex")), None);
        assert_eq!(provider_slug(&json!("co dex")), None);
        assert_eq!(provider_slug(&json!("a".repeat(65))), None);
        assert_eq!(provider_slug(&json!("")), None);
        assert_eq!(provider_slug(&json!("a".repeat(64))), Some("a".repeat(64)));

        assert_eq!(
            agent_profile_id(&json!("reviewer")),
            Some("reviewer".to_owned())
        );
        assert_eq!(agent_profile_id(&json!("a-b-1")), Some("a-b-1".to_owned()));
        assert_eq!(agent_profile_id(&json!("Reviewer")), None);
        assert_eq!(agent_profile_id(&json!("con")), None);
        assert_eq!(agent_profile_id(&json!(" reviewer")), None);
    }
}
