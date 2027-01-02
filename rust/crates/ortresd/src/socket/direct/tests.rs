//! Repeats what Node's route did (`rust/fixtures/golden/socket_route`), over real connections.

use std::convert::Infallible;
use std::path::Path;
use std::pin::Pin;
use std::sync::LazyLock;
use std::task::{Context, Poll};

use axum::extract::{ConnectInfo, FromRequestParts as _, Request, State};
use futures::channel::mpsc;
use futures::{StreamExt as _, stream};
use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::*;
use crate::auth::environment_auth::IssueBearerSessionInput;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::project::project_service::test_fixture::{git, temp_directory};
use crate::rpc_scopes::RPC_REQUIRED_SCOPES;
use crate::server_git_workflow::testkit::vcs_state;

static GOLDEN: LazyLock<Value> = LazyLock::new(|| {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/socket_route/node.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
});
const RECORDED_HEADERS: [&str; 5] = [
    "access-control-allow-origin",
    "cache-control",
    "content-type",
    "sec-websocket-protocol",
    "www-authenticate",
];
const LIMIT: Duration = Duration::from_secs(10);
/// For what must not happen.
const QUIET: Duration = Duration::from_millis(300);

/// The route as `handle` runs it, with a router of its own.
struct Door {
    sign_in: Answering,
    settings: SettingsSource,
    has_identity: bool,
    vcs: Arc<VcsState>,
}

/// Methods that hand back, at once and midway, and one that takes other payloads.
fn router() -> Router {
    Router::new()
        .unary("server.getSettings", |_, _| {
            async { Err(methods::hand_back()) }.boxed()
        })
        .stream("subscribeServerLifecycle", |_, _| {
            stream::iter([Ok(vec![json!(1)]), Err(methods::hand_back())]).boxed()
        })
        .unary("projects.readFile", |_, _| async { Ok(json!(1)) }.boxed())
}

async fn answer(
    State(door): State<Arc<Door>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response<Body> {
    let (mut parts, _) = request.into_parts();
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &())
        .await
        .unwrap();
    let identity = async {
        door.has_identity
            .then(|| ServerIdentity::new(&[7; 32], "environment").unwrap())
    };
    match admit(&door.sign_in, &door.settings, identity, peer, &parts).await {
        Ok(admitted) => {
            let router = access::routes(router(), &admitted.client, &admitted.auth);
            let router = refresh_branch(router, &admitted.client, Arc::clone(&door.vcs));
            admitted.open(&parts, upgrade, router).await
        }
        Err(refusal) => *refusal,
    }
}

/// A server, whose tasks end with the test's runtime.
struct Host {
    auth: EnvironmentAuth,
    address: SocketAddr,
    home: tempfile::TempDir,
}

struct Client {
    session_id: String,
    token: String,
}

struct Answer {
    status: u64,
    headers: Map<String, Value>,
    body: Value,
}

impl Host {
    async fn open() -> Self {
        let routes = server().await.routes;
        let auth = routes.auth().clone();
        let sign_in = Answering::Ortresd(Arc::new(routes));
        Self::with(auth, sign_in, true, false).await
    }

    async fn with(
        auth: EnvironmentAuth,
        sign_in: Answering,
        has_identity: bool,
        managed_policy: bool,
    ) -> Self {
        let home = tempfile::tempdir().unwrap();
        let door = Door {
            sign_in,
            settings: SettingsSource {
                path: home.path().join("settings.json"),
                managed_policy,
            },
            has_identity,
            vcs: vcs_state(),
        };
        let app = axum::Router::new()
            .fallback(answer)
            .with_state(Arc::new(door));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            auth,
            address,
            home,
        }
    }

    fn set(&self, settings: &str) {
        std::fs::write(self.home.path().join("settings.json"), settings).unwrap();
    }

    async fn client(&self, scopes: Option<&[&str]>, ttl: Option<Duration>) -> Client {
        let input = IssueBearerSessionInput {
            ttl,
            scopes: scopes.map(|scopes| scopes.iter().map(ToString::to_string).collect()),
            ..IssueBearerSessionInput::default()
        };
        let issued = self.auth.issue_session(input).await.unwrap();
        Client {
            session_id: issued.session_id,
            token: issued.token.value().to_owned(),
        }
    }

    fn ticket(&self, client: &Client, ticket_use: Option<AuthWebSocketTicketUse>) -> String {
        let ticket = self
            .auth
            .issue_web_socket_ticket(&client.session_id, None, ticket_use)
            .unwrap();
        ticket.ticket.value().to_owned()
    }

    async fn upgrade(&self, search: &str, headers: &[(&str, &str)]) -> (Answer, TcpStream) {
        let mut stream = TcpStream::connect(self.address).await.unwrap();
        let mut request = format!(
            "GET /ws?{search} HTTP/1.1\r\nhost: {}\r\nconnection: Upgrade\r\nupgrade: websocket\r\n\
             sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
            self.address
        );
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();

        // One byte at a time, so that no frame behind the answer is lost.
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(timeout(LIMIT, stream.read_u8()).await.unwrap().unwrap());
        }
        let head = String::from_utf8(head).unwrap();
        let mut lines = head.trim_end().split("\r\n");
        let status = lines.next().unwrap().split(' ').nth(1).unwrap();
        let status = status.parse().unwrap();
        let headers: Map<String, Value> = lines
            .map(|line| line.split_once(": ").unwrap())
            .map(|(name, value)| (name.to_ascii_lowercase(), json!(value)))
            .collect();
        let length = headers.get("content-length").and_then(Value::as_str);
        let mut body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
        stream.read_exact(&mut body).await.unwrap();
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        let answer = Answer {
            status,
            headers,
            body,
        };
        (answer, stream)
    }

    async fn socket(&self, client: &Client, query: &str) -> Wire {
        let search = format!("orchestrationProtocol=2{query}");
        let token = format!("Bearer {}", client.token);
        let (answer, stream) = self.upgrade(&search, &[("authorization", &token)]).await;
        assert_eq!(answer.status, 101);
        Wire { stream }
    }

    /// `connected`, and whether it ever was.
    async fn state(&self, client: &Client) -> Value {
        let sessions = self.auth.list_client_sessions("").await.unwrap();
        let session = sessions
            .iter()
            .find(|session| session.listed.session_id == client.session_id)
            .unwrap();
        json!({
            "connected": session.listed.connected,
            "everConnected": session.listed.last_connected_at_ms.is_some(),
        })
    }

    /// Fails unless the state comes to be the expected one.
    async fn reaches(&self, client: &Client, expected: &Value) {
        let reached = async {
            while self.state(client).await != *expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(LIMIT, reached).await.unwrap();
    }
}

/// A socket on the wire, to send what no client library does.
struct Wire {
    stream: TcpStream,
}

impl Wire {
    async fn send(&mut self, opcode: u8, payload: &[u8], masked: bool) {
        let mask = if masked { 0x80 } else { 0 };
        let mut frame = vec![0x80 | opcode];
        match u8::try_from(payload.len()) {
            Ok(length @ 0..=125) => frame.push(mask | length),
            _ => {
                frame.push(mask | 126);
                frame.extend(u16::try_from(payload.len()).unwrap().to_be_bytes());
            }
        }
        if masked {
            frame.extend([0; 4]);
        }
        frame.extend(payload);
        self.stream.write_all(&frame).await.unwrap();
    }

    async fn text(&mut self, message: &Value) {
        // A string stands for a frame that is no JSON.
        let text = message
            .as_str()
            .map_or_else(|| message.to_string(), str::to_owned);
        self.send(1, text.as_bytes(), true).await;
    }

    /// The start of a text frame that says it is this long.
    async fn announce(&mut self, length: u64) {
        let mut head = vec![0x81, 0x80 | 127];
        head.extend(length.to_be_bytes());
        head.extend([0; 4]);
        self.stream.write_all(&head).await.unwrap();
    }

    async fn frame(&mut self) -> (u8, Vec<u8>) {
        let read = async {
            let opcode = self.stream.read_u8().await.unwrap() & 0x0f;
            let length = match self.stream.read_u8().await.unwrap() {
                126 => usize::from(self.stream.read_u16().await.unwrap()),
                127 => usize::try_from(self.stream.read_u64().await.unwrap()).unwrap(),
                short => usize::from(short),
            };
            let mut payload = vec![0; length];
            self.stream.read_exact(&mut payload).await.unwrap();
            (opcode, payload)
        };
        timeout(LIMIT, read).await.unwrap()
    }

    async fn string(&mut self) -> String {
        let (opcode, payload) = self.frame().await;
        assert_eq!(opcode, 1);
        String::from_utf8(payload).unwrap()
    }

    async fn message(&mut self) -> Value {
        serde_json::from_str(&self.string().await).unwrap()
    }

    /// What is answered at once.
    async fn answers(&mut self) -> Vec<Value> {
        self.text(&request("last", "a.last")).await;
        let last = died("last", &json!("Unknown request tag: a.last"));
        let mut answers = Vec::new();
        loop {
            let answer = self.message().await;
            if answer == last {
                return answers;
            }
            answers.push(answer);
        }
    }

    /// The next event of the stream with the id `1`.
    async fn event(&mut self, revision: u64) -> Value {
        let chunk = self.message().await;
        assert_eq!(chunk["_tag"], "Chunk", "{chunk}");
        self.text(&json!({ "_tag": "Ack", "requestId": "1" })).await;
        let event = &chunk["values"][0];
        assert_eq!(event["version"], 1);
        assert_eq!(event["revision"], revision);
        event.clone()
    }

    async fn ending(&mut self) -> Value {
        let (opcode, payload) = self.frame().await;
        assert_eq!(opcode, 8);
        let (code, reason) = payload.split_at(payload.len().min(2));
        let code: Option<[u8; 2]> = code.try_into().ok();
        json!({
            "code": code.map(u16::from_be_bytes),
            "reason": String::from_utf8(reason.to_vec()).unwrap(),
        })
    }
}

fn request(id: &str, tag: &str) -> Value {
    json!({ "_tag": "Request", "id": id, "tag": tag, "payload": {}, "headers": [] })
}

fn died(id: &str, defect: &Value) -> Value {
    json!({
        "_tag": "Exit",
        "requestId": id,
        "exit": { "_tag": "Failure", "cause": [{ "_tag": "Die", "defect": defect }] },
    })
}

fn typed_failure(id: &str, error: &Value) -> Value {
    json!({
        "_tag": "Exit",
        "requestId": id,
        "exit": { "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] },
    })
}

#[tokio::test]
async fn admits_and_refuses_whom_node_does() {
    let routes = server().await.routes;
    let auth = routes.auth().clone();
    let sign_in = Answering::Ortresd(Arc::new(routes));
    let host = Host::with(auth, sign_in, true, false).await;
    let client = host.client(None, None).await;
    let gone = host.client(None, None).await;
    let revoked_ticket = host.ticket(&gone, Some(AuthWebSocketTicketUse::Rpc));
    assert!(host.auth.revoke_client(&gone.session_id).await.unwrap());

    for case in GOLDEN["upgrades"].as_array().unwrap() {
        let filled = |text: &str| {
            let credentials = [
                (
                    "%3Cticket%3E",
                    host.ticket(&client, Some(AuthWebSocketTicketUse::Rpc)),
                ),
                (
                    "%3Cmedia+ticket%3E",
                    host.ticket(&client, Some(AuthWebSocketTicketUse::Media)),
                ),
                ("%3Cticket+for+any+use%3E", host.ticket(&client, None)),
                ("%3Crevoked+ticket%3E", revoked_ticket.clone()),
                ("<token>", client.token.clone()),
                ("<revoked token>", gone.token.clone()),
            ];
            credentials
                .iter()
                .fold(text.to_owned(), |text, (slot, value)| {
                    text.replace(slot, value)
                })
        };
        host.set(&case["settings"].to_string());
        let headers: Vec<(&String, String)> = case["headers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name, filled(value.as_str().unwrap())))
            .collect();
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let search = filled(case["search"].as_str().unwrap());
        let (mut answer, _socket) = host.upgrade(&search, &headers).await;

        if let Some(trace_id) = answer.body.get_mut("traceId") {
            assert_eq!(trace_id.as_str().unwrap().len(), 32);
            *trace_id = json!("<string>");
        }
        answer
            .headers
            .retain(|name, _| RECORDED_HEADERS.contains(&name.as_str()));
        let answer = json!({
            "status": answer.status,
            "headers": answer.headers,
            "body": answer.body,
        });
        assert_eq!(answer, case["answer"], "{}", case["name"]);
    }
}

async fn status(host: &Host, client: &Client, query: &str, remote: bool) -> u64 {
    let token = format!("Bearer {}", client.token);
    let mut headers = vec![("authorization", token.as_str())];
    if remote {
        headers.push(("x-forwarded-for", "192.168.1.23"));
    }
    let search = format!("orchestrationProtocol=2{query}");
    host.upgrade(&search, &headers).await.0.status
}

#[tokio::test]
async fn admits_nobody_by_rules_or_a_sign_in_it_does_not_know() {
    let host = Host::open().await;
    let client = host.client(None, None).await;
    assert_eq!(status(&host, &client, "", true).await, 101);
    for settings in [
        "{",
        "[]",
        r#"{"remoteTransportPolicy":"later"}"#,
        r#"{"remoteTransportPolicy":null}"#,
        r#"{"e2eeMode":"later"}"#,
        r#"{"e2eeMode":1}"#,
    ] {
        host.set(settings);
        assert_eq!(status(&host, &client, "", true).await, 503);
        assert_eq!(status(&host, &client, "&e2ee=1", false).await, 503);
        assert_eq!(status(&host, &client, "", false).await, 101);
    }

    let auth = host.auth.clone();
    let managed = Host::with(auth.clone(), Answering::Nobody, true, true).await;
    assert_eq!(status(&managed, &client, "", true).await, 503);
    for sign_in in [Answering::Nobody, Answering::Node] {
        let closed = Host::with(auth.clone(), sign_in, true, false).await;
        assert_eq!(status(&closed, &client, "", false).await, 503);
    }

    let without_key = Answering::Ortresd(Arc::new(server().await.routes));
    let without_key = Host::with(auth, without_key, false, false).await;
    without_key.set(r#"{"e2eeMode":"prefer"}"#);
    assert_eq!(status(&without_key, &client, "&e2ee=1", false).await, 403);
}

#[tokio::test]
async fn answers_messages_as_node_does() {
    let host = Host::open().await;
    let client = host.client(Some(&["orchestration:read"]), None).await;
    let mut socket = host.socket(&client, "").await;
    for case in GOLDEN["messages"].as_array().unwrap() {
        socket.text(&case["message"]).await;
        let mut answers = Value::Array(socket.answers().await);
        let name = case["name"].as_str().unwrap();
        match name {
            // Only the port of a method can judge its payload.
            "a payload that is not valid" => {
                let unknown = json!("Unknown request tag: orchestration.getThreadTitles");
                assert_eq!(answers, json!([died("6", &unknown)]));
                continue;
            }
            "no scope for it either" => {
                let error = &answers[0]["exit"]["cause"][0]["error"];
                assert_eq!(error["requiredPermission"], "filesystem:read");
                continue;
            }
            // V8 has words of its own for what is wrong.
            "no JSON" => {
                let message = answers[0]["defect"]["message"].take();
                assert!(message.is_string());
                answers[0]["defect"]["message"] = case["answers"][0]["defect"]["message"].clone();
            }
            _ => {}
        }
        assert_eq!(answers, case["answers"], "{name}");
    }

    socket
        .send(2, "\u{feff}{\"_tag\":\"Ping\"}".as_bytes(), true)
        .await;
    assert_eq!(json!([socket.string().await]), GOLDEN["binary"]);
}

#[tokio::test]
async fn splits_long_answers_as_node_does() {
    let host = Host::open().await;
    let client = host.client(Some(&["orchestration:read"]), None).await;
    let mut socket = host.socket(&client, "&frameParts=1").await;
    socket.text(&request("1", &"x".repeat(60_000))).await;
    for part in GOLDEN["parts"].as_array().unwrap() {
        let frame = socket.string().await;
        let read = json!({ "held": frame.starts_with('\u{1e}'), "bytes": frame.len() });
        assert_eq!(read, *part);
    }
}

#[tokio::test]
async fn fails_at_once_where_node_would_have_answered() {
    let host = Host::open().await;
    let client = host.client(None, None).await;
    let mut socket = host.socket(&client, "").await;
    let unsupported = json!({ "_tag": "ServerOperationUnsupportedError" });

    // A method that refuses an input, before its first answer or after it.
    socket.text(&request("1", "server.getSettings")).await;
    assert_eq!(socket.message().await, typed_failure("1", &unsupported));
    socket.text(&request("2", "subscribeServerLifecycle")).await;
    let chunk = json!({ "_tag": "Chunk", "requestId": "2", "values": [1] });
    assert_eq!(socket.message().await, chunk);
    socket
        .text(&json!({ "_tag": "Ack", "requestId": "2" }))
        .await;
    assert_eq!(socket.message().await, typed_failure("2", &unsupported));

    // A payload the port does not take, and a method with no port.
    socket.text(&request("3", "projects.readFile")).await;
    let invalid = json!("Invalid input for projects.readFile");
    assert_eq!(socket.message().await, died("3", &invalid));
    socket.text(&request("4", "review.unknown")).await;
    let unknown = json!("Unknown request tag: review.unknown");
    assert_eq!(socket.message().await, died("4", &unknown));

    // Clients write a field given as `undefined` like this.
    let mut read = request("5", "projects.readFile");
    read["payload"] = json!({ "cwd": "/a", "relativePath": "b", "allowMissing": null });
    socket.text(&read).await;
    let exit = json!({ "_tag": "Success", "value": 1 });
    let done = json!({ "_tag": "Exit", "requestId": "5", "exit": exit });
    assert_eq!(socket.message().await, done);
}

/// Neither a payload that the server cannot take nor a method it does not have hides that the
/// session may not call it.
#[tokio::test]
async fn judges_the_scope_of_every_method_first() {
    let host = Host::open().await;
    let reader = host.client(Some(&["orchestration:read"]), None).await;
    let other = host.client(Some(&["access:write"]), None).await;
    let mut reader = host.socket(&reader, "").await;
    let mut other = host.socket(&other, "").await;
    for (index, (tag, scope)) in RPC_REQUIRED_SCOPES.iter().enumerate() {
        // It needs two, and this one comes first.
        let scope = match *tag {
            "server.retryResourceMonitor" => "environment:maintain",
            _ => *scope,
        };
        let socket = if scope == "orchestration:read" {
            &mut other
        } else {
            &mut reader
        };
        for (kind, payload) in [json!({}), Value::Null, json!({ "x": [null] })]
            .into_iter()
            .enumerate()
        {
            let id = (index * 3 + kind + 1).to_string();
            let mut asked = request(&id, tag);
            asked["payload"] = payload;
            socket.text(&asked).await;
            let refused = socket.message().await;
            assert_eq!(refused["requestId"], id, "{tag}");
            let error = &refused["exit"]["cause"][0]["error"];
            assert_eq!(error["_tag"], "EnvironmentAuthorizationError", "{tag}");
            assert_eq!(error["requiredPermission"], scope, "{tag}");
        }
    }
    let mut asked = request("9", "server.updateSettings");
    asked["payload"] = json!({ "patch": { "aSettingOfANewerBuild": true } });
    reader.text(&asked).await;
    let refused = reader.message().await;
    let error = &refused["exit"]["cause"][0]["error"];
    assert_eq!(error["requiredPermission"], "settings:write");
}

#[tokio::test]
async fn refreshes_a_branch_that_node_would_refresh() {
    let host = Host::open().await;
    let (_folder, cwd) = temp_directory("refresh-branch-");
    git(&cwd, &["init", "-q", "-b", "main"]);
    let refresh = |id: &str, payload: Value| {
        let mut request = request(id, REFRESH_BRANCH);
        request["payload"] = payload;
        request
    };

    let client = host.client(None, None).await;
    let mut socket = host.socket(&client, "").await;
    socket.text(&refresh("1", json!({ "cwd": cwd }))).await;
    let exit = json!({ "_tag": "Success", "value": null });
    let refreshed = json!({ "_tag": "Exit", "requestId": "1", "exit": exit });
    assert_eq!(socket.message().await, refreshed);
    socket.text(&refresh("2", json!({ "cwd": "" }))).await;
    let invalid = json!("Invalid input for vcs.refreshBranch");
    assert_eq!(socket.message().await, died("2", &invalid));

    let client = host.client(Some(&["access:read"]), None).await;
    let mut socket = host.socket(&client, "").await;
    socket.text(&refresh("3", json!({ "cwd": cwd }))).await;
    let refused = socket.message().await;
    assert_eq!(refused["exit"]["cause"][0]["_tag"], "Fail", "{refused}");
}

/// A socket in memory that nobody writes to, with when it was written to.
struct Silent {
    written: mpsc::UnboundedSender<(Instant, Message)>,
}

impl Stream for Silent {
    type Item = Result<Message, Infallible>;

    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

impl Sink<Message> for Silent {
    type Error = Infallible;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Infallible> {
        self.written
            .unbounded_send((Instant::now(), message))
            .unwrap();
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test(start_paused = true)]
async fn beats_as_often_as_node_does() {
    let (written, frames) = mpsc::unbounded();
    let opened = Instant::now();
    tokio::spawn(async move {
        let mut client = ClientSocket::plain(Silent { written });
        converse(&mut client, &[], Router::new(), false, false).await;
    });
    let beats: Vec<Value> = frames
        .take(2)
        .map(|(at, message)| {
            let seconds = (at - opened).as_secs();
            json!({ "frame": message.to_text().unwrap(), "seconds": seconds })
        })
        .collect()
        .await;
    assert_eq!(Value::Array(beats), GOLDEN["heartbeat"]);
}

#[tokio::test]
async fn counts_the_sockets_of_a_client_as_node_does() {
    let host = Host::open().await;
    let client = host.client(None, None).await;
    let states: Vec<&Value> = GOLDEN["connected"]
        .as_array()
        .unwrap()
        .iter()
        .map(|state| &state[1])
        .collect();
    assert_eq!(host.state(&client).await, *states[0]);
    let first = host.socket(&client, "").await;
    assert_eq!(host.state(&client).await, *states[1]);
    let second = host.socket(&client, "").await;
    drop(first);
    tokio::time::sleep(QUIET).await;
    assert_eq!(host.state(&client).await, *states[2]);
    drop(second);
    host.reaches(&client, states[3]).await;
}

#[tokio::test]
async fn ends_sockets_as_node_does() {
    let host = Host::open().await;
    let client = host.client(None, None).await;
    let endings = &GOLDEN["endings"];
    let limit = u64::try_from(MAX_FRAME_BYTES).unwrap();

    let cases: [(&str, u8, &[u8], bool); 5] = [
        ("the client closes", 8, &1000_u16.to_be_bytes(), true),
        (
            "the client closes with its own code",
            8,
            &4001_u16.to_be_bytes(),
            true,
        ),
        ("the client closes without a code", 8, &[], true),
        ("text that is no UTF-8", 1, &[0xff], true),
        ("a frame that is not masked", 1, b"{}", false),
    ];
    for (name, opcode, payload, masked) in cases {
        let mut socket = host.socket(&client, "").await;
        socket.send(opcode, payload, masked).await;
        assert_eq!(socket.ending().await, endings[name], "{name}");
    }

    let mut socket = host.socket(&client, "").await;
    socket.announce(limit + 1).await;
    assert_eq!(socket.ending().await, endings["a frame that is too long"]);
    let mut socket = host.socket(&client, "").await;
    socket.announce(limit).await;
    assert_eq!(endings["a frame as long as allowed"], "still open");
    let answered = timeout(QUIET, socket.stream.read_u8()).await;
    assert!(answered.is_err());

    let revoked = host.client(None, None).await;
    let mut socket = host.socket(&revoked, "").await;
    assert!(host.auth.revoke_client(&revoked.session_id).await.unwrap());
    assert_eq!(socket.ending().await, endings["revoked"]);
    let expiring = host.client(None, Some(Duration::from_secs(2))).await;
    let mut socket = host.socket(&expiring, "").await;
    assert_eq!(socket.ending().await, endings["expired"]);
}

#[tokio::test]
async fn encrypts_when_the_client_asks() {
    let host = Host::open().await;
    host.set(r#"{"e2eeMode":"require"}"#);
    let client = host.client(None, None).await;
    // In the clear this would be answered.
    let mut socket = host.socket(&client, "&e2ee=1").await;
    socket.text(&json!({ "_tag": "Ping" })).await;
    assert_eq!(socket.ending().await, json!({ "code": 1011, "reason": "" }));
    let connected = json!({ "connected": false, "everConnected": true });
    host.reaches(&client, &connected).await;
}

#[tokio::test]
async fn tells_who_has_access_and_how_that_changes() {
    let host = Host::open().await;
    let admin = host.client(Some(&["access:read"]), None).await;
    let mut socket = host.socket(&admin, "").await;
    socket.text(&request("1", "subscribeAuthAccess")).await;

    let snapshot = socket.event(1).await;
    assert_eq!(snapshot["type"], "snapshot");
    let payload = &snapshot["payload"];
    assert_eq!(payload["pairingLinks"], json!([]));
    assert_eq!(payload["connectDevices"], json!([]));
    let own = &payload["clientSessions"][0];
    assert_eq!(own["sessionId"], json!(admin.session_id));
    assert_eq!(
        (&own["current"], &own["connected"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(own["permissions"], json!(["access:read"]));

    let other = host.client(None, None).await;
    let added = socket.event(2).await;
    assert_eq!(added["type"], "clientUpserted");
    assert_eq!(added["payload"]["sessionId"], json!(other.session_id));
    assert_eq!(added["payload"]["current"], json!(false));
    assert!(added["payload"]["permissions"].is_array());
    assert!(host.auth.revoke_client(&other.session_id).await.unwrap());
    let removed = socket.event(3).await;
    assert_eq!(removed["type"], "clientRemoved");
    assert_eq!(removed["payload"], json!({ "sessionId": other.session_id }));

    let reader = host.client(Some(&["orchestration:read"]), None).await;
    let mut socket = host.socket(&reader, "").await;
    socket.text(&request("1", "subscribeAuthAccess")).await;
    let refused = socket.message().await;
    let error = &refused["exit"]["cause"][0]["error"];
    assert_eq!(error["requiredPermission"], "access:read");
}
