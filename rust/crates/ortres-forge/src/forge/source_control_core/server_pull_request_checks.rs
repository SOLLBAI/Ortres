#![allow(dead_code)]
//! Pull request checks, ported from
//! `packages/source-control-core/src/server/pullRequestChecks.ts`.

use serde_json::Value;

/// `PullRequestCheck` from `packages/contracts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: String,
    pub description: Option<String>,
    pub url: Option<String>,
    pub native_id: Option<String>,
}

/// Pull request check entry passed to `dedupeChecks`: `(check, workflowName, at, sequence)`.
type CheckEntry = (
    PullRequestCheck,
    Option<String>,
    Option<String>,
    Option<i64>,
);

const ZONED_DATE_TIME_PATTERN: &str = r"^(?:\d{4}|[+-]\d{6})-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12]\d|3[01])T(?:(?:[01]\d|2[0-3]):[0-5]\d(?::[0-5]\d(?:\.\d+)?)?|24:00(?::00(?:\.0+)?)?)(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$";

#[derive(Debug, Clone, PartialEq, Eq)]
struct TimestampParts {
    time: Option<i64>,
    fraction: String,
}

fn parse_two_digits(text: &str, minimum: i64, maximum: i64) -> Option<i64> {
    if text.len() != 2 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = text.parse::<i64>().ok()?;
    ((minimum..=maximum).contains(&value)).then_some(value)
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

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn timestamp_parts(value: &str) -> TimestampParts {
    let invalid = || TimestampParts {
        time: None,
        fraction: String::new(),
    };
    let date_separator = value.find('-').unwrap_or(0);
    let year_text = &value[..date_separator];
    let year_bytes = year_text.as_bytes();
    let valid_year_text = (year_text.len() == 4
        && year_bytes.iter().all(|byte| byte.is_ascii_digit()))
        || (year_text.len() == 7
            && matches!(year_bytes.first(), Some(b'+' | b'-'))
            && year_bytes[1..].iter().all(|byte| byte.is_ascii_digit()));
    if !valid_year_text {
        return invalid();
    }
    let Ok(year) = year_text.parse::<i64>() else {
        return invalid();
    };
    let rest = &value[date_separator + 1..];
    if rest.len() < 6 {
        return invalid();
    }
    let month_text = &rest[..2];
    if rest.as_bytes().get(2) != Some(&b'-') {
        return invalid();
    }
    let day_text = &rest[3..5];
    let Some(month) = parse_two_digits(month_text, 1, 12) else {
        return invalid();
    };
    let Some(day) = parse_two_digits(day_text, 1, 31) else {
        return invalid();
    };
    if day > days_in_month(year, month) {
        return invalid();
    }
    let Some(separator) = rest.as_bytes().get(5).copied() else {
        return invalid();
    };
    if separator != b'T' && separator != b't' {
        return invalid();
    }
    let time_and_zone = &rest[6..];
    let (time_text, zone_text) = if let Some(stripped) = time_and_zone
        .strip_suffix('Z')
        .or_else(|| time_and_zone.strip_suffix('z'))
    {
        (stripped, "Z")
    } else {
        let zone_index = time_and_zone
            .char_indices()
            .find(|(_, ch)| *ch == '+' || *ch == '-')
            .map(|(index, _)| index);
        let Some(zone_index) = zone_index else {
            return invalid();
        };
        (&time_and_zone[..zone_index], &time_and_zone[zone_index..])
    };
    let offset_seconds = if zone_text == "Z" {
        0i64
    } else {
        let sign = if zone_text.starts_with('-') {
            -1i64
        } else {
            1i64
        };
        let digits = &zone_text[1..];
        if digits.len() != 5 || digits.as_bytes().get(2) != Some(&b':') {
            return invalid();
        }
        let Some(hours) = parse_two_digits(&digits[..2], 0, 23) else {
            return invalid();
        };
        let Some(minutes) = parse_two_digits(&digits[3..], 0, 59) else {
            return invalid();
        };
        sign * (hours * 3600 + minutes * 60)
    };
    let time_parts: Vec<&str> = time_text.split(':').collect();
    if time_parts.len() != 2 && time_parts.len() != 3 {
        return invalid();
    }
    let Some(hour) = parse_two_digits(time_parts[0], 0, 24) else {
        return invalid();
    };
    let Some(minute) = parse_two_digits(time_parts[1], 0, 59) else {
        return invalid();
    };
    let (second, fraction) = if time_parts.len() == 3 {
        let seconds_part = time_parts[2];
        let (second_text, fraction) = match seconds_part.split_once('.') {
            Some((second_text, fraction)) => (second_text, Some(fraction)),
            None => (seconds_part, None),
        };
        let Some(second) = parse_two_digits(second_text, 0, 59) else {
            return invalid();
        };
        if let Some(fraction) = fraction
            && (fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return invalid();
        }
        (second, fraction.unwrap_or("").to_owned())
    } else {
        (0, String::new())
    };
    let mut day = day;
    let hour = if hour == 24 {
        if minute != 0 || second != 0 || fraction.bytes().any(|byte| byte != b'0') {
            return invalid();
        }
        day += 1;
        0
    } else {
        hour
    };
    let days = days_from_civil(year, month, day);
    let local_seconds = hour * 3600 + minute * 60 + second;
    let time = (days * 86_400 + local_seconds - offset_seconds) * 1000;
    TimestampParts {
        time: Some(time),
        fraction,
    }
}

fn is_at_least_as_new(candidate: Option<&str>, kept: Option<&str>) -> bool {
    let Some(candidate) = candidate else {
        return kept.is_none();
    };
    let Some(kept) = kept else {
        return true;
    };
    let candidate_parts = timestamp_parts(candidate);
    let kept_parts = timestamp_parts(kept);
    match (candidate_parts.time, kept_parts.time) {
        (Some(candidate_time), Some(kept_time)) => {
            if candidate_time != kept_time {
                return candidate_time > kept_time;
            }
            let precision = candidate_parts
                .fraction
                .len()
                .max(kept_parts.fraction.len());
            let pad = |fraction: &str| {
                let mut padded = fraction.to_owned();
                while padded.len() < precision {
                    padded.push('0');
                }
                padded
            };
            pad(&candidate_parts.fraction) >= pad(&kept_parts.fraction)
        }
        _ => candidate >= kept,
    }
}

/// `rollupCheckStatuses`.
pub fn rollup_check_statuses(statuses: &[String]) -> Option<String> {
    if statuses.is_empty() {
        return None;
    }
    let has = |value: &str| statuses.iter().any(|status| status == value);
    if has("failure") || has("cancelled") {
        return Some("failing".to_owned());
    }
    if has("pending") || has("action-required") {
        return Some("pending".to_owned());
    }
    has("success").then(|| "passing".to_owned())
}

fn is_bad_status(check: &PullRequestCheck) -> bool {
    check.status == "failure" || check.status == "cancelled"
}

/// `sortChecks`.
pub fn sort_checks(checks: Vec<PullRequestCheck>) -> Vec<PullRequestCheck> {
    let mut sorted = checks;
    sorted.sort_by_key(|check| std::cmp::Reverse(is_bad_status(check)));
    sorted
}

/// `dedupeChecks`: newest entry per (workflowName, check.name), qualified when names collide.
pub fn dedupe_checks(entries: &[CheckEntry]) -> Vec<PullRequestCheck> {
    let mut newest_by_check: Vec<(String, CheckEntry)> = Vec::new();
    for entry in entries {
        let workflow_name = entry.1.clone().unwrap_or_default();
        let key = match serde_json::to_string(&[
            Value::String(workflow_name),
            Value::String(entry.0.name.clone()),
        ]) {
            Ok(key) => key,
            Err(_) => continue,
        };
        let existing = newest_by_check
            .iter()
            .position(|(existing_key, _)| existing_key == &key);
        if let Some(index) = existing {
            let kept = &newest_by_check[index].1;
            if !is_at_least_as_new(entry.2.as_deref(), kept.2.as_deref()) {
                continue;
            }
            if let (Some(entry_sequence), Some(kept_sequence)) = (entry.3, kept.3)
                && entry_sequence < kept_sequence
                && is_at_least_as_new(kept.2.as_deref(), entry.2.as_deref())
            {
                continue;
            }
            newest_by_check[index].1 = entry.clone();
        } else {
            newest_by_check.push((key, entry.clone()));
        }
    }
    let survivors: Vec<CheckEntry> = newest_by_check
        .into_iter()
        .map(|(_, entry)| entry)
        .collect();
    let mut counts_by_name: Vec<(String, usize)> = Vec::new();
    for entry in &survivors {
        let name = &entry.0.name;
        if let Some((_, count)) = counts_by_name
            .iter_mut()
            .find(|(existing, _)| existing == name)
        {
            *count += 1;
        } else {
            counts_by_name.push((name.clone(), 1));
        }
    }
    let checks: Vec<PullRequestCheck> = survivors
        .into_iter()
        .map(|entry| {
            let workflow_name = entry.1.unwrap_or_default();
            let count = counts_by_name
                .iter()
                .find(|(name, _)| name == &entry.0.name)
                .map(|(_, count)| *count)
                .unwrap_or(0);
            if !workflow_name.is_empty() && count > 1 {
                PullRequestCheck {
                    name: format!("{workflow_name} / {}", entry.0.name),
                    ..entry.0
                }
            } else {
                entry.0
            }
        })
        .collect();
    sort_checks(checks)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn check(name: &str, status: &str) -> PullRequestCheck {
        PullRequestCheck {
            name: name.to_owned(),
            status: status.to_owned(),
            description: None,
            url: None,
            native_id: None,
        }
    }

    fn entry(
        name: &str,
        status: &str,
        workflow_name: Option<&str>,
        at: Option<&str>,
        sequence: Option<i64>,
    ) -> CheckEntry {
        (
            check(name, status),
            workflow_name.map(str::to_owned),
            at.map(str::to_owned),
            sequence,
        )
    }

    fn statuses(checks: &[PullRequestCheck]) -> Vec<&str> {
        checks.iter().map(|check| check.status.as_str()).collect()
    }

    #[test]
    fn keeps_the_newer_instant_in_either_listing_order() {
        let cases = [
            ("2026-10-16T12:00:00+02:00", "2026-10-16T10:30:00Z"),
            ("2026-10-16T12:00:00.00009Z", "2026-10-16T12:00:00.0001Z"),
        ];
        for (older, newer) in cases {
            let old_run = entry("build", "success", None, Some(older), None);
            let new_run = entry("build", "failure", None, Some(newer), None);
            assert_eq!(
                statuses(&dedupe_checks(&[old_run.clone(), new_run.clone()])),
                vec!["failure"]
            );
            assert_eq!(
                statuses(&dedupe_checks(&[new_run, old_run])),
                vec!["failure"]
            );
        }
    }

    #[test]
    fn takes_the_last_copy_for_equal_instants() {
        let cases = [
            ("2026-10-16T12:00:00Z", "2026-10-16T14:00:00+02:00"),
            ("2026-10-16T24:00:00.000Z", "2026-10-17T00:00:00Z"),
            ("2026-10-16T12:00Z", "2026-10-16T12:00:00Z"),
        ];
        for (first, second) in cases {
            let forward = dedupe_checks(&[
                entry("build", "success", None, Some(first), None),
                entry("build", "failure", None, Some(second), None),
            ]);
            let reversed = dedupe_checks(&[
                entry("build", "success", None, Some(second), None),
                entry("build", "failure", None, Some(first), None),
            ]);
            assert_eq!(
                [forward[0].status.as_str(), reversed[0].status.as_str()],
                ["failure", "failure"]
            );
        }
    }

    #[test]
    fn takes_the_higher_sequence_when_instants_tie() {
        let final_entry = entry(
            "build",
            "success",
            None,
            Some("2026-10-12T10:14:29Z"),
            Some(15),
        );
        let pending = entry(
            "build",
            "pending",
            None,
            Some("2026-10-12T10:14:29Z"),
            Some(14),
        );
        assert_eq!(
            statuses(&dedupe_checks(&[final_entry.clone(), pending.clone()])),
            vec!["success"]
        );
        assert_eq!(
            statuses(&dedupe_checks(&[pending, final_entry])),
            vec!["success"]
        );
    }

    #[test]
    fn lets_a_newer_instant_win_over_a_higher_sequence() {
        let stale = entry(
            "build",
            "success",
            None,
            Some("2026-10-12T10:14:29Z"),
            Some(15),
        );
        let fresh = entry(
            "build",
            "failure",
            None,
            Some("2026-10-12T10:14:30Z"),
            Some(14),
        );
        assert_eq!(
            statuses(&dedupe_checks(&[stale.clone(), fresh.clone()])),
            vec!["failure"]
        );
        assert_eq!(statuses(&dedupe_checks(&[fresh, stale])), vec!["failure"]);
    }

    #[test]
    fn takes_the_last_copy_for_equal_instants_when_only_one_run_has_a_sequence() {
        let checks = dedupe_checks(&[
            entry(
                "build",
                "success",
                None,
                Some("2026-10-12T10:14:29Z"),
                Some(15),
            ),
            entry("build", "failure", None, Some("2026-10-12T10:14:29Z"), None),
        ]);
        assert_eq!(statuses(&checks), vec!["failure"]);
    }

    #[test]
    fn uses_text_fallback_for_incomplete_or_invalid_timestamps() {
        let cases = [
            ("2026-10-16", "2026-10-15T23:00:00-02:00", "success"),
            (
                "2026-10-16T00:00:00",
                "2026-10-15T23:00:00-02:00",
                "success",
            ),
            (
                "2026-10-16T24:00:00.0001Z",
                "2026-10-17T00:00:00Z",
                "failure",
            ),
        ];
        for (malformed, valid, expected) in cases {
            let malformed_run = entry("build", "success", None, Some(malformed), None);
            let valid_run = entry("build", "failure", None, Some(valid), None);
            assert_eq!(
                statuses(&dedupe_checks(&[malformed_run.clone(), valid_run.clone()])),
                vec![expected]
            );
            assert_eq!(
                statuses(&dedupe_checks(&[valid_run, malformed_run])),
                vec![expected]
            );
        }
    }

    #[test]
    fn uses_text_fallback_for_impossible_dates() {
        let malformed_run = entry("build", "success", None, Some("2026-02-30T00:00:00Z"), None);
        let valid_run = entry("build", "failure", None, Some("2026-03-01T00:00:00Z"), None);
        assert_eq!(
            statuses(&dedupe_checks(&[malformed_run.clone(), valid_run.clone()])),
            vec!["failure"]
        );
        assert_eq!(
            statuses(&dedupe_checks(&[valid_run, malformed_run])),
            vec!["failure"]
        );
    }

    #[test]
    fn holds_a_check_at_the_place_it_first_appeared() {
        let checks = dedupe_checks(&[
            entry(
                "lint",
                "success",
                Some("CI"),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
            entry(
                "test",
                "success",
                Some("CI"),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
            entry(
                "lint",
                "failure",
                Some("CI"),
                Some("2026-08-11T18:00:00Z"),
                None,
            ),
        ]);
        assert_eq!(
            checks
                .iter()
                .map(|check| (check.name.as_str(), check.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("lint", "failure"), ("test", "success")]
        );
    }

    #[test]
    fn puts_failed_and_cancelled_checks_first_preserving_group_order() {
        let checks = dedupe_checks(&[
            entry("lint", "failure", None, Some("2026-08-11T16:00:00Z"), None),
            entry("integration", "cancelled", None, None, None),
            entry("types", "pending", None, None, None),
            entry("unit", "failure", None, None, None),
            entry("format", "success", None, None, None),
            entry("lint", "success", None, Some("2026-08-11T18:00:00Z"), None),
        ]);
        assert_eq!(
            checks
                .iter()
                .map(|check| (check.name.as_str(), check.status.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("integration", "cancelled"),
                ("unit", "failure"),
                ("lint", "success"),
                ("types", "pending"),
                ("format", "success"),
            ]
        );
    }

    #[test]
    fn keeps_distinct_workflow_and_check_pairs_with_same_joined_text() {
        let checks = dedupe_checks(&[
            entry(
                "Linux tests",
                "success",
                Some("Build"),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
            entry(
                "tests",
                "success",
                Some("Build Linux"),
                Some("2026-08-11T17:00:00Z"),
                None,
            ),
            entry(
                "Linux tests",
                "failure",
                Some("Build"),
                Some("2026-08-11T18:00:00Z"),
                None,
            ),
        ]);
        assert_eq!(
            checks
                .iter()
                .map(|check| (check.name.as_str(), check.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("Linux tests", "failure"), ("tests", "success")]
        );
    }

    #[test]
    fn loses_an_undated_run_to_a_dated_one_in_either_order() {
        let undated = dedupe_checks(&[
            entry("build", "success", None, Some("2026-08-11T16:00:00Z"), None),
            entry("build", "pending", None, None, None),
        ]);
        let dated = dedupe_checks(&[
            entry("build", "pending", None, None, None),
            entry("build", "success", None, Some("2026-08-11T16:00:00Z"), None),
        ]);
        assert_eq!(
            [undated[0].status.as_str(), dated[0].status.as_str()],
            ["success", "success"]
        );
    }

    #[test]
    fn takes_the_last_copy_when_neither_run_is_dated() {
        let checks = dedupe_checks(&[
            entry("build", "pending", None, None, None),
            entry("build", "failure", None, None, None),
        ]);
        assert_eq!(statuses(&checks), vec!["failure"]);
    }

    #[test]
    fn keeps_two_workflows_that_name_a_job_the_same_and_says_which_is_which() {
        let checks = dedupe_checks(&[
            entry(
                "build",
                "success",
                Some("CI"),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
            entry(
                "build",
                "failure",
                Some("Release"),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
        ]);
        assert_eq!(
            checks
                .iter()
                .map(|check| (check.name.as_str(), check.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("Release / build", "failure"), ("CI / build", "success")]
        );
    }

    #[test]
    fn leaves_a_colliding_check_with_no_workflow_of_its_own_unqualified() {
        let checks = dedupe_checks(&[
            entry(
                "build",
                "success",
                Some(""),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
            entry(
                "build",
                "failure",
                Some("CI"),
                Some("2026-08-11T16:00:00Z"),
                None,
            ),
        ]);
        assert_eq!(
            checks
                .iter()
                .map(|check| check.name.as_str())
                .collect::<Vec<_>>(),
            vec!["CI / build", "build"]
        );
    }

    #[test]
    fn rollup_check_statuses_and_sort_cases() {
        assert_eq!(rollup_check_statuses(&[]), None);
        assert_eq!(
            rollup_check_statuses(&["success".to_owned(), "cancelled".to_owned()]).as_deref(),
            Some("failing")
        );
        assert_eq!(
            rollup_check_statuses(&["success".to_owned(), "action-required".to_owned()]).as_deref(),
            Some("pending")
        );
        assert_eq!(
            rollup_check_statuses(&["success".to_owned()]).as_deref(),
            Some("passing")
        );
        assert_eq!(rollup_check_statuses(&["neutral".to_owned()]), None);
        assert!(ZONED_DATE_TIME_PATTERN.starts_with("^(?:"));
    }
}
