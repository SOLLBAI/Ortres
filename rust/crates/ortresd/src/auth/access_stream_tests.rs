use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::mpsc;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use jiff::Timestamp;
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router, Session};
use ortres_store::auth_connect_devices::{self, TrustInput};
use ortres_store::auth_pairing_links::{
    self, AuthPairingLinkMethod, CreateAuthPairingLinkInput, get_active_by_id,
};
use ortres_store::auth_sessions::{self, AuthSessionClientMetadataRecord, CreateAuthSessionInput};
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::access_stream::{Access, SUBSCRIBE_AUTH_ACCESS, routes, subscribe};
use crate::db::Store;
use crate::peer::rpc::SessionClient;

const HEAD: i64 = ortres_store::migrations::LATEST_MIGRATION_ID;
const SCOPES: [&str; 2] = ["orchestration:read", "access:write"];

fn now() -> Timestamp {
    Timestamp::from_second(1_800_000_000).unwrap_or(Timestamp::UNIX_EPOCH)
}

struct Fixture {
    db: Arc<Store>,
    node: Connection,
    _dir: tempfile::TempDir,
}

/// Two sessions, a pairing link to show, one the startup made, and a trusted device.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("statev2.sqlite");
    let node = Connection::open(&path).unwrap();
    run_migrations(
        &node,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let sessions = auth_sessions::make(&node);
    let start = now().as_millisecond();
    for (session_id, issued_at_ms, expires_at_ms) in [
        ("mine", start - 2_000, start + 60_000),
        ("other", start - 1_000, start + 60_000),
        ("expired", start - 3_000, start - 1),
    ] {
        sessions
            .create(&CreateAuthSessionInput {
                session_id: session_id.to_owned(),
                subject: "owner".to_owned(),
                scopes: SCOPES.map(str::to_owned).to_vec(),
                method: "bearer-access-token".to_owned(),
                client: AuthSessionClientMetadataRecord {
                    label: None,
                    ip_address: None,
                    user_agent: None,
                    device_type: "desktop".to_owned(),
                    os: None,
                    browser: None,
                },
                issued_at_ms,
                expires_at_ms,
                proof_key_thumbprint: None,
            })
            .unwrap();
    }
    let repository = auth_pairing_links::make(&node);
    let links = get_active_by_id::make(&repository);
    for (id, subject) in [
        ("link", "one-time-token"),
        ("startup", "administrative-bootstrap"),
    ] {
        links
            .create(&CreateAuthPairingLinkInput {
                id: id.to_owned(),
                credential: format!("secret-{id}"),
                method: AuthPairingLinkMethod::OneTimeToken,
                scopes: vec!["orchestration:read".to_owned()],
                subject: subject.to_owned(),
                label: None,
                proof_key_thumbprint: None,
                requires_connect_approval: None,
                created_at: "2027-01-15T07:00:00.000Z".to_owned(),
                expires_at: "2027-01-16T07:00:00.000Z".to_owned(),
            })
            .unwrap();
    }
    auth_connect_devices::make(&node)
        .trust(&TrustInput {
            proof_key_thumbprint: "thumbprint".to_owned(),
            client: None,
            approved_at: "2027-01-15T07:00:00.000Z".to_owned(),
        })
        .unwrap();
    Fixture {
        db: Arc::new(Store::new(path, HEAD)),
        node,
        _dir: dir,
    }
}

fn access(fixture: &Fixture, feed: BoxStream<'static, Value>, ready_timeout: Duration) -> Access {
    Access {
        db: Arc::clone(&fixture.db),
        feed,
        current_session_id: "mine".to_owned(),
        now,
        ready_timeout,
        connected: HashSet::new(),
        revision: 0,
    }
}

fn open(fixture: &Fixture) -> (mpsc::UnboundedSender<Value>, ChunkStream) {
    let (node, feed) = mpsc::unbounded();
    let stream = subscribe(access(fixture, feed.boxed(), Duration::from_secs(30)));
    (node, stream)
}

async fn event(stream: &mut ChunkStream) -> Value {
    stream.next().await.unwrap().unwrap().remove(0)
}

fn session_ids(snapshot: &Value) -> Vec<(&str, bool, bool)> {
    let sessions = snapshot["payload"]["clientSessions"].as_array().unwrap();
    sessions
        .iter()
        .map(|session| {
            (
                session["sessionId"].as_str().unwrap(),
                session["connected"] == true,
                session["current"] == true,
            )
        })
        .collect()
}

#[tokio::test]
async fn sends_the_snapshot_once_node_follows_and_marks_the_current_session() {
    let fixture = fixture();
    let (node, mut stream) = open(&fixture);
    assert!(stream.next().now_or_never().is_none());
    node.unbounded_send(json!({ "type": "ready", "connectedSessionIds": ["mine", "expired"] }))
        .unwrap();

    let snapshot = event(&mut stream).await;
    assert_eq!(snapshot["revision"], 1);
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(
        session_ids(&snapshot),
        [
            ("mine", true, true),
            ("expired", true, false),
            ("other", false, false)
        ]
    );
    assert_eq!(
        snapshot["payload"]["pairingLinks"],
        json!([{
            "id": "link",
            "scopes": ["orchestration:read"],
            "permissions": ["orchestration:read"],
            "subject": "one-time-token",
            "createdAt": "2027-01-15T07:00:00.000Z",
            "expiresAt": "2027-01-16T07:00:00.000Z",
        }])
    );
    assert_eq!(
        snapshot["payload"]["connectDevices"][0]["proofKeyThumbprint"],
        "thumbprint"
    );
    assert!(!snapshot.to_string().contains("secret-"));
}

#[tokio::test]
async fn numbers_the_changes_and_sends_a_snapshot_when_the_devices_change() {
    let fixture = fixture();
    let (node, mut stream) = open(&fixture);
    let tell = |value: Value| node.unbounded_send(value).unwrap();
    // Before the follow there is no snapshot to add to.
    tell(
        json!({ "version": 1, "revision": 0, "type": "clientRemoved", "payload": { "sessionId": "x" } }),
    );
    tell(json!({ "type": "ready", "connectedSessionIds": [] }));
    tell(json!({
        "version": 1, "revision": 0, "type": "clientUpserted",
        "payload": { "sessionId": "other", "connected": true, "current": false },
    }));
    tell(json!({
        "version": 1, "revision": 0, "type": "clientUpserted",
        "payload": { "sessionId": "mine", "connected": true, "current": false },
    }));
    tell(
        json!({ "version": 1, "revision": 0, "type": "pairingLinkRemoved", "payload": { "id": "link" } }),
    );
    fixture
        .node
        .execute("DELETE FROM auth_connect_devices", [])
        .unwrap();
    tell(json!({ "type": "connectDevicesChanged" }));

    assert_eq!(event(&mut stream).await["revision"], 1);
    let other = event(&mut stream).await;
    assert_eq!(
        (&other["revision"], &other["payload"]["current"]),
        (&json!(2), &json!(false))
    );
    let mine = event(&mut stream).await;
    assert_eq!(
        (&mine["revision"], &mine["payload"]["current"]),
        (&json!(3), &json!(true))
    );
    assert_eq!(event(&mut stream).await["revision"], 4);
    let again = event(&mut stream).await;
    assert_eq!(
        (&again["revision"], &again["type"]),
        (&json!(5), &json!("snapshot"))
    );
    assert_eq!(again["payload"]["connectDevices"], json!([]));
    assert_eq!(
        session_ids(&again),
        [("other", true, false), ("mine", true, true)]
    );

    drop(node);
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn hands_the_request_to_node_when_node_does_not_follow() {
    let fixture = fixture();
    let feed = futures::stream::pending().boxed();
    let mut stream = subscribe(access(&fixture, feed, Duration::ZERO));
    let Some(Err(Failure::Fail(error))) = stream.next().await else {
        panic!("expected a typed error");
    };
    assert_eq!(error["_tag"], "ServerOperationUnsupportedError");
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn refuses_a_session_without_the_access_scope() {
    let fixture = fixture();
    let session = SessionClient {
        scopes: Arc::new(vec!["orchestration:read".to_owned()]),
        id: Some("mine".to_owned()),
    };
    let router = routes(Router::new(), &session, &fixture.db, &Arc::default());
    let mut session = Session::new(Arc::new(router), Vec::new());
    session.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": SUBSCRIBE_AUTH_ACCESS, "payload": {}, "headers": [],
    }));
    let reply = format!("{:?}", session.next().await);
    assert!(reply.contains("EnvironmentAuthorizationError"), "{reply}");
}
