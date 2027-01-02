#![allow(dead_code)]

//! Port of `apps/server/src/provider/codexUsageLimits.ts`. The snapshots stay the raw JSON of
//! `CodexRateLimitSnapshot`, because a merge must tell an omitted field from a `null` one.

use std::sync::LazyLock;

use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use ortres_provider::codex_app_server::errors::CodexAppServerError;
use ortres_provider::provider_core::server_usage_limits::{
    MakeUsageLimitsInput, ProviderUsageLimitsUpdate, ServerProviderResetCredits,
    ServerProviderUsageLimits, ServerProviderUsageWindow, clamp_percent, make_usage_limits,
};
use ortres_shared::date_parse::date_parse;
use regex::Regex;
use serde_json::Value;

const SESSION_MINS: f64 = 5.0 * 60.0;
const WEEK_MINS: f64 = 7.0 * 24.0 * 60.0;
const MONTH_MINS: f64 = 30.0 * 24.0 * 60.0;
/// The last instant a JavaScript `Date` can hold.
const MAX_EPOCH_MS: f64 = 8.64e15;
const MERGED_FIELDS: [&str; 6] = [
    "limitId",
    "planType",
    "rateLimitReachedType",
    "primary",
    "secondary",
    "individualLimit",
];

fn iso_from_epoch_seconds(value: &Value) -> Option<String> {
    let millis = value.as_f64().filter(|seconds| *seconds > 0.0)? * 1000.0;
    (millis <= MAX_EPOCH_MS).then(|| iso_from_epoch_ms(millis as i64))
}

fn kind_for_duration(mins: f64) -> &'static str {
    if mins >= MONTH_MINS {
        "monthly"
    } else if mins >= WEEK_MINS {
        "weekly"
    } else {
        "session"
    }
}

fn label_for_kind(kind: &str) -> &'static str {
    match kind {
        "session" => "Session",
        "weekly" => "Weekly",
        _ => "Monthly",
    }
}

/// A limit id other than the main allowance's; older CLIs omit limit ids.
fn is_model_specific(snapshot: &Value) -> bool {
    snapshot["limitId"]
        .as_str()
        .is_some_and(|id| !id.is_empty() && id != "codex")
}

/// `codexRateLimitsToWindows`. primary/secondary are positions; without windowDurationMins, paid
/// plans use 5-hour/weekly windows and Free/Go use monthly.
fn codex_rate_limits_to_windows(snapshot: &Value) -> Vec<ServerProviderUsageWindow> {
    if is_model_specific(snapshot) {
        return Vec::new();
    }
    let is_monthly_plan = matches!(snapshot["planType"].as_str(), Some("free" | "go"));
    let primary_mins = if is_monthly_plan {
        MONTH_MINS
    } else {
        SESSION_MINS
    };
    let mut windows = Vec::new();
    for (id, fallback_mins) in [("primary", primary_mins), ("secondary", WEEK_MINS)] {
        let window = &snapshot[id];
        let Some(used_percent) = window["usedPercent"].as_f64() else {
            continue;
        };
        let duration = window["windowDurationMins"]
            .as_f64()
            .unwrap_or(fallback_mins);
        let kind = kind_for_duration(duration);
        windows.push(ServerProviderUsageWindow {
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: label_for_kind(kind).to_owned(),
            model_ids: None,
            provider_ids: None,
            used_percent: clamp_percent(used_percent),
            resets_at: iso_from_epoch_seconds(&window["resetsAt"]),
            window_duration_mins: Some(duration as u64),
        });
    }
    let individual_limit = &snapshot["individualLimit"];
    if let Some(remaining_percent) = individual_limit["remainingPercent"].as_f64() {
        windows.push(ServerProviderUsageWindow {
            id: "individual".to_owned(),
            kind: "monthly".to_owned(),
            label: "Monthly credit limit".to_owned(),
            model_ids: None,
            provider_ids: None,
            used_percent: clamp_percent(100.0 - remaining_percent),
            resets_at: iso_from_epoch_seconds(&individual_limit["resetsAt"]),
            window_duration_mins: None,
        });
    }
    windows
}

/// `codexResetCreditsToContract`.
fn codex_reset_credits_to_contract(summary: &Value) -> Option<ServerProviderResetCredits> {
    let summary = summary.as_object()?;
    let next = summary
        .get("credits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|credit| credit["status"] == "available" && credit["expiresAt"].is_number())
        .min_by(|a, b| {
            let seconds = |credit: &Value| credit["expiresAt"].as_f64().unwrap_or(f64::INFINITY);
            seconds(a).total_cmp(&seconds(b))
        });
    let next_expires_at = next
        .map(|credit| &credit["expiresAt"])
        .and_then(iso_from_epoch_seconds);
    let next_credit_id = next
        .and_then(|credit| {
            credit
                .get("id")
                .or_else(|| credit.get("creditId"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    Some(ServerProviderResetCredits {
        available_count: summary
            .get("availableCount")
            .and_then(Value::as_f64)
            .map_or(0, |count| count.max(0.0) as u64),
        next_expires_at,
        next_credit_id,
        options: None,
    })
}

/// The input of `codexRateLimitsToLimits`; a missing field is `null`.
pub struct CodexRateLimitsInput<'a> {
    pub snapshot: &'a Value,
    pub rate_limits_by_limit_id: &'a Value,
    /// `CodexResetCreditsSummary`.
    pub reset_credits: &'a Value,
    pub checked_at: &'a str,
}

/// `codexRateLimitsToLimits`.
pub fn codex_rate_limits_to_limits(input: &CodexRateLimitsInput<'_>) -> ServerProviderUsageLimits {
    let main = &input.rate_limits_by_limit_id["codex"];
    let windows = codex_rate_limits_to_windows(if main.is_null() { input.snapshot } else { main });
    ServerProviderUsageLimits {
        reset_credits: codex_reset_credits_to_contract(input.reset_credits),
        ..make_usage_limits(MakeUsageLimitsInput {
            checked_at: input.checked_at.to_owned(),
            windows,
        })
    }
}

/// `codexRateLimitsToUpdate`.
pub fn codex_rate_limits_to_update(
    snapshot: &Value,
    previous: Option<&Value>,
) -> Option<ProviderUsageLimitsUpdate> {
    let previous = previous
        .map(codex_rate_limits_to_windows)
        .unwrap_or_default();
    // Token ticks repeat session-cached limits that may predate an account probe or reset. A
    // window's label follows from its id and kind, so whole windows can be compared.
    let windows: Vec<_> = codex_rate_limits_to_windows(snapshot)
        .into_iter()
        .filter(|window| !previous.contains(window))
        .collect();
    (!windows.is_empty()).then_some(ProviderUsageLimitsUpdate { windows })
}

/// `codexRateLimitsFailureMessage`.
pub fn codex_rate_limits_failure_message(error: &CodexAppServerError) -> String {
    match error {
        CodexAppServerError::Request(error) => {
            format!("Codex could not read usage (JSON-RPC {}).", error.code)
        }
        CodexAppServerError::Spawn { .. } => "Codex could not be started to read usage.".to_owned(),
        CodexAppServerError::ProcessExited { .. } => {
            "Codex exited before it could report usage.".to_owned()
        }
        _ => "Codex did not answer the usage request.".to_owned(),
    }
}

/// `mergeCodexRateLimits`. Rate-limit notifications are partial: omitted fields preserve earlier
/// session values.
pub fn merge_codex_rate_limits(previous: Option<&Value>, update: &Value) -> Option<Value> {
    // Model-specific snapshots must not overwrite the main allowance.
    if is_model_specific(update) {
        return previous.cloned();
    }
    let Some(previous) = previous else {
        return Some(update.clone());
    };
    let mut merged = previous.clone();
    for field in MERGED_FIELDS {
        if let Some(value) = update.get(field) {
            merged[field] = value.clone();
        }
    }
    Some(merged)
}

/// A usage limit that still holds: the latest reset among exhausted windows, or `None` when every
/// exhausted window has already reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCodexUsageLimit {
    pub reset_at: Option<String>,
}

/// `activeCodexUsageLimit`. All exhausted windows must reset before a continuation can run.
/// Expired windows are ignored when `now` is given; a window without a reset leaves it unknown.
pub fn active_codex_usage_limit(
    snapshot: Option<&Value>,
    now: Option<Timestamp>,
) -> Option<ActiveCodexUsageLimit> {
    let now = now.map(|now| now.as_millisecond());
    let windows = codex_rate_limits_to_windows(snapshot?);
    // Seat-based plans spend credits only past their plan windows, so the credit cap blocks only plans without them.
    let has_plan_windows = windows
        .iter()
        .any(|window| window.id == "primary" || window.id == "secondary");
    let mut latest: Option<String> = None;
    for window in windows {
        if window.used_percent < 100.0 || (window.id == "individual" && has_plan_windows) {
            continue;
        }
        let Some(resets_at) = window.resets_at else {
            return Some(ActiveCodexUsageLimit { reset_at: None });
        };
        if let (Some(now), Some(resets_ms)) = (now, date_parse(&resets_at))
            && resets_ms <= now
        {
            continue;
        }
        if latest
            .as_deref()
            .is_none_or(|latest| date_parse(&resets_at) > date_parse(latest))
        {
            latest = Some(resets_at);
        }
    }
    latest.map(|reset_at| ActiveCodexUsageLimit {
        reset_at: Some(reset_at),
    })
}

/// `codexUsageLimitResetAt`. All exhausted windows must reset before a continuation can run.
pub fn codex_usage_limit_reset_at(snapshot: Option<&Value>) -> Option<String> {
    active_codex_usage_limit(snapshot, None).and_then(|limit| limit.reset_at)
}

static RESET_TEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"[Tt]ry again at (?:([A-Z][a-z]{2}) ([0-9]{1,2})(?:st|nd|rd|th), ([0-9]{4}) )?([0-9]{1,2}):([0-9]{2}) ([AP]M)\.",
    )
    .ok()
});
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `codexTimeZone`: the zone Codex prints reset times in, its own `TZ` or else the server's.
pub fn codex_time_zone(tz: Option<&str>) -> TimeZone {
    let name = tz.map(|tz| tz.strip_prefix(':').unwrap_or(tz));
    name.filter(|name| !name.is_empty())
        .and_then(|name| TimeZone::get(name).ok())
        .unwrap_or_else(TimeZone::system)
}

/// `codexMessageResetAt`. Codex writes a usage limit's reset into its error text in its own local
/// time: "Try again at 3:37 PM." for today, else "try again at Nov 11th, 2026 3:37 PM.". It is the
/// only reset left when a proxy strips the rate-limit snapshot. `failed_at` is when Codex reported
/// the failure, which fixes the date of today's form.
pub fn codex_message_reset_at(
    message: &str,
    failed_at: Timestamp,
    zone: &TimeZone,
) -> Option<String> {
    let text = RESET_TEXT.as_ref()?.captures(message)?;
    let number = |group: usize| text.get(group)?.as_str().parse::<i16>().ok();
    let date = match text.get(1) {
        None => zone.to_datetime(failed_at).date(),
        Some(name) => {
            let month = MONTHS.iter().position(|month| *month == name.as_str())? + 1;
            let day = i8::try_from(number(2)?).ok()?;
            Date::new(number(3)?, i8::try_from(month).ok()?, day).ok()?
        }
    };
    let afternoon = if &text[6] == "PM" { 12 } else { 0 };
    let hour = i8::try_from(number(4)? % 12 + afternoon).ok()?;
    let time = Time::new(hour, i8::try_from(number(5)?).ok()?, 0, 0).ok()?;
    // The repeated hour at a DST fall-back takes its later instant so a resume never fires early.
    let reset = zone
        .to_ambiguous_timestamp(DateTime::from_parts(date, time))
        .later()
        .ok()?;
    // Codex drops the seconds, so the next minute is the first one past the reset.
    let reset_at = reset.checked_add(SignedDuration::from_mins(1)).ok()?;
    (reset_at > failed_at).then(|| iso_from_epoch_ms(reset_at.as_millisecond()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_provider::codex_app_server::errors::CodexAppServerRequestError;
    use ortres_shared::date_parse::date_parse;
    use ortres_shared::usage_limits::exhausted_usage_window;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const CHECKED_AT: &str = "2026-07-18T10:00:00.000Z";

    fn limits(snapshot: &Value, by_limit_id: &Value) -> ServerProviderUsageLimits {
        codex_rate_limits_to_limits(&CodexRateLimitsInput {
            snapshot,
            rate_limits_by_limit_id: by_limit_id,
            reset_credits: &Value::Null,
            checked_at: CHECKED_AT,
        })
    }

    fn window(
        id: &str,
        kind: &str,
        label: &str,
        used_percent: f64,
        mins: Option<u64>,
        resets_at: Option<&str>,
    ) -> ServerProviderUsageWindow {
        ServerProviderUsageWindow {
            id: id.to_owned(),
            kind: kind.to_owned(),
            label: label.to_owned(),
            model_ids: None,
            provider_ids: None,
            used_percent,
            resets_at: resets_at.map(str::to_owned),
            window_duration_mins: mins,
        }
    }

    fn update_windows(
        snapshot: &Value,
        previous: Option<&Value>,
    ) -> Vec<ServerProviderUsageWindow> {
        codex_rate_limits_to_update(snapshot, previous)
            .map(|update| update.windows)
            .unwrap_or_default()
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:19
    #[test]
    fn shows_an_enterprise_monthly_credit_allowance_without_a_duration() {
        let snapshot = json!({
            "limitId": "codex",
            "planType": "enterprise_cbp_usage_based",
            "primary": null,
            "secondary": null,
            "individualLimit": { "remainingPercent": 99, "resetsAt": 1_784_500_000 },
        });
        let windows = vec![window(
            "individual",
            "monthly",
            "Monthly credit limit",
            1.0,
            None,
            Some("2026-07-19T22:26:40.000Z"),
        )];
        assert_eq!(
            limits(
                &json!({ "limitId": "spark" }),
                &json!({ "codex": snapshot })
            ),
            make_usage_limits(MakeUsageLimitsInput {
                checked_at: CHECKED_AT.to_owned(),
                windows: windows.clone(),
            })
        );
        assert_eq!(update_windows(&snapshot, None), windows);
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:47
    #[test]
    fn keeps_a_seat_based_workspace_with_a_zero_credit_cap_usable_while_its_plan_windows_have_room()
    {
        let snapshot = json!({
            "limitId": "codex",
            "planType": "team",
            "rateLimitReachedType": null,
            "primary": { "usedPercent": 0, "resetsAt": 1_784_000_000, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 14, "resetsAt": 1_784_500_000, "windowDurationMins": 10080 },
            "individualLimit": { "remainingPercent": 0, "resetsAt": 1_796_083_200 },
        });
        let usage_limits = limits(&snapshot, &Value::Null);
        let provider = json!({ "driver": "codex", "usageLimits": usage_limits });
        let now = date_parse(CHECKED_AT).unwrap();
        assert_eq!(
            exhausted_usage_window(Some(&provider), now, Some("gpt-6.1-sol")),
            None
        );
        let used: Vec<_> = usage_limits
            .windows
            .into_iter()
            .map(|window| (window.id, window.used_percent))
            .collect();
        assert_eq!(
            used,
            [
                ("primary".to_owned(), 0.0),
                ("secondary".to_owned(), 14.0),
                ("individual".to_owned(), 100.0),
            ]
        );
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:81
    #[test]
    fn maps_primary_and_secondary_onto_the_session_and_weekly_windows() {
        let snapshot = json!({
            "planType": "plus",
            "primary": { "usedPercent": 12, "resetsAt": 1_784_000_000, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 47, "resetsAt": 1_784_500_000, "windowDurationMins": 10080 },
        });
        assert_eq!(
            limits(&snapshot, &Value::Null).windows,
            [
                window(
                    "primary",
                    "session",
                    "Session",
                    12.0,
                    Some(300),
                    Some("2026-07-14T03:33:20.000Z")
                ),
                window(
                    "secondary",
                    "weekly",
                    "Weekly",
                    47.0,
                    Some(10080),
                    Some("2026-07-19T22:26:40.000Z")
                ),
            ]
        );
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:114
    #[test]
    fn treats_a_lone_duration_less_primary_as_monthly_on_free_and_go() {
        for plan in ["free", "go"] {
            let snapshot =
                json!({ "planType": plan, "primary": { "usedPercent": 80, "resetsAt": null } });
            assert_eq!(
                limits(&snapshot, &Value::Null).windows,
                [window(
                    "primary",
                    "monthly",
                    "Monthly",
                    80.0,
                    Some(43_200),
                    None
                )]
            );
        }
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:131
    #[test]
    fn selects_the_main_codex_allowance_and_leaves_spark_out() {
        let spark = json!({
            "limitId": "codex_bengalfox",
            "individualLimit": { "remainingPercent": 99, "resetsAt": 1_784_500_000 },
            "primary": { "usedPercent": 0, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 90, "windowDurationMins": 10080 },
        });
        let by_limit_id = json!({
            "codex_bengalfox": spark,
            "codex": { "secondary": { "usedPercent": 42, "windowDurationMins": 10080 } },
        });
        assert_eq!(
            limits(&spark, &by_limit_id).windows,
            [window(
                "secondary",
                "weekly",
                "Weekly",
                42.0,
                Some(10080),
                None
            )]
        );
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:158 (undefined and null are both `null`)
    #[test]
    fn supports_legacy_reads_with_no_bucket_map() {
        let snapshot = json!({ "primary": { "usedPercent": 12, "windowDurationMins": 300 } });
        for by_limit_id in [Value::Null, json!({})] {
            assert_eq!(
                limits(&snapshot, &by_limit_id).windows,
                [window(
                    "primary",
                    "session",
                    "Session",
                    12.0,
                    Some(300),
                    None
                )]
            );
        }
    }

    #[test]
    fn reports_available_reset_credits_and_the_first_one_to_expire() {
        let credits = |reset_credits: Value| {
            codex_rate_limits_to_limits(&CodexRateLimitsInput {
                snapshot: &json!({}),
                rate_limits_by_limit_id: &Value::Null,
                reset_credits: &reset_credits,
                checked_at: CHECKED_AT,
            })
            .reset_credits
        };
        let expected = |available_count, next_expires_at: Option<&str>| {
            Some(ServerProviderResetCredits {
                available_count,
                next_expires_at: next_expires_at.map(str::to_owned),
                next_credit_id: None,
                options: None,
            })
        };
        assert_eq!(credits(Value::Null), None);
        assert_eq!(credits(json!({ "availableCount": -1 })), expected(0, None));
        assert_eq!(
            credits(json!({
                "availableCount": 2,
                "credits": [
                    { "status": "available", "expiresAt": 1_784_500_000 },
                    { "status": "consumed", "expiresAt": 1 },
                    { "status": "available", "expiresAt": 1_784_000_000 },
                    { "status": "available", "expiresAt": null },
                ],
            })),
            expected(2, Some("2026-07-14T03:33:20.000Z"))
        );
    }

    #[test]
    fn names_the_soonest_expiring_banked_reset_when_codex_reports_ids() {
        let limits = codex_rate_limits_to_limits(&CodexRateLimitsInput {
            snapshot: &json!({}),
            rate_limits_by_limit_id: &Value::Null,
            reset_credits: &json!({
                "availableCount": 2,
                "credits": [
                    { "id": "later", "status": "available", "expiresAt": 1_784_500_000 },
                    { "id": "first", "status": "available", "expiresAt": 1_784_000_000 },
                ],
            }),
            checked_at: CHECKED_AT,
        });
        assert_eq!(
            limits.reset_credits,
            Some(ServerProviderResetCredits {
                available_count: 2,
                next_expires_at: Some("2026-07-14T03:33:20.000Z".to_owned()),
                next_credit_id: Some("first".to_owned()),
                options: None,
            })
        );
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:170
    #[test]
    fn does_not_republish_cached_windows_over_a_newer_account_probe() {
        let cached = json!({
            "primary": { "usedPercent": 0, "resetsAt": 1_784_000_000, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 20, "resetsAt": 1_784_500_000, "windowDurationMins": 10080 },
        });
        let primary_with = |field: &str, value: i64| {
            let mut primary = cached["primary"].clone();
            primary[field] = json!(value);
            json!({ "primary": primary })
        };
        assert_eq!(update_windows(&cached, None).len(), 2);
        assert!(codex_rate_limits_to_update(&cached, Some(&cached)).is_none());

        let mut changed = cached.clone();
        changed["secondary"]["usedPercent"] = json!(21);
        let ids: Vec<_> = update_windows(&changed, Some(&cached))
            .into_iter()
            .map(|window| window.id)
            .collect();
        assert_eq!(ids, ["secondary"]);
        let repeated = json!({ "primary": cached["primary"] });
        assert!(codex_rate_limits_to_update(&repeated, Some(&cached)).is_none());
        let moved = primary_with("resetsAt", 1_784_001_000);
        assert_eq!(update_windows(&moved, Some(&cached)).len(), 1);
        let used = primary_with("usedPercent", 76);
        assert_eq!(update_windows(&used, Some(&cached))[0].used_percent, 76.0);
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:193
    #[test]
    fn carries_only_the_windows_the_notification_names() {
        let update = json!({ "secondary": { "usedPercent": 51, "windowDurationMins": 10080 } });
        assert_eq!(
            update_windows(&update, None),
            [window(
                "secondary",
                "weekly",
                "Weekly",
                51.0,
                Some(10080),
                None
            )]
        );
        assert!(codex_rate_limits_to_update(&json!({ "planType": "plus" }), None).is_none());
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:212
    #[test]
    fn ignores_spark_notifications_so_they_cannot_overwrite_the_main_allowance() {
        let spark = json!({
            "limitId": "codex_bengalfox",
            "individualLimit": { "remainingPercent": 99, "resetsAt": 1_784_500_000 },
            "primary": { "usedPercent": 0, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 90, "windowDurationMins": 10080 },
        });
        assert!(codex_rate_limits_to_update(&spark, None).is_none());
        let main = json!({
            "limitId": "codex",
            "secondary": { "usedPercent": 42, "windowDurationMins": 10080 },
        });
        assert_eq!(
            update_windows(&main, None),
            [window(
                "secondary",
                "weekly",
                "Weekly",
                42.0,
                Some(10080),
                None
            )]
        );
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:239
    #[test]
    fn keeps_the_json_rpc_code_and_nothing_else_from_a_request_failure() {
        let mut error = CodexAppServerRequestError::internal_error(Some(
            "failed to fetch codex rate limits: GET https://chatgpt.com/backend-api/wham/usage failed: 401 Unauthorized",
        ));
        error.code = (-32603).into();
        assert_eq!(
            codex_rate_limits_failure_message(&error.into()),
            "Codex could not read usage (JSON-RPC -32603)."
        );
        let spawn = CodexAppServerError::Spawn {
            command: None,
            cause: "ENOENT".to_owned(),
        };
        let exited = CodexAppServerError::ProcessExited {
            code: Some(1),
            signal: None,
            pid: None,
            stderr: None,
        };
        for (error, message) in [
            (spawn, "Codex could not be started to read usage."),
            (exited, "Codex exited before it could report usage."),
            (
                CodexAppServerError::InputStreamEnded,
                "Codex did not answer the usage request.",
            ),
        ] {
            assert_eq!(codex_rate_limits_failure_message(&error), message);
        }
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:253
    #[test]
    fn updates_monthly_credit_usage_retains_it_when_omitted_and_clears_an_explicit_null() {
        let snapshot = json!({
            "limitId": "codex",
            "primary": { "usedPercent": 12 },
            "individualLimit": { "remainingPercent": 99, "resetsAt": 1_784_500_000 },
        });
        let individual_limit = json!({ "remainingPercent": 75, "resetsAt": 1_787_000_000 });
        let update = json!({ "individualLimit": individual_limit });
        let changed = merge_codex_rate_limits(Some(&snapshot), &update).unwrap();
        let mut expected = snapshot.clone();
        expected["individualLimit"] = individual_limit;
        assert_eq!(changed, expected);
        assert_eq!(
            update_windows(&changed, None),
            [
                window("primary", "session", "Session", 12.0, Some(300), None),
                window(
                    "individual",
                    "monthly",
                    "Monthly credit limit",
                    25.0,
                    None,
                    Some("2026-08-17T20:53:20.000Z")
                ),
            ]
        );

        let retained =
            merge_codex_rate_limits(Some(&changed), &json!({ "primary": null })).unwrap();
        expected["primary"] = Value::Null;
        assert_eq!(retained, expected);
        let cleared =
            merge_codex_rate_limits(Some(&retained), &json!({ "individualLimit": null })).unwrap();
        expected["individualLimit"] = Value::Null;
        assert_eq!(cleared, expected);
        assert_eq!(limits(&cleared, &Value::Null).windows, []);
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:288
    #[test]
    fn ignores_a_model_specific_snapshot_so_it_cannot_replace_the_main_allowance() {
        let main = json!({
            "limitId": "codex",
            "primary": { "usedPercent": 100, "resetsAt": 1_800_000_000, "windowDurationMins": 300 },
        });
        let spark = json!({
            "limitId": "spark",
            "individualLimit": { "remainingPercent": 99, "resetsAt": 1_784_500_000 },
            "primary": { "usedPercent": 3, "resetsAt": 1_800_000_000, "windowDurationMins": 300 },
        });
        assert_eq!(merge_codex_rate_limits(Some(&main), &spark), Some(main));
        assert_eq!(merge_codex_rate_limits(None, &spark), None);
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:306
    #[test]
    fn waits_for_every_exhausted_window_and_never_invents_an_unknown_reset() {
        let both = json!({
            "primary": { "usedPercent": 100, "resetsAt": 2_000_000_000 },
            "secondary": { "usedPercent": 100, "resetsAt": 2_000_100_000 },
        });
        assert_eq!(
            codex_usage_limit_reset_at(Some(&both)).as_deref(),
            Some("2033-05-19T07:20:00.000Z")
        );
        for unknown in [
            json!({ "primary": { "usedPercent": 100 } }),
            json!({ "primary": { "usedPercent": 50, "resetsAt": 2_000_000_000 } }),
        ] {
            assert_eq!(codex_usage_limit_reset_at(Some(&unknown)), None);
        }
        assert_eq!(codex_usage_limit_reset_at(None), None);
    }

    #[test]
    fn ignores_the_credit_cap_when_a_plan_window_is_exhausted() {
        let snapshot = json!({
            "limitId": "codex",
            "planType": "team",
            "primary": { "usedPercent": 100, "resetsAt": 2_000_000_000, "windowDurationMins": 300 },
            "secondary": { "usedPercent": 40, "resetsAt": 2_000_100_000, "windowDurationMins": 10080 },
            "individualLimit": { "remainingPercent": 0, "resetsAt": 2_100_000_000 },
        });
        assert_eq!(
            codex_usage_limit_reset_at(Some(&snapshot)).as_deref(),
            Some("2033-05-18T03:33:20.000Z")
        );
    }

    #[test]
    fn waits_for_the_credit_cap_when_there_are_no_plan_windows() {
        let snapshot = json!({
            "limitId": "codex",
            "planType": "enterprise_cbp_usage_based",
            "primary": null,
            "secondary": null,
            "individualLimit": { "remainingPercent": 0, "resetsAt": 2_000_000_000 },
        });
        assert_eq!(
            codex_usage_limit_reset_at(Some(&snapshot)).as_deref(),
            Some("2033-05-18T03:33:20.000Z")
        );
    }

    #[test]
    fn ignores_exhausted_windows_that_already_reset() {
        let expired = json!({
            "primary": { "usedPercent": 100, "resetsAt": 300 },
        });
        let active = json!({
            "primary": { "usedPercent": 100, "resetsAt": 2_000_000_000 },
        });
        let now = at("2027-01-01T00:00:00Z");
        assert_eq!(active_codex_usage_limit(Some(&expired), Some(now)), None);
        assert_eq!(
            active_codex_usage_limit(Some(&active), Some(now)),
            Some(ActiveCodexUsageLimit {
                reset_at: Some("2033-05-18T03:33:20.000Z".to_owned()),
            })
        );
        assert_eq!(
            active_codex_usage_limit(Some(&active), None),
            Some(ActiveCodexUsageLimit {
                reset_at: Some("2033-05-18T03:33:20.000Z".to_owned()),
            })
        );
        let unknown = json!({ "primary": { "usedPercent": 100 } });
        assert_eq!(
            active_codex_usage_limit(Some(&unknown), Some(now)),
            Some(ActiveCodexUsageLimit { reset_at: None })
        );
    }

    fn at(iso: &str) -> Timestamp {
        iso.parse().unwrap()
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:326
    #[test]
    fn reads_same_day_and_dated_reset_text_in_codexs_zone() {
        let dhaka = codex_time_zone(Some("Asia/Dhaka"));
        let failed_at = at("2026-11-07T03:00:00Z");
        for (message, reset) in [
            (
                "You’ve hit your usage limit. Try again at 3:37 PM.",
                "2026-11-07T09:38:00.000Z",
            ),
            (
                "Upgrade, or try again at Dec 1st, 2026 12:05 AM.",
                "2026-11-30T18:06:00.000Z",
            ),
            ("Try again at 12:30 PM.", "2026-11-07T06:31:00.000Z"),
        ] {
            assert_eq!(
                codex_message_reset_at(message, failed_at, &dhaka).as_deref(),
                Some(reset)
            );
        }
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:338
    #[test]
    fn dates_todays_form_by_when_codex_failed() {
        let dhaka = codex_time_zone(Some("Asia/Dhaka"));
        assert_eq!(
            codex_message_reset_at("Try again at 11:59 PM.", at("2026-11-07T17:59:59Z"), &dhaka)
                .as_deref(),
            Some("2026-11-07T18:00:00.000Z")
        );
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:344
    #[test]
    fn takes_the_later_instant_of_a_repeated_hour() {
        let new_york = codex_time_zone(Some("America/New_York"));
        for failed_at in ["2026-11-01T05:15:00Z", "2026-11-01T06:15:00Z"] {
            assert_eq!(
                codex_message_reset_at("Try again at 1:30 AM.", at(failed_at), &new_york)
                    .as_deref(),
                Some("2026-11-01T06:31:00.000Z")
            );
        }
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:354
    #[test]
    fn leaves_the_reset_unknown_without_text_or_once_it_has_passed() {
        let dhaka = codex_time_zone(Some("Asia/Dhaka"));
        for message in [
            "You’ve hit your usage limit. Try again later.",
            "exceeded retry limit, last status: 429 Too Many Requests",
            "Try again at 8:15 AM.",
        ] {
            assert_eq!(
                codex_message_reset_at(message, at("2026-11-07T03:00:00Z"), &dhaka),
                None
            );
        }
    }

    // apps/server/src/provider/codexUsageLimits.test.ts:370
    #[test]
    fn uses_codexs_zone_and_falls_back_to_the_servers() {
        assert_eq!(
            codex_time_zone(Some(":Asia/Dhaka")).iana_name(),
            Some("Asia/Dhaka")
        );
        for unknown in [Some("not/a-zone"), Some(""), None] {
            assert_eq!(codex_time_zone(unknown), TimeZone::system());
        }
    }
}
