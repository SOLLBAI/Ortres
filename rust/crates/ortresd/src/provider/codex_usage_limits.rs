#![allow(dead_code)]

//! Port of `apps/server/src/provider/codexUsageLimits.ts`. The snapshots stay the raw JSON of
//! `CodexRateLimitSnapshot`, because a merge must tell an omitted field from a `null` one.
//! `codexTimeZone` and `codexMessageResetAt` are not here: only `CodexAdapterV2.ts` reads them.

use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use ortres_provider::codex_app_server::errors::CodexAppServerError;
use ortres_provider::provider_core::server_usage_limits::{
    MakeUsageLimitsInput, ProviderUsageLimitsUpdate, ServerProviderResetCredits,
    ServerProviderUsageLimits, ServerProviderUsageWindow, clamp_percent, make_usage_limits,
};
use ortres_shared::date_parse::date_parse;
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
    let next_expires_at = summary
        .get("credits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|credit| credit["status"] == "available" && credit["expiresAt"].is_number())
        .map(|credit| &credit["expiresAt"])
        .min_by(|a, b| {
            let seconds = |value: &Value| value.as_f64().unwrap_or(f64::INFINITY);
            seconds(a).total_cmp(&seconds(b))
        })
        .and_then(iso_from_epoch_seconds);
    Some(ServerProviderResetCredits {
        available_count: summary
            .get("availableCount")
            .and_then(Value::as_f64)
            .map_or(0, |count| count.max(0.0) as u64),
        next_expires_at,
        next_credit_id: None,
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

/// `codexUsageLimitResetAt`. All exhausted windows must reset before a continuation can run.
pub fn codex_usage_limit_reset_at(snapshot: Option<&Value>) -> Option<String> {
    let mut latest: Option<String> = None;
    for window in codex_rate_limits_to_windows(snapshot?) {
        if window.used_percent < 100.0 {
            continue;
        }
        let resets_at = window.resets_at?;
        if latest
            .as_deref()
            .is_none_or(|latest| date_parse(&resets_at) > date_parse(latest))
        {
            latest = Some(resets_at);
        }
    }
    latest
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
}
