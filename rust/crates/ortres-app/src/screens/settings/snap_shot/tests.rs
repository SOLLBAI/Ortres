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
fn recorded_fixture_has_settings_and_shortcut_state() {
    let model = SnapShotModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert!(model.enabled);
    assert!(model.include_app_text);
    assert_eq!(model.sound, "whoosh");
    assert_eq!(model.setup.mode, "direct");
    assert!(model.setup.shortcut_registered);
    assert_eq!(model.setup.shortcut_label.as_deref(), Some("Ctrl+Shift+2"));
    assert_eq!(model.description(), copy::CAPTURE_DESCRIPTION);
    assert_eq!(model.setup_button_label(), copy::MANAGE_CAPTURE);
}

#[test]
fn toggles_and_sound_send_the_expected_patch() {
    let mut model = SnapShotModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(json!({ "type": "toggleEnabled" }), &on_mutation);
    model.mutate(json!({ "type": "toggleIncludeAppText" }), &on_mutation);
    model.mutate(json!({ "type": "toggleFlash" }), &on_mutation);
    model.mutate(json!({ "type": "toggleAnimate" }), &on_mutation);
    assert!(!model.enabled);
    assert!(!model.include_app_text);
    assert!(!model.flash);
    assert!(!model.animate);
    model.set_sound("off", &on_mutation);
    assert_eq!(model.sound, "off");
    assert!(!model.play_sound);
    model.set_sound("click", &on_mutation);
    assert_eq!(model.sound, "click");
    assert!(model.play_sound);
    let sent = sent.lock().unwrap();
    assert_eq!(
        sent[0],
        json!({ "type": "updateSettings", "patch": { "snapShotEnabled": false } })
    );
    assert_eq!(
        sent[4],
        json!({ "type": "updateSettings", "patch": { "snapShotPlaySound": false } })
    );
    assert_eq!(
        sent[5],
        json!({ "type": "updateSettings", "patch": { "snapShotPlaySound": true, "snapShotSound": "click" } })
    );
}

#[test]
fn setup_and_shortcut_dialog_actions_follow_the_rules() {
    let mut model = SnapShotModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(json!({ "type": "openSetup" }), &on_mutation);
    assert!(model.setup_open);
    assert_eq!(model.setup_step, SetupStep::Shortcut);
    model.mutate(json!({ "type": "openShortcut" }), &on_mutation);
    model.mutate(json!({ "type": "startShortcutRecording" }), &on_mutation);
    assert!(model.shortcut_recording);
    model.mutate(
        json!({ "type": "setShortcutDraft", "shortcut": "Ctrl+Shift+3" }),
        &on_mutation,
    );
    model.mutate(json!({ "type": "saveShortcut" }), &on_mutation);
    assert!(model.shortcut_saved);
    assert!(!model.shortcut_recording);
    assert_eq!(model.setup.shortcut_label.as_deref(), Some("Ctrl+Shift+3"));
    model.mutate(json!({ "type": "removeShortcut" }), &on_mutation);
    assert!(model.shortcut_draft.is_empty());
    assert!(!model.shortcut_dialog_open);
    assert_eq!(sent.lock().unwrap().len(), 6);
}

#[test]
fn setup_dialog_logic_matches_the_web_file() {
    let mut state = SnapShotState::default();
    state.mode = "unavailable".to_owned();
    assert!(!capture_setup_access_ready(&state));
    assert_eq!(capture_setup_initial_step(&state, None), SetupStep::Access);
    let mut gnome = SnapShotState {
        mode: "portal".to_owned(),
        linux_backend: Some("gnome-extension".to_owned()),
        gnome_status: Some("enabled".to_owned()),
        desktop_name: Some("gnome".to_owned()),
        ..Default::default()
    };
    assert_eq!(capture_setup_backend(&gnome), "gnome");
    assert_eq!(capture_setup_desktop_name(&gnome), Some("GNOME"));
    assert!(capture_setup_access_ready(&gnome));
    assert_eq!(
        capture_setup_initial_step(&gnome, None),
        SetupStep::Shortcut
    );
    gnome.shortcut_registered = true;
    assert!(capture_setup_shortcut_ready(&gnome, false));
    assert!(!capture_setup_shortcut_ready(&gnome, true));
    gnome.mac_screen_recording = Some(true);
    gnome.mac_accessibility = Some(false);
    assert!(capture_setup_mac_permissions_ready(&gnome, false));
    assert!(!capture_setup_mac_permissions_ready(&gnome, true));
    assert!(capture_setup_should_disable_on_close(false, false));
    assert!(!capture_setup_should_disable_on_close(true, false));
    assert!(!capture_setup_should_disable_on_close(false, true));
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
        (json!({ "canManageAccess": false }), LoadState::NoPermission),
    ] {
        let mut model = SnapShotModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(json!({ "type": "toggleEnabled" }), &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
}

#[test]
fn source_copy_exists_in_the_web_snap_shot_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/SnapShotSettings.tsx",
        "apps/web/src/components/settings/SnapShotSetupDialog.tsx",
        "apps/web/src/components/settings/CaptureShortcutConfig.tsx",
        "apps/web/src/components/settings/SnapShotSettings.logic.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::SNAP_SHOTS,
        copy::ENABLE_SNAPSHOTS,
        copy::INCLUDE_APP_TEXT,
        copy::INCLUDE_APP_TEXT_DESCRIPTION,
        copy::CHANGE_SHORTCUT,
        copy::SAVE,
        copy::CANCEL,
        copy::SHORTCUT_PERMISSIONS,
        copy::PRESS_SHORTCUT,
        copy::SOUND_DESCRIPTION,
        copy::OFF,
        copy::WHOOSH_DEFAULT,
        copy::CLICK,
        copy::FLASH_CAPTURED_WINDOW,
        copy::FLASH_DESCRIPTION,
        copy::ANIMATE_SNAPSHOTS,
        copy::ANIMATE_DESCRIPTION,
        copy::CAPTURE_READY,
        copy::CHOOSE_SHORTCUT,
        copy::SET_UP_SNAPSHOTS,
        copy::SCREEN_RECORDING,
        copy::CAPTURE_WINDOW,
        copy::ACCESSIBILITY,
        copy::INCLUDE_TEXT_DESCRIPTION,
        copy::SHORTCUT_SAVED,
        copy::USE_SHORTCUT,
        copy::SHORTCUT_REMOVED,
        copy::SAVE_SHORTCUT,
        copy::REMOVE_SHORTCUT,
        copy::REVIEW_CHANGES,
        copy::DONE,
        copy::COPY_SHORTCUT,
        copy::COPIED,
        copy::CHECKING_SNAPSHOTS,
        copy::NOT_SUPPORTED,
        copy::TURN_ON_DESCRIPTION,
        copy::CAPTURE_DESCRIPTION,
        copy::DESKTOP_ONLY,
        copy::CAPTURE_NEEDS_ATTENTION,
        copy::READY_TO_CAPTURE,
        copy::FINISH_SHORTCUT,
        copy::CONTINUE_SETUP,
        copy::MANAGE_CAPTURE,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_snap_shot_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let opening =
            cx.update(|cx| open_screen(cx, theme, SnapShotModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the snap shot window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the snap shot screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
