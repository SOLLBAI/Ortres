//! A fake Ortres server on 127.0.0.1: HTTP routes answered by a function, and each WebSocket
//! handed to the test, which speaks the server's side of it.

use futures::{SinkExt, StreamExt};
use ortres_client::connection::{AccessToken, ChangeCallback, Connection, ConnectionOptions};
use ortres_protocol::frame::decode_frame;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

pub const TOKEN: &str = "secret-session-token";
pub const ENVIRONMENT: &str = "<ID:1>";

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    /// With its query.
    pub target: String,
    pub authorization: Option<String>,
    pub protocol: Option<String>,
}

impl HttpRequest {
    pub fn path(&self) -> &str {
        self.target.split('?').next().unwrap()
    }
}

type Routes = dyn Fn(&HttpRequest) -> Option<(u16, Value, Duration)> + Send + Sync;

pub struct FakeServer {
    pub address: String,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    sockets: mpsc::UnboundedReceiver<Socket>,
}

impl FakeServer {
    /// `routes` answers before the defaults: the descriptor, and a ticket for the right token.
    pub async fn start(
        routes: impl Fn(&HttpRequest) -> Option<(u16, Value)> + Send + Sync + 'static,
    ) -> Self {
        Self::start_delayed(move |request| {
            routes(request).map(|(status, body)| (status, body, Duration::ZERO))
        })
        .await
    }

    /// Like [`Self::start`], holding each answered reply back by the returned delay.
    pub async fn start_delayed(
        routes: impl Fn(&HttpRequest) -> Option<(u16, Value, Duration)> + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests: Arc<Mutex<Vec<HttpRequest>>> = Arc::default();
        let (sender, sockets) = mpsc::unbounded_channel();
        let (seen, routes): (_, Arc<Routes>) = (Arc::clone(&requests), Arc::new(routes));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (seen, routes, sender) =
                    (Arc::clone(&seen), Arc::clone(&routes), sender.clone());
                tokio::spawn(async move { serve(stream, &seen, &*routes, sender).await });
            }
        });
        Self {
            address,
            requests,
            sockets,
        }
    }

    pub async fn socket(&mut self) -> Socket {
        within(self.sockets.recv()).await.unwrap()
    }

    pub fn requests(&self, path: &str) -> Vec<HttpRequest> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .filter(|request| request.path() == path)
            .cloned()
            .collect()
    }
}

fn default_route(request: &HttpRequest) -> (u16, Value) {
    let authorized = request.authorization.as_deref() == Some(&format!("Bearer {TOKEN}"));
    match request.path() {
        "/.well-known/t3/environment" => (200, descriptor()),
        "/api/auth/websocket-ticket/rpc" if authorized => (
            200,
            json!({"ticket": "ticket-1", "expiresAt": "2026-06-20T00:00:00.000Z"}),
        ),
        "/api/auth/websocket-ticket/rpc" => (
            401,
            json!({"_tag": "EnvironmentAuthInvalidError", "reason": "invalid_credential"}),
        ),
        _ => (
            404,
            json!({"_tag": "EnvironmentResourceNotFoundError", "reason": "thread_not_found"}),
        ),
    }
}

pub fn descriptor() -> Value {
    json!({"environmentId": ENVIRONMENT, "label": "Test host", "serverVersion": "1.0.0",
        "orchestrationProtocolVersion": 2, "capabilities": {}})
}

async fn serve(
    mut stream: TcpStream,
    seen: &Mutex<Vec<HttpRequest>>,
    routes: &Routes,
    sockets: mpsc::UnboundedSender<Socket>,
) {
    // Looks without taking, so the WebSocket handshake still finds its request.
    let mut head = vec![0; 16 * 1024];
    let text = loop {
        let length = stream.peek(&mut head).await.unwrap_or(0);
        if length == 0 {
            return;
        }
        let text = String::from_utf8_lossy(&head[..length]).into_owned();
        if text.contains("\r\n\r\n") {
            break text;
        }
        tokio::task::yield_now().await;
    };
    let mut line = text.lines().next().unwrap().split(' ');
    let header = |name: &str| {
        text.lines().find_map(|line| {
            let (key, value) = line.split_once(": ")?;
            key.eq_ignore_ascii_case(name).then(|| value.to_owned())
        })
    };
    let request = HttpRequest {
        method: line.next().unwrap().to_owned(),
        target: line.next().unwrap().to_owned(),
        authorization: header("authorization"),
        protocol: header("x-t3-orchestration-protocol"),
    };
    seen.lock().unwrap().push(request.clone());
    if request.path() == "/ws" {
        let socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _ = sockets.send(Socket {
            socket,
            target: request.target,
        });
        return;
    }
    let length = text.find("\r\n\r\n").unwrap() + 4;
    stream.read_exact(&mut head[..length]).await.unwrap();
    let (status, body, delay) = routes(&request).unwrap_or_else(|| {
        let (status, body) = default_route(&request);
        (status, body, Duration::ZERO)
    });
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let body = body.to_string();
    let reply = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes()).await;
    let _ = stream.shutdown().await;
}

pub struct Socket {
    socket: WebSocketStream<TcpStream>,
    pub target: String,
}

impl Socket {
    /// The next message other than pings, which it answers, and acks.
    pub async fn next(&mut self) -> Option<Value> {
        within(async {
            loop {
                let Message::Text(text) = self.socket.next().await?.ok()? else {
                    continue;
                };
                let message = decode_frame(&text).unwrap().remove(0);
                match message["_tag"].as_str() {
                    Some("Ping") => self.send(json!({"_tag": "Pong"})).await,
                    Some("Ack") => {}
                    _ => return Some(message),
                }
            }
        })
        .await
    }

    /// The next request for `method`, skipping anything else.
    pub async fn request(&mut self, method: &str) -> (Value, Value) {
        loop {
            let mut message = self.next().await.expect("the client closed the socket");
            if message["tag"] == method {
                return (message["id"].take(), message["payload"].take());
            }
        }
    }

    pub async fn send(&mut self, message: Value) {
        self.socket
            .send(Message::text(message.to_string()))
            .await
            .unwrap();
    }

    pub async fn chunk(&mut self, id: &Value, values: Value) {
        self.send(json!({"_tag": "Chunk", "requestId": id, "values": values}))
            .await;
    }

    pub async fn exit(&mut self, id: &Value, exit: Value) {
        self.send(json!({"_tag": "Exit", "requestId": id, "exit": exit}))
            .await;
    }

    /// Answers the configuration stream, which makes the session ready.
    pub async fn configure(&mut self, extra: Value) {
        let (id, payload) = self.request("subscribeServerConfig").await;
        assert_eq!(payload["workspaceSnapshotsOnDemand"], true);
        let mut config = recorded_config();
        config
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.chunk(
            &id,
            json!([{"version": 1, "type": "snapshot", "config": config}]),
        )
        .await;
    }
}

/// The messages of a recorded session, oldest first, with their direction.
pub fn recording(name: &str) -> Vec<(bool, Value)> {
    let path = format!("{}/../../fixtures/ws/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut line: Value = serde_json::from_str(line).unwrap();
            (line["dir"] == "out", line["msg"].take())
        })
        .flat_map(|(out, message)| match message {
            Value::Array(messages) => messages.into_iter().map(|message| (out, message)).collect(),
            message => vec![(out, message)],
        })
        .collect()
}

/// The recorded values the server streamed for a request.
pub fn recorded_items(name: &str, request_id: i64) -> Vec<Value> {
    recording(name)
        .into_iter()
        .filter(|(out, message)| {
            *out && message["_tag"] == "Chunk" && message["requestId"] == request_id
        })
        .flat_map(|(_, mut message)| match message["values"].take() {
            Value::Array(values) => values,
            _ => Vec::new(),
        })
        .collect()
}

fn recorded_config() -> Value {
    recorded_items("1.ndjson", 0)
        .into_iter()
        .find(|event| event["type"] == "snapshot")
        .unwrap()["config"]
        .take()
}

/// A bound for everything that should happen at once; only a broken test waits it out.
pub async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("timed out")
}

/// Counts change callbacks, so a test can wait for a state without polling.
pub struct Changes(watch::Sender<u64>);

impl Changes {
    pub fn new() -> Self {
        Self(watch::Sender::new(0))
    }

    pub fn callback(&self) -> ChangeCallback {
        let changes = self.0.clone();
        Arc::new(move || changes.send_modify(|count| *count += 1))
    }

    pub async fn until(&self, mut reached: impl FnMut() -> bool) {
        let mut changes = self.0.subscribe();
        within(async {
            while !reached() {
                changes.changed().await.unwrap();
            }
        })
        .await;
    }
}

pub fn connect(address: &str, token: &str, changes: &Changes) -> Connection {
    Connection::open(
        &tokio::runtime::Handle::current(),
        ConnectionOptions {
            address: address.to_owned(),
            token: AccessToken::new(token),
            environment_id: None,
            on_change: changes.callback(),
        },
    )
    .unwrap()
}
