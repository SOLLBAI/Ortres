use std::future::Future as _;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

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

#[test]
fn recorded_fixture_groups_sorts_and_labels_threads() {
    let model = ArchivedModel::recorded();
    assert_eq!(model.view_state(), ArchivedViewState::Ready);
    let groups = model.groups();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].key, "group-shop");
    assert_eq!(groups[0].title, "Shop");
    assert_eq!(groups[0].first_row, 0);
    assert_eq!(
        groups[0]
            .threads
            .iter()
            .map(|thread| thread.id.as_str())
            .collect::<Vec<_>>(),
        vec!["thread-3", "thread-1"]
    );
    assert_eq!(groups[1].key, "env-local:project-docs");
    assert_eq!(groups[1].title, "Docs");
    assert_eq!(groups[1].first_row, 2);
    assert_eq!(groups[1].threads[0].id, "thread-2");

    let thread = &groups[0].threads[1];
    assert_eq!(thread.environment_label, "This device (env-local)");
    assert_eq!(
        thread.description(true, model.now_ms),
        "This device (env-local) · Archived 6h ago · Created 2d ago"
    );
    assert_eq!(
        thread.description(false, model.now_ms),
        "Archived 6h ago · Created 2d ago"
    );
    assert_eq!(model.total_rows(), 3);
}

#[test]
fn scope_limits_projects_and_logical_groups_follow_the_web_rules() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut project_value = value.clone();
    project_value["scope"] = json!({
        "kind": "project",
        "members": [{ "environmentId": "env-local", "id": "project-docs" }],
        "environmentIds": ["env-local"]
    });
    let project_model = ArchivedModel::from_fixture(&project_value);
    let groups = project_model.groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].title, "Docs");
    assert_eq!(groups[0].threads[0].id, "thread-2");

    let mut checkout_value = value.clone();
    checkout_value["scope"] = json!({
        "kind": "checkout",
        "members": [{ "environmentId": "env-local", "id": "project-shop" }],
        "environmentIds": ["env-local"]
    });
    let checkout_model = ArchivedModel::from_fixture(&checkout_value);
    let groups = checkout_model.groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0].key, "env-local:project-shop",
        "one environment needs no logical group"
    );
    assert_eq!(
        groups[0]
            .threads
            .iter()
            .map(|thread| thread.id.as_str())
            .collect::<Vec<_>>(),
        vec!["thread-1"]
    );

    let label = scope_environment_labels(
        &ScopeEnvironment {
            environment_id: "one".into(),
            label: "Work".into(),
            display_url: Some("https://work.example.invalid".into()),
        },
        &[
            ScopeEnvironment {
                environment_id: "one".into(),
                label: "Work".into(),
                display_url: Some("https://work.example.invalid".into()),
            },
            ScopeEnvironment {
                environment_id: "two".into(),
                label: "Work".into(),
                display_url: Some("https://work-two.example.invalid".into()),
            },
        ],
    );
    assert_eq!(label.primary, "Work");
    assert_eq!(label.secondary, "work.example.invalid");

    let unique = scope_environment_labels(
        &ScopeEnvironment {
            environment_id: "one".into(),
            label: "Personal".into(),
            display_url: None,
        },
        &[ScopeEnvironment {
            environment_id: "one".into(),
            label: "Personal".into(),
            display_url: None,
        }],
    );
    assert_eq!(unique.secondary, "");
}

#[test]
fn every_state_has_the_web_copy() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut loading = value.clone();
    loading["isLoading"] = json!(true);
    assert_eq!(
        ArchivedModel::from_fixture(&loading).view_state(),
        ArchivedViewState::Loading
    );

    let mut empty = value.clone();
    empty["snapshots"] = json!([]);
    let empty_model = ArchivedModel::from_fixture(&empty);
    assert_eq!(empty_model.view_state(), ArchivedViewState::Empty);
    assert_eq!(empty_model.groups().len(), 0);

    let mut failed = value.clone();
    failed["error"] = json!("The connection closed.");
    let failed_model = ArchivedModel::from_fixture(&failed);
    assert_eq!(failed_model.view_state(), ArchivedViewState::Failed);
    assert_eq!(
        failed_model.error.as_deref(),
        Some("The connection closed.")
    );

    let mut no_permission = value.clone();
    no_permission["canRead"] = json!(false);
    assert_eq!(
        ArchivedModel::from_fixture(&no_permission).view_state(),
        ArchivedViewState::NoPermission
    );

    let mut disconnected = value.clone();
    disconnected["disconnected"] = json!(true);
    assert_eq!(
        ArchivedModel::from_fixture(&disconnected).view_state(),
        ArchivedViewState::Disconnected
    );

    assert!(copy::LOADING_ARCHIVED_THREADS.contains("Loading"));
    assert_eq!(
        copy::COULD_NOT_LOAD_ARCHIVED_THREADS,
        "Could not load archived threads"
    );
    assert_eq!(copy::NO_ARCHIVED_THREADS, "No archived threads");
    assert_eq!(
        copy::CHECKING_CONNECTED_ENVIRONMENTS,
        "Checking connected environments."
    );
    assert_eq!(
        copy::ARCHIVED_THREADS_APPEAR_HERE,
        "Archived threads will appear here."
    );
}

#[test]
fn actions_are_central_and_keep_pending_state_until_finished() {
    let mut model = ArchivedModel::recorded();
    let thread = model.groups()[0].threads[0].clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let refreshed = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let action_calls = Arc::clone(&calls);
    let action_seen = Arc::clone(&seen);
    let on_action: OnArchiveAction = Arc::new(move |thread, action| {
        action_calls.fetch_add(1, Ordering::SeqCst);
        action_seen
            .lock()
            .unwrap()
            .push((thread.id.clone(), action));
        ActionOutcome::Success
    });
    let refresh_count = Arc::clone(&refreshed);
    let on_refresh: OnRefresh = Arc::new(move || {
        refresh_count.fetch_add(1, Ordering::SeqCst);
    });

    model.perform_action(&thread, ArchiveAction::Unarchive, &on_action, &on_refresh);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(refreshed.load(Ordering::SeqCst), 1);
    assert!(model.pending_keys.is_empty());
    assert!(model.toasts.is_empty());
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[("thread-3".to_owned(), ArchiveAction::Unarchive)]
    );

    model.pending_keys.insert(thread.scoped_key());
    model.perform_action(&thread, ArchiveAction::Delete, &on_action, &on_refresh);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    model.pending_keys.clear();

    let failed_action: OnArchiveAction = Arc::new(|_, _| ActionOutcome::Failure("denied".into()));
    model.perform_action(&thread, ArchiveAction::Delete, &failed_action, &on_refresh);
    assert_eq!(model.toasts.len(), 1);
    assert_eq!(model.toasts[0].title, copy::FAILED_TO_DELETE);
    assert_eq!(model.toasts[0].description.as_deref(), Some("denied"));
    assert!(model.pending_keys.is_empty());

    let interrupted: OnArchiveAction = Arc::new(|_, _| ActionOutcome::Interrupted);
    model.perform_action(&thread, ArchiveAction::Unarchive, &interrupted, &on_refresh);
    assert_eq!(model.toasts.len(), 1);

    model.can_write = false;
    model.perform_action(&thread, ArchiveAction::Unarchive, &on_action, &on_refresh);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    model.can_write = true;

    model.report_context_failure("");
    assert_eq!(model.toasts.len(), 2);
    assert_eq!(model.toasts[1].title, copy::ARCHIVED_THREAD_ACTION_FAILED);
    assert_eq!(
        model.toasts[1].description.as_deref(),
        Some(copy::AN_ERROR_OCCURRED)
    );

    let menu = ArchivedModel::context_menu_items();
    assert_eq!(menu.len(), 2);
    assert_eq!(menu[0], (copy::UNARCHIVE, ArchiveAction::Unarchive, false));
    assert_eq!(menu[1], (copy::DELETE, ArchiveAction::Delete, true));
}

#[test]
fn long_lists_only_take_the_rows_near_the_viewport() {
    let mut value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let threads: Vec<Value> = (0..5_000)
        .map(|index| {
            json!({
                "id": format!("thread-{index}"),
                "projectId": "project-shop",
                "title": format!("Thread {index}"),
                "archivedAt": "2025-01-16T08:00:00.000Z",
                "createdAt": "2025-01-14T09:00:00.000Z"
            })
        })
        .collect();
    value["snapshots"] = json!([
        {
            "environmentId": "env-local",
            "snapshot": {
                "projects": [{ "id": "project-shop", "title": "Shop" }],
                "threads": threads
            }
        }
    ]);
    value["scope"] = json!({ "kind": "all", "members": [], "environmentIds": ["env-local"] });
    let model = ArchivedModel::from_fixture(&value);
    assert_eq!(model.total_rows(), 5_000);
    let visible = visible_row_range(0.0, 720.0, 5_000);
    let expected =
        ((720.0 + 2.0 * ARCHIVED_OVERSCAN_PX) / ESTIMATED_ARCHIVED_ROW_PX).ceil() as usize + 1;
    assert!(
        visible.len() <= expected,
        "{} <= {}",
        visible.len(),
        expected
    );
    assert!(visible.start == 0);
    let mid = visible_row_range(20_000.0, 720.0, 5_000);
    assert!(mid.start > 0 && mid.end <= 5_000 && mid.len() <= expected);
    assert_eq!(visible_row_range(0.0, 720.0, 0), 0..0);

    let mut screen_model = ArchivedModel::recorded();
    let on_action: OnArchiveAction = Arc::new(|_, _| ActionOutcome::Interrupted);
    let on_refresh: OnRefresh = Arc::new(|| {});
    let mut screen =
        ArchivedScreen::new(Theme::light(), screen_model.clone(), on_action, on_refresh);
    screen.scroll_by(100.0);
    assert_eq!(screen.scroll_top(), 100.0);
    screen.page_down();
    assert!(screen.scroll_top() > 100.0);
    screen.page_up();
    screen.home();
    assert_eq!(screen.scroll_top(), 0.0);
    screen.end();
    assert!(screen.scroll_top() >= 0.0);
    screen_model.toasts.clear();
    let range = visible_row_range(
        screen.scroll_top(),
        screen.viewport_height,
        screen_model.total_rows(),
    );
    assert!(range.end <= 3);
}

#[test]
fn relative_time_matches_the_web_labels() {
    assert_eq!(parse_iso_millis("1970-01-01T00:00:00.000Z"), Some(0));
    assert_eq!(
        relative_label("2025-01-16T08:00:00.000Z", 1737036000000).as_deref(),
        Some("6h ago")
    );
    assert_eq!(
        relative_label("2025-01-16T13:59:30.000Z", 1737036000000).as_deref(),
        Some("just now")
    );
    assert_eq!(
        relative_label("2025-01-16T13:55:00.000Z", 1737036000000).as_deref(),
        Some("5m ago")
    );
    assert_eq!(
        relative_label("2025-01-14T09:00:00.000Z", 1737036000000).as_deref(),
        Some("2d ago")
    );
    assert_eq!(relative_label("not a time", 1737036000000), None);
}

#[test]
fn fixture_contains_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\",
        "sk-",
        "ghp_",
        "Bearer ",
        "~/.ortres",
    ] {
        assert!(!fixture.contains(forbidden), "fixture mentions {forbidden}");
    }
    let value: Value = serde_json::from_str(fixture).unwrap();
    let model = ArchivedModel::from_fixture(&value);
    assert!(model.scope.environment_ids.len() >= 2);
    assert!(
        model
            .project_groups
            .iter()
            .all(|group| !group.project_key.is_empty())
    );
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/ArchivedThreadsPanel.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/settingsScopeAxis.ts",
        "apps/web/src/timestampFormat.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::ARCHIVE,
        copy::ARCHIVED_THREADS,
        copy::UNARCHIVE,
        copy::UNARCHIVE_THREAD,
        copy::FAILED_TO_UNARCHIVE,
        copy::DELETE,
        copy::DELETE_THREAD,
        copy::FAILED_TO_DELETE,
        copy::AN_ERROR_OCCURRED,
        copy::ARCHIVED_THREAD_ACTION_FAILED,
        copy::ARCHIVED,
        copy::CREATED,
        copy::LOADING_ARCHIVED_THREADS,
        copy::COULD_NOT_LOAD_ARCHIVED_THREADS,
        copy::NO_ARCHIVED_THREADS,
        copy::CHECKING_CONNECTED_ENVIRONMENTS,
        copy::ARCHIVED_THREADS_APPEAR_HERE,
        copy::JUST_NOW,
        copy::MINUTES_AGO,
        copy::HOURS_AGO,
        copy::DAYS_AGO,
        copy::AGO,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
    assert!(sources.contains("settings/archived"));
}

#[gpui_kit::test]
fn renders_the_recorded_screen_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let on_action: OnArchiveAction = Arc::new(|_, _| ActionOutcome::Success);
        let on_refresh: OnRefresh = Arc::new(|| {});
        let opening = cx
            .update(|cx| open_screen(cx, theme, ArchivedModel::recorded(), on_action, on_refresh));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the settings window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the archived screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui_kit::test]
fn renders_loading_empty_failed_no_permission_and_disconnected(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let cases = [
        json!({ "isLoading": true }),
        json!({ "snapshots": [] }),
        json!({ "error": "The connection closed." }),
        json!({ "canRead": false }),
        json!({ "disconnected": true }),
    ];
    for patch in cases {
        let mut fixture = value.clone();
        for (key, patch_value) in patch.as_object().unwrap() {
            fixture[key] = patch_value.clone();
        }
        let model = ArchivedModel::from_fixture(&fixture);
        assert_ne!(model.view_state(), ArchivedViewState::Ready);
        let on_action: OnArchiveAction = Arc::new(|_, _| ActionOutcome::Success);
        let on_refresh: OnRefresh = Arc::new(|| {});
        let opening = cx.update(|cx| open_screen(cx, Theme::light(), model, on_action, on_refresh));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the settings window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the archived state draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
