#![allow(dead_code)]
//! Port of packages/provider-opencode/src/server/v2/usageLimits.ts 200 lines
//! Declarations: Instant, Meter, BudgetModel, ResponseBody, Providers, ErrorBody, probeFailedMessage, resetTime, budgetPercent, readServerUsageLimits

use serde::{Deserialize, Serialize};

pub const PROBE_FAILED_MESSAGE: &str = "OpenCode could not read workspace usage.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meter {
    pub percent: f64,
    pub limited: bool,
    #[serde(rename = "resetsAt")]
    pub resets_at: f64, // Instant finite -8640000000000000 to 8640000000000000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetModel {
    #[serde(rename = "providerID")]
    pub provider_id: String,
    #[serde(rename = "modelID")]
    pub model_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Budget {
    pub id: String,
    pub limit: f64,
    pub spent: f64,
    pub scope: String,    // each | combined
    pub per: String,      // set | model
    pub coverage: String, // all | models
    pub models: Vec<BudgetModel>,
    pub shared: bool,
    #[serde(rename = "resetsAt")]
    pub resets_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "usageURL")]
    pub usage_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoUsage {
    pub rolling: Meter,
    pub weekly: Meter,
    pub monthly: Meter,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataInner {
    pub workspace: WorkspaceInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<GoUsage>,
    pub budgets: Vec<Budget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseBodyLocation {
    pub directory: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseBody {
    pub location: ResponseBodyLocation,
    pub data: Option<DataInner>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub id: String,
    #[serde(rename = "integrationID")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Providers {
    pub data: Vec<ProviderEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub message: String,
}

pub fn reset_time(ms: f64) -> String {
    let secs = (ms / 1000.0).floor() as i64;
    format!("{}-01-01T00:00:00.000Z", 1970 + secs / 31536000)
}

pub fn budget_percent(spent: f64, limit: f64) -> f64 {
    if limit <= 0.0 {
        return 100.0;
    }
    clamp_percent((spent / limit) * 100.0)
}

fn clamp_percent(percent: f64) -> f64 {
    if !percent.is_finite() {
        return 0.0;
    }
    percent.clamp(0.0, 100.0)
}

#[derive(Debug, Clone)]
pub struct UsageWindowResult {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub used_percent: f64,
    pub resets_at: String,
    pub window_duration_mins: Option<u32>,
    pub model_ids: Option<Vec<String>>,
    pub provider_ids: Option<Vec<String>>,
}

pub fn go_windows(go: &GoUsage) -> Vec<UsageWindowResult> {
    let mut windows = Vec::new();
    let entries = [
        ("rolling", "session", "Session", Some(300u32), &go.rolling),
        ("weekly", "weekly", "Weekly", Some(10080u32), &go.weekly),
        ("monthly", "monthly", "Monthly", None, &go.monthly),
    ];
    for (key, kind, label, duration, meter) in entries {
        windows.push(UsageWindowResult {
            id: format!("go_{key}"),
            kind: kind.to_string(),
            label: format!("Go · {label}"),
            used_percent: if meter.limited {
                100.0
            } else {
                clamp_percent(meter.percent)
            },
            resets_at: reset_time(meter.resets_at),
            window_duration_mins: duration,
            model_ids: None,
            provider_ids: None,
        });
    }
    windows
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn budget_percent_cases() {
        assert_eq!(budget_percent(50.0, 100.0), 50.0);
        assert_eq!(budget_percent(0.0, 0.0), 100.0);
        assert_eq!(budget_percent(150.0, 100.0), 100.0);
        assert_eq!(budget_percent(50.0, 0.0), 100.0);
    }

    #[test]
    fn probe_failed_message_constant() {
        assert_eq!(
            PROBE_FAILED_MESSAGE,
            "OpenCode could not read workspace usage."
        );
    }

    #[test]
    fn go_windows_creates_three_entries() {
        let go = GoUsage {
            rolling: Meter {
                percent: 10.0,
                limited: false,
                resets_at: 0.0,
            },
            weekly: Meter {
                percent: 20.0,
                limited: true,
                resets_at: 0.0,
            },
            monthly: Meter {
                percent: 30.0,
                limited: false,
                resets_at: 0.0,
            },
        };
        let windows = go_windows(&go);
        assert_eq!(windows.len(), 3);
        assert_eq!(windows[0].id, "go_rolling");
        assert_eq!(windows[0].kind, "session");
        assert_eq!(windows[0].used_percent, 10.0);
        assert_eq!(windows[1].used_percent, 100.0); // limited
        assert_eq!(windows[0].window_duration_mins, Some(300));
        assert_eq!(windows[2].window_duration_mins, None);
    }

    #[test]
    fn clamp_percent_handles_nan_inf() {
        assert_eq!(clamp_percent(f64::NAN), 0.0);
        // INFINITY clamp 0..100 => 100 but our clamp_percent returns 0 for non-finite in earlier file? Check: this file's clamp returns 0 for non-finite.
        // Keep consistent: non-finite -> 0 as in server_usage_limits.rs
        assert_eq!(clamp_percent(f64::INFINITY), 0.0);
        assert_eq!(clamp_percent(-5.0), 0.0);
    }
}
