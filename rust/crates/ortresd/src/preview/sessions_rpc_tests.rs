#![allow(clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use ortres_protocol::Exit;
use ortres_protocol::server::Session;
use pretty_assertions::assert_eq;

use super::*;

const CASES: &str = include_str!("../../../../fixtures/golden/preview/cases.json");
const NODE_ANSWERS: &str = include_str!("../../../../fixtures/golden/preview/node.ndjson");

const ALL_SCOPES: [&str; 2] = ["preview:operate", "orchestration:read"];

fn client(manager: &PreviewManager, scopes: &[&str]) -> Session {
    let scopes = Arc::new(scopes.iter().map(|scope| (*scope).to_owned()).collect());
    let manager = manager.clone();
    let router = client_routes_with(Router::new(), &scopes, false, move || Ok(manager.clone()));
    Session::new(Arc::new(router), Vec::new())
}

fn node(manager: &PreviewManager) -> Session {
    let manager = manager.clone();
    let router = node_routes_with(Router::new(), move || Ok(manager.clone()));
    Session::new(Arc::new(router), Vec::new())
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

/// `count` events that were already sent, and no more than those.
async fn sent(events: &mut ChunkStream, count: usize) -> Vec<Value> {
    let mut all = Vec::new();
    while let Some(Some(chunk)) = events.next().now_or_never() {
        all.extend(chunk.unwrap());
    }
    assert_eq!(all.len(), count, "{all:?}");
    all
}

/// Hides the times and the server's id, and names the tabs in `tabs` alike.
fn masked(value: &Value, tabs: &HashMap<String, String>) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| {
                let value = match (key.as_str(), value.as_str()) {
                    ("updatedAt" | "createdAt", Some(time)) => {
                        assert!(time.ends_with('Z') && time.len() == 24, "{time}");
                        json!("<time>")
                    }
                    ("serverEpoch", Some(epoch)) => {
                        assert_eq!(epoch.len(), 36, "{epoch}");
                        json!("<epoch>")
                    }
                    ("tabId", Some(tab)) => json!(tabs.get(tab).map_or(tab, String::as_str)),
                    _ => masked(value, tabs),
                };
                (key.clone(), value)
            })
            .collect(),
        Value::Array(items) => items.iter().map(|item| masked(item, tabs)).collect(),
        value => value.clone(),
    }
}

#[tokio::test]
async fn answers_every_recorded_case_like_node() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    let mut answers: Vec<Value> = NODE_ANSWERS
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recorded_events = answers.pop().unwrap()["events"].take();
    assert_eq!(cases.len(), answers.len());

    let manager = manager::make();
    let mut following = events(&manager);
    let mut session = client(&manager, &ALL_SCOPES);
    let mut live_of: HashMap<String, String> = HashMap::new();
    let mut recorded_of: HashMap<String, String> = HashMap::new();
    let same = HashMap::new();
    for (case, recorded) in cases.iter().zip(&answers) {
        let (name, method) = (&case["name"], case["method"].as_str().unwrap());
        assert_eq!(name, &recorded["name"]);
        assert!(is_valid_input(method, &case["payload"]), "{name}");
        let mut payload = case["payload"].clone();
        if let Some(live) = payload["tabId"].as_str().and_then(|tab| live_of.get(tab)) {
            payload["tabId"] = json!(live);
        }
        let exit = ask(&mut session, method, &payload).await;
        if method == "preview.open"
            && let (Some(live), Some(tab)) = (
                exit["value"]["tabId"].as_str(),
                recorded["exit"]["value"]["tabId"].as_str(),
            )
        {
            live_of.insert(tab.to_owned(), live.to_owned());
            recorded_of.insert(live.to_owned(), tab.to_owned());
        }
        assert_eq!(
            masked(&exit, &recorded_of),
            masked(&recorded["exit"], &same),
            "{name}"
        );
        // `preview.list` sorts by the millisecond of the last change.
        tokio::time::sleep(Duration::from_millis(3)).await;
    }

    let expected = masked(&recorded_events, &same);
    let sent = sent(&mut following, expected.as_array().unwrap().len()).await;
    assert_eq!(masked(&json!(sent), &recorded_of), expected);
}

#[tokio::test]
async fn asks_for_the_scope_node_asks_for() {
    let manager = manager::make();
    let tab = json!({ "threadId": "t", "tabId": "x" });
    for (tag, scope) in [
        ("preview.open", "preview:operate"),
        ("preview.resize", "preview:operate"),
        ("preview.adjust", "preview:operate"),
        ("preview.close", "preview:operate"),
        ("preview.reportStatus", "preview:operate"),
        ("preview.list", "orchestration:read"),
        ("subscribePreviewEvents", "orchestration:read"),
    ] {
        let others: Vec<&str> = ALL_SCOPES
            .into_iter()
            .filter(|other| *other != scope)
            .collect();
        let exit = ask(&mut client(&manager, &others), tag, &tab).await;
        let error = &exit["cause"][0]["error"];
        assert_eq!(
            error["_tag"], "EnvironmentAuthorizationError",
            "{tag}: {exit}"
        );
        assert_eq!(error["requiredPermission"], scope, "{tag}");
    }
}

#[test]
fn leaves_inputs_the_contract_refuses_to_node() {
    let tab = |fields: Value| {
        let mut payload = json!({ "threadId": "t", "tabId": "x" });
        for (key, value) in fields.as_object().unwrap() {
            payload[key] = value.clone();
        }
        payload
    };
    let status = |nav_status: Value| {
        tab(json!({ "navStatus": nav_status, "canGoBack": false, "canGoForward": false }))
    };
    let long = "x".repeat(2_049);
    for (tag, payload) in [
        ("preview.open", json!({})),
        ("preview.open", json!({ "threadId": " " })),
        ("preview.open", json!({ "threadId": "t", "url": "" })),
        ("preview.open", json!({ "threadId": "t", "url": long })),
        ("preview.open", json!({ "threadId": "t", "url": null })),
        (
            "preview.open",
            json!({ "threadId": "t", "zoomFactor": 1.2 }),
        ),
        (
            "preview.open",
            json!({ "threadId": "t", "runtime": "phone" }),
        ),
        (
            "preview.open",
            json!({ "threadId": "t", "profileId": "a\u{7}b" }),
        ),
        ("preview.resize", tab(json!({}))),
        (
            "preview.resize",
            tab(json!({ "viewport": { "_tag": "freeform", "width": 239, "height": 500 } })),
        ),
        (
            "preview.resize",
            tab(json!({ "viewport": { "_tag": "freeform", "width": 3840, "height": 3840 } })),
        ),
        (
            "preview.resize",
            tab(
                json!({ "viewport": { "_tag": "preset", "width": 400, "height": 500, "presetId": "x" } }),
            ),
        ),
        ("preview.adjust", tab(json!({ "clear": "history" }))),
        ("preview.adjust", tab(json!({ "hardReload": 1 }))),
        ("preview.close", json!({ "threadId": "t", "tabId": "" })),
        ("preview.list", json!([])),
        ("preview.reportStatus", status(json!({ "_tag": "Loading" }))),
        (
            "preview.reportStatus",
            status(json!({ "_tag": "Success", "url": "u", "title": "t".repeat(513) })),
        ),
        ("subscribePreviewEvents", Value::Null),
        ("preview.clearProfile", json!({ "profileId": " work " })),
        (
            "preview.prepareOpen",
            json!({ "threadId": "t", "runtime": "server" }),
        ),
    ] {
        assert!(!is_valid_input(tag, &payload), "{tag} {payload}");
    }
    assert!(!handles("preview.prepareOpen"));
}

#[tokio::test]
async fn does_not_let_a_client_speak_for_the_servers_browser() {
    let manager = manager::make();
    let mut session = client(&manager, &ALL_SCOPES);
    let open = json!({ "threadId": "t", "runtime": "server", "automationOwner": "agent" });
    let opened = succeed(&mut session, "preview.open", open).await;
    assert_eq!(opened.get("automationOwner"), None);
    let status = json!({
        "threadId": "t", "tabId": opened["tabId"], "navStatus": { "_tag": "Idle" },
        "canGoBack": true, "canGoForward": false, "serverControlled": true,
    });
    let refused = ask(&mut session, "preview.reportStatus", &status).await;
    let error = &refused["cause"][0]["error"];
    let expected = json!({ "_tag": "PreviewControlRequiredError", "tabId": opened["tabId"] });
    assert_eq!(error, &expected);

    let mut node = node(&manager);
    succeed(&mut node, "internal.preview.reportStatus", status).await;
    let list = json!({ "threadId": "t" });
    let listed = succeed(&mut session, "preview.list", list).await;
    assert_eq!(listed["sessions"][0]["canGoBack"], true);
}

#[tokio::test]
async fn takes_an_id_without_the_spaces_around_it() {
    let manager = manager::make();
    let mut session = client(&manager, &ALL_SCOPES);
    let open = json!({ "threadId": " t ", "url": "https://example.com/" });
    let opened = succeed(&mut session, "preview.open", open).await;
    assert_eq!(opened["threadId"], "t");
    for id in ["t", " t ", "\u{a0}t\n"] {
        let list = json!({ "threadId": id });
        assert!(is_valid_input("preview.list", &list));
        let listed = succeed(&mut session, "preview.list", list).await;
        assert_eq!(listed["sessions"][0]["tabId"], opened["tabId"], "{id:?}");
    }
}

#[tokio::test]
async fn without_node_only_the_servers_own_tabs_are_refused() {
    let manager = manager::make();
    let scopes = Arc::new(ALL_SCOPES.map(str::to_owned).to_vec());
    let held = manager.clone();
    let router = client_routes_with(Router::new(), &scopes, true, move || Ok(held.clone()));
    let mut session = Session::new(Arc::new(router), Vec::new());
    let open = json!({ "threadId": "t", "runtime": "server" });
    let refused = ask(&mut session, "preview.open", &open).await;
    assert_eq!(refused["cause"][0]["_tag"], "Die", "{refused}");
    assert_eq!(refused["cause"][0]["defect"], NEEDS_NODE, "{refused}");
    let list = json!({ "threadId": "t" });
    let listed = succeed(&mut session, "preview.list", list).await;
    assert_eq!(listed["sessions"], json!([]));
    let of_desktop = json!({ "threadId": "t", "url": "https://example.com/" });
    succeed(&mut session, "preview.open", of_desktop).await;
}

#[tokio::test]
async fn shows_node_and_clients_the_same_sessions() {
    let manager = manager::make();
    let mut session = client(&manager, &ALL_SCOPES);
    let mut node = node(&manager);
    let mut following = events(&manager);
    let list = json!({ "threadId": "t" });

    let open = json!({
        "threadId": "t", "url": "localhost:3000", "runtime": "server", "automationOwner": "agent",
        "reveal": false, "zoomFactor": 1,
    });
    let prepared = succeed(&mut node, "internal.preview.prepareOpen", open).await;
    assert_eq!(prepared["automationOwner"], "agent");
    // Node reserves the tab in between, so nobody may know of it yet.
    let before = succeed(&mut session, "preview.list", list.clone()).await;
    assert_eq!(before["sessions"], json!([]));
    sent(&mut following, 0).await;
    let publish = json!({ "snapshot": prepared });
    succeed(&mut node, "internal.preview.publishOpen", publish).await;
    let listed = succeed(&mut session, "preview.list", list.clone()).await;
    assert_eq!(listed["sessions"], json!([prepared]));
    let same = succeed(&mut node, "internal.preview.list", list).await;
    assert_eq!(same, listed);

    let tab = json!({ "threadId": "t", "tabId": prepared["tabId"] });
    succeed(&mut node, "internal.preview.markHeadless", tab.clone()).await;
    succeed(&mut node, "internal.preview.announce", tab.clone()).await;
    let reveal = json!({ "threadId": "t", "tabId": prepared["tabId"], "force": true });
    succeed(&mut node, "internal.preview.requestReveal", reveal).await;
    succeed(&mut session, "preview.close", tab.clone()).await;
    let sent = sent(&mut following, 5).await;
    let types: Vec<&Value> = sent.iter().map(|event| &event["type"]).collect();
    assert_eq!(
        types,
        ["opened", "resized", "resized", "navigated", "closed"]
    );
    assert_eq!(sent[2]["snapshot"]["headless"], true);
    assert_eq!(sent[3]["snapshot"]["revealRequest"]["force"], true);

    let exit = ask(&mut node, "internal.preview.announce", &tab).await;
    let error = &exit["cause"][0]["error"];
    assert_eq!(error["_tag"], "PreviewSessionLookupError", "{exit}");
    let exit = ask(&mut session, "internal.preview.announce", &tab).await;
    assert_eq!(exit["cause"][0]["_tag"], "Die", "{exit}");
}

#[tokio::test]
async fn tells_node_it_is_subscribed_before_the_first_event() {
    let manager = manager::make();
    let mut node = node(&manager);
    node.handle_value(&json!({
        "_tag": "Request", "id": "9", "tag": "internal.preview.events", "payload": null,
        "headers": [],
    }));
    let first = node.next().await.encode();
    assert_eq!(first["values"], json!([null]), "{first}");
    node.handle_value(&json!({ "_tag": "Ack", "requestId": "9" }));
    let open = json!({ "threadId": "t" });
    let opened = succeed(&mut client(&manager, &ALL_SCOPES), "preview.open", open).await;
    let next = node.next().await.encode();
    assert_eq!(next["values"][0]["type"], "opened", "{next}");
    assert_eq!(next["values"][0]["snapshot"], opened);
}

#[tokio::test]
async fn closes_a_tab_once_node_has_unloaded_its_page() {
    let manager = manager::make();
    let calls = Arc::new(NodeCalls::default());
    let _guard = ask_node_before_close(&manager, Arc::clone(&calls));
    let mut requests = calls.subscribe();
    let mut session = client(&manager, &ALL_SCOPES);
    let list = json!({ "threadId": "t" });
    let open = json!({ "threadId": "t", "runtime": "server" });
    let opened = succeed(&mut session, "preview.open", open.clone()).await;

    // Nothing to unload, so Node is not asked.
    let unknown = json!({ "threadId": "t", "tabId": "unknown" });
    succeed(&mut session, "preview.close", unknown).await;

    let mut closing = client(&manager, &ALL_SCOPES);
    let close = json!({ "threadId": "t" });
    let (exit, ()) = tokio::join!(ask(&mut closing, "preview.close", &close), async {
        let request = requests.next().await.unwrap().unwrap().remove(0);
        assert_eq!(request["tag"], "previewBeforeClose");
        assert_eq!(request["payload"], json!({ "snapshots": [opened] }));
        let listed = succeed(&mut session, "preview.list", list.clone()).await;
        assert_eq!(listed["sessions"], json!([opened]));
        calls.answer(request["id"].as_u64().unwrap(), Exit::Success(Value::Null));
    });
    assert_eq!(exit["_tag"], "Success");
    let listed = succeed(&mut session, "preview.list", list.clone()).await;
    assert_eq!(listed["sessions"], json!([]));

    // Without Node a tab still closes.
    drop(requests);
    succeed(&mut session, "preview.open", open).await;
    succeed(&mut session, "preview.close", close).await;
    let listed = succeed(&mut session, "preview.list", list).await;
    assert_eq!(listed["sessions"], json!([]));
}
