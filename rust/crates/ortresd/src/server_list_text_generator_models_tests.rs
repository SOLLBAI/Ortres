use std::pin::Pin;
use std::sync::Mutex;

use axum::extract::Request;
use axum::http::{StatusCode, header};
use ortres_protocol::{Router, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::hand_back_because;
use crate::server_secret_resolver::{self, SecretProviderDriver, SecretProviderSettings};
use futures::future::ready;

/// Where the fake model API listened when Node's answers were recorded.
const RECORDED_ADDRESS: &str = "127.0.0.1:38999";
const CASES: &str =
    include_str!("../../../fixtures/golden/server.listTextGeneratorModels/cases.json");
const NODE: &str =
    include_str!("../../../fixtures/golden/server.listTextGeneratorModels/node.ndjson");

type Seen = Arc<Mutex<Vec<String>>>;

fn answer(request: &Request) -> (StatusCode, Value) {
    let sent = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let ok = |body: Value| (StatusCode::OK, body);
    match request.uri().path() {
        "/v1/models" if sent(header::AUTHORIZATION.as_str()) != Some("Bearer golden-key") => (
            StatusCode::UNAUTHORIZED,
            json!({ "error": { "message": "  bad key  " } }),
        ),
        "/v1/models" => ok(json!({ "data": [
            { "id": "zeta-large", "name": "Zeta" },
            { "id": " alpha-mini " },
            { "id": "" },
            { "id": "Beta", "name": "  " },
        ] })),
        "/v1/chat/completions" => ok(json!({ "choices": [
            { "finish_reason": "stop", "message": { "content": "OK" } },
        ] })),
        "/anthropic/models" if request.uri().query() == Some("limit=1000&after_id=claude-b") => {
            ok(json!({ "data": [{ "id": "claude-a", "display_name": "A" }], "has_more": false }))
        }
        "/anthropic/models" => ok(json!({
            "data": [{ "id": "claude-b", "display_name": "B" }],
            "has_more": true,
            "last_id": "claude-b",
        })),
        "/limited/models" => (StatusCode::TOO_MANY_REQUESTS, json!({})),
        "/unreadable/models" => ok(json!({ "nope": 1 })),
        "/empty/models" => ok(json!({ "data": [] })),
        "/accented/models" => ok(json!({ "data": [{ "id": "modèle" }] })),
        _ => (StatusCode::NOT_FOUND, json!({})),
    }
}

/// A model API like the one the answers were recorded against, and what it was asked.
async fn fake_api() -> (String, Seen) {
    let seen: Seen = Seen::default();
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |request: Request| {
        let log = Arc::clone(&log);
        async move {
            let agent = request.headers().get(header::USER_AGENT);
            let agent = agent.and_then(|value| value.to_str().ok());
            log.lock().expect("log").push(format!(
                "{} {} {}",
                request.method(),
                request.uri(),
                agent.unwrap_or_default()
            ));
            let (status, body) = answer(&request);
            (
                status,
                [(header::CONTENT_TYPE, "application/json")],
                body.to_string(),
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address").to_string();
    tokio::spawn(axum::serve(listener, app).into_future());
    (address, seen)
}

struct Home {
    folder: tempfile::TempDir,
}

/// A secret provider that has one key.
struct Vault;

impl SecretProviderDriver for Vault {
    fn kind(&self) -> &str {
        "fake"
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
    ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
        let answer = |reference: &String| (reference == "a/b").then(|| "golden-key".to_owned());
        Box::pin(ready(references.iter().map(answer).collect()))
    }
}

fn vault() -> SecretResolver {
    server_secret_resolver::make(vec![Arc::new(Vault)], || {
        let vault = SecretProviderSettings {
            kind: "fake".to_owned(),
            label: "Vault".to_owned(),
            config: json!({}),
        };
        [("vault".to_owned(), vault)].into()
    })
}

impl Home {
    fn new(settings: &str) -> Self {
        let folder = tempfile::tempdir().expect("folder");
        std::fs::create_dir(folder.path().join("secrets")).expect("secrets");
        let home = Self { folder };
        home.write(settings);
        home
    }

    fn write(&self, settings: &str) {
        std::fs::write(self.folder.path().join("settings.json"), settings).expect("settings");
    }

    fn save_key(&self, key: &str) {
        let name = format!("text-generator-{}-YXBpS2V5.bin", base64_url_encode("saved"));
        let path = self.folder.path().join("secrets").join(name);
        std::fs::write(path, key).expect("key");
    }

    fn service(
        &self,
        managed_policy: bool,
        variables: &'static [(&str, &str)],
    ) -> ServerListTextGeneratorModels {
        self.service_of(managed_policy, false, variables)
    }

    fn service_of(
        &self,
        managed_policy: bool,
        is_alone: bool,
        variables: &'static [(&str, &str)],
    ) -> ServerListTextGeneratorModels {
        ServerListTextGeneratorModels::new(
            self.folder.path().join("settings.json"),
            self.folder.path().join("secrets"),
            managed_policy,
            is_alone,
            vault(),
            move |name| {
                let found = variables.iter().find(|(variable, _)| *variable == name);
                found.map(|(_, value)| (*value).to_owned())
            },
        )
    }
}

const NOTHING_SAVED: &str = r#"{"projectSettingsFolded":true}"#;

fn saved(address: &str, api_key: &str) -> String {
    json!({ "projectSettingsFolded": true, "textGenerators": { "saved": {
        "kind": "openaiCompatible",
        "baseUrl": format!("http://{address}/v1"),
        "apiKey": api_key,
        "enabled": true,
    } } })
    .to_string()
}

fn exit(answer: Result<Value, Failure>) -> Value {
    match answer {
        Ok(value) => json!({ "ok": value }),
        Err(Failure::Fail(error)) => {
            json!({ "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] } })
        }
        Err(other) => panic!("{other:?}"),
    }
}

fn is_local(payload: Value) -> bool {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    crate::methods::is_local(
        &json!({
            "_tag": "Request", "id": "1", "tag": LIST_TEXT_GENERATOR_MODELS,
            "payload": payload, "headers": [],
        }),
        &session,
    )
}

#[tokio::test]
async fn answers_as_node_did_in_the_recorded_cases() {
    let (address, seen) = fake_api().await;
    let cases = CASES.replace(RECORDED_ADDRESS, &address);
    let cases: Vec<Value> = serde_json::from_str(&cases).expect("cases");
    let expected = NODE.replace(RECORDED_ADDRESS, &address);
    let expected: Vec<Value> = expected
        .lines()
        .map(|line| serde_json::from_str(line).expect("line"))
        .collect();
    assert_eq!((cases.len(), expected.len()), (15, 15));

    let home = Home::new(NOTHING_SAVED);
    let service = home.service(false, &[]);
    for (case, node) in cases.iter().zip(&expected) {
        let name = case["name"].as_str().expect("name");
        assert_eq!(case["name"], node["name"]);
        // The generator Node saved through `server.updateSettings` before these.
        if name == "saved generator" {
            home.write(&saved(&address, SECRET_REDACTED));
            home.save_key("golden-key");
        }
        let asked = seen.lock().expect("log").len();
        let payload = &case["payload"];
        assert!(is_local(payload.clone()), "{name}");
        assert_eq!(exit(service.handle(payload).await), node["exit"], "{name}");
        if name == "saved generator from the cache" {
            assert_eq!(seen.lock().expect("log").len(), asked, "{name}");
        }
    }
    let seen = seen.lock().expect("log");
    assert_eq!(seen[0], "GET /v1/models node");
}

#[test]
fn leaves_inputs_it_does_not_decode_to_node() {
    let config = json!({ "kind": "anthropic", "baseUrl": "https://api.example.com/v1" });
    let with = |key: &str, value: Value| {
        let mut config = config.clone();
        config[key] = value;
        json!({ "id": "draft", "config": config })
    };
    assert!(is_local(json!({ "id": "draft", "config": config })));
    assert!(is_local(
        json!({ "id": "a_1-b", "refresh": true, "test": false })
    ));
    for payload in [
        json!({}),
        json!([]),
        json!({ "id": 1 }),
        json!({ "id": "" }),
        json!({ "id": " draft" }),
        json!({ "id": "1draft" }),
        json!({ "id": "a".repeat(65) }),
        json!({ "id": "draft", "refresh": null }),
        json!({ "id": "draft", "test": "yes" }),
        json!({ "id": "draft", "model": "  " }),
        json!({ "id": "draft", "config": null }),
        json!({ "id": "draft", "other": true }),
        with("apiKey", json!({ "provider": "vault", "reference": "a/b" })),
        with("apiKey", Value::Null),
        with("kind", json!("other")),
        with("baseUrl", json!("ftp://api.example.com")),
        with("baseUrl", json!("https://name:word@api.example.com")),
        with("baseUrl", json!("https://api.example.com/v1?key=1")),
        with("label", json!(" ")),
        with("other", json!(1)),
    ] {
        assert!(!is_local(payload.clone()), "{payload}");
    }
}

#[tokio::test]
async fn answers_with_more_authorities_and_wherever_there_is_no_node_server() {
    let (address, seen) = fake_api().await;
    let draft = json!({ "id": "draft", "config": {
        "kind": "openaiCompatible",
        "baseUrl": format!("http://{address}/v1"),
        "apiKey": "golden-key",
    } });
    let home = Home::new(NOTHING_SAVED);
    for (is_alone, variables) in [
        (false, &[("NODE_EXTRA_CA_CERTS", "/company.pem")][..]),
        (true, &[("NODE_TLS_REJECT_UNAUTHORIZED", "0")][..]),
        (true, &[("NODE_OPTIONS", "--use-system-ca")][..]),
    ] {
        let service = home.service_of(false, is_alone, variables);
        let answer = service.handle(&draft).await;
        assert!(answer.is_ok(), "{variables:?}: {answer:?}");
    }
    assert_eq!(seen.lock().expect("log").len(), 3);
    let managed = home.service_of(true, true, &[]);
    assert_eq!(
        managed.handle(&draft).await,
        Err(hand_back_because(HandBack::Unsupported))
    );
}

#[tokio::test]
async fn reads_a_key_from_a_secret_provider_without_node() {
    let (address, seen) = fake_api().await;
    let config = |reference: &str| {
        json!({
            "kind": "openaiCompatible",
            "baseUrl": format!("http://{address}/v1"),
            "apiKey": { "provider": "vault", "reference": reference },
        })
    };
    let home = Home::new(NOTHING_SAVED);
    let service = home.service_of(false, true, &[]);
    let draft = json!({ "id": "draft", "config": config("a/b") });
    assert!(service.handle(&draft).await.is_ok());
    let unknown = json!({ "id": "draft", "config": config("a/c") });
    let answer = service.handle(&unknown).await;
    let Err(Failure::Fail(error)) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(error["_tag"], "TextGeneratorError");
    assert!(error["detail"].as_str().unwrap().contains("\"Vault\""));

    let saved = json!({
        "projectSettingsFolded": true, "textGenerators": { "saved": config("a/b") },
    });
    home.write(&saved.to_string());
    assert!(service.handle(&json!({ "id": "saved" })).await.is_ok());
    assert_eq!(seen.lock().expect("log").len(), 2);
}

#[tokio::test]
async fn hands_back_what_only_node_can_answer() {
    let (address, seen) = fake_api().await;
    let draft = |api_key: &str| {
        json!({ "id": "draft", "config": {
            "kind": "openaiCompatible",
            "baseUrl": format!("http://{address}/v1"),
            "apiKey": api_key,
        } })
    };
    let handed_back = |answer: Result<Value, Failure>, reason: HandBack| {
        assert_eq!(answer, Err(hand_back_because(reason)));
    };
    let home = Home::new(NOTHING_SAVED);

    let managed = home.service(true, &[]);
    handed_back(
        managed.handle(&draft("golden-key")).await,
        HandBack::Unsupported,
    );
    for variables in [
        &[("NODE_TLS_REJECT_UNAUTHORIZED", "0")][..],
        &[("NODE_OPTIONS", "--use-system-ca")][..],
    ] {
        let own_certificates = home.service(false, variables);
        handed_back(
            own_certificates.handle(&draft("golden-key")).await,
            HandBack::Unsupported,
        );
    }
    let service = home.service(false, &[]);
    handed_back(service.handle(&draft("clé")).await, HandBack::Unsupported);

    // A saved key that is a reference, or that does not go into a header as Node sends it.
    let reference = json!({ "projectSettingsFolded": true, "textGenerators": { "saved": {
        "kind": "anthropic",
        "baseUrl": format!("http://{address}/v1"),
        "apiKey": { "provider": "vault", "reference": "a/b" },
    } } });
    home.write(&reference.to_string());
    handed_back(
        service.handle(&json!({ "id": "saved" })).await,
        HandBack::Unsupported,
    );
    home.write(&saved(&address, SECRET_REDACTED));
    home.save_key("golden-key\n");
    handed_back(
        service.handle(&json!({ "id": "saved" })).await,
        HandBack::Unsupported,
    );

    // Settings only Node can read.
    home.write("{}");
    handed_back(
        service.handle(&draft("golden-key")).await,
        HandBack::Unsupported,
    );
    assert_eq!(seen.lock().expect("log").len(), 0);

    // Node orders these by its locale.
    home.write(NOTHING_SAVED);
    let mut accented = draft("golden-key");
    accented["config"]["baseUrl"] = json!(format!("http://{address}/accented"));
    handed_back(service.handle(&accented).await, HandBack::Locale);
    // Node sends the paid test, so it must not have gone out from here as well.
    accented["test"] = json!(true);
    seen.lock().expect("log").clear();
    handed_back(service.handle(&accented).await, HandBack::Locale);
    assert_eq!(*seen.lock().expect("log"), ["GET /accented/models node"]);
}
