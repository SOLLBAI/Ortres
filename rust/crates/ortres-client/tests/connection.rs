#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[allow(dead_code)]
mod support;

use ortres_client::connection::{
    AccessToken, Connection, ConnectionOptions, ConnectionStatus, PairingError, PairingRequest,
    RpcError, StandbyRoute, pair, pair_new,
};
use ortres_client::supervisor::reducer::{ConnectionWakeup, NetworkStatus};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use support::{Changes, ENVIRONMENT, FakeServer, TOKEN, connect, descriptor, recording, within};
use tokio::net::TcpListener;

const TICKET: &str = "/api/auth/websocket-ticket/rpc";

#[tokio::test]
async fn trades_the_token_for_a_ticket_and_connects() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = server.socket().await;
    assert!(matches!(
        connection.status(),
        ConnectionStatus::Connecting { .. }
    ));
    assert!(connection.session().is_none());
    assert!(
        socket
            .target
            .starts_with("/ws?wsTicket=ticket-1&orchestrationProtocol=2&")
    );
    assert!(socket.target.ends_with("&frameParts=1&compressFrames=1"));
    assert!(!socket.target.contains(TOKEN));
    socket
        .configure(json!({"serverTime": "2030-01-01T00:00:00.000Z"}))
        .await;
    changes
        .until(|| connection.status() == ConnectionStatus::Connected)
        .await;

    let session = connection.session().unwrap();
    assert_eq!(session.label(), "Test host");
    assert_eq!(
        session.server_config().unwrap()["shellThreadFamilies"],
        true
    );
    assert!(connection.server_now_ms() > 1_893_456_000_000.0 - 1_000.0);
    // The public description must not receive the credential.
    assert_eq!(
        server.requests("/.well-known/t3/environment")[0].authorization,
        None
    );
    let ticket = &server.requests(TICKET)[0];
    assert_eq!(ticket.method, "POST");
    assert_eq!(ticket.protocol.as_deref(), Some("2"));
    assert!(
        !format!(
            "{:?} {session:?} {:?}",
            session.http(),
            AccessToken::new(TOKEN)
        )
        .contains(TOKEN)
    );
}

#[tokio::test]
async fn falls_back_to_the_older_ticket_route() {
    let mut server = FakeServer::start(|request| match request.path() {
        TICKET => Some((404, json!(null))),
        "/api/auth/websocket-ticket" => Some((200, json!({"ticket": "old"}))),
        _ => None,
    })
    .await;
    let changes = Changes::new();
    let _connection = connect(&server.address, TOKEN, &changes);
    assert!(server.socket().await.target.contains("wsTicket=old&"));
}

#[tokio::test]
async fn replays_a_recorded_unary_call_and_reports_failures() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes.until(|| connection.session().is_some()).await;

    let recorded = recording("2.ndjson");
    let (_, request) = recorded
        .iter()
        .find(|(out, message)| !out && message["tag"] == "projects.listEntries")
        .unwrap();
    let (_, exit) = recorded
        .iter()
        .find(|(out, message)| {
            *out && message["_tag"] == "Exit" && message["requestId"] == request["id"]
        })
        .unwrap();
    let rpc = connection.session().unwrap().rpc().clone();
    let method = request["tag"].as_str().unwrap().to_owned();
    let (caller, payload) = (rpc.clone(), request["payload"].clone());
    let call = tokio::spawn(async move { caller.call(&method, payload).await });
    let (id, payload) = socket.request(request["tag"].as_str().unwrap()).await;
    assert_eq!(payload, request["payload"]);
    socket.exit(&id, exit["exit"].clone()).await;
    assert_eq!(within(call).await.unwrap().unwrap(), exit["exit"]["value"]);

    let call = tokio::spawn(async move { rpc.call("server.probe", json!({})).await });
    socket.request("server.probe").await;
    drop(socket);
    assert_eq!(within(call).await.unwrap(), Err(RpcError::Disconnected));
}

#[tokio::test]
async fn reconnects_after_the_socket_drops() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes.until(|| connection.session().is_some()).await;
    let first = connection.state().generation;
    drop(socket);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes
        .until(|| {
            connection.status() == ConnectionStatus::Connected
                && connection.state().generation > first
        })
        .await;
    // A ticket works once, so each socket needs its own.
    assert_eq!(server.requests(TICKET).len(), 2);
}

#[tokio::test]
async fn a_bad_token_waits_for_a_new_one() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, "wrong", &changes);
    changes
        .until(|| {
            matches!(
                connection.status(),
                ConnectionStatus::AuthenticationNeeded { .. }
            )
        })
        .await;
    assert_eq!(
        connection.status(),
        ConnectionStatus::AuthenticationNeeded {
            reason: "The environment credential is invalid.".to_owned()
        }
    );
    // No retry is scheduled, so only a signal starts another attempt.
    assert_eq!(connection.state().retry_at, None);
    assert_eq!(server.requests(TICKET).len(), 1);
    connection.set_token(AccessToken::new(TOKEN));
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes
        .until(|| connection.status() == ConnectionStatus::Connected)
        .await;
    assert_eq!(server.requests(TICKET).len(), 2);
}

#[tokio::test]
async fn an_unreachable_server_is_offline_with_a_reason_and_a_retry_time() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let changes = Changes::new();
    let connection = connect(&address, TOKEN, &changes);
    changes
        .until(|| matches!(connection.status(), ConnectionStatus::Offline { .. }))
        .await;
    let ConnectionStatus::Offline {
        reason,
        retry_at_ms,
    } = connection.status()
    else {
        panic!("not offline");
    };
    assert!(
        reason.starts_with(&format!(
            "Failed to fetch remote environment endpoint {address}/"
        )),
        "{reason}"
    );
    assert!(retry_at_ms.is_some());
    connection.disconnect();
    changes
        .until(|| connection.status() == ConnectionStatus::Disconnected)
        .await;
}

#[tokio::test]
async fn refuses_another_protocol_version_and_another_environment() {
    let server = FakeServer::start(|request| {
        (request.path() == "/.well-known/t3/environment").then(|| {
            let mut descriptor = descriptor();
            descriptor["orchestrationProtocolVersion"] = json!(3);
            (200, descriptor)
        })
    })
    .await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    changes
        .until(|| matches!(connection.status(), ConnectionStatus::Offline { .. }))
        .await;
    assert_eq!(
        connection.status(),
        ConnectionStatus::Offline {
            reason: "This client is not supported by this server. Update your app or use a compatible release to connect to Test host.".to_owned(),
            retry_at_ms: None,
        }
    );

    let mut server = FakeServer::start(|_| None).await;
    let connection = connect(&server.address, TOKEN, &changes);
    let environment = json!({"environment": {"environmentId": "other"}});
    server.socket().await.configure(environment).await;
    changes
        .until(|| matches!(connection.status(), ConnectionStatus::Offline { .. }))
        .await;
    let ConnectionStatus::Offline { reason, .. } = connection.status() else {
        panic!("not offline");
    };
    assert!(reason.contains("(other, not <ID:1>)"), "{reason}");
}

#[tokio::test]
async fn a_socket_that_died_during_sleep_is_replaced() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut asleep = server.socket().await;
    asleep.configure(json!({})).await;
    changes.until(|| connection.session().is_some()).await;
    // The host answers HTTP, but nothing answers the probe on this socket.
    connection.wake(ConnectionWakeup::ApplicationActiveLong);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes
        .until(|| {
            connection.status() == ConnectionStatus::Connected && connection.state().generation == 2
        })
        .await;
}

#[tokio::test]
async fn a_healthy_socket_survives_a_wakeup_and_an_offline_report() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = server.socket().await;
    socket.configure(json!({})).await;
    changes.until(|| connection.session().is_some()).await;
    connection.set_network(NetworkStatus::Offline);
    connection.retry_now();
    let (id, _) = socket.request("server.probe").await;
    socket
        .exit(
            &id,
            json!({"_tag": "Success", "value": {"serverTime": "2031-01-01T00:00:00.000Z"}}),
        )
        .await;
    within(async {
        while connection.server_now_ms() < 1_924_992_000_000.0 - 1_000.0 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    // A second probe on the same socket shows the first answer kept it.
    connection.wake(ConnectionWakeup::ApplicationActiveLong);
    let (id, _) = socket.request("server.probe").await;
    socket
        .exit(&id, json!({"_tag": "Success", "value": {}}))
        .await;
    assert_eq!(connection.state().generation, 1);
}

#[tokio::test]
async fn later_config_events_are_merged_into_the_held_config() {
    let mut server = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = connect(&server.address, TOKEN, &changes);
    let mut socket = server.socket().await;
    let (id, _) = socket.request("subscribeServerConfig").await;
    let environment = json!({"environmentId": descriptor()["environmentId"]});
    let config = json!({"environment": environment, "settings": {"a": 1}, "providers": [],
        "inferenceServers": ["kept"], "cwd": "/here"});
    socket
        .chunk(
            &id,
            json!([{"version": 1, "type": "snapshot", "config": config}]),
        )
        .await;
    changes
        .until(|| connection.status() == ConnectionStatus::Connected)
        .await;
    let session = connection.session().unwrap();
    let first = session.server_config().unwrap();

    let event = |kind: &str, payload| json!({"version": 1, "type": kind, "payload": payload});
    socket
        .chunk(
            &id,
            json!([event("settingsUpdated", json!({"settings": {"a": 2}}))]),
        )
        .await;
    changes
        .until(|| session.server_config().unwrap()["settings"]["a"] == 2)
        .await;
    socket
        .chunk(
            &id,
            json!([event(
                "providerStatuses",
                json!({"providers": [{"instanceId": "x"}]})
            )]),
        )
        .await;
    changes
        .until(|| session.server_config().unwrap()["providers"][0]["instanceId"] == "x")
        .await;
    let merged = session.server_config().unwrap();
    assert_eq!(merged["settings"]["a"], 2);
    assert_eq!(merged["inferenceServers"], json!(["kept"]));
    assert_eq!(merged["cwd"], "/here");
    assert_eq!(first["settings"]["a"], 1);
}

fn pairing(address: &str, environment_id: Option<&str>) -> PairingRequest {
    PairingRequest {
        address: address.to_owned(),
        code: "ONE-TIME".to_owned(),
        environment_id: environment_id.map(str::to_owned),
        client_label: "Test client".to_owned(),
    }
}

#[tokio::test]
async fn pairing_trades_the_code_for_a_session() {
    let server = FakeServer::start(|request| {
        (request.path() == "/oauth/token").then(|| {
            let answer = json!({"access_token": TOKEN, "token_type": "Bearer"});
            (200, answer)
        })
    })
    .await;
    let paired = pair(pairing(&server.address, Some(support::ENVIRONMENT)))
        .await
        .unwrap();
    assert_eq!(paired.environment_id, support::ENVIRONMENT);
    assert_eq!(paired.label, "Test host");
    assert_eq!(paired.token.expose(), TOKEN);
    assert_eq!(server.requests("/oauth/token").len(), 1);
}

#[tokio::test]
async fn pairing_keeps_the_code_from_another_machine() {
    let server = FakeServer::start(|_| None).await;
    let error = pair(pairing(&server.address, Some("environment-other")))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        PairingError::DifferentMachine("Test host".to_owned())
    );
    assert!(server.requests("/oauth/token").is_empty());
}

#[tokio::test]
async fn a_refused_code_is_not_in_the_error() {
    let server = FakeServer::start(|request| {
        (request.path() == "/oauth/token").then(|| {
            let answer =
                json!({"_tag": "EnvironmentAuthInvalidError", "reason": "invalid_credential"});
            (401, answer)
        })
    })
    .await;
    let error = pair(pairing(&server.address, None)).await.unwrap_err();
    assert!(!error.to_string().contains("ONE-TIME"));
}

const DESCRIPTOR: &str = "/.well-known/t3/environment";

fn with_standby(first: &str, standby: &str, changes: &Changes) -> Connection {
    Connection::open_with_standby(
        &tokio::runtime::Handle::current(),
        ConnectionOptions {
            address: first.to_owned(),
            token: AccessToken::new(TOKEN),
            environment_id: Some(ENVIRONMENT.to_owned()),
            on_change: changes.callback(),
        },
        vec![StandbyRoute {
            address: standby.to_owned(),
            token: AccessToken::new(TOKEN),
        }],
    )
    .unwrap()
}

#[tokio::test]
async fn a_standby_route_is_used_until_the_first_one_answers_again() {
    let is_up = Arc::new(AtomicBool::new(false));
    let up = Arc::clone(&is_up);
    let mut first = FakeServer::start(move |request| {
        (request.path() == DESCRIPTOR && !up.load(Ordering::Relaxed)).then(|| (503, json!(null)))
    })
    .await;
    let mut standby = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = with_standby(&first.address, &standby.address, &changes);
    let mut socket = standby.socket().await;
    socket.configure(json!({})).await;
    changes
        .until(|| connection.status() == ConnectionStatus::Connected)
        .await;
    assert_eq!(connection.address(), standby.address);
    assert!(first.requests(TICKET).is_empty());

    is_up.store(true, Ordering::Relaxed);
    drop(socket);
    let mut socket = first.socket().await;
    socket.configure(json!({})).await;
    changes
        .until(|| connection.status() == ConnectionStatus::Connected)
        .await;
    assert_eq!(connection.address(), first.address);
}

#[tokio::test]
async fn connects_over_an_answering_route_without_waiting_for_a_silent_one() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    let mut answering = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = with_standby(&silent_address, &answering.address, &changes);
    let _socket = tokio::time::timeout(Duration::from_secs(2), async {
        let mut socket = answering.socket().await;
        socket.configure(json!({})).await;
        changes
            .until(|| connection.status() == ConnectionStatus::Connected)
            .await;
        socket
    })
    .await
    .expect("waited for the silent route's timeout");
    assert_eq!(connection.address(), answering.address);
}

#[tokio::test]
async fn keeps_a_preferred_route_that_answers_within_its_head_start() {
    let mut first = FakeServer::start_delayed(|request| {
        (request.path() == DESCRIPTOR).then(|| (200, descriptor(), Duration::from_millis(120)))
    })
    .await;
    let second = FakeServer::start(|_| None).await;
    let changes = Changes::new();
    let connection = with_standby(&first.address, &second.address, &changes);
    let _socket = tokio::time::timeout(Duration::from_secs(2), async {
        let mut socket = first.socket().await;
        socket.configure(json!({})).await;
        changes
            .until(|| connection.status() == ConnectionStatus::Connected)
            .await;
        socket
    })
    .await
    .expect("preferred route answered within its head start");
    assert_eq!(connection.address(), first.address);
    assert!(second.requests(TICKET).is_empty());
}

#[tokio::test]
async fn a_route_to_another_machine_never_gets_the_token() {
    let first =
        FakeServer::start(|request| (request.path() == DESCRIPTOR).then(|| (503, json!(null))))
            .await;
    let other = FakeServer::start(|request| {
        (request.path() == DESCRIPTOR).then(|| {
            let mut other = descriptor();
            other["environmentId"] = json!("another");
            (200, other)
        })
    })
    .await;
    let changes = Changes::new();
    let connection = with_standby(&first.address, &other.address, &changes);
    changes
        .until(|| matches!(connection.status(), ConnectionStatus::Offline { .. }))
        .await;
    assert!(!other.requests(DESCRIPTOR).is_empty());
    assert!(other.requests(TICKET).is_empty());
    assert!(
        other
            .requests(DESCRIPTOR)
            .iter()
            .all(|request| request.authorization.is_none())
    );
}

#[tokio::test]
async fn a_new_address_of_a_saved_machine_keeps_its_code() {
    let server = FakeServer::start(|_| None).await;
    let saved = vec![ENVIRONMENT.to_owned()];
    assert_eq!(
        pair_new(pairing(&server.address, None), saved).await,
        Err(PairingError::AlreadySaved("Test host".to_owned()))
    );
    assert_eq!(server.requests(DESCRIPTOR).len(), 1);
    assert!(server.requests("/oauth/token").is_empty());
}
