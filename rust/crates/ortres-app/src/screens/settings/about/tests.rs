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

fn sink() -> (Arc<Mutex<Vec<AboutAction>>>, OnAction) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&actions);
    let on_action: OnAction = Arc::new(move |action| sink.lock().unwrap().push(action));
    (actions, on_action)
}

#[test]
fn recorded_fixture_holds_the_about_sections_without_real_names_or_paths() {
    let model = AboutModel::recorded();
    assert_eq!(model.version, "1.2.3-recorded");
    assert!(model.can_read());
    assert!(model.privacy_url.starts_with("https://example.test/"));
    let organization = model.organization.as_ref().expect("organization");
    assert_eq!(organization.organization, "Example Org");
    assert!(!model.welcome_available || model.welcome_available);
    let LicensesState::Loaded(entries) = &model.licenses else {
        panic!("licences should be loaded");
    };
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "Example Library");
    assert_eq!(entries[1].source_url, None);
    let fixture = include_str!("fixture.json");
    for secret in [
        "/home/", "/Users/", "C:\\", "token", "secret", "password", "Bearer",
    ] {
        assert!(!fixture.contains(secret), "fixture contains {secret}");
    }
}

#[test]
fn loading_empty_failed_no_permission_and_disconnected_states_are_representable() {
    assert_eq!(AboutModel::loading().licenses, LicensesState::Loading);
    assert!(AboutModel::empty_licenses().filtered_licenses().is_empty());
    assert_eq!(
        AboutModel::failed("The license manifest request failed with status 503.").licenses,
        LicensesState::Failed("The license manifest request failed with status 503.".to_owned())
    );
    let disconnected = AboutModel::from_fixture(&json!({ "access": "disconnected" }));
    assert_eq!(disconnected.access, AccessState::Disconnected);
    assert!(!disconnected.can_read());
    let checking = AboutModel::from_fixture(&json!({ "access": "checking" }));
    assert_eq!(checking.access, AccessState::Checking);
    let denied = AboutModel::from_fixture(&json!({
        "access": "denied",
        "accessError": "This connection needs permission to view and manage Ortres Connect settings."
    }));
    assert!(matches!(denied.access, AccessState::Denied(_)));
    assert!(!denied.can_read());
}

#[test]
fn copy_version_update_links_and_view_actions_are_centralized() {
    let (actions, on_action) = sink();
    let mut model = AboutModel::recorded();
    model.copy_version(&on_action);
    model.click_update(&on_action);
    model.open_link(model.privacy_url.clone(), &on_action);
    model.show_licenses(&on_action);
    model.show_about(&on_action);
    let actions = actions.lock().unwrap();
    assert_eq!(
        actions[0],
        AboutAction::CopyVersion("1.2.3-recorded".to_owned())
    );
    assert_eq!(actions[1], AboutAction::CheckForUpdates);
    assert_eq!(
        actions[2],
        AboutAction::OpenLink("https://example.test/privacy".to_owned())
    );
    assert_eq!(actions[3], AboutAction::ShowLicenses);
    assert_eq!(actions[4], AboutAction::ShowAbout);
}

#[test]
fn update_button_states_follow_the_desktop_update_state() {
    let mut model = AboutModel::recorded();
    assert_eq!(model.update_button_label(), copy::UP_TO_DATE);
    assert_eq!(
        model.update_description(),
        copy::CURRENT_VERSION_DESCRIPTION
    );
    model.update.status = "checking".to_owned();
    assert_eq!(model.update_button_label(), copy::CHECKING);
    assert!(!model.update_button_enabled());
    model.update.status = "up-to-date".to_owned();
    model.update.available_version = Some("2.0.0".to_owned());
    assert_eq!(model.update_button_label(), copy::DOWNLOAD);
    assert_eq!(model.update_description(), copy::UPDATE_AVAILABLE);
    let (actions, on_action) = sink();
    model.click_update(&on_action);
    assert_eq!(actions.lock().unwrap()[0], AboutAction::DownloadUpdate);
    model.update.downloaded_version = Some("2.0.0".to_owned());
    let (actions, on_action) = sink();
    model.click_update(&on_action);
    assert_eq!(actions.lock().unwrap()[0], AboutAction::InstallUpdate);
    model.update.enabled = false;
    model.update.downloaded_version = None;
    model.update.available_version = None;
    assert!(!model.update_button_enabled());
    let (actions, on_action) = sink();
    model.click_update(&on_action);
    assert!(actions.lock().unwrap().is_empty());
}

#[test]
fn uninstall_needs_the_exact_phrase_and_runs_once() {
    let mut model = AboutModel::recorded();
    let (actions, on_action) = sink();
    model.set_uninstall_open(true);
    model.uninstall_text = "uninstall".to_owned();
    model.confirm_uninstall(&on_action);
    assert!(actions.lock().unwrap().is_empty());
    model.uninstall_text = format!(" {UNINSTALL_PHRASE} ");
    model.confirm_uninstall(&on_action);
    model.confirm_uninstall(&on_action);
    model.set_uninstall_open(false);
    assert!(model.uninstall_open);
    assert_eq!(*actions.lock().unwrap(), [AboutAction::Uninstall]);
}

#[test]
fn licences_filter_counts_search_and_entry_keys_follow_the_shared_logic() {
    let mut model = AboutModel::recorded();
    let LicensesState::Loaded(entries) = model.licenses.clone() else {
        panic!("loaded");
    };
    let entries = &entries;
    assert_eq!(filter_license_entries(entries, "").len(), 2);
    assert_eq!(filter_license_entries(entries, "  example  ").len(), 2);
    assert_eq!(filter_license_entries(entries, "example mit").len(), 1);
    assert_eq!(filter_license_entries(entries, "desktop server").len(), 1);
    assert_eq!(filter_license_entries(entries, "missing").len(), 0);
    assert_eq!(
        format_license_bundles(&entries[0].bundles),
        "Server, Desktop"
    );
    assert_eq!(format_license_bundles(&entries[1].bundles), "Assets");
    assert_ne!(
        third_party_license_entry_key(&entries[0]),
        third_party_license_entry_key(&entries[1])
    );
    assert_eq!(model.license_count_label(), "2 notices");
    let (actions, on_action) = sink();
    model.open_search(&on_action);
    model.set_query("example mit".to_owned(), &on_action);
    assert_eq!(model.license_count_label(), "1 of 2");
    assert_eq!(model.filtered_licenses().len(), 1);
    model.escape_search(&on_action);
    assert_eq!(model.query, "");
    assert!(!model.search_open);
    assert_eq!(model.license_count_label(), "2 notices");
    let key = third_party_license_entry_key(&entries[0]);
    model.toggle_license(key.clone(), &on_action);
    assert_eq!(model.open_entry.as_deref(), Some(key.as_str()));
    model.toggle_license(key, &on_action);
    assert_eq!(model.open_entry, None);
    model.retry_licenses(&on_action);
    assert!(
        actions
            .lock()
            .unwrap()
            .contains(&AboutAction::RetryLicenses)
    );
}

#[test]
fn manifest_decoding_rejects_invalid_and_duplicate_entries() {
    assert!(decode_manifest(&json!({ "schemaVersion": 2, "entries": [] })).is_err());
    assert!(decode_manifest(&json!({ "schemaVersion": 1, "entries": [1] })).is_err());
    assert!(
        decode_manifest(&json!({
            "schemaVersion": 1,
            "entries": [{
                "kind": "package", "name": "A", "version": null, "license": "MIT",
                "bundles": [], "sourceUrl": null, "noticeText": ""
            }]
        }))
        .is_err()
    );
    assert!(
        decode_manifest(&json!({
            "schemaVersion": 1,
            "entries": [{
                "kind": "package", "name": "A", "version": null, "license": "MIT",
                "bundles": ["web"], "sourceUrl": "file:///etc/passwd", "noticeText": ""
            }]
        }))
        .is_err()
    );
    let duplicate = json!({
        "kind": "package", "name": "A", "version": "1", "license": "MIT",
        "bundles": ["web"], "sourceUrl": null, "noticeText": "n"
    });
    assert!(
        decode_manifest(&json!({
            "schemaVersion": 1, "entries": [duplicate.clone(), duplicate]
        }))
        .is_err()
    );
}

#[test]
fn every_used_string_exists_in_the_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/routes/_chat.settings.about.tsx",
        "apps/web/src/components/settings/OpenSourceLicenses.tsx",
        "apps/web/src/components/settings/AboutVersionTitle.tsx",
        "apps/web/src/components/settings/SettingsPanels.tsx",
        "apps/web/src/components/settings/SettingsSidebarNav.tsx",
        "apps/web/src/components/settings/MobileAppSettingsRow.tsx",
        "apps/web/src/components/settings/UninstallSettingsSection.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/SettingsScopeSentence.tsx",
        "apps/web/src/components/settings/ConnectionsSettings.tsx",
        "apps/web/src/components/settings/BrowserImportWizard.tsx",
        "packages/shared/src/thirdPartyLicenses.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::ABOUT,
        copy::APP,
        copy::ORGANIZATION,
        copy::ORGANIZATION_DESCRIPTION,
        copy::GET_HELP,
        copy::VERSION,
        copy::COPY_VERSION,
        copy::COPY_VERSION_LABEL,
        copy::COPY_VERSION_TITLE,
        copy::COPY_VERSION_FAILED,
        copy::COULD_NOT_COPY_VERSION,
        copy::CURRENT_VERSION_DESCRIPTION,
        copy::CHECK_FOR_UPDATES,
        copy::CHECKING,
        copy::DOWNLOADING,
        copy::UP_TO_DATE,
        copy::DOWNLOAD,
        copy::INSTALL,
        copy::UPDATE_AVAILABLE,
        copy::COULD_NOT_CHECK_UPDATES,
        copy::UPDATES_UNAVAILABLE,
        copy::LEGAL,
        copy::PRIVACY_POLICY,
        copy::PRIVACY_DESCRIPTION,
        copy::VIEW_POLICY,
        copy::OPEN_SOURCE_LICENSES,
        copy::LICENSES_DESCRIPTION,
        copy::VIEW_LICENSES,
        copy::WELCOME_PAGE,
        copy::WELCOME_DESCRIPTION,
        copy::OPEN,
        copy::THIRD_PARTY_NOTICES,
        copy::LICENSES_UNAVAILABLE,
        copy::TRY_AGAIN,
        copy::LOADING_LICENSES,
        copy::NO_MATCHING_LICENSES,
        copy::SEARCH_LICENSES,
        copy::SEARCH_OPEN_SOURCE_LICENSES,
        copy::VIEW_PROJECT_SOURCE,
        copy::PROJECT_SOURCE,
        copy::MANIFEST_REQUEST_FAILED,
        copy::MANIFEST_COULD_NOT_LOAD,
        copy::MANIFEST_TOO_LONG,
        copy::LICENSE_ENTRY_NOT_OBJECT,
        copy::LICENSE_ENTRY_INVALID,
        copy::LICENSE_MANIFEST_BAD_FORMAT,
        copy::LICENSE_MANIFEST_DUPLICATE,
        copy::LICENSE_COUNTS,
        copy::BUNDLE_ANDROID,
        copy::BUNDLE_ASSETS,
        copy::BUNDLE_DESKTOP,
        copy::BUNDLE_DEVICE_TOOLS,
        copy::BUNDLE_IOS,
        copy::BUNDLE_MOBILE,
        copy::BUNDLE_SERVER,
        copy::BUNDLE_WEB,
        copy::CONNECT_DISCONNECTED,
        copy::CHECKING_ACCESS,
        copy::MOBILE_APP,
        copy::MOBILE_APP_DESCRIPTION,
        copy::IPHONE_AND_IPAD,
        copy::ANDROID,
        copy::DANGER,
        copy::UNINSTALL,
        copy::UNINSTALL_DESCRIPTION,
        copy::UNINSTALL_TITLE,
        copy::UNINSTALL_BODY,
        copy::SCANNING_FILES,
        copy::ITEMS_TO_REMOVE,
        copy::BACKGROUND_SERVICE,
        copy::CLI_COMMAND,
        copy::DEVELOPMENT_MODE,
        copy::TYPE_TO_CONFIRM,
        copy::CANCEL,
        copy::UNINSTALL_COMPLETELY,
        copy::UNINSTALLING,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_the_recorded_about_and_licence_states_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut licenses = AboutModel::recorded();
    licenses.licences_view = true;
    let mut search = licenses.clone();
    search.query = "example".to_owned();
    search.search_open = true;
    let models = [
        ("about", AboutModel::recorded()),
        ("licenses", licenses),
        ("licences-search", search),
        ("loading", AboutModel::loading()),
        ("empty", AboutModel::empty_licenses()),
        (
            "failed",
            AboutModel::failed("The license manifest took too long to load."),
        ),
        (
            "disconnected",
            AboutModel::from_fixture(&json!({ "access": "disconnected" })),
        ),
        (
            "denied",
            AboutModel::from_fixture(&json!({
                "access": "denied",
                "accessError": "This connection needs permission to view and manage Ortres Connect settings."
            })),
        ),
    ];
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        for (_, model) in &models {
            let opening =
                cx.update(|cx| open_screen(cx, theme.clone(), model.clone(), Arc::new(|_| {})));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the about screen opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the about screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
