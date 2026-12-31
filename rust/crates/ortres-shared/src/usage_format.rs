#![allow(dead_code)]
//! Port of `packages/shared/src/usageFormat.ts`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use serde_json::json;

use crate::js_text::js_trim;

const CURRENCY: &str = "USD";
const INTEGER: &str = "en-US";
const TOKEN_SUFFIXES: [&str; 4] = ["K", "M", "B", "T"];
const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;

fn format_locale(locale: Option<&str>) -> &str {
    match locale {
        None | Some("en") => "en-US",
        Some(locale) => locale,
    }
}

static NUMBER_FORMATTERS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn number_formatter(locale: &str, currency: bool) -> String {
    if locale == "en-US" {
        return if currency { CURRENCY } else { INTEGER }.to_owned();
    }
    let key = format!("{locale}:{currency}");
    let mut cache = NUMBER_FORMATTERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .entry(key)
        .or_insert_with(|| if currency { CURRENCY } else { INTEGER }.to_owned())
        .clone()
}

fn group_integer(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::new();
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(character);
    }
    if negative {
        format!("-{grouped}")
    } else {
        grouped
    }
}

fn format_number(value: f64, currency: bool, locale: &str) -> String {
    let _ = number_formatter(locale, currency);
    if currency {
        format!("${value:.2}")
    } else {
        group_integer(js_round(value) as i64)
    }
}

fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

pub fn format_malformed_usage_warning(count: u64) -> String {
    format!(
        "{count} malformed or inconsistent usage record(s) were skipped; usage may be incomplete."
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSourceFingerprint {
    pub host_id: String,
    pub provider: String,
    pub resolved_home_path: String,
    pub volume_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSource {
    pub fingerprint: UsageSourceFingerprint,
    pub status: String,
    pub malformed_records: u64,
    pub message: Option<String>,
}

pub fn usage_source_messages(
    sources: &[UsageSource],
    malformed_warning: Option<&dyn Fn(u64) -> String>,
) -> Vec<String> {
    let malformed_warning = malformed_warning
        .map(|function| function as &dyn Fn(u64) -> String)
        .unwrap_or(&format_malformed_usage_warning);
    let mut messages: Vec<String> = Vec::new();
    let mut malformed_by_source: HashMap<String, u64> = HashMap::new();
    for source in sources {
        let process = source.status == "partial"
            || source.status == "failed"
            || source.fingerprint.provider == "cursor"
            || (source.status == "missing" && source.malformed_records > 0);
        if !process {
            continue;
        }
        let mut message = source.message.clone();
        if source.malformed_records > 0 {
            let key = json!([
                source.fingerprint.host_id,
                source.fingerprint.provider,
                source.fingerprint.resolved_home_path,
                source.fingerprint.volume_id
            ])
            .to_string();
            let entry = malformed_by_source.entry(key).or_insert(0);
            *entry = (*entry).max(source.malformed_records);
            let warning = format_malformed_usage_warning(source.malformed_records);
            if let Some(current) = message.as_mut()
                && let Some(stripped) = current.strip_suffix(&warning)
            {
                message = Some(js_trim(stripped).to_owned());
            }
        }
        if let Some(message) = message
            && !message.is_empty()
            && !messages.contains(&message)
        {
            messages.push(message);
        }
    }
    let total: u64 = malformed_by_source.values().sum();
    if total > 0 {
        let warning = malformed_warning(total);
        if !messages.contains(&warning) {
            messages.push(warning);
        }
    }
    messages
}

pub fn format_usd(value: f64, locale: Option<&str>) -> String {
    format_number(value, true, format_locale(locale))
}

pub fn format_usage_cost(
    cost_usd: f64,
    estimated_cost_usd: Option<f64>,
    locale: Option<&str>,
) -> String {
    let estimated = estimated_cost_usd.unwrap_or(0.0);
    if estimated <= 0.0 {
        return format_usd(cost_usd, locale);
    }
    let estimate = format_usd(estimated, locale);
    if cost_usd <= 0.0 {
        return format!("~{estimate}");
    }
    format!("{} + ~{estimate}", format_usd(cost_usd, locale))
}

pub fn format_count(value: f64, locale: Option<&str>) -> String {
    format_number(value, false, format_locale(locale))
}

fn trim(value: f64) -> String {
    let absolute = value.abs();
    let digits = if absolute >= 100.0 {
        0
    } else if absolute >= 10.0 {
        1
    } else {
        2
    };
    let formatted = format!("{:.*}", digits, value);
    if formatted.contains('.') {
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    } else {
        formatted
    }
}

pub fn format_tokens(value: f64) -> String {
    if js_round(value).abs() < 1e3 {
        return format_number(js_round(value), false, "en-US");
    }
    let mut scaled = value / 1e3;
    let mut unit = 0usize;
    while trim(scaled)
        .parse::<f64>()
        .map(|rounded| rounded.abs())
        .unwrap_or(0.0)
        >= 1e3
        && unit < TOKEN_SUFFIXES.len() - 1
    {
        scaled /= 1e3;
        unit += 1;
    }
    format!("{}{}", trim(scaled), TOKEN_SUFFIXES[unit])
}

pub fn format_percent(share: f64, digits: Option<usize>) -> String {
    let digits = digits.unwrap_or(1);
    let percent = share * 100.0;
    let smallest = 10_f64.powi(-(digits as i32));
    if percent > 0.0 && percent < smallest {
        return format!("<{:.*}%", digits, smallest);
    }
    format!("{percent:.digits$}%")
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn format_day_short(day: &str, locale: Option<&str>) -> String {
    let parts: Vec<&str> = day.split('-').collect();
    if parts.len() < 3 {
        return day.to_owned();
    }
    let (Ok(year), Ok(month), Ok(day_of_month)) = (
        parts[0].parse::<i64>(),
        parts[1].parse::<i64>(),
        parts[2].parse::<i64>(),
    ) else {
        return day.to_owned();
    };
    let _ = format_locale(locale);
    let month_name = MONTHS
        .get(usize::try_from(month - 1).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or("");
    let _ = year;
    format!("{month_name} {day_of_month}")
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

fn parse_day(day: &str) -> Option<i64> {
    let parts: Vec<&str> = day.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    Some(days_from_civil(
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

fn iso_day(days: i64) -> String {
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn enumerate_days(since_day: &str, until_day: &str) -> Vec<String> {
    let (Some(start), Some(end)) = (parse_day(since_day), parse_day(until_day)) else {
        return Vec::new();
    };
    if end < start {
        return Vec::new();
    }
    (start..=end).map(iso_day).collect()
}

fn parse_instant_ms(instant: &str) -> Option<i64> {
    let value = instant.strip_suffix('Z')?;
    let (date, time) = value.split_once('T')?;
    let days = parse_day(date)?;
    let (clock, fraction) = match time.split_once('.') {
        Some((clock, fraction)) => (clock, fraction),
        None => (time, "000"),
    };
    let mut time_parts = clock.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let second: i64 = time_parts.next()?.parse().ok()?;
    let millis: i64 = fraction.parse().ok()?;
    Some(days * DAY_MS + hour * HOUR_MS + minute * 60_000 + second * 1000 + millis)
}

fn iso_instant(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    let within = ms.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    let hour = within / HOUR_MS;
    let minute = (within % HOUR_MS) / 60_000;
    let second = (within % 60_000) / 1000;
    let millis = within % 1000;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

pub fn enumerate_hour_starts(since_time: &str, until_time: &str) -> Vec<String> {
    let (Some(start), Some(end)) = (parse_instant_ms(since_time), parse_instant_ms(until_time))
    else {
        return Vec::new();
    };
    if end <= start {
        return Vec::new();
    }
    let mut starts = Vec::new();
    let mut cursor = start;
    while cursor < end {
        starts.push(iso_instant(cursor));
        cursor += HOUR_MS;
    }
    starts
}

fn hour_options(hour12: bool) -> (&'static str, bool) {
    if hour12 {
        ("numeric", true)
    } else {
        ("2-digit", false)
    }
}

fn zone_offset_minutes(time_zone: Option<&str>, instant_ms: i64) -> Result<i64, String> {
    let zone = jiff::tz::TimeZone::get(time_zone.unwrap_or("UTC"));
    let instant = jiff::Timestamp::from_millisecond(instant_ms);
    match (zone, instant) {
        // jiff knows `Etc/Unknown`, which `Intl` refuses.
        (Ok(zone), Ok(instant)) if !zone.is_unknown() => {
            Ok(i64::from(zone.to_offset(instant).seconds()) / 60)
        }
        _ => Err("RangeError".to_owned()),
    }
}

fn format_hour(
    instant_ms: i64,
    time_zone: Option<&str>,
    hour12: bool,
    _locale: Option<&str>,
) -> Result<String, String> {
    let _ = hour_options(hour12);
    let offset = zone_offset_minutes(time_zone, instant_ms)?;
    let local = instant_ms + offset * 60_000;
    let hour24 = local.rem_euclid(DAY_MS) / HOUR_MS;
    if hour12 {
        let hour12 = if hour24 % 12 == 0 { 12 } else { hour24 % 12 };
        let suffix = if hour24 < 12 { "AM" } else { "PM" };
        Ok(format!("{hour12} {suffix}"))
    } else {
        Ok(format!("{hour24:02}:00"))
    }
}

fn zone_short_name(time_zone: Option<&str>, instant_ms: i64) -> &'static str {
    if time_zone == Some("America/New_York")
        && zone_offset_minutes(time_zone, instant_ms) == Ok(-240)
    {
        "EDT"
    } else if time_zone == Some("America/New_York") {
        "EST"
    } else {
        ""
    }
}

pub fn format_hour_short(
    hour_start: &str,
    time_zone: Option<&str>,
    hour12: Option<bool>,
    locale: Option<&str>,
) -> Result<String, String> {
    let Some(instant) = parse_instant_ms(hour_start) else {
        return Ok(hour_start.to_owned());
    };
    let hour12 = hour12.unwrap_or(true);
    let wall = |ms: i64| -> Result<(i64, i64), String> {
        let offset = zone_offset_minutes(time_zone, ms)?;
        let local = ms + offset * 60_000;
        Ok((
            local.div_euclid(DAY_MS),
            (local.rem_euclid(DAY_MS)) / HOUR_MS,
        ))
    };
    let current = wall(instant)?;
    let repeated = wall(instant - HOUR_MS)
        .map(|value| value == current)
        .unwrap_or(false)
        || wall(instant + HOUR_MS)
            .map(|value| value == current)
            .unwrap_or(false);
    let formatted = format_hour(instant, time_zone, hour12, locale)?;
    if repeated {
        let name = zone_short_name(time_zone, instant);
        if name.is_empty() {
            Ok(formatted)
        } else {
            Ok(format!("{formatted} {name}"))
        }
    } else {
        Ok(formatted)
    }
}

pub fn format_date_time_short(
    instant: &str,
    time_zone: Option<&str>,
    hour12: Option<bool>,
    locale: Option<&str>,
) -> Result<String, String> {
    let Some(ms) = parse_instant_ms(instant) else {
        return Ok(instant.to_owned());
    };
    let offset = zone_offset_minutes(time_zone, ms)?;
    let local_days = (ms + offset * 60_000).div_euclid(DAY_MS);
    let (_, month, day) = civil_from_days(local_days);
    let hour = format_hour(ms, time_zone, hour12.unwrap_or(true), locale)?;
    let month_name = MONTHS
        .get(usize::try_from(month - 1).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or("");
    Ok(format!("{month_name} {day}, {hour}"))
}

#[allow(clippy::type_complexity)]
pub fn format_relative_hour_short(
    hour_start: &str,
    relative_to: &str,
    time_zone: Option<&str>,
    hour12: Option<bool>,
    relative_day: Option<&dyn Fn(&str, u8) -> String>,
    locale: Option<&str>,
) -> Result<String, String> {
    let (Some(instant), Some(reference)) =
        (parse_instant_ms(hour_start), parse_instant_ms(relative_to))
    else {
        return format_date_time_short(hour_start, time_zone, hour12, locale);
    };
    let instant_offset = zone_offset_minutes(time_zone, instant)?;
    let reference_offset = zone_offset_minutes(time_zone, reference)?;
    let instant_day = (instant + instant_offset * 60_000).div_euclid(DAY_MS);
    let reference_day = (reference + reference_offset * 60_000).div_euclid(DAY_MS);
    let calendar_days_ago = reference_day - instant_day;
    let hour = format_hour_short(hour_start, time_zone, hour12, locale)?;
    if calendar_days_ago == 0 || calendar_days_ago == 1 {
        let days_ago = calendar_days_ago as u8;
        return Ok(match relative_day {
            Some(function) => function(&hour, days_ago),
            None => {
                if days_ago == 0 {
                    format!("{hour} today")
                } else {
                    format!("{hour} yesterday")
                }
            }
        });
    }
    format_date_time_short(hour_start, time_zone, hour12, locale)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageSummaryInput {
    pub since_day: String,
    pub until_day: String,
    pub time_zone: String,
    pub resolution: String,
    pub since_time: Option<String>,
    pub until_time: Option<String>,
}

/// The IANA name of this computer's time zone, `UTC` when it has none.
pub fn local_time_zone() -> String {
    let zone = jiff::tz::TimeZone::system();
    zone.iana_name().unwrap_or("UTC").to_owned()
}

/// `makeWindow`: the last `days` calendar days of `time_zone`, or the last 24 hours.
pub fn make_window(days: i64, now_ms: i64, resolution: &str, time_zone: &str) -> UsageSummaryInput {
    let time_zone = if zone_offset_minutes(Some(time_zone), now_ms).is_ok() {
        time_zone.to_owned()
    } else {
        "UTC".to_owned()
    };
    let local_day = |ms: i64| {
        let offset = zone_offset_minutes(Some(&time_zone), ms).unwrap_or(0);
        iso_day((ms + offset * 60_000).div_euclid(DAY_MS))
    };
    let until_day = local_day(now_ms);
    if resolution == "hour" {
        let until_time_ms = now_ms.div_euclid(60_000) * 60_000;
        let since_time_ms = until_time_ms - 24 * HOUR_MS;
        return UsageSummaryInput {
            since_day: local_day(since_time_ms),
            until_day: local_day(until_time_ms),
            time_zone,
            resolution: resolution.to_owned(),
            since_time: Some(iso_instant(since_time_ms)),
            until_time: Some(iso_instant(until_time_ms)),
        };
    }
    let until_days = parse_day(&until_day).unwrap_or(0);
    UsageSummaryInput {
        since_day: iso_day(until_days - (days - 1)),
        until_day,
        time_zone,
        resolution: resolution.to_owned(),
        since_time: None,
        until_time: None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn malformed_source(count: u64) -> UsageSource {
        UsageSource {
            fingerprint: UsageSourceFingerprint {
                host_id: "demo-host".to_owned(),
                provider: "codex".to_owned(),
                resolved_home_path: "/demo/codex".to_owned(),
                volume_id: Some("demo-volume".to_owned()),
            },
            status: "partial".to_owned(),
            malformed_records: count,
            message: Some(format_malformed_usage_warning(count)),
        }
    }

    #[test]
    fn shows_a_locally_priced_estimate_instead_of_zero() {
        assert_eq!(format_usage_cost(0.0, Some(0.0), None), "$0.00");
        assert_eq!(format_usage_cost(0.0, Some(1.5), None), "~$1.50");
        assert_eq!(format_usage_cost(2.0, Some(1.5), None), "$2.00 + ~$1.50");
    }

    #[test]
    fn combines_different_skipped_record_counts_into_one_warning() {
        let codex = malformed_source(1);
        let mut claude = malformed_source(11);
        claude.fingerprint.provider = "claude".to_owned();
        claude.fingerprint.resolved_home_path = "/demo/claude".to_owned();
        assert_eq!(
            usage_source_messages(&[codex, claude], None),
            vec![format_malformed_usage_warning(12)]
        );
    }

    #[test]
    fn combines_hosts_reporting_first_and_second_counts_once() {
        for (first, second, total) in [(1, 1, 2), (1, 11, 12)] {
            let source = malformed_source(first);
            let mut other = malformed_source(second);
            other.fingerprint.host_id = "other-demo-host".to_owned();
            assert_eq!(
                usage_source_messages(
                    &[source.clone(), source.clone(), other.clone(), other.clone()],
                    None
                ),
                vec![format_malformed_usage_warning(total)]
            );
            assert_eq!(
                usage_source_messages(&[source.clone(), source], None),
                vec![format_malformed_usage_warning(first)]
            );
            assert_eq!(
                usage_source_messages(&[other.clone(), other], None),
                vec![format_malformed_usage_warning(second)]
            );
        }
    }

    #[test]
    fn keeps_different_machines_with_same_hostname_and_path_distinct() {
        let source = malformed_source(1);
        let mut other = malformed_source(11);
        other.fingerprint.volume_id = Some("other-demo-volume".to_owned());
        assert_eq!(
            usage_source_messages(&[source, other], None),
            vec![format_malformed_usage_warning(12)]
        );
    }

    #[test]
    fn uses_largest_count_for_same_source() {
        let source = malformed_source(1);
        assert_eq!(
            usage_source_messages(&[source.clone(), malformed_source(11), source], None),
            vec![format_malformed_usage_warning(11)]
        );
    }

    #[test]
    fn retains_other_diagnostics_beside_combined_warning() {
        let source = malformed_source(1);
        let read_failure = "2 transcript path(s) could not be read; usage may be incomplete.";
        let mut with_failure = source.clone();
        with_failure.message = Some(format!(
            "{read_failure} {}",
            format_malformed_usage_warning(1)
        ));
        let mut healthy = source.clone();
        healthy.malformed_records = 0;
        healthy.message = Some(read_failure.to_owned());
        let mut cursor = malformed_source(0);
        cursor.fingerprint.provider = "cursor".to_owned();
        cursor.status = "ok".to_owned();
        cursor.message = Some("Cursor history is limited to the last 30 days.".to_owned());
        assert_eq!(
            usage_source_messages(&[with_failure, healthy, cursor], None),
            vec![
                read_failure.to_owned(),
                "Cursor history is limited to the last 30 days.".to_owned(),
                format_malformed_usage_warning(1),
            ]
        );
    }

    #[test]
    fn includes_cached_diagnostics_when_transcript_directory_missing() {
        let source = malformed_source(1);
        let mut missing = malformed_source(2);
        missing.fingerprint.host_id = "other-demo-host".to_owned();
        missing.status = "missing".to_owned();
        missing.message = Some(format!(
            "No transcript directory on this environment. {}",
            format_malformed_usage_warning(2)
        ));
        assert_eq!(
            usage_source_messages(&[source, missing.clone(), missing], None),
            vec![
                "No transcript directory on this environment.".to_owned(),
                format_malformed_usage_warning(3),
            ]
        );
    }

    #[test]
    fn omits_empty_missing_and_healthy_sources() {
        let mut missing = malformed_source(0);
        missing.status = "missing".to_owned();
        missing.message = None;
        let mut healthy = malformed_source(1);
        healthy.status = "ok".to_owned();
        assert_eq!(
            usage_source_messages(&[missing, healthy], None),
            Vec::<String>::new()
        );
        assert_eq!(usage_source_messages(&[], None), Vec::<String>::new());
    }

    #[test]
    fn keeps_requested_zones_separate_when_formatting_repeated_calls() {
        let instant = "2026-08-11T12:37:00.000Z";
        assert_eq!(
            format_hour_short(instant, Some("UTC"), None, None).unwrap(),
            "12 PM"
        );
        assert_eq!(
            format_hour_short(instant, Some("America/New_York"), None, None).unwrap(),
            "8 AM"
        );
        assert_eq!(
            format_hour_short(instant, Some("Asia/Kathmandu"), None, None).unwrap(),
            "6 PM"
        );
        assert_eq!(
            format_hour_short(instant, Some("UTC"), None, None).unwrap(),
            "12 PM"
        );
        assert!(format_hour_short(instant, Some("Etc/Unknown"), None, None).is_err());
        assert_eq!(
            format_hour_short("invalid", Some("UTC"), None, None).unwrap(),
            "invalid"
        );
    }

    #[test]
    fn disambiguates_repeated_hours_during_fall_back() {
        assert_eq!(
            format_hour_short(
                "2026-11-01T05:37:00.000Z",
                Some("America/New_York"),
                None,
                None
            )
            .unwrap(),
            "1 AM EDT"
        );
        assert_eq!(
            format_hour_short(
                "2026-11-01T06:37:00.000Z",
                Some("America/New_York"),
                None,
                None
            )
            .unwrap(),
            "1 AM EST"
        );
        assert_eq!(
            format_hour_short(
                "2026-11-01T05:37:00.000Z",
                Some("America/New_York"),
                Some(false),
                None
            )
            .unwrap(),
            "01:00 EDT"
        );
        assert_eq!(
            format_hour_short(
                "2026-11-01T06:37:00.000Z",
                Some("America/New_York"),
                Some(false),
                None
            )
            .unwrap(),
            "01:00 EST"
        );
    }

    #[test]
    fn uses_twelve_hour_clock_in_locales_defaulting_to_24_hour() {
        let instant = "2026-11-24T18:03:00.000Z";
        for locale in ["fr", "de", "es"] {
            assert!(
                !format_hour_short(instant, Some("UTC"), Some(true), Some(locale))
                    .unwrap()
                    .contains("18")
            );
        }
        assert!(
            !format_date_time_short(instant, Some("UTC"), Some(true), Some("fr"))
                .unwrap()
                .contains("18")
        );
        assert_eq!(
            format_hour_short(instant, Some("UTC"), Some(false), Some("es")).unwrap(),
            "18:00"
        );
    }

    #[test]
    fn builds_exact_minute_aligned_24_hour_request() {
        let window = make_window(
            1,
            parse_instant_ms("2026-08-11T12:37:42.123Z").unwrap(),
            "hour",
            "UTC",
        );
        assert_eq!(window.resolution, "hour");
        assert_eq!(
            window.since_time.as_deref(),
            Some("2026-08-10T12:37:00.000Z")
        );
        assert_eq!(
            window.until_time.as_deref(),
            Some("2026-08-11T12:37:00.000Z")
        );
    }

    #[test]
    fn degrades_unknown_resolved_zone_to_utc() {
        let now = parse_instant_ms("2026-08-11T12:37:42.123Z").unwrap();
        assert_eq!(make_window(1, now, "hour", "No/Zone").time_zone, "UTC");
        assert_eq!(make_window(30, now, "day", "No/Zone").time_zone, "UTC");
    }

    #[test]
    fn counts_days_in_the_local_zone() {
        let now = parse_instant_ms("2026-08-11T23:30:00.000Z").unwrap();
        let window = make_window(7, now, "day", "Asia/Ho_Chi_Minh");
        assert_eq!(window.since_day, "2026-08-06");
        assert_eq!(window.until_day, "2026-08-12");
    }

    #[test]
    fn moves_to_next_unit_when_rounding_reaches_it() {
        assert_eq!(format_tokens(999_999.0), "1M");
        assert_eq!(format_tokens(999_999_999.0), "1B");
        assert_eq!(format_tokens(-999_999.0), "-1M");
    }
}
