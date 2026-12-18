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
            settings_client: crate::server_settings::SettingsClient::from_query(query),
        }
    };
    let upgrade = match protocol {
        Some(protocol) => upgrade.protocols([protocol]),
        None => upgrade,
    };
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |client| pipe(client, upstream, mode, state))
}

fn has_query_param(query: &str, name: &str) -> bool {
    query
        .split('&')
        .any(|pair| pair.split('=').next() == Some(name))
}

#[derive(Clone, Copy)]
enum Mode {
    Passthrough,
    Rpc {
        local: bool,
        split_frames: bool,
        settings_client: crate::server_settings::SettingsClient,
    },
}

async fn pipe(mut client: WebSocket, mut upstream: Upstream, mode: Mode, state: Arc<AppState>) {
    let mut local = None;
    let mut split_frames = false;
    if let Mode::Rpc {
        local: answer_locally,
        split_frames: split,
        settings_client,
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
                Arc::new(methods::router(scopes, &state, settings_client)),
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
/// method could not answer exactly like Node. A stream can hand back only
/// before its first `Chunk`: Node would replay values the client already has,
/// so a later hand-back reaches the client as the stream's failure.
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
    if let FromServer::Chunk { request_id, .. } | FromServer::Exit { request_id, .. } = &reply {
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

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream::{self, BoxStream};
    use futures::{FutureExt, StreamExt};
    use ortres_protocol::{Exit, Failure, RequestId, Router};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    /// Each item is its own `Chunk`, so every one waits for an `Ack`.
    fn one_by_one(
        items: Vec<Result<Vec<Value>, Failure>>,
    ) -> BoxStream<'static, Result<Vec<Value>, Failure>> {
        stream::iter(items)
            .then(|item| async {
                tokio::task::yield_now().await;
                item
            })
            .boxed()
    }

    fn session() -> Session {
        let router = Router::new()
            .stream("test.ticks", |_, _| {
                one_by_one(vec![Ok(vec![json!(0)]), Ok(vec![json!(1)])])
            })
            .stream("test.deferNow", |_, _| {
                one_by_one(vec![Err(methods::hand_back())])
            })
            .stream("test.deferLate", |_, _| {
                one_by_one(vec![Ok(vec![json!(0)]), Err(methods::hand_back())])
            });
        Session::new(Arc::new(router), Vec::new())
    }

    fn request(id: &str, tag: &str) -> Value {
        json!({ "_tag": "Request", "id": id, "tag": tag, "payload": {}, "headers": [] })
    }

    /// Starts a stream the way `route` takes a request that may hand back.
    fn start(session: &mut Session, handed_back: &mut HashMap<String, Value>, id: &str, tag: &str) {
        let message = request(id, tag);
        handed_back.insert(id.to_string(), message.clone());
        assert_eq!(session.handle_value(&message), Vec::new());
    }

    async fn assert_idle(session: &mut Session) {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert_eq!(session.next().now_or_never(), None);
    }

    fn chunk(id: &str, values: Vec<Value>) -> FromServer {
        FromServer::Chunk {
            request_id: RequestId::String(id.into()),
            values,
        }
    }

    fn exit(id: &str, exit: Exit) -> FromServer {
        FromServer::Exit {
            request_id: RequestId::String(id.into()),
            exit,
        }
    }

    #[tokio::test]
    async fn a_local_stream_sends_each_chunk_after_the_last_ack() {
        let mut session = session();
        let mut handed_back = HashMap::new();
        start(&mut session, &mut handed_back, "1", "test.ticks");

        assert_eq!(session.next().await, chunk("1", vec![json!(0)]));
        assert_idle(&mut session).await;
        let ack = r#"{"_tag":"Ack","requestId":"1"}"#;
        assert_eq!(
            route(ack, &mut session, &mut handed_back),
            (None, Vec::new())
        );
        assert_eq!(session.next().await, chunk("1", vec![json!(1)]));
        assert_eq!(
            route(ack, &mut session, &mut handed_back),
            (None, Vec::new())
        );
        assert_eq!(session.next().await, exit("1", Exit::Success(Value::Null)));
        // The request is finished, so a late Ack is Node's.
        assert_eq!(
            route(ack, &mut session, &mut handed_back),
            (Some(ack.to_string()), Vec::new())
        );
    }

    #[tokio::test]
    async fn interrupting_a_local_stream_ends_it_here() {
        let mut session = session();
        let mut handed_back = HashMap::new();
        start(&mut session, &mut handed_back, "1", "test.ticks");
        assert_eq!(session.next().await, chunk("1", vec![json!(0)]));

        let interrupt = r#"{"_tag":"Interrupt","requestId":"1"}"#;
        let (remote, replies) = route(interrupt, &mut session, &mut handed_back);
        assert_eq!(remote, None);
        assert_eq!(replies, vec![exit("1", Exit::interrupt())]);
        assert!(!session.owns(&RequestId::String("1".into())));
        assert_idle(&mut session).await;
    }

    #[tokio::test]
    async fn a_stream_hands_back_before_its_first_chunk() {
        let mut session = session();
        let mut handed_back = HashMap::new();
        let (mut held, mut to_node) = (VecDeque::new(), Vec::new());
        start(&mut session, &mut handed_back, "2", "test.deferNow");

        let reply = session.next().await;
        settle(reply, &mut handed_back, &mut held, &mut to_node, false);
        assert_eq!(to_node, vec![request("2", "test.deferNow")]);
        assert!(held.is_empty());
        // Node runs it now, so its Ack and Interrupt go there.
        let interrupt = r#"{"_tag":"Interrupt","requestId":"2"}"#;
        assert_eq!(
            route(interrupt, &mut session, &mut handed_back),
            (Some(interrupt.to_string()), Vec::new())
        );
    }

    #[tokio::test]
    async fn a_stream_cannot_hand_back_after_a_chunk() {
        let mut session = session();
        let mut handed_back = HashMap::new();
        let (mut held, mut to_node) = (VecDeque::new(), Vec::new());
        start(&mut session, &mut handed_back, "3", "test.deferLate");

        let first = session.next().await;
        settle(first, &mut handed_back, &mut held, &mut to_node, false);
        assert!(handed_back.is_empty());
        let ack = r#"{"_tag":"Ack","requestId":"3"}"#;
        assert_eq!(
            route(ack, &mut session, &mut handed_back),
            (None, Vec::new())
        );
        let last = session.next().await;
        assert!(methods::deferred_request(&last).is_some());
        settle(
            last.clone(),
            &mut handed_back,
            &mut held,
            &mut to_node,
            false,
        );
        assert_eq!(to_node, Vec::<Value>::new());
        assert_eq!(
            held,
            VecDeque::from([
                chunk("3", vec![json!(0)]).encode().to_string(),
                last.encode().to_string(),
            ])
        );
    }
}
