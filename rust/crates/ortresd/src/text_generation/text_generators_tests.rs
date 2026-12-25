//! `apps/server/src/textGeneration/TextGenerators.test.ts`: every case. The model APIs are
//! loopback servers, because the drivers send real requests.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;

use axum::Router;
use axum::body::Bytes;
use axum::http::header::CONTENT_TYPE;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse as _;
use ortres_provider::provider_core::server_text_generation_operations::Operation;
use ortres_provider::provider_options::ModelSelection;
use pretty_assertions::assert_eq;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::*;
use crate::server_secret_resolver;
use futures::future::FutureExt as _;

const ID: &str = "router";

struct Seen {
    target: String,
    headers: HeaderMap,
    body: Value,
}

type Answer = Box<dyn Fn(&str, &Value) -> Value + Send + Sync>;

/// A model API that records its requests.
struct Upstream {
    base_url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Answers for the next requests, ahead of the usual one.
    next: Arc<Mutex<VecDeque<(StatusCode, Value)>>>,
    server: JoinHandle<()>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Upstream {
    async fn start(answer: Answer) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let next: Arc<Mutex<VecDeque<(StatusCode, Value)>>> = Arc::default();
        let (record, queued, answer) = (seen.clone(), next.clone(), Arc::new(answer));
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let target = uri.path_and_query().unwrap().to_string();
            let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let queued = queued.lock().unwrap().pop_front();
            let reply = queued.unwrap_or_else(|| (StatusCode::OK, answer(&target, &body)));
            record.lock().unwrap().push(Seen {
                target,
                headers,
                body,
            });
            let content_type = [(CONTENT_TYPE, "application/json")];
            async move { (reply.0, content_type, reply.1.to_string()).into_response() }
        });
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base_url,
            seen,
            next,
            server,
        }
    }

    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// Each request's path and `authorization` header.
    fn requests(&self) -> Vec<(String, Option<String>)> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .map(|seen| (seen.target.clone(), header(seen, "authorization")))
            .collect()
    }
}

fn header(seen: &Seen, name: &str) -> Option<String> {
    let value = seen.headers.get(name)?;
    Some(value.to_str().unwrap().to_owned())
}

type Settings = Arc<Mutex<Value>>;

fn generator(base_url: &str, members: Value) -> Value {
    let mut config = json!({
        "kind": "openaiCompatible",
        "baseUrl": base_url,
        "apiKey": "",
        "enabled": true,
    });
    for (key, member) in members.as_object().unwrap() {
        config[key] = member.clone();
    }
    config
}

fn settings_with(config: Value) -> Value {
    json!({ "textGenerators": { ID: config } })
}

fn layer(config: Value, policy: Option<&Value>) -> (TextGenerators, Settings) {
    let settings: Settings = Arc::new(Mutex::new(settings_with(config)));
    let current = settings.clone();
    let get_settings: GetSettings =
        Arc::new(move || ready(Some(current.lock().unwrap().clone())).boxed());
    let secrets = server_secret_resolver::layer(Vec::new(), HashMap::new);
    (make(get_settings, policy, secrets), settings)
}

fn request() -> Request {
    Request {
        operation: Operation::GenerateThreadTitle,
        cwd: "/unused".to_owned(),
        prompt: "Name this thread.".to_owned(),
        output_schema: json!({
            "type": "object",
            "properties": { "title": { "type": "string" } },
            "required": ["title"],
            "additionalProperties": false,
        }),
        model_selection: ModelSelection {
            instance_id: ID.to_owned(),
            model: "some/model".to_owned(),
            options: None,
        },
        attachments: None,
        investigate: None,
    }
}

fn list(id: &str) -> ListTextGeneratorModelsInput {
    ListTextGeneratorModelsInput {
        id: id.to_owned(),
        ..ListTextGeneratorModelsInput::default()
    }
}

// TextGenerators.test.ts:45. The drivers' own tests check that a redirect is refused.
#[tokio::test]
async fn generates_structured_text_with_its_apis_request_shape() {
    for (kind, path, auth, reply) in [
        (
            "openaiCompatible",
            "/v1/chat/completions",
            ("authorization", "Bearer secret"),
            json!({ "choices": [{
                "finish_reason": "stop",
                "message": { "content": "{\"title\":\"Fix login\"}" },
            }] }),
        ),
        (
            "anthropic",
            "/v1/messages",
            ("x-api-key", "secret"),
            json!({
                "stop_reason": "end_turn",
                "content": [{ "type": "text", "text": "{\"title\":\"Fix login\"}" }],
            }),
        ),
    ] {
        let upstream = Upstream::start(Box::new(move |_, _| reply.clone())).await;
        let members = json!({ "kind": kind, "apiKey": "secret" });
        let (generators, _) = layer(generator(&upstream.base_url, members), None);
        let run = generators.runner(ID).await.unwrap();
        let result = run(request()).await.unwrap();
        assert_eq!(result, json!({ "title": "Fix login" }));
        assert!(generators.runner("codex").await.is_none());
        {
            let seen = upstream.seen.lock().unwrap();
            assert_eq!(seen[0].target, path);
            assert_eq!(header(&seen[0], auth.0).as_deref(), Some(auth.1));
            assert_eq!(seen[0].body["model"], "some/model");
            assert_eq!(
                seen[0].body["messages"],
                json!([{ "role": "user", "content": "Name this thread." }])
            );
        }

        let rejected = json!({ "error": { "message": "Incorrect API key provided" } });
        let next = &upstream.next;
        next.lock()
            .unwrap()
            .push_back((StatusCode::UNAUTHORIZED, rejected));
        let failure = run(request()).await.unwrap_err();
        assert_eq!(failure.operation, "generateThreadTitle");
        assert!(
            failure
                .detail
                .ends_with("rejected the API key: Incorrect API key provided"),
            "{}",
            failure.detail
        );
    }
}

// TextGenerators.test.ts:90
#[tokio::test]
async fn a_turned_off_text_generator_fails_instead_of_calling_its_api() {
    let upstream = Upstream::start(Box::new(|_, _| Value::Null)).await;
    let members = json!({ "enabled": false, "label": "OpenRouter" });
    let (generators, _) = layer(generator(&upstream.base_url, members), None);
    let run = generators.runner(ID).await.unwrap();
    let failure = run(request()).await.unwrap_err();
    assert_eq!(
        failure.detail,
        "OpenRouter is off. Turn it on in Settings → Providers."
    );
    assert_eq!(upstream.count(), 0);
}

// TextGenerators.test.ts:105
#[tokio::test]
async fn lists_models_once_per_config_following_anthropic_pagination_until_refreshed() {
    let upstream = Upstream::start(Box::new(|target, _| {
        assert!(target.starts_with("/v1/models?"), "{target}");
        if target.contains("after_id=claude-b") {
            json!({ "data": [{ "id": "claude-a" }], "has_more": false })
        } else {
            json!({
                "data": [{ "id": "claude-b", "display_name": "Claude B" }],
                "has_more": true,
                "last_id": "claude-b",
            })
        }
    }))
    .await;
    let config = |api_key: &str| {
        let members = json!({ "kind": "anthropic", "apiKey": api_key });
        generator(&upstream.base_url, members)
    };
    let (generators, settings) = layer(config("secret"), None);

    let listed = generators.list_models(list(ID)).await.unwrap();
    assert_eq!(
        json!(listed.models),
        json!([
            { "id": "claude-a", "name": "claude-a" },
            { "id": "claude-b", "name": "Claude B" },
        ])
    );
    generators.list_models(list(ID)).await.unwrap();
    assert_eq!(upstream.count(), 2);

    let refresh = ListTextGeneratorModelsInput {
        refresh: Some(true),
        ..list(ID)
    };
    generators.list_models(refresh).await.unwrap();
    assert_eq!(upstream.count(), 4);

    *settings.lock().unwrap() = settings_with(config("rotated"));
    generators.list_models(list(ID)).await.unwrap();
    assert_eq!(upstream.count(), 6);
}

// TextGenerators.test.ts:153
#[tokio::test]
async fn checks_unsaved_settings_keeping_the_saved_key_behind_a_redaction_marker() {
    let answer = |target: &str, body: &Value| {
        if target.ends_with("/chat/completions") {
            json!({
                "model": body["model"],
                "choices": [{ "finish_reason": "stop", "message": { "content": "OK" } }],
            })
        } else {
            json!({ "data": [{ "id": "model-a" }] })
        }
    };
    let saved = Upstream::start(Box::new(answer)).await;
    let new = Upstream::start(Box::new(answer)).await;
    let saved_config = generator(&saved.base_url, json!({ "apiKey": "saved-key" }));
    let (generators, _) = layer(saved_config.clone(), None);
    let check = |id: &str, base_url: &str, api_key: &str| {
        generators.list_models(ListTextGeneratorModelsInput {
            config: Some(generator(base_url, json!({ "apiKey": api_key }))),
            ..list(id)
        })
    };

    let drafted = check("draft", &new.base_url, "typed-key").await.unwrap();
    assert_eq!(
        json!(drafted.models),
        json!([{ "id": "model-a", "name": "model-a" }])
    );
    check(ID, &saved.base_url, SECRET_REDACTED).await.unwrap();
    // The saved key goes only to the endpoint it was saved for.
    check(ID, &new.base_url, SECRET_REDACTED).await.unwrap();
    let models = |key: Option<&str>| ("/v1/models".to_owned(), key.map(str::to_owned));
    assert_eq!(
        new.requests(),
        [models(Some("Bearer typed-key")), models(None)]
    );
    assert_eq!(saved.requests(), [models(Some("Bearer saved-key"))]);

    // Listing alone proves nothing about the key on some APIs; a test asks the model itself.
    let test = ListTextGeneratorModelsInput {
        test: Some(true),
        model: Some("chosen/model".to_owned()),
        ..list(ID)
    };
    let tested = generators.list_models(test).await.unwrap();
    assert_eq!(tested.tested_model.as_deref(), Some("chosen/model"));
    assert_eq!(
        saved.requests().last(),
        Some(&(
            "/v1/chat/completions".to_owned(),
            Some("Bearer saved-key".to_owned())
        ))
    );

    // An allow-list names agent drivers only, so no unsaved config may reach an API either.
    let policy = json!({
        "organization": "Example Corp",
        "lockedSettings": [],
        "limits": { "providers": { "allowedDrivers": ["codex"], "lockedInstanceFields": {} } },
    });
    let (managed, _) = layer(saved_config, Some(&policy));
    let requests_before = new.count() + saved.count();
    let refused = managed
        .list_models(ListTextGeneratorModelsInput {
            config: Some(generator(&new.base_url, json!({ "apiKey": "k" }))),
            test: Some(true),
            ..list("draft")
        })
        .await
        .unwrap_err();
    assert!(refused.detail.contains("policy"), "{}", refused.detail);
    assert_eq!(new.count() + saved.count(), requests_before);
}

#[tokio::test]
async fn a_test_without_a_model_tries_a_cheap_one() {
    for (ids, expected) in [
        (vec!["big", "Some-Mini"], Ok("Some-Mini")),
        (vec!["big", "bigger"], Ok("big")),
        (vec![], Err("Lab lists no models to test with.")),
    ] {
        let data: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
        let upstream = Upstream::start(Box::new(move |target, _| {
            if target.ends_with("/models") {
                json!({ "data": data })
            } else {
                json!({ "choices": [{
                    "finish_reason": "stop",
                    "message": { "content": "OK" },
                }] })
            }
        }))
        .await;
        let config = generator(&upstream.base_url, json!({ "label": "Lab" }));
        let (generators, _) = layer(config, None);
        let test = ListTextGeneratorModelsInput {
            test: Some(true),
            ..list(ID)
        };
        let tested = generators.list_models(test).await;
        let tested = tested.map(|tested| tested.tested_model.unwrap());
        let tested = tested.map_err(|error| error.detail);
        assert_eq!(tested.as_deref().map_err(String::as_str), expected);
    }
}

#[tokio::test]
async fn names_what_is_missing() {
    let (generators, _) = layer(generator("https://api.test/v1", json!({})), None);
    let missing = generators.list_models(list("gone")).await.unwrap_err();
    assert_eq!(missing.detail, "That text generator no longer exists.");

    let secrets = server_secret_resolver::layer(Vec::new(), HashMap::new);
    let unreadable = make(Arc::new(|| ready(None).boxed()), None, secrets);
    let failed = unreadable.list_models(list(ID)).await.unwrap_err();
    assert_eq!(failed.detail, "Couldn't read this environment's settings.");
    assert!(unreadable.runner(ID).await.is_none());

    let reference = json!({ "provider": "vault", "reference": "key" });
    let config = generator("https://api.test/v1", json!({ "apiKey": reference }));
    let (generators, _) = layer(config, None);
    let run = generators.runner(ID).await.unwrap();
    assert_eq!(
        run(request()).await.unwrap_err().detail,
        "Could not read the credential from the secret provider \"vault\". Unlock or fix it in Settings, then try again."
    );
}

#[test]
fn labels_a_generator_by_its_host_when_it_has_no_label() {
    let label = |base_url: &str| generator_label(&json!({ "baseUrl": base_url }));
    assert_eq!(label("https://api.test:8443/v1"), "api.test:8443");
    assert_eq!(label("https://api.test:443/v1"), "api.test");
    assert_eq!(label("not a url"), "The model API");
}
