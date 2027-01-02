use core::prelude::v1::test;
use serde_json::json;

use super::destination::{Destination, Provider};
use super::pcm::{self, Capture};
use super::session::{refusal, streams};
use super::setup::{choose, models};
use super::{cleanup, order};

/// A made-up source: half a second of a tone at 48 kHz on two channels.
fn tone() -> Vec<f32> {
    (0..24_000)
        .flat_map(|at| {
            let value = (at as f32 * 0.06).sin() * 0.5;
            [value, value]
        })
        .collect()
}

#[test]
fn a_recording_is_sent_as_mono_16_khz_floats() {
    let mut capture = Capture::default();
    assert!(capture.listen(48_000, 2));
    for block in tone().chunks(1_024) {
        capture.feed(block);
    }
    assert!(capture.level > 0.5);
    assert!(!capture.is_full());
    assert_eq!(capture.take().len(), 8_000 * 4);
    assert!(capture.is_empty());
    assert!(!Capture::default().listen(8_000, 1));
}

#[test]
fn the_request_carries_the_options_and_then_the_samples() {
    let preferences = json!({ "speechLanguage": "de", "speechRemoveFillerWords": false });
    let server = json!({ "speechProjectCustomWords": [{ "term": "Ortres", "aliases": [] }] });
    let options = pcm::options(&preferences, &server, Some("  my   project "));
    assert_eq!(options["speechLanguage"], "de");
    assert_eq!(options["speechRemoveFillerWords"], false);
    assert_eq!(options["speechSilenceFiltering"], true);
    assert_eq!(options["speechCustomWords"][0]["term"], "Ortres");
    assert_eq!(options["speechHints"], json!(["my project"]));
    let body = pcm::request(&options, &[1, 2, 3, 4]);
    let length = u32::from_le_bytes([body[0], body[1], body[2], body[3]]) as usize;
    let sent: serde_json::Value = serde_json::from_slice(&body[4..4 + length]).expect("options");
    assert_eq!(sent, options);
    assert_eq!(&body[4 + length..], [1, 2, 3, 4]);
}

#[test]
fn the_transcript_is_spaced_from_the_words_around_it() {
    assert_eq!(pcm::spaced("Hello", "", " world ", "auto"), " world");
    assert_eq!(pcm::spaced("", "there", "Hello", "en"), "Hello ");
    assert_eq!(pcm::spaced("Hello ", "", "world", "en"), "world");
    assert_eq!(pcm::spaced("这是", "", "测试", "zh-CN"), "测试");
}

#[test]
fn the_transcript_is_spaced_after_symbols_quotes_and_emoji() {
    let inserted = |before: &str, after: &str, text: &str, language: &str| {
        format!(
            "{before}{}{after}",
            pcm::spaced(before, after, text, language)
        )
    };
    assert_eq!(
        inserted("50%", "", "of the files", "en-US"),
        "50% of the files"
    );
    assert_eq!(inserted("50٪", "", "من الملفات", "auto"), "50٪ من الملفات");
    assert_eq!(inserted("20°", "", "warmer", "en"), "20° warmer");
    assert_eq!(
        inserted("5 €", "", "par mois", "fr-FR"),
        "5 € par mois"
    );
    assert_eq!(inserted("5 $", "", "PATH", "en-US"), "5 $PATH");
    assert_eq!(inserted("👍", "", "sounds good", "auto"), "👍 sounds good");
    assert_eq!(
        inserted("मैं ठीक हूँ।", "", "आप कैसे हैं", "hi-IN"),
        "मैं ठीक हूँ। आप कैसे हैं"
    );
    assert_eq!(
        inserted("श्लोक॥", "", "अगला", "hi-IN"),
        "श्लोक॥ अगला"
    );
    assert_eq!(
        inserted("He said “hi”", "", "then", "en-US"),
        "He said “hi” then"
    );
    assert_eq!(
        inserted("He said “hi”", "", ".", "en-US"),
        "He said “hi”."
    );
    assert_eq!(inserted("Han sa: ”", "", "hej", "sv-SE"), "Han sa: ”hej");
    assert_eq!(
        inserted("Il dit «", "", "bonjour", "fr-FR"),
        "Il dit « bonjour"
    );
    assert_eq!(
        inserted("«bonjour»", "", "puis", "fr-FR"),
        "«bonjour» puis"
    );
    assert_eq!(inserted("", "«bonjour»", "puis", "auto"), "puis «bonjour»");
    assert_eq!(
        inserted("Han sagde »", "", "hej", "da-DK"),
        "Han sagde »hej"
    );
    assert_eq!(
        inserted("„Hallo ", "“", "Welt", "de-DE"),
        "„Hallo Welt“"
    );
}

#[test]
fn a_server_that_cannot_transcribe_says_why() {
    let unsupported = json!({ "supported": false, "reason": "No engine for this system." });
    assert_eq!(
        refusal(&unsupported).map(|it| it.detail),
        Some("No engine for this system.".to_owned())
    );
    assert!(refusal(&json!({ "supported": true, "state": "missing-model" })).is_some());
    assert!(refusal(&json!({ "supported": true, "state": "ready" })).is_none());
}

#[test]
fn setup_offers_the_model_the_server_would_use_or_one_for_the_language() {
    let answer = json!({ "models": [
        { "id": "en", "name": "English only", "size": 1, "languages": ["en"], "state": "downloadable" },
        { "id": "many", "name": "Many", "size": 2, "languages": ["de", "en"],
          "recommended": true, "state": "downloadable" },
    ] });
    let found = models(&answer);
    let chosen = |selected: &str, intent: &str| {
        choose(&found, selected, intent).map(|(model, recommended)| (model.id, recommended))
    };
    assert_eq!(chosen("en", "auto"), Some(("en".to_owned(), false)));
    assert_eq!(chosen("en", "de"), Some(("many".to_owned(), true)));
    assert_eq!(chosen("en", "vi"), None);
}

#[test]
fn a_cloud_grant_keeps_its_environment_provider_and_model() {
    let grant = Destination::Cloud {
        environment: "env".to_owned(),
        provider: Provider::OpenRouter,
        model: Some("a/b".to_owned()),
    };
    assert_eq!(Destination::read(&grant.value()), Some(grant));
    assert_eq!(Destination::read(&json!("off")), Some(Destination::Off));
    assert_eq!(
        Destination::read(&json!("env")),
        Some(Destination::Environment("env".to_owned()))
    );
    assert_eq!(Destination::read(&json!(null)), None);
}

#[test]
fn records_from_the_first_connected_microphone_of_the_order() {
    let preferences = json!({ "voiceMicrophones": [
        { "kind": "device", "deviceId": "gone", "label": "Gone" },
    ] });
    let mut saved = order::read(&preferences);
    let devices = [("usb".to_owned(), "USB".to_owned())];
    assert_eq!(order::preferred(&saved, &devices), "");
    assert!(order::remember(&mut saved, &devices));
    let ids: Vec<&str> = saved.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["gone", "", "usb"]);
    assert!(!order::remember(&mut saved, &devices));
    assert_eq!(order::value(&saved)[1], json!({ "kind": "default" }));
}

#[test]
fn a_live_transcription_needs_the_model_or_the_server_to_write_along() {
    let native = json!({ "supportsStreaming": true });
    assert!(streams(&native, &json!({})));
    assert!(!streams(&native, &json!({ "speechStreaming": false })));
    assert!(streams(
        &json!({ "supportsBufferedStreaming": true }),
        &json!({})
    ));
    assert!(!streams(&json!({}), &json!({})));
}

#[test]
fn cleanup_sees_what_is_around_the_selection() {
    let context = cleanup::context("ab ", "cd", " ef");
    assert_eq!(context["text"], "ab cd ef");
    assert_eq!(context["selection"], json!({ "start": 3, "end": 5 }));
    let long = cleanup::context(&"x".repeat(2_000), "", "");
    assert_eq!(long["selection"]["start"], 1_024);
}

#[test]
fn a_held_shortcut_ends_the_recording_and_a_tap_leaves_it_on() {
    use std::time::Duration;
    let (tap, held) = (Duration::from_millis(299), Duration::from_millis(300));
    assert!(!super::owner::ends_on_release("auto", tap));
    assert!(super::owner::ends_on_release("auto", held));
    assert!(super::owner::ends_on_release("hold", tap));
    assert!(!super::owner::ends_on_release("toggle", held));
}

#[test]
fn the_project_words_are_the_ones_the_project_has() {
    let config = json!({ "settings": {
        "speechProjectCustomWords": ["shared"],
        "projectSettingsOverrides": { "p": { "speechProjectCustomWords": ["own"] } },
    } });
    let words = |project| super::session::project_words(&config, project);
    assert_eq!(words(Some("p"))["speechProjectCustomWords"], json!(["own"]));
    assert_eq!(
        words(Some("q"))["speechProjectCustomWords"],
        json!(["shared"])
    );
}
