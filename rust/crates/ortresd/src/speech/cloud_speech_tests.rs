//! `CloudSpeech.test.ts`. No test reaches a provider.

use std::collections::HashMap;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::Response;
use futures::{FutureExt as _, stream};
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::super::request::tests::default_options;
use super::*;
use crate::forge::source_control_github::server_git_hub_rest::HttpResponse;
use crate::server_secret_resolver::{self, SecretProviderDriver, SecretProviderSettings};

/// Settings that are only here, and what changes them.
pub(crate) fn memory_settings(settings: Value) -> (ReadSettings, UpdateSettings) {
    let settings = Arc::new(StdMutex::new(settings));
    let read = Arc::clone(&settings);
    let read: ReadSettings = Arc::new(move || {
        let settings = Arc::new(read.lock().unwrap().clone());
        std::future::ready(Some(settings)).boxed()
    });
    let update: UpdateSettings = Arc::new(move |patch| {
        let mut settings = settings.lock().unwrap();
        for (name, value) in patch.as_object().unwrap() {
            if name != CREDENTIALS {
                settings[name] = value.clone();
                continue;
            }
            for (provider, key) in value.as_object().unwrap() {
                settings[CREDENTIALS][provider] = key.clone();
            }
        }
        std::future::ready(Ok(())).boxed()
    });
    (read, update)
}

pub(crate) type Calls = Arc<StdMutex<Vec<HttpRequest>>>;

fn answered(status: u16, text: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: HashMap::new(),
        body: stream::iter([Ok(text.as_bytes().to_vec())]).boxed(),
    }
}

/// A provider that says what `answer` does, and the requests it got.
pub(crate) fn upstream(
    answer: impl Fn(&HttpRequest) -> (u16, String) + Send + Sync + 'static,
) -> (HttpClient, Calls) {
    let calls = Calls::default();
    let kept = Arc::clone(&calls);
    let client: HttpClient = Arc::new(move |request| {
        let (status, text) = answer(&request);
        kept.lock().unwrap().push(request);
        std::future::ready(Ok(answered(status, &text))).boxed()
    });
    (client, calls)
}

pub(crate) fn service(http: HttpClient, secrets: Option<SecretResolver>) -> CloudSpeech {
    let (settings, update_settings) = memory_settings(json!({ CREDENTIALS: {} }));
    let secrets = secrets.map(Arc::new);
    CloudSpeech::new(Inputs {
        settings,
        update_settings,
        secrets: Arc::new(move || secrets.clone()),
        http,
    })
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> &'a str {
    let found = request.headers.iter().find(|(header, _)| header == name);
    found.map(|(_, value)| value.as_str()).unwrap()
}

/// The fields of a form in their order, with a character for each byte.
fn fields(request: &HttpRequest) -> Vec<(String, String)> {
    let kind = header(request, "content-type");
    let boundary = kind.strip_prefix("multipart/form-data; boundary=").unwrap();
    let body = request.body.as_ref().unwrap();
    let body: String = body.iter().copied().map(char::from).collect();
    let body = body
        .strip_suffix(&format!("\r\n--{boundary}--\r\n"))
        .unwrap();
    let parts = body.strip_prefix(&format!("--{boundary}\r\n")).unwrap();
    parts
        .split(&format!("\r\n--{boundary}\r\n"))
        .map(|part| {
            let (head, value) = part.split_once("\r\n\r\n").unwrap();
            let name = head.split('"').nth(1).unwrap();
            (name.to_owned(), value.to_owned())
        })
        .collect()
}

fn all<'a>(fields: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    let found = fields.iter().filter(|(field, _)| field == name);
    found.map(|(_, value)| value.as_str()).collect()
}

fn options(changes: Value) -> TranscriptionOptions {
    let mut options = default_options();
    for (key, value) in changes.as_object().unwrap() {
        options[key] = value.clone();
    }
    TranscriptionOptions::decode(&options).unwrap()
}

fn sound(samples: &[f32]) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect()
}

fn refused(provider: CloudSpeechProvider, reason: &'static str) -> Result<String, TranscribeError> {
    let error = CloudSpeechError { provider, reason };
    Err(TranscribeError::Cloud(error))
}

/// A vault that is locked while it holds nothing.
struct Vault {
    holds: Arc<StdMutex<Option<String>>>,
    reads: Arc<AtomicUsize>,
}

impl SecretProviderDriver for Vault {
    fn kind(&self) -> &str {
        "vault"
    }

    fn decode_config(&self, config: &Value) -> Option<Value> {
        Some(config.clone())
    }

    fn is_reference(&self, _reference: &str) -> bool {
        true
    }

    fn read<'a>(
        &'a self,
        _config: &'a Value,
        references: &'a [String],
    ) -> BoxFuture<'a, Vec<Option<String>>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let held = self.holds.lock().unwrap().clone();
        std::future::ready(vec![held; references.len()]).boxed()
    }
}

async fn sends_only_to(provider: CloudSpeechProvider) {
    let is_openai = provider == CloudSpeechProvider::OpenAi;
    let (holds, reads) = (Arc::default(), Arc::<AtomicUsize>::default());
    let vault = Vault {
        holds: Arc::clone(&holds),
        reads: Arc::clone(&reads),
    };
    let secrets = server_secret_resolver::make(vec![Arc::new(vault)], || {
        let work = SecretProviderSettings {
            kind: "vault".to_owned(),
            label: "Work".to_owned(),
            config: json!({}),
        };
        HashMap::from([("work".to_owned(), work)])
    });
    let rejects = Arc::<StdMutex<bool>>::default();
    let is_rejected = Arc::clone(&rejects);
    let (http, calls) = upstream(move |_| {
        if std::mem::take(&mut *is_rejected.lock().unwrap()) {
            (401, "sensitive upstream diagnostic".to_owned())
        } else {
            (200, r#"{"text":"hello"}"#.to_owned())
        }
    });
    let service = service(http, Some(secrets));
    // A full dictionary and a hint still stay within xAI's 100 terms.
    let words: Vec<String> = (0..99).map(|at| format!("word{at}")).collect();
    let entries = std::iter::once("Ortres").chain(words.iter().map(String::as_str));
    let entries = entries.map(|term| json!({ "term": term, "aliases": [] }));
    let options = options(json!({
        "speechLanguage": "en",
        "speechHints": ["Server"],
        "speechCustomWords": entries.collect::<Vec<_>>(),
    }));
    let pcm = sound(&[0.0, 0.5]);
    let transcribe = || service.transcribe(provider, &pcm, &options, None);

    assert_eq!(transcribe().await, refused(provider, "missing-key"));
    for other in CloudSpeechProvider::ALL {
        let key = if other == provider { "chosen" } else { "other" };
        service.set_key(other, &json!(key)).await.unwrap();
    }
    assert_eq!(transcribe().await, Ok("hello".to_owned()));
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let expected = if is_openai {
            "https://api.openai.com/v1/audio/transcriptions"
        } else {
            "https://api.x.ai/v1/stt"
        };
        assert_eq!(calls[0].url, expected);
        assert_eq!(header(&calls[0], "authorization"), "Bearer chosen");
        let fields = fields(&calls[0]);
        let (model, term, language) = if is_openai {
            ("gpt-transcribe", "keywords[]", "languages[]")
        } else {
            ("grok-voice-transcribe-2.0", "keyterm", "language")
        };
        assert_eq!(all(&fields, "model"), [model]);
        let mut terms = vec!["Server", "Ortres"];
        terms.extend(words[..98].iter().map(String::as_str));
        assert_eq!(all(&fields, term), terms);
        assert_eq!(all(&fields, language), ["en"]);
        let (last, wav) = fields.last().unwrap();
        assert_eq!(last, "file");
        let wav: Vec<u8> = wav.chars().map(|c| u8::try_from(c).unwrap()).collect();
        assert_eq!(wav.len(), 48);
        assert_eq!(wav[24..28], 16_000_u32.to_le_bytes());
        assert_eq!(wav[46..48], 16_384_i16.to_le_bytes());
    }

    *rejects.lock().unwrap() = true;
    assert_eq!(transcribe().await, refused(provider, "rejected-key"));
    service.set_key(provider, &Value::Null).await.unwrap();
    let configured = service.configured().await.unwrap();
    assert_eq!(configured[provider.name()], false);
    assert_eq!(transcribe().await, refused(provider, "missing-key"));
    assert_eq!(calls.lock().unwrap().len(), 2);

    let reference = json!({ "provider": "work", "reference": "op://Work/Voice/key" });
    service.set_key(provider, &reference).await.unwrap();
    let configured = service.configured().await.unwrap();
    assert_eq!(configured[provider.name()], true);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    *holds.lock().unwrap() = Some("resolved-fixture".to_owned());
    assert_eq!(transcribe().await, Ok("hello".to_owned()));
    let authorization = header(&calls.lock().unwrap()[2], "authorization").to_owned();
    assert_eq!(authorization, "Bearer resolved-fixture");
    // It locked again, so what was read before no longer counts.
    *holds.lock().unwrap() = None;
    assert_eq!(transcribe().await, refused(provider, "unreadable-key"));
    assert_eq!(calls.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn sends_only_to_openai_using_its_own_saved_key() {
    sends_only_to(CloudSpeechProvider::OpenAi).await;
}

#[tokio::test]
async fn sends_only_to_xai_using_its_own_saved_key() {
    sends_only_to(CloudSpeechProvider::Xai).await;
}

#[tokio::test]
async fn uploads_to_openrouter_only_for_a_listed_exact_model() {
    let provider = CloudSpeechProvider::OpenRouter;
    let is_down = Arc::new(StdMutex::new(true));
    let down = Arc::clone(&is_down);
    let (http, calls) = upstream(move |request| {
        if !request.url.contains("/models?") {
            return (200, r#"{"text":"hello"}"#.to_owned());
        }
        if std::mem::take(&mut *down.lock().unwrap()) {
            return (503, String::new());
        }
        let data = json!([
            { "id": "acme/transcribe-1" },
            { "id": "acme/transcribe-2", "name": " Two " },
            { "id": "openrouter/auto" },
        ]);
        (200, json!({ "data": data }).to_string())
    });
    let service = service(http, None);
    let uploads = || {
        let calls = calls.lock().unwrap();
        let uploads = calls.iter().filter(|call| call.method == Method::POST);
        uploads.cloned().collect::<Vec<_>>()
    };
    let options = options(json!({ "speechLanguage": "en" }));
    let pcm = sound(&[0.0, 0.5]);
    let transcribe = |model| service.transcribe(provider, &pcm, &options, model);
    let key = json!("router-key");
    service.set_key(provider, &key).await.unwrap();

    let unlisted = refused(provider, "model-unavailable");
    assert_eq!(transcribe(None).await, unlisted);
    let unavailable = refused(provider, "unavailable");
    assert_eq!(transcribe(Some("acme/transcribe-2")).await, unavailable);
    assert_eq!(transcribe(Some("acme/delisted")).await, unlisted);
    assert_eq!(transcribe(Some("openrouter/auto")).await, unlisted);
    assert_eq!(uploads().len(), 0);
    let two = transcribe(Some("acme/transcribe-2")).await;
    assert_eq!(two, Ok("hello".to_owned()));

    // One that failed and one that was kept.
    assert_eq!(calls.lock().unwrap().len(), 3);
    assert!(calls.lock().unwrap()[0].url.ends_with("&zdr=true"));
    let names: Vec<String> = (service.models().await.unwrap().iter())
        .map(|model| model.name.clone())
        .collect();
    assert_eq!(names, ["acme/transcribe-1", "Two"]);

    let upload = uploads().remove(0);
    assert_eq!(
        upload.url,
        "https://openrouter.ai/api/v1/audio/transcriptions"
    );
    assert_eq!(header(&upload, "authorization"), "Bearer router-key");
    assert_eq!(header(&upload, "content-type"), "application/json");
    let mut body: Value = serde_json::from_slice(&upload.body.unwrap()).unwrap();
    let data = body["input_audio"]["data"].take();
    assert_eq!(
        body,
        json!({
            "model": "acme/transcribe-2",
            "input_audio": { "data": null, "format": "wav" },
            "language": "en",
            "provider": { "zdr": true },
        })
    );
    // 48 bytes need no padding: `RIFF`, 40, `WAVE`, …, then 0 and 16384.
    let data = data.as_str().unwrap();
    assert_eq!(data.len(), 64);
    assert!(data.starts_with("UklGRigAAABXQVZF"), "{data}");
    assert!(data.ends_with("AAAAAABA"), "{data}");
}

#[tokio::test]
async fn removing_a_key_while_a_catalog_read_is_pending_prevents_the_upload() {
    let (started, released) = (Arc::<Notify>::default(), Arc::<Notify>::default());
    let uploads = Arc::<AtomicUsize>::default();
    let http: HttpClient = {
        let (started, released) = (Arc::clone(&started), Arc::clone(&released));
        let uploads = Arc::clone(&uploads);
        Arc::new(move |request| {
            if request.method == Method::POST {
                uploads.fetch_add(1, Ordering::SeqCst);
            }
            let (started, released) = (Arc::clone(&started), Arc::clone(&released));
            async move {
                started.notify_one();
                released.notified().await;
                Ok(answered(200, r#"{"data":[{"id":"acme/voice"}]}"#))
            }
            .boxed()
        })
    };
    let provider = CloudSpeechProvider::OpenRouter;
    for (next, reason) in [
        (Value::Null, "missing-key"),
        (json!("new-key"), "key-changed"),
    ] {
        let service = service(Arc::clone(&http), None);
        let key = json!("old-key");
        service.set_key(provider, &key).await.unwrap();
        let (pcm, options) = (sound(&[0.0]), options(json!({})));
        let job = service.transcribe(provider, &pcm, &options, Some("acme/voice"));
        let change = async {
            started.notified().await;
            service.set_key(provider, &next).await.unwrap();
            released.notify_one();
        };
        let (answer, ()) = tokio::join!(job, change);
        assert_eq!(answer, refused(provider, reason));
    }
    assert_eq!(uploads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn tells_what_a_provider_refused_and_not_what_it_said() {
    let provider = CloudSpeechProvider::Xai;
    for (status, body, reason) in [
        (429, "", "rate-limit"),
        (402, "", "rejected-key"),
        (404, "", "unavailable"),
        (302, "", "unavailable"),
        (200, "not json", "unavailable"),
        (200, r#"{"words":[]}"#, "unavailable"),
    ] {
        let (http, _) = upstream(move |_| (status, body.to_owned()));
        let service = service(http, None);
        service.set_key(provider, &json!("key")).await.unwrap();
        let pcm = sound(&[0.0]);
        let options = options(json!({}));
        let answer = service.transcribe(provider, &pcm, &options, None).await;
        assert_eq!(answer, refused(provider, reason), "{status} {body}");
        let bad = service.transcribe(provider, &[1], &options, None).await;
        assert_eq!(bad, Err(TranscribeError::InvalidAudio));
    }
}

#[tokio::test]
async fn cleans_the_words_and_tells_xai_what_to_leave_out() {
    let (http, calls) = upstream(|_| (200, r#"{"text":" Um, or tress uh no "}"#.to_owned()));
    let service = service(http, None);
    let provider = CloudSpeechProvider::Xai;
    service.set_key(provider, &json!("key")).await.unwrap();
    let pcm = sound(&[-1.0, 1.0]);
    let words = json!([{ "term": "Ortres", "aliases": ["or tress"] }]);
    for (mut changes, text, sent) in [
        (
            json!({ "speechLanguage": "en" }),
            "Ortres no",
            [Some("true"), Some("false"), None],
        ),
        // The provider must keep the cue, so it keeps all fillers and they go here.
        (
            json!({ "speechCorrectionWord": "uh no", "speechSilenceFiltering": false }),
            "Um, Ortres uh no",
            [None, Some("true"), Some("0")],
        ),
        (
            json!({ "speechLanguage": "tlh", "speechRemoveFillerWords": false }),
            "Um, Ortres uh no",
            [None, Some("true"), None],
        ),
    ] {
        changes["speechCustomWords"] = words.clone();
        let options = options(changes);
        let answer = service.transcribe(provider, &pcm, &options, None).await;
        assert_eq!(answer.as_deref(), Ok(text));
        let fields = fields(calls.lock().unwrap().last().unwrap());
        let names = ["format", "filler_words", "vad_threshold"];
        assert_eq!(names.map(|name| all(&fields, name).first().copied()), sent);
    }
}

/// The redirect would carry the recording and the key to another place.
#[tokio::test]
async fn sends_a_form_over_a_real_connection_and_follows_no_redirect() {
    type Seen = Arc<StdMutex<Vec<(String, String, usize)>>>;
    let seen = Seen::default();
    let kept = Arc::clone(&seen);
    let app = Router::new().fallback(move |request: Request| {
        let kept = Arc::clone(&kept);
        async move {
            let (parts, body) = request.into_parts();
            let body = to_bytes(body, usize::MAX).await.unwrap();
            let authorization = parts.headers["authorization"].to_str().unwrap().to_owned();
            let path = parts.uri.path().to_owned();
            kept.lock().unwrap().push((path, authorization, body.len()));
            let is_first = kept.lock().unwrap().len() == 1;
            let response = Response::builder();
            if is_first {
                return response.body(Body::from(r#"{"text":"hello"}"#)).unwrap();
            }
            let response = response.status(307).header("location", "/elsewhere");
            response.body(Body::empty()).unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let direct = crate::fetch_client::direct_client();
    let http: HttpClient = Arc::new(move |mut request| {
        request.url = request.url.replace("https://api.openai.com", &origin);
        assert!(request.url.starts_with("http://127.0.0.1:"));
        direct(request)
    });
    let service = service(http, None);
    let provider = CloudSpeechProvider::OpenAi;
    service.set_key(provider, &json!("key")).await.unwrap();
    let (pcm, options) = (sound(&[0.0; 16_000]), options(json!({})));
    let transcribe = || service.transcribe(provider, &pcm, &options, None);
    assert_eq!(transcribe().await, Ok("hello".to_owned()));
    assert_eq!(transcribe().await, refused(provider, "unavailable"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (path, authorization, length) in seen.iter() {
        assert_eq!(path, "/v1/audio/transcriptions");
        assert_eq!(authorization, "Bearer key");
        assert!(*length > 32_000, "{length}");
    }
}

#[test]
fn takes_keys_and_models_as_the_contract_does() {
    for key in ["sk-abc", "a:b", "1://x", "!~"] {
        assert!(is_api_key(key), "{key}");
    }
    for refused in [
        "",
        "op://Work/Voice/key",
        "HTTPS://a",
        "a b",
        "é",
        &"a".repeat(4097),
    ] {
        assert!(!is_api_key(refused), "{refused}");
    }
    for id in ["a/b", "Acme-1.x/voice_2"] {
        assert!(is_model_id(id), "{id}");
    }
    let long = format!("a/{}", "b".repeat(159));
    for refused in [
        "",
        "a",
        "a/",
        "/b",
        "a/b:nitro",
        "a/b/c",
        "OpenRouter/auto",
        "a_b/c",
        &long,
    ] {
        assert!(!is_model_id(refused), "{refused}");
    }
}
