//! WebSocket upgrades. The Node server authenticates every upgrade; ortresd
//! opens the same upgrade to it and pipes frames. On the RPC socket (`/ws`),
//! requests for methods ported to Rust are answered here instead.

use crate::methods;
use crate::net::upstream_headers;
use crate::proxy::{AppState, status};
use axum::body::Body;
use axum::extract::ws::{
    CloseFrame as AxumClose, Message as AxumMessage, WebSocket, WebSocketUpgrade,
};
use axum::http::request::Parts;
use axum::http::{Response, StatusCode};
use futures::{SinkExt, StreamExt};
use ortres_protocol::frame::{FRAME_PARTS_QUERY_PARAM, decode_frame};
use ortres_protocol::{FromServer, Session, encode_frames};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as UpMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame as UpClose, WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Upstream = WebSocketStream<MaybeTlsStream<TcpStream>>;

const MAX_MESSAGE_BYTES: usize = 256 << 20;
const SESSION_FRAME_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn handle(
    state: Arc<AppState>,
    peer: SocketAddr,
    parts: Parts,
    upgrade: WebSocketUpgrade,
) -> Response<Body> {
    let path = parts.uri.path_and_query().map_or("/", |p| p.as_str());
    let url = format!("ws://127.0.0.1:{}{path}", state.upstream_port);
    let Ok(mut request) = url.into_client_request() else {
        return status(StatusCode::BAD_REQUEST);
    };
    for (name, value) in &upstream_headers(&parts.headers, peer.ip(), &state.secret, true) {
        if name == "host" {
            request.headers_mut().insert(name.clone(), value.clone());
        } else {
            request.headers_mut().append(name.clone(), value.clone());
        }
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(None);
    let (upstream, handshake) =
        match tokio_tungstenite::connect_async_with_config(request, Some(config), false).await {
            Ok(connected) => connected,
            // Node refused the upgrade (auth, protocol version): give the client its answer.
            Err(tokio_tungstenite::tungstenite::Error::Http(refusal)) => {
                let (head, body) = refusal.into_parts();
                let mut response = Response::new(Body::from(body.unwrap_or_default()));
                *response.status_mut() = head.status;
                *response.headers_mut() = head.headers;
                return response;
            }
            Err(_) => return status(StatusCode::BAD_GATEWAY),
        };
    let protocol = handshake
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let query = parts.uri.query().unwrap_or_default();
    let mode = if parts.uri.path() != "/ws" {
        Mode::Passthrough
    } else {
        Mode::Rpc {
            // An encrypted socket carries records ortresd cannot read.
            local: !has_query_param(query, "e2ee"),
            split_frames: has_query_param(query, FRAME_PARTS_QUERY_PARAM),
        }
    };
    let upgrade = match protocol {
        Some(protocol) => upgrade.protocols([protocol]),
        None => upgrade,
    };
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |client| {
            pipe(
                client,
                upstream,
                mode,
                state.files.clone(),
                state.db.clone(),
                state.git.clone(),
            )
        })
}

fn has_query_param(query: &str, name: &str) -> bool {
    query
        .split('&')
        .any(|pair| pair.split('=').next() == Some(name))
}

#[derive(Clone, Copy)]
enum Mode {
    Passthrough,
    Rpc { local: bool, split_frames: bool },
}

async fn pipe(
    mut client: WebSocket,
    mut upstream: Upstream,
    mode: Mode,
    files: Arc<ortres_fs::metadata::MetadataHost>,
    db: Arc<crate::db::Store>,
    git: Arc<Option<String>>,
) {
    let mut local = None;
    let mut split_frames = false;
    if let Mode::Rpc {
        local: answer_locally,
        split_frames: split,
    } = mode
    {
        // Node writes the session's scopes first on every socket it gets from us.
        let Some(scopes) = read_session_frame(&mut upstream).await else {
            let _ = upstream.close(None).await;
            let _ = client.send(AxumMessage::Close(None)).await;
            return;
        };
        split_frames = split;
        if answer_locally {
            local = Some(Session::new(
                Arc::new(methods::router(scopes, files, db, git)),
                Vec::new(),
            ));
        }
    }
    // Local replies wait while Node is mid-way through a split frame.
    let mut in_parts = false;
    let mut held: VecDeque<String> = VecDeque::new();
    // Requests a local method may still hand back to Node, by request id.
    let mut handed_back: HashMap<String, Value> = HashMap::new();
    let mut to_node: Vec<Value> = Vec::new();
    loop {
        tokio::select! {
            message = client.recv() => {
                let Some(Ok(message)) = message else { break };
                let forward = match (message, local.as_mut()) {
                    (AxumMessage::Text(text), Some(session)) => {
                        let (remote, replies) = route(text.as_str(), session, &mut handed_back);
                        for reply in replies {
                            settle(reply, &mut handed_back, &mut held, &mut to_node, split_frames);
                        }
                        remote.map(|text| UpMessage::Text(text.into()))
                    }
                    (message, _) => to_upstream(message),
                };
                if let Some(forward) = forward
                    && upstream.send(forward).await.is_err()
                {
                    break;
                }
            }
            message = upstream.next() => {
                let Some(Ok(message)) = message else { break };
                if let UpMessage::Text(text) = &message {
                    in_parts = text.as_str().starts_with('\u{1e}');
                }
                let Some(forward) = to_client(message) else { continue };
                if client.send(forward).await.is_err() {
                    break;
                }
            }
            reply = async {
                match local.as_mut() {
                    Some(session) => session.next().await,
                    None => std::future::pending().await,
                }
            } => settle(reply, &mut handed_back, &mut held, &mut to_node, split_frames),
        }
        for request in to_node.drain(..) {
            if upstream
                .send(UpMessage::Text(request.to_string().into()))
                .await
                .is_err()
            {
                return;
            }
        }
        if !in_parts {
            while let Some(text) = held.pop_front() {
                if client.send(AxumMessage::Text(text.into())).await.is_err() {
                    return;
                }
            }
        }
    }
    let _ = upstream.close(None).await;
    let _ = client.send(AxumMessage::Close(None)).await;
}

async fn read_session_frame(upstream: &mut Upstream) -> Option<Vec<String>> {
    let first = tokio::time::timeout(SESSION_FRAME_TIMEOUT, upstream.next()).await;
    let Ok(Some(Ok(UpMessage::Text(text)))) = first else {
        return None;
    };
    let value: Value = serde_json::from_str(text.as_str()).ok()?;
    if value.get("_tag")?.as_str()? != "OrtresdSession" {
        return None;
    }
    value
        .get("scopes")?
        .as_array()?
        .iter()
        .map(|scope| scope.as_str().map(str::to_string))
        .collect()
}

/// Queues a local reply for the client, or hands its request to Node when the
/// method could not answer exactly like Node.
fn settle(
    reply: FromServer,
    handed_back: &mut HashMap<String, Value>,
    held: &mut VecDeque<String>,
    to_node: &mut Vec<Value>,
    split_frames: bool,
) {
    if let Some(id) = methods::deferred_request(&reply)
        && let Some(request) = handed_back.remove(&id.to_string())
    {
        to_node.push(request);
        return;
    }
    if let FromServer::Exit { request_id, .. } = &reply {
        handed_back.remove(&request_id.to_string());
    }
    held.extend(encode_frames(&reply, split_frames));
}

/// Splits one client frame: messages for local methods go to the session,
/// the rest go to Node, unchanged when nothing was taken out.
fn route(
    text: &str,
    session: &mut Session,
    handed_back: &mut HashMap<String, Value>,
) -> (Option<String>, Vec<FromServer>) {
    let Ok(messages) = decode_frame(text) else {
        return (Some(text.to_string()), Vec::new());
    };
    let (mine, theirs): (Vec<Value>, Vec<Value>) = messages
        .into_iter()
        .partition(|message| methods::is_local(message, session));
    if mine.is_empty() {
        return (Some(text.to_string()), Vec::new());
    }
    for message in &mine {
        if message
            .get("tag")
            .and_then(Value::as_str)
            .is_some_and(methods::may_hand_back)
            && let Some(id) = message
                .get("id")
                .and_then(ortres_protocol::RequestId::from_value)
        {
            handed_back.insert(id.to_string(), message.clone());
        }
    }
    let replies = mine
        .iter()
        .flat_map(|message| session.handle_value(message))
        .collect();
    let remote = match theirs.len() {
        0 => None,
        1 => theirs.first().map(Value::to_string),
        _ => Some(Value::Array(theirs).to_string()),
    };
    (remote, replies)
}

fn to_upstream(message: AxumMessage) -> Option<UpMessage> {
    Some(match message {
        AxumMessage::Text(text) => UpMessage::Text(text.as_str().into()),
        AxumMessage::Binary(bytes) => UpMessage::Binary(bytes),
        AxumMessage::Ping(bytes) => UpMessage::Ping(bytes),
        AxumMessage::Pong(bytes) => UpMessage::Pong(bytes),
        AxumMessage::Close(frame) => UpMessage::Close(frame.and_then(|frame| {
            sendable(frame.code).then(|| UpClose {
                code: CloseCode::from(frame.code),
                reason: frame.reason.as_str().into(),
            })
        })),
    })
}

fn to_client(message: UpMessage) -> Option<AxumMessage> {
    Some(match message {
        UpMessage::Text(text) => AxumMessage::Text(text.as_str().into()),
        UpMessage::Binary(bytes) => AxumMessage::Binary(bytes),
        UpMessage::Ping(bytes) => AxumMessage::Ping(bytes),
        UpMessage::Pong(bytes) => AxumMessage::Pong(bytes),
        UpMessage::Close(frame) => AxumMessage::Close(frame.and_then(|frame| {
            let code = u16::from(frame.code);
            sendable(code).then(|| AxumClose {
                code,
                reason: frame.reason.as_str().into(),
            })
        })),
        UpMessage::Frame(_) => return None,
    })
}

/// 1005 and 1006 only describe a close; they cannot be sent.
fn sendable(code: u16) -> bool {
    code != 1005 && code != 1006
}
