//! The device methods against what Node records of its schemas, and over a whole service.

use ortres_protocol::Exit;
use pretty_assertions::{assert_eq, assert_ne};

use super::super::live::tests::{devices_over, pushed};
use super::super::test_hosts::{Options, device, fixture, in_time, minimal_png};
use super::*;
use crate::project::project_clone_node::test_node::start;
use crate::server_ownership::hold_server_ownership_lock;

#[path = "rpc_golden.rs"]
mod rpc_golden;

fn recorded(lines: &str) -> Vec<Value> {
    let lines = lines.lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn takes_the_inputs_node_takes() {
    let inputs = recorded(rpc_golden::INPUTS);
    assert_eq!(inputs.len(), 155);
    for input in inputs {
        let (method, payload) = (input["method"].as_str().unwrap(), &input["payload"]);
        // JavaScript does not trim U+0085, which Node is left to say.
        let is_left = payload["deviceId"] == "\u{85}d1";
        let expected = input["taken"] == true && !is_left;
        assert_eq!(is_valid_input(method, payload), expected, "{input}");
    }
}

#[test]
fn encodes_a_state_as_node_does() {
    for case in recorded(rpc_golden::STATES) {
        assert_eq!(state_to_wire(case["state"].clone()), case["wire"]);
    }
}

/// `RpcAuthorization.test.ts:113`, and that inspecting needs no more than reading.
#[test]
fn changing_a_host_through_a_listing_needs_more_than_reading() {
    for (payload, scope) in [
        (json!({}), READ),
        (json!({ "inspectOnly": true }), READ),
        (json!({ "retryHostId": "remote-host" }), OPERATE),
        (
            json!({ "retryHostId": "remote-host", "inspectOnly": true }),
            READ,
        ),
        (
            json!({ "updateTool": "agent", "inspectOnly": true }),
            OPERATE,
        ),
        (json!({ "updateTool": "hub" }), OPERATE),
    ] {
        assert_eq!(list_scope(&payload), scope, "{payload}");
    }
}

#[test]
fn a_thread_works_in_its_worktree_or_its_project() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let folder = folder.join("../../fixtures/golden/shell_snapshot");
    let connection = Connection::open_in_memory().unwrap();
    for file in ["schema.sql", "world.sql"] {
        let sql = std::fs::read_to_string(folder.join(file)).unwrap();
        connection.execute_batch(&sql).unwrap();
    }
    let project = "INSERT INTO projection_projects
        (project_id, title, workspace_root, scripts_json, created_at, updated_at, deleted_at)
        VALUES (?1, 'P', '/repo', '[]', '2026-01-01', '2026-01-01', ?2)";
    let deleted = [("project:one", None), ("project:two", Some("2026-01-02"))];
    for (id, deleted_at) in deleted {
        connection.execute(project, (id, deleted_at)).unwrap();
    }
    let root = |thread_id: &str| thread_workspace_root(&connection, thread_id);
    assert_eq!(root("a"), Some(Some("/repo/wt-a".to_owned())));
    assert_eq!(root("b"), Some(Some("/repo".to_owned())));
    assert_eq!(root("e"), Some(None));
    assert_eq!(root("gone"), Some(None));
    connection
        .execute_batch("DROP TABLE projection_projects")
        .unwrap();
    assert_eq!(root("b"), None);
}

fn no_database() -> Arc<crate::db::Store> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("no.sqlite");
    Arc::new(crate::db::Store::new(path, 1))
}

#[tokio::test]
async fn answers_clients_over_the_service() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        fake.enable(false);
        let phone = device("phone", "iPhone", "ios", "26.0", true);
        fake.devices.lock().unwrap().push(phone);
        let ask =
            |tag: &'static str, payload: Value| answer_with(&service, tag, payload, no_database());

        let state = ask(DEVICE_LIST, json!({})).await.unwrap();
        assert_eq!(state["easHosts"], json!([]));
        assert_eq!(state["devices"][0]["id"], "phone");
        let state = ask(DEVICE_LIST, json!({ "inspectOnly": true }))
            .await
            .unwrap();
        assert_eq!(state["simlockHosts"], json!([]));

        let missing = ask(DEVICE_DETAIL, json!({ "deviceId": "gone" })).await;
        let Err(Failure::Fail(missing)) = missing else {
            panic!("{missing:?}");
        };
        assert_eq!(missing["_tag"], "DeviceNotFoundError");
        let closed = ask(DEVICE_CLOSE, json!({ "threadId": "t1" })).await;
        assert_eq!(closed, Ok(Value::Null));

        // The thread's directory cannot be read here, so Node says it.
        let open = json!({ "threadId": "t1", "deviceId": "phone", "platform": "ios" });
        let handed = ask(DEVICE_OPEN, open).await;
        assert_eq!(handed, Err(hand_back_because(HandBack::Db)));

        let mut states = states(&service);
        let first = states.next().await.unwrap().unwrap();
        assert_eq!(first[0]["easHosts"], json!([]));
    })
    .await;
}

#[test]
fn keeps_the_order_and_the_repeats_of_a_proxied_query() {
    let search = json!([["x", "2"], ["device", "d"], ["x", "1"], ["a", ""]]);
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    assert_eq!(
        search_of(&json!({ "search": search })),
        [
            pair("x", "2"),
            pair("device", "d"),
            pair("x", "1"),
            pair("a", "")
        ]
    );
    assert_eq!(search_of(&json!({})), []);
}

#[tokio::test]
async fn answers_every_method_of_nodes_service() {
    in_time(async {
        let node = start(|_, _| Exit::Success(Value::Null));
        let (devices, _directory) = devices_over(&node);
        let ask = |method: &str, payload: Value| {
            let (devices, tag) = (Arc::clone(&devices), format!("internal.devices.{method}"));
            async move { answer_node(&devices, &tag, payload).await }
        };
        assert_eq!(ask("settings", pushed(1, json!({}))).await, Ok(Value::Null));
        let refused = ask("settings", json!({})).await;
        let invalid = json!("Invalid device settings");
        assert_eq!(refused, Err(Failure::Die(invalid)));

        let state = ask("state", json!({})).await.unwrap();
        assert_eq!(state["hosts"][0]["id"], "local");
        assert_eq!(state["easHosts"], json!([]));
        let hub = json!({
            "hostId": "local",
            "hub": { "origin": "http://device.test" },
            "routes": false,
        });
        assert_eq!(ask("currentReadiness", json!({})).await, Ok(hub));
        let elsewhere = json!({ "hostId": "elsewhere" });
        let elsewhere = ask("currentReadiness", elsewhere).await;
        assert_eq!(elsewhere, Ok(Value::Null));
        let route = json!({ "path": "/api", "search": [["device", "d"]] });
        assert_eq!(ask("upstream", route).await, Ok(Value::Null));
        let device = json!({ "deviceId": "d" });
        assert_eq!(ask("locateDevice", device).await, Ok(Value::Null));
        let session = json!({ "threadId": "t1", "deviceId": "d" });
        assert_eq!(ask("locateSession", session).await, Ok(Value::Null));
        let unknown = ask("unknown", json!({})).await;
        assert_eq!(
            unknown,
            Err(Failure::Die(json!("Unknown device method unknown")))
        );
        devices.close().await;
    })
    .await;
}

#[tokio::test]
async fn sends_node_a_screenshot_and_where_a_device_is() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        fake.enable(false);
        let phone = device("phone", "iPhone", "ios", "26.0", true);
        fake.devices.lock().unwrap().push(phone.clone());
        service.list().await.unwrap();
        let shot = answer_service(&service, "screenshot", json!({ "deviceId": "phone" })).await;
        let shot = shot.unwrap();
        assert_eq!(shot["device"]["id"], "phone");
        assert_eq!(shot["png"], base64_url_encode(minimal_png()));
        let found = answer_service(&service, "locateDevice", json!({ "deviceId": "phone" })).await;
        let found = found.unwrap();
        assert_eq!(found["name"], "iPhone");
    })
    .await;
}

/// Another process still has the devices: every method says so at once, and works once it is gone.
#[tokio::test]
async fn says_why_there_is_no_service_and_uses_it_once_there_is() {
    in_time(async {
        let node = start(|_, _| Exit::Success(Value::Null));
        let (devices, directory) = devices_over(&node);
        let owner = directory.path().join("device/server-runtime.json");
        let owned = hold_server_ownership_lock(&owner).unwrap();
        let ask = |method: &str, payload: Value| {
            let (devices, tag) = (Arc::clone(&devices), format!("internal.devices.{method}"));
            async move { answer_node(&devices, &tag, payload).await }
        };
        let reason = "Another Ortres server is still ending its devices. Try again shortly.";
        let settings = pushed(1, json!({ "enableDeviceSupport": true }));
        let refused = ask("settings", settings.clone()).await;
        assert_eq!(refused, Err(Failure::Die(json!(reason))));

        for method in ["state", "inspect"] {
            let state = ask(method, json!({})).await.unwrap();
            assert_eq!(state["hostStatusDetail"], reason);
            assert_eq!(state["easHosts"], json!([]));
        }
        for method in ["list", "configure", "close", "agentReadinessIfSupported"] {
            let Err(Failure::Fail(refused)) = ask(method, json!({})).await else {
                panic!("{method} was not refused");
            };
            assert_eq!(refused["_tag"], "DeviceHostUnavailableError", "{method}");
            assert_eq!(refused["reason"], reason, "{method}");
        }
        for (method, tag) in [
            ("easAccount", "DeviceEasAccountError"),
            ("simlockIdentity", "DeviceSimlockIdentityError"),
        ] {
            let refused = Failure::Fail(json!({ "_tag": tag, "reason": reason }));
            assert_eq!(ask(method, json!({})).await, Err(refused));
        }
        for method in ["locateDevice", "locateSession", "currentReadiness"] {
            assert_eq!(ask(method, json!({})).await, Ok(Value::Null), "{method}");
        }
        let mut states = follow(Arc::clone(&devices));
        let first = states.next().await.unwrap().unwrap();
        assert_eq!(first[0]["hostStatus"], "failed");

        drop(owned);
        assert!(ask("list", json!({})).await.is_ok());
        let next = states.next().await.unwrap().unwrap();
        assert_ne!(next[0]["hostStatus"], "failed");
        devices.close().await;
    })
    .await;
}

/// An agent of a user without device support starts without device tools, and does not fail.
#[tokio::test]
async fn needs_no_service_while_device_support_is_off() {
    in_time(async {
        let node = start(|_, _| Exit::Success(Value::Null));
        let (devices, directory) = devices_over(&node);
        let owner = directory.path().join("device/server-runtime.json");
        let _owned = hold_server_ownership_lock(&owner).unwrap();
        let refused = devices.receive_settings(&pushed(1, json!({}))).await;
        assert!(refused.is_err());
        for method in ["readinessIfSupported", "agentReadinessIfSupported"] {
            let tag = format!("internal.devices.{method}");
            let answer = answer_node(&devices, &tag, json!({})).await;
            assert_eq!(answer, Ok(Value::Null));
        }
        assert_eq!(devices.unavailable_state()["hostStatus"], "disabled");
    })
    .await;
}
