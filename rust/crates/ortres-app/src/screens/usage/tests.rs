use std::collections::{BTreeMap, BTreeSet};
use std::future::Future as _;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::{Value, json};

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn recording() -> (
    OnUsageCommand,
    Arc<Mutex<Vec<UsageCommand>>>,
    Arc<AtomicUsize>,
) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let count = Arc::new(AtomicUsize::new(0));
    let count_clone = Arc::clone(&count);
    let on_command: OnUsageCommand = Arc::new(move |command| {
        count_clone.fetch_add(1, Ordering::SeqCst);
        seen_clone.lock().unwrap().push(command.clone());
        ActionOutcome::Success
    });
    (on_command, seen, count)
}

fn cost_model() -> UsageModel {
    let mut model = UsageModel::recorded();
    let (on_command, _, _) = recording();
    assert_eq!(
        model.select_metric(UsageMetric::Cost, &on_command),
        ActionOutcome::Success
    );
    model
}

#[test]
fn recorded_usage_loads_from_fixture() {
    let model = UsageModel::recorded();
    assert_eq!(model.environment_statuses.len(), 3);
    assert_eq!(model.providers.len(), 2);
    assert_eq!(model.daily.len(), 3);
    assert_eq!(model.hourly.len(), 2);
    assert_eq!(model.models.len(), 3);
    assert_eq!(model.limits.len(), 1);
    assert_eq!(model.view_state(), UsageViewState::Ready);
    assert_eq!(model.environment_filter_label(), copy::ALL_ENVIRONMENTS);
    assert_eq!(model.provider_filter_label(), copy::ALL_PROVIDERS);
    assert_eq!(model.metric(), UsageMetric::Limits);
    assert_eq!(model.window_days(), 30);
    assert_eq!(model.chart_title(), copy::DAILY_COST);
    assert_eq!(
        model.provider_status(&model.environment_statuses[0]),
        copy::READY
    );
    assert_eq!(
        model.provider_status(&model.environment_statuses[2]),
        copy::UNAVAILABLE
    );
    assert!(!model.is_partial(), "no machine is still loading");
}

#[test]
fn preferences_follow_the_web_defaults() {
    let saved = UsagePreferences {
        metric: UsageMetric::Cost,
        window_days: 7,
        hidden_providers: BTreeSet::new(),
    };
    assert_eq!(
        resolve_usage_preferences(Some(saved.clone()), true, true),
        saved
    );
    let local = resolve_usage_preferences(None, true, true);
    assert_eq!(local.metric, UsageMetric::Tokens);
    assert_eq!(local.window_days, 30);
    let limits = resolve_usage_preferences(None, false, true);
    assert_eq!(limits.metric, UsageMetric::Limits);
    let cost = resolve_usage_preferences(None, false, false);
    assert_eq!(cost.metric, UsageMetric::Cost);
    assert!(is_compatible_usage_contract_version(4, 6));
    assert!(!is_compatible_usage_contract_version(3, 6));
    assert!(!is_compatible_usage_contract_version(7, 6));
}

#[test]
fn providers_and_ranking_match_the_web_rules() {
    let model = cost_model();
    assert_eq!(
        providers_with_usage(&model.providers),
        vec![UsageProvider::Codex, UsageProvider::Claude]
    );
    let mut inactive = model.providers.clone();
    inactive.push(ProviderTotals {
        provider: UsageProvider::Grok,
        total_tokens: 0.0,
        cost_usd: 0.0,
        estimated_cost_usd: None,
        token_share: 0.0,
        cost_share: 0.0,
        sessions: 0,
    });
    assert_eq!(
        providers_with_usage(&inactive),
        vec![UsageProvider::Codex, UsageProvider::Claude]
    );
    assert_eq!(
        rank_providers_by_metric(
            &[UsageProvider::Codex, UsageProvider::Claude],
            &model.providers,
            UsageMetric::Tokens
        ),
        vec![UsageProvider::Codex, UsageProvider::Claude]
    );
    assert_eq!(
        rank_providers_by_metric(
            &[UsageProvider::Claude, UsageProvider::Codex],
            &model.providers,
            UsageMetric::Cost
        ),
        vec![UsageProvider::Codex, UsageProvider::Claude]
    );
    let ranked = model.ranked_providers();
    assert_eq!(ranked[0].provider, UsageProvider::Codex);
    assert_eq!(ranked[1].provider, UsageProvider::Claude);
    assert_eq!(UsageProvider::parse("claude"), Some(UsageProvider::Claude));
    assert_eq!(UsageProvider::parse("unknown"), None);
    assert_eq!(UsageProvider::Kilo.label(), "Kilo Code");
}

#[test]
fn chart_columns_and_scales_follow_the_web_math() {
    let model = cost_model();
    let periods = model.chart_periods();
    assert_eq!(periods, vec!["2026-12-28", "2026-12-29", "2026-12-30"]);
    let by_period: BTreeMap<String, &PeriodTotals> = model
        .daily
        .iter()
        .map(|period| (period.key(), period))
        .collect();
    let columns = build_period_columns(&periods, &by_period, UsageChartMetric::Cost);
    assert_eq!(columns.len(), 3);
    assert!((columns[0].total - 6.5).abs() < 1e-9);
    assert_eq!(
        columns[0]
            .bands
            .iter()
            .find(|band| band.provider == UsageProvider::Codex)
            .unwrap()
            .value,
        4.5
    );
    assert_eq!(columns[0].bands.len(), PROVIDER_ORDER.len());
    let tokens = build_period_columns(&periods, &by_period, UsageChartMetric::Tokens);
    assert!((tokens[0].total - 500_000.0).abs() < 1e-9);
    let (max, ticks) = nice_scale(6.5, 4);
    assert!((max - 8.0).abs() < 1e-9);
    assert_eq!(ticks, vec![0.0, 2.0, 4.0, 6.0, 8.0]);
    let (zero, zero_ticks) = nice_scale(0.0, 4);
    assert_eq!(zero, 0.0);
    assert_eq!(zero_ticks, vec![0.0]);
    assert_eq!(chart_peak(&columns), 6.75);
    assert_eq!(model.chart_columns().len(), 3);
    assert_eq!(
        model.chart_accessibility_caption(),
        copy::DAILY_COST_BY_PROVIDER
    );
    assert_eq!(window_label(1), "Past 24h");
    assert_eq!(window_label(90), "90 days");
}

#[test]
fn model_breakdown_rules_match_the_web_helpers() {
    let model = cost_model();
    let sorted = sort_models_by_tokens(&model.models);
    assert_eq!(sorted[0].model, "gpt-6-luna");
    assert_eq!(sorted[1].model, "claude-haiku-5-5");
    assert_eq!(sorted[2].model, "gpt-6-astra");
    let luna = &model.models[0];
    assert!((cache_hit_rate(luna).unwrap() - 300_000.0 / 550_000.0).abs() < 1e-9);
    assert_eq!(cost_per_million_tokens(luna), Some(10.0));
    let unpriced = &model.models[2];
    assert_eq!(
        cost_per_million_tokens(unpriced),
        Some(5.0 / 450_000.0 * 1_000_000.0)
    );
    let mut unknown = luna.clone();
    unknown.is_cost_unknown = true;
    assert_eq!(model_share(&unknown, UsageMetric::Cost), None);
    assert_eq!(model_share(&unknown, UsageMetric::Tokens), Some(0.45));
    assert_eq!(cost_per_million_tokens(&unknown), None);
    let zero_input = ModelTotals {
        uncached_input_tokens: 0.0,
        cached_input_tokens: 0.0,
        cache_creation_tokens: 0.0,
        ..luna.clone()
    };
    assert_eq!(cache_hit_rate(&zero_input), None);
    let categories = cost_type_segments(model.category_cost);
    assert_eq!(categories.len(), 5);
    assert_eq!(categories[0].label, "Input");
    assert_eq!(categories[4].value, 0.0);
    let mut with_other = model.category_cost;
    with_other.unsplit = 0.004;
    assert_eq!(cost_type_segments(with_other)[4].value, 0.0);
    with_other.unsplit = 0.005;
    assert_eq!(cost_type_segments(with_other)[4].value, 0.005);
    assert_eq!(token_type_segments(luna)[1].value, 300_000.0);
    assert_eq!(speed_cost_segments(model.speed_cost)[2].label, "Ultrafast");
}

#[test]
fn formatting_matches_the_rust_usage_format() {
    assert_eq!(format_count(1_234.6), "1,235");
    assert_eq!(format_count(0.0), "0");
    assert_eq!(format_usd(1.5), "$1.50");
    assert_eq!(format_usd(1_234_567.891), "$1,234,567.89");
    assert_eq!(format_usd(999.999), "$1,000.00");
    assert_eq!(format_usd(-1_200.0), "-$1,200.00");
    assert_eq!(format_usage_cost(0.0, Some(1.5)), "~$1.50");
    assert_eq!(format_usage_cost(2.0, Some(1.5)), "$2.00 + ~$1.50");
    assert_eq!(format_usage_cost(2.0, None), "$2.00");
    assert_eq!(format_tokens(999.0), "999");
    assert_eq!(format_tokens(1_250.0), "1.25K");
    assert_eq!(format_tokens(1_500.0), "1.50K");
    assert_eq!(format_tokens(120_000.0), "120K");
    assert_eq!(format_tokens(2_000_000.0), "2M");
    assert_eq!(format_percent(0.1234, 1), "12.3%");
    assert_eq!(format_percent(0.00001, 1), "<0.1%");
    assert_eq!(format_day_short("2026-12-30"), "Dec 30");
    let hour = "2026-12-30T14:00:00.000Z";
    assert_eq!(format_hour_short(hour, "UTC", true), "2 PM");
    assert_eq!(format_hour_short(hour, "UTC", false), "14:00");
    assert_eq!(format_measured_seconds(Some(320.0)), "0.3 s");
    assert_eq!(format_measured_seconds(Some(1_200.0)), "1.2 s");
    assert_eq!(format_measured_seconds(None), MISSING_MEASUREMENT);
    assert_eq!(format_tokens_per_second(Some(38.5)), "39 tok/s");
    assert_eq!(format_cached_share(Some(0.75)), "75%");
    assert_eq!(format_cached_share(None), MISSING_MEASUREMENT);
}

#[test]
fn local_compute_grouping_and_distribution_rules() {
    let model = cost_model();
    let groups = model.local_compute_groups();
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group.server_name, "Home GPU");
    assert_eq!(group.rows.len(), 2);
    assert_eq!(group.rows[0].purpose, InferencePurpose::Interactive);
    assert_eq!(group.rows[1].purpose, InferencePurpose::Scheduled);
    assert_eq!(group.totals.requests, 50);
    assert_eq!(group.totals.failed, 1);
    assert_eq!(group.totals.prompt_tokens, 140_000.0);
    assert_eq!(group.totals.completion_tokens, 51_000.0);
    assert_eq!(
        local_compute_cached_share(&group.totals),
        Some(90_000.0 / 140_000.0)
    );
    assert_eq!(
        local_compute_cached_share(&LocalComputeTotals::default()),
        None
    );
    assert_eq!(
        format_cached_share(local_compute_cached_share(&group.totals)),
        "64%"
    );
    assert_eq!(
        format_local_compute_distribution(group.rows[0].ttft_ms, false),
        "0.3 s / 0.7 s"
    );
    assert_eq!(
        format_local_compute_distribution(group.rows[0].decode_tokens_per_second, true),
        "39 tok/s"
    );
    assert_eq!(
        format_local_compute_distribution(Distribution::default(), false),
        MISSING_MEASUREMENT
    );
    assert_eq!(sum_local_compute(&[]), LocalComputeTotals::default());
    assert!(group_local_compute(&[]).is_empty());
}

#[test]
fn commands_are_central_and_update_only_on_success() {
    let mut model = UsageModel::recorded();
    let (on_command, seen, count) = recording();
    assert_eq!(
        model.select_metric(UsageMetric::Tokens, &on_command),
        ActionOutcome::Success
    );
    assert_eq!(model.metric(), UsageMetric::Tokens);
    match seen.lock().unwrap().last().unwrap() {
        UsageCommand::SetPreferences { preferences } => {
            assert_eq!(preferences.metric, UsageMetric::Tokens);
        }
        other => panic!("unexpected command: {other:?}"),
    }
    assert_eq!(
        model.select_metric(UsageMetric::Tokens, &on_command),
        ActionOutcome::Interrupted
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);

    assert_eq!(model.select_window(7, &on_command), ActionOutcome::Success);
    assert_eq!(model.window_days(), 7);
    assert_eq!(model.window.resolution, "day");
    assert_eq!(model.select_window(1, &on_command), ActionOutcome::Success);
    assert_eq!(model.window.resolution, "hour");
    assert!(model.window.since_time.is_some());
    assert_eq!(
        model.select_window(5, &on_command),
        ActionOutcome::Interrupted
    );

    assert_eq!(
        model.toggle_provider(UsageProvider::Claude, false, &on_command),
        ActionOutcome::Success
    );
    assert!(model.hidden_providers().contains(&UsageProvider::Claude));
    assert_eq!(model.provider_filter_label(), "9 providers");
    assert_eq!(
        model.set_all_providers(true, &on_command),
        ActionOutcome::Success
    );
    assert!(model.hidden_providers().is_empty());
    assert_eq!(model.provider_filter_label(), copy::ALL_PROVIDERS);

    assert_eq!(model.refresh_usage(&on_command), ActionOutcome::Success);
    assert_eq!(model.refresh_limits(&on_command), ActionOutcome::Success);
    assert_eq!(model.toasts.len(), 0);

    let failure: OnUsageCommand = Arc::new(|_| ActionOutcome::Failure("offline".into()));
    assert_eq!(
        model.select_metric(UsageMetric::Cost, &failure),
        ActionOutcome::Failure("offline".into())
    );
    assert_eq!(model.metric(), UsageMetric::Tokens);
    assert_eq!(model.toasts.len(), 1);
    assert_eq!(model.toasts[0].description.as_deref(), Some("offline"));
    assert!(model.pending_keys.is_empty());

    model.pending_keys.insert("preferences".into());
    assert_eq!(
        model.select_metric(UsageMetric::Cost, &on_command),
        ActionOutcome::Interrupted
    );
    model.pending_keys.clear();

    let mut blocked = UsageModel::recorded();
    blocked.selected_environment_ids = Some(BTreeSet::new());
    assert_eq!(
        blocked.refresh_usage(&on_command),
        ActionOutcome::Interrupted
    );
}

#[test]
fn environment_selection_and_filters_match_the_web() {
    let mut model = cost_model();
    model.select_environment("env-office", false);
    assert_eq!(model.selected_environments().len(), 2);
    assert_eq!(model.environment_filter_label(), "2 environments");
    assert_eq!(model.view_state(), UsageViewState::Ready);
    model.select_environment("env-local", false);
    model.select_environment("env-lab", false);
    assert!(model.selected_environments().is_empty());
    assert_eq!(model.view_state(), UsageViewState::NothingSelected);
    assert_eq!(model.environment_filter_label(), copy::SELECT_ENV_USAGE);
    model.select_all_environments(true);
    assert_eq!(model.selected_environments().len(), 3);
    assert_eq!(model.view_state(), UsageViewState::Ready);
    model.select_all_environments(false);
    model.select_environment("env-local", true);
    assert_eq!(model.selected_environments().len(), 1);
    assert_eq!(model.environment_filter_label(), "Studio machine");
    model.select_local_window("24h");
    assert_eq!(model.local_window, "24h");
    model.select_local_window("invalid");
    assert_eq!(model.local_window, "24h");
    model.set_breakdown("time");
    assert_eq!(model.breakdown, "time");
    model.set_breakdown("invalid");
    assert_eq!(model.breakdown, "time");
    model.select_model(Some("codex:gpt-6-luna".into()));
    assert_eq!(model.selected_model().unwrap().model, "gpt-6-luna");
    model.select_model(None);
    assert!(model.selected_model().is_none());
}

#[test]
fn every_state_has_its_view() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let state = |patch: Value| {
        let mut fixture = value.clone();
        for (key, patch_value) in patch.as_object().unwrap() {
            fixture[key] = patch_value.clone();
        }
        let mut model = UsageModel::from_fixture(&fixture);
        let (on_command, _, _) = recording();
        model.select_metric(UsageMetric::Cost, &on_command);
        model.view_state()
    };
    assert_eq!(
        state(json!({ "environments": [] })),
        UsageViewState::NoEnvironments
    );
    assert_eq!(
        state(json!({ "environments": [{
            "environmentId": "env-local", "label": "Studio machine",
            "canReadDiagnostics": true, "isConnected": true, "isPending": true,
            "error": null, "summary": null
        }] })),
        UsageViewState::Loading
    );
    assert_eq!(
        state(json!({ "environments": [{
            "environmentId": "env-local", "label": "Studio machine",
            "canReadDiagnostics": false, "isConnected": true, "isPending": false,
            "error": null, "summary": null
        }] })),
        UsageViewState::NoPermission
    );
    assert_eq!(
        state(json!({ "environments": [{
            "environmentId": "env-local", "label": "Studio machine",
            "canReadDiagnostics": true, "isConnected": false, "isPending": false,
            "error": "The connection closed.", "summary": null
        }] })),
        UsageViewState::Failed
    );
}

#[test]
fn long_model_lists_only_draw_near_the_viewport() {
    let mut value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let models: Vec<Value> = (0..5000)
        .map(|index| {
            json!({
                "provider": "codex",
                "model": format!("model-{index}"),
                "totalTokens": 10,
                "costUsd": 1,
                "tokenShare": 0.0001,
                "costShare": 0.0001
            })
        })
        .collect();
    value["models"] = json!(models);
    let model = UsageModel::from_fixture(&value);
    assert_eq!(model.breakdown_models().len(), 5000);
    let visible = model.visible_model_range(0.0, 720.0);
    let expected = ((720.0 + 2.0 * MODEL_OVERSCAN_PX) / ESTIMATED_MODEL_ROW_PX).ceil() as usize + 1;
    assert!(visible.len() <= expected);
    assert_eq!(visible.start, 0);
    let middle = model.visible_model_range(20_000.0, 720.0);
    assert!(middle.start > 0 && middle.end <= 5000 && middle.len() <= expected);
    let mut screen = UsageScreen::new(
        Theme::light(),
        model,
        Arc::new(|_| ActionOutcome::Interrupted),
    );
    screen.scroll_by(120.0);
    assert_eq!(screen.scroll_top, 120.0);
    screen.scroll_to(-10.0);
    assert_eq!(screen.scroll_top, 0.0);
}

#[test]
fn fixture_has_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\",
        "sk-",
        "ghp_",
        "Bearer ",
        "lin_api_",
        "~/.ortres",
    ] {
        assert!(!fixture.contains(forbidden), "fixture mentions {forbidden}");
    }
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/usage/UsagePage.tsx",
        "apps/web/src/components/usage/UsageProviderChart.tsx",
        "apps/web/src/components/usage/UsageLocalCompute.tsx",
        "apps/web/src/components/usage/UsageLimits.tsx",
        "apps/web/src/components/usage/UsageModelDialog.tsx",
        "apps/web/src/components/usage/usageShortcuts.ts",
        "apps/web/src/components/usage/usageBreakdown.ts",
        "apps/web/src/components/usage/usageProviders.ts",
        "packages/client-runtime/src/state/inferencePresentation.ts",
        "packages/shared/src/usageFormatCopy.ts",
        "apps/web/src/state/usage.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::USAGE,
        copy::USAGE_BREADCRUMB,
        copy::USAGE_PERIOD,
        copy::USAGE_METRIC,
        copy::REFRESH_USAGE,
        copy::REFRESH_LIMITS,
        copy::REFRESHING,
        copy::SCANNING,
        copy::CONNECTING,
        copy::READY,
        copy::UNAVAILABLE,
        copy::UPDATE_REQUIRED,
        copy::SOME_ENVIRONMENTS_FAILED,
        copy::COULD_NOT_REPORT_USAGE,
        copy::NO_ENVIRONMENTS_CONNECTED,
        copy::TOTALS_PARTIAL,
        copy::COVERAGE_DUPLICATES,
        copy::ENVIRONMENT_ERROR,
        copy::ALL_ENVIRONMENTS,
        copy::ALL_PROVIDERS,
        copy::NO_PROVIDERS,
        copy::MODEL_PRICES,
        copy::CONNECT_ENV_LIMITS,
        copy::CONNECT_ENV_USAGE,
        copy::SELECT_ENV_LIMITS,
        copy::SELECT_ENV_USAGE,
        copy::COST,
        copy::TOKENS,
        copy::LIMITS,
        copy::PAST_24H,
        copy::SEVEN_DAYS,
        copy::THIRTY_DAYS,
        copy::NINETY_DAYS,
        copy::DAILY_COST,
        copy::DAILY_PROCESSED_TOKENS,
        copy::HOURLY_COST,
        copy::HOURLY_PROCESSED_TOKENS,
        copy::DAILY_COST_BY_PROVIDER,
        copy::DAILY_PROCESSED_TOKENS_BY_PROVIDER,
        copy::HOURLY_COST_BY_PROVIDER,
        copy::HOURLY_PROCESSED_TOKENS_BY_PROVIDER,
        copy::DAY,
        copy::HOUR,
        copy::API_ESTIMATE,
        copy::UNPRICED_USAGE_DETAILS,
        copy::CHATGPT_SHARED_USAGE,
        copy::SESSIONS_ONE,
        copy::SESSIONS_OTHER,
        copy::SHARE_OF_COST,
        copy::SHARE_OF_TOKENS,
        copy::TOTALS,
        copy::PROCESSED_TOKENS,
        copy::CACHED_INPUT,
        copy::UNCACHED_INPUT,
        copy::OUTPUT,
        copy::CACHE_SAVINGS,
        copy::TOKENS_BY_TYPE,
        copy::COST_BY_TYPE,
        copy::COST_BY_SPEED,
        copy::INPUT,
        copy::CACHE_READ,
        copy::CACHE_WRITE,
        copy::OTHER,
        copy::STANDARD,
        copy::FAST,
        copy::ULTRAFAST,
        copy::BREAKDOWN,
        copy::MODEL,
        copy::USAGE_BREAKDOWN,
        copy::USAGE_BREAKDOWN_BY_TIME,
        copy::SHARE,
        copy::NO_ACTIVITY,
        copy::TOTAL,
        copy::ESTIMATED_API_SPEND,
        copy::LOCAL,
        copy::UNPRICED,
        copy::CACHE_HIT,
        copy::PER_MILLION_TOKENS,
        copy::SHARE_OF_COST_DIALOG,
        copy::TOKENS_UNPRICED,
        copy::LOCAL_COMPUTE,
        copy::LOCAL_COMPUTE_PERIOD,
        copy::LOCAL_COMPUTE_BY_SERVER_MODEL,
        copy::LOCAL_COMPUTE_CANNOT_READ,
        copy::LOCAL_COMPUTE_ENV_FAILED,
        copy::LOADING,
        copy::SERVER_MODEL,
        copy::REQUESTS_FAILED,
        copy::PROMPT,
        copy::CACHED,
        copy::TTFT,
        copy::DECODE,
        copy::QUEUE_WAIT,
        copy::BY_PURPOSE_BELOW,
        copy::LOCAL_COMPUTE_FOOTNOTE,
        copy::PURPOSE_CHAT,
        copy::PURPOSE_SCHEDULED,
        copy::PURPOSE_BACKGROUND,
        copy::WINDOW_24_HOURS,
        copy::WINDOW_7_DAYS,
        copy::REMAINING_LEFT,
        copy::RESETS_AT,
        copy::ON_PACE,
        copy::AHEAD_OF_PACE,
        copy::UNDER_PACE,
        copy::COULD_NOT_USE_RESET,
        copy::NO_RESET_CREDIT,
        copy::NOTHING_TO_RESET,
        copy::RESET_APPLIED,
        copy::CREDIT_REDEEMED,
        copy::USING,
        copy::PROVIDER_PI,
        copy::PROVIDER_OMP,
        copy::PROVIDER_OPENCODE,
        copy::PROVIDER_CODEX,
        copy::PROVIDER_CLAUDE,
        copy::PROVIDER_GROK,
        copy::PROVIDER_CURSOR,
        copy::PROVIDER_ANTIGRAVITY,
        copy::PROVIDER_MUSE,
        copy::PROVIDER_KILO,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_light_and_dark_and_all_states(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut models = vec![UsageModel::recorded(), cost_model()];
    let mut no_permission = value.clone();
    no_permission["environments"] = json!([{
        "environmentId": "env-local", "label": "Studio machine",
        "canReadDiagnostics": false, "isConnected": true, "isPending": false,
        "error": null, "summary": null
    }]);
    let mut loading = value.clone();
    loading["environments"] = json!([{
        "environmentId": "env-local", "label": "Studio machine",
        "canReadDiagnostics": true, "isConnected": true, "isPending": true,
        "error": null, "summary": null
    }]);
    let mut disconnected = value.clone();
    disconnected["environments"] = json!([]);
    for fixture in [no_permission, loading, disconnected] {
        models.push(UsageModel::from_fixture(&fixture));
    }
    let mut empty_selection = cost_model();
    empty_selection.select_all_environments(false);
    models.push(empty_selection);

    for model in models {
        for theme in [Theme::light(), Theme::dark()] {
            let on_command: OnUsageCommand = Arc::new(|_| ActionOutcome::Success);
            let opening = cx.update(|cx| open_screen(cx, theme, model.clone(), on_command));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the usage window opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the usage screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn a_servers_summary_is_merged_as_the_web_merges_it() {
    let bucket = |provider: &str, model: &str, cost: f64, output: u64| {
        json!({
            "day": "2026-12-30", "provider": provider, "model": model,
            "totals": {
                "uncachedInputTokens": 10, "cachedInputTokens": 20,
                "cacheCreationTokens": 0, "outputTokens": output, "reasoningTokens": 5
            },
            "costUsd": cost, "cacheSavingsUsd": 0.5, "records": 2, "unpricedRecords": 0
        })
    };
    let source = |provider: &str, sessions: u64| {
        json!({
            "fingerprint": { "provider": provider }, "status": "ok",
            "distinctSessions": sessions
        })
    };
    let summary = json!({
        "buckets": [bucket("codex", "a", 1.0, 70), bucket("claude", "b", 3.0, 70)],
        "sources": [source("codex", 2), source("claude", 3)]
    });
    let merged = server::merged(&summary, &[]);
    assert_eq!(merged["totals"]["totalTokens"], 200.0);
    assert_eq!(merged["totals"]["sessions"], 5);
    assert_eq!(merged["providers"][0]["provider"], "claude");
    assert_eq!(merged["providers"][0]["costShare"], 0.75);
    assert_eq!(merged["models"][1]["model"], "a");
    assert_eq!(
        merged["daily"][0]["byProvider"]["codex"]["totalTokens"],
        100.0
    );
    let without = server::merged(&summary, &["claude".to_owned()]);
    assert_eq!(without["totals"]["costUsd"], 1.0);
    assert_eq!(without["totals"]["sessions"], 2);
}

#[test]
fn a_directory_two_environments_read_counts_once() {
    let summary = |read_at: &str, sessions: u64| {
        json!({
            "readAt": read_at,
            "sources": [{
                "status": "ok",
                "distinctSessions": sessions,
                "fingerprint": { "hostId": "h", "provider": "codex", "resolvedHomePath": "/a" },
            }],
            "buckets": [{ "provider": "codex", "sourcePath": "/a", "costUsd": sessions }],
        })
    };
    let (old, new) = (
        summary("2026-03-01T00:00:00Z", 1),
        summary("2026-03-02T00:00:00Z", 2),
    );
    let reported = |id, label, summary| server::Reported { id, label, summary };
    let (combined, duplicates) = server::combined(vec![
        reported("a", "Laptop", &old),
        reported("b", "Desk", &new),
    ]);
    assert_eq!(combined["buckets"], new["buckets"]);
    assert_eq!(combined["sources"], new["sources"]);
    assert_eq!(duplicates, ["Laptop: /a"]);
}

#[gpui_kit::test]
fn hours_are_named_by_the_clock_the_settings_pick(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;

    cx.update(|cx| {
        cx.set_global(crate::theme::Theme::light());
        cx.set_global(crate::live::Live::offline());
    });
    let screen = cx.update(|cx| cx.new(super::UsageScreen::connected));
    let twelve_hour = |cx: &mut gpui_kit::TestAppContext| {
        cx.run_until_parked();
        screen.read_with(cx, |screen, _| screen.model().twelve_hour)
    };
    assert!(twelve_hour(cx));
    cx.update(|cx| {
        let format = [("timestampFormat", serde_json::json!("24-hour"))];
        // There is no file to write, and the choice holds all the same.
        let _ = crate::live::save_preferences(cx, &format);
    });
    assert!(!twelve_hour(cx));
}

#[gpui_kit::test]
fn a_wide_header_says_which_dates_are_counted(cx: &mut TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let mut model = UsageModel::recorded();
    // Limits are always current, so that tab says no dates.
    model.has_limits = false;
    model.window.since_day = "2026-12-01".into();
    model.window.until_day = "2026-12-30".into();
    assert_eq!(model.window_text(true), "Dec 1 to Dec 30");
    let mut day = model.clone();
    day.window.resolution = "hour".into();
    day.window.time_zone = "UTC".into();
    day.window.since_time = Some("2026-12-29T14:00:00.000Z".into());
    day.window.until_time = Some("2026-12-30T14:00:00.000Z".into());
    assert_eq!(day.window_text(true), "Dec 29, 2 PM to Dec 30, 2 PM");
    assert_eq!(day.window_text(false), "Dec 29, 14:00 to Dec 30, 14:00");

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Theme::light());
    });
    let (_, cx) = cx.add_window_view(|_, _| {
        UsageScreen::new(Theme::light(), model, Arc::new(|_| ActionOutcome::Success))
    });
    for (width, shown) in [(1600., true), (1000., false)] {
        cx.simulate_resize(gpui_kit::size(gpui_kit::px(width), gpui_kit::px(900.)));
        cx.run_until_parked();
        let found = cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find("usage-window-label").is_some()
        });
        assert_eq!(found, shown, "at {width}");
    }
}
