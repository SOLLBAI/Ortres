//! Server side of the protocol for one connection, matching effect's `RpcServer`
//! with the options Ortres uses (`disableFatalDefects`, no tracing).

use crate::frame::{FRAME_PART_BYTES, Frames, decode_frame};
use crate::message::{DecodeError, Exit, FromClient, FromServer, Request, RequestId, error_defect};
use futures::future::{AbortHandle, Abortable, BoxFuture};
use futures::stream::BoxStream;
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

/// What a handler fails with. `Fail` carries an encoded typed error and `Die`
/// an encoded defect (see [`crate::message::error_defect`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    Fail(Value),
    Die(Value),
}

impl Failure {
    fn into_exit(self) -> Exit {
        match self {
            Self::Fail(error) => Exit::fail(error),
            Self::Die(defect) => Exit::die(defect),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RequestContext {
    pub id: RequestId,
    pub tag: String,
    /// Upgrade request headers first, then the request's own, names lowercased.
    pub headers: Vec<(String, String)>,
}

pub type UnaryResult = BoxFuture<'static, Result<Value, Failure>>;
/// Each item is one batch of values; effect sends a batch as one `Chunk`.
pub type ChunkStream = BoxStream<'static, Result<Vec<Value>, Failure>>;

type UnaryHandler = Arc<dyn Fn(Value, RequestContext) -> UnaryResult + Send + Sync>;
type StreamHandler = Arc<dyn Fn(Value, RequestContext) -> ChunkStream + Send + Sync>;

#[derive(Clone)]
enum Handler {
    Unary(UnaryHandler),
    Stream(StreamHandler, Option<StreamWindow>),
}

/// How far a stream may run ahead of its client's `Ack`s, so that one round trip per `Chunk`
/// does not stall it. Its batches are never joined into one `Chunk`.
#[derive(Clone, Copy)]
pub struct StreamWindow {
    pub size_of: fn(&[Value]) -> usize,
    /// Whether these sizes, of the chunks not yet acknowledged, leave no room for another.
    pub is_full: fn(&[usize]) -> bool,
}

/// Maps request tags to handlers. A handler validates its own payload and
/// answers an invalid one with `Failure::Die(<schema issue text>)`.
#[derive(Clone, Default)]
pub struct Router {
    handlers: HashMap<String, Handler>,
}

impl Router {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn unary<F>(mut self, tag: &str, handler: F) -> Self
    where
        F: Fn(Value, RequestContext) -> UnaryResult + Send + Sync + 'static,
    {
        self.handlers
            .insert(tag.to_string(), Handler::Unary(Arc::new(handler)));
        self
    }

    pub fn stream<F>(mut self, tag: &str, handler: F) -> Self
    where
        F: Fn(Value, RequestContext) -> ChunkStream + Send + Sync + 'static,
    {
        self.handlers
            .insert(tag.to_string(), Handler::Stream(Arc::new(handler), None));
        self
    }

    pub fn windowed_stream<F>(mut self, tag: &str, window: StreamWindow, handler: F) -> Self
    where
        F: Fn(Value, RequestContext) -> ChunkStream + Send + Sync + 'static,
    {
        self.handlers.insert(
            tag.to_string(),
            Handler::Stream(Arc::new(handler), Some(window)),
        );
        self
    }

    pub fn handles(&self, tag: &str) -> bool {
        self.handlers.contains_key(tag)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ServerOptions {
    /// Headers of the upgrade request, prepended to every request's headers.
    pub upgrade_headers: Vec<(String, String)>,
    /// Split frames larger than one part, for clients that asked with `?frameParts`.
    pub split_frames: bool,
    /// Send `{"_tag":"Pong"}` on this interval so proxies keep the socket open.
    pub heartbeat: Option<Duration>,
}

enum Event {
    /// A frame for a request; dropped once the request is no longer tracked.
    Frame(RequestId, FromServer),
    /// The request's task is finished; its last frame, if any, came before.
    Done(RequestId),
}

struct InFlight {
    abort: AbortHandle,
    /// One permit per `Ack` not yet used.
    acks: Arc<Semaphore>,
    windowed: bool,
}

/// The requests of one connection. `serve_connection` drives it from a whole
/// socket; a proxy that answers only some requests itself feeds it those.
pub struct Session {
    router: Arc<Router>,
    upgrade_headers: Vec<(String, String)>,
    events: mpsc::UnboundedSender<Event>,
    event_rx: mpsc::UnboundedReceiver<Event>,
    in_flight: HashMap<RequestId, InFlight>,
    notification_index: u64,
}

impl Session {
    pub fn new(router: Arc<Router>, upgrade_headers: Vec<(String, String)>) -> Self {
        let (events, event_rx) = mpsc::unbounded_channel();
        Self {
            router,
            upgrade_headers,
            events,
            event_rx,
            in_flight: HashMap::new(),
            notification_index: 0,
        }
    }

    /// Whether this connection has a handler for `tag`.
    pub fn handles(&self, tag: &str) -> bool {
        self.router.handles(tag)
    }

    /// Whether a request with this id is running here, so its `Ack` and
    /// `Interrupt` belong here.
    pub fn owns(&self, id: &RequestId) -> bool {
        self.in_flight.contains_key(id)
    }

    /// Handles one decoded message from a frame and returns the immediate replies.
    pub fn handle_value(&mut self, message: &Value) -> Vec<FromServer> {
        match FromClient::decode(message, &mut self.notification_index) {
            Ok(message) => self.handle(message),
            Err(DecodeError::Defect(defect)) => vec![FromServer::Defect(Value::String(defect))],
            Err(DecodeError::InvalidRequest { id, defect }) => vec![FromServer::Exit {
                request_id: id,
                exit: Exit::die(defect),
            }],
            Err(DecodeError::DroppedNotification) => Vec::new(),
        }
    }

    /// `handle_value` for a message that nothing else needs: its payload moves into the
    /// request. A save carries a whole document, which would else be in memory twice.
    pub fn handle_owned(&mut self, mut message: Value) -> Vec<FromServer> {
        let payload = message.get_mut("payload").map(Value::take);
        match FromClient::decode(&message, &mut self.notification_index) {
            Ok(FromClient::Request(mut request)) => {
                request.payload = payload.unwrap_or(Value::Null);
                self.handle(FromClient::Request(request))
            }
            _ => {
                if let (Some(payload), Some(held)) = (payload, message.get_mut("payload")) {
                    *held = payload;
                }
                self.handle_value(&message)
            }
        }
    }

    pub fn handle(&mut self, message: FromClient) -> Vec<FromServer> {
        let mut out = Vec::new();
        match message {
            FromClient::Request(request) => self.start_request(request, &mut out),
            FromClient::Ping => out.push(FromServer::Pong),
            FromClient::Ack(id) => {
                if let Some(request) = self.in_flight.get(&id) {
                    // Without a window at most one chunk is out, so a second `Ack` is not kept.
                    if request.windowed || request.acks.available_permits() == 0 {
                        request.acks.add_permits(1);
                    }
                }
            }
            FromClient::Interrupt(id) => {
                // An unknown id gets no reply, as effect behaves over a socket.
                if let Some(request) = self.in_flight.remove(&id) {
                    request.abort.abort();
                    out.push(FromServer::Exit {
                        request_id: id,
                        exit: Exit::interrupt(),
                    });
                }
            }
            // effect ends the client once its requests finish; over a socket
            // nothing is sent and later requests are still answered.
            FromClient::Eof => {}
        }
        out
    }

    /// The next frame a running request produced. Pending while none runs.
    pub async fn next(&mut self) -> FromServer {
        loop {
            let Some(event) = self.event_rx.recv().await else {
                return std::future::pending().await;
            };
            match event {
                Event::Frame(id, message) => {
                    if self.in_flight.contains_key(&id) {
                        if matches!(message, FromServer::Exit { .. }) {
                            self.in_flight.remove(&id);
                        }
                        return message;
                    }
                }
                Event::Done(id) => {
                    self.in_flight.remove(&id);
                }
            }
        }
    }

    fn start_request(&mut self, request: Request, out: &mut Vec<FromServer>) {
        if self.in_flight.contains_key(&request.id) {
            return;
        }
        let Some(handler) = self.router.handlers.get(&request.tag).cloned() else {
            if !request.is_notification {
                out.push(FromServer::Exit {
                    request_id: request.id,
                    exit: Exit::die(format!("Unknown request tag: {}", request.tag)),
                });
            }
            return;
        };
        let mut headers = self.upgrade_headers.clone();
        headers.extend(request.headers);
        let context = RequestContext {
            id: request.id.clone(),
            tag: request.tag,
            headers,
        };
        let id = request.id;
        let silent = request.is_notification || request.discard;
        if request.discard {
            // effect acknowledges a discarded call once its handler starts.
            out.push(FromServer::Exit {
                request_id: id.clone(),
                exit: Exit::Success(Value::Null),
            });
        }
        let acks = Arc::new(Semaphore::new(0));
        let windowed = matches!(handler, Handler::Stream(_, Some(_)));
        let task = run_request(
            handler,
            request.payload,
            context,
            silent,
            acks.clone(),
            self.events.clone(),
        );
        let (abort, registration) = AbortHandle::new_pair();
        // Silent requests are tracked too, so closing the connection cancels them.
        self.in_flight.insert(
            id,
            InFlight {
                abort,
                acks,
                windowed,
            },
        );
        tokio::spawn(Abortable::new(task, registration));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for (_, request) in self.in_flight.drain() {
            request.abort.abort();
        }
    }
}

/// Serves one connection until the client closes it or the transport fails.
/// Every running request is cancelled when this returns.
pub async fn serve_connection<I, O>(
    mut incoming: I,
    mut outgoing: O,
    router: Arc<Router>,
    options: ServerOptions,
) where
    I: Stream<Item = String> + Unpin,
    O: Sink<String> + Unpin,
{
    let mut session = Session::new(router, options.upgrade_headers.clone());
    let mut heartbeat = options.heartbeat.map(|every| {
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval
    });
    'connection: loop {
        let mut out: Vec<FromServer> = Vec::new();
        tokio::select! {
            frame = incoming.next() => {
                let Some(frame) = frame else { break 'connection };
                match decode_frame(&frame) {
                    Ok(messages) => {
                        for message in &messages {
                            out.extend(session.handle_value(message));
                        }
                    }
                    // The text differs from V8's JSON.parse message; clients only show it.
                    Err(error) => out.push(FromServer::Defect(error_defect(
                        "SyntaxError",
                        &error.to_string(),
                    ))),
                }
            }
            message = session.next() => out.push(message),
            _ = async {
                match heartbeat.as_mut() {
                    Some(interval) => { interval.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => out.push(FromServer::Pong),
        }
        for message in out {
            let frames = encode_frames(&message, options.split_frames);
            // The values are not needed while the text goes out.
            drop(message);
            for text in frames {
                if outgoing.send(text).await.is_err() {
                    break 'connection;
                }
            }
        }
    }
}

/// The text frames for one message, split into parts when the client asked.
pub fn encode_frames(message: &FromServer, split: bool) -> Frames {
    Frames::new(message.encode_text(), split.then_some(FRAME_PART_BYTES))
}

async fn next_ack(acks: &Semaphore) {
    if let Ok(ack) = acks.acquire().await {
        ack.forget();
    }
}

/// Takes the chunks acknowledged so far out of `sizes`, and waits for more while it is full.
async fn used_acks(acks: &Semaphore, sizes: &mut Vec<usize>, window: StreamWindow) {
    loop {
        if (window.is_full)(sizes) {
            next_ack(acks).await;
        } else if let Ok(ack) = acks.try_acquire() {
            ack.forget();
        } else {
            return;
        }
        if !sizes.is_empty() {
            sizes.remove(0);
        }
    }
}

/// Sends every outcome of `handler`, a panic too: nobody else tells the caller.
async fn run_request(
    handler: Handler,
    payload: Value,
    context: RequestContext,
    silent: bool,
    acks: Arc<Semaphore>,
    events: mpsc::UnboundedSender<Event>,
) {
    let id = context.id.clone();
    let answered = AssertUnwindSafe(answer(handler, payload, context, silent, &acks, &events));
    let exit = match answered.catch_unwind().await {
        Ok(Some(exit)) => exit,
        Ok(None) => return,
        // The panic hook has printed what happened.
        Err(_) => Exit::die("The request failed unexpectedly on the server."),
    };
    if !silent {
        let _ = events.send(Event::Frame(
            id.clone(),
            FromServer::Exit {
                request_id: id.clone(),
                exit,
            },
        ));
    }
    let _ = events.send(Event::Done(id));
}

/// `None` when the connection is gone.
async fn answer(
    handler: Handler,
    payload: Value,
    context: RequestContext,
    silent: bool,
    acks: &Semaphore,
    events: &mpsc::UnboundedSender<Event>,
) -> Option<Exit> {
    let id = context.id.clone();
    Some(match handler {
        Handler::Unary(handler) => match handler(payload, context).await {
            Ok(value) => Exit::Success(value),
            Err(failure) => failure.into_exit(),
        },
        Handler::Stream(handler, window) => {
            let mut stream = handler(payload, context);
            let mut sizes = Vec::new();
            loop {
                let Some(first) = stream.next().await else {
                    break Exit::Success(Value::Null);
                };
                let mut values = match first {
                    Ok(values) => values,
                    Err(failure) => break failure.into_exit(),
                };
                let mut failed = None;
                // Batches that are already waiting go out in the same Chunk.
                while window.is_none()
                    && let Some(Some(next)) = stream.next().now_or_never()
                {
                    match next {
                        Ok(more) => values.extend(more),
                        Err(failure) => {
                            failed = Some(failure);
                            break;
                        }
                    }
                }
                if !values.is_empty() && !silent {
                    if let Some(window) = window {
                        sizes.push((window.size_of)(&values));
                    }
                    let chunk = FromServer::Chunk {
                        request_id: id.clone(),
                        values,
                    };
                    if events.send(Event::Frame(id.clone(), chunk)).is_err() {
                        return None;
                    }
                    match window {
                        Some(window) => used_acks(acks, &mut sizes, window).await,
                        None => next_ack(acks).await,
                    }
                }
                if let Some(failure) = failed {
                    break failure.into_exit();
                }
            }
        }
    })
}
