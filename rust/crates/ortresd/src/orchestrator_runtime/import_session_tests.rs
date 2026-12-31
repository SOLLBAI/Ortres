use crate::node_calls::test_link::FakeLink as _;
use std::sync::Mutex;

use futures::StreamExt as _;
use ortres_protocol::{Exit, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::is_local;
use crate::provider::acp_registry_sessions::tests::{fixture, input};

fn payload() -> Value {
    json!({ "instanceId": "acp", "projectId": "p", "sessionId": "s1" })
}

fn with(field: &str, value: Value) -> Value {
    let mut payload = payload();
    payload[field] = value;
    payload
}

/// Node's side of the permit. Gives back what it was asked, in order.
fn permits(node: &Arc<NodeCalls>, given: bool) -> Arc<Mutex<Vec<String>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (weak, seen) = (Arc::downgrade(node), Arc::clone(&asked));
    let mut requests = node.subscribe();
    tokio::spawn(async move {
        while let Some(Ok(batch)) = requests.next().await {
            let Some(node) = weak.upgrade() else { return };
            for request in batch {
                let tag = request["tag"].as_str().unwrap().to_owned();
                let answer = Exit::Success(json!(given));
                seen.lock().unwrap().push(tag);
                node.answer(request["id"].as_u64().unwrap(), answer);
            }
        }
    });
    asked
}

#[test]
fn node_answers_while_it_runs_the_threads() {
    let router = routes(Router::new(), &Arc::default(), &Arc::default());
    let session = Session::new(Arc::new(router), Vec::new());
    assert!(read(&payload()).is_some());
    assert!(!is_here(&payload()));
    let request = json!({ "_tag": "Request", "id": "1", "tag": IMPORT, "payload": payload() });
    assert!(!is_local(&request, &session));
}

#[test]
fn leaves_what_nodes_schema_refuses_or_rewrites_to_node() {
    for (field, value) in [
        ("instanceId", json!(" acp")),
        ("instanceId", json!("no spaces")),
        ("projectId", json!("")),
        ("projectId", Value::Null),
        ("sessionId", json!("s1 ")),
        ("sessionId", json!("s".repeat(1_025))),
        ("title", json!(" ")),
        ("title", json!("t".repeat(1_025))),
        ("title", json!(1)),
        ("updatedAt", json!("now\n")),
        ("updatedAt", json!("t".repeat(129))),
    ] {
        let payload = with(field, value);
        assert!(read(&payload).is_none(), "{payload}");
    }
    assert!(read(&Value::Null).is_none());
}

#[test]
fn keeps_a_null_apart_from_a_field_left_out() {
    let absent = read(&payload()).unwrap();
    assert_eq!((absent.title, absent.updated_at), (None, None));
    let null = read(&with("title", Value::Null)).unwrap();
    assert_eq!((null.title, null.updated_at), (Some(None), None));
    let given = read(&with("updatedAt", json!("now"))).unwrap();
    assert_eq!(given.updated_at, Some(Some("now".to_owned())));
}

#[test]
fn reads_the_instances_that_node_sent() {
    let known = KnownInstances::default();
    let snapshot = json!({ "nativeSessions": { "canLoad": true } });
    let instance = |id: &str, driver: &str| {
        json!({
            "instanceId": id, "driver": driver, "enabled": true, "continuationKey": id,
            "snapshot": snapshot,
        })
    };
    let instances = [instance("acp", "acpRegistry"), instance("codex", "codex")];
    let providers = json!([{ "instanceId": "acp", "models": [] }]);
    known
        .receive(json!({ "revision": 1, "instances": instances, "providers": providers }))
        .unwrap();
    let found = |id: &str| {
        let found = SessionInstances::get_instance(&known, id)?;
        assert_eq!(found.snapshot, snapshot);
        Some((found.driver_kind, found.has_session_management))
    };
    assert_eq!(found("acp"), Some(("acpRegistry".to_owned(), true)));
    assert_eq!(found("codex"), Some(("codex".to_owned(), false)));
    assert_eq!(found("gone"), None);
    assert_eq!(json!(SessionInstances::get_providers(&known)), providers);
}

#[test]
fn reads_what_the_probe_found_before_the_threads_are_told() {
    let known = KnownInstances::default();
    let instance = |id: &str| {
        json!({
            "instanceId": id, "driver": "acpRegistry", "enabled": true, "continuationKey": id,
            "snapshot": {},
        })
    };
    let providers = json!([{ "instanceId": "acp" }, { "instanceId": "other" }]);
    let instances = [instance("acp"), instance("other")];
    known
        .receive(json!({ "revision": 1, "instances": instances, "providers": providers }))
        .unwrap();
    let status = json!({
        "instanceId": "acp", "nativeSessions": { "canLoad": true }, "models": [{ "slug": "m" }],
    });
    let checked = Checked {
        known: Arc::new(known),
        instance_id: "acp".to_owned(),
        status: status.clone(),
    };
    let snapshot = |id: &str| checked.get_instance(id).map(|found| found.snapshot);
    assert_eq!(snapshot("acp"), Some(status.clone()));
    assert_eq!(snapshot("other"), Some(json!({})));
    assert_eq!(snapshot("gone"), None);
    assert_eq!(
        checked.get_providers(),
        [status, json!({ "instanceId": "other" })]
    );
}

#[tokio::test]
async fn imports_under_nodes_permit_and_gives_it_back() {
    let fixture = fixture();
    let node = Arc::new(NodeCalls::default());
    let asked = permits(&node, true);
    let imported = import(fixture.sessions, Arc::clone(&node), input()).await;
    assert_eq!(imported.unwrap()["imported"], true);
    assert_eq!(fixture.world.launches.lock().unwrap().len(), 1);
    assert_eq!(
        *asked.lock().unwrap(),
        [DELETE_TAGS.acquire, DELETE_TAGS.renew, DELETE_TAGS.release]
    );
}

#[tokio::test]
async fn refuses_before_any_write_without_the_permit() {
    let fixture = fixture();
    let node = Arc::new(NodeCalls::default());
    let asked = permits(&node, false);
    let imported = import(fixture.sessions, Arc::clone(&node), input()).await;
    let refused = crate::acp_registry_management::no_turn("session_import_failed");
    assert_eq!(imported, Err(refused));
    assert!(fixture.world.launches.lock().unwrap().is_empty());
    assert_eq!(asked.lock().unwrap().last().unwrap(), DELETE_TAGS.release);
}
