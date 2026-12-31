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
    assert_eq!(model.destination, "environment");
    assert_eq!(model.microphone_order, ["mic-1", "mic-2", "default"]);
    assert_eq!(model.microphone_in_use(), Some("mic-1"));
    assert_eq!(model.models.len(), 2);
    assert_eq!(
        VoiceModel::model_facts(&model.models[0]),
        "2 languages · 100 MB"
    );
    assert_eq!(
        VoiceModel::model_facts(&model.models[1]),
        "English · 200 MB"
    );
    assert_eq!(VoiceModel::unload_label("min_5"), "After 5 minutes");
    assert_eq!(language_label("vi"), "Vietnamese");
    assert_eq!(normalize_term("  hello   world "), "hello world");
}

#[test]
fn defaults_are_those_of_the_contract() {
    let model = VoiceModel::from_fixture(&json!({}));
    assert_eq!(model.language, "auto");
    assert_eq!(model.shortcut_mode, "auto");
    assert_eq!(model.microphone_order, ["default"]);
    assert!(model.streaming && model.silence_filtering && model.remove_filler_words);
    assert!(!model.translate_to_english && !model.cleanup_enabled);
    assert!(model.correction_word.is_empty() && model.shared_words.is_empty());
}

#[test]
fn model_actions_apply_only_to_the_named_model_in_a_fitting_state() {
    let mut model = VoiceModel::recorded();
    let (sent, on_mutation) = sink();
    let act = |model: &mut VoiceModel, kind: &str, id: &str| {
        model.mutate(json!({ "type": kind, "id": id }), &on_mutation);
    };
    act(&mut model, "removeModel", "base");
    act(&mut model, "selectModel", "small");
    assert!(sent.lock().unwrap().is_empty());
    act(&mut model, "downloadModel", "small");
    assert_eq!(model.models[1].state, "downloading");
    assert_eq!(
        VoiceModel::download_progress_label(&model.models[1]),
        "0% downloaded"
    );
    act(&mut model, "cancelDownload", "small");
    assert_eq!(model.models[1].state, "missing");
    model.models[1].state = "downloaded".to_owned();
    act(&mut model, "selectModel", "small");
    assert_eq!(model.models[1].state, "selected");
    act(&mut model, "removeModel", "base");
    assert_eq!(model.models[0].state, "missing");
    assert_eq!(sent.lock().unwrap().len(), 4);
}

#[test]
fn patches_use_the_setting_keys_of_the_contract() {
    let mut model = VoiceModel::recorded();
    let (sent, on_mutation) = sink();
    let patch = |action: Value, model: &mut VoiceModel| {
        model.mutate(action, &on_mutation);
        sent.lock().unwrap().pop().unwrap()["patch"].clone()
    };
    assert_eq!(
        patch(
            json!({ "type": "moveMicrophone", "index": 2, "delta": -1 }),
            &mut model
        ),
        json!({ "voiceMicrophones": [
            { "kind": "device", "deviceId": "mic-1", "label": "Built-in microphone" },
            { "kind": "default" },
            { "kind": "device", "deviceId": "mic-2", "label": "USB microphone" },
        ] })
    );
    assert_eq!(
        patch(
            json!({ "type": "setText", "key": "speechLanguage", "value": "vi" }),
            &mut model
        ),
        json!({ "speechLanguage": "vi" })
    );
    assert_eq!(
        patch(
            json!({ "type": "setFlag", "key": "speechStreaming", "value": false }),
            &mut model
        ),
        json!({ "speechStreaming": false })
    );
    assert_eq!(
        patch(
            json!({ "type": "addWords", "words": "  Handy , ortres" }),
            &mut model
        ),
        json!({ "speechCustomWords": [
            { "term": "Ortres", "aliases": [] },
            { "term": "Handy", "aliases": [] },
        ] })
    );
    assert_eq!(
        patch(
            json!({ "type": "removeWord", "term": "Ortres" }),
            &mut model
        ),
        json!({ "speechCustomWords": [{ "term": "Handy", "aliases": [] }] })
    );
    let custom = patch(
        json!({ "type": "setCleanupPrompt", "mode": "custom" }),
        &mut model,
    );
    assert_eq!(
        custom["speechPostProcessingPrompt"]["customInstructions"],
        copy::DEFAULT_CLEANUP_PROMPT
    );
    model.mutate(
        json!({ "type": "moveMicrophone", "index": 0, "delta": -1 }),
        &on_mutation,
    );
    assert!(sent.lock().unwrap().is_empty());
}

#[test]
fn cleanup_consent_and_cloud_key_actions() {
    let mut model = VoiceModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "chooseCleanup", "value": true }),
        &on_mutation,
    );
    assert!(model.cleanup_enabled);
    assert_eq!(
        sent.lock().unwrap()[0],
        json!({ "type": "chooseTranscriptCleanup", "enabled": true })
    );
    model.mutate(
        json!({ "type": "saveCloudKey", "provider": "openrouter" }),
        &on_mutation,
    );
    assert_eq!(model.destination, "cloud");
    model.mutate(json!({ "type": "removeCloudKey" }), &on_mutation);
    assert_eq!(model.destination, "off");
    assert!(model.cloud_provider.is_none());
    assert_eq!(sent.lock().unwrap().len(), 3);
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
        model.mutate(
            json!({ "type": "setFlag", "key": "speechStreaming", "value": false }),
            &on_mutation,
        );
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
        "apps/web/src/components/settings/SpeechLanguageSelect.tsx",
        "apps/web/src/components/settings/AdvancedSettings.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::INPUT,
        copy::MICROPHONE,
        copy::MICROPHONE_DESCRIPTION,
        copy::SYSTEM_DEFAULT,
        copy::SAVED_MICROPHONE,
        copy::IN_USE,
        copy::NOT_CONNECTED,
        copy::TEST_MICROPHONE,
        copy::TEST_DESCRIPTION,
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
        copy::STREAMING,
        copy::HARDWARE,
        copy::HARDWARE_DESCRIPTION,
        copy::TRANSCRIPTION_HARDWARE,
        copy::AUTO,
        copy::CPU,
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
        copy::SHARED_DESCRIPTION,
        copy::ADD_WORDS_PLACEHOLDER,
        copy::ADD,
        copy::AUTO_LABEL,
        copy::HOLD,
        copy::TOGGLE,
        copy::HOLD_HINT,
        copy::TOGGLE_HINT,
        copy::TAP_TOGGLE_HINT,
        copy::DICTATION_SHORTCUT,
        copy::DICTATION_SHORTCUT_MODE,
        copy::TRANSCRIBE_WITH,
        copy::TRANSCRIBE_DESCRIPTION,
        copy::OFF,
        copy::CHOSEN_UNAVAILABLE,
        copy::DEVICE_LANGUAGE,
        copy::PROVIDER_LANGUAGE,
        copy::THIS_MODEL_FIXED,
        copy::TRANSCRIPTION_LANGUAGE,
        copy::TRANSLATE_TO_ENGLISH,
        copy::TRANSLATE_DESCRIPTION,
        copy::SILENCE_FILTERING,
        copy::APPLE_SILENCE,
        copy::OPENAI_SILENCE,
        copy::SILENCE_DESCRIPTION,
        copy::REMOVE_FILLER_WORDS,
        copy::APPLE_NO_FILLER,
        copy::FILLER_DESCRIPTION,
        copy::ADVANCED,
        copy::STREAMING_DESCRIPTION,
        copy::NO_STREAMING,
        copy::DICTIONARY,
        copy::YOUR_DICTIONARY,
        copy::YOUR_DICTIONARY_DESCRIPTION,
        copy::CLEANUP,
        copy::CLEAN_UP,
        copy::CLEAN_UP_DESCRIPTION,
        copy::INSTRUCTIONS,
        copy::CUSTOM_INSTRUCTIONS,
        copy::BUILT_IN_DESCRIPTION,
        copy::CLEANUP_INSTRUCTIONS,
        copy::BUILT_IN,
        copy::CUSTOM,
        copy::CUSTOM_CLEANUP_INSTRUCTIONS,
        copy::CLEANUP_MODEL_DESCRIPTION,
        copy::SEPARATE_CLEANUP_MODEL,
        copy::CORRECTION_CUE,
        copy::CORRECTION_DESCRIPTION,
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
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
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

#[test]
fn preferences_stay_on_the_device_and_shared_words_go_to_the_server() {
    let model = live::stored_model(
        &json!({
            "speechLanguage": "vi",
            "voiceMicrophones": [{ "kind": "device", "deviceId": "a", "label": "A" }],
        }),
        &json!({ "speechProjectCustomWords": [{ "term": "Shared", "aliases": [] }] }),
    );
    assert_eq!(model.language, "vi");
    assert_eq!(model.microphones[0].label, "A");
    assert_eq!(model.project_words[0].term, "Shared");
    let patch = json!({ "speechProjectCustomWords": [], "speechLanguage": "en" });
    let (device, server) = live::split_patch(&patch);
    assert_eq!(device, vec![("speechLanguage", json!("en"))]);
    assert!(server.contains_key("speechProjectCustomWords"));
}

#[test]
fn the_model_list_is_searched_and_sorted() {
    let model = VoiceModel::from_fixture(&json!({ "models": [
        { "id": "a", "name": "Large", "description": "Slow", "size": 900, "state": "missing",
          "errorPercent": 3.0 },
        { "id": "b", "name": "Small", "size": 100, "state": "downloaded", "errorPercent": 9.0,
          "secondsPer30s": 1.0 },
        { "id": "c", "name": "Middle", "size": 500, "state": "selected" },
    ] }));
    let ids = |search, sort| {
        let found = browser::browse(&model.models, search, sort);
        found.iter().map(|it| it.id.as_str()).collect::<Vec<_>>()
    };
    assert_eq!(ids("", "recommended"), ["c", "b", "a"]);
    assert_eq!(ids("", "size"), ["b", "c", "a"]);
    assert_eq!(ids("", "accuracy"), ["a", "b", "c"]);
    assert_eq!(ids("", "speed"), ["b", "c", "a"]);
    assert_eq!(ids(" SLOW ", "size"), ["a"]);
}
