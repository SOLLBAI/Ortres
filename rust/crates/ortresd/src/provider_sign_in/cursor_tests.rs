#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use pretty_assertions::assert_eq;
use tokio::sync::watch;

use super::*;
use crate::acp_registry_host::tests::test_process_host;
use crate::provider_sign_in::{ANSWER, CANCEL, LOGOUT, START};

const WITHIN: Duration = Duration::from_secs(60);
const URL: &str = "https://cursor.com/loginDeepControl?challenge=test-challenge";
const SESSION: &str = "session-1";

/// Node's side of one registration, answered by the test.
struct Node {
    sign_ins: SignIns,
    folder: tempfile::TempDir,
    asks: mpsc::UnboundedReceiver<Value>,
    state: watch::Receiver<Value>,
}

impl Node {
    async fn register(api_key_configured: bool) -> Self {
        let sign_ins = SignIns::new(test_process_host);
        let folder = tempfile::tempdir().unwrap();
        let mut stream = register(
            &sign_ins,
            json!({
                "registrationId": "one",
                "instanceId": "cursor",
                "displayName": "Personal Cursor",
                "enabled": true,
                "apiKeyConfigured": api_key_configured,
                "secretsDirectory": folder.path(),
            }),
        );
        let (sent, mut asks) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(Ok(batch)) = stream.next().await {
                for ask in batch {
                    let _ = sent.send(ask);
                }
            }
        });
        let first = asks.recv().await.unwrap();
        assert_eq!(first["_tag"], "Registered");
        let auth = Arc::clone(&sign_ins.registration("one").unwrap().auth);
        let mut states = auth.subscribe(SESSION);
        let (latest, state) = watch::channel(Value::Null);
        tokio::spawn(async move {
            while let Some(state) = states.next().await {
                latest.send_replace(serde_json::to_value(state).unwrap());
            }
        });
        Self {
            sign_ins,
            folder,
            asks,
            state,
        }
    }

    /// Runs a client's request beside the test, which answers what it asks of Node.
    fn call(&self, tag: &'static str, payload: Value) -> tokio::task::JoinHandle<Value> {
        let sign_ins = self.sign_ins.clone();
        tokio::spawn(async move {
            match SignIns::answer(&sign_ins.service, tag, &payload, SESSION).await {
                Ok(value) => value,
                Err(failure) => json!({ "failed": format!("{failure:?}") }),
            }
        })
    }

    async fn asked(&mut self, tag: &str) -> Value {
        let ask = tokio::time::timeout(WITHIN, self.asks.recv()).await;
        let ask = ask.expect(tag).unwrap();
        assert_eq!(ask["_tag"], tag, "{ask}");
        ask
    }

    async fn answer(&self, ask: &Value, value: Value) {
        let answer = json!({ "registrationId": "one", "id": ask["id"], "value": value });
        self.sign_ins.answer_node(ANSWER, answer).await.unwrap();
    }

    async fn reply(&mut self, tag: &str) {
        let ask = self.asked(tag).await;
        self.answer(&ask, Value::Null).await;
    }

    /// The releases of requests whose order among themselves does not matter.
    async fn released(&mut self, asks: &[&Value]) {
        let mut left: Vec<&Value> = asks.iter().map(|ask| &ask["id"]).collect();
        while !left.is_empty() {
            let release = self.asked("Release").await;
            left.retain(|id| **id != release["id"]);
        }
    }

    async fn phase(&mut self, phase: &str) -> Value {
        let reached = self.state.wait_for(|state| state["phase"] == phase);
        let state = tokio::time::timeout(WITHIN, reached).await;
        state.expect(phase).unwrap().clone()
    }

    fn saved(&self) -> Option<Value> {
        let secrets = ServerSecretStore::open(self.folder.path()).unwrap();
        let store = provider_credential_store::make(&secrets, "cursor", "cursor");
        let bytes = store.get().unwrap()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    /// Up to the SDK's login, with its page open.
    async fn begin(&mut self) -> (Value, Value, String) {
        let started = self.call(START, json!({ "instanceId": "cursor" }));
        let begin = self.asked("Begin").await;
        self.answer(&begin, Value::Null).await;
        let started = started.await.unwrap();
        let flow_id = started["flowId"].as_str().expect("a flow").to_owned();
        self.reply("StopSessions").await;
        self.asked("Release").await;
        let login = self.asked("CursorLogin").await;
        assert_eq!(login["apiKeyName"], "Ortres - Personal Cursor");
        self.answer(&login, json!({ "url": URL })).await;
        let waiting = self.phase("waiting").await;
        assert_eq!(waiting["authorizationUrl"], URL);
        (begin, login, flow_id)
    }
}

fn credentials() -> Value {
    json!({
        "version": 1,
        "backendUrl": "https://api2.cursor.sh",
        "apiKey": "test-only-browser-key",
        "createdAtMs": 100.0,
        "email": "cursor@example.com",
    })
}

#[tokio::test]
async fn saves_the_sign_in_node_gets_and_clears_it_on_logout() {
    let mut node = Node::register(false).await;
    let (begin, login, _) = node.begin().await;
    node.answer(&login, json!({ "credentials": credentials() }))
        .await;
    // The request for the login ends as soon as its key is here.
    node.released(&[&login]).await;
    let changed = node.asked("Changed").await;
    assert_eq!(changed["authenticated"], true);
    assert_eq!(node.saved(), Some(credentials()));
    node.answer(&changed, Value::Null).await;
    let done = node.phase("succeeded").await;
    assert_eq!(done["message"], "Signed in with Cursor.");
    node.released(&[&changed, &begin]).await;

    let signed_out = node.call(LOGOUT, json!({ "instanceId": "cursor" }));
    let begin = node.asked("Begin").await;
    node.answer(&begin, Value::Null).await;
    node.reply("StopSessions").await;
    node.asked("Release").await;
    let changed = node.asked("Changed").await;
    assert_eq!(changed["authenticated"], false);
    assert_eq!(node.saved(), None);
    node.answer(&changed, Value::Null).await;
    assert_eq!(
        signed_out.await.unwrap()["message"],
        "Signed out of Cursor."
    );
    node.released(&[&changed, &begin]).await;
    node.sign_ins.close().await;
}

#[tokio::test]
async fn releases_the_login_of_a_cancelled_sign_in_and_saves_nothing() {
    let mut node = Node::register(false).await;
    let (begin, login, flow_id) = node.begin().await;
    let cancelled = node.call(CANCEL, json!({ "instanceId": "cursor", "flowId": flow_id }));
    node.released(&[&login, &begin]).await;
    assert_eq!(cancelled.await.unwrap()["phase"], "cancelled");
    node.answer(&login, json!({ "credentials": credentials() }))
        .await;
    assert_eq!(node.saved(), None);
    node.sign_ins.close().await;
}

#[tokio::test]
async fn clears_a_sign_in_that_node_rejects_and_says_why() {
    let mut node = Node::register(false).await;
    let (begin, login, _) = node.begin().await;
    node.answer(&login, json!({ "credentials": credentials() }))
        .await;
    node.released(&[&login]).await;
    let changed = node.asked("Changed").await;
    let refused = json!({
        "registrationId": "one",
        "id": changed["id"],
        "error": { "operation": "start", "detail": "Account rejected." },
    });
    node.sign_ins.answer_node(ANSWER, refused).await.unwrap();
    assert_eq!(node.phase("failed").await["message"], "Account rejected.");
    assert_eq!(node.saved(), None);
    node.released(&[&changed, &begin]).await;
    node.sign_ins.close().await;
}

#[tokio::test]
async fn keeps_the_new_sign_in_when_node_goes_away_while_checking_it() {
    let mut node = Node::register(false).await;
    let (_, login, _) = node.begin().await;
    node.answer(&login, json!({ "credentials": credentials() }))
        .await;
    node.released(&[&login]).await;
    node.asked("Changed").await;
    let closed = tokio::time::timeout(WITHIN, node.sign_ins.close()).await;
    assert!(closed.is_ok(), "waits for an answer nobody gives");
    assert_eq!(node.saved(), Some(credentials()));
}

#[tokio::test]
async fn shows_the_fixed_reason_of_a_login_the_user_can_act_on() {
    let mut node = Node::register(false).await;
    let (_, login, _) = node.begin().await;
    node.answer(&login, json!({ "failed": "Login failed or timed out" }))
        .await;
    assert_eq!(
        node.phase("failed").await["message"],
        "Cursor sign-in failed or timed out. Check that this machine can reach Cursor, then start sign-in again."
    );
    assert_eq!(node.saved(), None);
    node.sign_ins.close().await;
}

#[tokio::test]
async fn ends_the_login_with_the_registration() {
    let mut node = Node::register(false).await;
    let (_, login, _) = node.begin().await;
    node.sign_ins.close().await;
    node.released(&[&login]).await;
    assert_eq!(node.saved(), None);
}

#[tokio::test]
async fn refuses_a_sign_in_beside_a_configured_key() {
    let mut node = Node::register(true).await;
    let started = node.call(START, json!({ "instanceId": "cursor" }));
    node.reply("Begin").await;
    let refused = started.await.unwrap()["failed"].to_string();
    assert!(refused.contains("Remove CURSOR_API_KEY"), "{refused}");
    node.asked("Release").await;
    node.sign_ins.close().await;
}
