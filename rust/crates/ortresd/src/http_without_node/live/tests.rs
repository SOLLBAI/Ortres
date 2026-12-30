//! Repeats what Node's routes answered (`rust/fixtures/golden/live_routes`), over real connections
//! and with a hub that says the same.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use axum::Router;
use axum::body::to_bytes;
use axum::extract::{ConnectInfo, FromRequestParts as _, Request as HttpRequest, State};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::device_hub::{Hosts, Hub};
use super::*;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::auth::environment_auth::{EnvironmentAuth, IssueBearerSessionInput};
use crate::auth::session_store::AuthWebSocketTicketUse;
use crate::device::device_host::{DeviceHubEndpoint, HubUpstream};
use crate::orchestrator_host_ports::host_events;

static GOLDEN: LazyLock<Value> = LazyLock::new(|| {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/live_routes/node.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
});
const LIMIT: Duration = Duration::from_secs(10);
/// For what must not happen.
const QUIET: Duration = Duration::from_millis(300);
const RECORDED_HEADERS: [&str; 12] = [
    "access-control-allow-origin",
    "cache-control",
    "clear-site-data",
    "content-security-policy",
    "content-type",
    "set-cookie",
    "www-authenticate",
    "x-content-type-options",
    "x-from-hub",
    "x-t3-tunnel-disabled",
    "x-t3-tunnel-port-refused",
    "sec-websocket-protocol",
];
const RECORDED_BY_HUB: [&str; 8] = [
    "authorization",
    "cookie",
    "dpop",
    "origin",
    "content-type",
    "x-kept",
    "x-forwarded-proto",
    "sec-websocket-protocol",
];
const HUB_ANSWER: [(&str, &str); 7] = [
    ("content-type", "text/html"),
    ("set-cookie", "upstream=1"),
    ("clear-site-data", "\"*\""),
    ("content-security-policy", "script-src *"),
    ("cache-control", "max-age=60"),
    ("x-from-hub", "yes"),
    ("access-control-allow-origin", "http://hub.test"),
];

fn recorded(headers: &HashMap<String, String>, names: &[&str]) -> Value {
    let headers = names
        .iter()
        .filter_map(|name| Some(((*name).to_owned(), json!(headers.get(*name)?))));
    Value::Object(headers.collect::<Map<_, _>>())
}

async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[derive(Default)]
struct FakeHub {
    saw: Mutex<Value>,
}

impl FakeHub {
    async fn answer(State(hub): State<Arc<Self>>, request: HttpRequest) -> Response<Body> {
        let (mut parts, body) = request.into_parts();
        let url = parts.uri.path_and_query().unwrap().to_string();
        let headers: HashMap<String, String> = parts
            .headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
            .collect();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        *hub.saw.lock().unwrap() = json!({
            "method": parts.method.as_str(),
            "url": url,
            "headers": recorded(&headers, &RECORDED_BY_HUB),
            "body": String::from_utf8(body.to_vec()).unwrap(),
        });
        if headers.contains_key("upgrade") {
            let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await;
            let upgrade = upgrade.unwrap().protocols(["one"]);
            return upgrade.on_upgrade(Self::converse);
        }
        let mut response = Response::builder();
        if url.contains("device=redirect") {
            response = response.status(302).header("location", "/elsewhere?a=1");
            return response.body(Body::empty()).unwrap();
        }
        if url.contains("device=missing") {
            response = response.status(418);
        }
        for (name, value) in HUB_ANSWER {
            response = response.header(name, value);
        }
        response.body(Body::from("frame")).unwrap()
    }

    async fn converse(mut socket: WebSocket) {
        let first = Message::Binary(vec![0x83].into());
        socket.send(first).await.unwrap();
        while let Some(Ok(message)) = socket.recv().await {
            match &message {
                Message::Text(text) if text.as_str() == "bye" => {
                    return close(socket, 4001, "hub says bye").await;
                }
                Message::Text(text) if text.as_str() == "done" => {
                    return close(socket, 1000, "").await;
                }
                Message::Text(text) if text.as_str() == "gone" => return,
                Message::Text(_) | Message::Binary(_) => socket.send(message).await.unwrap(),
                _ => {}
            }
        }
    }
}

/// What the case at hand says of this server.
#[derive(Default)]
struct Mood {
    tunnel: String,
    hub: String,
}

#[derive(Clone)]
struct FakeHosts {
    mood: Arc<Mutex<Mood>>,
    port: u16,
    dead_port: u16,
}

impl Hosts for FakeHosts {
    fn ready(&self, host_id: Option<String>) -> BoxFuture<'_, Option<Hub>> {
        let mood = self.mood.lock().unwrap().hub.clone();
        let port = if mood == "dead" {
            self.dead_port
        } else {
            self.port
        };
        let is_ready = mood != "stopped" && host_id.as_deref() != Some("gone");
        let hub = is_ready.then(|| Hub {
            host_id: host_id.unwrap_or_else(|| "local".to_owned()),
            endpoint: DeviceHubEndpoint {
                origin: format!("http://127.0.0.1:{port}"),
                token: Some("hub-token".to_owned()),
            },
            upstream: None,
        });
        let hub = hub.map(|hub| {
            if mood != "routes" {
                return hub;
            }
            Hub {
                upstream: Some(Arc::new(move |path, search| {
                    let routed = path.starts_with("/vendor/serve-sim").then(|| {
                        let search: Vec<_> = search
                            .iter()
                            .map(|(name, value)| format!("{name}={value}"))
                            .collect();
                        let search = search.join("&");
                        HubUpstream {
                            url: format!("http://127.0.0.1:{port}/routed{path}?{search}"),
                            headers: [("authorization".to_owned(), "Bearer routed".to_owned())]
                                .into(),
                            protocols: vec!["one".to_owned(), "two".to_owned()],
                        }
                    });
                    std::future::ready(Ok(routed)).boxed()
                })),
                ..hub
            }
        });
        std::future::ready(hub).boxed()
    }

    fn screenshot(&self, host_id: String, device_id: String) -> BoxFuture<'_, Option<Vec<u8>>> {
        let png = format!("png of {device_id} on {host_id}").into_bytes();
        std::future::ready((device_id != "broken").then_some(png)).boxed()
    }
}

/// Says "hi", then repeats what it hears until it is told to end.
async fn repeat(mut socket: TcpStream) {
    socket.write_all(b"hi").await.unwrap();
    let mut buffer = [0; 1024];
    while let Ok(count @ 1..) = socket.read(&mut buffer).await {
        match &buffer[..count] {
            b"end" => {
                socket.write_all(b"last").await.unwrap();
                return;
            }
            b"reset" => return,
            heard => socket.write_all(heard).await.unwrap(),
        }
    }
}

/// The routes as `proxy.rs` and `socket.rs` run them.
async fn door(
    State(doors): State<Arc<Doors>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: HttpRequest,
) -> Response<Body> {
    let (mut parts, body) = request.into_parts();
    let live = Live::of(&parts.method, parts.uri.path()).unwrap();
    let rest = if parts.headers.contains_key("upgrade") {
        let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await;
        Rest::Socket(Box::new(upgrade.unwrap()))
    } else {
        Rest::Body(body)
    };
    live.answer(&doors, peer.ip(), parts, rest).await
}

struct Client {
    session_id: String,
    token: String,
}

/// A server, whose tasks end with the test's runtime.
struct Host {
    auth: EnvironmentAuth,
    clients: HashMap<String, Client>,
    hub: Arc<FakeHub>,
    mood: Arc<Mutex<Mood>>,
    /// The feeds of settings that are followed.
    feeds: Arc<Mutex<Vec<Value>>>,
    /// By the name that stands for each in the recording.
    ports: Vec<(&'static str, u16)>,
}

impl Host {
    async fn open() -> Self {
        let routes = server().await.routes;
        let auth = routes.auth().clone();
        let mut clients = HashMap::new();
        for (name, scopes) in GOLDEN["clients"].as_object().unwrap() {
            let scopes = serde_json::from_value(scopes.clone()).unwrap();
            clients.insert(name.clone(), client(&auth, scopes).await);
        }
        let all = [
            "orchestration:read",
            "terminal:operate",
            "orchestration:operate",
            "preview:operate",
        ];
        let revoked = client(&auth, all.map(str::to_owned).to_vec()).await;
        assert!(auth.revoke_session(&revoked.session_id).await.unwrap());
        clients.insert("revoked".to_owned(), revoked);

        let hub = Arc::<FakeHub>::default();
        let (listener, hub_port) = listen().await;
        let app = Router::new()
            .fallback(FakeHub::answer)
            .with_state(Arc::clone(&hub));
        tokio::spawn(async move { axum::serve(listener, app).await });
        let (listener, echo_port) = listen().await;
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(repeat(socket));
            }
        });
        let (_, dead_port) = listen().await;

        let mood = Arc::<Mutex<Mood>>::default();
        let feeds = Arc::<Mutex<Vec<Value>>>::default();
        let node = Arc::<NodeCalls>::default();
        let (settings, followed) = (Arc::clone(&mood), Arc::clone(&feeds));
        node.answer_here(Box::new(move |tag, payload| {
            let answer = match tag {
                "orchestrationSettings" => match settings.lock().unwrap().tunnel.as_str() {
                    "unreadable" => Err(Vec::new()),
                    tunnel => Ok(json!({ "enablePreviewTunnel": tunnel != "off" })),
                },
                "orchestrationFollow" => {
                    followed.lock().unwrap().push(payload["id"].clone());
                    Ok(Value::Null)
                }
                _ => Ok(Value::Null),
            };
            Some(std::future::ready(answer).boxed())
        }));
        let (listener, own_port) = listen().await;
        let doors = Doors {
            sign_in: Answering::Ortresd(Arc::new(routes)),
            node,
            hosts: Arc::new(FakeHosts {
                mood: Arc::clone(&mood),
                port: hub_port,
                dead_port,
            }),
            own_ports: vec![own_port],
        };
        let app = Router::new().fallback(door).with_state(Arc::new(doors));
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            auth,
            clients,
            hub,
            mood,
            feeds,
            ports: vec![
                ("<HUB>", hub_port),
                ("<ECHO>", echo_port),
                ("<DEAD>", dead_port),
                ("<SELF>", own_port),
            ],
        }
    }

    fn filled(&self, text: &str) -> String {
        let ports = self.ports.iter();
        ports.fold(text.to_owned(), |text, (name, port)| {
            text.replace(name, &port.to_string())
        })
    }

    fn masked(&self, text: String) -> String {
        let ports = self.ports.iter();
        ports.fold(text, |text, (name, port)| {
            text.replace(&port.to_string(), name)
        })
    }

    async fn revoke(&self, client: &str) {
        let session_id = &self.clients[client].session_id;
        assert!(self.auth.revoke_session(session_id).await.unwrap());
    }

    /// The request of a case as it goes over the wire.
    fn request(&self, spec: &Value) -> String {
        let text = |name: &str| spec[name].as_str();
        let mut target = self.filled(text("target").unwrap());
        let mut head = String::from("host: 127.0.0.1\r\n");
        for (name, value) in spec["headers"].as_object().into_iter().flatten() {
            head += &format!("{name}: {}\r\n", value.as_str().unwrap());
        }
        match (text("as"), text("by")) {
            (None, _) => {}
            (Some("garbage"), _) => head += "authorization: Bearer garbage\r\n",
            (Some(name), None | Some("bearer")) => {
                head += &format!("authorization: Bearer {}\r\n", self.clients[name].token);
            }
            (Some(name), Some(by)) => {
                let ticket_use = (by == "media").then_some(AuthWebSocketTicketUse::Media);
                let session_id = &self.clients[name].session_id;
                let ticket = self
                    .auth
                    .issue_web_socket_ticket(session_id, None, ticket_use);
                let ticket = ticket.unwrap().ticket.value().to_owned();
                let separator = if target.contains('?') { '&' } else { '?' };
                target += &format!("{separator}wsTicket={ticket}");
            }
        }
        if spec["socket"] == true {
            head += "connection: Upgrade\r\nupgrade: websocket\r\nsec-websocket-version: 13\r\n\
                     sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
        }
        if let Some(body) = text("body") {
            head += &format!("content-length: {}\r\n", body.len());
        }
        let method = text("method").unwrap_or("GET");
        let body = text("body").unwrap_or_default();
        format!("{method} {target} HTTP/1.1\r\n{head}\r\n{body}")
    }

    async fn send(&self, spec: &Value) -> Wire {
        let port = self.ports.last().unwrap().1;
        let mut wire = Wire {
            stream: TcpStream::connect(("127.0.0.1", port)).await.unwrap(),
        };
        let request = self.request(spec);
        wire.stream.write_all(request.as_bytes()).await.unwrap();
        wire
    }

    async fn answer(&self, spec: &Value) -> Value {
        let mut wire = self.send(spec).await;
        let (status, headers) = wire.head().await;
        let recorded = recorded(&headers, &RECORDED_HEADERS);
        if status != 101 {
            let body = if spec["method"] == "HEAD" {
                String::new()
            } else {
                wire.body(&headers).await
            };
            // As the recorder put it: a trace is of one request.
            let body = match serde_json::from_str::<Value>(&body) {
                Ok(mut body) if body["traceId"].is_string() => {
                    body["traceId"] = json!("<TRACE>");
                    body.to_string()
                }
                _ => body,
            };
            let body = self.masked(body);
            return json!({ "status": status, "headers": recorded, "body": body });
        }
        let mut frames: Vec<Value> = Vec::new();
        let mut later = spec["send"].as_array().into_iter().flatten();
        loop {
            let (opcode, payload) = wire.frame().await;
            if opcode == 8 {
                let code = payload.first_chunk().map(|code| u16::from_be_bytes(*code));
                let reason = String::from_utf8(payload.into_iter().skip(2).collect()).unwrap();
                frames.push(json!({ "close": code, "reason": reason }));
                return json!({ "status": status, "headers": recorded, "frames": frames });
            }
            frames.push(json!({ "opcode": opcode, "hex": hex::encode(&payload) }));
            if let Some(next) = later.next() {
                let (kind, text) = next.as_str().unwrap().split_once(':').unwrap();
                let opcode = match kind {
                    "text" => 1,
                    "close" => 8,
                    _ => 2,
                };
                wire.write(opcode, text.as_bytes()).await;
            }
        }
    }
}

async fn client(auth: &EnvironmentAuth, scopes: Vec<String>) -> Client {
    let input = IssueBearerSessionInput {
        scopes: Some(scopes),
        ..IssueBearerSessionInput::default()
    };
    let issued = auth.issue_session(input).await.unwrap();
    Client {
        session_id: issued.session_id,
        token: issued.token.value().to_owned(),
    }
}

/// A connection on the wire, to see what no client library shows.
struct Wire {
    stream: TcpStream,
}

impl Wire {
    /// One byte at a time, so that nothing behind the line is lost.
    async fn line(&mut self) -> String {
        let mut line = Vec::new();
        while !line.ends_with(b"\r\n") {
            line.push(
                timeout(LIMIT, self.stream.read_u8())
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        String::from_utf8(line).unwrap().trim_end().to_owned()
    }

    async fn head(&mut self) -> (u16, HashMap<String, String>) {
        let status = self.line().await;
        let status = status.split(' ').nth(1).unwrap().parse().unwrap();
        let mut headers = HashMap::new();
        loop {
            let line = self.line().await;
            let Some((name, value)) = line.split_once(": ") else {
                return (status, headers);
            };
            let known = headers.insert(name.to_ascii_lowercase(), value.to_owned());
            assert_eq!(known, None, "{name}");
        }
    }

    async fn take(&mut self, length: usize) -> Vec<u8> {
        let mut bytes = vec![0; length];
        let read = timeout(LIMIT, self.stream.read_exact(&mut bytes)).await;
        read.unwrap().unwrap();
        bytes
    }

    async fn body(&mut self, headers: &HashMap<String, String>) -> String {
        let mut body = Vec::new();
        if let Some(length) = headers.get("content-length") {
            body = self.take(length.parse().unwrap()).await;
        } else if headers.contains_key("transfer-encoding") {
            loop {
                let length = usize::from_str_radix(&self.line().await, 16).unwrap();
                body.extend(self.take(length).await);
                assert_eq!(self.line().await, "");
                if length == 0 {
                    break;
                }
            }
        }
        String::from_utf8(body).unwrap()
    }

    /// Short frames are all that the tests need.
    async fn frame(&mut self) -> (u8, Vec<u8>) {
        let head = self.take(2).await;
        assert!(head[1] <= 125);
        (head[0] & 0x0f, self.take(usize::from(head[1])).await)
    }

    async fn write(&mut self, opcode: u8, payload: &[u8]) {
        let length = u8::try_from(payload.len()).unwrap();
        let mut frame = vec![0x80 | opcode, 0x80 | length, 0, 0, 0, 0];
        frame.extend(payload);
        self.stream.write_all(&frame).await.unwrap();
    }

    /// Fails unless the server ends the connection, without a word.
    async fn is_cut_off(&mut self) {
        let mut byte = [0];
        let read = timeout(LIMIT, self.stream.read(&mut byte)).await.unwrap();
        // Windows can report the end as a reset.
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    }

    async fn stays_open(&mut self) {
        let mut byte = [0];
        let read = timeout(QUIET, self.stream.read(&mut byte)).await;
        assert!(read.is_err(), "{read:?}");
    }
}

#[tokio::test]
async fn answers_as_node_did() {
    let host = Host::open().await;
    let cases = GOLDEN["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 246);
    for case in cases {
        let spec = &case["request"];
        let of_case = |name: &str| spec[name].as_str().unwrap_or_default().to_owned();
        *host.mood.lock().unwrap() = Mood {
            tunnel: of_case("tunnel"),
            hub: of_case("hub"),
        };
        host.hub.saw.lock().unwrap().take();
        let answer = timeout(LIMIT, host.answer(spec)).await;
        let answer = answer.unwrap_or_else(|_| panic!("no answer to {spec}"));
        let saw = host.masked(host.hub.saw.lock().unwrap().to_string());
        let saw: Value = serde_json::from_str(&saw).unwrap();
        let expected = without_tabs(&case["answer"]);
        assert_eq!((&answer, &saw), (&expected, &case["hub"]), "{spec}");
    }
}

/// What Node says of a tab that is gone, and what this server says of every tab.
const TABS: [(&str, &str); 2] = [
    ("tab closed", "Browser tabs on the server need Node"),
    (
        "The page's file picker is no longer open.",
        "Browser tabs on the server need Node, and this Ortres server runs without it.",
    ),
];

fn without_tabs(answer: &Value) -> Value {
    let mut answer = answer.clone();
    for place in ["/body", "/frames/0/reason"] {
        let Some(text) = answer.pointer_mut(place) else {
            continue;
        };
        if let Some((_, here)) = TABS.iter().find(|(of_node, _)| text == of_node) {
            *text = json!(here);
        }
    }
    answer
}

/// A tunnel that has passed its first bytes.
async fn tunnel(host: &Host, client: &str) -> Wire {
    let target = "/api/preview/tunnel?port=<ECHO>";
    let spec = json!({ "target": target, "socket": true, "as": client });
    let mut wire = host.send(&spec).await;
    assert_eq!(wire.head().await.0, 101);
    assert_eq!(wire.frame().await, (2, b"hi".to_vec()));
    wire
}

#[tokio::test]
async fn cuts_a_tunnel_off_once_it_is_switched_off() {
    let host = Host::open().await;
    let mut wire = tunnel(&host, "terminal").await;
    let feed = host.feeds.lock().unwrap().first().cloned().unwrap();
    let tell = || {
        let told = host_events::receive(json!({ "id": feed, "value": null, "ended": false }));
        assert_eq!(told.unwrap(), true);
    };
    // Another setting.
    tell();
    wire.stays_open().await;
    host.mood.lock().unwrap().tunnel = "off".to_owned();
    tell();
    wire.is_cut_off().await;
}

#[tokio::test]
async fn cuts_a_client_off_once_its_session_is_revoked() {
    let host = Host::open().await;
    let mut wire = tunnel(&host, "terminal").await;
    let mut kept = tunnel(&host, "terminal").await;
    let target = "/api/device-hub/vendor/serve-emu/ws";
    let spec = json!({ "target": target, "socket": true, "as": "operator" });
    let mut hub = host.send(&spec).await;
    assert_eq!(hub.head().await.0, 101);
    assert_eq!(hub.frame().await, (2, vec![0x83]));

    host.revoke("operator").await;
    hub.is_cut_off().await;
    kept.stays_open().await;
    host.revoke("terminal").await;
    wire.is_cut_off().await;
    kept.is_cut_off().await;
}

#[test]
fn takes_only_its_own_requests() {
    let of = |method: Method, path: &str| Live::of(&method, path);
    assert_eq!(of(Method::GET, "/api/preview/tunnel"), Some(Live::Tunnel));
    assert_eq!(of(Method::POST, "/api/preview/tunnel"), None);
    assert_eq!(of(Method::GET, "/api/preview/tunnel/a"), None);
    let upload = "/api/preview-stream/upload";
    assert_eq!(of(Method::POST, upload), Some(Live::PreviewStream));
    assert_eq!(of(Method::POST, "/api/preview-stream/ws"), None);
    assert_eq!(of(Method::GET, "/api/preview-streams"), None);
    assert_eq!(of(Method::PUT, "/api/device-hub/a"), Some(Live::DeviceHub));
    assert_eq!(of(Method::OPTIONS, "/api/device-hub/a"), None);
    assert_eq!(of(Method::GET, "/api/device-hubs/a"), None);
    assert_eq!(of(Method::GET, "/ws/voice"), Some(Live::Voice));
    assert_eq!(of(Method::POST, "/ws/voice"), None);
    assert_eq!(of(Method::GET, "/ws/voice/a"), None);
}
