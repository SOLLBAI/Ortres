#![allow(clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicU64, Ordering};

use futures::StreamExt as _;
use ortres_protocol::Exit;
use ortres_protocol::server::Session;
use pretty_assertions::assert_eq;

use super::*;

const REPORT_CASES: &str =
    include_str!("../../../../fixtures/golden/preview.reportProfiles/cases.json");
const REPORT_ANSWERS: &str =
    include_str!("../../../../fixtures/golden/preview.reportProfiles/node.ndjson");
const NODE_SAVED: &str =
    include_str!("../../../../fixtures/golden/preview.reportProfiles/saved.json");
const CLEAR_CASES: &str =
    include_str!("../../../../fixtures/golden/preview.clearProfile/cases.json");
const CLEAR_ANSWERS: &str =
    include_str!("../../../../fixtures/golden/preview.clearProfile/node.ndjson");

struct Harness {
    dir: tempfile::TempDir,
    store: Arc<ProfileStore>,
    node: Arc<NodeCalls>,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::read(dir.path().join("reported-profiles.json")).await;
        Self {
            dir,
            store,
            node: Arc::default(),
        }
    }

    fn client(&self, scopes: &[&str]) -> Session {
        let scopes = Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect());
        let store = Arc::clone(&self.store);
        let router =
            client_routes_with(Router::new(), &scopes, Arc::clone(&self.node), move || {
                Ok(Arc::clone(&store))
            });
        Session::new(Arc::new(router), Vec::new())
    }

    fn sidecar(&self) -> Session {
        let store = Arc::clone(&self.store);
        let router = node_routes_with(Router::new(), move || Ok(Arc::clone(&store)));
        Session::new(Arc::new(router), Vec::new())
    }

    /// The reported ids and the default.
    fn listed(&self) -> (Vec<String>, String) {
        let reported = self.store.reported().unwrap();
        let ids = reported.profiles.iter().map(|profile| profile.id.clone());
        (ids.collect(), reported.default_profile_id)
    }

    fn saved(&self) -> Value {
        let saved = std::fs::read(self.dir.path().join("reported-profiles.json")).unwrap();
        serde_json::from_slice(&saved).unwrap()
    }
}

async fn ask(session: &mut Session, tag: &str, payload: &Value) -> Value {
    static NEXT_ID: AtomicU64 = AtomicU64::new(100);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed).to_string();
    let mut at_once = session.handle_value(&json!({
        "_tag": "Request", "id": id, "tag": tag, "payload": payload, "headers": [],
    }));
    let reply = match at_once.pop() {
        Some(reply) => reply,
        None => session.next().await,
    };
    reply.encode()["exit"].clone()
}

async fn succeed(session: &mut Session, tag: &str, payload: Value) -> Value {
    let exit = ask(session, tag, &payload).await;
    assert_eq!(exit["_tag"], "Success", "{tag}: {exit}");
    exit["value"].clone()
}

fn report_of(id: &str) -> Value {
    json!({
        "profiles": [{ "id": id, "name": id, "kind": "persistent" }],
        "defaultProfileId": id,
    })
}

fn cases(cases: &str, answers: &str) -> Vec<(Value, Value)> {
    let cases: Vec<Value> = serde_json::from_str(cases).unwrap();
    let answers: Vec<Value> = answers
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), answers.len());
    cases.into_iter().zip(answers).collect()
}

/// Node refuses exactly the inputs ortresd does not take.
#[tokio::test]
async fn reports_every_recorded_case_like_node() {
    let harness = Harness::new().await;
    let mut session = harness.client(&[SCOPE]);
    for (case, recorded) in cases(REPORT_CASES, REPORT_ANSWERS) {
        let (name, payload) = (&case["name"], &case["payload"]);
        assert_eq!(name, &recorded["name"]);
        let taken = is_valid_input(REPORT, payload);
        assert_eq!(taken, recorded["exit"]["_tag"] == "Success", "{name}");
        if taken {
            let exit = ask(&mut session, REPORT, payload).await;
            assert_eq!(exit, recorded["exit"], "{name}");
        }
    }
    let node: Value = serde_json::from_str(NODE_SAVED).unwrap();
    assert_eq!(harness.saved(), node);
}

#[tokio::test]
async fn clears_every_recorded_case_like_node() {
    let harness = Harness::new().await;
    let mut requests = harness.node.subscribe();
    let mut session = harness.client(&[SCOPE]);
    for (case, recorded) in cases(CLEAR_CASES, CLEAR_ANSWERS) {
        let (name, payload) = (&case["name"], &case["payload"]);
        assert_eq!(name, &recorded["name"]);
        let taken = is_valid_input(CLEAR, payload);
        assert_eq!(taken, recorded["exit"]["_tag"] == "Success", "{name}");
        if !taken {
            continue;
        }
        let (exit, ()) = tokio::join!(ask(&mut session, CLEAR, payload), async {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            assert_eq!(request["tag"], CLEAR_IN_NODE);
            assert_eq!(request["payload"], *payload);
            let id = request["id"].as_u64().unwrap();
            harness.node.answer(id, Exit::Success(json!({})));
        });
        assert_eq!(exit, recorded["exit"], "{name}");
    }
}

#[tokio::test]
async fn passes_on_why_node_could_not_clear_a_profile() {
    let harness = Harness::new().await;
    let mut requests = harness.node.subscribe();
    let mut session = harness.client(&[SCOPE]);
    let error = json!({
        "_tag": "PreviewClearProfileError", "profileId": "work", "cause": "busy",
    });
    let payload = json!({ "profileId": "work" });
    let (exit, ()) = tokio::join!(ask(&mut session, CLEAR, &payload), async {
        let request = requests.next().await.unwrap().unwrap().remove(0);
        let id = request["id"].as_u64().unwrap();
        harness
            .node
            .answer(id, Exit::Success(json!({ "error": error })));
    });
    assert_eq!(exit["_tag"], "Failure", "{exit}");
    assert_eq!(exit["cause"][0]["error"], error, "{exit}");
}

#[tokio::test]
async fn keeps_each_clients_report_until_it_disconnects() {
    let harness = Harness::new().await;
    let mut reporting = harness.client(&[SCOPE]);
    let mut other = harness.client(&[SCOPE]);
    let mut sidecar = harness.sidecar();
    succeed(&mut reporting, REPORT, report_of("a")).await;
    succeed(&mut other, REPORT, report_of("b")).await;
    let mut of_node = report_of("c");
    of_node["client"] = json!(0);
    succeed(&mut sidecar, NODE_REPORT, of_node).await;
    assert_eq!(
        harness.listed(),
        (
            ["default", "incognito", "a", "b", "c"]
                .map(str::to_owned)
                .to_vec(),
            "c".to_owned()
        )
    );

    // Clearing a profile's data leaves what clients reported.
    let mut requests = harness.node.subscribe();
    let clear = json!({ "profileId": "a" });
    let (_, ()) = tokio::join!(ask(&mut other, CLEAR, &clear), async {
        let request = requests.next().await.unwrap().unwrap().remove(0);
        let id = request["id"].as_u64().unwrap();
        harness.node.answer(id, Exit::Success(json!({})));
    });
    let read = succeed(&mut sidecar, NODE_PROFILES, json!({})).await;
    assert_eq!(read["reported"]["profiles"][2]["id"], "a", "{read}");

    drop(reporting);
    assert_eq!(harness.listed().0, ["default", "incognito", "b", "c"]);
    succeed(&mut sidecar, NODE_WITHDRAW, json!({ "client": 0 })).await;
    assert_eq!(
        harness.listed(),
        (
            vec!["default".into(), "incognito".into(), "b".into()],
            "b".into()
        )
    );
    // The last catalog outlives the last client, and a restart.
    drop(other);
    assert_eq!(harness.listed().1, "b");
    let restarted = ProfileStore::read(harness.dir.path().join("reported-profiles.json")).await;
    assert_eq!(restarted.reported().unwrap().default_profile_id, "c");
}

#[tokio::test]
async fn withdraws_nodes_clients_when_its_socket_ends() {
    let harness = Harness::new().await;
    let mut reporting = harness.client(&[SCOPE]);
    let mut sidecar = harness.sidecar();
    let mut of_node = report_of("node");
    of_node["client"] = json!(7);
    of_node["recordingFrameRate"] = json!(60);
    succeed(&mut sidecar, NODE_REPORT, of_node).await;
    succeed(&mut reporting, REPORT, report_of("a")).await;
    drop(sidecar);
    assert_eq!(harness.listed().0, ["default", "incognito", "a"]);
    assert_eq!(harness.store.recording_frame_rate(), 60);
}

#[tokio::test]
async fn has_nothing_to_tell_before_a_report() {
    let harness = Harness::new().await;
    let read = succeed(&mut harness.sidecar(), NODE_PROFILES, json!({})).await;
    assert_eq!(read, json!({ "reported": null, "recordingFrameRate": 30 }));
}

#[tokio::test]
async fn refuses_a_session_that_may_not_operate_the_preview() {
    let harness = Harness::new().await;
    let mut session = harness.client(&["orchestration:read"]);
    for (tag, payload) in [
        (REPORT, report_of("a")),
        (CLEAR, json!({ "profileId": "a" })),
    ] {
        let exit = ask(&mut session, tag, &payload).await;
        assert_eq!(exit["_tag"], "Failure", "{exit}");
        assert_eq!(
            exit["cause"][0]["error"]["_tag"],
            "EnvironmentAuthorizationError"
        );
    }
    assert_eq!(harness.store.reported(), None);
}
