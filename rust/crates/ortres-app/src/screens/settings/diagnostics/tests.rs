use std::collections::HashSet;
use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<DiagnosticsAction>>>, OnAction) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&actions);
    let on_action: OnAction = Arc::new(move |action| sink.lock().unwrap().push(action));
    (actions, on_action)
}

#[test]
fn recorded_fixture_holds_the_diagnostics_sections_and_is_sanitized() {
    let model = DiagnosticsModel::recorded();
    assert_eq!(model.access, AccessState::Ready);
    assert!(model.can_maintain);
    let monitor = model.monitor.as_ref().expect("monitor snapshot");
    assert_eq!(monitor.health.native.status, "healthy");
    assert_eq!(monitor.all_t3.process_count, 7);
    assert_eq!(monitor.health.desktop.status, "unavailable");
    let processes = model.processes.as_ref().expect("process snapshot");
    assert_eq!(processes.server_pid, 4000);
    assert_eq!(processes.processes.len(), 2);
    let history = model.history.as_ref().expect("history snapshot");
    assert_eq!(history.retained_sample_count, 120);
    assert_eq!(history.top_processes.len(), 1);
    assert_eq!(model.warm.groups.len(), 1);
    assert_eq!(model.background.profile, "balanced");
    let fixture = include_str!("fixture.json");
    for secret in ["/home/", "/Users/", "token", "secret", "password", "Bearer"] {
        assert!(!fixture.contains(secret), "fixture contains {secret}");
    }
}

#[test]
fn loading_empty_error_and_no_access_states_are_representable() {
    let loading = DiagnosticsModel::loading();
    assert!(loading.monitor_loading && loading.processes_loading && loading.history_loading);
    assert!(loading.processes.is_none() && loading.history.is_none());
    let empty = DiagnosticsModel::empty();
    assert_eq!(empty.processes.as_ref().unwrap().processes.len(), 0);
    assert_eq!(empty.history.as_ref().unwrap().buckets.len(), 0);
    let failed = DiagnosticsModel::failed("The server did not answer.");
    assert_eq!(
        failed.processes_error.as_deref(),
        Some("The server did not answer.")
    );
    assert_eq!(
        failed.monitor_error.as_deref(),
        Some("The server did not answer.")
    );
    let mut disconnected = DiagnosticsModel::recorded();
    disconnected.access = AccessState::Disconnected;
    assert!(!disconnected.can_read_diagnostics());
    let checking = DiagnosticsModel::from_fixture(&json!({ "access": "checking" }));
    assert_eq!(checking.access, AccessState::Checking);
    let denied = DiagnosticsModel::from_fixture(&json!({
        "access": "denied",
        "accessError": "You do not have permission to view diagnostics."
    }));
    assert_eq!(
        denied.access,
        AccessState::Denied("You do not have permission to view diagnostics.".to_owned())
    );
}

#[test]
fn copy_and_retry_and_signals_go_through_the_central_action_callback() {
    let (actions, on_action) = sink();
    let mut model = DiagnosticsModel::recorded();
    model.copy_diagnostics(&on_action);
    model.refresh(DiagnosticsAction::RefreshProcesses, &on_action);
    model.refresh(DiagnosticsAction::RefreshMonitor, &on_action);
    model.refresh(DiagnosticsAction::RetryMonitor, &on_action);
    model.signal_process(4200, 1767323050000, "SIGKILL", &on_action);
    let actions = actions.lock().unwrap();
    assert!(
        matches!(actions[0], DiagnosticsAction::CopyDiagnostics(ref text) if text.contains("\"serverPid\": 4000"))
    );
    assert_eq!(actions[1], DiagnosticsAction::RefreshProcesses);
    assert_eq!(actions[2], DiagnosticsAction::RefreshMonitor);
    assert_eq!(actions[3], DiagnosticsAction::RetryMonitor);
    assert_eq!(
        actions[4],
        DiagnosticsAction::Signal {
            pid: 4200,
            start_time_ms: 1767323050000,
            signal: "SIGKILL"
        }
    );
}

#[test]
fn read_only_connections_never_signal_or_change_background_activity() {
    let (actions, on_action) = sink();
    let mut model = DiagnosticsModel::recorded();
    model.can_maintain = false;
    model.can_write_settings = false;
    model.signal_process(4200, 1, "SIGINT", &on_action);
    model.set_background(
        &[("backgroundActivityProfile", json!("performance"))],
        &on_action,
    );
    model.reset_background(&on_action);
    assert!(actions.lock().unwrap().is_empty());
    assert_eq!(model.background.profile, "balanced");
}

#[test]
fn background_activity_mutations_are_typed_patches_and_resets_use_defaults() {
    let (actions, on_action) = sink();
    let mut model = DiagnosticsModel::recorded();
    model.set_background(
        &[
            ("backgroundActivityProfile", json!("performance")),
            ("gitFetchIntervalSeconds", json!(15)),
        ],
        &on_action,
    );
    assert_eq!(model.background.profile, "performance");
    assert_eq!(model.background.git_fetch_seconds, 15);
    model.reset_background(&on_action);
    assert_eq!(model.background.git_fetch_seconds, 300);
    let actions = actions.lock().unwrap();
    assert_eq!(
        actions[0],
        DiagnosticsAction::UpdateBackground(vec![
            ("backgroundActivityProfile".to_owned(), json!("performance")),
            ("gitFetchIntervalSeconds".to_owned(), json!(15)),
        ])
    );
    assert_eq!(actions[1], DiagnosticsAction::ResetBackground);
}

#[test]
fn process_names_types_and_collapsed_trees_follow_the_web_logic() {
    assert_eq!(
        format_process_name("example-agent --model demo"),
        "example-agent"
    );
    assert_eq!(
        format_process_name("\"/opt/example/server\" --port 0"),
        "server"
    );
    assert_eq!(format_process_name(""), "");
    let root = ServerProcess {
        pid: 1,
        ppid: 0,
        depth: 0,
        start_time_ms: 1,
        command: "codex --model demo".to_owned(),
        child_pids: vec![2],
        cpu_percent: 1.0,
        rss_bytes: 10,
    };
    let child = ServerProcess {
        pid: 2,
        ppid: 1,
        depth: 1,
        start_time_ms: 2,
        command: "helper --flag".to_owned(),
        child_pids: vec![],
        cpu_percent: 0.5,
        rss_bytes: 5,
    };
    assert_eq!(format_process_type(&root), copy::AGENT);
    assert_eq!(format_process_type(&child), copy::SUBPROCESS);
    assert_eq!(
        visible_server_processes(&[root.clone(), child.clone()], &HashSet::new()).len(),
        2
    );
    let collapsed = HashSet::from([1]);
    let visible = visible_server_processes(&[root, child], &collapsed);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].pid, 1);
}

#[test]
fn monitor_process_tree_collapse_retry_and_formatting_follow_the_web_logic() {
    let model = DiagnosticsModel::recorded();
    let processes = &model.monitor_processes;
    assert_eq!(monitor_process_name(&processes[0]), "server");
    assert_eq!(category_label("provider-root"), copy::PROVIDER);
    assert_eq!(process_identity_key(&processes[0]), "4100:1767323045000");
    assert_eq!(
        visible_monitor_processes(processes, &HashSet::from(["4100:1767323045000".to_owned()]))
            .len(),
        1
    );
    assert!(should_show_resource_monitor_retry(None, Some("boom")));
    assert!(should_show_resource_monitor_retry(Some("degraded"), None));
    assert!(!should_show_resource_monitor_retry(Some("healthy"), None));
    assert_eq!(format_diagnostics_duration(500.0), "500 ms");
    assert_eq!(format_diagnostics_duration(1_500.0), "1.5 s");
    assert_eq!(format_diagnostics_duration(15_000.0), "15 s");
    assert_eq!(format_cpu_time(42.5), "42.5s");
    assert_eq!(format_cpu_time(120.0), "2m");
    assert_eq!(format_sampling_status(2_000.0), "Sampling every 2 seconds");
    assert_eq!(format_sampling_status(1_000.0), "Sampling every 1 second");
    assert_eq!(format_sampling_status(0.0), "Sampling on demand");
    assert_eq!(format_duration_micros(12_500.0), "12.5 ms");
    assert_eq!(format_rate(1_048_576.0), "1.0 MB/s");
    assert_eq!(io_semantics_label("storage"), copy::STORAGE_BYTES);
    assert_eq!(io_semantics_label("weird"), copy::UNAVAILABLE);
}

#[test]
fn every_used_string_exists_in_the_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/routes/_chat.settings.diagnostics.tsx",
        "apps/web/src/components/settings/DiagnosticsSettings.tsx",
        "apps/web/src/components/settings/ResourceMonitorDiagnostics.tsx",
        "apps/web/src/components/settings/BackgroundActivitySettings.tsx",
        "apps/web/src/components/settings/WarmDataDiagnostics.tsx",
        "apps/web/src/components/settings/ProcessSignalActions.tsx",
        "apps/web/src/components/settings/DiagnosticsSettings.logic.ts",
        "apps/web/src/components/settings/ResourceMonitorDiagnostics.logic.ts",
        "apps/web/src/components/settings/SettingsPanels.tsx",
        "apps/web/src/components/settings/SettingsSidebarNav.tsx",
        "apps/web/src/components/settings/ConnectionDiagnosisDetails.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources).replace("<spanclassName=\"font-mono\">", "");
    for text in [
        copy::DIAGNOSTICS,
        copy::CONNECT_ENVIRONMENT,
        copy::CHECKING_ACCESS,
        copy::CHECKING,
        copy::CHECKED_UNAVAILABLE,
        copy::CHECKED_TIME,
        copy::NO_LIVE_PROCESSES,
        copy::LOADING_LIVE_PROCESSES,
        copy::REFRESH_PROCESS_DIAGNOSTICS,
        copy::REFRESH_RESOURCE_HISTORY,
        copy::REFRESH_RESOURCE_MONITORING,
        copy::LIVE_PROCESSES,
        copy::CHILD_PROCESSES,
        copy::CPU,
        copy::MEMORY,
        copy::SERVER_PID,
        copy::RESOURCE_HISTORY,
        copy::CPU_TIME,
        copy::SAMPLES,
        copy::INTERVAL,
        copy::PROCESSES,
        copy::ON_DEMAND,
        copy::COLLECTING_SAMPLES,
        copy::NO_RESOURCE_SAMPLES,
        copy::PROCESS_HISTORY_PERIOD,
        copy::NAME,
        copy::COMMAND,
        copy::PID,
        copy::TYPE,
        copy::KILL,
        copy::PROCESS,
        copy::AGENT,
        copy::SUBPROCESS,
        copy::ROOT_PROCESS,
        copy::CHILD_PROCESS,
        copy::CURRENT,
        copy::AVERAGE,
        copy::PEAK,
        copy::MAX_MEM,
        copy::SEND_SIGNAL,
        copy::RESOURCE_MONITOR,
        copy::NATIVE,
        copy::T3_FOOTPRINT,
        copy::T3_FOOTPRINT_DESCRIPTION,
        copy::SAMPLING_EVERY_THING,
        copy::CURRENT_CPU,
        copy::RESIDENT_MEMORY,
        copy::PROCESS_COUNT,
        copy::READ_THROUGHPUT,
        copy::WRITE_THROUGHPUT,
        copy::CPU_SPEED_LIMIT,
        copy::UNKNOWN,
        copy::BACKEND_AGENTS,
        copy::DESKTOP,
        copy::MONITOR_OVERHEAD,
        copy::HOST_COLLECTION,
        copy::RETRY_MONITOR,
        copy::HOST_STATE,
        copy::POWER_SOURCE,
        copy::BATTERY,
        copy::EXTERNAL_POWER,
        copy::LOW_POWER_MODE,
        copy::ENABLED,
        copy::DISABLED,
        copy::IDLE,
        copy::ACTIVE,
        copy::SESSION,
        copy::SUSPENDED,
        copy::LOCKED,
        copy::UNLOCKED,
        copy::THERMAL,
        copy::MEMORY_PRESSURE,
        copy::CRITICAL,
        copy::ELEVATED,
        copy::NORMAL,
        copy::FREE_MEMORY,
        copy::DESKTOP_APP_MEMORY,
        copy::HOST_SIGNALS_MISSING,
        copy::HOST_SIGNALS_DESCRIPTION,
        copy::COLLECTION_HEALTH,
        copy::NATIVE_MONITOR,
        copy::ELECTRON_MAIN,
        copy::COLLECTION_TIME,
        copy::PROCESS_SCAN,
        copy::INACCESSIBLE,
        copy::SIDECAR,
        copy::UNAVAILABLE,
        copy::RESTARTS,
        copy::RESOURCE_TIMELINE,
        copy::LIVE_PROCESS_TREE,
        copy::IDENTITY_PID_START,
        copy::WAITING_NATIVE_MONITOR,
        copy::INSTRUMENTED_IO,
        copy::WARM_DATA,
        copy::DROP_WARM_DATA,
        copy::REFRESH_WARM_DATA,
        copy::WARM_DATA_DESCRIPTION,
        copy::KIND,
        copy::COUNT,
        copy::IDLE_COLUMN,
        copy::EXPIRES_IN,
        copy::NO_WARM_DATA,
        copy::BACKGROUND_ACTIVITY,
        copy::BACKGROUND_ACTIVITY_SETTING,
        copy::BACKGROUND_ACTIVITY_DESCRIPTION,
        copy::MIXED,
        copy::BALANCED,
        copy::PERFORMANCE,
        copy::BATTERY_SAVER,
        copy::ADVANCED,
        copy::ADVANCED_ONE_ENVIRONMENT,
        copy::BACKGROUND_PROFILE,
        copy::CONFIGURE_ADVANCED,
        copy::CONFIGURE_BACKGROUND,
        copy::RESET_BACKGROUND,
        copy::BACKGROUND_DIALOG_DESCRIPTION,
        copy::SHARED_POLICY,
        copy::SHARED_POLICY_DESCRIPTION,
        copy::SHARED_BACKGROUND_POLICY,
        copy::GIT_FETCH_INTERVAL,
        copy::GIT_FETCH_DESCRIPTION,
        copy::GIT_FETCH_INPUT,
        copy::PROVIDER_HEALTH_INTERVAL,
        copy::PROVIDER_HEALTH_DESCRIPTION,
        copy::HOST_POWER_MONITOR,
        copy::HOST_POWER_DESCRIPTION,
        copy::IDLE_HOST_MONITOR,
        copy::IDLE_HOST_DESCRIPTION,
        copy::SECONDS,
        copy::RESET_ALL,
        copy::DONE,
        copy::WAITING_SAMPLE,
        copy::NO_REPORTED_ERRORS,
        copy::DESKTOP_ONLY,
        copy::CPU_AVERAGE,
        copy::IO_READS,
        copy::IO_WRITES,
        copy::STORAGE_BYTES,
        copy::LOGICAL_BYTES,
        copy::ALL_IO_BYTES,
        copy::APP_WINDOW,
        copy::BROWSER_TAB,
        copy::SERVER_LABEL,
        copy::BACKEND_CHILD,
        copy::PROVIDER,
        copy::TERMINAL,
        copy::ELECTRON_MAIN_LABEL,
        copy::RENDERER,
        copy::GPU,
        copy::ELECTRON_UTILITY,
        copy::MONITOR,
        copy::T3_PROCESS,
        copy::READ,
        copy::WRITE,
        copy::BALANCED_DESCRIPTION,
        copy::PERFORMANCE_DESCRIPTION,
        copy::BATTERY_SAVER_DESCRIPTION,
        copy::PAUSE_HOST_LOCKED,
        copy::PAUSE_HOST_LOW_POWER,
        copy::PAUSE_CLIENT_LOW_POWER,
        copy::PAUSE_ON_BATTERY,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
    let _ = copy::WAITING_COLLECTOR_HEALTH;
}

#[test]
fn server_state_words_are_written_for_people() {
    assert_eq!(view::state_words("nominal"), "Nominal");
    assert_eq!(view::state_words(""), copy::UNKNOWN);
}

#[gpui_kit::test]
fn renders_recorded_loading_empty_error_and_no_access_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let models = [
        ("recorded", DiagnosticsModel::recorded()),
        ("loading", DiagnosticsModel::loading()),
        ("empty", DiagnosticsModel::empty()),
        (
            "error",
            DiagnosticsModel::failed("The server did not answer."),
        ),
        (
            "disconnected",
            DiagnosticsModel::from_fixture(&json!({ "access": "disconnected" })),
        ),
    ];
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        for (_, model) in &models {
            let opening =
                cx.update(|cx| open_screen(cx, theme.clone(), model.clone(), Arc::new(|_| {})));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the diagnostics screen opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the diagnostics screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn reads_what_the_server_sends() {
    let processes = server::process_snapshot(&json!({
        "serverPid": 10,
        "processCount": 1,
        "processes": [{ "pid": 11, "startTimeMs": 5, "command": "example", "childPids": [] }],
        "error": { "_tag": "Some", "value": { "message": "slow" } },
    }));
    assert_eq!(processes.error.as_deref(), Some("slow"));
    assert_eq!(processes.processes.len(), 1);
    let monitor = server::monitor_snapshot(&json!({
        "speedLimitPercent": { "_tag": "Some", "value": 80 },
        "power": {},
        "health": {
            "native": { "status": "healthy", "lastError": { "_tag": "None" } },
            "sidecarPid": { "_tag": "Some", "value": 12 },
        },
    }));
    assert_eq!(monitor.power.speed_limit_percent, Some(80.0));
    assert_eq!(monitor.health.sidecar_pid, Some(12));
}

#[test]
fn background_activity_follows_the_servers_settings() {
    let settings = json!({
        "backgroundActivity": { "profile": "battery-saver", "overrides": {} },
    });
    let background = server::background(&settings);
    assert_eq!(background.profile, "battery-saver");
    assert_eq!(background.git_fetch_seconds, 0);
    assert_eq!(
        server::background_patch(
            &settings,
            &[("gitFetchIntervalSeconds".to_owned(), json!(5))]
        ),
        Some(json!({ "backgroundActivity": {
            "schemaVersion": 1,
            "profile": "custom",
            "baseProfile": "battery-saver",
            "overrides": { "automaticGitFetchInterval": 5000 },
        } }))
    );
}

#[test]
fn a_changed_pause_switch_makes_the_activity_advanced() {
    let patch = super::server::background_patch(
        &json!({}),
        &[("pauseWhenOnBattery".to_owned(), json!(true))],
    )
    .unwrap_or_default();
    let stored = &patch["backgroundActivity"];
    assert_eq!(stored["overrides"]["pauseWhenOnBattery"], json!(true));
    let background = super::server::background(&patch);
    assert!(background.pause_when_on_battery);
}
