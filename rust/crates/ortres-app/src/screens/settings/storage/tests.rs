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

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_mutation)
}

#[test]
fn only_a_gibibyte_of_freed_space_is_offered() {
    const GIB: u64 = 1 << 30;
    let status = |reclaimable: u64| {
        json!({
            "databaseBytes": 9 * GIB, "reclaimableBytes": reclaimable,
            "compactCommand": "ortres doctor", "canReclaim": true
        })
    };
    assert_eq!(DatabaseNotice::from_status(&status(GIB - 1)), None);
    assert_eq!(DatabaseNotice::from_status(&Value::Null), None);
    let notice = DatabaseNotice::from_status(&status(GIB)).unwrap();
    assert_eq!(notice.restart_minutes, 4);
    assert!(notice.can_reclaim);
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
    assert!(model.rules.on_delete);
    let report = model.report.as_ref().unwrap();
    assert_eq!(report.bytes_freed, 1_048_576);
    assert_eq!(report.counts_label(), "2 removed, 1 kept");
    assert_eq!(report.entries[0].name(), "example-old");
    assert_eq!(
        model.delete_now_description(0),
        "Last run just now. 1.00 MB recovered."
    );
    assert_eq!(model.database.as_ref().unwrap().restart_minutes, 1);
}

#[test]
fn defaults_are_those_of_the_contract() {
    let model = StorageModel::default();
    assert!(!model.enable_agent_history_import);
    assert!(model.enable_provider_update_checks);
    assert!(!model.continue_threads_after_server_update);
    assert!(model.keep_awake_while_agents_work);
    assert_eq!(model.worktrees_directory, "");
    assert_eq!(model.rules.keep_when, "uncommitted-changes");
    assert_eq!(model.browser_artifacts_after_days, None);
    assert_eq!(model.logs_after_days, None);
    assert_eq!(
        model.delete_now_description(0),
        copy::DELETE_NOW_DESCRIPTION
    );
}

#[test]
fn settings_send_the_patch_that_the_web_sends() {
    let mut model = StorageModel::recorded();
    let (sent, on_mutation) = sink();
    let patches = [
        json!({ "enableAgentHistoryImport": true }),
        json!({ "worktreesDirectory": "/srv/worktrees" }),
        json!({ "storageCleanup": { "worktreeOnMerge": true } }),
        json!({ "storageCleanup": { "worktreeKeepWhen": "tracked-changes" } }),
        json!({ "backgroundActivity": { "schemaVersion": 1, "profile": "performance", "overrides": {} } }),
    ];
    for patch in &patches {
        model.update(patch.clone(), &on_mutation);
    }
    assert!(model.enable_agent_history_import);
    assert_eq!(model.worktrees_directory, "/srv/worktrees");
    assert!(model.rules.on_merge);
    assert_eq!(model.background_profile, "performance");
    assert_eq!(
        model.keep_when_description(),
        copy::TRACKED_CHANGES_DESCRIPTION
    );
    let sent = sent.lock().unwrap();
    for (message, patch) in sent.iter().zip(patches) {
        assert_eq!(
            message,
            &json!({ "type": "updateSettings", "patch": patch })
        );
    }
    assert_eq!(sent.len(), 5);
}

#[test]
fn an_age_is_saved_within_its_bounds_and_only_when_it_changes() {
    let mut model = StorageModel::recorded();
    let (sent, on_mutation) = sink();
    model.commit_retention("logsAfterDays", "14", &on_mutation);
    model.commit_retention("logsAfterDays", "soon", &on_mutation);
    assert!(sent.lock().unwrap().is_empty());
    model.commit_retention("logsAfterDays", "0", &on_mutation);
    assert_eq!(model.logs_after_days, Some(1));
    model.commit_retention("worktreeSettledAfterDays", "0", &on_mutation);
    assert_eq!(model.rules.settled_after_days, Some(0));
    model.commit_retention("worktreeAfterDays", "9999", &on_mutation);
    assert_eq!(model.rules.after_days, Some(3650));
    model.set_retention("worktreeAfterDays", None, &on_mutation);
    assert_eq!(model.rules.after_days, None);
    assert_eq!(
        sent.lock().unwrap().last().unwrap(),
        &json!({ "type": "updateSettings", "patch": { "storageCleanup": { "worktreeAfterDays": null } } })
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
    assert_eq!(
        model.report.as_ref().unwrap().counts_label(),
        "3 removed, 1 kept, 1 failed"
    );
    model.mutate(json!({ "type": "cleanupFailed" }), &on_mutation);
    assert_eq!(model.cleanup_state, CleanupState::Failed);
}

#[test]
fn database_reclaim_requires_confirmation() {
    let mut model = StorageModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(json!({ "type": "openReclaimConfirm" }), &on_mutation);
    assert!(model.reclaim_confirm_open);
    assert!(sent.lock().unwrap().is_empty());
    model.mutate(json!({ "type": "confirmReclaim" }), &on_mutation);
    assert!(!model.reclaim_confirm_open && model.reclaim_requested);
    assert_eq!(
        sent.lock().unwrap().last().unwrap(),
        &json!({ "type": "reclaimDatabaseSpace" })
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
        model.update(json!({ "enableAgentHistoryImport": true }), &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
    let rules = json!({ "storageCleanup": { "logsAfterDays": 1 } });
    for (fixture, line) in [
        (json!({ "settings": rules }), copy::CLEANUP_NOT_RUN),
        (
            json!({ "settings": rules, "reportFailed": true }),
            copy::COULD_NOT_LOAD_LAST_RUN,
        ),
        (
            json!({ "settings": rules, "reportLoading": true }),
            copy::LOADING_LAST_RUN,
        ),
    ] {
        assert_eq!(
            StorageModel::from_fixture(&fixture).delete_now_description(0),
            line
        );
    }
}

#[test]
fn source_copy_exists_in_the_web_storage_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "StorageSettings.tsx",
        "DatabaseStorageNotice.tsx",
        "SettingsPanels.tsx",
        "WorktreesSettings.tsx",
        "AdvancedSettings.tsx",
        "BackgroundActivitySettings.tsx",
        "settingsSearch.ts",
    ] {
        let path = root.join("apps/web/src/components/settings").join(file);
        sources.push_str(&std::fs::read_to_string(path).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources).replace("\\\\", "\\");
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
        copy::DATABASE,
        copy::RECLAIM_DATABASE_SPACE,
        copy::DATABASE_HOLD_SPACE,
        copy::COPY_COMMAND,
        copy::RESTART_AND_RECLAIM,
        copy::RESTARTING,
        copy::CANCEL,
        copy::RESET_CONTINUE_THREADS,
        copy::CONTINUE_THREADS_TITLE,
        copy::BACKGROUND_ACTIVITY,
        copy::BACKGROUND_ACTIVITY_PROFILE,
        copy::RESET_BACKGROUND_ACTIVITY,
        copy::BALANCED,
        copy::PERFORMANCE,
        copy::BATTERY_SAVER,
        copy::ADVANCED,
        copy::BALANCED_DESCRIPTION,
        copy::PERFORMANCE_DESCRIPTION,
        copy::BATTERY_SAVER_DESCRIPTION,
        copy::CUSTOM_INTERVALS,
        copy::KEEP_AWAKE,
        copy::KEEP_AWAKE_DESCRIPTION,
        copy::RESET_KEEP_AWAKE,
        copy::ARTIFACTS_AND_LOGS,
        copy::OLD_ARTIFACTS,
        copy::OLD_ARTIFACTS_DESCRIPTION,
        copy::OLD_LOGS,
        copy::OLD_LOGS_DESCRIPTION,
        copy::DAYS,
        copy::OFF,
        copy::CREATION,
        copy::WORKTREE_LOCATION,
        copy::WORKTREE_LOCATION_DESCRIPTION,
        copy::DEFAULT,
        copy::RESET_WORKTREE_LOCATION,
        copy::ON_DELETE,
        copy::ON_DELETE_DESCRIPTION,
        copy::ON_MERGE,
        copy::ON_MERGE_DESCRIPTION,
        copy::INACTIVE,
        copy::INACTIVE_DESCRIPTION,
        copy::SETTLED,
        copy::SETTLED_DESCRIPTION,
        copy::UNCHANGED,
        copy::UNCHANGED_DESCRIPTION,
        copy::KEEP_WHEN,
        copy::ANY_LOCAL_FILES,
        copy::UNCOMMITTED_CHANGES,
        copy::TRACKED_CHANGES,
        copy::ANY_LOCAL_FILES_DESCRIPTION,
        copy::UNCOMMITTED_CHANGES_DESCRIPTION,
        copy::TRACKED_CHANGES_DESCRIPTION,
        copy::REMOVED_KEPT,
        copy::REMOVED_KEPT_FAILED,
        copy::LAST_RUN_AT,
        copy::ROTATED_LOGS,
        copy::BROWSER_ARTIFACTS,
        copy::WORKTREES,
        copy::MACHINE,
        copy::PROJECT,
        copy::FOLDER,
        copy::THREAD,
        copy::AMOUNT_ON,
        copy::RECLAIM,
        copy::DISMISS,
        copy::RECLAIM_OFFLINE,
        copy::RECLAIM_FAILED,
        copy::RUN_COMMAND,
        copy::DIAGNOSTICS,
        copy::DIAGNOSTICS_DESCRIPTION,
        copy::VIEW_DIAGNOSTICS,
        copy::MORE_RESULTS,
        // The confirmation is written as markup around its values.
        "stops, rebuilds its database, and starts again.",
        "Running agents stop when it",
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
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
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
