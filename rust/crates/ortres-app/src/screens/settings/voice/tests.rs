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
fn recorded_fixture_has_microphones_models_and_language() {
    let model = VoiceModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    assert_eq!(model.language, "en");
    assert_eq!(model.languages, vec!["en".to_owned(), "vi".to_owned()]);
    assert_eq!(model.destination, "device");
    assert_eq!(model.microphones.len(), 2);
    assert_eq!(model.models.len(), 2);
    assert_eq!(model.preferred_microphone().unwrap().id, "mic-1");
    assert!(model.microphone_test_notice);
    assert_eq!(model.visible_models().len(), 2);
    assert_eq!(
        VoiceModel::download_progress_label(&model.models[0]),
        "0% downloaded"
    );
    assert_eq!(VoiceModel::model_badge_label("recommended"), "Recommended");
    assert_eq!(VoiceModel::unload_label("min_5"), "After 5 minutes");
    assert_eq!(
        VoiceModel::shortcut_mode_labels("hold"),
        ("Hold", "Record while held")
    );
    assert_eq!(normalize_term("  hello   world "), "hello world");
}

#[test]
fn model_actions_download_select_cancel_and_delete() {
    let mut model = VoiceModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "downloadModel", "id": "small" }),
        &on_mutation,
    );
    assert_eq!(model.models[1].state, "downloading");
    assert_eq!(
        VoiceModel::download_progress_label(&model.models[1]),
        "0% downloaded"
    );
    model.mutate(json!({ "type": "cancelDownload" }), &on_mutation);
    assert_eq!(model.models[1].state, "missing");
    model.models[1].state = "downloaded".to_owned();
    model.mutate(
        json!({ "type": "selectModel", "id": "small" }),
        &on_mutation,
    );
    assert_eq!(model.models[1].state, "selected");
    assert_eq!(model.models[0].state, "downloaded");
    model.mutate(json!({ "type": "removeModel" }), &on_mutation);
    assert_eq!(model.models[0].state, "missing");
    assert_eq!(model.models[1].state, "selected");
    assert_eq!(sent.lock().unwrap().len(), 4);
}

#[test]
fn microphone_order_language_hardware_and_streaming_actions() {
    let mut model = VoiceModel::recorded();
    let (sent, on_mutation) = sink();
    model.microphone_order.push("mic-2".to_owned());
    model.mutate(
        json!({ "type": "moveMicrophone", "index": 1, "delta": -1 }),
        &on_mutation,
    );
    assert_eq!(
        model.microphone_order,
        vec!["mic-2".to_owned(), "mic-1".to_owned()]
    );
    model.mutate(
        json!({ "type": "setLanguage", "language": "vi" }),
        &on_mutation,
    );
    model.mutate(
        json!({ "type": "setUnloadTimeout", "value": "never" }),
        &on_mutation,
    );
    model.mutate(json!({ "type": "setStreaming" }), &on_mutation);
    model.mutate(json!({ "type": "setTranslate" }), &on_mutation);
    model.mutate(
        json!({ "type": "setHardware", "value": "cpu" }),
        &on_mutation,
    );
    assert_eq!(model.language, "vi");
    assert_eq!(model.unload_timeout, "never");
    assert!(!model.streaming);
    assert!(model.translate_to_english);
    assert_eq!(model.hardware, "cpu");
    assert_eq!(sent.lock().unwrap().len(), 6);
    assert_eq!(
        sent.lock().unwrap()[0]["patch"],
        json!({ "speechMicrophoneOrder": ["mic-2", "mic-1"] })
    );
}

#[test]
fn dictionary_cleanup_and_cloud_key_actions() {
    let mut model = VoiceModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "addWord", "word": "  Handy  " }),
        &on_mutation,
    );
    model.mutate(json!({ "type": "addWord", "word": "Handy" }), &on_mutation);
    assert_eq!(
        model.shared_words,
        vec!["Ortres".to_owned(), "Handy".to_owned()]
    );
    model.mutate(
        json!({ "type": "removeWord", "word": "Ortres" }),
        &on_mutation,
    );
    assert_eq!(model.shared_words, vec!["Handy".to_owned()]);
    model.mutate(json!({ "type": "toggleCleanupModel" }), &on_mutation);
    assert!(model.cleanup_separate_model);
    model.mutate(
        json!({ "type": "saveCloudKey", "provider": "openrouter" }),
        &on_mutation,
    );
    assert_eq!(model.destination, "cloud");
    assert_eq!(model.cloud_provider.as_deref(), Some("openrouter"));
    model.mutate(json!({ "type": "removeCloudKey" }), &on_mutation);
    assert_eq!(model.destination, "off");
    assert!(model.cloud_provider.is_none());
    assert_eq!(sent.lock().unwrap().len(), 5);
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
        let mut model = VoiceModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(json!({ "type": "setStreaming" }), &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
}

#[test]
fn source_copy_exists_in_the_web_voice_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/VoiceSettingsPanel.tsx",
        "apps/web/src/components/settings/CloudVoiceConfiguration.tsx",
        "apps/web/src/components/settings/MicrophoneOrderList.tsx",
        "apps/web/src/components/settings/MicrophoneTest.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::INPUT,
        copy::MICROPHONE,
        copy::MICROPHONE_DESCRIPTION,
        copy::REFRESH_MICROPHONES,
        copy::SYSTEM_DEFAULT,
        copy::SAVED_MICROPHONE,
        copy::IN_USE,
        copy::NOT_CONNECTED,
        copy::TEST_MICROPHONE,
        copy::TEST_DESCRIPTION,
        copy::TEST_UNAVAILABLE,
        copy::RECORD,
        copy::STOP,
        copy::RECORD_AGAIN,
        copy::LANGUAGE,
        copy::DOWNLOAD,
        copy::SELECTED,
        copy::USE_MODEL,
        copy::VERIFYING,
        copy::DOWNLOADED,
        copy::RECOMMENDED,
        copy::FASTER,
        copy::MORE_ACCURATE,
        copy::LIVE_PREVIEW,
        copy::TRANSLATE,
        copy::STREAMING,
        copy::HARDWARE,
        copy::HARDWARE_DESCRIPTION,
        copy::TRANSCRIPTION_HARDWARE,
        copy::AUTO,
        copy::CPU,
        copy::SELECTED_GPU,
        copy::UNLOAD_MODEL,
        copy::UNLOAD_DESCRIPTION,
        copy::NEVER,
        copy::IMMEDIATELY,
        copy::AFTER_2,
        copy::AFTER_5,
        copy::AFTER_10,
        copy::AFTER_15,
        copy::AFTER_1H,
        copy::CLEANUP_MODEL,
        copy::NO_PROVIDERS,
        copy::CONNECT_ENV_FIRST,
        copy::SHARED_DICTIONARY,
        copy::PROJECT_DICTIONARY,
        copy::SHARED_DESCRIPTION,
        copy::ADD_WORDS_PLACEHOLDER,
        copy::ADD,
        copy::MISS_SPELLING,
        copy::ALIAS,
        copy::OPENROUTER_MODEL,
        copy::SEARCH_MODELS,
        copy::NO_MODEL_MATCH,
        copy::API_KEY,
        copy::ENTER_API_KEY,
        copy::SAVE,
        copy::SAVE_AND_ENABLE,
        copy::SAVE_KEY,
        copy::CANCEL,
        copy::REMOVE_KEY,
        copy::MANAGE_OPENROUTER,
        copy::MANAGE_KEY,
        copy::LOADING_MODELS,
        copy::RETRY_MODELS,
        copy::AUTO_LABEL,
        copy::HOLD,
        copy::TOGGLE,
        copy::HOLD_HINT,
        copy::TOGGLE_HINT,
        copy::TAP_TOGGLE_HINT,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_voice_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        let opening =
            cx.update(|cx| open_screen(cx, theme, VoiceModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the voice window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the voice screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
