//! `http.test.ts`, and who may ask each endpoint.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use pretty_assertions::assert_eq;

use super::*;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::auth::environment_auth::{EnvironmentAuth, IssueBearerSessionInput};
use crate::speech::cloud_speech::Inputs;
use crate::speech::cloud_speech::tests::{Calls, memory_settings, upstream};
use crate::speech::local_speech::tests as local;
use crate::speech::request::tests::{default_options, encoded};
use crate::texts_without_node::tests::{Asked, fake_providers, fake_settings, fake_writer};

const PROVIDERS: &str = "providers:manage";
const JSON: &str = "application/json";
const OCTETS: &str = "application/octet-stream";

struct Host {
    voice: Voice,
    sign_in: Answering,
    auth: EnvironmentAuth,
    calls: Calls,
}

struct Got {
    status: u16,
    body: String,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    /// The members that tell one failure from another.
    fn reason(&self) -> (u16, String) {
        let reason = self.json()["reason"].as_str().unwrap().to_owned();
        (self.status, reason)
    }
}

impl Host {
    /// Whose providers answer `status` and `answer`, and whose models write `written`.
    async fn open(status: u16, answer: &str, written: Value) -> Self {
        let answer = answer.to_owned();
        let (http, calls) = upstream(move |request| {
            if request.url.contains("/models?") {
                let models = json!([{ "id": "acme/transcribe-1", "name": "Acme Transcribe" }]);
                (200, json!({ "data": models }).to_string())
            } else {
                (status, answer.clone())
            }
        });
        let (settings, update_settings) = memory_settings(fake_settings());
        let read = Arc::clone(&settings);
        let writer = fake_writer(&fake_providers(), &written, &Asked::default(), read);
        let cloud = CloudSpeech::new(Inputs {
            settings: Arc::clone(&settings),
            update_settings,
            secrets: Arc::new(|| None),
            http,
        });
        let routes = server().await.routes;
        Self {
            voice: Voice {
                cloud,
                local: local::unsupported("no engine").speech,
                settings,
                writer,
            },
            auth: routes.auth().clone(),
            sign_in: Answering::Ortresd(Arc::new(routes)),
            calls,
        }
    }

    async fn token(&self, scopes: &[&str]) -> String {
        let scopes = scopes.iter().map(|scope| (*scope).to_owned()).collect();
        let input = IssueBearerSessionInput {
            scopes: Some(scopes),
            ..IssueBearerSessionInput::default()
        };
        let issued = self.auth.issue_session(input).await.unwrap();
        issued.token.value().to_owned()
    }

    async fn send(&self, request: axum::http::Request<Body>) -> Got {
        let (parts, body) = request.into_parts();
        let route = VoiceRoute::of(&parts.method, parts.uri.path()).unwrap();
        let request = Request::read(parts, IpAddr::V4(Ipv4Addr::LOCALHOST));
        let request = request.map_err(|refusal| refusal.status()).unwrap();
        let answer = route.answer(Some(&self.voice), &self.sign_in, &request, body);
        let (status, body) = match answer.await {
            Ok(answer) => {
                let body = match answer.body {
                    AssetBody::Bytes(body) => body,
                    AssetBody::Empty => Vec::new(),
                    AssetBody::File { .. } | AssetBody::Stream(_) => panic!("not a voice answer"),
                };
                (answer.status, body)
            }
            Err(refusal) => {
                let status = refusal.status().as_u16();
                let body = to_bytes(refusal.into_body(), usize::MAX).await.unwrap();
                (status, body.to_vec())
            }
        };
        Got {
            status,
            body: String::from_utf8(body).unwrap(),
        }
    }

    async fn ask(&self, token: &str, method: &str, path: &str, kind: &str, body: Body) -> Got {
        let request = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/voice/{path}"))
            .header("host", "box.example:3773")
            .header("content-type", kind)
            .header("authorization", format!("Bearer {token}"));
        self.send(request.body(body).unwrap()).await
    }

    async fn post(&self, token: &str, path: &str, payload: &Value) -> Got {
        let body = Body::from(payload.to_string());
        self.ask(token, "POST", path, JSON, body).await
    }

    async fn get(&self, token: &str, path: &str) -> Got {
        self.ask(token, "GET", path, JSON, Body::empty()).await
    }

    async fn record(&self, token: &str, path: &str) -> Got {
        let body = Body::from(encoded(&default_options(), &[0.0, 0.5]));
        self.ask(token, "POST", path, OCTETS, body).await
    }
}

fn cleanup(transcript: &str) -> Value {
    json!({
        "options": {
            "speechCustomWords": [],
            "speechPostProcessingPrompt": { "mode": "default", "customInstructions": "" },
        },
        "transcript": transcript,
        "draft": { "text": "", "selection": { "start": 0, "end": 0 } },
    })
}

/// Every endpoint with a request that decodes, and the scopes it needs.
fn endpoints() -> Vec<(&'static str, &'static str, Option<Value>, Vec<&'static str>)> {
    let model = Some(json!({ "modelId": "test" }));
    let reference = json!({ "provider": "work", "reference": "op://Work/Voice/key" });
    vec![
        ("GET", "cloud/keys", None, vec![OPERATE]),
        (
            "POST",
            "cloud/xai/key",
            Some(json!({ "key": "k" })),
            vec![SETTINGS],
        ),
        (
            "POST",
            "cloud/xai/key",
            Some(json!({ "key": reference })),
            vec![SETTINGS, PROVIDERS],
        ),
        ("GET", "cloud/openrouter/models", None, vec![OPERATE]),
        ("POST", "cloud/openai/transcribe", None, vec![OPERATE]),
        ("GET", "status", None, vec![OPERATE]),
        ("POST", "models/prepare", None, vec![OPERATE]),
        ("GET", "models?benchmarks=1", None, vec![OPERATE]),
        ("POST", "models/download", model.clone(), vec![SETTINGS]),
        ("POST", "models/select", model.clone(), vec![SETTINGS]),
        ("POST", "models/cancel", model.clone(), vec![SETTINGS]),
        ("POST", "models/remove", model, vec![SETTINGS]),
        (
            "POST",
            "models/link",
            Some(json!({ "path": "/models" })),
            vec![SETTINGS, FILES],
        ),
        (
            "POST",
            "acceleration",
            Some(json!({ "acceleration": "gpu:0" })),
            vec![SETTINGS],
        ),
        (
            "POST",
            "model-unload-timeout",
            Some(json!({ "timeout": "min_5" })),
            vec![SETTINGS],
        ),
        ("POST", "transcribe", None, vec![OPERATE]),
        ("POST", "post-process", Some(cleanup("um")), vec![OPERATE]),
    ]
}

#[tokio::test]
async fn every_endpoint_refuses_a_caller_without_a_session_or_a_scope() {
    let host = Host::open(
        200,
        r#"{"text":"hello"}"#,
        json!({ "transcription": "Um." }),
    )
    .await;
    let all = [OPERATE, SETTINGS, FILES, PROVIDERS];
    for (method, path, payload, needed) in endpoints() {
        let is_sound = path.ends_with("transcribe");
        let kind = if is_sound { OCTETS } else { JSON };
        let body = || match &payload {
            Some(payload) => Body::from(payload.to_string()),
            None if is_sound => Body::from(encoded(&default_options(), &[0.5])),
            None => Body::empty(),
        };
        let nobody = axum::http::Request::builder()
            .method(method)
            .uri(format!("/api/voice/{path}"))
            .header("host", "box.example:3773")
            .header("content-type", kind);
        let nobody = host.send(nobody.body(body()).unwrap()).await;
        assert_eq!(nobody.status, 401, "{path}");
        let error = nobody.json();
        assert_eq!(error["_tag"], "EnvironmentAuthInvalidError", "{path}");
        assert_eq!(error["reason"], "missing_credential", "{path}");

        for missing in &needed {
            let held: Vec<&str> = (all.iter().copied())
                .filter(|scope| scope != missing)
                .collect();
            let token = host.token(&held).await;
            let refused = host.ask(&token, method, path, kind, body()).await;
            assert_eq!(refused.status, 403, "{path} without {missing}");
            let error = refused.json();
            assert_eq!(error["_tag"], "EnvironmentScopeRequiredError", "{path}");
            assert_eq!(error["requiredPermission"], *missing, "{path}");
        }

        let token = host.token(&needed).await;
        let got = host.ask(&token, method, path, kind, body()).await;
        assert!(!matches!(got.status, 401 | 403), "{path}: {}", got.body);
        let refusal = match path {
            "transcribe" | "models/prepare" | "models/download" | "models/link" => {
                Some("speech_unavailable")
            }
            "models/select" | "models/remove" => Some("invalid_command"),
            _ => None,
        };
        if let Some(refusal) = refusal {
            assert_eq!(got.reason(), (400, refusal.to_owned()), "{path}");
        } else {
            // No key was saved for the recording.
            let is_missing_key = path == "cloud/openai/transcribe" && got.status == 422;
            assert!(is_missing_key || got.status < 300, "{path}: {}", got.body);
        }
    }
    assert!(host.calls.lock().unwrap().len() < 2, "only the catalog");
}

#[tokio::test]
async fn says_why_this_computer_writes_nothing_down() {
    let host = Host::open(200, "", Value::Null).await;
    let token = host.token(&[OPERATE]).await;
    let status = host.get(&token, "status").await;
    assert_eq!(status.status, 200);
    let expected = json!({ "supported": false, "reason": "no engine" });
    assert_eq!(status.json(), expected);
}

#[tokio::test]
async fn writes_down_on_this_computer() {
    let mut host = Host::open(200, "", Value::Null).await;
    let here = local::fixture("hello");
    host.voice.local = here.speech.clone();
    let token = host.token(&[OPERATE]).await;
    let prepared = host.post(&token, "models/prepare", &Value::Null).await;
    assert_eq!((prepared.status, prepared.body.as_str()), (204, ""));
    let written = host.record(&token, "transcribe").await;
    let expected = (200, json!({ "text": "hello" }));
    assert_eq!((written.status, written.json()), expected);
    let status = host.get(&token, "status").await.json();
    assert_eq!(status["state"], "ready");
    let listed = host.get(&token, "models?benchmarks=1").await.json();
    assert!(listed["models"][0]["benchmark"].is_object());

    // Where a linked file is, is for who may read files.
    let file = here.folder.path().join("speech/models/test.gguf");
    let theirs = here.folder.path().join("theirs.gguf");
    std::fs::rename(file, &theirs).unwrap();
    let token = host.token(&[OPERATE, SETTINGS, FILES]).await;
    let source = json!({ "path": theirs });
    let linked = host.post(&token, "models/link", &source).await.json();
    assert_eq!(linked["models"][0]["linkedFrom"], source["path"]);
    let listed = host.get(&token, "models").await.json();
    assert_eq!(listed, linked);
    let token = host.token(&[OPERATE]).await;
    let listed = host.get(&token, "models").await.json();
    assert_eq!(listed["models"][0]["state"], "installed");
    assert_eq!(listed["models"][0].get("linkedFrom"), None);
}

#[tokio::test]
async fn refuses_audio_that_is_too_long_or_not_framed() {
    let host = Host::open(200, "", Value::Null).await;
    let token = host.token(&[OPERATE]).await;
    let whole = Bytes::from(vec![0; MAX_TRANSCRIBE_BODY_BYTES]);
    for path in ["transcribe", "cloud/openai/transcribe"] {
        let chunks = [
            Ok::<_, std::io::Error>(whole.clone()),
            Ok(Bytes::from("four")),
        ];
        let chunked = Body::from_stream(futures::stream::iter(chunks));
        let chunked = host.ask(&token, "POST", path, OCTETS, chunked).await;
        assert_eq!((chunked.status, chunked.body.as_str()), (413, ""), "{path}");

        let stated = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/voice/{path}"))
            .header("host", "box.example:3773")
            .header("content-type", OCTETS)
            .header("content-length", MAX_TRANSCRIBE_BODY_BYTES + 1)
            .header("authorization", format!("Bearer {token}"));
        let stated = host.send(stated.body(Body::empty()).unwrap()).await;
        let refusal = (400, "invalid_audio".to_owned());
        assert_eq!(stated.reason(), refusal, "{path}");

        let unframed = Body::from("malformed");
        let unframed = host.ask(&token, "POST", path, OCTETS, unframed).await;
        assert_eq!(unframed.reason(), refusal, "{path}");
        let as_json = host.post(&token, path, &json!({})).await;
        assert_eq!(as_json.status, 415, "{path}");
    }
}

#[tokio::test]
async fn keeps_keys_write_only_and_tells_what_a_provider_refused() {
    let host = Host::open(401, "sensitive upstream diagnostic", Value::Null).await;
    let token = host.token(&[OPERATE, SETTINGS]).await;
    let key = json!({ "key": " fixture " });
    let saved = host.post(&token, "cloud/openai/key", &key).await;
    assert_eq!((saved.status, saved.body.as_str()), (204, ""));
    let keys = host.get(&token, "cloud/keys").await;
    let expected = json!({ "openai": true, "xai": false, "openrouter": false });
    assert_eq!(keys.json(), expected);

    // A reference needs the scope that saving it through the settings would.
    let reference = json!({ "key": { "provider": "work", "reference": "op://Work/Voice/key" } });
    let refused = host.post(&token, "cloud/xai/key", &reference).await;
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json()["requiredPermission"], PROVIDERS);
    let manager = host.token(&[OPERATE, SETTINGS, PROVIDERS]).await;
    let taken = host.post(&manager, "cloud/xai/key", &reference).await;
    assert_eq!(taken.status, 204);
    let settings = (host.voice.settings)().await.unwrap();
    let stored = json!({ "openai": "fixture", "xai": reference["key"], "openrouter": "" });
    assert_eq!(settings["cloudSpeechCredentials"], stored);

    for (path, payload) in [
        ("cloud/xai/key", json!({ "key": "op://Work/Voice/key" })),
        ("cloud/xai/key", json!({ "key": "" })),
        ("cloud/xai/key", json!({})),
        ("cloud/other/key", json!({ "key": "k" })),
    ] {
        let refused = host.post(&manager, path, &payload).await;
        assert_eq!((refused.status, refused.body.as_str()), (400, ""), "{path}");
    }

    let failed = host.record(&token, "cloud/openai/transcribe").await;
    assert_eq!(failed.status, 422);
    let error = json!({
        "_tag": "CloudSpeechError",
        "provider": "openai",
        "reason": "rejected-key",
    });
    assert_eq!(failed.json(), error);
    let shortcut = "cloud/openrouter/transcribe?model=acme/voice:nitro";
    assert_eq!(host.record(&token, shortcut).await.status, 400);

    let none = json!({ "key": null });
    let removed = host.post(&token, "cloud/openai/key", &none).await;
    assert_eq!(removed.status, 204);
    assert_eq!(host.get(&token, "cloud/keys").await.json()["openai"], false);
}

#[tokio::test]
async fn writes_down_with_the_model_that_was_asked_for() {
    let host = Host::open(200, r#"{"text":"hello"}"#, Value::Null).await;
    let token = host.token(&[OPERATE, SETTINGS]).await;
    let models = host.get(&token, "cloud/openrouter/models").await;
    let listed = json!([{ "id": "acme/transcribe-1", "name": "Acme Transcribe" }]);
    assert_eq!(models.json(), json!({ "models": listed }));
    let key = json!({ "key": "fixture" });
    host.post(&token, "cloud/openrouter/key", &key).await;
    let path = "cloud/openrouter/transcribe?model=acme%2Ftranscribe-1";
    let written = host.record(&token, path).await;
    assert_eq!(
        (written.status, written.json()),
        (200, json!({ "text": "hello" }))
    );
}

#[tokio::test]
async fn refuses_payloads_that_the_contract_does_not_have() {
    let host = Host::open(200, "", Value::Null).await;
    let token = host.token(&[OPERATE, SETTINGS, FILES]).await;
    let long = "a".repeat(4097);
    for (path, payload) in [
        ("models/select", json!({ "modelId": "" })),
        ("models/select", json!({ "modelId": long })),
        ("models/link", json!({ "path": "  " })),
        ("models/link", json!({ "path": long })),
        ("acceleration", json!({ "acceleration": "gpu:" })),
        ("acceleration", json!({ "acceleration": "npu" })),
        ("model-unload-timeout", json!({ "timeout": "min_3" })),
        ("post-process", json!({ "transcript": "um" })),
    ] {
        let refused = host.post(&token, path, &payload).await;
        assert_eq!((refused.status, refused.body.as_str()), (400, ""), "{path}");
    }
    assert_eq!(host.get(&token, "models?benchmarks=0").await.status, 400);
}

#[tokio::test]
async fn tells_why_a_cleanup_failed() {
    let host = Host::open(200, "", json!({ "failed": "Sign in to the provider." })).await;
    let token = host.token(&[OPERATE]).await;
    let failed = host.post(&token, "post-process", &cleanup("um")).await;
    assert_eq!(failed.reason(), (500, "internal_error".to_owned()));
    let error = failed.json();
    assert_eq!(error["_tag"], "EnvironmentInternalError");
    assert_eq!(error["detail"], "Sign in to the provider.");
}

#[test]
fn takes_only_its_own_requests() {
    let of = |method: Method, path: &str| VoiceRoute::of(&method, path);
    let key = VoiceRoute::SetCloudKey("x".to_owned());
    assert_eq!(of(Method::POST, "/api/voice/cloud/x/key"), Some(key));
    for (method, path) in [
        (Method::GET, "/api/voice/cloud/x/key"),
        (Method::POST, "/api/voice/cloud//key"),
        (Method::POST, "/api/voice/cloud/x/key/y"),
        (Method::POST, "/api/voice/status"),
        (Method::GET, "/api/voice"),
        (Method::GET, "/api/voices"),
        (Method::PUT, "/api/voice/acceleration"),
    ] {
        assert_eq!(of(method, path), None, "{path}");
    }
}
