#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::Path;

use ortres_protocol::{Exit, Session};
use pretty_assertions::assert_eq;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::*;
use crate::acp_registry_host::tests::test_process_host;
use crate::methods::{is_local, may_hand_back};

const PROFILES: [&str; 3] = ["signin", "refuses", "bare"];
const WITHIN: Duration = Duration::from_secs(60);

fn golden(name: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/provider.auth");
    std::fs::read_to_string(folder.join(name)).unwrap()
}

/// `process.execPath`.
fn node_program() -> Option<String> {
    let output = std::process::Command::new("node")
        .args(["-p", "process.execPath"])
        .output();
    let path = String::from_utf8(output.ok()?.stdout).ok()?;
    Some(path.trim().to_owned()).filter(|path| !path.is_empty())
}

fn client(scopes: &[&str], id: Option<&str>) -> SessionClient {
    SessionClient {
        scopes: Arc::new(scopes.iter().map(|&scope| scope.to_owned()).collect()),
        id: id.map(str::to_owned),
    }
}

pub(super) fn request(tag: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] })
}

pub(super) fn handed_back() -> Value {
    let Failure::Die(defect) = hand_back_because(HandBack::Unsupported) else {
        panic!("a hand-back dies");
    };
    Exit::die(defect).encode()
}

pub(super) async fn until(what: &str, holds: impl Fn() -> bool) {
    let waiting = async {
        while !holds() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(
        tokio::time::timeout(WITHIN, waiting).await.is_ok(),
        "waited too long for {what}"
    );
}

/// What Node was asked on one registration, and what it still holds for it.
#[derive(Default)]
pub(super) struct Asks {
    seen: Vec<String>,
    /// Every ask as it was sent.
    pub(super) sent: String,
    held: BTreeMap<u64, String>,
    /// Answered with an error of this detail.
    pub(super) refused: HashMap<String, String>,
}

pub(super) type SharedAsks = Arc<Mutex<Asks>>;

pub(super) fn holds(asks: &SharedAsks, tag: &str) -> bool {
    lock(asks).held.values().any(|held| held == tag)
}

/// The asks about sessions, which must come in this order.
pub(super) fn session_asks(asks: &SharedAsks) -> Vec<String> {
    let seen = std::mem::take(&mut lock(asks).seen);
    let of_sessions = ["Begin", "StopSessions", "Changed", "Release Begin"];
    seen.into_iter()
        .filter(|tag| of_sessions.contains(&tag.as_str()))
        .collect()
}

pub(super) struct World {
    folder: tempfile::TempDir,
    node_program: String,
    pub(super) sign_ins: SignIns,
    node: Arc<NodeCalls>,
    node_asked: Arc<Mutex<Vec<String>>>,
}

impl World {
    pub(super) fn new(node_program: &str) -> Self {
        let world = Self {
            folder: tempfile::tempdir().unwrap(),
            node_program: node_program.to_owned(),
            sign_ins: SignIns::new(test_process_host),
            node: Arc::new(NodeCalls::default()),
            node_asked: Arc::default(),
        };
        world.serve_calls();
        world
    }

    fn serve_calls(&self) {
        let mut requests = self.node.subscribe();
        let (calls, asked) = (Arc::downgrade(&self.node), self.node_asked.clone());
        tokio::spawn(async move {
            while let Some(Ok(batch)) = requests.next().await {
                let Some(calls) = calls.upgrade() else { return };
                for request in batch {
                    let tag = request["tag"].as_str().unwrap();
                    let answer = match tag {
                        INSTANCE => json!({
                            "canLogout": request["payload"]["instanceId"] != "bare",
                        }),
                        _ => Value::Null,
                    };
                    lock(&asked).push(tag.to_owned());
                    calls.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
                }
            }
        });
    }

    fn spawn_of(&self, instance_id: &str) -> Value {
        let agent = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/golden/provider.auth/agent.cjs");
        let state = self.folder.path().join(format!("agent-{instance_id}"));
        std::fs::create_dir_all(&state).unwrap();
        let environment: HashMap<String, String> = std::env::vars().collect();
        json!({
            "command": self.node_program,
            "args": [agent, instance_id, state],
            "cwd": self.folder.path(),
            "env": environment,
            "shell": false,
        })
    }

    fn register(&self, registration_id: &str, instance_id: &str) -> (SharedAsks, JoinHandle<()>) {
        let environment: HashMap<String, String> = std::env::vars().collect();
        let stream = self.sign_ins.register(json!({
            "registrationId": registration_id,
            "instanceId": instance_id,
            "settings": { "source": "local", "commandPath": self.node_program },
            "cwd": self.folder.path(),
            "environment": environment,
        }));
        self.serve(registration_id, stream, self.spawn_of(instance_id))
    }

    /// Node's side of OrtresdProviderAuth.ts for one instance, until the task is aborted.
    pub(super) fn serve(
        &self,
        registration_id: &str,
        mut stream: ChunkStream,
        spawn: Value,
    ) -> (SharedAsks, JoinHandle<()>) {
        let asks = SharedAsks::default();
        let (sign_ins, shared) = (self.sign_ins.clone(), asks.clone());
        let registration_id = registration_id.to_owned();
        let node = tokio::spawn(async move {
            while let Some(Ok(batch)) = stream.next().await {
                for ask in batch {
                    lock(&shared).sent.push_str(&ask.to_string());
                    let tag = ask["_tag"].as_str().unwrap();
                    if tag == "Registered" {
                        continue;
                    }
                    let id = ask["id"].as_u64().unwrap();
                    let mut answer = json!({ "registrationId": registration_id, "id": id });
                    {
                        let mut asks = lock(&shared);
                        if tag == "Release" {
                            if let Some(held) = asks.held.remove(&id) {
                                asks.seen.push(format!("Release {held}"));
                            }
                            continue;
                        }
                        asks.seen.push(tag.to_owned());
                        asks.held.insert(id, tag.to_owned());
                        if let Some(detail) = asks.refused.get(tag) {
                            answer["error"] = json!({ "detail": detail });
                        }
                    }
                    answer["value"] = match tag {
                        "Inspect" => json!({
                            "status": "ready",
                            "agentId": instance_id_of(&spawn),
                            "version": null,
                            "distribution": "local",
                        }),
                        "Agent" => json!({ "distribution": "local", "spawn": spawn }),
                        "Probe" => json!(true),
                        _ => Value::Null,
                    };
                    sign_ins.answer_node(ANSWER, answer).await.unwrap();
                }
            }
        });
        (asks, node)
    }

    async fn exit_for(&self, client: &SessionClient, tag: &str, payload: &Value) -> Value {
        let router = self.sign_ins.routes(Router::new(), client, &self.node);
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&request(tag, payload));
        let answer = tokio::time::timeout(WITHIN, session.next()).await;
        answer.expect(tag).encode()["exit"].take()
    }

    pub(super) async fn exit(&self, tag: &str, payload: &Value) -> Value {
        self.exit_for(&client(&[SCOPE], Some("session-1")), tag, payload)
            .await
    }

    /// The newest state the client sees.
    pub(super) fn watch(&self, instance_id: &str) -> watch::Receiver<Value> {
        let client = client(&[SCOPE], Some("session-1"));
        let payload = json!({ "instanceId": instance_id });
        let mut states = self.sign_ins.subscribe_client(&payload, &client);
        let (latest, seen) = watch::channel(Value::Null);
        tokio::spawn(async move {
            while let Some(Ok(mut values)) = states.next().await {
                latest.send_replace(values.pop().unwrap());
            }
        });
        seen
    }

    async fn start(&self, instance_id: &str, method_id: &str) -> String {
        let payload = json!({ "instanceId": instance_id, "methodId": method_id });
        let exit = self.exit(START, &payload).await;
        exit["value"]["flowId"].as_str().unwrap().to_owned()
    }
}

fn instance_id_of(spawn: &Value) -> Value {
    spawn["args"][1].clone()
}

fn in_phase(state: &watch::Receiver<Value>, phase: &str) -> bool {
    state.borrow()["phase"] == phase
}

/// What differs from run to run, as record.mjs replaces it.
fn normalized(value: &Value, flow_id: &str) -> Value {
    match value {
        Value::Object(fields) => {
            let is_terminal = fields.get("type") == Some(&json!("terminal"));
            let has_output = is_terminal && fields.contains_key("output");
            let field = |(name, value): (&String, &Value)| {
                let value = match name.as_str() {
                    "expiresAt" if !value.is_null() => json!("<expires>"),
                    "output" if has_output => json!("<output>"),
                    "outputOffset" if has_output => json!(0),
                    _ => normalized(value, flow_id),
                };
                (name.clone(), value)
            };
            Value::Object(fields.iter().map(field).collect())
        }
        Value::Array(values) => {
            let values = values.iter().map(|value| normalized(value, flow_id));
            Value::Array(values.collect())
        }
        Value::String(text) if !flow_id.is_empty() => json!(text.replace(flow_id, "<flow>")),
        other => other.clone(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_every_recorded_case_like_node() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let world = World::new(&node);
    let mut states = HashMap::new();
    for profile in PROFILES {
        world.register(profile, profile);
        let state = world.watch(profile);
        let has_methods = || state.borrow()["methods"].is_array();
        until(&format!("the methods of {profile}"), has_methods).await;
        states.insert(profile, state);
    }
    let cases: Vec<Value> = serde_json::from_str(&golden("cases.json")).unwrap();
    let recorded: Vec<Value> = golden("node.ndjson")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), recorded.len());
    let (mut flow_id, mut handed) = (String::new(), 0);
    for (case, recorded) in cases.iter().zip(&recorded) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(recorded["name"], name);
        let payload = case["payload"].to_string().replace("<flow>", &flow_id);
        let payload: Value = serde_json::from_str(&payload).unwrap();
        let exit = world.exit(case["method"].as_str().unwrap(), &payload).await;
        let instance_id = payload["instanceId"].as_str().unwrap();
        let Some(state) = states.get(instance_id) else {
            assert_eq!(exit, handed_back(), "{name}");
            handed += 1;
            continue;
        };
        if let Some(started) = exit["value"]["flowId"].as_str() {
            started.clone_into(&mut flow_id);
        }
        let answered = normalized(&exit, &flow_id);
        // The answer to a response holds the state of that moment, and the agent, which has the
        // response by then, may have gone on. What it settles on is compared below.
        let has_gone_on = case["method"] == RESPOND
            && answered["_tag"] == "Success"
            && answered["value"]["phase"] != recorded["exit"]["value"]["phase"];
        if has_gone_on {
            assert_eq!(answered["value"]["flowId"], "<flow>", "{name}");
            assert!(case["until"].is_string(), "{name}");
        } else {
            assert_eq!(answered, recorded["exit"], "{name}");
        }
        let Some(phase) = case["until"].as_str() else {
            continue;
        };
        let settled = || {
            let state = state.borrow();
            let has = |wanted: &Value, text: &Value| {
                wanted
                    .as_str()
                    .is_none_or(|wanted| text.as_str().is_some_and(|text| text.contains(wanted)))
            };
            state["phase"] == phase
                && has(&case["message"], &state["message"])
                && has(&case["output"], &state["interaction"]["output"])
        };
        until(&format!("{name}: {phase}"), settled).await;
        let state = normalized(&state.borrow(), &flow_id);
        assert_eq!(state, recorded["state"], "{name}");
    }
    // The instances Node signs in, and those it does not have.
    assert_eq!(handed, 4);
    let asked = std::mem::take(&mut *lock(&world.node_asked));
    assert_eq!(asked, [INSTANCE, REFRESH_INSTANCE, INSTANCE, INSTANCE]);
    world.sign_ins.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn node_admits_no_session_from_the_start_of_a_change_to_its_end() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let world = World::new(&node);
    let (asks, _) = world.register("one", "signin");
    let state = world.watch("signin");

    let flow_id = world.start("signin", "browser").await;
    until("the page", || in_phase(&state, "waiting")).await;
    assert!(holds(&asks, "Begin"));
    assert_eq!(session_asks(&asks), ["Begin", "StopSessions"]);
    let cancel = json!({ "instanceId": "signin", "flowId": flow_id });
    world.exit(CANCEL, &cancel).await;
    until("the gate to open", || !holds(&asks, "Begin")).await;
    assert_eq!(session_asks(&asks), ["Release Begin"]);

    let flow_id = world.start("signin", "browser").await;
    until("the page", || in_phase(&state, "waiting")).await;
    let accept = json!({
        "instanceId": "signin",
        "flowId": flow_id,
        "interactionId": "page-1",
        "response": { "type": "browser", "action": "accept" },
    });
    world.exit(RESPOND, &accept).await;
    until("the end", || in_phase(&state, "succeeded")).await;
    until("the gate to open", || !holds(&asks, "Begin")).await;
    let signed_in = ["Begin", "StopSessions", "Changed", "Release Begin"];
    assert_eq!(session_asks(&asks), signed_in);

    world.exit(LOGOUT, &json!({ "instanceId": "signin" })).await;
    until("the gate to open", || !holds(&asks, "Begin")).await;
    assert_eq!(session_asks(&asks), signed_in);
    world.sign_ins.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_nothing_when_node_refuses() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let world = World::new(&node);
    let (asks, _) = world.register("one", "signin");
    let state = world.watch("signin");
    until("the methods", || state.borrow()["methods"].is_array()).await;
    lock(&asks)
        .refused
        .insert("Begin".to_owned(), "Another account changes.".to_owned());
    for (tag, operation) in [(START, "start"), (LOGOUT, "logout")] {
        let exit = world.exit(tag, &json!({ "instanceId": "signin" })).await;
        let error = &exit["cause"][0]["error"];
        assert_eq!(error["_tag"], "ProviderSetupError");
        assert_eq!(error["operation"], operation);
        assert_eq!(error["detail"], "Another account changes.");
        until("the gate to open", || !holds(&asks, "Begin")).await;
        assert_eq!(session_asks(&asks), ["Begin", "Release Begin"], "{tag}");
        assert_eq!(state.borrow()["phase"], "idle");
    }

    // Sessions that do not stop end the sign-in before its agent is asked.
    lock(&asks).refused = HashMap::from([(
        "StopSessions".to_owned(),
        "Could not stop all sessions.".to_owned(),
    )]);
    world.start("signin", "browser").await;
    until("the end", || in_phase(&state, "failed")).await;
    assert_eq!(state.borrow()["message"], "Could not stop all sessions.");
    until("the gate to open", || !holds(&asks, "Begin")).await;
    assert_eq!(
        session_asks(&asks),
        ["Begin", "StopSessions", "Release Begin"]
    );
    world.sign_ins.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_ends_with_its_registration_and_moves_to_the_next() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let world = World::new(&node);
    let (_, first) = world.register("one", "signin");
    let state = world.watch("signin");
    world.start("signin", "browser").await;
    until("the page", || in_phase(&state, "waiting")).await;

    // Node makes the instance again before it drops the old one.
    let (asks, second) = world.register("two", "signin");
    until("the new sign-in", || in_phase(&state, "idle")).await;
    first.abort();
    let ended = || {
        let table = lock(&world.sign_ins.instances.table);
        table.registrations.len() == 1 && table.ending.is_empty()
    };
    until("the end of the first", ended).await;
    world.start("signin", "browser").await;
    until("the page", || in_phase(&state, "waiting")).await;
    assert!(holds(&asks, "Begin"));

    second.abort();
    let ended = || {
        let table = lock(&world.sign_ins.instances.table);
        table.registrations.is_empty() && table.ending.is_empty()
    };
    until("the end of the second", ended).await;
    let exit = world.exit(START, &json!({ "instanceId": "signin" })).await;
    assert_eq!(exit, handed_back());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_taken_back_turn_stops_the_search_for_methods() {
    let (requests, mut asked) = mpsc::unbounded_channel();
    let link = Link::new(requests);
    let startups = NodeStartups {
        link: Arc::clone(&link),
        instance_id: "signin".to_owned(),
    };
    let probe = startups.background_probe("agent", std::future::pending().boxed());
    let probe = tokio::spawn(probe);
    let ask = asked.recv().await.unwrap();
    assert_eq!(ask, json!({ "_tag": "Probe", "id": 1 }));
    link.answer(1, Ok(json!(true)));
    link.answer(1, Ok(json!(false)));
    let found = tokio::time::timeout(WITHIN, probe).await.unwrap().unwrap();
    assert!(found.unwrap().is_none());
    let release = asked.recv().await.unwrap();
    assert_eq!(release, json!({ "_tag": "Release", "id": 1 }));

    // Nobody answers once the registration is over.
    let waiting = tokio::spawn(startups.foreground("agent", ready(Ok(())).boxed()));
    asked.recv().await.unwrap();
    link.close();
    let refused = tokio::time::timeout(WITHIN, waiting).await.unwrap();
    assert_eq!(refused.unwrap().unwrap_err().operation, "start");
}

#[tokio::test(flavor = "multi_thread")]
async fn node_passes_on_the_session_that_asks() {
    let Some(node) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let world = World::new(&node);
    world.register("one", "signin");
    let internal = Arc::new(world.sign_ins.internal_routes(Router::new()));
    let ask = async |tag: &str, payload: Value| {
        let mut session = Session::new(internal.clone(), Vec::new());
        session.handle_value(&request(tag, &payload));
        let answer = tokio::time::timeout(WITHIN, session.next()).await;
        answer.expect(tag).encode()
    };
    let instance = json!({ "instanceId": "signin" });
    let started = ask(
        "internal.providerAuth.start",
        json!({ "ownerSessionId": "session-2", "input": instance }),
    )
    .await;
    let flow_id = started["exit"]["value"]["flowId"].clone();
    assert!(flow_id.is_string(), "{started}");

    // Only its owner sees and ends it.
    let watched = |owner: &str| json!({ "registrationId": "one", "ownerSessionId": owner });
    let own = ask(WATCH, watched("session-2")).await;
    assert_eq!(own["values"][0]["flowId"], flow_id);
    let other = ask(WATCH, watched("session-1")).await;
    assert_eq!(other["values"][0]["flowId"], Value::Null);
    let cancel = json!({ "instanceId": "signin", "flowId": flow_id });
    let refused = world.exit(CANCEL, &cancel).await;
    assert_eq!(
        refused["cause"][0]["error"]["detail"],
        "This sign-in is no longer active in this client."
    );
    let cancelled = ask(
        "internal.providerAuth.cancel",
        json!({ "ownerSessionId": "session-2", "input": cancel }),
    )
    .await;
    assert_eq!(cancelled["exit"]["value"]["phase"], "cancelled");

    // As after a change of another instance with the same credentials.
    ask(INVALIDATE, json!({ "registrationId": "one" })).await;
    let state = ask(WATCH, watched("session-1")).await;
    assert_eq!(
        state["values"][0]["message"],
        "This provider's shared sign-in changed."
    );
    world.sign_ins.close().await;
}

fn valid_requests() -> Vec<(&'static str, Value)> {
    let of_flow = json!({ "instanceId": "signin", "flowId": "f" });
    let mut respond = of_flow.clone();
    respond["interactionId"] = json!("i");
    respond["response"] = json!({ "type": "browser", "action": "accept" });
    let mut complete = of_flow.clone();
    complete["callbackUrl"] = json!("http://localhost/callback");
    let transferred = json!({
        "registration": { "clientId": "oaiapp_test" },
        "credentials": {
            "clientId": "oaiapp_test",
            "accessToken": "access",
            "refreshToken": "refresh",
            "expiresAt": 1,
            "earliestRefreshAt": null,
            "scopes": [],
            "subject": "user-test",
            "email": null,
            "idToken": "identity",
            "issuer": "https://identity.test",
        },
    });
    vec![
        (START, json!({ "instanceId": "signin" })),
        (RESPOND, respond),
        (COMPLETE, complete),
        (CANCEL, of_flow),
        (
            REMOVE_METHOD,
            json!({ "instanceId": "signin", "methodId": "m" }),
        ),
        (LOGOUT, json!({ "instanceId": "signin" })),
        (
            IMPORT_PROFILE,
            json!({ "instanceId": "signin", "profile": transferred }),
        ),
        (SUBSCRIBE, json!({ "instanceId": "signin" })),
        (LOGOUT_ACP_REGISTRY, json!({ "instanceId": "signin" })),
    ]
}

#[tokio::test]
async fn hands_back_what_node_signs_in_and_asks_for_the_scope() {
    let world = World::new("node");
    for (tag, payload) in valid_requests() {
        assert!(may_hand_back(tag), "{tag}");
        assert_eq!(crate::rpc_scopes::required_scope(tag), Some(SCOPE), "{tag}");
        assert_eq!(world.exit(tag, &payload).await, handed_back(), "{tag}");
        let reader = client(&["orchestration:read"], Some("session-1"));
        let exit = world.exit_for(&reader, tag, &payload).await;
        let error = &exit["cause"][0]["error"];
        assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
        assert_eq!(error["requiredPermission"], SCOPE, "{tag}");
    }
    // It needs no agent: the request is refused before one would start.
    world.register("one", "signin");
    for (tag, payload) in valid_requests() {
        let nameless = client(&[SCOPE], None);
        let exit = world.exit_for(&nameless, tag, &payload).await;
        assert_eq!(exit, handed_back(), "{tag}");
    }
    world.sign_ins.close().await;
}

#[test]
fn takes_only_what_node_accepts() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    for (tag, valid) in valid_requests() {
        assert!(is_local(&request(tag, &valid), &session), "{tag}");
        for field in valid.as_object().unwrap().keys() {
            for value in [json!(null), json!(1), json!("")] {
                let mut payload = valid.clone();
                payload[field] = value;
                let taken = is_local(&request(tag, &payload), &session);
                assert!(!taken, "{tag} {payload}");
            }
        }
        for payload in [json!(null), json!([]), json!({})] {
            assert!(!is_local(&request(tag, &payload), &session), "{tag}");
        }
    }
}
