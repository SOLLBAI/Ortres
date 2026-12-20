//! Port of `packages/provider-muse/src/server/usageLimits.ts`.

use serde::{Deserialize, Serialize};

use crate::claude_result_failure::iso_from_epoch_ms;
use crate::provider_core::server_usage_limits::{ServerProviderUsageWindow, clamp_percent};

/// `LATEST_DATE_MS` from `protocol.ts`: the latest instant a JavaScript Date holds.
pub const LATEST_DATE_MS: f64 = 8.64e15;

/// `NAMED_RESET` from `usageLimits.ts`.
pub const NAMED_RESET: &str =
    r"\bresets at (\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2}))";

/// Inline `window` member of `MuseSubscriptionUsage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuseSubscriptionWindow {
    pub used_percent: f64,
    pub window_duration_mins: f64,
    pub resets_at_ms: f64,
}

/// Inline `weekly` member of `MuseSubscriptionUsage`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuseSubscriptionWeekly {
    pub used_percent: f64,
    pub resets_at_ms: f64,
}

/// `MuseSubscriptionUsage` from `protocol.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuseSubscriptionUsage {
    pub observed_at_ms: f64,
    pub tier: String,
    pub window: MuseSubscriptionWindow,
    pub weekly: MuseSubscriptionWeekly,
}

/// `ProviderUsageLimitsReport` from `snapshot.ts`, including its optional `authLabel`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderUsageLimitsReport {
    pub checked_at: String,
    pub windows: Vec<ServerProviderUsageWindow>,
    pub auth_label: Option<String>,
}

/// Inline `refusal.quota` member accepted by `museUsageLimitResetAt`.
#[derive(Debug, Clone, PartialEq)]
pub struct MuseUsageLimitQuota {
    pub resets_at_ms: f64,
}

/// Inline `refusal` member accepted by `museUsageLimitResetAt`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MuseUsageLimitRefusal {
    pub quota: Option<MuseUsageLimitQuota>,
    pub message: Option<String>,
}

fn trim_js(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn iso_millis(ms: f64) -> String {
    iso_from_epoch_ms(ms.trunc() as i64)
}

/// Muse's account-wide report as Limits windows, with its tier as the plan.
pub fn muse_usage_to_limits(usage: &MuseSubscriptionUsage) -> ProviderUsageLimitsReport {
    let tier = trim_js(&usage.tier);
    ProviderUsageLimitsReport {
        checked_at: iso_millis(usage.observed_at_ms),
        windows: vec![
            ServerProviderUsageWindow {
                id: "session".to_string(),
                kind: "session".to_string(),
                label: "Session".to_string(),
                model_ids: None,
                provider_ids: None,
                used_percent: clamp_percent(usage.window.used_percent),
                resets_at: Some(iso_millis(usage.window.resets_at_ms)),
                window_duration_mins: Some(usage.window.window_duration_mins as u64),
            },
            ServerProviderUsageWindow {
                id: "weekly".to_string(),
                kind: "weekly".to_string(),
                label: "Weekly".to_string(),
                model_ids: None,
                provider_ids: None,
                used_percent: clamp_percent(usage.weekly.used_percent),
                resets_at: Some(iso_millis(usage.weekly.resets_at_ms)),
                window_duration_mins: Some(7 * 24 * 60),
            },
        ],
        auth_label: (!tier.is_empty()).then(|| tier.to_string()),
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn contains_word_429(message: &str) -> bool {
    let bytes = message.as_bytes();
    (0..bytes.len().saturating_sub(2)).any(|index| {
        bytes.get(index..index + 3) == Some(b"429")
            && (index == 0 || !is_word_byte(bytes[index - 1]))
            && bytes.get(index + 3).is_none_or(|byte| !is_word_byte(*byte))
    })
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Credential proxies may omit error.quota from 429 refusals; inspect text too.
pub fn is_muse_usage_limit_failure(message: Option<&str>) -> bool {
    message.is_some_and(|message| {
        contains_word_429(message)
            && (contains_ascii_case_insensitive(message, "quota")
                || contains_ascii_case_insensitive(message, "usage limit"))
    })
}

fn two_digits(bytes: &[u8], at: usize) -> Option<i64> {
    let tens = *bytes.get(at)?;
    let ones = *bytes.get(at + 1)?;
    if !tens.is_ascii_digit() || !ones.is_ascii_digit() {
        return None;
    }
    Some(i64::from(tens - b'0') * 10 + i64::from(ones - b'0'))
}

fn four_digits(bytes: &[u8], at: usize) -> Option<i64> {
    let high = two_digits(bytes, at)?;
    let low = two_digits(bytes, at + 2)?;
    Some(high * 100 + low)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn parse_named_reset_timestamp(bytes: &[u8], start: usize) -> Option<(i64, usize)> {
    if bytes.get(start + 4) != Some(&b'-')
        || bytes.get(start + 7) != Some(&b'-')
        || !matches!(bytes.get(start + 10), Some(b'T' | b't'))
        || bytes.get(start + 13) != Some(&b':')
        || bytes.get(start + 16) != Some(&b':')
    {
        return None;
    }
    let year = four_digits(bytes, start)?;
    let month = two_digits(bytes, start + 5)?;
    let day = two_digits(bytes, start + 8)?;
    let hour = two_digits(bytes, start + 11)?;
    let minute = two_digits(bytes, start + 14)?;
    let second = two_digits(bytes, start + 17)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 24
        || minute > 59
        || second > 59
    {
        return None;
    }
    let mut cursor = start + 19;
    let mut millis = 0_i64;
    if bytes.get(cursor) == Some(&b'.') {
        cursor += 1;
        let fraction_start = cursor;
        while bytes.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        let fraction = bytes.get(fraction_start..cursor)?;
        if fraction.is_empty() {
            return None;
        }
        let mut scale = 100;
        for digit in fraction.iter().take(3) {
            millis += i64::from(*digit - b'0') * scale;
            scale /= 10;
        }
    }
    if hour == 24 && (minute != 0 || second != 0 || millis != 0) {
        return None;
    }
    let offset_ms = match bytes.get(cursor) {
        Some(b'Z' | b'z') => {
            cursor += 1;
            0_i64
        }
        Some(sign @ (b'+' | b'-')) => {
            let offset_hour = two_digits(bytes, cursor + 1)?;
            if bytes.get(cursor + 3) != Some(&b':') {
                return None;
            }
            let offset_minute = two_digits(bytes, cursor + 4)?;
            if offset_hour > 23 || offset_minute > 59 {
                return None;
            }
            cursor += 6;
            let magnitude = (offset_hour * 60 + offset_minute) * 60_000;
            if *sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };
    let local_ms = days_from_civil(year, month, day) * 86_400_000
        + hour * 3_600_000
        + minute * 60_000
        + second * 1000
        + millis;
    Some((local_ms - offset_ms, cursor))
}

fn named_reset_ms(message: &str) -> Option<i64> {
    let bytes = message.as_bytes();
    let needle = b"resets at ";
    for index in 0..bytes.len().saturating_sub(needle.len() - 1) {
        let Some(candidate) = bytes.get(index..index + needle.len()) else {
            continue;
        };
        if !candidate.eq_ignore_ascii_case(needle) || (index > 0 && is_word_byte(bytes[index - 1]))
        {
            continue;
        }
        if let Some((ms, _)) = parse_named_reset_timestamp(bytes, index + needle.len()) {
            return Some(ms);
        }
    }
    None
}

/// Resume only after all exhausted windows reset; use the latest future reset from quota, refusal, or usage.
pub fn muse_usage_limit_reset_at(
    usage: Option<&MuseSubscriptionUsage>,
    now_ms: f64,
    refusal: Option<&MuseUsageLimitRefusal>,
) -> Option<String> {
    let named = refusal
        .and_then(|refusal| refusal.message.as_deref())
        .and_then(named_reset_ms);
    let mut resets = Vec::new();
    if let Some(usage) = usage {
        if usage.window.used_percent >= 100.0 {
            resets.push(usage.window.resets_at_ms);
        }
        if usage.weekly.used_percent >= 100.0 {
            resets.push(usage.weekly.resets_at_ms);
        }
    }
    if let Some(quota) = refusal.and_then(|refusal| refusal.quota.as_ref()) {
        resets.push(quota.resets_at_ms);
    }
    if let Some(named) = named {
        resets.push(named as f64);
    }
    let latest = resets
        .into_iter()
        .filter(|ms| ms.is_finite() && *ms > now_ms && *ms <= LATEST_DATE_MS)
        .reduce(f64::max);
    latest.map(iso_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage() -> MuseSubscriptionUsage {
        MuseSubscriptionUsage {
            observed_at_ms: 1_791_447_762_610.0,
            tier: "tier-1".to_string(),
            window: MuseSubscriptionWindow {
                used_percent: 0.0,
                window_duration_mins: 300.0,
                resets_at_ms: 1_791_465_557_000.0,
            },
            weekly: MuseSubscriptionWeekly {
                used_percent: 5.0,
                resets_at_ms: 1_791_763_200_000.0,
            },
        }
    }

    const REAL_REFUSAL: &str = "API error 429: All credentials for model muse-wonder-1.0-contributor are cooling down (last error: rate_limit_exceeded: Subscription quota exhausted. Your usage window resets at 2026-10-13T10:45:52Z.) (after 10 provider attempts)";

    #[test]
    fn recognizes_metas_quota_refusal_and_no_other_failure() {
        assert!(is_muse_usage_limit_failure(Some(
            "API error 429: Subscription quota exhausted. Your usage window resets soon. (rate_limit_error)",
        )));
        assert!(is_muse_usage_limit_failure(Some(REAL_REFUSAL)));
        assert!(!is_muse_usage_limit_failure(Some(
            "API error 429: Rate limit exceeded. (rate_limit_error)",
        )));
        assert!(!is_muse_usage_limit_failure(Some(
            "Subscription quota exhausted.",
        )));
        assert!(!is_muse_usage_limit_failure(None));
    }

    #[test]
    fn resumes_once_every_exhausted_window_has_reset() {
        let now_ms = usage().observed_at_ms;
        let mut session_out = usage();
        session_out.window.used_percent = 103.0;
        assert_eq!(
            muse_usage_limit_reset_at(Some(&session_out), now_ms, None).as_deref(),
            Some("2026-10-08T13:19:17.000Z")
        );
        let mut both_out = session_out;
        both_out.weekly.used_percent = 100.0;
        assert_eq!(
            muse_usage_limit_reset_at(Some(&both_out), now_ms, None).as_deref(),
            Some("2026-10-12T00:00:00.000Z")
        );
    }

    #[test]
    fn takes_the_reset_a_refusal_names_or_types_when_no_report_has_one() {
        let base = usage();
        let now_ms = base.observed_at_ms;
        let named_refusal = MuseUsageLimitRefusal {
            quota: None,
            message: Some(REAL_REFUSAL.to_string()),
        };
        assert_eq!(
            muse_usage_limit_reset_at(None, now_ms, Some(&named_refusal)).as_deref(),
            Some("2026-10-13T10:45:52.000Z")
        );
        let quota = MuseUsageLimitQuota {
            resets_at_ms: base.window.resets_at_ms,
        };
        let quota_refusal = MuseUsageLimitRefusal {
            quota: Some(quota),
            message: None,
        };
        assert_eq!(
            muse_usage_limit_reset_at(Some(&base), now_ms, Some(&quota_refusal)).as_deref(),
            Some("2026-10-08T13:19:17.000Z")
        );
        let mut weekly_out = base;
        weekly_out.weekly.used_percent = 100.0;
        assert_eq!(
            muse_usage_limit_reset_at(Some(&weekly_out), now_ms, Some(&quota_refusal)).as_deref(),
            Some("2026-10-12T00:00:00.000Z")
        );
    }

    #[test]
    fn has_no_reset_time_unless_a_report_shows_a_used_up_window_that_resets_later() {
        let base = usage();
        let now_ms = base.observed_at_ms;
        assert_eq!(muse_usage_limit_reset_at(None, now_ms, None), None);
        assert_eq!(muse_usage_limit_reset_at(Some(&base), now_ms, None), None);
        let mut session_out = base;
        session_out.window.used_percent = 100.0;
        assert_eq!(
            muse_usage_limit_reset_at(Some(&session_out), session_out.window.resets_at_ms, None),
            None
        );
        let after_named_reset = 1_791_936_000_000.0;
        let named_refusal = MuseUsageLimitRefusal {
            quota: None,
            message: Some(REAL_REFUSAL.to_string()),
        };
        assert_eq!(
            muse_usage_limit_reset_at(None, after_named_reset, Some(&named_refusal)),
            None
        );
    }

    #[test]
    fn reports_the_session_and_weekly_windows_capped_at_100_with_the_tier_as_plan() {
        let mut session_out = usage();
        session_out.window.used_percent = 103.0;
        assert_eq!(
            muse_usage_to_limits(&session_out),
            ProviderUsageLimitsReport {
                checked_at: "2026-10-08T08:22:42.610Z".to_string(),
                auth_label: Some("tier-1".to_string()),
                windows: vec![
                    ServerProviderUsageWindow {
                        id: "session".to_string(),
                        kind: "session".to_string(),
                        label: "Session".to_string(),
                        model_ids: None,
                        provider_ids: None,
                        used_percent: 100.0,
                        resets_at: Some("2026-10-08T13:19:17.000Z".to_string()),
                        window_duration_mins: Some(300),
                    },
                    ServerProviderUsageWindow {
                        id: "weekly".to_string(),
                        kind: "weekly".to_string(),
                        label: "Weekly".to_string(),
                        model_ids: None,
                        provider_ids: None,
                        used_percent: 5.0,
                        resets_at: Some("2026-10-12T00:00:00.000Z".to_string()),
                        window_duration_mins: Some(10_080),
                    },
                ],
            }
        );
        let mut blank_tier = usage();
        blank_tier.tier = " ".to_string();
        assert!(muse_usage_to_limits(&blank_tier).auth_label.is_none());
    }
}
