//! Semver parsing, comparison and range checks, ported from
//! `packages/shared/src/semver.ts`.

use std::cmp::Ordering;

use crate::js_text::{is_js_space, js_trim, locale_compare};

const RANGE_OPERATORS: [&str; 6] = ["^", ">=", ">", "<=", "<", "="];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSemver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<String>,
}

fn is_semver_number_segment(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_u64_digits(text: &str) -> Option<u64> {
    if !is_semver_number_segment(text) {
        return None;
    }
    text.parse::<u64>().ok()
}

pub fn normalize_semver_version(version: &str) -> String {
    let without_build = js_trim(version).split('+').next().unwrap_or("");
    let mut parts = without_build.split('-');
    let main = parts.next().unwrap_or("");
    let prerelease = parts.collect::<Vec<_>>().join("-");
    let mut segments: Vec<String> = Vec::new();
    for segment in main.split('.') {
        let trimmed = js_trim(segment);
        if !trimmed.is_empty() {
            segments.push(trimmed.to_string());
        }
    }
    while !segments.is_empty() && segments.len() < 3 {
        segments.push("0".to_string());
    }
    let main = segments.join(".");
    if prerelease.is_empty() {
        main
    } else {
        format!("{main}-{prerelease}")
    }
}

fn parse_prerelease_segments(prerelease: &str) -> Vec<String> {
    prerelease
        .split('.')
        .map(js_trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn parse_semver(value: &str) -> Option<ParsedSemver> {
    let normalized = normalize_semver_version(value);
    let normalized = match normalized.strip_prefix('v') {
        Some(rest) => rest,
        None => normalized.as_str(),
    };
    let mut parts = normalized.split('-');
    let main = parts.next().unwrap_or("");
    let prerelease = parts.collect::<Vec<_>>().join("-");
    let segments: Vec<&str> = main.split('.').collect();
    let [major_segment, minor_segment, patch_segment] = segments.as_slice() else {
        return None;
    };
    if !is_semver_number_segment(major_segment)
        || !is_semver_number_segment(minor_segment)
        || !is_semver_number_segment(patch_segment)
    {
        return None;
    }
    let major = major_segment.parse::<u64>().ok()?;
    let minor = minor_segment.parse::<u64>().ok()?;
    let patch = patch_segment.parse::<u64>().ok()?;
    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease: parse_prerelease_segments(&prerelease),
    })
}

fn compare_prerelease_identifier(left: &str, right: &str) -> Ordering {
    let left_numeric = is_semver_number_segment(left);
    let right_numeric = is_semver_number_segment(right);
    if left_numeric && right_numeric {
        let left_trimmed = left.trim_start_matches('0');
        let right_trimmed = right.trim_start_matches('0');
        return left_trimmed
            .len()
            .cmp(&right_trimmed.len())
            .then_with(|| left_trimmed.cmp(right_trimmed));
    }
    if left_numeric {
        return Ordering::Less;
    }
    if right_numeric {
        return Ordering::Greater;
    }
    left.cmp(right)
}

/// The sign of `compareSemverVersions(left, right)`.
pub fn compare_semver_versions(left: &str, right: &str) -> Ordering {
    let (Some(parsed_left), Some(parsed_right)) = (parse_semver(left), parse_semver(right)) else {
        return locale_compare(left, right);
    };
    let core = parsed_left
        .major
        .cmp(&parsed_right.major)
        .then_with(|| parsed_left.minor.cmp(&parsed_right.minor))
        .then_with(|| parsed_left.patch.cmp(&parsed_right.patch));
    if core != Ordering::Equal {
        return core;
    }
    match (
        parsed_left.prerelease.is_empty(),
        parsed_right.prerelease.is_empty(),
    ) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    let length = parsed_left
        .prerelease
        .len()
        .max(parsed_right.prerelease.len());
    for index in 0..length {
        match (
            parsed_left.prerelease.get(index),
            parsed_right.prerelease.get(index),
        ) {
            (None, _) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(left_identifier), Some(right_identifier)) => {
                let comparison = compare_prerelease_identifier(left_identifier, right_identifier);
                if comparison != Ordering::Equal {
                    return comparison;
                }
            }
        }
    }
    Ordering::Equal
}

fn js_split_whitespace(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start: Option<usize> = None;
    for (index, character) in text.char_indices() {
        if is_js_space(character) {
            if let Some(begin) = start.take() {
                parts.push(&text[begin..index]);
            }
        } else if start.is_none() {
            start = Some(index);
        }
    }
    if let Some(begin) = start {
        parts.push(&text[begin..]);
    }
    parts
}

fn remove_operator_spaces(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut position = 0;
    while position < text.len() {
        let rest = &text[position..];
        let mut replaced = false;
        for operator in RANGE_OPERATORS {
            if !rest.starts_with(operator) {
                continue;
            }
            let after_operator = position + operator.len();
            let mut cursor = after_operator;
            let mut saw_space = false;
            for (offset, character) in text[after_operator..].char_indices() {
                if is_js_space(character) {
                    saw_space = true;
                    cursor = after_operator + offset + character.len_utf8();
                } else {
                    break;
                }
            }
            if !saw_space {
                continue;
            }
            let mut lookahead = cursor;
            if text.as_bytes().get(lookahead) == Some(&b'v') {
                lookahead += 1;
            }
            let has_digit = text
                .as_bytes()
                .get(lookahead)
                .is_some_and(|byte| byte.is_ascii_digit());
            if has_digit {
                output.push_str(operator);
                position = cursor;
                replaced = true;
                break;
            }
        }
        if replaced {
            continue;
        }
        if let Some(character) = rest.chars().next() {
            output.push(character);
            position += character.len_utf8();
        } else {
            break;
        }
    }
    output
}

struct RangeTarget {
    operator: &'static str,
    major: u64,
    minor: u64,
    patch: u64,
    minor_written: bool,
    patch_written: bool,
}

fn parse_range_comparator(token: &str) -> Option<RangeTarget> {
    let mut rest = js_trim(token);
    let mut operator = "=";
    for candidate in RANGE_OPERATORS {
        if let Some(after) = rest.strip_prefix(candidate) {
            operator = candidate;
            rest = after;
            break;
        }
    }
    rest = rest.trim_start_matches(is_js_space);
    if let Some(after) = rest.strip_prefix('v') {
        rest = after;
    }
    let bytes = rest.as_bytes();
    let mut position = 0;
    while position < bytes.len() && bytes[position].is_ascii_digit() {
        position += 1;
    }
    if position == 0 {
        return None;
    }
    let major = parse_u64_digits(&rest[..position])?;
    let mut minor = 0;
    let mut patch = 0;
    let mut minor_written = false;
    let mut patch_written = false;
    for index in 0..2 {
        if position < bytes.len() && bytes[position] == b'.' {
            position += 1;
            let start = position;
            while position < bytes.len() && bytes[position].is_ascii_digit() {
                position += 1;
            }
            if position == start {
                return None;
            }
            let value = parse_u64_digits(&rest[start..position])?;
            if index == 0 {
                minor = value;
                minor_written = true;
            } else {
                patch = value;
                patch_written = true;
            }
        } else {
            break;
        }
    }
    if position != bytes.len() {
        return None;
    }
    Some(RangeTarget {
        operator,
        major,
        minor,
        patch,
        minor_written,
        patch_written,
    })
}

fn is_prerelease_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-'
}

fn is_build_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-'
}

fn parse_range_version(normalized: &str) -> Option<(u64, u64, u64)> {
    let bytes = normalized.as_bytes();
    let length = bytes.len();
    let mut position = 0;
    let major_start = position;
    while position < length && bytes[position].is_ascii_digit() {
        position += 1;
    }
    if position == major_start {
        return None;
    }
    let major = parse_u64_digits(&normalized[major_start..position])?;
    let mut minor = 0;
    let mut patch = 0;
    if position < length && bytes[position] == b'.' {
        position += 1;
        let start = position;
        while position < length && bytes[position].is_ascii_digit() {
            position += 1;
        }
        if position == start {
            return None;
        }
        minor = parse_u64_digits(&normalized[start..position])?;
        if position < length && bytes[position] == b'.' {
            position += 1;
            let start = position;
            while position < length && bytes[position].is_ascii_digit() {
                position += 1;
            }
            if position == start {
                return None;
            }
            patch = parse_u64_digits(&normalized[start..position])?;
        }
    }
    if position < length && bytes[position] == b'-' {
        position += 1;
        let start = position;
        while position < length && is_prerelease_char(bytes[position]) {
            position += 1;
        }
        if position == start {
            return None;
        }
    }
    if position < length && bytes[position] == b'+' {
        position += 1;
        loop {
            let start = position;
            while position < length && is_build_char(bytes[position]) {
                position += 1;
            }
            if position == start {
                return None;
            }
            if position < length && bytes[position] == b'.' {
                position += 1;
                if position == length {
                    return None;
                }
            } else {
                break;
            }
        }
    }
    if position != length {
        return None;
    }
    Some((major, minor, patch))
}

fn comparator_matches(
    version_major: u64,
    version_minor: u64,
    version_patch: u64,
    comparator: &str,
) -> bool {
    let Some(target) = parse_range_comparator(comparator) else {
        return false;
    };
    let compared = (version_major, version_minor, version_patch).cmp(&(
        target.major,
        target.minor,
        target.patch,
    ));
    match target.operator {
        "^" => {
            if compared == Ordering::Less {
                return false;
            }
            if target.major > 0 || !target.minor_written {
                return version_major == target.major;
            }
            if target.minor > 0 || !target.patch_written {
                return version_major == 0 && version_minor == target.minor;
            }
            version_major == 0 && version_minor == 0 && version_patch == target.patch
        }
        ">=" => compared != Ordering::Less,
        ">" => compared == Ordering::Greater,
        "<=" => compared != Ordering::Greater,
        "<" => compared == Ordering::Less,
        "=" => compared == Ordering::Equal,
        _ => false,
    }
}

pub fn satisfies_semver_range(raw_version: &str, range: &str) -> bool {
    let trimmed = js_trim(raw_version);
    let normalized_version = match trimmed.strip_prefix('v') {
        Some(rest) => rest,
        None => trimmed,
    };
    let Some((version_major, version_minor, version_patch)) =
        parse_range_version(normalized_version)
    else {
        return false;
    };
    for group in range.split("||") {
        let normalized_group = remove_operator_spaces(js_trim(group));
        let comparators = js_split_whitespace(&normalized_group);
        if comparators.is_empty() {
            continue;
        }
        if comparators.iter().all(|comparator| {
            comparator_matches(version_major, version_minor, version_patch, comparator)
        }) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parsed(major: u64, minor: u64, patch: u64, prerelease: &[&str]) -> ParsedSemver {
        ParsedSemver {
            major,
            minor,
            patch,
            prerelease: prerelease.iter().map(|part| (*part).to_string()).collect(),
        }
    }

    #[test]
    fn normalizes_and_parses_versions() {
        let cases: &[(&str, &str, Option<ParsedSemver>)] = &[
            ("1.2.3", "1.2.3", Some(parsed(1, 2, 3, &[]))),
            (" v1.2 ", "v1.2.0", Some(parsed(1, 2, 0, &[]))),
            ("1", "1.0.0", Some(parsed(1, 0, 0, &[]))),
            (
                "1.2.3-beta.1+build.5",
                "1.2.3-beta.1",
                Some(parsed(1, 2, 3, &["beta", "1"])),
            ),
            ("1..2", "1.2.0", Some(parsed(1, 2, 0, &[]))),
            ("", "", None),
            ("1.2.3.4", "1.2.3.4", None),
            (
                "v1.2.3-rc-1",
                "v1.2.3-rc-1",
                Some(parsed(1, 2, 3, &["rc-1"])),
            ),
            ("1.2.3-", "1.2.3", Some(parsed(1, 2, 3, &[]))),
            ("1.x.0", "1.x.0", None),
            ("01.2.3", "01.2.3", Some(parsed(1, 2, 3, &[]))),
        ];
        for (input, normalized, parsed_value) in cases {
            assert_eq!(normalize_semver_version(input), *normalized);
            assert_eq!(parse_semver(input), *parsed_value);
        }
    }

    #[test]
    fn compares_versions_and_prereleases() {
        let cases = [
            ("1.2.3", "1.2.4", Ordering::Less),
            ("2.0.0", "1.9.9", Ordering::Greater),
            ("1.0.0", "1.0.0", Ordering::Equal),
            ("10.0.0", "9.0.0", Ordering::Greater),
            ("1.0.0-alpha", "1.0.0", Ordering::Less),
            ("1.0.0", "1.0.0-alpha", Ordering::Greater),
            ("1.0.0-alpha", "1.0.0-alpha.1", Ordering::Less),
            ("1.0.0-alpha.1", "1.0.0-alpha.beta", Ordering::Less),
            ("1.0.0-beta.2", "1.0.0-beta.11", Ordering::Less),
            ("1.0.0-rc.1", "1.0.0-beta.11", Ordering::Greater),
            ("v1.2", "1.2.0", Ordering::Equal),
            (
                "1.0.0-99999999999999999999",
                "1.0.0-99999999999999999998",
                Ordering::Greater,
            ),
            ("abc", "abd", Ordering::Less),
            ("1.2.3", "abc", Ordering::Less),
        ];
        for (left, right, expected) in cases {
            assert_eq!(
                compare_semver_versions(left, right),
                expected,
                "{left} vs {right}"
            );
        }
    }

    #[test]
    fn checks_supported_ranges() {
        let matches = [
            ("22.12.0", "^22.12 || >=24"),
            ("24.0.0", "^22.12 || >=24"),
            ("v20.19.1", ">=20.19.0 <21"),
            ("0.2.5", "^0.2.3"),
            ("0.0.3", "^0.0.3"),
            ("1.5.0", "^1"),
            ("1.2.3-beta", "=1.2.3"),
            ("1.2.3+build.1", "1.2.3"),
            ("1.2", "> 1.1"),
            ("1.2.3", "<= 1.2.3"),
            ("0.1.0", "^0"),
            ("0.1.0", "^0.1"),
        ];
        for (version, range) in matches {
            assert!(
                satisfies_semver_range(version, range),
                "{version} in {range}"
            );
        }
        let misses = [
            ("23.1.0", "^22.12 || >=24"),
            ("21.0.0", ">=20.19.0 <21"),
            ("0.3.0", "^0.2.3"),
            ("0.0.4", "^0.0.3"),
            ("2.0.0", "^1"),
            ("1.2.3", "~1.2"),
            ("abc", ">=1"),
            ("1.2.3", ""),
        ];
        for (version, range) in misses {
            assert!(
                !satisfies_semver_range(version, range),
                "{version} not in {range}"
            );
        }
    }

    #[test]
    fn handles_carets_gaps_build_metadata_and_invalid_text() {
        assert!(satisfies_semver_range("0.5.0", "^0"));
        assert!(satisfies_semver_range("0.0.4", "^0.0"));
        assert!(!satisfies_semver_range("1.0.0", "^0"));
        assert!(!satisfies_semver_range("0.1.0", "^0.0"));
        assert!(satisfies_semver_range("24.9.0", ">=24.0 <24.10"));
        assert!(!satisfies_semver_range("24.10.0", ">=24.0 <24.10"));
        assert!(satisfies_semver_range("24.9.0", ">=\t24.0 <\n24.10"));
        assert!(satisfies_semver_range("22.16.0", "^\t22.16 || >=\n24.10"));
        assert!(satisfies_semver_range("24.10.0+vendor.1", ">=24.10"));
        assert!(!satisfies_semver_range("24.10.0+vendor..1", ">=24.10"));
        assert!(!satisfies_semver_range("24.9.9+vendor.1", ">=24.10"));
        assert!(!satisfies_semver_range("24.9.9", ">=24.10"));
    }
}
