use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Task, TestAppContext};
use serde_json::{Map, Value, json};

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

fn patch_value(changes: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (key, value) in changes {
        map.insert((*key).to_owned(), value.clone());
    }
    Value::Object(map)
}

#[test]
fn recorded_fixture_is_safe_and_lists_the_beta_rows_in_order() {
    let raw = include_str!("fixture.json");
    assert!(!raw.contains("/Users/"));
    assert!(!raw.contains("C:\\"));
    assert!(!raw.contains("sk-"));
    let model = LabsModel::recorded();
    assert_eq!(model.page_state(), ScreenState::Ready);
    assert_eq!(model.environment_label, "This machine");
    assert_eq!(model.settings, LabsSettings::default());
    assert_eq!(model.skipped_runs_draft, "500");
    assert_eq!(
        model.visible_rows(),
        [
            "boringSidebarEnabled",
            "guestSharingEnabled",
            "linkedEnvironmentsEnabled",
            "workflowsEnabled",
            "promptSuggestionsEnabled",
            "simlockDeviceHostsEnabled",
        ]
    );
    assert_eq!(Page::Beta.canonical(), Page::Labs);
}

#[test]
fn conditional_rows_follow_the_web_rules() {
    let with_workflows = LabsModel::from_fixture(&json!({
        "settings": { "workflowsEnabled": true, "boringSidebarEnabled": true },
        "allMacs": true
    }));
    let rows = with_workflows.visible_rows();
    assert!(rows.contains(&"workflowSkippedRunsKept"));
    assert!(rows.contains(&"fastWorktreeCheckout"));
    let project = LabsModel::from_fixture(&json!({
        "scopeKind": "project",
        "allMacs": true
    }));
    assert!(!project.visible_rows().contains(&"fastWorktreeCheckout"));
    let non_mac = LabsModel::from_fixture(&json!({ "allMacs": false }));
    assert!(!non_mac.visible_rows().contains(&"fastWorktreeCheckout"));
}

#[test]
fn loading_empty_failed_no_permission_and_disconnected_states() {
    assert_eq!(
        LabsModel::from_fixture(&json!({ "loading": true })).page_state(),
        ScreenState::Loading
    );
    assert_eq!(
        LabsModel::from_fixture(&json!({
            "environment": { "connected": false }
        }))
        .page_state(),
        ScreenState::Disconnected
    );
    assert_eq!(
        LabsModel::from_fixture(&json!({ "failed": true })).page_state(),
        ScreenState::Failed
    );
    assert_eq!(
        LabsModel::from_fixture(&json!({
            "environment": { "canWrite": false }
        }))
        .page_state(),
        ScreenState::NoPermission
    );
}

#[test]
fn toggles_send_one_patch_and_conditional_rows_come_and_go() {
    let mut model = LabsModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    model.set_flag("boringSidebarEnabled", true, &on_mutation);
    assert!(model.settings.boring_sidebar_enabled);
    assert!(!model.visible_rows().contains(&"workflowSkippedRunsKept"));
    model.set_flag("workflowsEnabled", true, &on_mutation);
    assert!(model.visible_rows().contains(&"workflowSkippedRunsKept"));
    model.set_flag("workflowsEnabled", true, &on_mutation);
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert_eq!(
        sent.lock().unwrap()[1],
        json!({ "settings": { "workflowsEnabled": true } })
    );
}

#[test]
fn skipped_runs_validate_mixed_and_reset_like_the_browser_test() {
    let mut model = LabsModel::from_fixture(&json!({
        "settings": { "workflowsEnabled": true, "workflowSkippedRunsKept": 500 }
    }));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    model.commit_skipped_runs("500", &on_mutation);
    assert!(sent.lock().unwrap().is_empty());
    model.commit_skipped_runs("50", &on_mutation);
    assert_eq!(
        sent.lock().unwrap().last().unwrap(),
        &json!({ "settings": { "workflowSkippedRunsKept": 50 } })
    );
    model.commit_skipped_runs("10001", &on_mutation);
    assert_eq!(model.settings.workflow_skipped_runs_kept, 50);
    model.commit_skipped_runs("abc", &on_mutation);
    assert_eq!(model.settings.workflow_skipped_runs_kept, 50);

    let mut mixed = LabsModel::from_fixture(&json!({
        "settings": { "workflowsEnabled": true, "workflowSkippedRunsKept": 500 },
        "mixedSkippedRuns": true
    }));
    assert_eq!(mixed.skipped_runs_draft, "");
    mixed.commit_skipped_runs("500", &on_mutation);
    assert_eq!(
        sent.lock().unwrap().last().unwrap(),
        &json!({ "settings": { "workflowSkippedRunsKept": 500 } })
    );
    mixed.reset_skipped_runs(&on_mutation);
    assert_eq!(mixed.settings.workflow_skipped_runs_kept, 500);
    assert_eq!(mixed.skipped_runs_draft, "500");
}

#[test]
fn guest_sign_in_policy_and_read_only_gate_mutations() {
    let mut signed_out = LabsModel::from_fixture(&json!({
        "cloudConfigured": true,
        "signedIn": false,
        "managedDenial": "Guest links need Ortres Connect."
    }));
    assert!(signed_out.guest_links_sign_in());
    assert_eq!(
        signed_out.guest_links_denied(),
        Some("Guest links need Ortres Connect.")
    );
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    signed_out.set_flag("guestSharingEnabled", true, &on_mutation);
    assert!(!signed_out.settings.guest_sharing_enabled);
    assert!(sent.lock().unwrap().is_empty());
    signed_out.set_flag("guestSharingEnabled", true, &on_mutation);

    let mut enabled = LabsModel::from_fixture(&json!({
        "cloudConfigured": true,
        "signedIn": true,
        "settings": { "guestSharingEnabled": true },
        "managedDenial": "Denied"
    }));
    assert_eq!(enabled.guest_links_denied(), None);
    enabled.set_flag("guestSharingEnabled", false, &on_mutation);
    assert!(!enabled.settings.guest_sharing_enabled);

    let mut read_only = LabsModel::from_fixture(&json!({
        "environment": { "canWrite": false }
    }));
    read_only.set_flag("workflowsEnabled", true, &on_mutation);
    assert!(!read_only.settings.workflows_enabled);
    assert_eq!(sent.lock().unwrap().len(), 1);
}

#[test]
fn keyboard_activation_and_visible_range_work() {
    let mut model = LabsModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    model.move_selection(1);
    model.activate_selected(&on_mutation);
    assert!(!model.settings.linked_environments_enabled);
    model.move_selection(-1);
    model.activate_selected(&on_mutation);
    assert!(model.settings.boring_sidebar_enabled);
    assert_eq!(visible_range(0.0, 112.0, 56.0, 10), 0..2);
    assert_eq!(visible_range(112.0, 112.0, 56.0, 10), 2..4);
    assert_eq!(visible_range(2000.0, 112.0, 56.0, 3), 3..3);
    assert_eq!(visible_range(0.0, 0.0, 56.0, 3), 0..0);
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/LabsSettingsPanel.tsx",
        "apps/web/src/routes/_chat.settings.beta.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let normalize = |text: &str| {
        text.replace('’', "'")
            .replace("’", "'")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
            .split_whitespace()
            .collect::<String>()
    };
    let sources = normalize(&sources);
    for text in [
        copy::BETA,
        copy::BORING_SIDEBAR,
        copy::BORING_SIDEBAR_DESCRIPTION,
        copy::BORING_SIDEBAR_MULTILINE,
        copy::BORING_SIDEBAR_MULTILINE_DESCRIPTION,
        copy::SIGN_IN,
        copy::GUEST_LINKS,
        copy::GUEST_LINKS_SIGN_IN_DESCRIPTION,
        copy::GUEST_LINKS_DESCRIPTION_1,
        copy::SHARING_ACCESS,
        copy::GUEST_LINKS_DESCRIPTION_2,
        copy::LINKED_ENVIRONMENTS,
        copy::LINKED_ENVIRONMENTS_DESCRIPTION_1,
        copy::CONNECTIONS,
        copy::LINKED_ENVIRONMENTS_DESCRIPTION_2,
        copy::WORKFLOWS,
        copy::WORKFLOWS_DESCRIPTION,
        copy::SKIPPED_RUNS_DESCRIPTION,
        copy::RESET_SKIPPED_RUNS,
        copy::SKIPPED_RUNS_KEPT,
        copy::MIXED,
        copy::SUGGEST_NEXT_PROMPT,
        copy::PROMPT_SUGGESTIONS_DESCRIPTION,
        copy::SIMLOCK_HOSTS,
        copy::SIMLOCK,
        copy::DEVICES,
        copy::SIMLOCK_DESCRIPTION_1,
        copy::SIMLOCK_POOL,
        copy::SIMLOCK_DESCRIPTION_2,
        copy::FAST_WORKTREE,
        copy::FAST_WORKTREE_DESCRIPTION,
    ] {
        assert!(
            sources.contains(&normalize(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_both_pages_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        for page in [Page::Labs, Page::Beta] {
            let opening = cx.update(|cx| {
                open_screen(
                    cx,
                    theme.clone(),
                    page,
                    LabsModel::recorded(),
                    Arc::new(|_| {}),
                    Arc::new(|_| {}),
                )
            });
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the settings window opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the settings screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
