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

#[test]
fn recorded_fixture_holds_every_general_setting() {
    let model = GeneralModel::recorded();
    assert_eq!(model.settings, GeneralSettings::default());
    assert!(!model.desktop);
    assert!(model.can_write);
    assert_eq!(model.managed_organization, None);
    assert_eq!(model.locales, vec!["en".to_owned()]);
    assert_eq!(model.notification_mode_options().len(), 4);
    assert_eq!(model.project_order_options().len(), 3);
    assert_eq!(model.quit_options().len(), 3);
    assert_eq!(model.timestamp_options().len(), 3);
}

#[test]
fn a_toggle_sends_one_settings_patch_and_updates_the_model() {
    let mut model = GeneralModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    model.mutate(&[("inAppNotificationsEnabled", json!(true))], &on_mutation);
    assert!(model.settings.in_app_notifications_enabled);
    assert_eq!(model.flag("inAppNotificationsEnabled"), Some(true));
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0], json!({ "inAppNotificationsEnabled": true }));
}

#[test]
fn project_grouping_toggle_keeps_the_last_enabled_mode_out_of_the_patch() {
    let mut model = GeneralModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    model.mutate(
        &[("sidebarProjectGroupingMode", json!("separate"))],
        &on_mutation,
    );
    assert!(!model.flag("sidebarProjectGroupingMode").unwrap());
    assert_eq!(
        sent.lock().unwrap()[0],
        json!({ "sidebarProjectGroupingMode": "separate" })
    );
    assert!(!model.is_default("sidebarProjectGroupingMode"));
    let default = model.reset_value("sidebarProjectGroupingMode").unwrap();
    model.mutate(&[("sidebarProjectGroupingMode", default)], &on_mutation);
    assert_eq!(model.settings.sidebar_project_grouping_mode, "repository");
    assert!(model.is_default("sidebarProjectGroupingMode"));
}

#[test]
fn resets_use_the_defaults_and_notifications_and_selects_accept_known_values() {
    let mut model = GeneralModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    model.mutate(
        &[("notificationMode", json!("notifications-and-sound"))],
        &on_mutation,
    );
    assert_eq!(
        model.selection("notificationMode"),
        Some("notifications-and-sound")
    );
    model.mutate(&[("confirmThreadDelete", json!(false))], &on_mutation);
    assert_eq!(model.reset_value("confirmThreadDelete"), Some(json!(true)));
    model.mutate(&[("confirmThreadDelete", json!(true))], &on_mutation);
    assert!(model.is_default("confirmThreadDelete"));
    model.mutate(&[("timestampFormat", json!("24-hour"))], &on_mutation);
    assert_eq!(model.selection("timestampFormat"), Some("24-hour"));
    assert_eq!(sent.lock().unwrap().len(), 4);
}

#[test]
fn a_read_only_connection_never_sends_a_patch() {
    let mut model = GeneralModel::from_fixture(&json!({
        "settings": { "notificationMode": "off" },
        "canWrite": false
    }));
    let called = Arc::new(Mutex::new(false));
    let sink = Arc::clone(&called);
    let on_mutation: OnMutation = Arc::new(move |_| *sink.lock().unwrap() = true);
    model.mutate(&[("inAppNotificationsEnabled", json!(true))], &on_mutation);
    assert!(!*called.lock().unwrap());
    assert!(!model.settings.in_app_notifications_enabled);
}

#[test]
fn the_desktop_fixture_adds_the_quit_shortcut_row() {
    let model = GeneralModel::from_fixture(&json!({
        "settings": {},
        "desktop": true,
        "managedOrganization": "Example"
    }));
    assert!(model.desktop);
    assert_eq!(model.managed_organization.as_deref(), Some("Example"));
    assert_eq!(model.selection("confirmQuit"), Some("hold"));
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/SettingsPanels.tsx",
        "apps/web/src/components/settings/NotificationSettings.tsx",
        "apps/web/src/components/settings/SettingsSidebarNav.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/threadNotifications.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::GENERAL,
        copy::NOTIFICATIONS,
        copy::THREAD_NOTIFICATIONS,
        copy::THREAD_NOTIFICATIONS_DESCRIPTION,
        copy::IN_APP_NOTIFICATIONS,
        copy::IN_APP_NOTIFICATIONS_DESCRIPTION,
        copy::SIDEBAR,
        copy::PROJECT_GROUPING,
        copy::PROJECT_GROUPING_DESCRIPTION,
        copy::PROJECT_ORDER,
        copy::PROJECT_ORDER_DESCRIPTION,
        copy::WORKING_SECTION,
        copy::WORKING_SECTION_DESCRIPTION,
        copy::CONFIRMATIONS,
        copy::KEEP_RUNNING,
        copy::KEEP_RUNNING_DESCRIPTION,
        copy::UNPIN_CONFIRMATION,
        copy::UNPIN_CONFIRMATION_DESCRIPTION,
        copy::ARCHIVE_CONFIRMATION,
        copy::ARCHIVE_CONFIRMATION_DESCRIPTION,
        copy::DELETE_CONFIRMATION,
        copy::DELETE_CONFIRMATION_DESCRIPTION,
        copy::TERMINAL_CLOSE_CONFIRMATION,
        copy::TERMINAL_CLOSE_CONFIRMATION_DESCRIPTION,
        copy::QUIT_SHORTCUT_BEHAVIOR,
        copy::QUIT_SHORTCUT_BEHAVIOR_DESCRIPTION,
        copy::DISPLAY,
        copy::LANGUAGE,
        copy::LANGUAGE_DESCRIPTION,
        copy::TIME_FORMAT,
        copy::TIME_FORMAT_DESCRIPTION,
        copy::SYSTEM_DEFAULT,
        copy::OFF,
        copy::NOTIFICATIONS_ONLY,
        copy::SOUND_ONLY,
        copy::NOTIFICATIONS_WITH_SOUND,
        copy::LAST_USER_MESSAGE,
        copy::CREATED_AT,
        copy::MANUAL,
        copy::DIRECT,
        copy::HOLD,
        copy::DOUBLE_PRESS,
        copy::HOUR_12,
        copy::HOUR_24,
        copy::RESET_PROJECT_GROUPING,
        copy::RESET_PROJECT_ORDER,
        copy::RESET_WORKING_SECTION,
        copy::RESET_UNPIN,
        copy::RESET_ARCHIVE,
        copy::RESET_DELETE,
        copy::RESET_TERMINAL,
        copy::RESET_QUIT,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

const CHOICES: [&str; 5] = [
    "notificationMode",
    "sidebarProjectSortOrder",
    "confirmQuit",
    "language",
    "timestampFormat",
];

#[test]
fn every_choice_shows_words_and_not_the_stored_value() {
    let model = GeneralModel::recorded();
    for key in CHOICES {
        let value = model.selection(key).unwrap();
        let options = choice_options(key, &model.locales);
        assert!(
            options.iter().any(|(option, _)| option == value),
            "{key} has no option for {value}"
        );
        assert!(
            options
                .iter()
                .all(|(_, label)| !label.contains('_') && !label.starts_with(char::is_lowercase)),
            "{key} shows a stored value: {options:?}"
        );
    }
}

#[gpui_kit::test]
fn renders_the_recorded_screen_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let opening =
            cx.update(|cx| open_screen(cx, theme, GeneralModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the settings window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the settings screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui_kit::test]
fn a_change_is_saved_and_followed_by_every_open_screen(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| cx.set_global(Live::offline()));
    let first = cx.update(|cx| cx.new(|cx| GeneralScreen::live(Theme::light(), cx)));
    let second = cx.update(|cx| cx.new(|cx| GeneralScreen::live(Theme::light(), cx)));
    first.update(cx, |screen, cx| screen.toggle("confirmThreadDelete", cx));
    cx.run_until_parked();
    second.read_with(cx, |screen, _| {
        assert_eq!(screen.model().flag("confirmThreadDelete"), Some(false));
    });
    cx.update(|cx| {
        let saved = Live::get(cx).unwrap().preferences().values().clone();
        assert_eq!(saved, json!({ "confirmThreadDelete": false }));
    });
}
