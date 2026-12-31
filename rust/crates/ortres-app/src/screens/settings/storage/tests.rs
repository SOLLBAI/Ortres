use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext};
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

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_mutation)
}

#[test]
fn recorded_fixture_has_maintenance_sections_and_report() {
    let model = StorageModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert!(!model.enable_agent_history_import);
    assert!(model.enable_provider_update_checks);
    assert_eq!(model.browser_artifacts_after_days, Some(30));
    assert_eq!(model.logs_after_days, Some(14));
    let report = model.report.as_ref().unwrap();
    assert_eq!(report.bytes_freed, 1_048_576);
    assert_eq!(report.counts.removed, 2);
    assert_eq!(model.cleanup_summary(), "2 removed, 1 kept");
    assert_eq!(model.database.as_ref().unwrap().restart_minutes, 1);
    assert_eq!(
        model.uninstall_plan.as_ref().unwrap().confirmation_phrase,
        "uninstall ortres"
    );
}

#[test]
fn settings_toggles_send_the_expected_patch() {
    let mut model = StorageModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "setAgentHistoryImport", "value": true }),
        &on_mutation,
    );
    model.mutate(
        json!({ "type": "setProviderUpdateChecks", "value": false }),
        &on_mutation,
    );
    model.mutate(
        json!({ "type": "setContinueThreadsAfterServerUpdate", "value": true }),
        &on_mutation,
    );
    assert!(model.enable_agent_history_import);
    assert!(!model.enable_provider_update_checks);
    assert!(model.continue_threads_after_server_update);
    let sent = sent.lock().unwrap();
    assert_eq!(
        sent[0],
        json!({ "type": "updateSettings", "patch": { "enableAgentHistoryImport": true } })
    );
    assert_eq!(
        sent[1],
        json!({ "type": "updateSettings", "patch": { "enableProviderUpdateChecks": false } })
    );
    assert_eq!(
        sent[2],
        json!({ "type": "updateSettings", "patch": { "continueThreadsAfterServerUpdate": true } })
    );
}

#[test]
fn cleanup_runs_and_records_last_run_or_failure() {
    let mut model = StorageModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(json!({ "type": "runCleanup" }), &on_mutation);
    assert_eq!(model.cleanup_state, CleanupState::Running);
    assert_eq!(
        sent.lock().unwrap()[0],
        json!({ "type": "runStorageCleanup" })
    );
    model.mutate(
        json!({
            "type": "cleanupFinished",
            "report": { "bytesFreed": 10, "counts": { "removed": 3, "kept": 1, "failed": 1 }, "finishedAt": "2026-01-01T12:00:00Z" }
        }),
        &on_mutation,
    );
    assert_eq!(model.cleanup_state, CleanupState::Idle);
    assert_eq!(model.cleanup_summary(), "3 removed, 1 kept, 1 failed");
    model.mutate(json!({ "type": "cleanupFailed" }), &on_mutation);
    assert_eq!(model.cleanup_state, CleanupState::Failed);
}

#[test]
fn database_reclaim_requires_confirmation_and_uninstall_requires_phrase() {
    let mut model = StorageModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(json!({ "type": "openReclaimConfirm" }), &on_mutation);
    assert!(model.reclaim_confirm_open);
    model.mutate(json!({ "type": "confirmReclaim" }), &on_mutation);
    assert!(!model.reclaim_confirm_open);
    assert_eq!(
        sent.lock().unwrap().last().unwrap(),
        &json!({ "type": "reclaimDatabaseSpace" })
    );

    model.mutate(json!({ "type": "openUninstall" }), &on_mutation);
    assert!(model.uninstall_open);
    model.mutate(json!({ "type": "confirmUninstall" }), &on_mutation);
    assert!(!model.uninstall_running);
    assert_eq!(sent.lock().unwrap().len(), 2);
    model.mutate(
        json!({ "type": "setConfirmPhrase", "value": "uninstall ortres" }),
        &on_mutation,
    );
    assert!(model.uninstall_confirmed());
    model.mutate(json!({ "type": "confirmUninstall" }), &on_mutation);
    assert!(model.uninstall_running);
    assert_eq!(
        sent.lock().unwrap().last().unwrap(),
        &json!({ "type": "uninstallOrtres" })
    );
}

#[test]
fn states_and_read_only_block_mutations() {
    for (fixture, state) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canWrite": false }), LoadState::NoPermission),
    ] {
        let mut model = StorageModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(json!({ "type": "runCleanup" }), &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
    let missing = StorageModel::from_fixture(&json!({ "reportMissing": true }));
    assert_eq!(missing.cleanup_summary(), copy::CLEANUP_NOT_RUN);
    let failed = StorageModel::from_fixture(&json!({ "reportFailed": true }));
    assert_eq!(failed.cleanup_summary(), copy::COULD_NOT_LOAD_LAST_RUN);
    let loading = StorageModel::from_fixture(&json!({ "reportLoading": true }));
    assert_eq!(loading.cleanup_summary(), copy::LOADING_LAST_RUN);
}

#[test]
fn source_copy_exists_in_the_web_storage_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/StorageSettings.tsx",
        "apps/web/src/components/settings/DatabaseStorageNotice.tsx",
        "apps/web/src/components/settings/UninstallSettingsSection.tsx",
        "apps/web/src/components/settings/SettingsPanels.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::AGENT_HISTORY,
        copy::AGENT_HISTORY_IMPORT,
        copy::AGENT_HISTORY_DESCRIPTION,
        copy::UPDATES,
        copy::CHECK_PROVIDER_VERSIONS,
        copy::PROVIDER_CHECKS_DESCRIPTION,
        copy::RESET_PROVIDER_CHECKS,
        copy::CONTINUE_THREADS,
        copy::CLEANUP,
        copy::DELETE_NOW,
        copy::DELETE_NOW_DESCRIPTION,
        copy::DELETING,
        copy::LAST_RUN,
        copy::CLEANUP_NOT_RUN,
        copy::LOADING_LAST_RUN,
        copy::COULD_NOT_LOAD_LAST_RUN,
        copy::NOTHING_NEEDED_CLEANUP,
        copy::CLEANUP_FAILED,
        copy::DATABASE,
        copy::RECLAIM_DATABASE_SPACE,
        copy::DATABASE_HOLD_SPACE,
        copy::COPY_COMMAND,
        copy::RESTART_AND_RECLAIM,
        copy::RESTARTING,
        copy::DANGER,
        copy::UNINSTALL,
        copy::UNINSTALL_CONFIRM,
        copy::SCANNING_FILES,
        copy::ITEMS_TO_REMOVE,
        copy::BACKGROUND_SERVICE,
        copy::CLI_COMMAND,
        copy::CANCEL,
        copy::UNINSTALL_COMPLETELY,
        copy::UNINSTALLING,
        copy::TYPE_TO_CONFIRM,
        copy::COULD_NOT_PREPARE_UNINSTALL,
        copy::COULD_NOT_UNINSTALL,
        copy::SOMETHING_WRONG,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_storage_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let opening =
            cx.update(|cx| open_screen(cx, theme, StorageModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the storage window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the storage screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
