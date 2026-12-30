//! `MilestoneEvents.test.ts` through `/mcp` of a server without Node.

use std::sync::Arc;

use axum::body::{BodyDataStream, to_bytes};
use pretty_assertions::assert_eq;

use super::*;
use crate::auth::environment_auth::http_routes::AuthRoutes;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::auth::environment_auth::{IssueMcpClientSessionInput, IssuedMcpClientSession};
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::mcp::event_webhooks::tests::{Receiver, SECRET, Time};
use crate::mcp::stateless::McpEvents;
use crate::milestones::milestone_hub::{self, MilestoneHub};

/// A server without Node with a client that signed in, and its own hub.
struct Events {
    door: Door,
    hub: MilestoneHub,
    time: Time,
    routes: Arc<AuthRoutes>,
    session: IssuedMcpClientSession,
    client: String,
}

fn milestone(id: &str) -> Value {
    json!({
        "id": id,
        "type": "thread.run_settled",
        "occurredAt": "2026-03-01T10:00:00.000Z",
        "projectId": "project-1",
        "threadId": "thread-1",
        "parentThreadId": null,
        "isSubagentChild": false,
    })
}

impl Events {
    async fn new() -> Self {
        let routes = server().await.routes;
        let session = IssueMcpClientSessionInput {
            label: "Bot".to_owned(),
            access: AuthMcpClientAccess::FullAccess,
            peer_link: false,
            client: json!({}),
            approved_at_revocation_count: None,
        };
        let session = routes.auth().issue_mcp_client_session(session).await;
        let session = session.unwrap();
        let routes = Arc::new(routes);
        let time = Time::default();
        let hub = milestone_hub::make(time.clock());
        let mut door = Door::alone();
        door.sign_in = Answering::Ortresd(Arc::clone(&routes));
        let hosts = ["127.0.0.1".to_owned()];
        door.endpoint.events = McpEvents::for_test(hub.clone(), time.clock(), time.sleep(), &hosts);
        let client = session.token.value().to_owned();
        Self {
            door,
            hub,
            time,
            routes,
            session,
            client,
        }
    }

    /// A request of the stateless revision, with its headers.
    async fn send(&self, token: &str, method: &str, params: Value) -> Response<Body> {
        let name = params["name"].as_str().map(str::to_owned);
        self.send_named(token, method, params, name.as_deref())
            .await
    }

    async fn send_named(
        &self,
        token: &str,
        method: &str,
        mut params: Value,
        name: Option<&str>,
    ) -> Response<Body> {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let body = json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params });
        let bearer = format!("Bearer {token}");
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("host", "localhost"),
            ("authorization", bearer.as_str()),
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", method),
        ];
        headers.extend(name.map(|name| ("mcp-name", name)));
        let forward = |_: Parts, _: Body| -> BoxFuture<'static, Response<Body>> {
            panic!("nothing goes to Node")
        };
        self.door
            .serve(Method::POST, &headers, &body.to_string(), &forward)
            .await
    }

    /// Any request of the client with the version header of this revision.
    async fn post(&self, body: &Value, more: &[(&str, &str)]) -> Response<Body> {
        let bearer = format!("Bearer {}", self.client);
        let mut headers = vec![
            ("content-type", "application/json"),
            ("accept", "application/json, text/event-stream"),
            ("host", "localhost"),
            ("authorization", bearer.as_str()),
            ("mcp-protocol-version", "2026-07-28"),
        ];
        headers.extend_from_slice(more);
        let forward = |_: Parts, _: Body| -> BoxFuture<'static, Response<Body>> {
            panic!("nothing goes to Node")
        };
        self.door
            .serve(Method::POST, &headers, &body.to_string(), &forward)
            .await
    }

    async fn ask(&self, token: &str, method: &str, params: Value) -> (u16, Value) {
        answer(self.send(token, method, params).await).await
    }

    async fn result(&self, method: &str, params: Value) -> Value {
        let (status, mut answer) = self.ask(&self.client, method, params).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["error"], Value::Null, "{answer}");
        answer["result"].take()
    }

    async fn error(&self, token: &str, method: &str, params: Value) -> Value {
        self.ask(token, method, params).await.1["error"].take()
    }

    async fn stream(&self, params: Value) -> Frames {
        let response = self.send(&self.client, "events/stream", params).await;
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        Frames(response.into_body().into_data_stream())
    }
}

async fn answer(response: Response<Body>) -> (u16, Value) {
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();
    let text = text.strip_prefix("data: ").unwrap_or(&text).trim();
    (status, serde_json::from_str(text).unwrap_or(Value::Null))
}

struct Frames(BodyDataStream);

impl Frames {
    async fn next(&mut self) -> Value {
        let bytes = self.0.next().await.unwrap().unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        serde_json::from_str(text.strip_prefix("data: ").unwrap()).unwrap()
    }
}

fn listed_names(result: &Value) -> Vec<&str> {
    let events = result["events"].as_array().unwrap().iter();
    events
        .map(|event| event["name"].as_str().unwrap())
        .collect()
}

const THREAD_TYPES: [&str; 6] = [
    "thread.run_settled",
    "thread.needs_input",
    "thread.input_resolved",
    "thread.guest_request",
    "thread.guest_request_resolved",
    "pr.watch_wake",
];

#[tokio::test]
async fn advertises_the_extension_and_lists_the_types_to_outside_clients_only() {
    let events = Events::new().await;
    let discovered = events.result("server/discover", json!({})).await;
    assert_eq!(
        discovered["capabilities"]["extensions"],
        json!({ "io.modelcontextprotocol/events": {} })
    );
    assert_eq!(discovered["capabilities"]["events"], json!({}));
    assert_eq!(
        discovered["supportedVersions"],
        json!(["2025-06-18", "2026-07-28"])
    );

    let listed = events.result("events/list", json!({})).await;
    assert_eq!(listed_names(&listed), THREAD_TYPES);
    for event in listed["events"].as_array().unwrap() {
        assert_eq!(event["delivery"], json!(["poll", "push", "webhook"]));
    }
    let (_, agent) = events.ask("agent", "events/list", json!({})).await;
    assert_eq!(agent["result"]["events"], json!([]));
    let (_, on) = events.ask("host-workflows", "events/list", json!({})).await;
    assert_eq!(listed_names(&on["result"]).len(), 12);

    let workflow = json!({ "name": "workflow.run_ended" });
    let error = events.error(&events.client, "events/poll", workflow).await;
    assert_eq!(error["code"], -32023);
    assert_eq!(error["data"], json!({ "kind": "event" }));

    // Its tools stay within reach of a client that takes this revision.
    let tools = events.result("tools/list", json!({})).await;
    assert!(!tools["tools"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn keeps_a_thread_token_to_its_sessions_for_the_rest() {
    let events = Events::new().await;
    let (status, refused) = events.ask("agent", "server/discover", json!({})).await;
    assert!(
        status != 200 || refused["error"] != Value::Null,
        "{refused}"
    );
    let error = events
        .error(
            "agent",
            "events/poll",
            json!({ "name": "thread.run_settled" }),
        )
        .await;
    assert_eq!(error["code"], -32023);
}

#[tokio::test]
async fn polls_from_now_pages_forward_and_says_when_it_cut() {
    let events = Events::new().await;
    events.hub.publish(milestone("before"));
    let poll = async |more: Value| {
        let mut params = json!({ "name": "thread.run_settled" });
        params
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        events.result("events/poll", params).await
    };
    let ids = |result: &Value| -> Vec<String> {
        let events = result["events"].as_array().unwrap().iter();
        events
            .map(|event| event["data"]["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let first = poll(json!({})).await;
    assert_eq!(ids(&first), Vec::<String>::new());
    assert_eq!(first["nextPollMs"], 30_000);
    for id in ["a", "b", "c"] {
        events.hub.publish(milestone(id));
    }
    let one = poll(json!({ "cursor": first["cursor"], "maxEvents": 1 })).await;
    assert_eq!(
        (ids(&one), one["hasMore"].clone()),
        (vec!["a".to_owned()], json!(true))
    );
    let event_id = one["events"][0]["eventId"].as_str().unwrap();
    assert!(
        event_id.starts_with("evt_") && event_id.len() == 26,
        "{event_id}"
    );
    let rest = poll(json!({ "cursor": one["cursor"] })).await;
    assert_eq!(ids(&rest), ["b", "c"]);

    let behind = poll(json!({ "cursor": "previous-boot.3" })).await;
    assert_eq!(ids(&behind), ["before", "a", "b", "c"]);
    assert_eq!(behind["truncated"], true);

    events.time.advance(10 * 60_000);
    let mut fresh = milestone("fresh");
    fresh["occurredAt"] = json!(crate::iso::format(events.time.now() as f64));
    events.hub.publish(fresh);
    let aged = poll(json!({ "cursor": first["cursor"], "maxAgeMs": 60_000 })).await;
    assert_eq!(
        (ids(&aged), aged["truncated"].clone()),
        (vec!["fresh".to_owned()], json!(true))
    );
}

#[tokio::test]
async fn refuses_in_the_words_node_does() {
    let events = Events::new().await;
    let poll = |name: &str| json!({ "name": name });
    for (name, sent) in [(Some("thread.needs_input"), true), (None, false)] {
        let params = poll("thread.run_settled");
        let response = events
            .send_named(&events.client, "events/poll", params, name)
            .await;
        let (status, answer) = answer(response).await;
        assert_eq!(
            (status, answer["error"]["code"].clone()),
            (400, json!(-32020)),
            "{sent}"
        );
    }
    let bad = json!({ "name": "thread.run_settled", "arguments": { "projectIds": ["  "] } });
    let error = events.error(&events.client, "events/poll", bad).await;
    assert_eq!(error["code"], -32602);
    assert_eq!(
        error["message"],
        "Expected a non-blank string\n  at [\"projectIds\"][0]"
    );
    let zero = json!({ "name": "thread.run_settled", "maxEvents": 0 });
    let error = events.error(&events.client, "events/poll", zero).await;
    assert_eq!(error["message"], "Invalid method parameters");
    let error = events
        .error(&events.client, "events/poll", poll("thread.nope"))
        .await;
    assert_eq!(error["message"], "Event 'thread.nope' not found");

    let subscribe = json!({
        "name": "thread.run_settled",
        "delivery": { "url": "https://example.invalid/", "secret": SECRET },
    });
    let error = events
        .error("host", "events/subscribe", subscribe.clone())
        .await;
    assert_eq!(error["code"], -32024);
    let error = events.error("agent", "events/subscribe", subscribe).await;
    assert_eq!(error["code"], -32023);
    let unsubscribe = json!({
        "name": "thread.run_settled",
        "delivery": { "url": "https://example.invalid/" },
    });
    let error = events
        .error(&events.client, "events/unsubscribe", unsubscribe)
        .await;
    assert_eq!(error["data"], json!({ "kind": "subscription" }));
    let (status, error) = events.ask(&events.client, "ping", json!({})).await;
    assert_eq!(
        (status, error["error"]["code"].clone()),
        (404, json!(-32601))
    );
}

#[tokio::test]
async fn streams_what_happens_after_it_says_it_is_live() {
    let events = Events::new().await;
    let params = json!({ "name": "thread.run_settled", "heartbeatMs": 5_000 });
    let mut frames = events.stream(params).await;
    let active = frames.next().await;
    assert_eq!(active["method"], "notifications/events/active");
    assert_eq!(
        active["params"]["_meta"],
        json!({ "io.modelcontextprotocol/subscriptionId": 7 })
    );
    assert_eq!(active["params"]["heartbeatMs"], 5_000);
    assert_eq!(active["params"]["truncated"], false);
    events.hub.publish(milestone("a"));
    let event = frames.next().await;
    assert_eq!(event["method"], "notifications/events/event");
    assert_eq!(event["params"]["name"], "thread.run_settled");
    assert_eq!(event["params"]["data"], milestone("a"));
    events.time.pass_to_sleeper(5_000).await;
    let heartbeat = frames.next().await;
    assert_eq!(heartbeat["method"], "notifications/events/heartbeat");
    assert_eq!(heartbeat["params"]["cursor"], event["params"]["cursor"]);

    events.hub.publish(milestone("b"));
    let params = json!({ "name": "thread.run_settled", "cursor": "previous-boot.1" });
    let mut replayed = events.stream(params).await;
    assert_eq!(replayed.next().await["params"]["truncated"], true);
    assert_eq!(replayed.next().await["params"]["data"]["id"], "a");
    assert_eq!(replayed.next().await["params"]["data"]["id"], "b");
}

#[tokio::test]
async fn ends_a_stream_and_a_webhook_of_a_revoked_client() {
    let events = Events::new().await;
    let mut receiver = Receiver::listen().await;
    let subscribe = json!({
        "name": "thread.run_settled",
        "delivery": { "url": receiver.url, "secret": SECRET },
    });
    let subscribed = events.result("events/subscribe", subscribe).await;
    assert!(subscribed["id"].as_str().unwrap().starts_with("sub_"));
    receiver.next().await;
    events.hub.publish(milestone("a"));
    assert_eq!(receiver.next().await.json()["data"]["id"], "a");

    let mut frames = events.stream(json!({ "name": "thread.run_settled" })).await;
    assert_eq!(frames.next().await["method"], "notifications/events/active");
    let revoked = events.routes.auth();
    assert!(
        revoked
            .revoke_mcp_client_token(events.session.token.value())
            .await
            .unwrap()
    );
    let terminated = frames.next().await;
    assert_eq!(terminated["method"], "notifications/events/terminated");
    assert_eq!(terminated["params"]["error"]["code"], -32024);
    let ended = frames.next().await;
    assert_eq!(ended["id"], 7);
    assert_eq!(ended["result"]["resultType"], "complete");
    assert!(frames.0.next().await.is_none());
    assert_eq!(receiver.next().await.json()["type"], "terminated");

    let (status, _) = events.ask(&events.client, "events/list", json!({})).await;
    assert_eq!(status, 401);
}

fn hook(url: &str) -> Value {
    json!({ "url": url, "secret": SECRET })
}

#[tokio::test]
async fn replays_to_a_webhook_no_older_than_it_asks() {
    let events = Events::new().await;
    let mut receiver = Receiver::listen().await;
    events.hub.publish(milestone("old"));
    events.time.advance(10 * 60_000);
    let mut fresh = milestone("fresh");
    fresh["occurredAt"] = json!(crate::iso::format(events.time.now() as f64));
    events.hub.publish(fresh);

    let subscribe = json!({
        "name": "thread.run_settled",
        "delivery": hook(&receiver.url),
        "cursor": "previous-boot.1",
        "maxAgeMs": 60_000,
    });
    let subscribed = events.result("events/subscribe", subscribe.clone()).await;
    assert_eq!(subscribed["truncated"], true);
    receiver.next().await;
    assert_eq!(receiver.next().await.json()["data"]["id"], "fresh");

    for (key, value) in [
        ("maxAgeMs", json!(-1)),
        ("maxAgeMs", json!(1.5)),
        ("ttlMs", json!(-1)),
        ("ttlMs", json!(1.5)),
    ] {
        let mut refused = subscribe.clone();
        refused[key] = value;
        let error = events
            .error(&events.client, "events/subscribe", refused)
            .await;
        assert_eq!(error["message"], "Invalid method parameters", "{key}");
    }
}

#[tokio::test]
async fn tells_a_refused_tool_call_in_its_result() {
    let events = Events::new().await;
    let tools = events.result("tools/list", json!({})).await;
    let name = tools["tools"][0]["name"].as_str().unwrap().to_owned();
    let call = json!({ "name": name, "arguments": { "not_an_argument": 1 } });
    let result = events.result("tools/call", call).await;
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Unknown argument"), "{text}");

    let call = json!({ "name": "nope", "arguments": {} });
    let error = events.error(&events.client, "tools/call", call).await;
    assert_eq!(error["message"], "Tool 'nope' not found");
}

#[tokio::test]
async fn ignores_the_session_header_of_a_stateless_request() {
    let events = Events::new().await;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "events/list",
        "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        } },
    });
    let more = [
        ("mcp-method", "events/list"),
        ("mcp-session-id", "of-before"),
    ];
    let (status, answered) = answer(events.post(&body, &more).await).await;
    assert_eq!(status, 200);
    assert_eq!(listed_names(&answered["result"]), THREAD_TYPES);
}

#[tokio::test]
async fn opens_a_session_for_an_initialize_that_claims_no_version() {
    let events = Events::new().await;
    let body: Value = serde_json::from_str(OPEN).unwrap();
    let response = events.post(&body, &[]).await;
    assert_eq!(response.status(), 200);
    assert!(response.headers().contains_key(SESSION_HEADER));
    assert_eq!(response.headers()[VERSION_HEADER], "2025-06-18");
}

#[tokio::test]
async fn subscribes_without_an_mcp_name_but_not_with_a_wrong_one() {
    let events = Events::new().await;
    let receiver = Receiver::listen().await;
    let subscribe = json!({ "name": "thread.run_settled", "delivery": hook(&receiver.url) });
    let wrong = events.send_named(
        &events.client,
        "events/subscribe",
        subscribe.clone(),
        Some("thread.needs_input"),
    );
    let (status, refused) = answer(wrong.await).await;
    assert_eq!(
        (status, refused["error"]["code"].clone()),
        (400, json!(-32020))
    );
    let without = events.send_named(&events.client, "events/subscribe", subscribe, None);
    let (status, subscribed) = answer(without.await).await;
    assert_eq!(status, 200);
    assert!(
        subscribed["result"]["id"]
            .as_str()
            .unwrap()
            .starts_with("sub_")
    );
}

#[tokio::test]
async fn refuses_bad_arguments_before_it_contacts_the_endpoint() {
    let events = Events::new().await;
    let mut receiver = Receiver::listen().await;
    let subscribe = json!({
        "name": "thread.run_settled",
        "arguments": { "projectIds": "a" },
        "delivery": hook(&receiver.url),
    });
    let error = events
        .error(&events.client, "events/subscribe", subscribe)
        .await;
    assert_eq!(error["code"], -32602);
    assert!(receiver.got.try_recv().is_err());
}
