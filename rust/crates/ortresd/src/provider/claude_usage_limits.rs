#![allow(dead_code)]
#![allow(clippy::collapsible_if, clippy::manual_clamp)]

//! Ported from `apps/server/src/provider/claudeUsageLimits.ts`.

use ortres_provider::provider_core::server_usage_limits as core;
use ortres_shared::date_parse::date_parse;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq)]
pub struct ServerProviderUsageWindow {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub used_percent: f64,
    pub window_duration_mins: Option<u64>,
    pub resets_at: Option<String>,
    pub model_ids: Option<Vec<String>>,
    pub provider_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerProviderUnavailable {
    pub reason: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerProviderResetCredits {
    pub available_count: u64,
    pub next_expires_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerProviderExternalUsage {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServerProviderUsageLimits {
    pub checked_at: String,
    pub windows: Vec<ServerProviderUsageWindow>,
    pub zero_spend_cap: Option<bool>,
    pub reset_credits: Option<ServerProviderResetCredits>,
    pub external_usage: Option<ServerProviderExternalUsage>,
    pub unavailable: Option<ServerProviderUnavailable>,
}

impl From<ServerProviderUsageLimits> for core::ServerProviderUsageLimits {
    fn from(limits: ServerProviderUsageLimits) -> Self {
        let window = |window: ServerProviderUsageWindow| core::ServerProviderUsageWindow {
            id: window.id,
            kind: window.kind,
            label: window.label,
            model_ids: window.model_ids,
            provider_ids: window.provider_ids,
            used_percent: window.used_percent,
            resets_at: window.resets_at,
            window_duration_mins: window.window_duration_mins,
        };
        Self {
            checked_at: limits.checked_at,
            windows: limits.windows.into_iter().map(window).collect(),
            zero_spend_cap: limits.zero_spend_cap,
            credential_fingerprint: None,
            reset_credits: limits
                .reset_credits
                .map(|credits| core::ServerProviderResetCredits {
                    available_count: credits.available_count,
                    next_expires_at: credits.next_expires_at,
                    next_credit_id: None,
                    options: None,
                }),
            external_usage: limits
                .external_usage
                .map(|usage| core::ServerProviderExternalUsage {
                    label: usage.label,
                    url: usage.url,
                }),
            unavailable: limits
                .unavailable
                .map(|unavailable| core::ServerProviderUnavailable {
                    reason: unavailable.reason,
                    message: unavailable.message,
                }),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderUsageLimitsUpdate {
    pub windows: Vec<ServerProviderUsageWindow>,
}

pub const SESSION_MINS: u64 = 5 * 60;
pub const WEEK_MINS: u64 = 7 * 24 * 60;

fn window_kind_label(id: &str) -> (&'static str, u64) {
    match id {
        "five_hour" => ("Session", SESSION_MINS),
        "seven_day" => ("Weekly", WEEK_MINS),
        _ => ("", 0),
    }
}

pub const OVERAGE_INCLUDED_EVENT_TYPE: &str = "seven_day_overage_included";

#[derive(Debug, Clone, Deserialize)]
struct SpendMoney {
    amount_minor: u64,
    currency: String,
    exponent: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct SpendBudget {
    enabled: bool,
    used: Option<SpendMoney>,
    limit: Option<SpendMoney>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeScopedLimitNames {
    pub overage_included: Option<String>,
}

pub fn make_claude_scoped_limit_names() -> ClaudeScopedLimitNames {
    ClaudeScopedLimitNames {
        overage_included: None,
    }
}

const SCOPED_WINDOW_PREFIX: &str = "seven_day_";

fn scope_token(name: &str) -> String {
    let lower = name.to_lowercase();
    let mut out = String::new();
    let mut last_underscore = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_underscore = false;
        } else {
            if !last_underscore {
                out.push('_');
                last_underscore = true;
            }
        }
    }
    // trim leading/trailing underscores resulting from replace
    out.trim_matches('_').to_string()
}

pub fn scoped_window_id(display_name: &str) -> String {
    format!("{}{}", SCOPED_WINDOW_PREFIX, scope_token(display_name))
}

pub fn window_limits_model(window_id: &str, model: Option<&str>) -> bool {
    if !window_id.starts_with(SCOPED_WINDOW_PREFIX) {
        return true;
    }
    if let Some(m) = model {
        scope_token(m).contains(&window_id[SCOPED_WINDOW_PREFIX.len()..])
    } else {
        false
    }
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.max(0.0).min(100.0)
    } else {
        0.0
    }
}

fn scoped_window(
    display_name: &str,
    used_percent: f64,
    resets_at: Option<String>,
) -> ServerProviderUsageWindow {
    ServerProviderUsageWindow {
        id: scoped_window_id(display_name),
        kind: "weekly".to_string(),
        label: format!("Weekly \u{00B7} {}", display_name),
        used_percent: clamp_percent(used_percent),
        window_duration_mins: Some(WEEK_MINS),
        resets_at,
        model_ids: None,
        provider_ids: None,
    }
}

fn percent_from_amounts(used: Option<f64>, limit: Option<f64>) -> Option<f64> {
    let u = used?;
    let l = limit?;
    if !u.is_finite() || !l.is_finite() || u < 0.0 || l <= 0.0 {
        return None;
    }
    let percent = (u / l) * 100.0;
    if percent.is_finite() {
        Some(clamp_percent(percent))
    } else {
        None
    }
}

#[derive(Debug, Clone, Deserialize)]
struct ExtraUsage {
    is_enabled: Option<bool>,
    used_credits: Option<f64>,
    monthly_limit: Option<f64>,
    utilization: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
struct RateLimitWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelScopedWindowRaw {
    display_name: Option<String>,
    utilization: Option<f64>,
    resets_at: Option<String>,
}

fn read_model_scoped(rate_limits: &serde_json::Value) -> Vec<ModelScopedWindowRaw> {
    let Some(arr) = rate_limits.get("model_scoped").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in arr {
        if let Some(obj) = entry.as_object() {
            if let Some(display_name) = obj.get("display_name").and_then(|v| v.as_str()) {
                let utilization = obj.get("utilization").and_then(|v| v.as_f64());
                let resets_at = obj
                    .get("resets_at")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                out.push(ModelScopedWindowRaw {
                    display_name: Some(display_name.to_string()),
                    utilization,
                    resets_at,
                });
            }
        }
    }
    out
}

fn iso_from_epoch_seconds(value: Option<f64>) -> Option<String> {
    let v = value?;
    if !v.is_finite() || v <= 0.0 {
        return None;
    }
    let millis = (v * 1000.0) as i64;
    crate::iso::format(millis as f64)
}

fn iso_from_string(value: Option<&str>) -> Option<String> {
    let millis = date_parse(value.filter(|value| !value.is_empty())?)?;
    crate::iso::format(millis as f64)
}

fn make_window(
    id: &str,
    used_percent: f64,
    resets_at: Option<String>,
) -> ServerProviderUsageWindow {
    let (label, duration) = window_kind_label(id);
    let kind = match id {
        "five_hour" => "session",
        "seven_day" => "weekly",
        _ => "other",
    };
    ServerProviderUsageWindow {
        id: id.to_string(),
        kind: kind.to_string(),
        label: label.to_string(),
        used_percent: clamp_percent(used_percent),
        window_duration_mins: Some(duration),
        resets_at,
        model_ids: None,
        provider_ids: None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RateLimitInfo {
    pub rate_limit_type: Option<String>,
    pub utilization: Option<f64>,
    pub resets_at: Option<f64>,
}

pub fn claude_rate_limit_event_to_update(
    info: &RateLimitInfo,
    names: &ClaudeScopedLimitNames,
) -> Option<ProviderUsageLimitsUpdate> {
    let ty = info.rate_limit_type.as_deref()?;
    let utilization = info.utilization?;
    let used_percent = utilization * 100.0;
    let resets_at = iso_from_epoch_seconds(info.resets_at);

    if ty == "five_hour" || ty == "seven_day" {
        return Some(ProviderUsageLimitsUpdate {
            windows: vec![make_window(ty, used_percent, resets_at)],
        });
    }
    if ty == OVERAGE_INCLUDED_EVENT_TYPE {
        if let Some(overage_name) = &names.overage_included {
            return Some(ProviderUsageLimitsUpdate {
                windows: vec![scoped_window(overage_name, used_percent, resets_at)],
            });
        }
    }
    None
}

fn make_unavailable_limits(checked_at: &str, reason: &str) -> ServerProviderUsageLimits {
    ServerProviderUsageLimits {
        checked_at: checked_at.to_string(),
        windows: Vec::new(),
        zero_spend_cap: None,
        reset_credits: None,
        external_usage: None,
        unavailable: Some(ServerProviderUnavailable {
            reason: reason.to_string(),
            message: None,
        }),
    }
}

fn make_usage_limits(
    checked_at: &str,
    windows: Vec<ServerProviderUsageWindow>,
) -> ServerProviderUsageLimits {
    // sort by kind order then id
    let mut sorted = windows;
    sorted.sort_by(|a, b| {
        let ord = |k: &str| match k {
            "session" => 0,
            "weekly" => 1,
            "monthly" => 2,
            _ => 3,
        };
        let oa = ord(&a.kind);
        let ob = ord(&b.kind);
        if oa != ob {
            oa.cmp(&ob)
        } else {
            a.id.cmp(&b.id)
        }
    });
    ServerProviderUsageLimits {
        checked_at: checked_at.to_string(),
        windows: sorted,
        zero_spend_cap: None,
        reset_credits: None,
        external_usage: None,
        unavailable: None,
    }
}

#[derive(Debug, Clone)]
pub struct ClaudeUsageResponseInput {
    pub checked_at: String,
    pub response: ClaudeUsageResponse,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClaudeUsageResponse {
    pub rate_limits_available: Option<bool>,
    pub rate_limits: Option<serde_json::Value>,
}

pub fn claude_usage_response_to_limits(
    input: ClaudeUsageResponseInput,
) -> (ServerProviderUsageLimits, ClaudeScopedLimitNames) {
    let checked_at = input.checked_at;
    let response = input.response;

    let rate_limits_available = response.rate_limits_available.unwrap_or(false);
    let rate_limits_value = response.rate_limits;

    if !rate_limits_available || rate_limits_value.is_none() {
        let reason = if rate_limits_available {
            "probeFailed"
        } else {
            "unsupported"
        };
        return (
            make_unavailable_limits(&checked_at, reason),
            ClaudeScopedLimitNames {
                overage_included: None,
            },
        );
    }

    let Some(rl) = rate_limits_value else {
        return (
            make_usage_limits(&checked_at, Vec::new()),
            ClaudeScopedLimitNames {
                overage_included: None,
            },
        );
    };
    let mut windows: Vec<ServerProviderUsageWindow> = Vec::new();

    // five_hour and seven_day
    for id in &["five_hour", "seven_day"] {
        if let Some(win) = rl.get(*id) {
            if let Some(util) = win.get("utilization").and_then(|v| v.as_f64()) {
                let resets_at = win
                    .get("resets_at")
                    .and_then(|v| v.as_str())
                    .and_then(|s| iso_from_string(Some(s)));
                windows.push(make_window(id, util, resets_at));
            }
        }
    }

    let mut overage_included: Option<String> = None;
    for entry in read_model_scoped(&rl) {
        if let Some(util) = entry.utilization {
            if let Some(display_name) = entry.display_name {
                let resets_at = entry
                    .resets_at
                    .as_deref()
                    .and_then(|s| iso_from_string(Some(s)));
                windows.push(scoped_window(&display_name, util, resets_at));
                if overage_included.is_none() {
                    overage_included = Some(display_name);
                }
            }
        }
    }

    // spend and extra_usage
    let extra = rl.get("extra_usage");
    let spend_percent = {
        // Try spend
        let spend_val = rl.get("spend");
        let mut percent: Option<f64> = None;
        if let Some(spend_obj) = spend_val {
            if let Ok(budget) = serde_json::from_value::<serde_json::Value>(spend_obj.clone()) {
                // Decode SpendBudget structure
                if let Ok(sb) = serde_json::from_value::<SpendBudget>(budget) {
                    if sb.enabled {
                        if let (Some(used), Some(limit)) = (sb.used, sb.limit) {
                            if !used.currency.trim().is_empty()
                                && used.currency.trim() == limit.currency.trim()
                                && used.exponent == limit.exponent
                            {
                                percent = percent_from_amounts(
                                    Some(used.amount_minor as f64),
                                    Some(limit.amount_minor as f64),
                                );
                            }
                        }
                    }
                }
            }
        }
        if percent.is_none() {
            if let Some(extra_obj) = extra {
                if let Ok(eu) = serde_json::from_value::<ExtraUsage>(extra_obj.clone()) {
                    if eu.is_enabled == Some(true) {
                        percent = percent_from_amounts(eu.used_credits, eu.monthly_limit)
                            .or(eu.utilization);
                    }
                }
            }
        }
        percent
    };

    if let Some(p) = spend_percent {
        if p.is_finite() && p >= 0.0 {
            windows.push(ServerProviderUsageWindow {
                id: "monthly_spend".to_string(),
                kind: "monthly".to_string(),
                label: "Monthly spend".to_string(),
                used_percent: clamp_percent(p),
                window_duration_mins: None,
                resets_at: None,
                model_ids: None,
                provider_ids: None,
            });
        }
    }

    let zero_cap = extra
        .and_then(|e| serde_json::from_value::<ExtraUsage>(e.clone()).ok())
        .map(|eu| eu.is_enabled == Some(true) && eu.monthly_limit == Some(0.0))
        .unwrap_or(false);

    let mut limits = make_usage_limits(&checked_at, windows);
    if zero_cap {
        limits.zero_spend_cap = Some(true);
    }

    // If spend disabled and extra disabled -> no monthly window already handled, windows may be empty
    (limits, ClaudeScopedLimitNames { overage_included })
}

pub fn record_claude_usage_response(
    names: &mut ClaudeScopedLimitNames,
    input: ClaudeUsageResponseInput,
) -> ServerProviderUsageLimits {
    let (limits, new_names) = claude_usage_response_to_limits(input);
    *names = new_names;
    limits
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn checked_at() -> String {
        "2026-07-18T10:00:00.000Z".to_string()
    }

    fn no_names() -> ClaudeScopedLimitNames {
        ClaudeScopedLimitNames {
            overage_included: None,
        }
    }

    #[test]
    fn maps_session_weekly_and_model_scoped() {
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "five_hour": { "utilization": 54, "resets_at": "2026-07-18T14:39:00Z" },
                "seven_day": { "utilization": 18.4, "resets_at": "2026-07-24T08:59:00+00:00" },
                "seven_day_opus": { "utilization": 3, "resets_at": null },
                "model_scoped": [
                    { "display_name": "Fable", "utilization": 73, "resets_at": "2026-07-24T08:59:00Z" },
                    { "display_name": "Ghost", "utilization": null, "resets_at": null },
                ],
                "extra_usage": {
                    "is_enabled": false,
                    "monthly_limit": null,
                    "used_credits": null,
                    "utilization": null,
                }
            })),
        };
        let (limits, names) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert_eq!(names.overage_included, Some("Fable".to_string()));
        assert_eq!(limits.windows.len(), 3);
        assert_eq!(limits.windows[0].id, "five_hour");
        assert_eq!(limits.windows[0].used_percent, 54.0);
        let resets: Vec<_> = limits.windows.iter().map(|w| w.resets_at.clone()).collect();
        assert_eq!(
            resets,
            [
                "2026-07-18T14:39:00.000Z",
                "2026-07-24T08:59:00.000Z",
                "2026-07-24T08:59:00.000Z"
            ]
            .map(|at| Some(at.to_string()))
        );
        assert_eq!(limits.windows[1].id, "seven_day");
        assert_eq!(limits.windows[2].id, "seven_day_fable");
        assert_eq!(limits.windows[2].used_percent, 73.0);
    }

    #[test]
    fn names_overage_only_from_scoped_entry_that_drew_row() {
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "model_scoped": [
                    { "display_name": "Ghost", "utilization": null, "resets_at": null },
                    { "display_name": "Fable", "utilization": 5, "resets_at": null },
                ]
            })),
        };
        let (_, names) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert_eq!(names.overage_included, Some("Fable".to_string()));
    }

    #[test]
    fn skips_window_without_utilization() {
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "five_hour": { "utilization": null, "resets_at": null },
                "seven_day": { "utilization": 250, "resets_at": null },
            })),
        };
        let (limits, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert_eq!(limits.windows.len(), 1);
        assert_eq!(limits.windows[0].id, "seven_day");
        assert_eq!(limits.windows[0].used_percent, 100.0);
    }

    #[test]
    fn maps_enterprise_budget_precisely() {
        let enterprise = json!({
            "five_hour": null,
            "seven_day": null,
            "spend": {
                "enabled": true,
                "used": { "amount_minor": 4631, "currency": "USD", "exponent": 2 },
                "limit": { "amount_minor": 50000, "currency": "USD", "exponent": 2 },
                "percent": 9,
            },
            "extra_usage": {
                "is_enabled": true,
                "used_credits": 4631,
                "monthly_limit": 50000,
                "utilization": 9.261999999999999,
                "currency": "USD",
                "decimal_places": 2,
            }
        });
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(enterprise.clone()),
        };
        let (limits, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert_eq!(limits.windows.len(), 1);
        assert_eq!(limits.windows[0].id, "monthly_spend");

        let resp2 = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "five_hour": { "utilization": 12, "resets_at": null },
                "spend": enterprise.get("spend").unwrap().clone(),
                "extra_usage": {
                    "is_enabled": true,
                    "used_credits": 30000,
                    "monthly_limit": 50000,
                    "utilization": 60,
                }
            })),
        };
        let (limits2, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp2,
        });
        assert_eq!(limits2.windows.len(), 2);
        assert_eq!(limits2.windows[0].id, "five_hour");
    }

    #[test]
    fn falls_back_to_extra_usage_when_spend_unusable() {
        let _enterprise = json!({
            "five_hour": null,
            "seven_day": null,
            "spend": {
                "enabled": true,
                "used": { "amount_minor": 4631, "currency": "USD", "exponent": 2 },
                "limit": { "amount_minor": 50000, "currency": "USD", "exponent": 2 },
            },
            "extra_usage": {
                "is_enabled": true,
                "used_credits": 4631,
                "monthly_limit": 50000,
                "utilization": 9.261999999999999,
            }
        });
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "spend": {
                    "enabled": false,
                    "used": { "amount_minor": 30000, "currency": "USD", "exponent": 2 },
                    "limit": { "amount_minor": 50000, "currency": "USD", "exponent": 2 },
                },
                "extra_usage": {
                    "is_enabled": true,
                    "used_credits": 4631,
                    "monthly_limit": 50000,
                    "utilization": 9,
                }
            })),
        };
        let (limits, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert_eq!(limits.windows.len(), 1);
    }

    #[test]
    fn flags_zero_cap() {
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "five_hour": null,
                "seven_day": null,
                "extra_usage": { "is_enabled": true, "used_credits": 0, "monthly_limit": 0, "utilization": null }
            })),
        };
        let (limits, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert_eq!(limits.zero_spend_cap, Some(true));
        assert!(limits.windows.is_empty());
    }

    #[test]
    fn omits_disabled_budgets_and_invalid_money() {
        let base = json!({
            "spend": {
                "enabled": true,
                "used": { "amount_minor": 4631, "currency": "USD", "exponent": 2 },
                "limit": { "amount_minor": 50000, "currency": "USD", "exponent": 2 },
            },
            "extra_usage": {
                "is_enabled": true,
                "used_credits": 4631,
                "monthly_limit": 50000,
                "utilization": 9.26,
            }
        });
        let resp = ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({
                "spend": { "enabled": false, "used": base["spend"]["used"].clone(), "limit": base["spend"]["limit"].clone() },
                "extra_usage": { "is_enabled": false, "used_credits": 4631, "monthly_limit": 50000, "utilization": 9.26 }
            })),
        };
        let (limits, _) = claude_usage_response_to_limits(ClaudeUsageResponseInput {
            checked_at: checked_at(),
            response: resp,
        });
        assert!(limits.windows.is_empty());
    }

    #[test]
    fn rate_limit_event_scales_utilization() {
        let info = RateLimitInfo {
            rate_limit_type: Some("seven_day".to_string()),
            utilization: Some(0.85),
            resets_at: Some(1_784_000_000.0),
        };
        let update = claude_rate_limit_event_to_update(&info, &no_names()).unwrap();
        assert_eq!(update.windows[0].id, "seven_day");
        assert_eq!(update.windows[0].used_percent, 85.0);
    }

    #[test]
    fn rate_limit_event_lands_overage_bucket() {
        let event = RateLimitInfo {
            rate_limit_type: Some("seven_day_overage_included".to_string()),
            utilization: Some(0.4),
            resets_at: None,
        };
        assert!(claude_rate_limit_event_to_update(&event, &no_names()).is_none());
        let with_name = ClaudeScopedLimitNames {
            overage_included: Some("Fable".to_string()),
        };
        let update = claude_rate_limit_event_to_update(&event, &with_name).unwrap();
        assert_eq!(update.windows[0].id, "seven_day_fable");
        assert_eq!(update.windows[0].used_percent, 40.0);
    }
}
