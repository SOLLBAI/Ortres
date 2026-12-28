use std::collections::HashMap;
use std::sync::Mutex;

use pretty_assertions::assert_eq;
use reqwest::Url;
use rusqlite::Connection;

use super::*;
use crate::mcp::mcp_invocation_context::LINK_EXPIRES_AT_HEADER;
use crate::node_calls::ChunkStream as NodeRequests;
use crate::peer::peer_links::tests::REGISTERED;
use crate::peer::peer_mcp_client::tests::respond;
use crate::peer::peer_mcp_client::{PeerHttp, PeerRequest, PeerResponse};

const NODE: &str = include_str!("../../../../fixtures/golden/peerLinks/node.ndjson");
const SCOPES: [&str; 6] = [
    "access:read",
    "access:write",
    "orchestration:read",
    "orchestration:operate",
    "settings:write",
    "source-control:write",
];

/// The environments around the one that was recorded, as each case found them.
#[derive(Default)]
struct World {
    /// The case being replayed. What a real environment served for it is in `exit`.
    exit: Mutex<Value>,
    /// The linked environment: "", "off" or "down".
    peer: Mutex<&'static str>,
    /// What the fake environment on port 4977 does.
    box_mode: Mutex<String>,
    /// The bodies the linked environment was asked to pair with.
    pairings: Mutex<Vec<Value>>,
}

fn descriptor(id: &str, label: &str, without: &str) -> PeerResponse {
    let mut capabilities = json!({ "repositoryIdentity": true });
    for name in [
        "mcpModeLimitHeader",
        "linkFence",
        "linkThreadStream",
        "linkClientPairing",
        "linkPairingForLink",
    ] {
        capabilities[name] = json!(name != without);
    }
    let descriptor = json!({
        "environmentId": id, "label": label, "serverVersion": "1.0.0",
        "platform": { "os": "linux", "arch": "x64" }, "capabilities": capabilities,
    });
    respond(200, &[], &descriptor.to_string())
}

fn redirect(request: &PeerRequest, answer: &str) -> PeerResponse {
    let body: Value = serde_json::from_str(request.body.as_ref().unwrap()).unwrap();
    let state = body["authorization"]["state"].as_str().unwrap();
    let to = format!("http://127.0.0.1/t3code-peer-link?{answer}&state={state}");
    respond(200, &[], &json!({ "redirectTo": to }).to_string())
}

const TOKEN: &str =
    r#"{"access_token":"fixture","token_type":"Bearer","expires_in":2592000,"scope":""}"#;

impl World {
    fn recorded(&self) -> Value {
        self.exit.lock().unwrap()["ok"].clone()
    }

    fn peer(&self, url: &Url, request: &PeerRequest) -> Result<PeerResponse, String> {
        let mode = *self.peer.lock().unwrap();
        if mode == "down" {
            return Err("refused".to_owned());
        }
        let param = |name: &str| url.query_pairs().find(|(key, _)| key == name).unwrap().1;
        let path = url.path();
        if path.starts_with("/api/links/thread/") {
            if mode == "off" {
                return Ok(respond(403, &[], r#"{"error":"linked_environments_off"}"#));
            }
            if param("thread") == "thread:gone" {
                return Ok(respond(404, &[], r#"{"error":"thread_not_found"}"#));
            }
        }
        Ok(match path {
            "/.well-known/t3/environment" => descriptor("environment-peer", "Peer", ""),
            "/oauth/mcp/register" if mode == "off" => {
                let refusal = json!({
                    "error": "invalid_client_metadata",
                    "error_description": "Linked environments is off on that machine. Turn it on in its Settings → Labs, or without a desktop, set \"linkedEnvironmentsEnabled\": true in userdata/settings.json in its T3 home (~/.t3 by default).",
                });
                respond(400, &[], &refusal.to_string())
            }
            "/oauth/mcp/register" => respond(201, &[], REGISTERED),
            "/oauth/mcp/decision" if request.body.as_ref().unwrap().contains("NOTACODE") => {
                let refusal = json!({
                    "_tag": "AuthMcpApprovalError",
                    "message": "That pairing code is unknown, expired, or already used.",
                });
                respond(400, &[], &refusal.to_string())
            }
            "/oauth/mcp/decision" => redirect(request, "code=c"),
            "/oauth/mcp/token" => respond(200, &[], TOKEN),
            "/oauth/mcp/revoke" => {
                assert_eq!(request.body.as_deref(), Some("token=fixture"));
                respond(200, &[], "")
            }
            "/api/peer-link/client-pairing" => {
                let body = serde_json::from_str(request.body.as_ref().unwrap()).unwrap();
                self.pairings.lock().unwrap().push(body);
                if mode == "off" {
                    let refusal =
                        json!({ "_tag": "EnvironmentHttpForbiddenError", "message": "Off." });
                    respond(403, &[], &refusal.to_string())
                } else {
                    let recorded = self.recorded();
                    let issued = json!({
                        "credential": recorded["credential"], "expiresAt": recorded["expiresAt"],
                    });
                    respond(200, &[], &issued.to_string())
                }
            }
            "/api/links/thread/item" if param("item") == "turn-item:gone" => {
                respond(200, &[], r#"{"item":null}"#)
            }
            "/api/links/thread/history" if param("cursor") == "nonsense" => respond(500, &[], "{}"),
            "/api/links/thread/item" | "/api/links/thread/history" => {
                respond(200, &[], &self.recorded().to_string())
            }
            "/api/links/thread/stream" => {
                let item = &self.recorded()["chunks"][0];
                respond(200, &[], &format!("data: {item}\n\n"))
            }
            _ => panic!("{path}"),
        })
    }

    /// The scripted environment the `box.*` cases were recorded against.
    fn fake_box(&self, url: &Url, request: &PeerRequest) -> Result<PeerResponse, String> {
        let mode = self.box_mode.lock().unwrap().clone();
        let path = url.path();
        if path == "/.well-known/t3/environment" {
            let label = if mode == "renamed" { "Box 2" } else { "Box" };
            let without = match mode.as_str() {
                "old" => "mcpModeLimitHeader",
                "oldThreads" => "linkThreadStream",
                "oldPairing" => "linkClientPairing",
                _ => "",
            };
            return Ok(descriptor("environment-box", label, without));
        }
        let step = path.rsplit('/').next().unwrap();
        match mode.strip_prefix(step).and_then(|it| it.strip_prefix('.')) {
            Some("reset") => return Err("reset".to_owned()),
            Some("empty") => {
                let status = if step == "register" { 201 } else { 200 };
                return Ok(respond(status, &[], "{}"));
            }
            Some("html") => return Ok(respond(200, &[], "<p>hello</p>")),
            Some(status) => return Ok(respond(status.parse().unwrap(), &[], "{}")),
            None => {}
        }
        let renewed = [(LINK_EXPIRES_AT_HEADER, "2030-01-01T00:00:00.000Z")];
        Ok(match step {
            "register" => respond(201, &[], REGISTERED),
            "decision" => match mode.as_str() {
                "denied" => redirect(request, "error=access_denied"),
                "badRedirect" => respond(200, &[], r#"{"redirectTo":"nonsense"}"#),
                _ => redirect(request, "code=c"),
            },
            "token" => respond(200, &[], TOKEN),
            "revoke" => respond(200, &[], "{}"),
            "item" => respond(200, &renewed, r#"{"item":null}"#),
            "history" => respond(
                200,
                &[],
                r#"{"snapshotSequence":7,"items":[],"hasMoreHistory":false,"nextCursor":null}"#,
            ),
            "stream" => {
                let hello = Ok(b": hi\n\n".to_vec());
                let cut = (mode == "cut").then(|| Err("reset".to_owned()));
                PeerResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body: stream::iter([hello].into_iter().chain(cut)).boxed(),
                }
            }
            _ => panic!("{path}"),
        })
    }
}

struct Network(Arc<World>);

impl PeerHttp for Network {
    fn execute(&self, request: PeerRequest) -> BoxFuture<'static, Result<PeerResponse, String>> {
        let url = Url::parse(&request.url).unwrap();
        let answer = match (url.host_str().unwrap(), url.port()) {
            ("127.0.0.1" | "localhost", Some(4972 | 4974)) | ("other.example", None) => {
                self.0.peer(&url, &request)
            }
            ("127.0.0.1", Some(4977)) | ("box.example", None) => self.0.fake_box(&url, &request),
            ("127.0.0.1", Some(4971)) => Ok(descriptor("environment-self", "Here", "")),
            ("127.0.0.1", Some(4973)) => Ok(respond(200, &[], "<p>hello</p>")),
            ("127.0.0.1", Some(4975)) => return future::pending().boxed(),
            _ => Err("refused".to_owned()),
        };
        future::ready(answer).boxed()
    }
}

/// The link cards the recording had put in its database.
struct Cards(Mutex<Vec<Value>>);

impl Cards {
    fn new() -> Self {
        let url = "http://127.0.0.1:4972";
        let cards = [
            ("decline", json!({ "hint": "box" })),
            ("unlinked", json!({ "hint": "box" })),
            ("existing", json!({ "hint": "box" })),
            ("bad-code", json!({ "hint": "box" })),
            (
                "legacy",
                json!({ "url": url, "environmentId": "environment-peer" }),
            ),
            (
                "link",
                json!({ "url": url, "requestedAccess": "full-access" }),
            ),
        ];
        let card = |(name, mut card): (&str, Value)| {
            card["id"] = json!(format!("turn-item:link-request:{name}"));
            for (key, value) in [
                ("threadId", "thread:laptop"),
                ("runId", "run:1"),
                ("nodeId", "node:1"),
                ("type", "link_request"),
                ("reason", "To run the tests there"),
                ("linkStatus", "pending"),
            ] {
                card[key] = json!(value);
            }
            card
        };
        Self(Mutex::new(cards.into_iter().map(card).collect()))
    }
}

impl CardThreads for Cards {
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        _: ProjectionRecordField,
        _: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadFailure>> {
        let read = if thread_id == "thread:laptop" {
            Ok(ThreadRecords {
                thread: json!({ "id": thread_id, "deletedAt": null }),
                turn_items: self.0.lock().unwrap().clone(),
                ..ThreadRecords::default()
            })
        } else {
            Err(ThreadFailure::unread(thread_id))
        };
        future::ready(read).boxed()
    }

    fn record(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadFailure>> {
        assert_eq!(command["type"], "link_request.record");
        let mut cards = self.0.lock().unwrap();
        let card = cards
            .iter_mut()
            .find(|card| card["id"] == command["turnItemId"])
            .unwrap();
        for key in ["linkStatus", "failure"] {
            card[key] = command[key].clone();
        }
        future::ready(Ok(())).boxed()
    }
}

/// Node, answering each of ortresd's requests with what `answer` makes of it.
fn node_answering(answer: impl Fn(&str, &Value) -> Value + Send + 'static) -> Arc<NodeCalls> {
    let node = Arc::new(NodeCalls::default());
    let mut requests: NodeRequests = node.subscribe();
    let answers = Arc::clone(&node);
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            for request in batch {
                let value = answer(request["tag"].as_str().unwrap(), &request["payload"]);
                let id = request["id"].as_u64().unwrap();
                answers.answer(id, ortres_protocol::Exit::Success(value));
            }
        }
    });
    node
}

/// The codes only Node's network stack gives, as it gave them when the cases were recorded.
fn node_probe_failure(origin: &str) -> Value {
    let message = match origin {
        "https://127.0.0.1:4976" => format!(
            "{origin} presented a certificate this machine rejected (DEPTH_ZERO_SELF_SIGNED_CERT)."
        ),
        "https://nowhere.invalid" => format!("{origin} did not answer (ENOTFOUND)."),
        _ => format!("{origin} did not answer (ECONNREFUSED)."),
    };
    json!({ "reason": "unreachable", "message": message })
}

struct Here {
    rpc: Arc<PeerRpc>,
    world: Arc<World>,
    enabled: Arc<Mutex<bool>>,
    database: Arc<Mutex<Connection>>,
    cards: Arc<Cards>,
}

fn here() -> Here {
    let database = Connection::open_in_memory().unwrap();
    database
        .execute_batch(
            "CREATE TABLE peer_environment_links (
                environment_id TEXT PRIMARY KEY, secret_name TEXT NOT NULL, label TEXT NOT NULL,
                urls_json TEXT NOT NULL, access TEXT NOT NULL, linked_at TEXT NOT NULL,
                expires_at TEXT NOT NULL, last_reached_at TEXT, last_error TEXT,
                fenced INTEGER NOT NULL DEFAULT 0)",
        )
        .unwrap();
    let database = Arc::new(Mutex::new(database));
    let world = Arc::<World>::default();
    let cards = Arc::new(Cards::new());
    let enabled = Arc::new(Mutex::new(true));
    let on = enabled.clone();
    let node = node_answering(|tag, payload| match tag {
        "peerLinkProbeFailure" => node_probe_failure(payload["origin"].as_str().unwrap()),
        _ => json!({ "ok": null }),
    });
    let now = crate::iso::parse("2026-12-28T02:31:00.000Z").unwrap();
    let rpc = PeerRpc::new(Parts {
        links: PeerLinksDependencies {
            database: database.clone(),
            secrets: Arc::new(ServerSecretStore::in_memory()),
            http_client: Arc::new(Network(world.clone())),
            environment: Arc::new(|| {
                let own = SelfEnvironment {
                    environment_id: "environment-self".to_owned(),
                    label: "Here".to_owned(),
                };
                future::ready(own).boxed()
            }),
            enabled: Arc::new(move || future::ready(*on.lock().unwrap()).boxed()),
            now: Arc::new(move || now),
            sleep: tokio_sleep(),
            explain: explained_by(&node),
        },
        threads: cards.clone(),
        client_of: Arc::new(|session| {
            assert_eq!(session, "session-1");
            future::ready(Some(
                json!({ "label": null, "browser": "Firefox", "os": "Linux" }),
            ))
            .boxed()
        }),
        node,
    });
    Here {
        rpc: Arc::new(rpc),
        world,
        enabled,
        database,
        cards,
    }
}

fn client(scopes: &[&str]) -> SessionClient {
    SessionClient {
        scopes: Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
        id: Some("session-1".to_owned()),
    }
}

impl Here {
    /// What was changed around the server between the recorded cases.
    fn prepare(&self, name: &str) {
        let expire = |at: &str| {
            self.database
                .lock()
                .unwrap()
                .execute("UPDATE peer_environment_links SET expires_at = ?1", [at])
                .unwrap();
        };
        match name {
            "list.offThere" => *self.world.peer.lock().unwrap() = "off",
            "link.readOnly" => *self.world.peer.lock().unwrap() = "",
            "list.expired" => expire("2026-12-01T00:00:00.000Z"),
            "list.disabled" => {
                expire("2027-01-20T00:00:00.000Z");
                *self.enabled.lock().unwrap() = false;
            }
            "list.down" => {
                *self.enabled.lock().unwrap() = true;
                *self.world.peer.lock().unwrap() = "down";
            }
            _ => {}
        }
        if let Some((_, mode)) = name
            .strip_prefix("box.")
            .and_then(|rest| rest.split_once('.'))
        {
            let mode = match mode {
                "lastError" => "item.500",
                "oldLimits" => "old",
                mode => mode,
            };
            mode.clone_into(&mut self.world.box_mode.lock().unwrap());
        }
    }

    async fn ask(&self, tag: &str, payload: &Value) -> Result<Value, Failure> {
        let client = client(&SCOPES);
        if tag == SUBSCRIBE_THREAD {
            let mut items = subscribe_client(Ok(self.rpc.clone()), payload, &client);
            return items
                .next()
                .await
                .unwrap()
                .map(|chunks| json!({ "chunks": chunks }));
        }
        answer_client(Ok(self.rpc.clone()), tag, payload, &client).await
    }
}

/// Times of the recording itself; the ones a case set are compared.
fn masked(value: Value) -> Value {
    let recorded = |text: &str| {
        ["2026-12-28T02:", "2027-01-27T02:"]
            .iter()
            .any(|hour| text.starts_with(hour))
    };
    match value {
        Value::String(text) if recorded(&text) => json!("<time>"),
        Value::Array(items) => items.into_iter().map(masked).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, masked(value)))
                .collect(),
        ),
        value => value,
    }
}

fn deferred(failure: &Failure) -> bool {
    matches!(failure, Failure::Die(defect) if defect["_tag"] == "OrtresdDefer")
}

#[tokio::test(start_paused = true)]
async fn answers_every_recorded_request_as_node_did() {
    let here = here();
    let mut compared = 0;
    for line in NODE.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["name"].as_str().unwrap();
        let tag = case["method"].as_str().unwrap();
        here.prepare(name);
        *here.world.exit.lock().unwrap() = case["exit"].clone();
        assert!(is_valid_input(tag, &case["payload"]), "{name}");
        let answer = here.ask(tag, &case["payload"]).await;
        // Only Node words what a thread answer in another shape lacks.
        if [
            "box.threadItem.item.empty",
            "box.threadHistoryPage.history.empty",
        ]
        .contains(&name)
        {
            assert!(deferred(&answer.unwrap_err()), "{name}");
            continue;
        }
        let ours = match answer {
            Ok(value) => json!({ "ok": value }),
            Err(Failure::Fail(error)) => json!({
                "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
            }),
            Err(Failure::Die(defect)) => panic!("{name}: {defect}"),
        };
        let mut node = case["exit"].clone();
        // Nothing, as JSON has no `undefined`.
        if node == json!({}) {
            node = json!({ "ok": null });
        }
        assert_eq!(masked(ours), masked(node), "{name}");
        compared += 1;
    }
    assert_eq!(compared, 108);

    let cards = here.cards.0.lock().unwrap();
    let statuses: Vec<&str> = cards
        .iter()
        .map(|card| card["linkStatus"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        ["declined", "failed", "linked", "failed", "failed", "linked"]
    );
    let pairings = here.world.pairings.lock().unwrap();
    assert_eq!(
        pairings[..2],
        [
            json!({ "scopes": SCOPES, "clientLabel": "Firefox on Linux" }),
            json!({
                "scopes": [], "clientLabel": "Firefox on Linux", "link": { "access": "read-only" },
            }),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_picked_machine_is_linked_only_where_it_answers() {
    let here = here();
    let link = |urls: [&str; 2]| {
        json!({
            "url": urls[0], "alternateUrls": [urls[1]], "pairingCode": "code", "access": "auto",
            "expectedEnvironmentId": "environment-box", "expectedLabel": "My box",
        })
    };
    let linked = here
        .ask(
            LINK,
            &link(["https://other.example", "https://box.example/x"]),
        )
        .await
        .unwrap();
    assert_eq!(linked["environmentId"], "environment-box");
    assert_eq!(linked["urls"], json!(["https://box.example"]));

    let refused = here
        .ask(
            LINK,
            &link(["https://other.example", "http://plain.example"]),
        )
        .await;
    let Err(Failure::Fail(error)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(
        error,
        json!({
            "_tag": "PeerLinkError",
            "reason": "unreachable",
            "message": "This environment could not reach My box: https://other.example answered as another environment, Peer. http://plain.example is plain http, which would send the link's credentials unencrypted. Use its https address, or its Tailscale address.",
            "answeredAs": "Peer",
        })
    );
}

#[tokio::test(start_paused = true)]
async fn node_reaches_the_same_links() {
    let here = here();
    let link = json!({ "url": "https://box.example", "pairingCode": "code", "access": "auto" });
    let link = here.rpc.answer_node("peerLinks.link", &link).await.unwrap();
    let id = json!({ "environmentId": "environment-box" });
    let resolved = here
        .rpc
        .answer_node("peerLinks.resolve", &id)
        .await
        .unwrap();
    assert_eq!(resolved["link"], link);
    assert_eq!(resolved["token"], "fixture");
    assert_eq!(resolved["capabilities"]["linkFence"], true);

    let failed = json!({ "environmentId": "environment-box", "error": "Box is busy." });
    let expiry = json!({
        "environmentId": "environment-box", "expiresAt": "2031-01-01T00:00:00.000Z",
    });
    for (method, payload) in [
        ("peerLinks.recordOutcome", &failed),
        ("peerLinks.recordExpiry", &expiry),
    ] {
        let recorded = here.rpc.answer_node(method, payload).await;
        assert_eq!(recorded.unwrap(), Value::Null);
    }
    let listed = here.ask(LIST, &json!({})).await.unwrap();
    assert_eq!(listed["links"][0]["lastError"], "Box is busy.");
    assert_eq!(listed["links"][0]["expiresAt"], expiry["expiresAt"]);

    let asked = json!({
        "asker": {
            "threadId": "thread:laptop", "providerInstanceId": "codex",
            "requestNamespace": "session",
        },
        "input": { "environmentId": "environment-box" },
    });
    let asked = here.rpc.answer_node("peerLinks.request", &asked).await;
    assert_eq!(
        asked.unwrap(),
        json!({
            "status": "linked", "environmentId": "environment-box", "label": "Box",
            "access": "auto",
        })
    );
}

fn valid(tag: &str) -> Value {
    match tag {
        LIST => json!({}),
        LINK => json!({
            "url": "https://box.example", "pairingCode": "code", "access": "full-access",
        }),
        ANSWER_REQUEST => json!({
            "threadId": "thread:laptop", "turnItemId": "turn-item:1",
            "answer": { "type": "decline" },
        }),
        _ => json!({
            "environmentId": "environment-box", "threadId": "thread:box", "cursor": "c",
            "itemId": "item:box", "access": "full-access",
        }),
    }
}

#[test]
fn leaves_input_the_schema_rejects_or_rewrites_to_node() {
    let with = |tag: &str, key: &str, value: Value| {
        let mut payload = valid(tag);
        payload[key] = value;
        payload
    };
    for tag in UNARY.into_iter().chain([SUBSCRIBE_THREAD]) {
        assert!(is_valid_input(tag, &valid(tag)), "{tag}");
        assert!(!is_valid_input(tag, &json!(null)), "{tag}");
        if tag != LIST {
            assert!(!is_valid_input(tag, &json!({})), "{tag}");
        }
    }
    for (tag, key, value) in [
        (LINK, "url", json!(" https://box.example")),
        (LINK, "pairingCode", json!("")),
        (LINK, "access", json!("everything")),
        (LINK, "alternateUrls", json!([""])),
        (LINK, "alternateUrls", json!(null)),
        (LINK, "expectedLabel", json!(null)),
        (UNLINK, "environmentId", json!(7)),
        (PAIR_CLIENT, "environmentId", json!("environment-box ")),
        (PAIR_LINK, "access", json!(null)),
        (THREAD_ITEM, "itemId", json!("")),
        (THREAD_ITEM, "revision", json!(1)),
        (THREAD_HISTORY_PAGE, "cursor", json!("  ")),
        (SUBSCRIBE_THREAD, "threadId", json!("")),
        (ANSWER_REQUEST, "turnItemId", json!("")),
        (ANSWER_REQUEST, "answer", json!({ "type": "later" })),
        (ANSWER_REQUEST, "answer", json!({ "type": "use-existing" })),
        (
            ANSWER_REQUEST,
            "answer",
            json!({ "type": "link", "urls": [], "access": "auto", "pairingCode": "code" }),
        ),
    ] {
        assert!(!is_valid_input(tag, &with(tag, key, value)), "{tag} {key}");
    }
}

#[tokio::test]
async fn needs_the_scopes_node_asks_for() {
    let missing = |failure: Failure| match failure {
        Failure::Fail(error) => {
            assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
            error["requiredPermission"].as_str().unwrap().to_owned()
        }
        Failure::Die(defect) => panic!("{defect}"),
    };
    let cases: [(&str, &[&str], &str); 10] = [
        (LIST, &["orchestration:read"], "access:read"),
        (LINK, &["access:read"], "access:write"),
        (UNLINK, &["access:read"], "access:write"),
        (ANSWER_REQUEST, &["orchestration:operate"], "access:write"),
        (THREAD_ITEM, &["access:read"], "orchestration:read"),
        (THREAD_HISTORY_PAGE, &["access:read"], "orchestration:read"),
        (PAIR_CLIENT, &["access:read"], "access:write"),
        (PAIR_LINK, &["orchestration:read"], "access:write"),
        (PAIR_LINK, &["access:write"], "orchestration:read"),
        (
            PAIR_LINK,
            &[
                "access:write",
                "orchestration:read",
                "orchestration:operate",
            ],
            "settings:write",
        ),
    ];
    for (tag, scopes, scope) in cases {
        let refused = answer_client(Err(gate()), tag, &valid(tag), &client(scopes)).await;
        assert_eq!(missing(refused.unwrap_err()), scope, "{tag}");
    }
    let scopes = client(&["access:write"]);
    let mut items = subscribe_client(Err(gate()), &valid(SUBSCRIBE_THREAD), &scopes);
    let refused = items.next().await.unwrap().unwrap_err();
    assert_eq!(missing(refused), "orchestration:read");
}

#[tokio::test]
async fn hands_back_until_node_gave_the_links_over_and_without_a_session() {
    for tag in UNARY {
        let answer = answer_client(owner(), tag, &valid(tag), &client(&SCOPES)).await;
        assert!(deferred(&answer.unwrap_err()), "{tag}");
        assert!(crate::methods::may_hand_back(tag), "{tag}");
    }
    let mut items = subscribe_client(owner(), &valid(SUBSCRIBE_THREAD), &client(&SCOPES));
    assert!(deferred(&items.next().await.unwrap().unwrap_err()));
    assert!(crate::methods::may_hand_back(SUBSCRIBE_THREAD));

    let nameless = SessionClient {
        id: None,
        ..client(&SCOPES)
    };
    let here = here();
    for tag in [PAIR_CLIENT, PAIR_LINK] {
        let answer = answer_client(Ok(here.rpc.clone()), tag, &valid(tag), &nameless).await;
        assert!(deferred(&answer.unwrap_err()), "{tag}");
    }
}
