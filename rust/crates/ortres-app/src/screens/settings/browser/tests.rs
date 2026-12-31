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
    assert_eq!(model.agent_browser_access, "allow");
    assert_eq!(model.profiles.len(), 1);
    assert_eq!(model.sleep_after_minutes, 30);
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
    model.mutate(&[("agentBrowserAccess", json!("blocked"))], &on_mutation);
    assert_eq!(model.sleep_after_minutes, 15);
    assert!(model.recording_show_key_presses);
    assert_eq!(model.agent_browser_access, "blocked");
    let sent = sent.lock().unwrap();
    assert_eq!(sent[0], json!({ "browserSleepAfterMinutes": 15 }));
    assert_eq!(sent[1], json!({ "browserRecordingShowKeyPresses": true }));
    assert_eq!(sent[2], json!({ "agentBrowserAccess": "blocked" }));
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
        copy::NEW_PROFILE,
        copy::DEFAULT,
        copy::REMOVE_PROFILE,
        copy::REMOVING,
        copy::CONNECT_BEFORE_REMOVE,
        copy::PROFILE_DATA_NOT_DELETED,
        copy::FULL_DISK_ACCESS,
        copy::PROFILE_UNAVAILABLE,
        copy::PROFILE_LIMIT,
        copy::FROM,
        copy::INTO,
        copy::CREATED_FOR_COOKIES,
        copy::EXISTING_PROFILE,
        copy::IMPORT,
        copy::IMPORTING_COOKIES,
        copy::MAY_TAKE_A_MOMENT,
        copy::CHECKING_FULL_DISK_ACCESS,
        copy::CHECKING_BROWSER_CLOSED,
        copy::CHECKING_ACCESS,
        copy::CHECKING,
        copy::NO_COOKIES_FOUND,
        copy::NO_COOKIES,
        copy::SKIPPED,
        copy::DONE,
        copy::CLOSE,
        copy::TRY_AGAIN,
        copy::CANCEL,
        copy::CONTINUE,
        copy::QUIT_BROWSER,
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
