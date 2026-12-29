//! `server.getUsageSummary`: `readSummary` and `scanSummary` in
//! apps/server/src/usage/UsageService.ts.
//!
//! A summary is built from every provider's local transcripts. This module
//! holds the input checks: Rust answers the `invalidWindow` errors
//! `scanSummary` fails with before it reads anything, for payloads Node decodes
//! unchanged. The scan is `usage_service::scan_summary`, wired in `usage_instances::answer`.
//!
//! [`DayFormatter`] is `makeDayFormatter` (usageAggregation.ts) for IANA zones,
//! which the scan and the aggregator bucket by.

#![allow(dead_code)]

use crate::methods::is_untrimmed;
use jiff::Timestamp;
use jiff::tz::{self, TimeZone};
use serde_json::{Value, json};

/// `MAX_HOURLY_WINDOW_MS` in UsageService.ts.
const MAX_HOURLY_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// The keys of `UsageSummaryInput` in packages/contracts/src/usage.ts.
const INPUT_KEYS: [&str; 9] = [
    "sinceDay",
    "untilDay",
    "timeZone",
    "resolution",
    "sinceTime",
    "untilTime",
    "awaitRefresh",
    "provisional",
    "modelFilter",
];

/// A `TrimmedNonEmptyString` Node keeps as is.
fn is_plain_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| !text.is_empty() && is_untrimmed(text))
}

/// `UsageDay`: a plain `^\d{4}-\d{2}-\d{2}$`.
fn is_usage_day(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        let bytes = text.as_bytes();
        bytes.len() == 10
            && bytes.iter().enumerate().all(|(index, byte)| match index {
                4 | 7 => *byte == b'-',
                _ => byte.is_ascii_digit(),
            })
    })
}

/// `UsageModelSelector`, with no key Node would drop.
fn is_model_selector(value: &Value) -> bool {
    value.as_object().is_some_and(|selector| {
        selector
            .keys()
            .all(|key| key == "provider" || key == "model")
            && selector.get("model").is_some_and(is_plain_text)
            && selector.get("provider").is_none_or(is_plain_text)
    })
}

/// `UsageModelFilter`, with no key Node would drop.
fn is_model_filter(value: &Value) -> bool {
    value.as_object().is_some_and(|filter| {
        filter.iter().all(|(key, selectors)| {
            (key == "include" || key == "exclude")
                && selectors
                    .as_array()
                    .is_some_and(|selectors| selectors.iter().all(is_model_selector))
        })
    })
}

/// `UsageSummaryInput`; anything it would reject or rewrite, and any key it
/// does not name, goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    let Some(input) = payload.as_object() else {
        return false;
    };
    let optional = |key: &str, valid: fn(&Value) -> bool| input.get(key).is_none_or(valid);
    input.keys().all(|key| INPUT_KEYS.contains(&key.as_str()))
        && input.get("sinceDay").is_some_and(is_usage_day)
        && input.get("untilDay").is_some_and(is_usage_day)
        && input.get("timeZone").is_some_and(is_plain_text)
        && optional("resolution", |value| {
            matches!(value.as_str(), Some("day" | "hour"))
        })
        && optional("sinceTime", is_plain_text)
        && optional("untilTime", is_plain_text)
        && optional("awaitRefresh", Value::is_boolean)
        && optional("provisional", Value::is_boolean)
        && optional("modelFilter", is_model_filter)
}

fn invalid_window(detail: String) -> Value {
    json!({ "_tag": "UsageReadError", "reason": "invalidWindow", "detail": detail })
}

/// The `UsageReadError` `scanSummary` fails a valid payload with before reading
/// any transcript, when Rust is sure of it. `None` means Node answers: a summary,
/// or an error that depends on how JavaScript reads a date.
pub fn window_error(payload: &Value) -> Option<Value> {
    let since_day = payload.get("sinceDay")?.as_str()?;
    let until_day = payload.get("untilDay")?.as_str()?;
    // Both are ASCII digits and dashes, so byte order is JavaScript's string order.
    if since_day > until_day {
        return Some(invalid_window(format!(
            "sinceDay '{since_day}' is after untilDay '{until_day}'"
        )));
    }
    if payload.get("resolution").and_then(Value::as_str) == Some("hour") {
        let (Some(since_time), Some(until_time)) = (
            payload.get("sinceTime").and_then(Value::as_str),
            payload.get("untilTime").and_then(Value::as_str),
        ) else {
            return Some(invalid_window(
                "Hourly usage requires valid sinceTime and untilTime instants".to_string(),
            ));
        };
        // `DateTime.make` reads many forms; only the one `toISOString` writes is read here.
        let since_ms = crate::iso::parse(since_time)?;
        let until_ms = crate::iso::parse(until_time)?;
        let duration_ms = until_ms - since_ms;
        if duration_ms <= 0 || duration_ms > MAX_HOURLY_WINDOW_MS {
            return Some(invalid_window(
                "Hourly usage window must be greater than zero and at most 24 hours".to_string(),
            ));
        }
    }
    // `DateTime.make("YYYY-MM-DDT00:00:00Z")` is `new Date(...)`: V8 takes days up to 31
    // in every month (February 30 is March 1) and rejects month 0 or 13 and day 0 or 32.
    let field = |range: std::ops::Range<usize>| since_day.get(range)?.parse::<u8>().ok();
    let (month, day) = (field(5..7)?, field(8..10)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Some(invalid_window(format!(
            "sinceDay '{since_day}' is not a valid date"
        )));
    }
    None
}

/// Zones whose rules in jiff's bundled tz database (2026f) differ from Node's
/// ICU data (2026c in Node 24.21) somewhere in 1970-2099. Requests in them go to Node.
const NODE_DIFFERS: [&str; 9] = [
    "America/Bogota",
    "America/Havana",
    "America/Inuvik",
    "America/Rainy_River",
    "America/Winnipeg",
    "Asia/Tehran",
    "Canada/Central",
    "Cuba",
    "Iran",
];

/// `Intl.DateTimeFormat` rejects these names, and Node then falls back to UTC.
const NODE_REJECTS: [&str; 1] = ["Factory"];

/// 2100-01-01T00:00:00Z; days are compared with Node from 1970 up to here.
const LAST_COMPARED_MS: i64 = 4_102_444_800_000;

/// `makeDayFormatter(timeZone)` in usageAggregation.ts: the `YYYY-MM-DD` day a
/// timestamp falls on in an IANA zone, as `Intl.DateTimeFormat("en-CA")` writes it.
///
/// Its quarter-hour cache only reuses a day when both ends of the slot agree,
/// and a day changes at most once inside a slot, so it equals formatting each
/// timestamp exactly.
pub struct DayFormatter {
    zone: TimeZone,
}

impl DayFormatter {
    /// `None` for a name Node may read differently: one the bundled database
    /// lacks (Node may know it, or fall back to UTC), one Node rejects, or one
    /// whose rules differ from Node's. Names match without ASCII case, as in both. Without Node
    /// the bundled rules count, and UTC for a name they lack.
    pub fn new(time_zone: &str) -> Option<Self> {
        if ortres_fs::collation::alone() {
            let zone = tz::db().get(time_zone).unwrap_or(TimeZone::UTC);
            return Some(Self { zone });
        }
        let named = |names: &[&str]| {
            names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(time_zone))
        };
        let listed = tz::db()
            .available()
            .any(|name| name.as_str().eq_ignore_ascii_case(time_zone));
        if !listed || named(&NODE_REJECTS) || named(&NODE_DIFFERS) {
            return None;
        }
        let zone = tz::db().get(time_zone).ok()?;
        Some(Self { zone })
    }

    /// `None` outside 1970-2099, the years compared with Node.
    pub fn day(&self, timestamp_ms: i64) -> Option<String> {
        if !(0..LAST_COMPARED_MS).contains(&timestamp_ms) {
            return None;
        }
        let local = self
            .zone
            .to_datetime(Timestamp::from_millisecond(timestamp_ms).ok()?);
        Some(format!(
            "{:04}-{:02}-{:02}",
            local.year(),
            local.month(),
            local.day()
        ))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn input(fields: Value) -> Value {
        let mut payload = json!({
            "sinceDay": "2026-03-01",
            "untilDay": "2026-03-08",
            "timeZone": "America/New_York",
        });
        if let (Some(payload), Some(fields)) = (payload.as_object_mut(), fields.as_object()) {
            for (key, value) in fields {
                payload.insert(key.clone(), value.clone());
            }
        }
        payload
    }

    #[test]
    fn usage_summary_accepts_only_inputs_node_decodes_unchanged() {
        assert!(is_valid_input(&input(json!({}))));
        assert!(is_valid_input(&input(json!({
            "resolution": "hour",
            "sinceTime": "2026-03-01T00:00:00.000Z",
            "untilTime": "2026-03-01T12:00:00.000Z",
            "awaitRefresh": true,
            "provisional": false,
            "modelFilter": { "include": [{ "model": "gpt-5" }], "exclude": [{ "provider": "codex", "model": "o3" }] },
        }))));
        for fields in [
            json!({ "sinceDay": "2026-3-01" }),
            json!({ "sinceDay": " 2026-03-01" }),
            json!({ "untilDay": "2026-03-08T00:00:00Z" }),
            json!({ "untilDay": null }),
            json!({ "timeZone": "" }),
            json!({ "timeZone": " UTC" }),
            json!({ "timeZone": 7 }),
            json!({ "resolution": "week" }),
            json!({ "sinceTime": "" }),
            json!({ "untilTime": "2026-03-01T00:00:00.000Z\n" }),
            json!({ "awaitRefresh": "true" }),
            json!({ "provisional": null }),
            json!({ "modelFilter": null }),
            json!({ "modelFilter": { "include": [{ "model": " gpt-5" }] } }),
            json!({ "modelFilter": { "include": [{ "provider": "codex" }] } }),
            json!({ "modelFilter": { "include": [{ "model": "gpt-5", "extra": 1 }] } }),
            json!({ "modelFilter": { "only": [] } }),
            json!({ "extra": true }),
        ] {
            assert!(!is_valid_input(&input(fields.clone())), "{fields}");
        }
        assert!(!is_valid_input(&json!(null)));
        assert!(!is_valid_input(
            &json!({ "sinceDay": "2026-03-01", "untilDay": "2026-03-08" })
        ));
    }

    /// Expected errors follow `scanSummary`'s checks in order; which dates
    /// `DateTime.make` (effect 4.1.5, Node 24.21) accepts was recorded in Node:
    /// days 1-31 in any month, months 1-12.
    #[test]
    fn usage_summary_answers_invalid_windows_like_node() {
        let error = |detail: &str| Some(invalid_window(detail.to_string()));
        let hourly = |since: &str, until: &str| json!({ "resolution": "hour", "sinceTime": since, "untilTime": until });
        let cases = [
            (json!({}), None),
            (
                json!({ "sinceDay": "2026-03-09" }),
                error("sinceDay '2026-03-09' is after untilDay '2026-03-08'"),
            ),
            // The order check comes first, even for a day Node cannot read.
            (
                json!({ "sinceDay": "2026-13-01", "untilDay": "2026-12-31" }),
                error("sinceDay '2026-13-01' is after untilDay '2026-12-31'"),
            ),
            (json!({ "sinceDay": "2026-02-30" }), None),
            (json!({ "sinceDay": "2026-02-31" }), None),
            (json!({ "sinceDay": "2026-01-31" }), None),
            (
                json!({ "sinceDay": "2026-00-10" }),
                error("sinceDay '2026-00-10' is not a valid date"),
            ),
            (
                json!({ "sinceDay": "2026-03-00" }),
                error("sinceDay '2026-03-00' is not a valid date"),
            ),
            (
                json!({ "sinceDay": "2026-01-32" }),
                error("sinceDay '2026-01-32' is not a valid date"),
            ),
            // An unreadable untilDay is not checked; Node scans with it.
            (json!({ "untilDay": "2026-13-01" }), None),
            // Day resolution ignores the instants.
            (json!({ "sinceTime": "garbage" }), None),
            (
                json!({ "resolution": "hour" }),
                error("Hourly usage requires valid sinceTime and untilTime instants"),
            ),
            (
                json!({ "resolution": "hour", "sinceTime": "2026-03-01T00:00:00.000Z" }),
                error("Hourly usage requires valid sinceTime and untilTime instants"),
            ),
            (
                hourly("2026-03-01T00:00:00.000Z", "2026-03-01T00:00:00.000Z"),
                error("Hourly usage window must be greater than zero and at most 24 hours"),
            ),
            (
                hourly("2026-03-01T12:00:00.000Z", "2026-03-01T11:59:59.999Z"),
                error("Hourly usage window must be greater than zero and at most 24 hours"),
            ),
            (
                hourly("2026-03-01T00:00:00.000Z", "2026-03-02T00:00:00.001Z"),
                error("Hourly usage window must be greater than zero and at most 24 hours"),
            ),
            (
                hourly("2026-03-01T00:00:00.000Z", "2026-03-02T00:00:00.000Z"),
                None,
            ),
            // Other forms DateTime.make reads (or rejects) are left to Node.
            (hourly("garbage", "2026-03-01T00:00:00.000Z"), None),
            (hourly("2026-03-01T00:00:00Z", "2026-03-01T00:00:00Z"), None),
            (
                hourly("2026-03-01T00:00:00.000Z", "2026-03-01T00:00:00+07:00"),
                None,
            ),
            // The hourly checks come before the day check.
            (
                json!({
                    "sinceDay": "2026-00-01",
                    "resolution": "hour",
                    "sinceTime": "2026-03-01T00:00:00.000Z",
                    "untilTime": "2026-03-01T01:00:00.000Z",
                }),
                error("sinceDay '2026-00-01' is not a valid date"),
            ),
            (
                json!({ "sinceDay": "2026-00-01", "resolution": "hour" }),
                error("Hourly usage requires valid sinceTime and untilTime instants"),
            ),
        ];
        for (fields, expected) in cases {
            let payload = input(fields.clone());
            assert!(is_valid_input(&payload), "{fields}");
            assert_eq!(window_error(&payload), expected, "{fields}");
            assert_eq!(
                is_valid_input(&payload) && window_error(&payload).is_some(),
                expected.is_some(),
                "{fields}"
            );
        }
    }

    /// The errors a running Node server answered (`rust/fixtures/golden/server.getUsageSummary`).
    /// Whole summaries are compared by `usage_service::tests::full_summary_matches_node`.
    #[test]
    fn usage_summary_answers_every_recorded_case_like_node() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../fixtures/golden/server.getUsageSummary/cases.json"
        ))
        .expect("cases");
        let node: Vec<Value> =
            include_str!("../../../fixtures/golden/server.getUsageSummary/node.ndjson")
                .lines()
                .map(|line| serde_json::from_str(line).expect("golden line"))
                .collect();
        assert_eq!(cases.len(), node.len());
        for (case, expected) in cases.iter().zip(node) {
            let payload = &case["payload"];
            assert!(is_valid_input(payload), "{}", case["name"]);
            assert_eq!(
                window_error(payload).as_ref(),
                Some(&expected["exit"]["err"]["reasons"][0]["error"]),
                "{}",
                case["name"]
            );
        }
    }

    #[test]
    fn usage_summary_hands_back_zones_node_may_read_differently() {
        for zone in [
            "Factory",
            "factory",
            "Not/AZone",
            "+05:30",
            "EST5EDT ",
            "America/Winnipeg",
            "america/havana",
            "Iran",
        ] {
            assert!(DayFormatter::new(zone).is_none(), "{zone}");
        }
        for zone in ["UTC", "utc", "Etc/GMT+12", "US/Eastern", "ASIA/KOLKATA"] {
            assert!(DayFormatter::new(zone).is_some(), "{zone}");
        }
        let utc = DayFormatter::new("UTC");
        let day = |timestamp_ms| utc.as_ref().and_then(|utc| utc.day(timestamp_ms));
        assert_eq!(day(-1), None);
        assert_eq!(day(0), Some("1970-01-01".to_string()));
        assert_eq!(day(LAST_COMPARED_MS - 1), Some("2099-12-31".to_string()));
        assert_eq!(day(LAST_COMPARED_MS), None);
    }

    /// Recorded with `makeDayFormatter` copied from usageAggregation.ts in Node
    /// v24.21.0 (ICU 78.3, tz 2026c), at each zone's transitions in the year and
    /// the local midnights around them, one millisecond either side.
    #[test]
    fn usage_summary_days_match_node_across_dst() {
        for (zone, timestamp_ms, expected) in NODE_DAYS {
            let formatter = DayFormatter::new(zone);
            assert!(formatter.is_some(), "{zone} is answered in Rust");
            assert_eq!(
                formatter
                    .and_then(|formatter| formatter.day(timestamp_ms))
                    .as_deref(),
                Some(expected),
                "{zone} {timestamp_ms}"
            );
        }
    }

    const NODE_DAYS: [(&str, i64, &str); 382] = [
        ("UTC", 1735689599999, "2024-12-31"),
        ("UTC", 1735689600000, "2025-01-01"),
        ("UTC", 1751327999999, "2025-06-30"),
        ("UTC", 1751328000000, "2025-07-01"),
        ("america/new_york", 1735707599999, "2024-12-31"),
        ("america/new_york", 1735707600000, "2025-01-01"),
        ("america/new_york", 1741409999999, "2025-03-07"),
        ("america/new_york", 1741410000000, "2025-03-08"),
        ("america/new_york", 1741496399999, "2025-03-08"),
        ("america/new_york", 1741496400000, "2025-03-09"),
        ("america/new_york", 1741503599999, "2025-03-09"),
        ("america/new_york", 1741503600000, "2025-03-09"),
        ("america/new_york", 1741579199999, "2025-03-09"),
        ("america/new_york", 1741579200000, "2025-03-10"),
        ("america/new_york", 1741665599999, "2025-03-10"),
        ("america/new_york", 1741665600000, "2025-03-11"),
        ("america/new_york", 1761969599999, "2025-10-31"),
        ("america/new_york", 1761969600000, "2025-11-01"),
        ("america/new_york", 1762055999999, "2025-11-01"),
        ("america/new_york", 1762056000000, "2025-11-02"),
        ("america/new_york", 1762063199999, "2025-11-02"),
        ("america/new_york", 1762063200000, "2025-11-02"),
        ("america/new_york", 1762145999999, "2025-11-02"),
        ("america/new_york", 1762146000000, "2025-11-03"),
        ("america/new_york", 1762232399999, "2025-11-03"),
        ("america/new_york", 1762232400000, "2025-11-04"),
        ("US/Eastern", 1767243599999, "2025-12-31"),
        ("US/Eastern", 1767243600000, "2026-01-01"),
        ("US/Eastern", 1772859599999, "2026-03-06"),
        ("US/Eastern", 1772859600000, "2026-03-07"),
        ("US/Eastern", 1772945999999, "2026-03-07"),
        ("US/Eastern", 1772946000000, "2026-03-08"),
        ("US/Eastern", 1772953199999, "2026-03-08"),
        ("US/Eastern", 1772953200000, "2026-03-08"),
        ("US/Eastern", 1773028799999, "2026-03-08"),
        ("US/Eastern", 1773028800000, "2026-03-09"),
        ("US/Eastern", 1773115199999, "2026-03-09"),
        ("US/Eastern", 1773115200000, "2026-03-10"),
        ("US/Eastern", 1793419199999, "2026-10-30"),
        ("US/Eastern", 1793419200000, "2026-10-31"),
        ("US/Eastern", 1793505599999, "2026-10-31"),
        ("US/Eastern", 1793505600000, "2026-11-01"),
        ("US/Eastern", 1793512799999, "2026-11-01"),
        ("US/Eastern", 1793512800000, "2026-11-01"),
        ("US/Eastern", 1793595599999, "2026-11-01"),
        ("US/Eastern", 1793595600000, "2026-11-02"),
        ("US/Eastern", 1793681999999, "2026-11-02"),
        ("US/Eastern", 1793682000000, "2026-11-03"),
        ("America/Los_Angeles", 1735718399999, "2024-12-31"),
        ("America/Los_Angeles", 1735718400000, "2025-01-01"),
        ("America/Los_Angeles", 1741420799999, "2025-03-07"),
        ("America/Los_Angeles", 1741420800000, "2025-03-08"),
        ("America/Los_Angeles", 1741507199999, "2025-03-08"),
        ("America/Los_Angeles", 1741507200000, "2025-03-09"),
        ("America/Los_Angeles", 1741514399999, "2025-03-09"),
        ("America/Los_Angeles", 1741514400000, "2025-03-09"),
        ("America/Los_Angeles", 1741589999999, "2025-03-09"),
        ("America/Los_Angeles", 1741590000000, "2025-03-10"),
        ("America/Los_Angeles", 1741676399999, "2025-03-10"),
        ("America/Los_Angeles", 1741676400000, "2025-03-11"),
        ("America/Los_Angeles", 1761980399999, "2025-10-31"),
        ("America/Los_Angeles", 1761980400000, "2025-11-01"),
        ("America/Los_Angeles", 1762066799999, "2025-11-01"),
        ("America/Los_Angeles", 1762066800000, "2025-11-02"),
        ("America/Los_Angeles", 1762073999999, "2025-11-02"),
        ("America/Los_Angeles", 1762074000000, "2025-11-02"),
        ("America/Los_Angeles", 1762156799999, "2025-11-02"),
        ("America/Los_Angeles", 1762156800000, "2025-11-03"),
        ("America/Los_Angeles", 1762243199999, "2025-11-03"),
        ("America/Los_Angeles", 1762243200000, "2025-11-04"),
        ("Europe/London", 1735689599999, "2024-12-31"),
        ("Europe/London", 1735689600000, "2025-01-01"),
        ("Europe/London", 1743206399999, "2025-03-28"),
        ("Europe/London", 1743206400000, "2025-03-29"),
        ("Europe/London", 1743292799999, "2025-03-29"),
        ("Europe/London", 1743292800000, "2025-03-30"),
        ("Europe/London", 1743296399999, "2025-03-30"),
        ("Europe/London", 1743296400000, "2025-03-30"),
        ("Europe/London", 1743375599999, "2025-03-30"),
        ("Europe/London", 1743375600000, "2025-03-31"),
        ("Europe/London", 1743461999999, "2025-03-31"),
        ("Europe/London", 1743462000000, "2025-04-01"),
        ("Europe/London", 1761346799999, "2025-10-24"),
        ("Europe/London", 1761346800000, "2025-10-25"),
        ("Europe/London", 1761433199999, "2025-10-25"),
        ("Europe/London", 1761433200000, "2025-10-26"),
        ("Europe/London", 1761440399999, "2025-10-26"),
        ("Europe/London", 1761440400000, "2025-10-26"),
        ("Europe/London", 1761523199999, "2025-10-26"),
        ("Europe/London", 1761523200000, "2025-10-27"),
        ("Europe/London", 1761609599999, "2025-10-27"),
        ("Europe/London", 1761609600000, "2025-10-28"),
        ("Europe/Dublin", 1735689599999, "2024-12-31"),
        ("Europe/Dublin", 1735689600000, "2025-01-01"),
        ("Europe/Dublin", 1743206399999, "2025-03-28"),
        ("Europe/Dublin", 1743206400000, "2025-03-29"),
        ("Europe/Dublin", 1743292799999, "2025-03-29"),
        ("Europe/Dublin", 1743292800000, "2025-03-30"),
        ("Europe/Dublin", 1743296399999, "2025-03-30"),
        ("Europe/Dublin", 1743296400000, "2025-03-30"),
        ("Europe/Dublin", 1743375599999, "2025-03-30"),
        ("Europe/Dublin", 1743375600000, "2025-03-31"),
        ("Europe/Dublin", 1743461999999, "2025-03-31"),
        ("Europe/Dublin", 1743462000000, "2025-04-01"),
        ("Europe/Dublin", 1761346799999, "2025-10-24"),
        ("Europe/Dublin", 1761346800000, "2025-10-25"),
        ("Europe/Dublin", 1761433199999, "2025-10-25"),
        ("Europe/Dublin", 1761433200000, "2025-10-26"),
        ("Europe/Dublin", 1761440399999, "2025-10-26"),
        ("Europe/Dublin", 1761440400000, "2025-10-26"),
        ("Europe/Dublin", 1761523199999, "2025-10-26"),
        ("Europe/Dublin", 1761523200000, "2025-10-27"),
        ("Europe/Dublin", 1761609599999, "2025-10-27"),
        ("Europe/Dublin", 1761609600000, "2025-10-28"),
        ("Europe/Berlin", 1767221999999, "2025-12-31"),
        ("Europe/Berlin", 1767222000000, "2026-01-01"),
        ("Europe/Berlin", 1774652399999, "2026-03-27"),
        ("Europe/Berlin", 1774652400000, "2026-03-28"),
        ("Europe/Berlin", 1774738799999, "2026-03-28"),
        ("Europe/Berlin", 1774738800000, "2026-03-29"),
        ("Europe/Berlin", 1774745999999, "2026-03-29"),
        ("Europe/Berlin", 1774746000000, "2026-03-29"),
        ("Europe/Berlin", 1774821599999, "2026-03-29"),
        ("Europe/Berlin", 1774821600000, "2026-03-30"),
        ("Europe/Berlin", 1774907999999, "2026-03-30"),
        ("Europe/Berlin", 1774908000000, "2026-03-31"),
        ("Europe/Berlin", 1792792799999, "2026-10-23"),
        ("Europe/Berlin", 1792792800000, "2026-10-24"),
        ("Europe/Berlin", 1792879199999, "2026-10-24"),
        ("Europe/Berlin", 1792879200000, "2026-10-25"),
        ("Europe/Berlin", 1792889999999, "2026-10-25"),
        ("Europe/Berlin", 1792890000000, "2026-10-25"),
        ("Europe/Berlin", 1792969199999, "2026-10-25"),
        ("Europe/Berlin", 1792969200000, "2026-10-26"),
        ("Europe/Berlin", 1793055599999, "2026-10-26"),
        ("Europe/Berlin", 1793055600000, "2026-10-27"),
        ("Australia/Sydney", 1735649999999, "2024-12-31"),
        ("Australia/Sydney", 1735650000000, "2025-01-01"),
        ("Australia/Sydney", 1743771599999, "2025-04-04"),
        ("Australia/Sydney", 1743771600000, "2025-04-05"),
        ("Australia/Sydney", 1743857999999, "2025-04-05"),
        ("Australia/Sydney", 1743858000000, "2025-04-06"),
        ("Australia/Sydney", 1743868799999, "2025-04-06"),
        ("Australia/Sydney", 1743868800000, "2025-04-06"),
        ("Australia/Sydney", 1743947999999, "2025-04-06"),
        ("Australia/Sydney", 1743948000000, "2025-04-07"),
        ("Australia/Sydney", 1744034399999, "2025-04-07"),
        ("Australia/Sydney", 1744034400000, "2025-04-08"),
        ("Australia/Sydney", 1759499999999, "2025-10-03"),
        ("Australia/Sydney", 1759500000000, "2025-10-04"),
        ("Australia/Sydney", 1759586399999, "2025-10-04"),
        ("Australia/Sydney", 1759586400000, "2025-10-05"),
        ("Australia/Sydney", 1759593599999, "2025-10-05"),
        ("Australia/Sydney", 1759593600000, "2025-10-05"),
        ("Australia/Sydney", 1759669199999, "2025-10-05"),
        ("Australia/Sydney", 1759669200000, "2025-10-06"),
        ("Australia/Sydney", 1759755599999, "2025-10-06"),
        ("Australia/Sydney", 1759755600000, "2025-10-07"),
        ("Australia/Lord_Howe", 1735649999999, "2024-12-31"),
        ("Australia/Lord_Howe", 1735650000000, "2025-01-01"),
        ("Australia/Lord_Howe", 1743771599999, "2025-04-04"),
        ("Australia/Lord_Howe", 1743771600000, "2025-04-05"),
        ("Australia/Lord_Howe", 1743857999999, "2025-04-05"),
        ("Australia/Lord_Howe", 1743858000000, "2025-04-06"),
        ("Australia/Lord_Howe", 1743865199999, "2025-04-06"),
        ("Australia/Lord_Howe", 1743865200000, "2025-04-06"),
        ("Australia/Lord_Howe", 1743946199999, "2025-04-06"),
        ("Australia/Lord_Howe", 1743946200000, "2025-04-07"),
        ("Australia/Lord_Howe", 1744032599999, "2025-04-07"),
        ("Australia/Lord_Howe", 1744032600000, "2025-04-08"),
        ("Australia/Lord_Howe", 1759498199999, "2025-10-03"),
        ("Australia/Lord_Howe", 1759498200000, "2025-10-04"),
        ("Australia/Lord_Howe", 1759584599999, "2025-10-04"),
        ("Australia/Lord_Howe", 1759584600000, "2025-10-05"),
        ("Australia/Lord_Howe", 1759591799999, "2025-10-05"),
        ("Australia/Lord_Howe", 1759591800000, "2025-10-05"),
        ("Australia/Lord_Howe", 1759669199999, "2025-10-05"),
        ("Australia/Lord_Howe", 1759669200000, "2025-10-06"),
        ("Australia/Lord_Howe", 1759755599999, "2025-10-06"),
        ("Australia/Lord_Howe", 1759755600000, "2025-10-07"),
        ("Pacific/Chatham", 1735640099999, "2024-12-31"),
        ("Pacific/Chatham", 1735640100000, "2025-01-01"),
        ("Pacific/Chatham", 1743761699999, "2025-04-04"),
        ("Pacific/Chatham", 1743761700000, "2025-04-05"),
        ("Pacific/Chatham", 1743848099999, "2025-04-05"),
        ("Pacific/Chatham", 1743848100000, "2025-04-06"),
        ("Pacific/Chatham", 1743861599999, "2025-04-06"),
        ("Pacific/Chatham", 1743861600000, "2025-04-06"),
        ("Pacific/Chatham", 1743938099999, "2025-04-06"),
        ("Pacific/Chatham", 1743938100000, "2025-04-07"),
        ("Pacific/Chatham", 1744024499999, "2025-04-07"),
        ("Pacific/Chatham", 1744024500000, "2025-04-08"),
        ("Pacific/Chatham", 1758885299999, "2025-09-26"),
        ("Pacific/Chatham", 1758885300000, "2025-09-27"),
        ("Pacific/Chatham", 1758971699999, "2025-09-27"),
        ("Pacific/Chatham", 1758971700000, "2025-09-28"),
        ("Pacific/Chatham", 1758981599999, "2025-09-28"),
        ("Pacific/Chatham", 1758981600000, "2025-09-28"),
        ("Pacific/Chatham", 1759054499999, "2025-09-28"),
        ("Pacific/Chatham", 1759054500000, "2025-09-29"),
        ("Pacific/Chatham", 1759140899999, "2025-09-29"),
        ("Pacific/Chatham", 1759140900000, "2025-09-30"),
        ("America/St_Johns", 1735702199999, "2024-12-31"),
        ("America/St_Johns", 1735702200000, "2025-01-01"),
        ("America/St_Johns", 1741404599999, "2025-03-07"),
        ("America/St_Johns", 1741404600000, "2025-03-08"),
        ("America/St_Johns", 1741490999999, "2025-03-08"),
        ("America/St_Johns", 1741491000000, "2025-03-09"),
        ("America/St_Johns", 1741498199999, "2025-03-09"),
        ("America/St_Johns", 1741498200000, "2025-03-09"),
        ("America/St_Johns", 1741573799999, "2025-03-09"),
        ("America/St_Johns", 1741573800000, "2025-03-10"),
        ("America/St_Johns", 1741660199999, "2025-03-10"),
        ("America/St_Johns", 1741660200000, "2025-03-11"),
        ("America/St_Johns", 1761964199999, "2025-10-31"),
        ("America/St_Johns", 1761964200000, "2025-11-01"),
        ("America/St_Johns", 1762050599999, "2025-11-01"),
        ("America/St_Johns", 1762050600000, "2025-11-02"),
        ("America/St_Johns", 1762057799999, "2025-11-02"),
        ("America/St_Johns", 1762057800000, "2025-11-02"),
        ("America/St_Johns", 1762140599999, "2025-11-02"),
        ("America/St_Johns", 1762140600000, "2025-11-03"),
        ("America/St_Johns", 1762226999999, "2025-11-03"),
        ("America/St_Johns", 1762227000000, "2025-11-04"),
        ("Asia/Kolkata", 1735669799999, "2024-12-31"),
        ("Asia/Kolkata", 1735669800000, "2025-01-01"),
        ("Asia/Kolkata", 1751308199999, "2025-06-30"),
        ("Asia/Kolkata", 1751308200000, "2025-07-01"),
        ("Asia/Kathmandu", 1735668899999, "2024-12-31"),
        ("Asia/Kathmandu", 1735668900000, "2025-01-01"),
        ("Asia/Kathmandu", 1751307299999, "2025-06-30"),
        ("Asia/Kathmandu", 1751307300000, "2025-07-01"),
        ("Asia/Tokyo", 1735657199999, "2024-12-31"),
        ("Asia/Tokyo", 1735657200000, "2025-01-01"),
        ("Asia/Tokyo", 1751295599999, "2025-06-30"),
        ("Asia/Tokyo", 1751295600000, "2025-07-01"),
        ("Africa/Casablanca", 1735685999999, "2024-12-31"),
        ("Africa/Casablanca", 1735686000000, "2025-01-01"),
        ("Africa/Casablanca", 1740178799999, "2025-02-21"),
        ("Africa/Casablanca", 1740178800000, "2025-02-22"),
        ("Africa/Casablanca", 1740265199999, "2025-02-22"),
        ("Africa/Casablanca", 1740265200000, "2025-02-23"),
        ("Africa/Casablanca", 1740275999999, "2025-02-23"),
        ("Africa/Casablanca", 1740276000000, "2025-02-23"),
        ("Africa/Casablanca", 1740355199999, "2025-02-23"),
        ("Africa/Casablanca", 1740355200000, "2025-02-24"),
        ("Africa/Casablanca", 1740441599999, "2025-02-24"),
        ("Africa/Casablanca", 1740441600000, "2025-02-25"),
        ("Africa/Casablanca", 1743811199999, "2025-04-04"),
        ("Africa/Casablanca", 1743811200000, "2025-04-05"),
        ("Africa/Casablanca", 1743897599999, "2025-04-05"),
        ("Africa/Casablanca", 1743897600000, "2025-04-06"),
        ("Africa/Casablanca", 1743904799999, "2025-04-06"),
        ("Africa/Casablanca", 1743904800000, "2025-04-06"),
        ("Africa/Casablanca", 1743980399999, "2025-04-06"),
        ("Africa/Casablanca", 1743980400000, "2025-04-07"),
        ("Africa/Casablanca", 1744066799999, "2025-04-07"),
        ("Africa/Casablanca", 1744066800000, "2025-04-08"),
        ("Asia/Gaza", 1735682399999, "2024-12-31"),
        ("Asia/Gaza", 1735682400000, "2025-01-01"),
        ("Asia/Gaza", 1744322399999, "2025-04-10"),
        ("Asia/Gaza", 1744322400000, "2025-04-11"),
        ("Asia/Gaza", 1744408799999, "2025-04-11"),
        ("Asia/Gaza", 1744408800000, "2025-04-12"),
        ("Asia/Gaza", 1744415999999, "2025-04-12"),
        ("Asia/Gaza", 1744416000000, "2025-04-12"),
        ("Asia/Gaza", 1744491599999, "2025-04-12"),
        ("Asia/Gaza", 1744491600000, "2025-04-13"),
        ("Asia/Gaza", 1744577999999, "2025-04-13"),
        ("Asia/Gaza", 1744578000000, "2025-04-14"),
        ("Asia/Gaza", 1761253199999, "2025-10-23"),
        ("Asia/Gaza", 1761253200000, "2025-10-24"),
        ("Asia/Gaza", 1761339599999, "2025-10-24"),
        ("Asia/Gaza", 1761339600000, "2025-10-25"),
        ("Asia/Gaza", 1761346799999, "2025-10-25"),
        ("Asia/Gaza", 1761346800000, "2025-10-25"),
        ("Asia/Gaza", 1761429599999, "2025-10-25"),
        ("Asia/Gaza", 1761429600000, "2025-10-26"),
        ("Asia/Gaza", 1761515999999, "2025-10-26"),
        ("Asia/Gaza", 1761516000000, "2025-10-27"),
        ("America/Santiago", 1735700399999, "2024-12-31"),
        ("America/Santiago", 1735700400000, "2025-01-01"),
        ("America/Santiago", 1743735599999, "2025-04-03"),
        ("America/Santiago", 1743735600000, "2025-04-04"),
        ("America/Santiago", 1743821999999, "2025-04-04"),
        ("America/Santiago", 1743822000000, "2025-04-05"),
        ("America/Santiago", 1743908399999, "2025-04-05"),
        ("America/Santiago", 1743908400000, "2025-04-05"),
        ("America/Santiago", 1743911999999, "2025-04-05"),
        ("America/Santiago", 1743912000000, "2025-04-06"),
        ("America/Santiago", 1743998399999, "2025-04-06"),
        ("America/Santiago", 1743998400000, "2025-04-07"),
        ("America/Santiago", 1757131199999, "2025-09-05"),
        ("America/Santiago", 1757131200000, "2025-09-06"),
        ("America/Santiago", 1757217599999, "2025-09-06"),
        ("America/Santiago", 1757217600000, "2025-09-07"),
        ("America/Santiago", 1757300399999, "2025-09-07"),
        ("America/Santiago", 1757300400000, "2025-09-08"),
        ("America/Santiago", 1757386799999, "2025-09-08"),
        ("America/Santiago", 1757386800000, "2025-09-09"),
        ("Antarctica/Troll", 1735689599999, "2024-12-31"),
        ("Antarctica/Troll", 1735689600000, "2025-01-01"),
        ("Antarctica/Troll", 1743206399999, "2025-03-28"),
        ("Antarctica/Troll", 1743206400000, "2025-03-29"),
        ("Antarctica/Troll", 1743292799999, "2025-03-29"),
        ("Antarctica/Troll", 1743292800000, "2025-03-30"),
        ("Antarctica/Troll", 1743296399999, "2025-03-30"),
        ("Antarctica/Troll", 1743296400000, "2025-03-30"),
        ("Antarctica/Troll", 1743371999999, "2025-03-30"),
        ("Antarctica/Troll", 1743372000000, "2025-03-31"),
        ("Antarctica/Troll", 1743458399999, "2025-03-31"),
        ("Antarctica/Troll", 1743458400000, "2025-04-01"),
        ("Antarctica/Troll", 1761343199999, "2025-10-24"),
        ("Antarctica/Troll", 1761343200000, "2025-10-25"),
        ("Antarctica/Troll", 1761429599999, "2025-10-25"),
        ("Antarctica/Troll", 1761429600000, "2025-10-26"),
        ("Antarctica/Troll", 1761440399999, "2025-10-26"),
        ("Antarctica/Troll", 1761440400000, "2025-10-26"),
        ("Antarctica/Troll", 1761523199999, "2025-10-26"),
        ("Antarctica/Troll", 1761523200000, "2025-10-27"),
        ("Antarctica/Troll", 1761609599999, "2025-10-27"),
        ("Antarctica/Troll", 1761609600000, "2025-10-28"),
        ("Etc/GMT+12", 1735732799999, "2024-12-31"),
        ("Etc/GMT+12", 1735732800000, "2025-01-01"),
        ("Etc/GMT+12", 1751371199999, "2025-06-30"),
        ("Etc/GMT+12", 1751371200000, "2025-07-01"),
        ("Etc/GMT-14", 1735639199999, "2024-12-31"),
        ("Etc/GMT-14", 1735639200000, "2025-01-01"),
        ("Etc/GMT-14", 1751277599999, "2025-06-30"),
        ("Etc/GMT-14", 1751277600000, "2025-07-01"),
        ("America/Sao_Paulo", 1514771999999, "2017-12-31"),
        ("America/Sao_Paulo", 1514772000000, "2018-01-01"),
        ("America/Sao_Paulo", 1518746399999, "2018-02-15"),
        ("America/Sao_Paulo", 1518746400000, "2018-02-16"),
        ("America/Sao_Paulo", 1518832799999, "2018-02-16"),
        ("America/Sao_Paulo", 1518832800000, "2018-02-17"),
        ("America/Sao_Paulo", 1518919199999, "2018-02-17"),
        ("America/Sao_Paulo", 1518919200000, "2018-02-17"),
        ("America/Sao_Paulo", 1518922799999, "2018-02-17"),
        ("America/Sao_Paulo", 1518922800000, "2018-02-18"),
        ("America/Sao_Paulo", 1519009199999, "2018-02-18"),
        ("America/Sao_Paulo", 1519009200000, "2018-02-19"),
        ("America/Sao_Paulo", 1541213999999, "2018-11-02"),
        ("America/Sao_Paulo", 1541214000000, "2018-11-03"),
        ("America/Sao_Paulo", 1541300399999, "2018-11-03"),
        ("America/Sao_Paulo", 1541300400000, "2018-11-04"),
        ("America/Sao_Paulo", 1541383199999, "2018-11-04"),
        ("America/Sao_Paulo", 1541383200000, "2018-11-05"),
        ("America/Sao_Paulo", 1541469599999, "2018-11-05"),
        ("America/Sao_Paulo", 1541469600000, "2018-11-06"),
        ("Pacific/Apia", 1293875999999, "2010-12-31"),
        ("Pacific/Apia", 1293876000000, "2011-01-01"),
        ("Pacific/Apia", 1301651999999, "2011-03-31"),
        ("Pacific/Apia", 1301652000000, "2011-04-01"),
        ("Pacific/Apia", 1301738399999, "2011-04-01"),
        ("Pacific/Apia", 1301738400000, "2011-04-02"),
        ("Pacific/Apia", 1301752799999, "2011-04-02"),
        ("Pacific/Apia", 1301752800000, "2011-04-02"),
        ("Pacific/Apia", 1301828399999, "2011-04-02"),
        ("Pacific/Apia", 1301828400000, "2011-04-03"),
        ("Pacific/Apia", 1301914799999, "2011-04-03"),
        ("Pacific/Apia", 1301914800000, "2011-04-04"),
        ("Pacific/Apia", 1316775599999, "2011-09-22"),
        ("Pacific/Apia", 1316775600000, "2011-09-23"),
        ("Pacific/Apia", 1316861999999, "2011-09-23"),
        ("Pacific/Apia", 1316862000000, "2011-09-24"),
        ("Pacific/Apia", 1316872799999, "2011-09-24"),
        ("Pacific/Apia", 1316872800000, "2011-09-24"),
        ("Pacific/Apia", 1316944799999, "2011-09-24"),
        ("Pacific/Apia", 1316944800000, "2011-09-25"),
        ("Pacific/Apia", 1317031199999, "2011-09-25"),
        ("Pacific/Apia", 1317031200000, "2011-09-26"),
        ("Pacific/Apia", 1325239199999, "2011-12-29"),
        ("Pacific/Apia", 1325239200000, "2011-12-31"),
        ("Pacific/Apia", 1325325599999, "2011-12-31"),
        ("Pacific/Apia", 1325325600000, "2012-01-01"),
        ("Pacific/Apia", 1325411999999, "2012-01-01"),
        ("Pacific/Apia", 1325412000000, "2012-01-02"),
        ("Asia/Calcutta", 1735669799999, "2024-12-31"),
        ("Asia/Calcutta", 1735669800000, "2025-01-01"),
        ("Asia/Calcutta", 1751308199999, "2025-06-30"),
        ("Asia/Calcutta", 1751308200000, "2025-07-01"),
    ];
}
