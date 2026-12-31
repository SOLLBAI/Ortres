use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::{Map, json};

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
    let on_mutation: OnMutation = Arc::new(move |changes| {
        let mut map = Map::new();
        for (key, value) in changes {
            map.insert((*key).to_owned(), value.clone());
        }
        sink.lock().unwrap().push(Value::Object(map));
    });
    (sent, on_mutation)
}

#[test]
fn recorded_fixture_has_all_browser_settings() {
    let model = BrowserModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.desktop);
    assert!(model.can_write);
    assert!(model.agent_browser_access);
    let names: Vec<&str> = model.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Default", "Incognito", "Work"]);
    assert_eq!(model.sleep_after_minutes, 10);
    assert_eq!(model.recording_frame_rate, 30);
    assert!(!model.recording_show_key_presses);
    assert_eq!(model.import_source_profiles.len(), 1);
    assert_eq!(model.import_source_profiles[0].cookie_count, Some(12));
    assert!(can_close_wizard(&model.wizard_step));
}

#[test]
fn changing_a_browser_setting_sends_the_expected_patch() {
    let mut model = BrowserModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(&[("browserSleepAfterMinutes", json!(15))], &on_mutation);
    model.mutate(
        &[("browserRecordingShowKeyPresses", json!(true))],
        &on_mutation,
    );
    model.mutate(&[("enableAgentBrowserAccess", json!(false))], &on_mutation);
    assert_eq!(model.sleep_after_minutes, 15);
    assert!(model.recording_show_key_presses);
    assert!(!model.agent_browser_access);
    let sent = sent.lock().unwrap();
    assert_eq!(sent[0], json!({ "browserSleepAfterMinutes": 15 }));
    assert_eq!(sent[1], json!({ "browserRecordingShowKeyPresses": true }));
    assert_eq!(sent[2], json!({ "enableAgentBrowserAccess": false }));
}

#[test]
fn read_only_and_unavailable_states_send_nothing_and_map_correctly() {
    for (fixture, state) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canManageAccess": false }), LoadState::NoPermission),
    ] {
        let mut model = BrowserModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(&[("browserSleepAfterMinutes", json!(15))], &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
    let mut model = BrowserModel::from_fixture(&json!({ "canWrite": false }));
    let (sent, on_mutation) = sink();
    model.mutate(
        &[("browserAutoShowFloatingPreview", json!(false))],
        &on_mutation,
    );
    assert!(sent.lock().unwrap().is_empty());
    assert!(model.auto_show_floating_preview);
}

#[test]
fn defaults_are_those_of_the_contract() {
    let model = BrowserModel::from_fixture(&json!({}));
    assert!(model.agent_browser_access && model.auto_show_floating_preview);
    assert_eq!(model.link_target, "system");
    assert_eq!(model.sleep_after_minutes, 10);
    assert_eq!(model.search_engine, "duckduckgo");
    assert_eq!(model.viewport, Viewport::Fill);
    assert_eq!(model.recording_frame_rate, 30);
    assert_eq!(model.default_profile_id, "default");
}

#[test]
fn viewports_store_what_the_contract_reads() {
    let phone = Viewport::Fill.picked("iphone-se").unwrap();
    assert_eq!(
        phone.to_value(),
        json!({ "_tag": "preset", "width": 375, "height": 667, "presetId": "iphone-se" })
    );
    assert_eq!(Viewport::from_value(&phone.to_value()), phone);
    assert_eq!(
        phone.picked("responsive").unwrap().to_value(),
        json!({ "_tag": "freeform", "width": 375, "height": 667 })
    );
    assert_eq!(Viewport::freeform(239, 500), None);
    assert_eq!(Viewport::freeform(3840, 3840), None);
    assert!(is_search_url_template("https://example.com/?q=%s"));
    assert!(!is_search_url_template("ftp://example.com/?q=%s"));
}

#[test]
fn wizard_rules_match_web_logic() {
    assert_eq!(
        initial_wizard_step(Some("browserRunning"), 1),
        WizardStep::Quit
    );
    assert_eq!(
        initial_wizard_step(Some("needsFullDiskAccess"), 1),
        WizardStep::FullDiskAccess {
            resume: AccessResume::Configure,
            checked: false
        }
    );
    assert_eq!(
        initial_wizard_step(None, 0),
        WizardStep::Blocked {
            reason: "unknownSourceProfile".to_owned(),
            message: None
        }
    );
    assert_eq!(initial_wizard_step(None, 1), WizardStep::Configure);
    assert!(!can_close_wizard(&WizardStep::Importing));
    assert!(can_close_wizard(&WizardStep::Done {
        imported: 1,
        skipped: 0,
        skipped_domains: vec![],
        target_name: "Default".to_owned()
    }));
    assert!(is_retryable_reason("readFailed"));
    assert!(is_retryable_reason("needsKeychainApproval"));
    assert!(!is_retryable_reason("browserRunning"));
    assert_eq!(format_skipped_domains(&[]), "");
    assert_eq!(format_skipped_domains(&["a.test".to_owned()]), "a.test");
    assert_eq!(
        format_skipped_domains(&["a".to_owned(), "b".to_owned()]),
        "a and b"
    );
    assert_eq!(
        format_skipped_domains(&[
            "a".to_owned(),
            "b".to_owned(),
            "c".to_owned(),
            "d".to_owned()
        ]),
        "a, b, c and 1 more"
    );
    let targets = vec![BrowserProfile {
        id: "p1".to_owned(),
        name: "Default".to_owned(),
    }];
    assert_eq!(
        BrowserModel::initial_target_selection(true, &targets),
        TargetSelection::New
    );
    assert_eq!(
        BrowserModel::initial_target_selection(false, &targets),
        TargetSelection::Existing("p1".to_owned())
    );
    let model = BrowserModel::recorded();
    assert_eq!(
        model.resolve_target(&TargetSelection::Existing("p1".to_owned()), "new", &targets),
        Some(WizardTarget {
            profile_id: "p1".to_owned(),
            name: Some("Default".to_owned())
        })
    );
    assert_eq!(
        model.resolve_target(&TargetSelection::New, "new-id", &targets),
        Some(WizardTarget {
            profile_id: "new-id".to_owned(),
            name: None
        })
    );
}

#[test]
fn source_copy_exists_in_the_web_browser_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/IntegrationsSettings.tsx",
        "apps/web/src/components/settings/BrowserImportWizard.tsx",
        "apps/web/src/components/settings/browserImportWizard.logic.ts",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/AdvancedSettings.tsx",
        "packages/contracts/src/browserProfile.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources).replace("&rsquo;", "’");
    for text in [
        copy::AGENT_ACCESS,
        copy::BROWSING,
        copy::RECORDINGS,
        copy::DESKTOP_ONLY,
        copy::AGENT_BROWSER_ACCESS,
        copy::AGENT_BROWSER_ACCESS_DESCRIPTION,
        copy::RESET_AGENT_BROWSER_ACCESS,
        copy::AUTO_SHOW_FLOATING_PREVIEW,
        copy::RESET_AUTO_SHOW_FLOATING_PREVIEW,
        copy::SLEEP_HIDDEN_TABS,
        copy::RESET_SLEEPING_TABS,
        copy::DEFAULT,
        copy::INCOGNITO,
        copy::BROWSER_PROFILES,
        copy::PROFILES_DESCRIPTION,
        copy::SET_AS_DEFAULT,
        copy::OPEN_LINKS_IN,
        copy::LINKS_DESCRIPTION,
        copy::RESET_LINK_TARGET,
        copy::YOUR_BROWSER,
        copy::ORTRES,
        copy::PREVIEW_DESCRIPTION,
        copy::SLEEP_DESCRIPTION,
        copy::NEVER,
        copy::AFTER_5,
        copy::AFTER_10,
        copy::AFTER_30,
        copy::AFTER_60,
        copy::SEARCH_ENGINE,
        copy::SEARCH_DESCRIPTION,
        copy::RESET_SEARCH_ENGINE,
        copy::CUSTOM,
        copy::CUSTOM_URL,
        copy::CUSTOM_URL_DESCRIPTION,
        copy::CUSTOM_URL_INVALID,
        copy::CUSTOM_URL_EXAMPLE,
        copy::ADVANCED,
        copy::DEFAULT_VIEWPORT,
        copy::VIEWPORT_DESCRIPTION,
        copy::RESET_VIEWPORT,
        copy::FILL_PANEL,
        copy::RESPONSIVE,
        copy::VIEWPORT_WIDTH,
        copy::VIEWPORT_HEIGHT,
        copy::ROTATE_LANDSCAPE,
        copy::ROTATE_PORTRAIT,
        copy::DEFAULT_ZOOM,
        copy::ZOOM_DESCRIPTION,
        copy::RESET_ZOOM,
        copy::DEFAULT_APPEARANCE,
        copy::APPEARANCE_DESCRIPTION,
        copy::RESET_APPEARANCE,
        copy::SYSTEM,
        copy::LIGHT,
        copy::DARK,
        copy::FRAME_RATE,
        copy::FRAME_RATE_DESCRIPTION,
        copy::RESET_FRAME_RATE,
        copy::KEY_PRESSES,
        copy::KEY_PRESSES_DESCRIPTION,
        copy::MOUSE_PRESSES,
        copy::MOUSE_PRESSES_DESCRIPTION,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_browser_settings_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let opening =
            cx.update(|cx| open_screen(cx, theme, BrowserModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the browser window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the browser screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[gpui_kit::test]
fn a_choice_for_this_app_stays_in_its_preferences(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| crate::theme::apply_to_gpui_kit(&Theme::light(), cx));
    let screen = cx.update(|cx| cx.new(BrowserScreen::connected));
    screen.update(cx, |screen, cx| {
        screen.patch(&[("browserLinkTarget", json!("app"))], cx);
    });
    cx.run_until_parked();
    let held = cx.update(|cx| {
        let live = crate::live::Live::get(cx).unwrap();
        live.preferences().values()["browserLinkTarget"].clone()
    });
    assert_eq!(held, json!("app"));
}

#[test]
fn the_page_shows_this_apps_preferences_over_the_servers_settings() {
    let model = view::model_of(
        &json!({ "enableAgentBrowserAccess": false }),
        &json!({ "browserLinkTarget": "app", "enableAgentBrowserAccess": true }),
    );
    assert_eq!(model.link_target, "app");
    assert!(!model.agent_browser_access);
    assert!(model.desktop && model.can_write);
}
