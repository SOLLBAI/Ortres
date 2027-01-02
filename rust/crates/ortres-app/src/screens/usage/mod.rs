//! Usage page, following `UsagePage.tsx`, `UsageProviderChart.tsx`, `UsageLocalCompute.tsx`,
//! the usage helpers in `packages/client-runtime/src/state/inferencePresentation.ts` and the
//! usage formatting rules in `ortres-shared/src/usage_format.rs`.
//!
//! Data comes from `fixture.json`, every mutation goes through `UsageModel::perform_command`,
//! colours and sizes come from `crate::theme::Theme` (F2), controls from `crate::ui` (F3), and
//! long model tables only draw rows near the viewport.

pub mod limits;
mod server;
pub mod strings;
mod view;

pub use view::{UsageScreen, open_screen};

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;
use crate::theme::usage as palette;
use crate::ui::{ToastData, ToastType};

pub use strings as copy;

pub const ESTIMATED_MODEL_ROW_PX: f32 = 52.0;
pub const MODEL_OVERSCAN_PX: f32 = 900.0;
pub const USAGE_CONTRACT_VERSION: u64 = 6;
/// The oldest summary that still merges.
const USAGE_MERGE_COMPATIBLE_SINCE: u64 = 4;
pub const MISSING_MEASUREMENT: &str = "–";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ActionOutcome {
    Success,
    Failure(String),
    Interrupted,
}

pub type OnUsageCommand = Arc<dyn Fn(&UsageCommand) -> ActionOutcome + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum UsageCommand {
    RefreshUsage { window: UsageWindow },
    RefreshLimits,
    SetPreferences { preferences: UsagePreferences },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum UsageProvider {
    Codex,
    Claude,
    Grok,
    Cursor,
    OpenCode,
    Antigravity,
    Pi,
    Omp,
    Muse,
    Kilo,
}

pub const PROVIDER_ORDER: [UsageProvider; 10] = [
    UsageProvider::Codex,
    UsageProvider::Claude,
    UsageProvider::Grok,
    UsageProvider::Cursor,
    UsageProvider::OpenCode,
    UsageProvider::Antigravity,
    UsageProvider::Pi,
    UsageProvider::Omp,
    UsageProvider::Muse,
    UsageProvider::Kilo,
];

impl UsageProvider {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "codex" => Self::Codex,
            "claude" => Self::Claude,
            "grok" => Self::Grok,
            "cursor" => Self::Cursor,
            "opencode" => Self::OpenCode,
            "antigravity" => Self::Antigravity,
            "pi" => Self::Pi,
            "omp" => Self::Omp,
            "muse" => Self::Muse,
            "kilo" => Self::Kilo,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => copy::PROVIDER_CODEX,
            Self::Claude => copy::PROVIDER_CLAUDE,
            Self::Grok => copy::PROVIDER_GROK,
            Self::Cursor => copy::PROVIDER_CURSOR,
            Self::OpenCode => copy::PROVIDER_OPENCODE,
            Self::Antigravity => copy::PROVIDER_ANTIGRAVITY,
            Self::Pi => copy::PROVIDER_PI,
            Self::Omp => copy::PROVIDER_OMP,
            Self::Muse => copy::PROVIDER_MUSE,
            Self::Kilo => copy::PROVIDER_KILO,
        }
    }

    /// `PROVIDER_PRESENTATION`
    pub fn color(self, theme: &Theme) -> Hsla {
        let ink = theme.colors.foreground;
        match self {
            Self::Codex => ink,
            Self::Claude => palette::claude(),
            Self::Grok => ink.opacity(0.72),
            Self::Cursor => palette::cursor(),
            Self::OpenCode => palette::opencode(),
            Self::Antigravity => palette::antigravity(),
            Self::Pi => palette::pi(),
            Self::Omp => palette::omp(),
            Self::Muse => palette::muse(),
            Self::Kilo => palette::kilo(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsageMetric {
    Cost,
    Tokens,
    Limits,
}

impl UsageMetric {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "cost" => Self::Cost,
            "tokens" => Self::Tokens,
            "limits" => Self::Limits,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::Tokens => "tokens",
            Self::Limits => "limits",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cost => copy::COST,
            Self::Tokens => copy::TOKENS,
            Self::Limits => copy::LIMITS,
        }
    }
}

pub const WINDOW_OPTIONS: [u32; 4] = [1, 7, 30, 90];

pub fn window_label(days: u32) -> &'static str {
    match days {
        1 => copy::PAST_24H,
        7 => copy::SEVEN_DAYS,
        30 => copy::THIRTY_DAYS,
        90 => copy::NINETY_DAYS,
        _ => copy::THIRTY_DAYS,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageWindow {
    pub since_day: String,
    pub until_day: String,
    pub time_zone: String,
    pub resolution: String,
    pub since_time: Option<String>,
    pub until_time: Option<String>,
}

impl UsageWindow {
    fn from_json(value: &Value) -> Self {
        Self {
            since_day: text(value, "sinceDay").unwrap_or_default(),
            until_day: text(value, "untilDay").unwrap_or_default(),
            time_zone: text(value, "timeZone").unwrap_or_else(|| "UTC".into()),
            resolution: text(value, "resolution").unwrap_or_else(|| "day".into()),
            since_time: text(value, "sinceTime"),
            until_time: text(value, "untilTime"),
        }
    }

    pub fn hourly(&self) -> bool {
        self.resolution == "hour"
    }

    pub fn label(&self) -> String {
        format!("{} to {}", self.since_day, self.until_day)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsagePreferences {
    pub metric: UsageMetric,
    pub window_days: u32,
    pub hidden_providers: BTreeSet<UsageProvider>,
}

impl Default for UsagePreferences {
    fn default() -> Self {
        Self {
            metric: UsageMetric::Cost,
            window_days: 30,
            hidden_providers: BTreeSet::new(),
        }
    }
}

/// Mirrors `resolveUsagePagePreferences`: Tokens when local compute is in use, otherwise Limits,
/// unless the saved choice exists.
pub fn resolve_usage_preferences(
    saved: Option<UsagePreferences>,
    has_enabled_inference_server: bool,
    has_limits: bool,
) -> UsagePreferences {
    saved.unwrap_or_else(|| UsagePreferences {
        metric: if has_enabled_inference_server {
            UsageMetric::Tokens
        } else if has_limits {
            UsageMetric::Limits
        } else {
            UsageMetric::Cost
        },
        window_days: 30,
        hidden_providers: BTreeSet::new(),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct EnvironmentUsageStatus {
    pub environment_id: String,
    pub label: String,
    pub is_pending: bool,
    pub can_read_diagnostics: bool,
    pub is_connected: bool,
    pub error: Option<String>,
    pub has_summary: bool,
    pub contract_version: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderTotals {
    pub provider: UsageProvider,
    pub total_tokens: f64,
    pub cost_usd: f64,
    pub estimated_cost_usd: Option<f64>,
    pub token_share: f64,
    pub cost_share: f64,
    pub sessions: u64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct PeriodProviderTotals {
    pub total_tokens: f64,
    pub cost_usd: f64,
    pub estimated_cost_usd: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PeriodTotals {
    pub day: Option<String>,
    pub hour_start: Option<String>,
    pub by_provider: BTreeMap<UsageProvider, PeriodProviderTotals>,
    pub cost_usd: f64,
    pub estimated_cost_usd: Option<f64>,
    pub total_tokens: f64,
}

impl PeriodTotals {
    pub fn key(&self) -> String {
        self.hour_start
            .clone()
            .or_else(|| self.day.clone())
            .unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct CategoryCost {
    pub input: f64,
    pub cache_read: f64,
    pub cache_write: f64,
    pub output: f64,
    pub unsplit: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct SpeedCost {
    pub standard: f64,
    pub fast: f64,
    pub ultrafast: f64,
    pub premium: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelTotals {
    pub provider: UsageProvider,
    pub model: String,
    pub total_tokens: f64,
    pub cost_usd: f64,
    pub estimated_cost_usd: Option<f64>,
    pub token_share: f64,
    pub cost_share: f64,
    pub unpriced_tokens: f64,
    pub is_cost_unknown: bool,
    pub uncached_input_tokens: f64,
    pub cached_input_tokens: f64,
    pub cache_creation_tokens: f64,
    pub output_tokens: f64,
    pub category_cost: CategoryCost,
    pub speed_cost: SpeedCost,
}

impl ModelTotals {
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider_key(), self.model)
    }

    fn provider_key(&self) -> &'static str {
        match self.provider {
            UsageProvider::Codex => "codex",
            UsageProvider::Claude => "claude",
            UsageProvider::Grok => "grok",
            UsageProvider::Cursor => "cursor",
            UsageProvider::OpenCode => "opencode",
            UsageProvider::Antigravity => "antigravity",
            UsageProvider::Pi => "pi",
            UsageProvider::Omp => "omp",
            UsageProvider::Muse => "muse",
            UsageProvider::Kilo => "kilo",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Totals {
    pub total_tokens: f64,
    pub cached_input_tokens: f64,
    pub uncached_input_tokens: f64,
    pub output_tokens: f64,
    pub cost_usd: f64,
    pub estimated_cost_usd: Option<f64>,
    pub sessions: u64,
    pub unpriced_share: f64,
    pub cache_savings_usd: f64,
    pub cache_savings_status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LimitWindow {
    pub label: String,
    pub remaining_percent: u32,
    pub time_left_percent: Option<u32>,
    pub resets_at: Option<String>,
    pub pace: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderLimits {
    pub provider: UsageProvider,
    pub windows: Vec<LimitWindow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferencePurpose {
    Interactive,
    Scheduled,
    Background,
}

impl InferencePurpose {
    pub fn parse(value: &str) -> Self {
        match value {
            "scheduled" => Self::Scheduled,
            "background" => Self::Background,
            _ => Self::Interactive,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Interactive => copy::PURPOSE_CHAT,
            Self::Scheduled => copy::PURPOSE_SCHEDULED,
            Self::Background => copy::PURPOSE_BACKGROUND,
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Interactive => 0,
            Self::Scheduled => 1,
            Self::Background => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Distribution {
    pub n: u64,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalUsageRow {
    pub environment_id: String,
    pub server_id: String,
    pub server_name: String,
    pub model: String,
    pub purpose: InferencePurpose,
    pub requests: u64,
    pub failed: u64,
    pub prompt_tokens: f64,
    pub cached_prompt_tokens: f64,
    pub prompt_tokens_with_cache_data: f64,
    pub completion_tokens: f64,
    pub ttft_ms: Distribution,
    pub decode_tokens_per_second: Distribution,
    pub queue_wait_ms: Distribution,
    pub last_failure_advice: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct LocalComputeTotals {
    pub requests: u64,
    pub failed: u64,
    pub prompt_tokens: f64,
    pub cached_prompt_tokens: f64,
    pub prompt_tokens_with_cache_data: f64,
    pub completion_tokens: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalComputeGroup {
    pub key: String,
    pub server_name: String,
    pub model: String,
    pub totals: LocalComputeTotals,
    pub rows: Vec<LocalUsageRow>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalComputeState {
    pub has_servers: bool,
    pub can_read: bool,
    pub failed: bool,
    pub environments: Vec<(String, String)>,
    pub rows: Vec<LocalUsageRow>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsageViewState {
    NoEnvironments,
    NothingSelected,
    Loading,
    NoPermission,
    Failed,
    Ready,
}

#[derive(Clone, Debug)]
pub struct UsageModel {
    pub saved_preferences: Option<UsagePreferences>,
    pub has_enabled_inference_server: bool,
    pub has_limits: bool,
    pub limits_known: bool,
    pub contract_version: u64,
    pub window: UsageWindow,
    /// The clock the "timestampFormat" setting picks, for hourly names.
    pub twelve_hour: bool,
    pub environment_statuses: Vec<EnvironmentUsageStatus>,
    pub selected_environment_ids: Option<BTreeSet<String>>,
    pub providers: Vec<ProviderTotals>,
    pub daily: Vec<PeriodTotals>,
    pub hourly: Vec<PeriodTotals>,
    pub totals: Totals,
    pub models: Vec<ModelTotals>,
    pub category_cost: CategoryCost,
    pub speed_cost: SpeedCost,
    pub duplicate_sources: Vec<String>,
    pub source_messages: Vec<String>,
    pub show_chat_gpt_sharing: bool,
    pub limits: Vec<ProviderLimits>,
    pub local_compute: LocalComputeState,
    pub local_window: String,
    pub selected_model_key: Option<String>,
    pub breakdown: String,
    pub refresh_pending: bool,
    pub limits_pending: bool,
    pub pending_keys: BTreeSet<String>,
    pub toasts: Vec<ToastData>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn number(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn optional_number(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn bool_or(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn string_or(value: &Value, key: &str, default: &str) -> String {
    text(value, key).unwrap_or_else(|| default.to_owned())
}

fn parse_map<T: Default>(
    value: &Value,
    key: &str,
    mut read: impl FnMut(UsageProvider, &Value) -> T,
) -> BTreeMap<UsageProvider, T> {
    let mut result = BTreeMap::new();
    if let Some(map) = value.get(key).and_then(Value::as_object) {
        for (provider, entry) in map {
            if let Some(kind) = UsageProvider::parse(provider) {
                result.insert(kind, read(kind, entry));
            }
        }
    }
    result
}

fn parse_periods(value: Option<&Value>, hourly: bool) -> Vec<PeriodTotals> {
    value
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| PeriodTotals {
                    day: if hourly { None } else { text(entry, "day") },
                    hour_start: if hourly {
                        text(entry, "hourStart")
                    } else {
                        None
                    },
                    by_provider: parse_map(entry, "byProvider", |_, totals| PeriodProviderTotals {
                        total_tokens: number(totals, "totalTokens"),
                        cost_usd: number(totals, "costUsd"),
                        estimated_cost_usd: optional_number(totals, "estimatedCostUsd"),
                    }),
                    cost_usd: number(entry, "costUsd"),
                    estimated_cost_usd: optional_number(entry, "estimatedCostUsd"),
                    total_tokens: number(entry, "totalTokens"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_category(value: &Value) -> CategoryCost {
    CategoryCost {
        input: number(value, "input"),
        cache_read: number(value, "cacheRead"),
        cache_write: number(value, "cacheWrite"),
        output: number(value, "output"),
        unsplit: number(value, "unsplit"),
    }
}

fn parse_speed(value: &Value) -> SpeedCost {
    SpeedCost {
        standard: number(value, "standard"),
        fast: number(value, "fast"),
        ultrafast: number(value, "ultrafast"),
        premium: number(value, "premium"),
    }
}

fn parse_distribution(value: &Value) -> Distribution {
    Distribution {
        n: value.get("n").and_then(Value::as_u64).unwrap_or(0),
        p50: optional_number(value, "p50"),
        p95: optional_number(value, "p95"),
    }
}

impl UsageModel {
    pub fn from_fixture(value: &Value) -> Self {
        let saved_preferences = value.get("savedPreferences").and_then(|saved| {
            if !saved.is_object() {
                return None;
            }
            Some(UsagePreferences {
                metric: UsageMetric::parse(&string_or(saved, "metric", "cost"))?,
                window_days: saved.get("windowDays").and_then(Value::as_u64)? as u32,
                hidden_providers: saved
                    .get("hiddenProviders")
                    .and_then(Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(Value::as_str)
                            .filter_map(UsageProvider::parse)
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        });
        let environments = value
            .get("environments")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| {
                        let summary = entry.get("summary").filter(|summary| summary.is_object());
                        EnvironmentUsageStatus {
                            environment_id: string_or(entry, "environmentId", "env-local"),
                            label: string_or(entry, "label", "Environment"),
                            is_pending: bool_or(entry, "isPending", false),
                            can_read_diagnostics: bool_or(entry, "canReadDiagnostics", true),
                            is_connected: bool_or(entry, "isConnected", true),
                            error: text(entry, "error"),
                            has_summary: summary.is_some(),
                            contract_version: summary
                                .and_then(|summary| summary.get("contractVersion"))
                                .and_then(Value::as_u64)
                                .unwrap_or(USAGE_CONTRACT_VERSION),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let providers = value
            .get("providers")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(ProviderTotals {
                            provider: UsageProvider::parse(&text(entry, "provider")?)?,
                            total_tokens: number(entry, "totalTokens"),
                            cost_usd: number(entry, "costUsd"),
                            estimated_cost_usd: optional_number(entry, "estimatedCostUsd"),
                            token_share: number(entry, "tokenShare"),
                            cost_share: number(entry, "costShare"),
                            sessions: entry.get("sessions").and_then(Value::as_u64).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let totals_value = value.get("totals").cloned().unwrap_or(Value::Null);
        let totals = Totals {
            total_tokens: number(&totals_value, "totalTokens"),
            cached_input_tokens: number(&totals_value, "cachedInputTokens"),
            uncached_input_tokens: number(&totals_value, "uncachedInputTokens"),
            output_tokens: number(&totals_value, "outputTokens"),
            cost_usd: number(&totals_value, "costUsd"),
            estimated_cost_usd: optional_number(&totals_value, "estimatedCostUsd"),
            sessions: totals_value
                .get("sessions")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            unpriced_share: number(&totals_value, "unpricedShare"),
            cache_savings_usd: number(&totals_value, "cacheSavingsUsd"),
            cache_savings_status: text(&totals_value, "cacheSavingsStatus")
                .unwrap_or_else(|| "complete".to_owned()),
        };
        let models = value
            .get("models")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let category = entry.get("categoryCost").cloned().unwrap_or(Value::Null);
                        let speed = entry.get("speedCost").cloned().unwrap_or(Value::Null);
                        Some(ModelTotals {
                            provider: UsageProvider::parse(&text(entry, "provider")?)?,
                            model: text(entry, "model").unwrap_or_default(),
                            total_tokens: number(entry, "totalTokens"),
                            cost_usd: number(entry, "costUsd"),
                            estimated_cost_usd: optional_number(entry, "estimatedCostUsd"),
                            token_share: number(entry, "tokenShare"),
                            cost_share: number(entry, "costShare"),
                            unpriced_tokens: number(entry, "unpricedTokens"),
                            is_cost_unknown: bool_or(entry, "isCostUnknown", false),
                            uncached_input_tokens: number(entry, "uncachedInputTokens"),
                            cached_input_tokens: number(entry, "cachedInputTokens"),
                            cache_creation_tokens: number(entry, "cacheCreationTokens"),
                            output_tokens: number(entry, "outputTokens"),
                            category_cost: parse_category(&category),
                            speed_cost: parse_speed(&speed),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let limits = value
            .get("limits")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let provider = UsageProvider::parse(&text(entry, "provider")?)?;
                        let windows = entry
                            .get("windows")
                            .and_then(Value::as_array)
                            .map(|windows| {
                                windows
                                    .iter()
                                    .map(|window| LimitWindow {
                                        label: text(window, "label").unwrap_or_default(),
                                        remaining_percent: window
                                            .get("remainingPercent")
                                            .and_then(Value::as_u64)
                                            .unwrap_or(0)
                                            as u32,
                                        time_left_percent: window
                                            .get("timeLeftPercent")
                                            .and_then(Value::as_u64)
                                            .map(|value| value as u32),
                                        resets_at: text(window, "resetsAt"),
                                        pace: string_or(window, "pace", "on-pace"),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some(ProviderLimits { provider, windows })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let local_value = value.get("localCompute").cloned().unwrap_or(Value::Null);
        let local_environments = local_value
            .get("environments")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| {
                        (
                            string_or(entry, "environmentId", "env-local"),
                            string_or(entry, "label", "Environment"),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let local_rows = local_value
            .get("rows")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| LocalUsageRow {
                        environment_id: string_or(entry, "environmentId", "env-local"),
                        server_id: string_or(entry, "serverId", "server"),
                        server_name: string_or(entry, "serverName", "Server"),
                        model: string_or(entry, "model", "model"),
                        purpose: InferencePurpose::parse(&string_or(
                            entry,
                            "purpose",
                            "interactive",
                        )),
                        requests: entry.get("requests").and_then(Value::as_u64).unwrap_or(0),
                        failed: entry.get("failed").and_then(Value::as_u64).unwrap_or(0),
                        prompt_tokens: number(entry, "promptTokens"),
                        cached_prompt_tokens: number(entry, "cachedPromptTokens"),
                        prompt_tokens_with_cache_data: number(entry, "promptTokensWithCacheData"),
                        completion_tokens: number(entry, "completionTokens"),
                        ttft_ms: entry
                            .get("ttftMs")
                            .map(parse_distribution)
                            .unwrap_or_default(),
                        decode_tokens_per_second: entry
                            .get("decodeTokensPerSecond")
                            .map(parse_distribution)
                            .unwrap_or_default(),
                        queue_wait_ms: entry
                            .get("queueWaitMs")
                            .map(parse_distribution)
                            .unwrap_or_default(),
                        last_failure_advice: text(entry, "lastFailureAdvice"),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let category_value = value.get("categoryCost").cloned().unwrap_or(Value::Null);
        let speed_value = value.get("speedCost").cloned().unwrap_or(Value::Null);
        let local_compute = LocalComputeState {
            has_servers: bool_or(&local_value, "hasServers", false),
            can_read: bool_or(&local_value, "canRead", true),
            failed: bool_or(&local_value, "failed", false),
            environments: local_environments,
            rows: local_rows,
        };
        Self {
            saved_preferences,
            has_enabled_inference_server: bool_or(value, "hasEnabledInferenceServer", false),
            has_limits: bool_or(value, "hasLimits", true),
            limits_known: bool_or(value, "limitsKnown", true),
            contract_version: value
                .get("contractVersion")
                .and_then(Value::as_u64)
                .unwrap_or(USAGE_CONTRACT_VERSION),
            window: value
                .get("window")
                .map(UsageWindow::from_json)
                .unwrap_or(UsageWindow {
                    since_day: "2026-12-28".into(),
                    until_day: "2026-12-30".into(),
                    time_zone: "UTC".into(),
                    resolution: "day".into(),
                    since_time: None,
                    until_time: None,
                }),
            environment_statuses: environments,
            selected_environment_ids: None,
            providers,
            daily: parse_periods(value.get("daily"), false),
            hourly: parse_periods(value.get("hourly"), true),
            totals,
            models,
            category_cost: parse_category(&category_value),
            speed_cost: parse_speed(&speed_value),
            duplicate_sources: value
                .get("duplicateSources")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            source_messages: value
                .get("sourceMessages")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            show_chat_gpt_sharing: bool_or(value, "showChatGptSharing", false),
            limits,
            local_compute,
            local_window: if value
                .get("window")
                .and_then(|window| window.get("resolution"))
                .and_then(Value::as_str)
                == Some("hour")
            {
                "24h".into()
            } else {
                "7d".into()
            },
            selected_model_key: None,
            breakdown: "model".into(),
            twelve_hour: true,
            refresh_pending: false,
            limits_pending: false,
            pending_keys: BTreeSet::new(),
            toasts: Vec::new(),
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }

    pub fn preferences(&self) -> UsagePreferences {
        resolve_usage_preferences(
            self.saved_preferences.clone(),
            self.has_enabled_inference_server,
            self.has_limits,
        )
    }

    pub fn metric(&self) -> UsageMetric {
        self.preferences().metric
    }

    pub fn window_days(&self) -> u32 {
        self.preferences().window_days
    }

    pub fn hidden_providers(&self) -> BTreeSet<UsageProvider> {
        self.preferences().hidden_providers
    }

    pub fn selected_environments(&self) -> Vec<&EnvironmentUsageStatus> {
        match &self.selected_environment_ids {
            None => self.environment_statuses.iter().collect(),
            Some(ids) => self
                .environment_statuses
                .iter()
                .filter(|environment| ids.contains(&environment.environment_id))
                .collect(),
        }
    }

    pub fn view_state(&self) -> UsageViewState {
        if self.environment_statuses.is_empty() {
            return UsageViewState::NoEnvironments;
        }
        let selected = self.selected_environments();
        if selected.is_empty() {
            return UsageViewState::NothingSelected;
        }
        if self.metric() == UsageMetric::Limits {
            return UsageViewState::Ready;
        }
        let readable = selected
            .iter()
            .filter(|environment| environment.can_read_diagnostics)
            .count();
        if readable == 0 {
            return if selected
                .iter()
                .all(|environment| environment.error.is_some())
            {
                UsageViewState::Failed
            } else {
                UsageViewState::NoPermission
            };
        }
        let answered = selected
            .iter()
            .filter(|environment| environment.has_summary)
            .count();
        if answered == 0 {
            if selected
                .iter()
                .any(|environment| environment.error.is_some())
            {
                return UsageViewState::Failed;
            }
            return UsageViewState::Loading;
        }
        UsageViewState::Ready
    }

    pub fn can_read_diagnostics(&self) -> bool {
        self.selected_environments()
            .iter()
            .any(|environment| environment.can_read_diagnostics)
    }

    pub fn is_partial(&self) -> bool {
        let selected = self.selected_environments();
        let answered = selected
            .iter()
            .filter(|environment| environment.has_summary)
            .count();
        let reporting = selected
            .iter()
            .filter(|environment| !environment.has_summary && environment.error.is_none())
            .count();
        answered > 0 && reporting > 0
    }

    pub fn active_providers(&self) -> Vec<UsageProvider> {
        let visible: Vec<ProviderTotals> = self
            .providers
            .iter()
            .filter(|entry| !self.hidden_providers().contains(&entry.provider))
            .cloned()
            .collect();
        providers_with_usage(&visible)
    }

    pub fn ranked_providers(&self) -> Vec<ProviderTotals> {
        let metric = if self.metric() == UsageMetric::Tokens {
            UsageMetric::Tokens
        } else {
            UsageMetric::Cost
        };
        let mut entries: Vec<ProviderTotals> = self
            .providers
            .iter()
            .filter(|entry| !self.hidden_providers().contains(&entry.provider))
            .cloned()
            .collect();
        let active = providers_with_usage(&entries);
        let order = rank_providers_by_metric(&active, &entries, metric);
        entries.retain(|entry| order.contains(&entry.provider));
        entries.sort_by_key(|entry| {
            order
                .iter()
                .position(|provider| *provider == entry.provider)
                .unwrap_or(usize::MAX)
        });
        entries
    }

    pub fn provider_totals(&self, provider: UsageProvider) -> Option<&ProviderTotals> {
        self.providers
            .iter()
            .find(|entry| entry.provider == provider)
    }

    pub fn chart_periods(&self) -> Vec<String> {
        if self.window.hourly() {
            self.hourly.iter().map(PeriodTotals::key).collect()
        } else {
            self.daily.iter().map(PeriodTotals::key).collect()
        }
    }

    pub fn chart_columns(&self) -> Vec<UsageChartColumn> {
        let metric = if self.metric() == UsageMetric::Tokens {
            UsageChartMetric::Tokens
        } else {
            UsageChartMetric::Cost
        };
        let totals = if self.window.hourly() {
            &self.hourly
        } else {
            &self.daily
        };
        let by_period: BTreeMap<String, &PeriodTotals> =
            totals.iter().map(|period| (period.key(), period)).collect();
        build_period_columns(&self.chart_periods(), &by_period, metric)
    }

    pub fn breakdown_models(&self) -> Vec<ModelTotals> {
        if self.breakdown == "model" && self.metric() == UsageMetric::Tokens {
            sort_models_by_tokens(&self.models)
        } else {
            self.models.clone()
        }
    }

    pub fn visible_model_range(&self, scroll_top: f32, viewport_height: f32) -> Range<usize> {
        let start = (scroll_top.max(0.0) / ESTIMATED_MODEL_ROW_PX).floor() as usize;
        let visible = ((viewport_height + 2.0 * MODEL_OVERSCAN_PX) / ESTIMATED_MODEL_ROW_PX).ceil()
            as usize
            + 1;
        let start = start.min(self.breakdown_models().len());
        let end = (start + visible).min(self.breakdown_models().len());
        start..end
    }

    pub fn selected_model(&self) -> Option<&ModelTotals> {
        let key = self.selected_model_key.as_ref()?;
        self.models.iter().find(|model| &model.key() == key)
    }

    pub fn local_compute_groups(&self) -> Vec<LocalComputeGroup> {
        let rows: Vec<LocalUsageRow> = self
            .local_compute
            .rows
            .iter()
            .filter(|row| {
                self.selected_environment_ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&row.environment_id))
            })
            .cloned()
            .collect();
        group_local_compute(&rows)
    }

    pub fn provider_status(&self, environment: &EnvironmentUsageStatus) -> String {
        if environment.error.is_some() {
            return copy::UNAVAILABLE.to_owned();
        }
        if environment.has_summary
            && !is_compatible_usage_contract_version(
                environment.contract_version,
                USAGE_CONTRACT_VERSION,
            )
        {
            return copy::UPDATE_REQUIRED.to_owned();
        }
        if !environment.is_connected {
            return copy::CONNECTING.to_owned();
        }
        if !environment.has_summary {
            return copy::SCANNING.to_owned();
        }
        copy::READY.to_owned()
    }

    pub fn environment_filter_label(&self) -> String {
        match &self.selected_environment_ids {
            None => copy::ALL_ENVIRONMENTS.to_owned(),
            Some(ids) if ids.is_empty() => copy::SELECT_ENV_USAGE.to_owned(),
            Some(ids) => {
                let selected: Vec<&EnvironmentUsageStatus> = self
                    .environment_statuses
                    .iter()
                    .filter(|environment| ids.contains(&environment.environment_id))
                    .collect();
                if selected.len() == 1 {
                    selected[0].label.clone()
                } else {
                    format!("{} environments", selected.len())
                }
            }
        }
    }

    pub fn provider_filter_label(&self) -> String {
        let hidden = self.hidden_providers();
        let visible: Vec<UsageProvider> = PROVIDER_ORDER
            .iter()
            .copied()
            .filter(|provider| !hidden.contains(provider))
            .collect();
        if visible.len() == PROVIDER_ORDER.len() {
            copy::ALL_PROVIDERS.to_owned()
        } else if visible.is_empty() {
            copy::NO_PROVIDERS.to_owned()
        } else if visible.len() == 1 {
            visible[0].label().to_owned()
        } else {
            format!("{} providers", visible.len())
        }
    }

    pub fn chart_title(&self) -> &'static str {
        match (self.window.hourly(), self.metric() == UsageMetric::Tokens) {
            (false, false) => copy::DAILY_COST,
            (false, true) => copy::DAILY_PROCESSED_TOKENS,
            (true, false) => copy::HOURLY_COST,
            (true, true) => copy::HOURLY_PROCESSED_TOKENS,
        }
    }

    pub fn chart_accessibility_caption(&self) -> &'static str {
        match (self.window.hourly(), self.metric() == UsageMetric::Tokens) {
            (false, false) => copy::DAILY_COST_BY_PROVIDER,
            (false, true) => copy::DAILY_PROCESSED_TOKENS_BY_PROVIDER,
            (true, false) => copy::HOURLY_COST_BY_PROVIDER,
            (true, true) => copy::HOURLY_PROCESSED_TOKENS_BY_PROVIDER,
        }
    }

    pub fn perform_command(
        &mut self,
        key: &str,
        command: &UsageCommand,
        on_command: &OnUsageCommand,
    ) -> ActionOutcome {
        if self.pending_keys.contains(key) {
            return ActionOutcome::Interrupted;
        }
        self.pending_keys.insert(key.to_owned());
        let outcome = on_command(command);
        match &outcome {
            ActionOutcome::Success => {}
            ActionOutcome::Failure(error) => self.toasts.push(
                ToastData::new(
                    format!("usage-toast-{}", self.toasts.len()),
                    copy::COULD_NOT_REPORT_USAGE,
                )
                .type_(ToastType::Error)
                .description(error.clone()),
            ),
            ActionOutcome::Interrupted => {}
        }
        self.pending_keys.remove(key);
        outcome
    }

    fn save_preferences(
        &mut self,
        next: UsagePreferences,
        on_command: &OnUsageCommand,
    ) -> ActionOutcome {
        let outcome = self.perform_command(
            "preferences",
            &UsageCommand::SetPreferences {
                preferences: next.clone(),
            },
            on_command,
        );
        if outcome == ActionOutcome::Success {
            self.saved_preferences = Some(next);
        }
        outcome
    }

    pub fn select_metric(
        &mut self,
        metric: UsageMetric,
        on_command: &OnUsageCommand,
    ) -> ActionOutcome {
        if metric == self.metric() {
            return ActionOutcome::Interrupted;
        }
        let mut next = self.preferences();
        next.metric = metric;
        self.save_preferences(next, on_command)
    }

    pub fn select_window(&mut self, days: u32, on_command: &OnUsageCommand) -> ActionOutcome {
        if !WINDOW_OPTIONS.contains(&days) || days == self.window_days() {
            return ActionOutcome::Interrupted;
        }
        let mut next = self.preferences();
        next.window_days = days;
        let outcome = self.save_preferences(next, on_command);
        if outcome == ActionOutcome::Success {
            self.window = window_for_days(&self.window, days);
        }
        outcome
    }

    pub fn select_environment(&mut self, environment_id: &str, selected: bool) {
        let mut ids: BTreeSet<String> = match &self.selected_environment_ids {
            None => self
                .environment_statuses
                .iter()
                .map(|environment| environment.environment_id.clone())
                .collect(),
            Some(ids) => ids.clone(),
        };
        if selected {
            ids.insert(environment_id.to_owned());
        } else {
            ids.remove(environment_id);
        }
        self.selected_environment_ids = if ids.len() == self.environment_statuses.len() {
            None
        } else {
            Some(ids)
        };
    }

    pub fn select_all_environments(&mut self, selected: bool) {
        if selected {
            self.selected_environment_ids = None;
        } else {
            self.selected_environment_ids = Some(BTreeSet::new());
        }
    }

    pub fn toggle_provider(
        &mut self,
        provider: UsageProvider,
        visible: bool,
        on_command: &OnUsageCommand,
    ) -> ActionOutcome {
        let mut next = self.preferences();
        if visible {
            next.hidden_providers.remove(&provider);
        } else {
            next.hidden_providers.insert(provider);
        }
        self.save_preferences(next, on_command)
    }

    pub fn set_all_providers(
        &mut self,
        visible: bool,
        on_command: &OnUsageCommand,
    ) -> ActionOutcome {
        let mut next = self.preferences();
        next.hidden_providers = if visible {
            BTreeSet::new()
        } else {
            PROVIDER_ORDER.into_iter().collect()
        };
        self.save_preferences(next, on_command)
    }

    pub fn refresh_usage(&mut self, on_command: &OnUsageCommand) -> ActionOutcome {
        if self.refresh_pending {
            return ActionOutcome::Interrupted;
        }
        if !self.can_read_diagnostics() {
            return ActionOutcome::Interrupted;
        }
        self.refresh_pending = true;
        let outcome = self.perform_command(
            "refresh-usage",
            &UsageCommand::RefreshUsage {
                window: self.window.clone(),
            },
            on_command,
        );
        self.refresh_pending = false;
        outcome
    }

    pub fn refresh_limits(&mut self, on_command: &OnUsageCommand) -> ActionOutcome {
        if self.limits_pending {
            return ActionOutcome::Interrupted;
        }
        self.limits_pending = true;
        let outcome =
            self.perform_command("refresh-limits", &UsageCommand::RefreshLimits, on_command);
        self.limits_pending = false;
        outcome
    }

    pub fn select_local_window(&mut self, window: &str) {
        if window == "24h" || window == "7d" {
            self.local_window = window.to_owned();
        }
    }

    pub fn set_breakdown(&mut self, breakdown: &str) {
        if breakdown == "model" || breakdown == "time" {
            self.breakdown = breakdown.to_owned();
        }
    }

    pub fn select_model(&mut self, key: Option<String>) {
        self.selected_model_key = key;
    }
}

fn window_for_days(current: &UsageWindow, days: u32) -> UsageWindow {
    let mut next = current.clone();
    if days == 1 {
        next.resolution = "hour".into();
        next.since_time = current
            .since_time
            .clone()
            .or_else(|| Some("2026-12-29T12:00:00.000Z".into()));
        next.until_time = current
            .until_time
            .clone()
            .or_else(|| Some("2026-12-30T12:00:00.000Z".into()));
    } else {
        next.resolution = "day".into();
        next.since_time = None;
        next.until_time = None;
    }
    next
}

impl UsageModel {
    /// The dates the numbers are of: `{start} to {end}`, with the hours for the past day.
    pub fn window_text(&self, twelve_hour: bool) -> String {
        let window = &self.window;
        let at = |instant: &str| {
            let zone = Some(window.time_zone.as_str());
            let hour12 = Some(twelve_hour);
            ortres_shared::usage_format::format_date_time_short(instant, zone, hour12, None)
                .unwrap_or_else(|_| instant.to_owned())
        };
        let (start, end) = match (&window.since_time, &window.until_time) {
            (Some(since), Some(until)) if window.hourly() => (at(since), at(until)),
            _ => (
                format_day_short(&window.since_day),
                format_day_short(&window.until_day),
            ),
        };
        format!("{start} to {end}")
    }
}

pub fn is_compatible_usage_contract_version(version: u64, current: u64) -> bool {
    (USAGE_MERGE_COMPATIBLE_SINCE..=current).contains(&version)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UsageChartMetric {
    Tokens,
    Cost,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChartBand {
    pub provider: UsageProvider,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct UsageChartColumn {
    pub bands: Vec<ChartBand>,
    pub total: f64,
}

pub fn build_period_columns(
    periods: &[String],
    by_period: &BTreeMap<String, &PeriodTotals>,
    metric: UsageChartMetric,
) -> Vec<UsageChartColumn> {
    periods
        .iter()
        .map(|period| {
            let entry = by_period.get(period).copied();
            let bands: Vec<ChartBand> = PROVIDER_ORDER
                .iter()
                .map(|provider| {
                    let value = entry
                        .and_then(|totals| totals.by_provider.get(provider))
                        .map(|totals| match metric {
                            UsageChartMetric::Tokens => totals.total_tokens,
                            UsageChartMetric::Cost => {
                                totals.cost_usd + totals.estimated_cost_usd.unwrap_or(0.0)
                            }
                        })
                        .unwrap_or(0.0);
                    ChartBand {
                        provider: *provider,
                        value,
                    }
                })
                .collect();
            let total = bands.iter().map(|band| band.value).sum();
            UsageChartColumn { bands, total }
        })
        .collect()
}

pub fn nice_scale(peak: f64, count: usize) -> (f64, Vec<f64>) {
    if peak <= 0.0 {
        return (0.0, vec![0.0]);
    }
    let raw_step = peak / count as f64;
    let magnitude = 10_f64.powf(raw_step.log10().floor());
    let normalized = raw_step / magnitude;
    let step = (if normalized > 5.0 {
        10.0
    } else if normalized > 2.0 {
        5.0
    } else if normalized > 1.0 {
        2.0
    } else {
        1.0
    }) * magnitude;
    let max = (peak / step).ceil() * step;
    let mut ticks = Vec::new();
    let mut value = 0.0;
    while value <= max + step * 1e-6 {
        ticks.push(value);
        value += step;
    }
    (max, ticks)
}

pub fn chart_peak(columns: &[UsageChartColumn]) -> f64 {
    columns.iter().fold(0.0, |peak, column| {
        column
            .bands
            .iter()
            .fold(peak, |inner, band| inner.max(band.value))
    })
}

pub fn providers_with_usage(totals: &[ProviderTotals]) -> Vec<UsageProvider> {
    let active: BTreeSet<UsageProvider> = totals
        .iter()
        .filter(|entry| entry.total_tokens > 0.0 || entry.cost_usd > 0.0)
        .map(|entry| entry.provider)
        .collect();
    PROVIDER_ORDER
        .iter()
        .copied()
        .filter(|provider| active.contains(provider))
        .collect()
}

pub fn rank_providers_by_metric(
    providers: &[UsageProvider],
    totals: &[ProviderTotals],
    metric: UsageMetric,
) -> Vec<UsageProvider> {
    let value = |provider: UsageProvider| {
        totals
            .iter()
            .find(|entry| entry.provider == provider)
            .map(|entry| {
                if metric == UsageMetric::Tokens {
                    entry.total_tokens
                } else {
                    entry.cost_usd
                }
            })
            .unwrap_or(0.0)
    };
    let mut ranked = providers.to_vec();
    ranked.sort_by(|left, right| value(*right).total_cmp(&value(*left)));
    ranked
}

pub fn sort_models_by_tokens(models: &[ModelTotals]) -> Vec<ModelTotals> {
    let mut sorted = models.to_vec();
    sorted.sort_by(|left, right| {
        right
            .total_tokens
            .total_cmp(&left.total_tokens)
            .then_with(|| right.cost_usd.total_cmp(&left.cost_usd))
    });
    sorted
}

pub fn model_share(model: &ModelTotals, metric: UsageMetric) -> Option<f64> {
    if metric == UsageMetric::Tokens {
        Some(model.token_share)
    } else if model.is_cost_unknown {
        None
    } else {
        Some(model.cost_share)
    }
}

pub fn cache_hit_rate(model: &ModelTotals) -> Option<f64> {
    let input =
        model.uncached_input_tokens + model.cached_input_tokens + model.cache_creation_tokens;
    (input > 0.0).then_some(model.cached_input_tokens / input)
}

pub fn cost_per_million_tokens(model: &ModelTotals) -> Option<f64> {
    let priced = model.total_tokens - model.unpriced_tokens;
    if priced <= 0.0 || model.is_cost_unknown {
        None
    } else {
        Some(model.cost_usd / priced * 1_000_000.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShareSegment {
    pub label: &'static str,
    pub value: f64,
}

pub fn cost_type_segments(cost: CategoryCost) -> Vec<ShareSegment> {
    vec![
        ShareSegment {
            label: copy::INPUT,
            value: cost.input,
        },
        ShareSegment {
            label: copy::CACHE_READ,
            value: cost.cache_read,
        },
        ShareSegment {
            label: copy::CACHE_WRITE,
            value: cost.cache_write,
        },
        ShareSegment {
            label: copy::OUTPUT,
            value: cost.output,
        },
        ShareSegment {
            label: copy::OTHER,
            value: if cost.unsplit >= 0.005 {
                cost.unsplit
            } else {
                0.0
            },
        },
    ]
}

pub fn token_type_segments(model: &ModelTotals) -> Vec<ShareSegment> {
    vec![
        ShareSegment {
            label: copy::INPUT,
            value: model.uncached_input_tokens,
        },
        ShareSegment {
            label: copy::CACHE_READ,
            value: model.cached_input_tokens,
        },
        ShareSegment {
            label: copy::CACHE_WRITE,
            value: model.cache_creation_tokens,
        },
        ShareSegment {
            label: copy::OUTPUT,
            value: model.output_tokens,
        },
    ]
}

pub fn speed_cost_segments(cost: SpeedCost) -> Vec<ShareSegment> {
    vec![
        ShareSegment {
            label: copy::STANDARD,
            value: cost.standard,
        },
        ShareSegment {
            label: copy::FAST,
            value: cost.fast,
        },
        ShareSegment {
            label: copy::ULTRAFAST,
            value: cost.ultrafast,
        },
    ]
}

pub fn format_count(value: f64) -> String {
    group_integer((value + 0.5).floor() as i64)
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

/// The web's `formatUsd`: thousands separated, and the sign before the dollar.
pub fn format_usd(value: f64) -> String {
    let text = format!("{:.2}", value.abs());
    let (whole, cents) = text.split_once('.').unwrap_or((&text, "00"));
    let sign = if value < 0.0 { "-" } else { "" };
    let whole = group_integer(whole.parse().unwrap_or_default());
    format!("{sign}${whole}.{cents}")
}

pub fn format_usage_cost(cost_usd: f64, estimated_cost_usd: Option<f64>) -> String {
    let estimated = estimated_cost_usd.unwrap_or(0.0);
    if estimated <= 0.0 {
        return format_usd(cost_usd);
    }
    let estimate = format_usd(estimated);
    if cost_usd <= 0.0 {
        return format!("~{estimate}");
    }
    format!("{} + ~{estimate}", format_usd(cost_usd))
}

fn trimmed_number(value: f64) -> String {
    let absolute = value.abs();
    let digits = if absolute >= 100.0 {
        0
    } else if absolute >= 10.0 {
        1
    } else {
        2
    };
    let formatted = format!("{value:.digits$}");
    // Only a whole number loses its zeros: 1.50K stays, as on the web.
    match formatted.split_once('.') {
        Some((whole, rest)) if rest.bytes().all(|digit| digit == b'0') => whole.to_owned(),
        _ => formatted,
    }
}

pub fn format_tokens(value: f64) -> String {
    if (value + 0.5).floor().abs() < 1e3 {
        return format_count(value);
    }
    let suffixes = ["K", "M", "B", "T"];
    let mut scaled = value / 1e3;
    let mut unit = 0usize;
    while trimmed_number(scaled)
        .parse::<f64>()
        .map(|rounded| rounded.abs())
        .unwrap_or(0.0)
        >= 1e3
        && unit < suffixes.len() - 1
    {
        scaled /= 1e3;
        unit += 1;
    }
    format!("{}{}", trimmed_number(scaled), suffixes[unit])
}

pub fn format_percent(share: f64, digits: usize) -> String {
    let percent = share * 100.0;
    let smallest = 10_f64.powi(-(digits as i32));
    if percent > 0.0 && percent < smallest {
        return format!("<{smallest:.digits$}%");
    }
    format!("{percent:.digits$}%")
}

pub fn format_day_short(day: &str) -> String {
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = day.split('-').collect();
    if parts.len() < 3 {
        return day.to_owned();
    }
    let (Ok(_year), Ok(month), Ok(day_of_month)) = (
        parts[0].parse::<i64>(),
        parts[1].parse::<i64>(),
        parts[2].parse::<i64>(),
    ) else {
        return day.to_owned();
    };
    let name = months
        .get(usize::try_from(month - 1).unwrap_or(usize::MAX))
        .copied()
        .unwrap_or("");
    format!("{name} {day_of_month}")
}

/// The hour that starts at `hour_start` as a clock in `time_zone` shows it.
pub fn format_hour_short(hour_start: &str, time_zone: &str, twelve_hour: bool) -> String {
    let hour12 = Some(twelve_hour);
    ortres_shared::usage_format::format_hour_short(hour_start, Some(time_zone), hour12, None)
        .unwrap_or_else(|_| hour_start.to_owned())
}

pub fn format_measured_seconds(ms: Option<f64>) -> String {
    let Some(ms) = ms else {
        return MISSING_MEASUREMENT.to_owned();
    };
    let seconds = ms / 1000.0;
    let digits = if seconds < 0.1 {
        2
    } else if seconds < 10.0 {
        1
    } else {
        0
    };
    format!("{seconds:.digits$} s")
}

pub fn format_tokens_per_second(rate: Option<f64>) -> String {
    match rate {
        None => MISSING_MEASUREMENT.to_owned(),
        // Rust rounds a half to even; the web's `toFixed` rounds it up.
        Some(rate) if rate >= 10.0 => format!("{:.0} tok/s", rate.round()),
        Some(rate) => format!("{rate:.1} tok/s"),
    }
}

pub fn format_cached_share(share: Option<f64>) -> String {
    share
        .map(|share| format_percent(share, 0))
        .unwrap_or_else(|| MISSING_MEASUREMENT.to_owned())
}

pub fn format_local_compute_distribution(distribution: Distribution, rate: bool) -> String {
    if distribution.n == 0 {
        return MISSING_MEASUREMENT.to_owned();
    }
    if rate {
        format_tokens_per_second(distribution.p50)
    } else {
        format!(
            "{} / {}",
            format_measured_seconds(distribution.p50),
            format_measured_seconds(distribution.p95)
        )
    }
}

pub fn sum_local_compute(rows: &[LocalUsageRow]) -> LocalComputeTotals {
    rows.iter()
        .fold(LocalComputeTotals::default(), |mut totals, row| {
            totals.requests += row.requests;
            totals.failed += row.failed;
            totals.prompt_tokens += row.prompt_tokens;
            totals.cached_prompt_tokens += row.cached_prompt_tokens;
            totals.prompt_tokens_with_cache_data += row.prompt_tokens_with_cache_data;
            totals.completion_tokens += row.completion_tokens;
            totals
        })
}

pub fn local_compute_cached_share(totals: &LocalComputeTotals) -> Option<f64> {
    (totals.prompt_tokens_with_cache_data > 0.0)
        .then(|| (totals.cached_prompt_tokens / totals.prompt_tokens_with_cache_data).min(1.0))
}

pub fn group_local_compute(rows: &[LocalUsageRow]) -> Vec<LocalComputeGroup> {
    let mut groups: Vec<LocalComputeGroup> = Vec::new();
    for row in rows {
        if let Some(group) = groups
            .iter_mut()
            .find(|group| group.key == format!("{}:{}", row.server_id, row.model))
        {
            group.rows.push(row.clone());
        } else {
            groups.push(LocalComputeGroup {
                key: format!("{}:{}", row.server_id, row.model),
                server_name: row.server_name.clone(),
                model: row.model.clone(),
                totals: LocalComputeTotals::default(),
                rows: vec![row.clone()],
            });
        }
    }
    for group in &mut groups {
        group.rows.sort_by_key(|row| row.purpose.rank());
        group.totals = sum_local_compute(&group.rows);
    }
    groups.sort_by(|left, right| {
        right
            .totals
            .requests
            .cmp(&left.totals.requests)
            .then_with(|| left.server_name.cmp(&right.server_name))
            .then_with(|| left.model.cmp(&right.model))
    });
    groups
}

pub const SCREEN_ID: &str = "U1";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    shell.kept_view("usage", window, cx, |_, cx| UsageScreen::connected(cx))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
