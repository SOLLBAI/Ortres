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

/// Normalize host timestamps to UTC for cross-host string sorting.
pub fn to_iso_utc(value: &str) -> String {
    match value.parse::<jiff::Timestamp>() {
        Ok(timestamp) => {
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
        Err(_) => value.to_owned(),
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
        assert_eq!(to_iso_utc("2026-06-17"), "2026-06-17");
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
