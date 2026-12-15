//! Server side of the protocol for one connection, matching effect's `RpcServer`
//! with the options Ortres uses (`disableFatalDefects`, no tracing).

use crate::frame::{FRAME_PART_BYTES, decode_frame, split_frame};
use crate::message::{DecodeError, Exit, FromClient, FromServer, Request, RequestId, error_defect};
use futures::future::{AbortHandle, Abortable, BoxFuture};
use futures::stream::BoxStream;
use futures::{FutureExt, Sink, SinkExt, Stream, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, mpsc};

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
    Stream(StreamHandler),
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
            .insert(tag.to_string(), Handler::Stream(Arc::new(handler)));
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
    ack: Arc<Notify>,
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
    let (events, mut event_rx) = mpsc::unbounded_channel::<Event>();
    let mut in_flight: HashMap<RequestId, InFlight> = HashMap::new();
    let mut notification_index = 0u64;
    let mut heartbeat = options.heartbeat.map(|every| {
        let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval
    });

    let send = |message: FromServer| -> Vec<String> {
        let text = message.encode().to_string();
        if options.split_frames {
            split_frame(&text, FRAME_PART_BYTES)
        } else {
            vec![text]
        }
    };

    'connection: loop {
        let mut out: Vec<FromServer> = Vec::new();
        tokio::select! {
            frame = incoming.next() => {
                let Some(frame) = frame else { break 'connection };
                handle_frame(&frame, &router, &options, &events, &mut in_flight, &mut notification_index, &mut out);
            }
            Some(event) = event_rx.recv() => match event {
                Event::Frame(id, message) => {
                    if in_flight.contains_key(&id) {
                        if matches!(message, FromServer::Exit { .. }) {
                            in_flight.remove(&id);
                        }
                        out.push(message);
                    }
                }
                Event::Done(id) => {
                    in_flight.remove(&id);
                }
            },
            _ = async {
                match heartbeat.as_mut() {
                    Some(interval) => { interval.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => out.push(FromServer::Pong),
        }
        for message in out {
            for text in send(message) {
                if outgoing.send(text).await.is_err() {
                    break 'connection;
                }
            }
        }
    }
    for (_, request) in in_flight.drain() {
        request.abort.abort();
    }
}

fn handle_frame(
    frame: &str,
    router: &Router,
    options: &ServerOptions,
    events: &mpsc::UnboundedSender<Event>,
    in_flight: &mut HashMap<RequestId, InFlight>,
    notification_index: &mut u64,
    out: &mut Vec<FromServer>,
) {
    let messages = match decode_frame(frame) {
        Ok(messages) => messages,
        Err(error) => {
            // The text differs from V8's JSON.parse message; clients only show it.
            out.push(FromServer::Defect(error_defect(
                "SyntaxError",
                &error.to_string(),
            )));
            return;
        }
    };
    for message in &messages {
        match FromClient::decode(message, notification_index) {
            Ok(FromClient::Request(request)) => {
                start_request(request, router, options, events, in_flight, out);
            }
            Ok(FromClient::Ping) => out.push(FromServer::Pong),
            Ok(FromClient::Ack(id)) => {
                if let Some(request) = in_flight.get(&id) {
                    request.ack.notify_one();
                }
            }
            Ok(FromClient::Interrupt(id)) => {
                // An unknown id gets no reply, as effect behaves over a socket.
                if let Some(request) = in_flight.remove(&id) {
                    request.abort.abort();
                    out.push(FromServer::Exit {
                        request_id: id,
                        exit: Exit::interrupt(),
                    });
                }
            }
            // effect ends the client once its requests finish; over a socket
            // nothing is sent and later requests are still answered.
            Ok(FromClient::Eof) => {}
            Err(DecodeError::Defect(defect)) => out.push(FromServer::Defect(Value::String(defect))),
            Err(DecodeError::InvalidRequest { id, defect }) => out.push(FromServer::Exit {
                request_id: id,
                exit: Exit::die(defect),
            }),
            Err(DecodeError::DroppedNotification) => {}
        }
    }
}

fn start_request(
    request: Request,
    router: &Router,
    options: &ServerOptions,
    events: &mpsc::UnboundedSender<Event>,
    in_flight: &mut HashMap<RequestId, InFlight>,
    out: &mut Vec<FromServer>,
) {
    if in_flight.contains_key(&request.id) {
        return;
    }
    let Some(handler) = router.handlers.get(&request.tag).cloned() else {
        if !request.is_notification {
            out.push(FromServer::Exit {
                request_id: request.id,
                exit: Exit::die(format!("Unknown request tag: {}", request.tag)),
            });
        }
        return;
    };
    let mut headers = options.upgrade_headers.clone();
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
    let ack = Arc::new(Notify::new());
    let task = run_request(
        handler,
        request.payload,
        context,
        silent,
        ack.clone(),
        events.clone(),
    );
    let (abort, registration) = AbortHandle::new_pair();
    // Silent requests are tracked too, so closing the connection cancels them.
    in_flight.insert(id, InFlight { abort, ack });
    tokio::spawn(Abortable::new(task, registration));
}

async fn run_request(
    handler: Handler,
    payload: Value,
    context: RequestContext,
    silent: bool,
    ack: Arc<Notify>,
    events: mpsc::UnboundedSender<Event>,
) {
    let id = context.id.clone();
    let exit = match handler {
        Handler::Unary(handler) => match handler(payload, context).await {
            Ok(value) => Exit::Success(value),
            Err(failure) => failure.into_exit(),
        },
        Handler::Stream(handler) => {
            let mut stream = handler(payload, context);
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
                while let Some(Some(next)) = stream.next().now_or_never() {
                    match next {
                        Ok(more) => values.extend(more),
                        Err(failure) => {
                            failed = Some(failure);
                            break;
                        }
                    }
                }
                if !values.is_empty() && !silent {
                    let chunk = FromServer::Chunk {
                        request_id: id.clone(),
                        values,
                    };
                    if events.send(Event::Frame(id.clone(), chunk)).is_err() {
                        return;
                    }
                    ack.notified().await;
                }
                if let Some(failure) = failed {
                    break failure.into_exit();
                }
            }
        }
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
