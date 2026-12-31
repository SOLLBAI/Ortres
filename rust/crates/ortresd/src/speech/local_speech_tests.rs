//! `SpeechService.test.ts`, with scripted processes in place of the engine.

use std::collections::VecDeque;
use std::sync::LazyLock;

use futures::FutureExt as _;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::super::cloud_speech::tests::memory_settings;
use super::super::model::catalog;
use super::super::model_store::tests::{Host, Served, file_of, host, sound_of_a_model};
use super::super::native::Task;
use super::super::native::tests::{Processes, Said, failure, loaded, reply, scripted};
use super::super::request::tests::default_options;
use super::*;

/// No download host: the port is one that is never asked.
const NO_HOST: &str = "http://127.0.0.1:1";
const TEST: &str = "fixture/test";
const FALLBACK: &str = "fixture/fallback";

pub(crate) struct Fixture {
    pub speech: LocalSpeech,
    pub processes: Processes,
    pub folder: TempDir,
}

fn models() -> &'static [SpeechModel] {
    static MODELS: LazyLock<&'static [SpeechModel]> = LazyLock::new(made_models);
    &MODELS
}

fn made_models() -> &'static [SpeechModel] {
    let model = |name: &str| SpeechModel {
        file: file_of(name, &sound_of_a_model()),
        name: name.to_owned(),
        languages: vec!["en".to_owned(), "fr".to_owned()],
        supports_language_detection: false,
        supports_translation: true,
        ..catalog()[0].clone()
    };
    Box::leak(Box::new([model("test"), model("fallback")]))
}

/// Both models are installed.
fn fixture_with(
    url: &str,
    unsupported: Option<&str>,
    script: impl Fn(Task, usize, &Value) -> Said + Send + Sync + 'static,
) -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let files = folder.path().join("speech/models");
    std::fs::create_dir_all(&files).unwrap();
    for name in ["test.gguf", "fallback.gguf"] {
        std::fs::write(files.join(name), sound_of_a_model()).unwrap();
    }
    let home = folder.path().join("home").to_string_lossy().into_owned();
    let (settings, update_settings) = memory_settings(json!({ "speechModelId": TEST }));
    let (start, processes) = scripted(script);
    let unsupported = unsupported.map(str::to_owned);
    let speech = LocalSpeech::new(Inputs {
        models,
        store: Arc::new(ModelStore::with_host(folder.path(), home, url.to_owned())),
        settings,
        update_settings,
        unsupported: Arc::new(move || std::future::ready(unsupported.clone()).boxed()),
        start,
    });
    Fixture {
        speech,
        processes,
        folder,
    }
}

/// An engine without a GPU, that writes `text` down.
fn usual(task: Task, message: &Value, text: &str) -> Said {
    if task == Task::Discover {
        return Said::Line(json!([]));
    }
    match message["kind"].as_str().unwrap() {
        "load" => reply(loaded("CPU")),
        "feed" => reply(json!({
            "revision": 1,
            "preview": { "committed": "", "tentative": text },
        })),
        "finish" | "transcribe" => reply(json!({ "text": text })),
        _ => reply(json!({})),
    }
}

pub(crate) fn fixture(text: &'static str) -> Fixture {
    fixture_with(NO_HOST, None, move |task, _, message| {
        usual(task, message, text)
    })
}

pub(crate) fn unsupported(reason: &str) -> Fixture {
    fixture_with(NO_HOST, Some(reason), |_, _, _| Said::Exit)
}

/// Processes on `backends`, one after the other, whose answers but to `load` are `answers`.
fn on_backends(backends: &'static [&'static str], answers: Vec<Said>) -> Fixture {
    let answers = Mutex::new(VecDeque::from(answers));
    let models = std::sync::atomic::AtomicUsize::new(0);
    fixture_with(NO_HOST, None, move |task, _, message| {
        if task == Task::Discover {
            return Said::Line(json!([{ "id": "gpu:1", "name": "GPU" }]));
        }
        match message["kind"].as_str().unwrap() {
            "load" => reply(loaded(backends[models.fetch_add(1, Ordering::SeqCst)])),
            "begin" | "reset" => reply(json!({})),
            _ => answers.lock().unwrap().pop_front().unwrap(),
        }
    })
}

fn options(changes: Value) -> TranscriptionOptions {
    let mut options = default_options();
    for (name, value) in changes.as_object().unwrap() {
        options[name] = value.clone();
    }
    TranscriptionOptions::decode(&options).unwrap()
}

fn sound() -> Bytes {
    Bytes::copy_from_slice(&0.5_f32.to_le_bytes())
}

fn terms() -> Value {
    json!([
        { "term": "GitHub", "aliases": [] },
        { "term": "Bob", "aliases": ["Robert"] },
    ])
}

fn preview(revision: u64) -> Said {
    let text = json!({ "committed": "", "tentative": "git hub Robert" });
    reply(json!({ "revision": revision, "preview": text }))
}

impl Fixture {
    async fn transcribe(&self) -> Result<String, SpeechError> {
        self.speech.transcribe(&sound(), options(json!({}))).await
    }
}

#[tokio::test(start_paused = true)]
async fn writes_down_in_the_chosen_language_and_unloads_when_idle() {
    let h = fixture("hello um world");
    h.speech.update_unload_timeout("min_2").await.unwrap();
    let french = options(json!({ "speechLanguage": "fr", "speechTranslateToEnglish": true }));
    let text = h.speech.transcribe(&sound(), french).await;
    assert_eq!(text.as_deref(), Ok("hello world"));
    let asked = &h.processes.of_kind("transcribe")[0];
    let expected = json!({
        "timestamps": "none",
        "language": "fr",
        "task": "translate",
        "targetLanguage": "en",
    });
    assert_eq!(asked["options"], expected);
    assert_eq!(asked["filterSilence"], true);
    let load = &h.processes.of_kind("load")[0];
    assert!(load["path"].as_str().unwrap().ends_with("test.gguf"));

    sleep(Duration::from_secs(119)).await;
    assert_eq!(h.processes.alive(), 1);
    sleep(Duration::from_secs(2)).await;
    h.processes.until_alive(0).await;
    h.transcribe().await.unwrap();
    assert_eq!(h.processes.of_kind("load").len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_prepared_model_waits_for_the_recording() {
    let h = fixture("hello");
    h.speech.update_unload_timeout("immediately").await.unwrap();
    h.speech.prepare_model().await.unwrap();
    sleep(Duration::from_secs(4 * 60)).await;
    h.transcribe().await.unwrap();
    assert_eq!(h.processes.of_kind("load").len(), 1);
    h.processes.until_alive(0).await;
}

#[tokio::test]
async fn refuses_other_models_and_sounds() {
    let h = fixture("");
    let unknown = Err(SpeechError::ModelNotFound);
    assert_eq!(h.speech.download_model("other").await, unknown);
    assert_eq!(h.speech.select_model("other").await, unknown);
    assert_eq!(h.speech.remove_model("other").await, unknown);
    for sound in [&[][..], &[0; 3], &f32::NAN.to_le_bytes()] {
        let text = h.speech.transcribe(sound, options(json!({}))).await;
        assert_eq!(text, Err(SpeechError::InvalidAudio));
    }
}

#[tokio::test]
async fn a_download_is_the_only_work_until_it_ends_or_is_cancelled() {
    let host: Host = host(Served::Stalled(sound_of_a_model())).await;
    let h = fixture_with(&host.url, None, |task, _, message| usual(task, message, ""));
    h.speech.remove_model(TEST).await.unwrap();
    // The other model that is ready took its place.
    let listed = h.speech.models(false).await.unwrap();
    let states = |listed: &Value| {
        let models = listed["models"].as_array().unwrap();
        let state = |model: &Value| (model["state"].clone(), model["active"].clone());
        models.iter().map(state).collect::<Vec<_>>()
    };
    let downloadable = (json!("downloadable"), json!(false));
    let active = (json!("installed"), json!(true));
    assert_eq!(states(&listed), [downloadable.clone(), active.clone()]);

    let download = async {
        let speech = h.speech.clone();
        tokio::spawn(async move { speech.download_model(TEST).await }).await
    };
    let meanwhile = async {
        host.was_asked.notified().await;
        let listed = h.speech.models(false).await.unwrap();
        let downloading = (json!("downloading"), json!(false));
        assert_eq!(states(&listed), [downloading, active.clone()]);
        let busy = Err(SpeechError::Busy);
        assert_eq!(h.speech.select_model(FALLBACK).await, busy);
        assert_eq!(h.speech.download_model(FALLBACK).await, busy);
        assert_eq!(h.transcribe().await, Err(SpeechError::Busy));
        h.speech.cancel_download(TEST).await.unwrap()
    };
    let (downloaded, cancelled) = join(download, meanwhile).await;
    assert_eq!(downloaded.unwrap().unwrap()["cancelled"], true);
    assert_eq!(states(&cancelled), [downloadable, active]);
    h.speech.select_model(FALLBACK).await.unwrap();
}

#[tokio::test]
async fn links_a_model_and_selects_it_when_none_was_ready() {
    let h = fixture("");
    h.speech.remove_model(FALLBACK).await.unwrap();
    h.speech.remove_model(TEST).await.unwrap();
    let elsewhere = h.folder.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let source = elsewhere.to_string_lossy().into_owned();
    let nothing = h.speech.link_models(&source).await;
    assert_eq!(nothing, Err(SpeechError::ModelNotFound));
    let file = elsewhere.join("theirs.gguf");
    std::fs::write(&file, sound_of_a_model()).unwrap();
    let listed = h.speech.link_models(&source).await.unwrap();
    assert_eq!(listed["models"][0]["active"], true);
    let linked = listed["models"][0]["linkedFrom"].as_str().unwrap();
    assert_eq!(Path::new(linked), file);
}

#[tokio::test(start_paused = true)]
async fn records_without_the_silence_model_when_it_does_not_come() {
    let host = host(Served::Stalled(sound_of_a_model())).await;
    let h = fixture_with(&host.url, None, |task, _, message| {
        usual(task, message, "hello")
    });
    for _ in 0..2 {
        assert_eq!(h.transcribe().await.as_deref(), Ok("hello"));
    }
    assert_eq!(h.processes.of_kind("transcribe")[0].get("vadPath"), None);
    // Asked once, and not again for ten minutes.
    assert!(host.asked.lock().unwrap().len() <= 1);
}

#[tokio::test]
async fn corrects_what_the_model_was_not_told() {
    for knows in [false, true] {
        let h = fixture_with(NO_HOST, None, move |task, _, message| {
            if message["kind"] == "load" {
                let mut loaded = loaded("CPU");
                loaded["supportsVocabulary"] = json!(knows);
                return reply(loaded);
            }
            usual(task, message, "git hub and Robert on the server")
        });
        let options =
            || options(json!({ "speechCustomWords": terms(), "speechHints": ["Server"] }));
        let expected = if knows {
            "git hub and Bob on the server"
        } else {
            "GitHub and Bob on the server"
        };
        let text = h.speech.transcribe(&sound(), options()).await;
        assert_eq!(text.as_deref(), Ok(expected));
        let mut stream = h.speech.start_stream(options()).await.unwrap();
        let (_, text) = stream.feed(sound()).await.unwrap();
        assert_eq!(text["tentative"], expected);
        assert_eq!(stream.finish().await.as_deref(), Ok(expected));
        let told = &h.processes.of_kind("begin")[0]["options"];
        let vocabulary = json!(["Server", "GitHub", "Bob"]);
        assert_eq!(told.get("vocabulary"), knows.then_some(&vocabulary));
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_owns_the_model_and_leaves_it_loaded() {
    let h = fixture("hello");
    let mut stream = h.speech.start_stream(options(json!({}))).await.unwrap();
    let busy = Err(SpeechError::Busy);
    assert_eq!(h.speech.select_model(FALLBACK).await, busy);
    assert_eq!(h.speech.status().await.unwrap()["state"], "transcribing");
    let long = Bytes::from(vec![0; MAX_CHUNK_BYTES + 4]);
    assert_eq!(stream.feed(long).await, Err(SpeechError::InvalidAudio));
    stream.feed(sound()).await.unwrap();
    drop(stream);
    h.processes.until_asked("reset").await;
    while h.speech.status().await.unwrap()["state"] == "transcribing" {
        tokio::task::yield_now().await;
    }
    let mut stream = h.speech.start_stream(options(json!({}))).await.unwrap();
    assert_eq!(stream.finish().await.as_deref(), Ok("hello"));
    drop(stream);
    assert_eq!(h.processes.of_kind("load").len(), 1);
    assert_eq!(h.processes.of_kind("reset").len(), 1);
    h.speech.select_model(FALLBACK).await.unwrap();
    h.processes.until_alive(0).await;
}

#[tokio::test]
async fn a_recording_that_is_left_alone_ends_the_process() {
    let h = fixture_with(NO_HOST, None, |task, _, message| {
        if message["kind"] == "transcribe" {
            return Said::Nothing;
        }
        usual(task, message, "")
    });
    tokio::select! {
        _ = h.transcribe() => panic!("the engine never answers"),
        () = h.processes.until_asked("transcribe") => {}
    }
    h.processes.until_alive(0).await;
    assert_eq!(h.speech.status().await.unwrap()["state"], "ready");
}

#[tokio::test]
async fn a_failed_start_releases_the_model() {
    let h = fixture_with(NO_HOST, None, |task, _, message| {
        if message["kind"] == "begin" {
            return failure("cannot start streaming");
        }
        usual(task, message, "")
    });
    let failed = h.speech.start_stream(options(json!({}))).await.err();
    let error = SpeechError::Operation(STREAMING, "cannot start streaming".to_owned());
    assert_eq!(failed, Some(error));
    assert_eq!(h.speech.status().await.unwrap()["state"], "ready");
    h.processes.until_alive(0).await;
}

#[tokio::test]
async fn says_why_this_computer_has_no_engine() {
    let h = unsupported("no engine");
    let status = json!({ "supported": false, "reason": "no engine" });
    assert_eq!(h.speech.status().await, Ok(status));
    assert_eq!(h.transcribe().await, Err(SpeechError::Unsupported));
    let prepared = h.speech.prepare_model().await;
    assert_eq!(prepared, Err(SpeechError::Unsupported));
    assert!(h.processes.started.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn asks_for_the_gpus_again_after_a_failure() {
    let h = fixture_with(NO_HOST, None, |_, number, _| {
        if number == 0 {
            Said::Exit
        } else {
            Said::Line(json!([{ "id": "gpu:1", "name": "GPU" }]))
        }
    });
    for expected in ["cpu", "cpu", "accelerated", "accelerated"] {
        let status = h.speech.status().await.unwrap();
        assert_eq!(status["benchmarkTier"], expected);
        sleep(Duration::from_secs(40)).await;
    }
    assert_eq!(h.processes.started.lock().unwrap().len(), 2);
    let status = h.speech.update_acceleration("cpu").await.unwrap();
    assert_eq!(status["benchmarkTier"], "cpu");
}

#[tokio::test]
async fn auto_goes_on_with_the_cpu_when_a_gpu_fails() {
    let text = |text: &str| reply(json!({ "text": text }));
    let answers = vec![failure("worker stopped"), text("hello"), text("again")];
    let h = on_backends(&["Vulkan0", "CPU"], answers);
    let tier = async || h.speech.status().await.unwrap()["benchmarkTier"].clone();
    assert_eq!(tier().await, "accelerated");
    assert_eq!(h.transcribe().await.as_deref(), Ok("hello"));
    assert_eq!(tier().await, "cpu");
    assert_eq!(h.transcribe().await.as_deref(), Ok("again"));
    let loads = h.processes.of_kind("load");
    let used: Vec<&Value> = loads.iter().map(|load| &load["acceleration"]).collect();
    assert_eq!(used, ["auto", "cpu"]);

    // Who chose a GPU is told that it failed.
    let h = on_backends(&["Vulkan0"], vec![failure("GPU failed")]);
    h.speech.update_acceleration("gpu:1").await.unwrap();
    let error = SpeechError::Operation("inference", "GPU failed".to_owned());
    assert_eq!(h.transcribe().await, Err(error));
    h.processes.until_alive(0).await;
}

#[tokio::test]
async fn replays_a_stream_on_the_cpu_once() {
    let answers = vec![
        preview(3),
        failure("worker stopped"),
        preview(1),
        preview(2),
        preview(3),
        failure("CPU finish failed"),
    ];
    let h = on_backends(&["Vulkan0", "CPU"], answers);
    let options = options(json!({ "speechCustomWords": terms() }));
    let mut stream = h.speech.start_stream(options).await.unwrap();
    let text = json!({ "committed": "", "tentative": "GitHub Bob" });
    for revision in [3, 5, 6] {
        let fed = stream.feed(sound()).await;
        assert_eq!(fed, Ok((revision, text.clone())));
    }
    let error = SpeechError::Operation(STREAMING, "CPU finish failed".to_owned());
    assert_eq!(stream.finish().await, Err(error));
    assert!(stream.feed(sound()).await.is_err());
    assert_eq!(h.processes.of_kind("load").len(), 2);
    assert_eq!(h.processes.of_kind("feed").len(), 5);
}

#[tokio::test]
async fn finishes_a_stream_on_the_cpu() {
    let answers = vec![
        preview(1),
        failure("GPU finish failed"),
        preview(1),
        reply(json!({ "text": "Robert" })),
    ];
    let h = on_backends(&["Vulkan0", "CPU"], answers);
    let options = options(json!({ "speechCustomWords": terms() }));
    let mut stream = h.speech.start_stream(options).await.unwrap();
    stream.feed(sound()).await.unwrap();
    assert_eq!(stream.finish().await.as_deref(), Ok("Bob"));
    drop(stream);
    h.processes.until_alive(1).await;
    h.speech.select_model(FALLBACK).await.unwrap();
    h.processes.until_alive(0).await;
}
