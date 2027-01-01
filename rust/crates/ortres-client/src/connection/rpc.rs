//! effect's RPC client over one WebSocket (`rpc/protocol.ts`): unary calls, streams, pings.
//!
//! A stream's chunk is acknowledged when its consumer takes it, and the server sends the next
//! one only after that, so a slow consumer slows the server instead of filling memory.

use futures::{Sink, SinkExt, Stream, StreamExt};
use ortres_protocol::frame::{FrameJoiner, decode_frame};
use ortres_protocol::{CauseReason, Exit, FromClient, FromServer, Request, RequestId};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

const PING_EVERY: Duration = Duration::from_secs(5);
/// `PING_TIMEOUT`: a busy server may answer late, so allow three missed pings.
pub(super) const PING_TIMEOUT: Duration = Duration::from_secs(15);
/// Requests waiting to be written.
const COMMAND_CAPACITY: usize = 64;
/// Chunks a stream may hold. Servers wait for each `Ack`, so only a broken one fills it.
const CHUNK_CAPACITY: usize = 64;
/// Largest message joined from frame parts, as tungstenite's own limit for one message.
pub(super) const MAX_MESSAGE_BYTES: usize = 64 << 20;

/// Why a call or stream failed.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum RpcError {
    /// The method's typed error, as the server encoded it.
    #[error("{}", text_of(.0).unwrap_or("The request failed."))]
    Fail(Value),
    /// The handler crashed.
    #[error("{}", text_of(.0).unwrap_or("The request failed."))]
    Die(Value),
    #[error("The request was interrupted.")]
    Interrupted,
    #[error("The connection closed.")]
    Disconnected,
    /// The server sent more than the stream may hold.
    #[error("The stream fell behind.")]
    Overflow,
}

fn text_of(error: &Value) -> Option<&str> {
    ["message", "detail"]
        .into_iter()
        .find_map(|key| error.get(key).and_then(Value::as_str))
        .or_else(|| error.as_str())
        .filter(|text| !text.trim().is_empty())
}

impl RpcError {
    /// The server's own text for a failure, when it sent any.
    pub fn message(&self) -> Option<&str> {
        match self {
            Self::Fail(error) | Self::Die(error) => text_of(error),
            _ => None,
        }
    }

    fn from_reasons(reasons: Vec<CauseReason>) -> Self {
        let mut defect = None;
        for reason in reasons {
            match reason {
                CauseReason::Fail(error) => return Self::Fail(error),
                CauseReason::Die(value) => defect = defect.or(Some(value)),
                CauseReason::Interrupt(_) => {}
            }
        }
        defect.map_or(Self::Interrupted, Self::Die)
    }

    /// `isAuthorizationFailure`: retrying cannot help.
    pub fn is_authorization_failure(&self) -> bool {
        self.failure_tag() == Some("EnvironmentAuthorizationError")
    }

    /// The `_tag` of a typed failure.
    pub fn failure_tag(&self) -> Option<&str> {
        match self {
            Self::Fail(error) => error.get("_tag")?.as_str(),
            _ => None,
        }
    }
}

enum Command {
    Call(Request, oneshot::Sender<Result<Value, RpcError>>),
    Subscribe(Request, StreamSink),
}

/// At most one of each per open request or held chunk, so this queue stays small unbounded.
enum Control {
    Ack(RequestId),
    Cancel(RequestId),
}

struct StreamSink {
    chunks: mpsc::Sender<Vec<Value>>,
    end: oneshot::Sender<Result<(), RpcError>>,
}

enum Pending {
    Call(oneshot::Sender<Result<Value, RpcError>>),
    Stream(StreamSink),
}

impl Pending {
    fn fail(self, error: RpcError) {
        match self {
            Self::Call(reply) => drop(reply.send(Err(error))),
            Self::Stream(sink) => drop(sink.end.send(Err(error))),
        }
    }
}

/// How the socket ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Closed {
    ByPeer,
    PingTimeout,
}

/// Calls methods on one socket. Clones share it; every call fails once it closes.
#[derive(Clone, Debug)]
pub struct RpcClient {
    commands: mpsc::Sender<Command>,
    control: mpsc::UnboundedSender<Control>,
    next_id: Arc<AtomicU64>,
    frames: Arc<AtomicU64>,
}

impl RpcClient {
    /// The client and the future that runs the socket until it closes.
    pub(super) fn new<I, O>(incoming: I, outgoing: O) -> (Self, impl Future<Output = Closed>)
    where
        I: Stream<Item = String> + Unpin,
        O: Sink<String> + Unpin,
    {
        let (commands, command_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (control, control_rx) = mpsc::unbounded_channel();
        let frames = Arc::new(AtomicU64::new(0));
        let client = Self {
            commands,
            control,
            next_id: Arc::default(),
            frames: Arc::clone(&frames),
        };
        let socket = Socket {
            outgoing,
            pending: HashMap::new(),
            joiner: FrameJoiner::default(),
            joined_bytes: 0,
            frames,
        };
        (client, socket.run(incoming, command_rx, control_rx))
    }

    /// Frames received so far: proof the socket is alive that needs no reply.
    pub(super) fn inbound_frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    fn request(&self, method: &str, payload: Value) -> Request {
        Request {
            id: RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed).into()),
            tag: method.to_owned(),
            payload,
            headers: Vec::new(),
            is_notification: false,
            discard: false,
        }
    }

    /// One reply. Dropping the future interrupts the request on the server.
    pub async fn call(&self, method: &str, payload: Value) -> Result<Value, RpcError> {
        let request = self.request(method, payload);
        let mut guard = CancelOnDrop {
            id: Some(request.id.clone()),
            control: self.control.clone(),
        };
        let (reply, response) = oneshot::channel();
        self.commands
            .send(Command::Call(request, reply))
            .await
            .map_err(|_| RpcError::Disconnected)?;
        let result = response.await.unwrap_or(Err(RpcError::Disconnected));
        guard.id = None;
        result
    }

    /// Opens a stream. Dropping it interrupts the request on the server.
    pub async fn subscribe(&self, method: &str, payload: Value) -> Result<RpcStream, RpcError> {
        let request = self.request(method, payload);
        let (chunks, receiver) = mpsc::channel(CHUNK_CAPACITY);
        let (end, ended) = oneshot::channel();
        let guard = CancelOnDrop {
            id: Some(request.id.clone()),
            control: self.control.clone(),
        };
        self.commands
            .send(Command::Subscribe(request, StreamSink { chunks, end }))
            .await
            .map_err(|_| RpcError::Disconnected)?;
        Ok(RpcStream {
            chunks: receiver,
            ended: Some(ended),
            guard,
        })
    }
}

struct CancelOnDrop {
    id: Option<RequestId>,
    control: mpsc::UnboundedSender<Control>,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.control.send(Control::Cancel(id));
        }
    }
}

/// The values of one streaming method, a chunk at a time.
pub struct RpcStream {
    chunks: mpsc::Receiver<Vec<Value>>,
    ended: Option<oneshot::Receiver<Result<(), RpcError>>>,
    guard: CancelOnDrop,
}

impl RpcStream {
    /// The next chunk, `None` after a clean end, or the failure that ended the stream. Safe to
    /// cancel: a chunk is never lost.
    pub async fn next(&mut self) -> Option<Result<Vec<Value>, RpcError>> {
        if let Some(values) = self.chunks.recv().await {
            if let Some(id) = &self.guard.id {
                let _ = self.guard.control.send(Control::Ack(id.clone()));
            }
            return Some(Ok(values));
        }
        let result = match self.ended.as_mut() {
            Some(ended) => ended.await.unwrap_or(Err(RpcError::Disconnected)),
            None => return None,
        };
        self.ended = None;
        self.guard.id = None;
        result.err().map(Err)
    }
}

struct Socket<O> {
    outgoing: O,
    pending: HashMap<RequestId, Pending>,
    joiner: FrameJoiner,
    joined_bytes: usize,
    frames: Arc<AtomicU64>,
}

impl<O: Sink<String> + Unpin> Socket<O> {
    async fn run<I>(
        mut self,
        incoming: I,
        commands: mpsc::Receiver<Command>,
        control: mpsc::UnboundedReceiver<Control>,
    ) -> Closed
    where
        I: Stream<Item = String> + Unpin,
    {
        let closed = self.pump(incoming, commands, control).await;
        for (_, request) in self.pending.drain() {
            request.fail(RpcError::Disconnected);
        }
        closed
    }

    async fn pump<I>(
        &mut self,
        mut incoming: I,
        mut commands: mpsc::Receiver<Command>,
        mut control: mpsc::UnboundedReceiver<Control>,
    ) -> Closed
    where
        I: Stream<Item = String> + Unpin,
    {
        let mut pings = tokio::time::interval_at(Instant::now() + PING_EVERY, PING_EVERY);
        pings.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_seen = Instant::now();
        let mut awaiting_pong = false;
        loop {
            let message = tokio::select! {
                frame = incoming.next() => {
                    let Some(frame) = frame else { return Closed::ByPeer };
                    last_seen = Instant::now();
                    awaiting_pong = false;
                    self.frames.fetch_add(1, Ordering::Relaxed);
                    match self.receive(&frame) {
                        Ok(interrupts) => {
                            for id in interrupts {
                                if !self.send(&FromClient::Interrupt(id)).await {
                                    return Closed::ByPeer;
                                }
                            }
                            continue;
                        }
                        Err(Unreadable) => return Closed::ByPeer,
                    }
                }
                command = commands.recv() => match command {
                    Some(Command::Call(request, reply)) => {
                        // Its caller may have given up while the request waited in the queue.
                        if reply.is_closed() {
                            continue;
                        }
                        self.pending.insert(request.id.clone(), Pending::Call(reply));
                        FromClient::Request(request)
                    }
                    Some(Command::Subscribe(request, sink)) => {
                        if sink.end.is_closed() {
                            continue;
                        }
                        self.pending.insert(request.id.clone(), Pending::Stream(sink));
                        FromClient::Request(request)
                    }
                    None => return Closed::ByPeer,
                },
                Some(control) = control.recv() => match control {
                    Control::Ack(id) if self.pending.contains_key(&id) => FromClient::Ack(id),
                    Control::Cancel(id) if self.pending.remove(&id).is_some() => {
                        FromClient::Interrupt(id)
                    }
                    Control::Ack(_) | Control::Cancel(_) => continue,
                },
                _ = pings.tick() => {
                    // A late tick, as after sleep, must ping before it can call the host silent.
                    if awaiting_pong && last_seen.elapsed() > PING_TIMEOUT {
                        return Closed::PingTimeout;
                    }
                    awaiting_pong = true;
                    FromClient::Ping
                }
            };
            if !self.send(&message).await {
                return Closed::ByPeer;
            }
        }
    }

    /// A peer that stops reading would block the write, and with it the ping timeout.
    async fn send(&mut self, message: &FromClient) -> bool {
        let write = self.outgoing.send(message.encode().to_string());
        matches!(tokio::time::timeout(PING_TIMEOUT, write).await, Ok(Ok(())))
    }

    /// Delivers one frame; returns the streams to interrupt because they overflowed.
    fn receive(&mut self, frame: &str) -> Result<Vec<RequestId>, Unreadable> {
        self.joined_bytes += frame.len();
        if self.joined_bytes > MAX_MESSAGE_BYTES {
            return Err(Unreadable);
        }
        let whole = self.joiner.push(frame);
        if whole != ortres_protocol::frame::PART_RECEIVED_FRAME {
            self.joined_bytes = 0;
        }
        let mut overflowed = Vec::new();
        // Skipping an unreadable frame could hide a lost update, so the socket is replaced.
        for message in decode_frame(&whole).map_err(|_| Unreadable)? {
            match FromServer::decode(&message) {
                Some(FromServer::Chunk { request_id, values }) => {
                    let full = match self.pending.get(&request_id) {
                        Some(Pending::Stream(sink)) => matches!(
                            sink.chunks.try_send(values),
                            Err(mpsc::error::TrySendError::Full(_))
                        ),
                        _ => false,
                    };
                    if full && let Some(request) = self.pending.remove(&request_id) {
                        request.fail(RpcError::Overflow);
                        overflowed.push(request_id);
                    }
                }
                Some(FromServer::Exit { request_id, exit }) => {
                    match (self.pending.remove(&request_id), exit) {
                        (Some(Pending::Call(reply)), Exit::Success(value)) => {
                            let _ = reply.send(Ok(value));
                        }
                        (Some(Pending::Stream(sink)), Exit::Success(_)) => {
                            let _ = sink.end.send(Ok(()));
                        }
                        (Some(request), Exit::Failure(reasons)) => {
                            request.fail(RpcError::from_reasons(reasons));
                        }
                        (None, _) => {}
                    }
                }
                // effect fails every open request on a defect frame.
                Some(FromServer::Defect(defect)) => {
                    for (_, request) in self.pending.drain() {
                        request.fail(RpcError::Die(defect.clone()));
                    }
                }
                Some(FromServer::Pong) | None => {}
            }
        }
        Ok(overflowed)
    }
}

struct Unreadable;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    #[test]
    fn a_failure_says_its_reason_also_when_it_only_has_a_detail() {
        let error = serde_json::json!({ "_tag": "AgentAssetsError", "detail": "No such file." });
        assert_eq!(super::RpcError::Fail(error).to_string(), "No such file.");
    }

    use super::*;
    use futures::channel::mpsc as pipe;
    use serde_json::json;

    struct Server {
        to_client: pipe::UnboundedSender<String>,
        from_client: pipe::UnboundedReceiver<String>,
        run: tokio::task::JoinHandle<Closed>,
    }

    fn connect() -> (RpcClient, Server) {
        let (to_client, incoming) = pipe::unbounded();
        let (outgoing, from_client) = pipe::unbounded();
        let (client, run) = RpcClient::new(incoming, outgoing);
        let run = tokio::spawn(run);
        (
            client,
            Server {
                to_client,
                from_client,
                run,
            },
        )
    }

    impl Server {
        async fn next(&mut self) -> Value {
            serde_json::from_str(&self.from_client.next().await.unwrap()).unwrap()
        }

        fn send(&self, message: Value) {
            self.to_client.unbounded_send(message.to_string()).unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn answers_a_call_and_maps_its_failure() {
        let (client, mut server) = connect();
        let caller = client.clone();
        let call = tokio::spawn(async move { caller.call("server.probe", json!({})).await });
        let request = server.next().await;
        assert_eq!(
            request,
            json!({"_tag":"Request","id":0,"tag":"server.probe","payload":{},"headers":[]})
        );
        server.send(json!({"_tag":"Exit","requestId":0,"exit":{"_tag":"Success","value":{"a":1}}}));
        assert_eq!(call.await.unwrap(), Ok(json!({"a":1})));

        let call = tokio::spawn(async move { client.call("server.probe", json!({})).await });
        server.next().await;
        let error = json!({"_tag":"EnvironmentAuthorizationError","message":"No access."});
        server.send(json!({"_tag":"Exit","requestId":1,"exit":{"_tag":"Failure","cause":[{"_tag":"Fail","error":error}]}}));
        let failure = call.await.unwrap().unwrap_err();
        assert!(failure.is_authorization_failure());
        assert_eq!(failure.to_string(), "No access.");
    }

    #[tokio::test(start_paused = true)]
    async fn acknowledges_a_chunk_only_when_it_is_taken() {
        let (client, mut server) = connect();
        let mut stream = client.subscribe("s", json!({})).await.unwrap();
        server.next().await;
        server.send(json!({"_tag":"Chunk","requestId":0,"values":[1,2]}));
        server.send(json!({"_tag":"Exit","requestId":0,"exit":{"_tag":"Success"}}));
        tokio::task::yield_now().await;
        assert!(server.from_client.try_recv().is_err());
        assert_eq!(stream.next().await, Some(Ok(vec![json!(1), json!(2)])));
        assert_eq!(stream.next().await, None);
        assert_eq!(stream.next().await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_a_stream_or_a_call_interrupts_it() {
        let (client, mut server) = connect();
        let mut stream = client.subscribe("s", json!({})).await.unwrap();
        server.next().await;
        server.send(json!({"_tag":"Chunk","requestId":0,"values":[1]}));
        stream.next().await;
        assert_eq!(server.next().await, json!({"_tag":"Ack","requestId":0}));
        drop(stream);
        assert_eq!(
            server.next().await,
            json!({"_tag":"Interrupt","requestId":0})
        );

        let caller = client.clone();
        let call = tokio::spawn(async move { caller.call("c", json!({})).await });
        server.next().await;
        call.abort();
        assert_eq!(
            server.next().await,
            json!({"_tag":"Interrupt","requestId":1})
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_overflows_fails_and_leaves_the_socket_open() {
        let (client, mut server) = connect();
        let mut stream = client.subscribe("s", json!({})).await.unwrap();
        server.next().await;
        for value in 0..=CHUNK_CAPACITY {
            server.send(json!({"_tag":"Chunk","requestId":0,"values":[value]}));
        }
        assert_eq!(
            server.next().await,
            json!({"_tag":"Interrupt","requestId":0})
        );
        for value in 0..CHUNK_CAPACITY {
            assert_eq!(stream.next().await, Some(Ok(vec![json!(value)])));
        }
        assert_eq!(stream.next().await, Some(Err(RpcError::Overflow)));
        assert!(!server.run.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn pings_and_gives_up_on_a_silent_host() {
        let started = Instant::now();
        let (client, mut server) = connect();
        assert_eq!(server.next().await, json!({"_tag":"Ping"}));
        assert_eq!(started.elapsed(), PING_EVERY);
        server.send(json!({"_tag":"Pong"}));
        let call = tokio::spawn(async move { client.call("c", json!({})).await });
        assert_eq!((&mut server.run).await.unwrap(), Closed::PingTimeout);
        assert_eq!(started.elapsed(), Duration::from_secs(25));
        assert_eq!(call.await.unwrap(), Err(RpcError::Disconnected));
    }

    #[tokio::test(start_paused = true)]
    async fn joins_frame_parts() {
        let (client, mut server) = connect();
        let call = tokio::spawn(async move { client.call("c", json!({})).await });
        server.next().await;
        let text = "é".repeat(60_000);
        let reply = json!({"_tag":"Exit","requestId":0,"exit":{"_tag":"Success","value":text}});
        let parts = ortres_protocol::frame::split_frame(
            &reply.to_string(),
            ortres_protocol::frame::FRAME_PART_BYTES,
        );
        assert!(parts.len() > 1);
        for part in parts {
            server.to_client.unbounded_send(part).unwrap();
        }
        assert_eq!(call.await.unwrap(), Ok(json!(text)));
    }
}
