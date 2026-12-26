//! Requests over a connection, against Node's recorded answers where OpenAI is out of reach and
//! against the fake identity provider for the rest.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};

use ortres_protocol::{Exit, FromServer, Router, Session};
use pretty_assertions::assert_eq;
use reqwest::Url;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio::sync::oneshot;

use super::*;
use crate::methods::{is_local, may_hand_back};
use crate::provider::codex_chat_gpt_auth::address::test_harness::{
    Harness, INSTANCE, ORIGIN, Pause, fetch, param, within,
};

const TAG: &str = "provider.chatgpt.handoff.subscribe";

fn input(profile: Value) -> Value {
    json!({
        "instanceId": INSTANCE,
        "environmentId": "environment-remote",
        "attemptId": "attempt",
        "returnUrl": "http://localhost:7001/settings",
        "profile": profile,
    })
}

fn request(id: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": id, "tag": TAG, "payload": payload, "headers": [] })
}

/// `client`, and what tells when the last copy of it is gone. A sign-in keeps one for as long as it
/// keeps its secrets.
fn watched(client: &ChatGptAuthClient) -> (ChatGptAuthClient, oneshot::Receiver<()>) {
    let (alive, gone) = oneshot::channel::<()>();
    let now_ms = Arc::clone(&client.now_ms);
    let client = ChatGptAuthClient {
        now_ms: Arc::new(move || {
            let _ = &alive;
            now_ms()
        }),
        ..client.clone()
    };
    (client, gone)
}

async fn all_gone(gone: oneshot::Receiver<()>) {
    assert!(within(gone).await.is_err(), "only a drop ends the wait");
}

/// One client's connection. Each request gets the next of the clients to reach OpenAI with.
struct Connection {
    session: Session,
    clients: Arc<Mutex<VecDeque<ChatGptAuthClient>>>,
}

impl Connection {
    fn open() -> Self {
        let clients = Arc::new(Mutex::new(VecDeque::<ChatGptAuthClient>::new()));
        let next = Arc::clone(&clients);
        let router = Router::new().stream(TAG, move |payload, _| {
            let endpoints = ChatGptHandoffEndpoints {
                discovery_url: format!("{ORIGIN}/discovery"),
                resource: format!("{ORIGIN}/v1"),
            };
            let client = next.lock().unwrap().pop_front().unwrap();
            answer(&payload, Some(endpoints), client)
        });
        Self {
            session: Session::new(Arc::new(router), Vec::new()),
            clients,
        }
    }

    /// Starts a handoff and answers what tells that nothing of it is left.
    fn start(&mut self, h: &Harness, id: &str, payload: &Value) -> oneshot::Receiver<()> {
        let (client, gone) = watched(&h.services.client);
        self.clients.lock().unwrap().push_back(client);
        let request = request(id, payload);
        assert!(is_local(&request, &self.session));
        assert!(self.session.handle_value(&request).is_empty());
        gone
    }

    /// The next message, with its request's id; a chunk is acknowledged.
    async fn next(&mut self) -> (String, FromServer) {
        let message = within(self.session.next()).await;
        let id = match &message {
            FromServer::Chunk { request_id, .. } | FromServer::Exit { request_id, .. } => {
                request_id.to_string()
            }
            _ => panic!("not a reply"),
        };
        let ack = json!({ "_tag": "Ack", "requestId": id });
        self.session.handle_value(&ack);
        (id, message)
    }

    /// Reads until the handoff `id` waits for the browser, and answers that sign-in's address.
    async fn waiting(&mut self, id: &str) -> Url {
        loop {
            let (from, message) = self.next().await;
            let FromServer::Chunk { values, .. } = message else {
                panic!("the handoff ended");
            };
            let waiting = values
                .iter()
                .find(|value| value["state"]["phase"] == "waiting");
            if let Some(waiting) = waiting.filter(|_| from == id) {
                let url = waiting["state"]["authorizationUrl"].as_str().unwrap();
                return Url::parse(url).unwrap();
            }
        }
    }

    /// Every value up to the end of the handoff `id`, and how it ended.
    async fn rest(&mut self, id: &str) -> (Vec<Value>, Exit) {
        let mut all = Vec::new();
        loop {
            match self.next().await {
                (from, FromServer::Chunk { values, .. }) if from == id => all.extend(values),
                (from, FromServer::Exit { exit, .. }) if from == id => return (all, exit),
                _ => {}
            }
        }
    }
}

/// Where the browser returns to after the user agreed at `address`.
fn returns_to(h: &Harness, address: &Url) -> Url {
    h.openai().authorize = Some(address.clone());
    let query = [
        ("code", "authorization-code".to_owned()),
        ("state", param(address, "state").unwrap()),
        ("client_id", "oaiapp_test".to_owned()),
    ];
    Url::parse_with_params(&param(address, "redirect_uri").unwrap(), query).unwrap()
}

async fn connect(address: &Url) -> std::io::Result<TcpStream> {
    let callback = Url::parse(&param(address, "redirect_uri").unwrap()).unwrap();
    TcpStream::connect(("127.0.0.1", callback.port().unwrap())).await
}

/// Waits until the sign-in's port is closed. It can outlast the sign-in's memory for a moment, and
/// so can the copy that a child process of another test holds until it runs its own program. A
/// listener that stays never ends the silent connection, and that fails the test.
async fn port_closed(address: &Url) {
    within(async {
        while let Ok(mut connection) = connect(address).await {
            let _ = connection.read(&mut [0_u8; 1]).await;
        }
    })
    .await;
}

fn golden(name: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/provider.chatgpt.handoff.subscribe");
    std::fs::read_to_string(folder.join(name)).unwrap()
}

/// The states without what differs between two runs, and without repeats: how often a state that did
/// not change is sent again depends on timing in Node too.
fn recorded(states: &[Value]) -> Vec<Value> {
    let mut states = states.to_vec();
    for state in &mut states {
        for key in ["flowId", "expiresAt"] {
            if state["state"][key].is_string() {
                state["state"][key] = json!("masked");
            }
        }
    }
    states.dedup();
    states
}

#[tokio::test]
async fn answers_like_node_in_the_recorded_cases() {
    let cases: Vec<Value> = serde_json::from_str(&golden("cases.json")).unwrap();
    let node = golden("node.ndjson");
    let node: Vec<Value> = (node.lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!((cases.len(), node.len()), (3, 3));
    // Nothing listens on this port, so no request leaves the machine.
    let nowhere = reqwest::Proxy::all("http://127.0.0.1:1").unwrap();
    let client = ChatGptAuthClient {
        http: reqwest::Client::builder().proxy(nowhere).build().unwrap(),
        ..ChatGptAuthClient::live()
    };
    for (case, node) in cases.iter().zip(node) {
        let (name, payload) = (&case["name"], &case["payload"]);
        assert_eq!((name, payload), (&node["name"], &node["payload"]));
        assert!(is_valid_input(payload), "{name}");
        let states: Vec<_> = within(answer(payload, None, client.clone()).collect()).await;
        let states: Vec<Value> = states
            .into_iter()
            .flat_map(|states| states.unwrap())
            .collect();
        let node = recorded(node["exit"]["ok"]["chunks"].as_array().unwrap());
        let states = recorded(&states);
        assert_eq!(states.last(), node.last(), "{name}");
        let mut expected = node.iter();
        for state in &states {
            assert!(expected.any(|node| node == state), "{name}: {state}");
        }
    }
}

#[tokio::test]
async fn takes_only_what_the_contract_takes_unchanged() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    let takes = |payload: &Value| is_local(&request("1", payload), &session);
    let changed = |key: &str, value: Value| {
        let mut payload = input(Value::Null);
        payload[key] = value;
        payload
    };
    let with_profile = |key: &str, value: Value| {
        let mut profile = json!({ "clientId": "oaiapp_a-B_9" });
        profile[key] = value;
        input(profile)
    };
    let long = |length: usize| json!("é".repeat(length));

    for payload in [
        input(Value::Null),
        input(json!({ "clientId": "oaiapp_a-B_9" })),
        changed("attemptId", json!("")),
        changed("attemptId", long(128)),
        changed("returnUrl", long(4_096)),
        changed("returnUrl", json!("javascript:alert(1)")),
        changed("later", json!("a key of a newer client")),
        with_profile("email", Value::Null),
        with_profile("email", json!("someone@example.test")),
        with_profile("subject", json!("")),
        with_profile("connectionLabel", json!("Work")),
        with_profile("sharingEnabled", json!(false)),
        with_profile("idTokenHint", long(16_384)),
        with_profile("redirectUri", json!("http://127.0.0.1:1/auth/callback")),
        with_profile("redirectUri", json!("http://localhost:65535/auth/callback")),
    ] {
        assert!(takes(&payload), "{payload}");
    }

    for payload in [
        Value::Null,
        json!([]),
        changed("instanceId", json!("")),
        changed("instanceId", json!(" codex")),
        changed("instanceId", json!("9codex")),
        changed("instanceId", json!("c".repeat(65))),
        changed("environmentId", json!("")),
        changed("environmentId", json!("environment ")),
        changed("environmentId", json!(1)),
        changed("attemptId", long(129)),
        changed("returnUrl", long(4_097)),
        changed("returnUrl", Value::Null),
        changed("profile", json!("oaiapp_test")),
        with_profile("clientId", json!("oaiapp_")),
        with_profile("clientId", json!("oaiapp_a.b")),
        with_profile("clientId", json!("oaiapp_a\n")),
        with_profile("clientId", json!("app_a")),
        with_profile("subject", Value::Null),
        with_profile("email", json!(" someone@example.test")),
        with_profile("email", json!("")),
        with_profile("connectionLabel", json!("Work ")),
        with_profile("sharingEnabled", json!("yes")),
        with_profile("idTokenHint", Value::Null),
        with_profile("idTokenHint", long(16_385)),
        with_profile("redirectUri", json!("https://127.0.0.1:1/auth/callback")),
        with_profile("redirectUri", json!("http://127.0.0.1:0/auth/callback")),
        with_profile("redirectUri", json!("http://example.test:1/auth/callback")),
    ] {
        assert!(!takes(&payload), "{payload}");
    }
    for key in input(Value::Null).as_object().unwrap().keys() {
        let mut payload = input(Value::Null);
        payload.as_object_mut().unwrap().remove(key);
        assert!(!takes(&payload), "without {key}");
    }
    let mut notification = request("1", &input(Value::Null));
    notification["isNotification"] = json!(true);
    assert!(!is_local(&notification, &session));

    assert!(may_hand_back(TAG));
    let refused = within(answer(&json!({}), None, ChatGptAuthClient::live()).collect::<Vec<_>>());
    assert_eq!(refused.await, [Err(hand_back_because(HandBack::Gate))]);
}

#[test]
fn leaves_the_sign_in_to_node_when_node_trusts_more_certificates() {
    assert!(live_client(None).is_some());
    assert!(live_client(Some(OsStr::new(""))).is_some());
    assert!(live_client(Some(OsStr::new("/etc/company.pem"))).is_none());
}

#[tokio::test]
async fn a_finished_handoff_sends_the_tokens_once_and_leaves_nothing_behind() {
    let h = Harness::make().await;
    let mut client = Connection::open();
    let gone = client.start(&h, "1", &input(Value::Null));
    let address = client.waiting("1").await;
    let callback = returns_to(&h, &address);
    let browser = tokio::spawn(async move { fetch(&callback).await.map(|page| page.status) });
    let (mut states, exit) = client.rest("1").await;
    assert_eq!(within(browser).await.unwrap().unwrap(), 200);
    assert_eq!(exit, Exit::Success(Value::Null));

    let finished = states.pop().unwrap();
    let id_token = finished["profile"]["credentials"]["idToken"].clone();
    assert_eq!(
        finished,
        json!({
            "phase": "finished",
            "profile": {
                "registration": {
                    "clientId": "oaiapp_test",
                    "subject": "user-test",
                    "email": "hidden@example.test",
                    "redirectUri": param(&address, "redirect_uri"),
                    "connectionLabel": "Connection 1",
                    "sharingEnabled": true,
                },
                "credentials": {
                    "clientId": "oaiapp_test",
                    "accessToken": "initial-access",
                    "refreshToken": "initial-refresh",
                    "idToken": id_token,
                    "issuer": ORIGIN,
                    "expiresAt": 3_600_000.0,
                    "earliestRefreshAt": null,
                    "scopes": [
                        "openid", "profile", "email", "offline_access", "resource.invoke",
                        "chatgpt.tokens.use.direct",
                    ],
                    "subject": "user-test",
                    "email": "hidden@example.test",
                },
            },
        })
    );
    assert!(!states.is_empty());
    let id_token = id_token.as_str().unwrap();
    for state in &states {
        let keys: BTreeSet<&str> = state["state"]
            .as_object()
            .unwrap()
            .keys()
            .map(|key| &**key)
            .collect();
        let contract = [
            "authorizationUrl",
            "credentialOwner",
            "expiresAt",
            "flowId",
            "instanceId",
            "interaction",
            "message",
            "methods",
            "phase",
        ];
        assert_eq!(keys, BTreeSet::from(contract));
        let shown = state.to_string();
        for secret in [
            "initial-access",
            "initial-refresh",
            "authorization-code",
            id_token,
        ] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
    all_gone(gone).await;
    port_closed(&address).await;
    assert_eq!(h.storage.len(), 0);
}

#[tokio::test]
async fn a_failed_handoff_shows_the_id_token_hint_only_in_the_sign_in_address() {
    let h = Harness::make().await;
    h.openai().code_error = Some("server_error".to_owned());
    let mut client = Connection::open();
    let profile = json!({ "clientId": "oaiapp_test", "idTokenHint": "secret-hint" });
    let gone = client.start(&h, "1", &input(profile));
    let address = client.waiting("1").await;
    assert_eq!(param(&address, "id_token_hint").unwrap(), "secret-hint");
    let callback = returns_to(&h, &address);
    let browser = tokio::spawn(async move { fetch(&callback).await.is_ok() });
    let (states, exit) = client.rest("1").await;
    assert!(within(browser).await.unwrap());
    assert_eq!(exit, Exit::Success(Value::Null));
    assert_eq!(states.last().unwrap()["state"]["phase"], "failed");
    let shown = Value::Array(states).to_string();
    for secret in ["secret-hint", "authorization-code", "code_verifier"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    all_gone(gone).await;
    port_closed(&address).await;
}

#[tokio::test]
async fn a_client_that_disconnects_while_the_browser_is_open_leaves_nothing_behind() {
    let h = Harness::make().await;
    let mut client = Connection::open();
    let gone = client.start(&h, "1", &input(Value::Null));
    let address = client.waiting("1").await;
    assert!(connect(&address).await.is_ok());
    drop(client);
    all_gone(gone).await;
    port_closed(&address).await;
    assert_eq!(h.storage.len(), 0);
}

#[tokio::test]
async fn a_client_that_disconnects_while_the_code_is_exchanged_leaves_nothing_behind() {
    let h = Harness::make().await;
    let pause = Pause::default();
    h.openai().pause = Some(pause.clone());
    let mut client = Connection::open();
    let gone = client.start(&h, "1", &input(Value::Null));
    let address = client.waiting("1").await;
    let callback = returns_to(&h, &address);
    let browser = tokio::spawn(async move { fetch(&callback).await });
    within(pause.entered.notified()).await;
    drop(client);
    all_gone(gone).await;
    pause.release.notify_one();
    let page = within(browser).await.unwrap().unwrap();
    assert!(!page.body.contains("authorization-code"));
    port_closed(&address).await;
    assert_eq!(h.storage.len(), 0);
}

#[tokio::test]
async fn cancelling_one_of_two_handoffs_leaves_the_other_to_finish() {
    let h = Harness::make().await;
    let mut client = Connection::open();
    let first_gone = client.start(&h, "1", &input(Value::Null));
    let first = client.waiting("1").await;
    let second_gone = client.start(&h, "2", &input(Value::Null));
    let second = client.waiting("2").await;
    for name in ["state", "nonce", "code_challenge", "redirect_uri"] {
        assert_ne!(param(&first, name), param(&second, name), "{name}");
    }

    let interrupt = json!({ "_tag": "Interrupt", "requestId": "1" });
    assert!(is_local(&interrupt, &client.session));
    let replies = client.session.handle_value(&interrupt);
    assert!(matches!(replies.as_slice(), [FromServer::Exit { .. }]));
    all_gone(first_gone).await;
    port_closed(&first).await;
    assert!(connect(&second).await.is_ok());

    let callback = returns_to(&h, &second);
    let browser = tokio::spawn(async move { fetch(&callback).await.is_ok() });
    let (states, exit) = client.rest("2").await;
    assert!(within(browser).await.unwrap());
    assert_eq!(exit, Exit::Success(Value::Null));
    assert_eq!(states.last().unwrap()["phase"], "finished");
    all_gone(second_gone).await;
}

#[tokio::test]
async fn an_address_longer_than_the_contract_allows_ends_the_stream_without_it() {
    let h = Harness::make().await;
    let mut client = Connection::open();
    let hint = "h".repeat(SIGN_IN_TEXT_MAX_LENGTH);
    let profile = json!({ "clientId": "oaiapp_test", "idTokenHint": hint });
    let gone = client.start(&h, "1", &input(profile));
    let (states, exit) = client.rest("1").await;
    assert!(!Value::Array(states).to_string().contains("hhhh"));
    let refused = format!("Failed to encode response for RPC \"{TAG}\"");
    assert_eq!(exit, Exit::die(refused));
    all_gone(gone).await;
}

#[tokio::test]
async fn a_token_longer_than_the_contract_allows_is_not_sent() {
    let mut h = Harness::make().await;
    h.signed_in().await;
    let mut profile = h.auth.export_profile().await.unwrap();
    assert!(
        reply(&ChatGptHandoffState::Finished {
            profile: profile.clone()
        })
        .is_ok()
    );
    profile.credentials.access_token = "h".repeat(SIGN_IN_TEXT_MAX_LENGTH + 1);
    let Err(Failure::Die(refused)) = reply(&ChatGptHandoffState::Finished { profile }) else {
        panic!("the token was sent");
    };
    assert!(!refused.to_string().contains("hhhh"));
}
